//! 4.5 週年賽事網頁的每日任務。
//!
//! 遊戲內每日任務①～⑤完成後，網站上的第四項才會變成可領。這裡不代打遊戲任務，
//! 只對 `l11-activity-web-hk.komoejoy.com` 做跟網頁一樣的呼叫：
//! 登入網頁（`user/info`）、分享拼圖（`report-share`）、領取（`claim-reward`）。
//! 四項都領完就停到下一次 05:00（UTC+8）；第四項還沒完成就約每 10 分鐘再看一次。
//!
//! 登入後跟 Komoe SDK 的 `SDKGetUserInfo` 拿 `accessToken`（跟網址上的 verify_token 同一把鑰匙）。
//! 設定裡的 verify_token 只是 SDK 還沒登入時的備用。日誌不寫 token。

use std::{
    sync::{atomic::{AtomicBool, Ordering}, Condvar, Mutex, OnceLock},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use windows::{
    core::{s, w},
    Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
};

use once_cell::sync::Lazy;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{http, Gui, Hachimi};

const BASE: &str = "https://l11-activity-web-hk.komoejoy.com/uma";
const RESET_UTC8_OFFSET_SECS: i64 = 8 * 3600 - 5 * 3600;
const RETRY_INTERVAL: Duration = Duration::from_secs(10 * 60);
const SDK_WAIT: Duration = Duration::from_secs(30);
const IDLE_POLL: Duration = Duration::from_secs(2);

#[derive(Clone)]
enum Phase {
    Idle,
    /// SDK 還沒登入，也沒有手貼的 token。
    NotLoggedIn,
    Running,
    WaitingMissions,
    Done,
    AuthFailed,
    Error(String),
}

struct Gate {
    kick: Mutex<bool>,
    cv: Condvar,
}

static GATE: Lazy<Gate> = Lazy::new(|| Gate {
    kick: Mutex::new(false),
    cv: Condvar::new(),
});
static PHASE: Mutex<Phase> = Mutex::new(Phase::Idle);
/// 最近一次從網站拿到的每日任務。重置（05:00）之後就不顯示。
static TASKS: Mutex<Option<TaskSnapshot>> = Mutex::new(None);
static STARTED: AtomicBool = AtomicBool::new(false);
/// 這個重置週期已經四項都領完。跨過 05:00 就失效。
static DONE_RESET: Mutex<Option<i64>> = Mutex::new(None);
/// 上次嘗試失敗或還在等遊戲任務，下一次才准再打 API 的時間。
static NEXT_TRY: Mutex<Option<Instant>> = Mutex::new(None);
/// 手貼的 token 被拒之後不再自動重試，等使用者按「現在領取」或重新勾選。
/// SDK 拿來的 token 不走這條，登入狀態變了會再試。
static AUTH_BLOCKED: AtomicBool = AtomicBool::new(false);
/// SDK 登入失效的通知，每個重置週期只跳一次。
static SDK_AUTH_NOTIFIED: Mutex<Option<i64>> = Mutex::new(None);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DailyTask {
    #[serde(default)]
    index: i64,
    #[serde(default)]
    task_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    is_completed: bool,
    #[serde(default)]
    is_rewarded: bool,
    #[serde(default)]
    is_end: bool,
}

enum Fail {
    Auth,
    Msg(String),
}

struct Pass {
    claimed: Vec<String>,
    all_rewarded: bool,
    /// 還沒完成的是遊戲端那兩項（登入遊戲、每日任務①～⑤），網站這邊做不了。
    waiting_game: bool,
    warning: Option<String>,
}

fn set_phase(phase: Phase) {
    *PHASE.lock().unwrap() = phase;
}

#[derive(Clone)]
struct TaskSnapshot {
    reset: i64,
    rows: Vec<TaskRow>,
}

/// 設定頁用的一列：任務名稱，以及「已領取／可領取／未完成／已結束」。
#[derive(Clone)]
pub struct TaskRow {
    pub title: String,
    pub state: &'static str,
}

pub fn task_rows() -> Vec<TaskRow> {
    let snap = TASKS.lock().unwrap();
    match snap.as_ref() {
        Some(snap) if snap.reset == reset_id(unix_now()) => snap.rows.clone(),
        _ => Vec::new(),
    }
}

fn remember(tasks: &[DailyTask]) {
    let mut tasks: Vec<&DailyTask> = tasks.iter().collect();
    tasks.sort_by_key(|t| t.index);
    let rows = tasks.into_iter().map(|t| TaskRow {
        title: if t.title.is_empty() { t.task_id.clone() } else { t.title.clone() },
        state: task_state(t),
    }).collect();
    *TASKS.lock().unwrap() = Some(TaskSnapshot { reset: reset_id(unix_now()), rows });
}

fn task_state(task: &DailyTask) -> &'static str {
    if task.is_rewarded {
        "已領取"
    } else if task.is_end {
        "已結束"
    } else if task.is_completed {
        "可領取"
    } else {
        "未完成"
    }
}

pub fn status_text() -> String {
    match &*PHASE.lock().unwrap() {
        Phase::Idle => "未開啟".to_owned(),
        Phase::NotLoggedIn => "尚未登入".to_owned(),
        Phase::Running => "領取中…".to_owned(),
        Phase::WaitingMissions => "遊戲每日任務尚未完成".to_owned(),
        Phase::Done => "已領取".to_owned(),
        Phase::AuthFailed => "token 失效".to_owned(),
        Phase::Error(msg) => msg.clone(),
    }
}

fn notify(msg: &str) {
    if let Some(mutex) = Gui::instance() {
        mutex.lock().unwrap().show_notification(msg);
    }
}

/// 背景執行緒只會有一條。設定勾選或「現在領取」也會叫到這裡。
pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    if thread::Builder::new().name("event-daily".into()).spawn(worker).is_err() {
        STARTED.store(false, Ordering::SeqCst);
    }
}

/// 立刻再跑一輪。勾選打開、或按下「現在領取」時用。
pub fn nudge() {
    start();
    let mut kick = GATE.kick.lock().unwrap();
    *kick = true;
    GATE.cv.notify_one();
}

/// 等到 `timeout`，或有人按了「現在領取」。
/// 逾時、或 condvar 自己醒過來但旗標沒立，都不是一次領取。
fn wait_for(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let mut kick = GATE.kick.lock().unwrap();
    loop {
        if *kick {
            *kick = false;
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let start = Instant::now();
        let (guard, _) = GATE.cv.wait_timeout(kick, deadline - now).unwrap();
        kick = guard;
        // 有的執行環境會立刻回傳，卻沒有人呼叫 notify。沒有旗標就真的睡一下，避免空轉。
        if !*kick && start.elapsed() < Duration::from_millis(20) && Instant::now() < deadline {
            drop(kick);
            thread::sleep(Duration::from_millis(20));
            kick = GATE.kick.lock().unwrap();
        }
    }
}

/// 今天已經領完。這段等待不接受「現在領取」，否則按鈕一按狀態又會跳回領取中。
fn sleep_until_reset(total: Duration) {
    let deadline = Instant::now() + total;
    while Instant::now() < deadline {
        if let Ok(mut kick) = GATE.kick.lock() {
            *kick = false;
        }
        let slice = deadline.saturating_duration_since(Instant::now()).min(Duration::from_secs(30));
        if slice.is_zero() {
            break;
        }
        thread::sleep(slice);
    }
}

struct Next {
    delay: Duration,
    /// false：這一段等到期為止，中途的 nudge 不算。
    interruptible: bool,
}

fn soon(delay: Duration) -> Next {
    Next { delay, interruptible: true }
}

fn worker() {
    let mut delay = Duration::ZERO;
    let mut interruptible = true;
    loop {
        let kicked = if interruptible {
            let kicked = wait_for(delay);
            // 設定畫面是這一幀結尾才把 token／開關寫進 config，醒來得太早會讀到舊值。
            if kicked {
                thread::sleep(Duration::from_millis(400));
            }
            kicked
        } else {
            sleep_until_reset(delay);
            false
        };
        let next = step(kicked);
        delay = next.delay;
        interruptible = next.interruptible;
    }
}

fn step(kicked: bool) -> Next {
    let config = Hachimi::instance().config.load();
    let enabled = config.event_daily_claim;
    let pasted = normalize_token(&config.event_verify_token);
    let configured_game_id = {
        let id = config.event_game_id.trim();
        if id.is_empty() { "6828".to_owned() } else { id.to_owned() }
    };
    drop(config);

    if !enabled && !kicked {
        set_phase(Phase::Idle);
        return soon(IDLE_POLL);
    }

    let now = unix_now();
    let reset = reset_id(now);
    // 這個重置週期領完就停，按鈕再按也不重跑。重跑會把狀態改成「領取中…」，
    // 打完 API 又變回「已領取」，看起來一直在跳。
    if *DONE_RESET.lock().unwrap() == Some(reset) {
        set_phase(Phase::Done);
        return Next { delay: until_next_reset(now), interruptible: false };
    }
    if !kicked {
        if let Some(next) = *NEXT_TRY.lock().unwrap() {
            if Instant::now() < next {
                return soon(IDLE_POLL);
            }
        }
    } else {
        AUTH_BLOCKED.store(false, Ordering::Relaxed);
    }

    let (token, game_id, from_sdk) = match read_sdk_user() {
        Some((token, game_id)) => (token, game_id.unwrap_or(configured_game_id), true),
        None => (pasted, configured_game_id, false),
    };
    if token.is_empty() {
        set_phase(Phase::NotLoggedIn);
        *NEXT_TRY.lock().unwrap() = Some(Instant::now() + SDK_WAIT);
        if kicked {
            notify("尚未登入遊戲，登入後會自動領取賽事網頁每日任務");
        }
        return soon(IDLE_POLL);
    }
    if from_sdk {
        AUTH_BLOCKED.store(false, Ordering::Relaxed);
    } else if AUTH_BLOCKED.load(Ordering::Relaxed) && !kicked {
        set_phase(Phase::AuthFailed);
        return soon(IDLE_POLL);
    }

    set_phase(Phase::Running);
    match run_once(&token, &game_id) {
        Ok(pass) => {
            if !pass.claimed.is_empty() {
                info!("[event_daily] 已領取 {}", pass.claimed.join("、"));
                notify(&format!("賽事網頁已領取 {} 項每日任務", pass.claimed.len()));
            }
            if pass.all_rewarded {
                *DONE_RESET.lock().unwrap() = Some(reset);
                *NEXT_TRY.lock().unwrap() = None;
                set_phase(Phase::Done);
                return Next { delay: until_next_reset(now), interruptible: false };
            } else if pass.waiting_game && pass.warning.is_none() {
                *NEXT_TRY.lock().unwrap() = Some(Instant::now() + RETRY_INTERVAL);
                set_phase(Phase::WaitingMissions);
            } else {
                *NEXT_TRY.lock().unwrap() = Some(Instant::now() + RETRY_INTERVAL);
                set_phase(Phase::Error(pass.warning.unwrap_or_else(|| "還有每日任務沒領到".to_owned())));
            }
        }
        Err(Fail::Auth) => {
            warn!("[event_daily] token 失效");
            set_phase(Phase::AuthFailed);
            if from_sdk {
                *NEXT_TRY.lock().unwrap() = Some(Instant::now() + RETRY_INTERVAL);
                let mut notified = SDK_AUTH_NOTIFIED.lock().unwrap();
                if *notified != Some(reset) {
                    *notified = Some(reset);
                    drop(notified);
                    notify("賽事網頁登入失效，請重新登入遊戲");
                }
            } else {
                AUTH_BLOCKED.store(true, Ordering::Relaxed);
                *NEXT_TRY.lock().unwrap() = None;
                notify("賽事網頁 token 失效，請到設定貼上新的 verify_token");
            }
        }
        Err(Fail::Msg(msg)) => {
            warn!("[event_daily] {msg}");
            *NEXT_TRY.lock().unwrap() = Some(Instant::now() + RETRY_INTERVAL);
            set_phase(Phase::Error(msg));
        }
    }
    soon(IDLE_POLL)
}

/// 距離下一次 UTC+8 05:00 還有多久。至少 1 秒，最多 24 小時。
fn until_next_reset(now: i64) -> Duration {
    let shifted = now + RESET_UTC8_OFFSET_SECS;
    let next = (shifted.div_euclid(86400) + 1) * 86400 - RESET_UTC8_OFFSET_SECS;
    let secs = (next - now).clamp(1, 86400);
    Duration::from_secs(secs as u64)
}

fn run_once(token: &str, game_id: &str) -> Result<Pass, Fail> {
    // user/info 同時檢查 token，並把「每日登入賽事網頁」標成完成（跟網頁同一支）。
    user_info(token, game_id)?;
    let mut tasks = list_daily(token, game_id)?;
    remember(&tasks);

    let mut warning = None;
    let mut reported = false;
    let share = tasks.iter().find(|t| is_share_task(t)).map(|t| {
        (t.task_id.clone(), !t.is_completed && !t.is_end && !t.task_id.is_empty())
    });
    if let Some((task_id, true)) = share {
        match report_share(token, game_id, &task_id) {
            Ok(()) => reported = true,
            Err(Fail::Auth) => return Err(Fail::Auth),
            Err(Fail::Msg(msg)) => {
                warn!("[event_daily] 分享拼圖：{msg}");
                warning = Some(msg);
            }
        }
    }
    if reported {
        tasks = list_daily(token, game_id)?;
        remember(&tasks);
    }

    let mut claimed = Vec::new();
    for task in &tasks {
        if task.is_completed && !task.is_rewarded && !task.is_end && !task.task_id.is_empty() {
            match claim_reward(token, game_id, &task.task_id) {
                Ok(()) => claimed.push(if task.title.is_empty() { task.task_id.clone() } else { task.title.clone() }),
                Err(Fail::Auth) => {
                    remember(&tasks);
                    return Err(Fail::Auth);
                },
                Err(Fail::Msg(msg)) => {
                    warn!("[event_daily] 領取失敗：{msg}");
                    warning.get_or_insert(msg);
                }
            }
        }
    }
    if !claimed.is_empty() {
        tasks = list_daily(token, game_id)?;
        remember(&tasks);
    }

    let all_rewarded = !tasks.is_empty() && tasks.iter().all(|t| t.is_rewarded || t.is_end);
    let waiting_game = tasks.iter().any(|t| !t.is_completed && !t.is_end && is_game_side(t));
    let waiting_web = tasks.iter().any(|t| !t.is_completed && !t.is_end && !is_game_side(t));
    if waiting_web && warning.is_none() {
        warning = Some("網頁任務尚未完成".to_owned());
    }
    Ok(Pass { claimed, all_rewarded, waiting_game, warning })
}

/// 登入遊戲、以及遊戲內每日任務①～⑤。這兩項要等遊戲伺服器自己標完成。
fn is_game_side(task: &DailyTask) -> bool {
    task.index == 2 || task.index == 4
        || task.task_id.ends_with("task2")
        || task.task_id.ends_with("task4")
}

fn is_share_task(task: &DailyTask) -> bool {
    task.index == 3 || task.task_id.ends_with("task3") || task.title.contains("分享")
}

/// `SDKGetUserInfo(callback)`。callback 的第一個參數是 JSON，第二個是位元組長度。回傳 0 才算成功。
type SdkGetUserInfoFn = unsafe extern "system" fn(unsafe extern "system" fn(*const u8, i32)) -> i32;

static SDK_JSON: Mutex<Vec<u8>> = Mutex::new(Vec::new());

unsafe extern "system" fn on_sdk_user_info(ptr: *const u8, len: i32) {
    if ptr.is_null() || len <= 0 || len > 65_536 {
        return;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    *SDK_JSON.lock().unwrap() = bytes.to_vec();
}

/// 從已經載入的 Komoe SDK 讀登入資訊。還沒登入、DLL 還沒載入都回 None。
fn read_sdk_user() -> Option<(String, Option<String>)> {
    let module = unsafe { GetModuleHandleW(w!("PCGameKomoeSDK.dll")) }.ok()?;
    let proc_addr = unsafe { GetProcAddress(module, s!("SDKGetUserInfo")) }?;
    let func: SdkGetUserInfoFn = unsafe { std::mem::transmute(proc_addr) };
    *SDK_JSON.lock().unwrap() = Vec::new();
    let code = unsafe { func(on_sdk_user_info) };
    if code != 0 {
        return None;
    }
    let bytes = SDK_JSON.lock().unwrap().clone();
    user_from_json(&bytes)
}

fn user_from_json(bytes: &[u8]) -> Option<(String, Option<String>)> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let token = value.get("accessToken").and_then(|v| v.as_str()).unwrap_or("").trim().to_owned();
    if token.is_empty() {
        return None;
    }
    let game_id = match value.get("gameId") {
        Some(Value::String(id)) if !id.trim().is_empty() => Some(id.trim().to_owned()),
        Some(Value::Number(id)) => Some(id.to_string()),
        _ => None,
    };
    Some((token, game_id))
}

/// 網址整段貼上來也行，只拿 verify_token。
fn normalize_token(raw: &str) -> String {
    let raw = raw.trim();
    const KEY: &str = "verify_token=";
    if let Some(start) = raw.find(KEY) {
        let rest = &raw[start + KEY.len()..];
        let end = rest.find(['&', '#', ' ', '\n', '\r']).unwrap_or(rest.len());
        return rest[..end].trim().to_owned();
    }
    raw.to_owned()
}

fn user_info(token: &str, game_id: &str) -> Result<(), Fail> {
    let _ = request("GET", "/api/v1/client/user/info", token, game_id, None)?;
    Ok(())
}

fn list_daily(token: &str, game_id: &str) -> Result<Vec<DailyTask>, Fail> {
    let data = request("GET", "/api/v1/client/task/list-daily", token, game_id, None)?;
    serde_json::from_value(data).map_err(|_| Fail::Msg("任務清單格式不對".to_owned()))
}

fn report_share(token: &str, game_id: &str, task_id: &str) -> Result<(), Fail> {
    let _ = request("POST", "/api/v1/client/task/report-share", token, game_id, Some(json!({ "taskId": task_id })))?;
    info!("[event_daily] 已回報分享拼圖");
    Ok(())
}

fn claim_reward(token: &str, game_id: &str, task_id: &str) -> Result<(), Fail> {
    let _ = request("POST", "/api/v1/client/task/claim-reward", token, game_id, Some(json!({ "taskId": task_id })))?;
    Ok(())
}

fn event_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        http::agent_builder()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(20))
            .build()
    })
}

fn request(method: &str, path: &str, token: &str, game_id: &str, body: Option<Value>) -> Result<Value, Fail> {
    let url = format!("{BASE}{path}");
    let agent = event_agent();
    let req = match method {
        "POST" => agent.post(&url),
        _ => agent.get(&url),
    };
    let req = req
        .query("accessKey", token)
        .query("gameId", game_id)
        .set("Accept", "application/json")
        .set("Cache-Control", "no-cache");
    let result = if let Some(body) = body {
        req.send_json(body)
    } else {
        req.call()
    };
    read_api(result)
}

fn read_api(result: Result<ureq::Response, ureq::Error>) -> Result<Value, Fail> {
    let response = match result {
        Ok(response) => response,
        Err(ureq::Error::Status(code, _)) if code == 401 || code == 403 => return Err(Fail::Auth),
        Err(ureq::Error::Status(code, _)) => return Err(Fail::Msg(format!("HTTP {code}"))),
        Err(_) => return Err(Fail::Msg("連線失敗".to_owned())),
    };
    let text = response.into_string().map_err(|_| Fail::Msg("讀取回應失敗".to_owned()))?;
    let value: Value = serde_json::from_str(&text).map_err(|_| Fail::Msg("回應不是 JSON".to_owned()))?;
    let code = value.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
    let message = value.get("message").and_then(|m| m.as_str()).unwrap_or("");
    // -1002：用戶未登入／不存在該用戶。不把回應內容寫進日誌。
    if code == -1002 || code == -401 || code == 401 {
        return Err(Fail::Auth);
    }
    if code != 0 {
        let msg = if message.is_empty() { format!("錯誤 {code}") } else { message.to_owned() };
        return Err(Fail::Msg(msg));
    }
    Ok(value.get("data").cloned().unwrap_or(Value::Null))
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// 以 UTC+8 的 05:00 為一天的分界。回傳的數字只用來比較「是不是同一個重置週期」。
fn reset_id(unix_secs: i64) -> i64 {
    (unix_secs + RESET_UTC8_OFFSET_SECS).div_euclid(86400)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_boundary_is_0500_utc8() {
        // 任取一個時間，對齊到下一個 05:00（UTC+8）的前一秒與當下，週期要差 1。
        let shifted = 1_700_000_000 + RESET_UTC8_OFFSET_SECS;
        let boundary_shifted = shifted - shifted.rem_euclid(86400) + 86400;
        let boundary = boundary_shifted - RESET_UTC8_OFFSET_SECS;
        assert_eq!(reset_id(boundary), reset_id(boundary - 1) + 1);
        assert_eq!(reset_id(boundary), reset_id(boundary + 3600));
        assert_ne!(reset_id(boundary), reset_id(boundary + 86400));
    }

    #[test]
    fn done_wait_lands_on_next_reset() {
        let now = 1_700_000_000i64;
        let wait = until_next_reset(now).as_secs() as i64;
        assert!(wait >= 1 && wait <= 86400);
        assert_eq!(reset_id(now + wait), reset_id(now) + 1);
        assert_eq!(reset_id(now + wait - 1), reset_id(now));
    }

    #[test]
    fn token_can_be_a_full_url() {
        let url = "https://uma.komoejoy.com/umamatch/events/task/?verify_token=abc123&game_id=6828";
        assert_eq!(normalize_token(url), "abc123");
        assert_eq!(normalize_token("  abc123  "), "abc123");
    }

    #[test]
    fn sdk_json_uses_access_token() {
        let (token, game_id) = user_from_json(br#"{"accessToken":"abc","gameId":"6828","userName":"x"}"#).unwrap();
        assert_eq!(token, "abc");
        assert_eq!(game_id.as_deref(), Some("6828"));

        let (token, game_id) = user_from_json(br#"{"accessToken":"abc","gameId":6828}"#).unwrap();
        assert_eq!(token, "abc");
        assert_eq!(game_id.as_deref(), Some("6828"));
        assert!(user_from_json(br#"{"userName":"x"}"#).is_none());
    }

    #[test]
    fn task_state_labels() {
        let task = |rewarded, completed, end| DailyTask {
            index: 1,
            task_id: String::new(),
            title: String::new(),
            is_completed: completed,
            is_rewarded: rewarded,
            is_end: end,
        };
        assert_eq!(task_state(&task(true, true, false)), "已領取");
        assert_eq!(task_state(&task(false, true, false)), "可領取");
        assert_eq!(task_state(&task(false, false, false)), "未完成");
        assert_eq!(task_state(&task(false, false, true)), "已結束");
    }
}
