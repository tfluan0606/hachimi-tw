//! 育成結算「評價分數排行更新」對話框（評價進這隻馬前 3 高時跳出來）。
//!
//! UI 動畫加速（config.ui_animation_scale，例如 10 倍）時，開場動畫的回呼鏈會斷掉，`ShowNextButton` 沒被呼叫，
//! 「下一步」按鈕不出現、只能重開遊戲（2026-11-29 user 回報）。
//! 1. 對話框開著的期間暫停 UI 動畫加速（TweenManager 讀 `PAUSE_UI_SPEED`），讓動畫照原速跑完、按鈕照原流程出現。
//! 2. 保險：開啟 8 秒後按鈕還沒出現，就主動呼叫 `ShowNextButton`。
//! 3. 30 秒後不管怎樣都恢復加速（避免對話框走別的路徑關掉、加速一直停著）。

use std::os::raw::c_void;
use std::ptr::null;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

use crate::il2cpp::{symbols::get_method_addr, types::*};

/// 對話框開著：UI 動畫加速暫停
pub static PAUSE_UI_SPEED: AtomicBool = AtomicBool::new(false);
static DIALOG: AtomicUsize = AtomicUsize::new(0);
static OPENED_MS: AtomicI64 = AtomicI64::new(0);
static BUTTON_SHOWN: AtomicBool = AtomicBool::new(false);
static SHOW_NEXT_ADDR: AtomicUsize = AtomicUsize::new(0);

const FORCE_BUTTON_MS: i64 = 8_000;
const RESUME_MS: i64 = 30_000;

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

type ShowNextButtonFn = extern "C" fn(this: *mut Il2CppObject, method: *const c_void);

/// TweenManager.Update 每次呼叫（Unity 主執行緒）：到時間就補按鈕／恢復加速
pub fn tick() {
    if !PAUSE_UI_SPEED.load(Ordering::Acquire) {
        return;
    }
    let el = now_ms() - OPENED_MS.load(Ordering::Acquire);
    if el > RESUME_MS {
        PAUSE_UI_SPEED.store(false, Ordering::Release);
        DIALOG.store(0, Ordering::Release);
        info!("[RankScoreRanking] 30 秒到，恢復 UI 動畫加速");
        return;
    }
    let dlg = DIALOG.load(Ordering::Acquire);
    let addr = SHOW_NEXT_ADDR.load(Ordering::Acquire);
    if el > FORCE_BUTTON_MS && dlg != 0 && addr != 0 && !BUTTON_SHOWN.swap(true, Ordering::AcqRel) {
        warn!("[RankScoreRanking] 開啟 {} ms 後「下一步」按鈕還沒出現，主動呼叫 ShowNextButton", el);
        let f: ShowNextButtonFn = unsafe { std::mem::transmute(addr) };
        f(dlg as *mut Il2CppObject, null());
    }
}

type InitializeFn = extern "C" fn(this: *mut Il2CppObject, a: *mut Il2CppObject, b: *mut Il2CppObject, method: *const c_void);
extern "C" fn Initialize(this: *mut Il2CppObject, a: *mut Il2CppObject, b: *mut Il2CppObject, method: *const c_void) {
    DIALOG.store(this as usize, Ordering::Release);
    OPENED_MS.store(now_ms(), Ordering::Release);
    BUTTON_SHOWN.store(false, Ordering::Release);
    PAUSE_UI_SPEED.store(true, Ordering::Release);
    info!("[RankScoreRanking] 對話框開啟，暫停 UI 動畫加速");
    get_orig_fn!(Initialize, InitializeFn)(this, a, b, method);
}

extern "C" fn ShowNextButton(this: *mut Il2CppObject, method: *const c_void) {
    BUTTON_SHOWN.store(true, Ordering::Release);
    info!("[RankScoreRanking] ShowNextButton");
    get_orig_fn!(ShowNextButton, ShowNextButtonFn)(this, method);
}

type PlayCloseFn = extern "C" fn(this: *mut Il2CppObject, method: *const c_void);
extern "C" fn PlayClose(this: *mut Il2CppObject, method: *const c_void) {
    PAUSE_UI_SPEED.store(false, Ordering::Release);
    DIALOG.store(0, Ordering::Release);
    info!("[RankScoreRanking] 關閉，恢復 UI 動畫加速");
    get_orig_fn!(PlayClose, PlayCloseFn)(this, method);
}

pub fn init(umamusume: *const Il2CppImage) {
    get_class_or_return!(umamusume, Gallop, DialogSingleModeResultUpdateRankScoreRanking);

    let init_addr = get_method_addr(DialogSingleModeResultUpdateRankScoreRanking, c"Initialize", 2);
    let show_addr = get_method_addr(DialogSingleModeResultUpdateRankScoreRanking, c"ShowNextButton", 0);
    let close_addr = get_method_addr(DialogSingleModeResultUpdateRankScoreRanking, c"PlayClose", 0);

    new_hook!(init_addr, Initialize);
    new_hook!(show_addr, ShowNextButton);
    new_hook!(close_addr, PlayClose);
    // 補按鈕呼叫遊戲的 ShowNextButton（位址已被 hook，會經過上面的 ShowNextButton 再進原函式）
    SHOW_NEXT_ADDR.store(show_addr, Ordering::Release);
}
