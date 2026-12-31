//! 因子卡片：把攔到的 `trained_chara` 資料畫成一張 PNG（版面同種馬資料庫網站）。
//!
//! - 資料來源：[`super::api_packet::capture_response`] 每解出一包 response 就丟過來，
//!   我們把裡面的 `trained_chara_array` / `trained_chara` 收下來（以 trained_chara_id 累積）。
//! - 繪圖：`factor-card` crate（`crates/factor-card`，離線工具與這裡共用同一份排版碼）。
//! - 立繪：跟網站同一個圖源，抓過就快取在 `<data>/factor_card/portraits/`。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Mutex;

use factor_card::{data::CardData, Extras, render::Portrait, Fonts, Maps, Theme};
use once_cell::sync::Lazy;
use serde_json::Value;

use super::{Error, Hachimi};

/// 已攔到的練成角色，key = trained_chara_id
static TRAINED: Lazy<Mutex<HashMap<i64, Value>>> = Lazy::new(|| Mutex::new(HashMap::new()));
/// `TRAINED` 每變動一次就 +1（馬娘篩選看這個決定要不要重建索引）
static TRAINED_GENERATION: AtomicU64 = AtomicU64::new(0);

static MAPS: Lazy<Maps> = Lazy::new(Maps::bundled);
/// 卡片正中央的 ASKR 浮水印
static WATERMARK: Lazy<Option<Portrait>> =
    Lazy::new(|| decode_png(include_bytes!("../../assets/ASKRNB_ver2.png")).ok());
static FONTS: Lazy<Result<Fonts, String>> = Lazy::new(Fonts::system);

fn err(msg: impl Into<String>) -> Error {
    Error::RuntimeError(msg.into())
}

/// 卡片主題：預設暗色，可在選單切換（初值取自 config 的 `factor_card_light_theme`）
static LIGHT_THEME: Lazy<AtomicBool> =
    Lazy::new(|| AtomicBool::new(Hachimi::instance().config.load().factor_card_light_theme));

pub fn light_theme() -> bool {
    LIGHT_THEME.load(Ordering::Relaxed)
}

pub fn set_light_theme(light: bool) {
    LIGHT_THEME.store(light, Ordering::Relaxed);
    update_config(|c| c.factor_card_light_theme = light);
}

/// 卡片輸出資料夾：config 有設就用它，否則 `<data>/factor_card`
pub fn output_dir() -> PathBuf {
    let configured = Hachimi::instance().config.load().factor_card_output_dir.clone();
    match configured {
        Some(dir) if !dir.trim().is_empty() => PathBuf::from(dir),
        _ => Hachimi::instance().get_data_path("factor_card"),
    }
}

pub fn set_output_dir(dir: &str) {
    let value = if dir.trim().is_empty() { None } else { Some(dir.trim().to_owned()) };
    update_config(|c| c.factor_card_output_dir = value.clone());
}

/// 改一項設定。走 settings：記憶體裡的 config 也要更新（以前只寫檔，改輸出位置要重開才生效）。
fn update_config(f: impl FnOnce(&mut super::hachimi::Config)) {
    super::settings::update(f);
}

/// 玩家的追蹤者數（好友頁 API 才會帶）
static FOLLOWER_NUM: AtomicI64 = AtomicI64::new(-1);

/// 從一包已解碼的 response 收集練成角色資料（順便撿玩家的追蹤者數）。
pub fn store_response(json: &Value) {
    let Some(data) = json.get("data") else { return };
    if let Some(n) = data.get("follower_num").and_then(|v| v.as_i64()) {
        FOLLOWER_NUM.store(n, Ordering::Relaxed);
    }
    let mut found: Vec<&Value> = Vec::new();
    // 育成結束的回應把整份包包放在 data.single_mode_finish_common.trained_chara（陣列，各劇本共用這個容器），
    // 所以不用進包包也收得到。只多看這一個容器：別的巢狀容器（例如開始育成的
    // single_mode_start_common.add_trained_chara_array）放的可能是別人的馬，編號會跟自己的撞。
    for src in [Some(data), data.get("single_mode_finish_common")].into_iter().flatten() {
        // add_trained_chara_array：育成剛結束、新進包包的那隻
        for key in ["trained_chara_array", "add_trained_chara_array"] {
            if let Some(arr) = src.get(key).and_then(|v| v.as_array()) {
                found.extend(arr.iter());
            }
        }
        // trained_chara：單隻（物件）或整份（陣列；登入的回應、育成結束的回應）
        match src.get("trained_chara") {
            Some(Value::Array(arr)) => found.extend(arr.iter()),
            Some(one @ Value::Object(_)) => found.push(one),
            _ => {}
        }
    }
    if found.is_empty() {
        return;
    }

    let mut store = TRAINED.lock().unwrap();
    let before = store.len();
    for e in found {
        // 只收有因子資料的（有些 endpoint 只回精簡欄位）
        if e.get("factor_info_array").is_none() {
            continue;
        }
        if let Some(id) = e.get("trained_chara_id").and_then(|v| v.as_i64()) {
            store.insert(id, e.clone());
        }
    }
    TRAINED_GENERATION.fetch_add(1, Ordering::Relaxed);
    if store.len() != before {
        info!("[factor_card] 已收集 {} 隻練成角色", store.len());
    }
}

/// 收集到的練成角色變動次數（馬娘篩選用來判斷要不要重建索引）
pub fn trained_generation() -> u64 {
    TRAINED_GENERATION.load(Ordering::Relaxed)
}

/// 對收集到的全部練成角色跑 `f`（會鎖住收集表，`f` 裡別做太久的事）
pub fn with_trained<R>(f: impl FnOnce(&HashMap<i64, Value>) -> R) -> R {
    f(&TRAINED.lock().unwrap())
}

/// 因子、卡片名稱等靜態對照表
pub fn maps() -> &'static Maps {
    &MAPS
}

/// 目前收集到的練成角色數量（給選單顯示用）
pub fn stored_count() -> usize {
    TRAINED.lock().unwrap().len()
}

/// 使用者最後點開詳細視窗的那隻（0 = 還沒點過）。
/// 由 `DialogTrainedCharacterDetail` hook 寫入。
static LAST_VIEWED: AtomicI64 = AtomicI64::new(0);

pub fn set_last_viewed(trained_chara_id: i64) {
    if LAST_VIEWED.swap(trained_chara_id, Ordering::Relaxed) != trained_chara_id {
        info!("[factor_card] 目前檢視的練成角色 trained_chara_id={trained_chara_id}");
    }
}

/// 目前鎖定的截圖目標（給選單顯示用）：最後點開的那隻的名字
pub fn last_viewed_label() -> Option<String> {
    let id = LAST_VIEWED.load(Ordering::Relaxed);
    if id == 0 {
        return None;
    }
    let store = TRAINED.lock().unwrap();
    let name = store
        .get(&id)
        .and_then(|e| e.get("card_id").and_then(|v| v.as_i64()))
        .map(|cid| MAPS.card_name(cid))
        .unwrap_or_else(|| "（資料尚未攔到）".to_owned());
    Some(format!("{name} #{id}"))
}

/// 畫卡片前的準備：取資料、排版用的內容、立繪（沒快取的會下載）、字型、主題、輸出資料夾。
///
/// `trained_chara_id` 為 `None` 時取「使用者最後點開詳細視窗的那隻」。
fn prepare(trained_chara_id: Option<i64>) -> Result<(CardData, HashMap<i64, Portrait>, &'static Fonts, Theme, PathBuf), Error> {
    let target = trained_chara_id.or_else(|| match LAST_VIEWED.load(Ordering::Relaxed) {
        0 => None,
        id => Some(id),
    });
    let entry = {
        let store = TRAINED.lock().unwrap();
        let id = target.ok_or_else(|| err("還沒點開任何一隻馬，請先在遊戲裡點開想截圖的那隻的詳細視窗"))?;
        store.get(&id).cloned().ok_or_else(|| {
            err(format!("有點開 #{id}，但還沒攔到牠的因子資料（已收集 {} 隻）", store.len()))
        })?
    };

    let fonts = FONTS.as_ref().map_err(|e| err(format!("字型載入失敗：{e}")))?;
    let extras = Extras {
        follower_num: match FOLLOWER_NUM.load(Ordering::Relaxed) {
            -1 => None,
            n => Some(n),
        },
        // 遊戲內這條路攔到的是完整的 trained_chara（含 race_result_list），
        // 交給 factor-card 自己算即可。網站那條資料流沒有勝鞍資訊才需要外面算好餵進來。
        g1_wins: None,
        // 支援卡那行是網站詳細卡才有的東西；在遊戲裡本來就看得到，卡片不畫。
        ..Default::default()
    };
    let data = CardData::from_trained_chara_with(&entry, &MAPS, extras);

    let dir = output_dir();
    std::fs::create_dir_all(&dir).map_err(|e| err(format!("建立資料夾失敗：{e}")))?;

    let mut portraits = HashMap::new();
    for b in &data.blocks {
        if let Some(cid) = b.card_id {
            match portrait(&dir, cid) {
                Ok(p) => {
                    portraits.insert(cid, p);
                }
                Err(e) => warn!("[factor_card] 立繪 {cid} 取得失敗：{e}"),
            }
        }
    }

    let theme = if light_theme() { Theme::Light } else { Theme::Dark };
    Ok((data, portraits, fonts, theme, dir))
}

/// 畫出一張因子卡片，回傳存檔路徑。
///
/// `trained_chara_id` 為 `None` 時取「使用者最後點開詳細視窗的那隻」。
pub fn capture(trained_chara_id: Option<i64>) -> Result<PathBuf, Error> {
    let (data, portraits, fonts, theme, dir) = prepare(trained_chara_id)?;
    let pixmap = factor_card::render(&data, &portraits, fonts, 2.0, theme, WATERMARK.as_ref());
    let path = dir.join(format!("{}_{}.png", data.trained_chara_id, sanitize(&data.name)));
    pixmap.save_png(&path).map_err(|e| err(format!("存檔失敗：{e}")))?;
    info!("[factor_card] 已輸出 {}", path.display());
    Ok(path)
}

/// 畫好的卡片（給介面直接顯示用，不存檔）：預乘 alpha 的 RGBA
pub struct CardImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// 畫的時候用的像素倍率（顯示尺寸＝像素 ÷ 這個值）
    pub scale: f32,
}

/// 畫一張因子卡片給介面顯示。`max_side`＝介面能吃的材質邊長上限，超過就縮小倍率重畫。
pub fn preview(trained_chara_id: i64, max_side: usize) -> Result<CardImage, Error> {
    let (data, portraits, fonts, theme, _) = prepare(Some(trained_chara_id))?;
    let max_side = max_side.max(256) as f32;
    let mut scale = (2.0f32).min((max_side - 1.0) / factor_card::DEFAULT_CARD_W);
    let mut pixmap = factor_card::render(&data, &portraits, fonts, scale, theme, WATERMARK.as_ref());
    // 寬度已經照上限算過；白因子很多的卡片可能是高度超過
    if pixmap.height() as f32 > max_side {
        scale *= (max_side - 1.0) / pixmap.height() as f32;
        pixmap = factor_card::render(&data, &portraits, fonts, scale, theme, WATERMARK.as_ref());
    }
    Ok(CardImage { width: pixmap.width(), height: pixmap.height(), rgba: pixmap.data().to_vec(), scale })
}

/// 檔名安全化（Windows 不接受 `[]` 以外的一些字元，順手把空白也換掉）
fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| if r#"\/:*?"<>| "#.contains(c) { '_' } else { c })
        .collect()
}

const PORTRAIT_URL: &str = "https://img.dobometools.work/chara";

/// 取立繪：先看快取，沒有才下載。
fn portrait(dir: &std::path::Path, card_id: i64) -> Result<Portrait, Error> {
    let cache_dir = dir.join("portraits");
    std::fs::create_dir_all(&cache_dir).map_err(|e| err(e.to_string()))?;
    let path = cache_dir.join(format!("{card_id}.png"));

    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(_) => {
            let resp = crate::core::http::agent().get(&format!("{PORTRAIT_URL}/{card_id}.png"))
                .call()
                .map_err(|e| err(format!("下載失敗：{e}")))?;
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut resp.into_reader(), &mut buf)
                .map_err(|e| err(e.to_string()))?;
            _ = std::fs::write(&path, &buf);
            buf
        }
    };
    decode_png(&bytes)
}

fn decode_png(bytes: &[u8]) -> Result<Portrait, Error> {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().map_err(|e| err(e.to_string()))?;
    let mut raw = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut raw).map_err(|e| err(e.to_string()))?;
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw[..info.buffer_size()].to_vec(),
        png::ColorType::Rgb => raw[..info.buffer_size()]
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        other => return Err(err(format!("未支援的立繪色彩格式 {other:?}"))),
    };
    Ok(Portrait { width: info.width, height: info.height, rgba })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 育成結束的回應：整份包包在 single_mode_finish_common.trained_chara（陣列）
    #[test]
    fn collects_finish_response() {
        let one = |id: i64| json!({"trained_chara_id": id, "card_id": 100101, "factor_info_array": []});
        store_response(&json!({"data": {"single_mode_finish_common": {"trained_chara_id": 900003, "trained_chara": [one(900001), one(900002), one(900003)]}}}));
        // 別的巢狀容器不收（可能是別人的馬）
        store_response(&json!({"data": {"single_mode_start_common": {"add_trained_chara_array": [one(900004)]}}}));
        // 最上層的單隻、整份照舊
        store_response(&json!({"data": {"trained_chara": one(900005), "trained_chara_array": [one(900006)]}}));
        with_trained(|all| {
            for id in [900001, 900002, 900003, 900005, 900006] {
                assert!(all.contains_key(&id), "{id}");
            }
            assert!(!all.contains_key(&900004));
        });
    }
}
