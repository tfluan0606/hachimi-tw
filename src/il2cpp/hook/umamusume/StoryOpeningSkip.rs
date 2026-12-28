//! 育成開場劇情自動跳過（設定 `skip_training_opening`，預設關）。
//!
//! 做兩件事，都只在「遊戲自己標成育成開場」的那段劇情生效（`StoryViewController.get_IsPrologue`），
//! 首頁看主線／角色劇情、育成中的事件都不碰：
//!
//! 1. 開場劇情開始播放後呼叫 `StoryViewController.SkipStory()`（＝按右上「跳過」再確認）。
//!    `SkipStory` 一開頭就用 TimelineController，劇情還沒載好會丟例外，所以劇情畫面建立後每幀讀狀態，
//!    等 timeline 建好、還沒播完、frame 比第一次看到時多 15 以上（確定在播）才呼叫；最多等 45 秒。
//!    讀的欄位（2.30.5；之前是 0x168／0x80／0xc3）：StoryViewController +0x18 → +0x170＝TimelineController；
//!    TimelineController +0x88＝FrameCount、+0xcb＝IsFinished。對應的 getter 都是單純讀欄位，
//!    但 get_TimelineController 在 +0x18 為 null 時會丟例外，所以不呼叫、直接讀記憶體。
//!
//! 2. 開場劇情結束後的「事件縮短設定」框（`DialogSingleModeShortCutSetting`）不開，直接進下一步，
//!    效果等同照目前的設定按「決定」。遊戲的流程是 PushDialog(cb, …) → 使用者按決定 → 執行 cb；
//!    這裡把 cb 用 GC handle 留住、下一幀執行。拿不到 handle 才退回「開框後自動按決定」
//!    （`OnDecideSetting`：設定沒改就只關框、不送請求）。
//!    這個框另外只會從育成畫面下方的按鈕打開，那條路不受影響（只在偵測到開場後 3 分鐘內、且只攔一次）。

use std::os::raw::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use crate::{
    core::Hachimi,
    il2cpp::{
        api::{il2cpp_gchandle_free, il2cpp_gchandle_get_target, il2cpp_gchandle_new},
        symbols::{get_class, get_method_addr, Thread},
        types::*,
    },
};

const VIEW_STORY: i32 = 3000;
/// 等劇情開始播放的上限
const WAIT_SECS: u64 = 45;
/// frame 要比第一次看到時多這麼多才跳（約 0.5 秒，確定在播）
const ADVANCE_FRAMES: i32 = 15;
/// 偵測到開場後，這段時間內出現的事件縮短設定框才處理
const SHORTCUT_WINDOW_SECS: u64 = 180;
/// 退回「開框後自動按決定」時，等框建好的幀數上限
const SHORTCUT_MAX_TRIES: usize = 120;

/// 這段劇情是開場，還沒跳過
static OPENING: AtomicBool = AtomicBool::new(false);
/// 開場劇情的 StoryViewController（記下後開始每幀檢查）
static VC: AtomicUsize = AtomicUsize::new(0);
static SINCE: Mutex<Option<Instant>> = Mutex::new(None);
/// 第一次看到 timeline 時的 frame（-1＝還沒看到）
static FIRST_FRAME: AtomicI32 = AtomicI32::new(-1);

static IS_PROLOGUE_ADDR: AtomicUsize = AtomicUsize::new(0);
static SKIP_ADDR: AtomicUsize = AtomicUsize::new(0);

/// 偵測到開場的時間：之後的事件縮短設定框只處理一次
static SHORTCUT_ARMED: Mutex<Option<Instant>> = Mutex::new(None);
/// 不開框時留住的「下一步」cb（GC handle，0＝沒有）
static SKIP_CB: AtomicU32 = AtomicU32::new(0);
/// 退回開框時：要自動按決定的框
static SC_DLG: AtomicUsize = AtomicUsize::new(0);
static SC_TRIES: AtomicUsize = AtomicUsize::new(0);
static SC_DECIDE_ADDR: AtomicUsize = AtomicUsize::new(0);

fn enabled() -> bool {
    Hachimi::instance().config.load().skip_training_opening
}

unsafe fn rd(p: usize, off: usize) -> usize {
    if p == 0 { 0 } else { *((p + off) as *const usize) }
}

/// SceneManager.ChangeView 通知：離開劇情畫面就停止
pub fn on_view_changed(next: i32) {
    if next != VIEW_STORY {
        OPENING.store(false, Ordering::Release);
        VC.store(0, Ordering::Release);
    }
}

/// 劇情畫面建立：是育成開場就記下 StoryViewController、開始每幀檢查（只記第一次）
fn capture(this: *mut Il2CppObject) {
    let addr = IS_PROLOGUE_ADDR.load(Ordering::Acquire);
    if this.is_null() || addr == 0 || !enabled() || VC.load(Ordering::Acquire) != 0 {
        return;
    }
    let is_prologue: extern "C" fn(*mut Il2CppObject, *const c_void) -> bool = unsafe { std::mem::transmute(addr) };
    if !is_prologue(this, null_mut()) {
        return;
    }
    if VC.compare_exchange(0, this as usize, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        OPENING.store(true, Ordering::Release);
        *SHORTCUT_ARMED.lock().unwrap() = Some(Instant::now());
        *SINCE.lock().unwrap() = Some(Instant::now());
        FIRST_FRAME.store(-1, Ordering::Release);
        info!("育成開場劇情：等開始播放後自動跳過");
        Thread::main_thread().schedule(poll);
    }
}

fn poll() {
    let vc = VC.load(Ordering::Acquire);
    if vc == 0 || !OPENING.load(Ordering::Acquire) {
        return;
    }
    let waited = SINCE.lock().unwrap().map_or(0, |t| t.elapsed().as_secs());
    if waited >= WAIT_SECS || super::SceneManager::current_view_id() != VIEW_STORY {
        info!("{} 秒內沒等到開場劇情播放（或已離開劇情畫面），不跳過", waited);
        OPENING.store(false, Ordering::Release);
        return;
    }
    let tc = unsafe { rd(rd(vc, 0x18), 0x170) };
    let ready = tc != 0 && unsafe {
        let finished = *((tc + 0xcb) as *const u8) != 0;
        let frame = *((tc + 0x88) as *const i32);
        if FIRST_FRAME.load(Ordering::Acquire) < 0 {
            FIRST_FRAME.store(frame, Ordering::Release);
        }
        !finished && frame >= FIRST_FRAME.load(Ordering::Acquire) + ADVANCE_FRAMES
    };
    if !ready {
        Thread::main_thread().schedule(poll);
        return;
    }
    OPENING.store(false, Ordering::Release);
    let skip = SKIP_ADDR.load(Ordering::Acquire);
    if skip == 0 {
        return;
    }
    info!("跳過育成開場劇情");
    let f: extern "C" fn(usize, *const c_void) = unsafe { std::mem::transmute(skip) };
    f(vc, null_mut());
}

type BeginViewFn = extern "C" fn(this: *mut Il2CppObject, method: *const c_void);
extern "C" fn BeginView(this: *mut Il2CppObject, method: *const c_void) {
    get_orig_fn!(BeginView, BeginViewFn)(this, method);
    capture(this);
}

type OnLoadSuccessFn = extern "C" fn(this: *mut Il2CppObject, a: *mut c_void, b: *mut c_void, c: *mut c_void, method: *const c_void);
extern "C" fn OnLoadSuccess(this: *mut Il2CppObject, a: *mut c_void, b: *mut c_void, c: *mut c_void, method: *const c_void) {
    get_orig_fn!(OnLoadSuccess, OnLoadSuccessFn)(this, a, b, c, method);
    capture(this);
}

// —— 事件縮短設定框 ——

/// 開場後的時間窗內、而且還沒處理過
fn shortcut_armed() -> bool {
    SHORTCUT_ARMED.lock().unwrap().map_or(false, |t| t.elapsed().as_secs() < SHORTCUT_WINDOW_SECS)
}

/// 不開框：下一幀執行留住的 cb（System.Action：invoke_impl(+0x18)(invoke_impl_this(+0x40), method(+0x28))，同遊戲自己的呼叫方式）
fn run_skipped_cb() {
    let h = SKIP_CB.swap(0, Ordering::AcqRel);
    if h == 0 {
        return;
    }
    let obj = il2cpp_gchandle_get_target(h) as usize;
    if obj != 0 {
        unsafe {
            let invoke: extern "C" fn(usize, usize) = std::mem::transmute(*((obj + 0x18) as *const usize));
            invoke(*((obj + 0x40) as *const usize), *((obj + 0x28) as *const usize));
        }
    }
    il2cpp_gchandle_free(h);
}

// 靜態方法 PushDialog(System.Action cb, bool, bool)；參數與回傳都原樣轉發
type ShortCutPushFn = extern "C" fn(cb: usize, f1: usize, f2: usize, method: usize) -> usize;
extern "C" fn ShortCutPushDialog(cb: usize, f1: usize, f2: usize, method: usize) -> usize {
    if cb != 0 && shortcut_armed() && SKIP_CB.load(Ordering::Acquire) == 0 {
        let h = il2cpp_gchandle_new(cb as *mut Il2CppObject, false);
        if h != 0 {
            *SHORTCUT_ARMED.lock().unwrap() = None;
            SKIP_CB.store(h, Ordering::Release);
            info!("開場的事件縮短設定框：不開框，直接進下一步（照目前設定）");
            Thread::main_thread().schedule(run_skipped_cb);
            return 0;
        }
        // 拿不到 handle：照常開框，Setup 那邊會自動按決定
    }
    get_orig_fn!(ShortCutPushDialog, ShortCutPushFn)(cb, f1, f2, method)
}

/// 退回路徑：等框建好（同 DialogInnerBase.GetDialog 讀的欄位：this+0x20 → +0x28）後按「決定」
fn shortcut_decide() {
    let dlg = SC_DLG.load(Ordering::Acquire);
    let addr = SC_DECIDE_ADDR.load(Ordering::Acquire);
    if dlg == 0 || addr == 0 {
        return;
    }
    let dialog = unsafe { rd(rd(dlg, 0x20), 0x28) };
    if dialog == 0 {
        if SC_TRIES.fetch_add(1, Ordering::Relaxed) < SHORTCUT_MAX_TRIES {
            Thread::main_thread().schedule(shortcut_decide);
        } else {
            SC_DLG.store(0, Ordering::Release);
        }
        return;
    }
    SC_DLG.store(0, Ordering::Release);
    info!("開場的事件縮短設定框：自動按「決定」（照目前設定）");
    let f: extern "C" fn(usize, usize, *const c_void) = unsafe { std::mem::transmute(addr) };
    f(dlg, dialog, null_mut());
}

type ShortCutSetupFn = extern "C" fn(this: *mut Il2CppObject, a: *mut c_void, method: *const c_void);
extern "C" fn ShortCutSetup(this: *mut Il2CppObject, a: *mut c_void, method: *const c_void) {
    get_orig_fn!(ShortCutSetup, ShortCutSetupFn)(this, a, method);
    // 走到這裡＝框真的開了（PushDialog 那邊沒攔成）
    if !this.is_null() && SHORTCUT_ARMED.lock().unwrap().take().map_or(false, |t| t.elapsed().as_secs() < SHORTCUT_WINDOW_SECS) {
        SC_DLG.store(this as usize, Ordering::Release);
        SC_TRIES.store(0, Ordering::Relaxed);
        Thread::main_thread().schedule(shortcut_decide);
    }
}

pub fn init(umamusume: *const Il2CppImage) {
    get_class_or_return!(umamusume, Gallop, StoryViewController);
    let begin = get_method_addr(StoryViewController, c"BeginView", 0);
    let loaded = get_method_addr(StoryViewController, c"OnLoadSuccess", 3);
    let skip = get_method_addr(StoryViewController, c"SkipStory", 0);
    let is_prologue = get_method_addr(StoryViewController, c"get_IsPrologue", 0);
    if skip == 0 || is_prologue == 0 || (begin == 0 && loaded == 0) {
        error!(
            "找不到函式（BeginView={begin:#x} OnLoadSuccess={loaded:#x} SkipStory={skip:#x} get_IsPrologue={is_prologue:#x}），開場自動跳過不啟用"
        );
        return;
    }
    IS_PROLOGUE_ADDR.store(is_prologue, Ordering::Release);
    SKIP_ADDR.store(skip, Ordering::Release);
    if begin != 0 {
        new_hook!(begin, BeginView);
    }
    if loaded != 0 {
        new_hook!(loaded, OnLoadSuccess);
    }

    // 事件縮短設定框：找不到就只跳劇情、框照常出現
    if let Ok(sc) = get_class(umamusume, c"Gallop", c"DialogSingleModeShortCutSetting") {
        let push = get_method_addr(sc, c"PushDialog", 3);
        let setup = get_method_addr(sc, c"Setup", 1);
        let decide = get_method_addr(sc, c"OnDecideSetting", 1);
        if push != 0 {
            new_hook!(push, ShortCutPushDialog);
        }
        if setup != 0 && decide != 0 {
            SC_DECIDE_ADDR.store(decide, Ordering::Release);
            new_hook!(setup, ShortCutSetup);
        }
    }
}
