//! 劇情活動 BINGO 轉盤：跳過轉盤動畫與結算彈窗（設定 `skip_roulette_animation`，預設關）。
//!
//! 保留使用者自己點「開始」與「換頁」的操控，**完全不改動** `StoryEventRouletteExecRequest` 與
//! `StoryEventRouletteChangeSheetRequest` 的送出時機與內容，只在伺服器回傳後跳過冗長的演出與彈窗：
//!
//! 1. `RouletteDerbyViewController.ChangeState(state, isSkip)`：
//!    - 伺服器回應 `SendExecApi` 後，遊戲呼叫 `ChangeState(4)` 開始轉盤動畫、獎勵彈窗與賓果連線演出。
//!      攔截後先查 `WorkRouletteDerbyData.NeedChangeSheet`：
//!      - 若本張賓果卡尚未全清（`false`），直接導向 State `20`（執行原生的 `AddAlreadyGotOrderList`
//!        與 `ClearTempInfo` 清理），再自動走 State `23` 更新迷你賓果卡蓋章與按鈕狀態，回到待機（State `2 → 3`）。
//!      - 若本張賓果卡已全部完成（`true`），直接導向 State `19`，只跳一次「賓果卡完成，前往下一張」視窗讓玩家按確認。
//!    - State `21`（保底提示框）與 State `22`（連續轉盤停止提示框）直接導向 State `23` 回到待機。
//!
//! 2. `DialogRouletteBingoSheetChangeConfirm.Open(before, after, onClick, onClose)`：
//!    - 換頁請求完成後原本會再彈一次「已切換至第 N 張賓果卡」確認框；跳過開框，改在下一幀執行
//!      `onClick` / `onClose` 回呼，讓畫面直接刷新為新賓果卡。

use std::os::raw::c_void;
use std::sync::Mutex;

use crate::{
    core::Hachimi,
    il2cpp::{
        api::{il2cpp_gchandle_free, il2cpp_gchandle_get_target, il2cpp_gchandle_new},
        symbols::{get_class, get_method_addr, Thread},
        types::*,
    },
};

use super::WorkDataManager;

const STATE_START_SPIN: i32 = 4;
const STATE_SHEET_CHANGE: i32 = 19;
const STATE_POST_SPIN_CLEANUP: i32 = 20;
const STATE_RELIEF_DIALOG: i32 = 21;
const STATE_CONTINUOUS_STOP_DIALOG: i32 = 22;
const STATE_FINISH_TO_READY: i32 = 23;

/// 等待在下一幀執行的 `DialogRouletteBingoSheetChangeConfirm` 回呼（GC handle: `(on_click, on_close)`）
static PENDING_CONFIRM_CBS: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());

fn enabled() -> bool {
    Hachimi::instance().config.load().skip_roulette_animation
}

/// 呼叫 C# `System.Action`（`invoke_impl(+0x18)(invoke_impl_this(+0x40), method(+0x28))`，同遊戲內呼叫方式）
unsafe fn invoke_action_handle(handle: u32) {
    if handle == 0 {
        return;
    }
    let obj = il2cpp_gchandle_get_target(handle) as usize;
    if obj != 0 {
        let invoke_impl = *((obj + 0x18) as *const usize);
        if invoke_impl != 0 {
            let invoke: extern "C" fn(usize, usize) = std::mem::transmute(invoke_impl);
            invoke(*((obj + 0x40) as *const usize), *((obj + 0x28) as *const usize));
        }
    }
    il2cpp_gchandle_free(handle);
}

fn drain_confirm_callbacks() {
    let items: Vec<(u32, u32)> = {
        let mut q = PENDING_CONFIRM_CBS.lock().unwrap();
        std::mem::take(&mut *q)
    };
    for (on_click, on_close) in items {
        unsafe {
            invoke_action_handle(on_click);
            invoke_action_handle(on_close);
        }
    }
}

type ChangeStateFn = extern "C" fn(this: *mut Il2CppObject, state: i32, is_skip: bool, method: *const c_void);
extern "C" fn ChangeState(this: *mut Il2CppObject, state: i32, is_skip: bool, method: *const c_void) {
    let mut target_state = state;
    if enabled() {
        match state {
            STATE_START_SPIN => {
                match WorkDataManager::roulette_need_change_sheet() {
                    Some(need_change) => {
                        target_state = if need_change {
                            STATE_SHEET_CHANGE
                        } else {
                            STATE_POST_SPIN_CLEANUP
                        };
                        info!(
                            "[RouletteFastSkip] ChangeState(4) -> {} (need_change_sheet={})",
                            target_state, need_change
                        );
                    }
                    None => {
                        warn!("[RouletteFastSkip] 無法讀取 WorkRouletteDerbyData.NeedChangeSheet，保留原狀 state=4");
                    }
                }
            }
            STATE_RELIEF_DIALOG | STATE_CONTINUOUS_STOP_DIALOG => {
                target_state = STATE_FINISH_TO_READY;
                info!("[RouletteFastSkip] ChangeState({}) -> {}", state, target_state);
            }
            _ => {}
        }
    } else if state == STATE_START_SPIN {
        info!("[RouletteFastSkip] 偵測到轉盤開始 (state=4)，但 skip_roulette_animation 目前為關閉");
    }
    get_orig_fn!(ChangeState, ChangeStateFn)(this, target_state, is_skip, method);
}

type SheetChangeConfirmOpenFn = extern "C" fn(
    before_sheet_num: i32,
    after_sheet_num: i32,
    on_click: *mut Il2CppObject,
    on_close: *mut Il2CppObject,
    method: *const c_void,
);
extern "C" fn SheetChangeConfirmOpen(
    before_sheet_num: i32,
    after_sheet_num: i32,
    on_click: *mut Il2CppObject,
    on_close: *mut Il2CppObject,
    method: *const c_void,
) {
    if enabled() {
        let h_click = if on_click.is_null() {
            0
        } else {
            il2cpp_gchandle_new(on_click, false)
        };
        let h_close = if on_close.is_null() {
            0
        } else {
            il2cpp_gchandle_new(on_close, false)
        };

        let click_ok = on_click.is_null() || h_click != 0;
        let close_ok = on_close.is_null() || h_close != 0;
        if click_ok && close_ok {
            info!(
                "[RouletteFastSkip] 略過賓果卡切換完成彈窗 ({} -> {})",
                before_sheet_num, after_sheet_num
            );
            if h_click != 0 || h_close != 0 {
                PENDING_CONFIRM_CBS.lock().unwrap().push((h_click, h_close));
                Thread::main_thread().schedule(drain_confirm_callbacks);
            }
            return;
        }
        // GC handle 取得失敗：釋放已取得的 handle 並退回正常開框
        if h_click != 0 {
            il2cpp_gchandle_free(h_click);
        }
        if h_close != 0 {
            il2cpp_gchandle_free(h_close);
        }
    }
    get_orig_fn!(SheetChangeConfirmOpen, SheetChangeConfirmOpenFn)(
        before_sheet_num,
        after_sheet_num,
        on_click,
        on_close,
        method,
    );
}

pub fn init(umamusume: *const Il2CppImage) {
    if let Ok(vc) = get_class(umamusume, c"Gallop", c"RouletteDerbyViewController") {
        let change_state = get_method_addr(vc, c"ChangeState", 2);
        if change_state != 0 {
            new_hook!(change_state, ChangeState);
        } else {
            warn!("[RouletteFastSkip] 找不到 RouletteDerbyViewController.ChangeState(2)");
        }
    } else {
        warn!("[RouletteFastSkip] 找不到 Gallop.RouletteDerbyViewController");
    }

    if let Ok(confirm_dlg) = get_class(umamusume, c"Gallop", c"DialogRouletteBingoSheetChangeConfirm") {
        let open = get_method_addr(confirm_dlg, c"Open", 4);
        if open != 0 {
            new_hook!(open, SheetChangeConfirmOpen);
        } else {
            warn!("[RouletteFastSkip] 找不到 DialogRouletteBingoSheetChangeConfirm.Open(4)");
        }
    } else {
        warn!("[RouletteFastSkip] 找不到 Gallop.DialogRouletteBingoSheetChangeConfirm");
    }
}
