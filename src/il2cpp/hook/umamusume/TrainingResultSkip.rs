//! 育成結果畫面：選完因子後直接到「完成」對話框（設定 `skip_training_result`，預設關）。
//!
//! 結果畫面是 `SingleModeResultSequence` 照 `Step` 列舉一步一步走的，每一步是一個協程，
//! `StartStep(step)` 停掉上一步、開始這一步，`Next()` 就是 `StartStep(目前 + 1)`。
//! 過關特效、評價、選因子（送出育成結束請求）之後是：
//!
//! - `WaitTrainedDialog`：收掉評價／因子視窗、顯示育成完成的角色頁，等玩家按「下一步」。
//! - 接著一連串只負責顯示的頁面與提示框：評價紀錄更新、劇本紀錄更新、出賽紀錄、訓練員狀態（粉絲數等）、
//!   支援卡經驗與道具、難度獎勵、活動點數與量表演出、因子研究、追蹤訓練員、限定商店、挑戰賽。
//!   這些都不送請求（追蹤訓練員那一步只有在玩家決定追蹤時才送）；育成結束拿到的東西在請求回來時就已經入帳。
//! - `ShowFinishDialog`：「回首頁／再育成」的完成對話框。
//!
//! 這裡做兩件事：
//!
//! 1. `WaitTrainedDialog` 這一步的協程跑完時，替玩家按角色頁的「下一步」
//!    （`SingleModeResultContentBase.OnClickNext`：收起按鈕、關掉這一頁、執行它的 onClose）。
//!    這一步本身不能跳：評價／因子視窗是它收掉的，後面活動用的資源也是它準備的。
//! 2. `StartStep` 收到 `WaitTrainedDialog` 和 `ShowFinishDialog` 之間的步驟時，改成直接開始 `ShowFinishDialog`。
//!
//! 完成對話框之後的步驟（新劇情開放通知、前往活動頁的詢問）不動。
//! 新手教學中不啟用（教學的結果畫面中途會轉去別的劇情）。
//! 步驟編號在啟動時從 `Step` 列舉讀名字對應的值，遊戲改版插入新步驟也對得上；任何一個找不到就整個不啟用。

use std::ffi::CStr;
use std::os::raw::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

use crate::{
    core::Hachimi,
    il2cpp::{
        api::{
            il2cpp_class_get_field_from_name, il2cpp_class_get_fields, il2cpp_class_get_nested_types, il2cpp_field_get_flags,
            il2cpp_field_get_name, il2cpp_field_get_offset, il2cpp_field_static_get_value, il2cpp_runtime_class_init,
        },
        symbols::{find_nested_class, get_class, get_method_addr},
        types::*,
    },
};

/// `Step.WaitTrainedDialog`、`Step.ShowFinishDialog` 的值（-1＝沒找到，不啟用）
static STEP_WAIT_TRAINED: AtomicI32 = AtomicI32::new(-1);
static STEP_FINISH_DIALOG: AtomicI32 = AtomicI32::new(-1);

/// 流程物件的 `_step`、`_sequenceParts`；`_sequenceParts` 裡的角色頁；協程物件的狀態與流程物件
static OFF_STEP: AtomicUsize = AtomicUsize::new(0);
static OFF_PARTS: AtomicUsize = AtomicUsize::new(0);
static OFF_DETAIL: AtomicUsize = AtomicUsize::new(0);
static OFF_ON_CLOSE: AtomicUsize = AtomicUsize::new(0);
static OFF_ITER_STATE: AtomicUsize = AtomicUsize::new(0);
static OFF_ITER_THIS: AtomicUsize = AtomicUsize::new(0);

static ON_CLICK_NEXT_ADDR: AtomicUsize = AtomicUsize::new(0);
static IS_TUTORIAL_ADDR: AtomicUsize = AtomicUsize::new(0);
static TUTORIAL_CLASS: AtomicUsize = AtomicUsize::new(0);
static TUTORIAL_CLASS_READY: AtomicBool = AtomicBool::new(false);

fn is_tutorial() -> bool {
    let addr = IS_TUTORIAL_ADDR.load(Ordering::Acquire);
    let class = TUTORIAL_CLASS.load(Ordering::Acquire);
    if addr == 0 || class == 0 {
        return false;
    }
    if !TUTORIAL_CLASS_READY.swap(true, Ordering::AcqRel) {
        il2cpp_runtime_class_init(class as *mut Il2CppClass);
    }
    let f: extern "C" fn(*const c_void) -> bool = unsafe { std::mem::transmute(addr) };
    f(null_mut())
}

fn active() -> bool {
    STEP_WAIT_TRAINED.load(Ordering::Acquire) >= 0
        && Hachimi::instance().config.load().skip_training_result
        && !is_tutorial()
}

unsafe fn rd(p: usize, off: usize) -> usize {
    if p == 0 { 0 } else { *((p + off) as *const usize) }
}

type StartStepFn = extern "C" fn(this: *mut Il2CppObject, step: i32, method: *const c_void);
extern "C" fn StartStep(this: *mut Il2CppObject, step: i32, method: *const c_void) {
    let wait = STEP_WAIT_TRAINED.load(Ordering::Acquire);
    let finish = STEP_FINISH_DIALOG.load(Ordering::Acquire);
    let mut target = step;
    if wait >= 0 && step > wait && step < finish && active() {
        info!("[TrainingResultSkip] 結果畫面步驟 {} → 直接到完成對話框（{}）", step, finish);
        target = finish;
    }
    get_orig_fn!(StartStep, StartStepFn)(this, target, method);
}

/// `WaitTrainedDialog` 的協程：跑完（從執行中變成回傳 false）就替玩家按角色頁的「下一步」。
/// 遊戲自己別的步驟也是在協程裡直接呼叫 `Next()` 換下一步，這裡做的是同一件事。
type MoveNextFn = extern "C" fn(this: *mut Il2CppObject, method: *const c_void) -> bool;
extern "C" fn WaitTrainedDialog_MoveNext(this: *mut Il2CppObject, method: *const c_void) -> bool {
    let prev_state = unsafe { *((this as usize + OFF_ITER_STATE.load(Ordering::Acquire)) as *const i32) };
    let more = get_orig_fn!(WaitTrainedDialog_MoveNext, MoveNextFn)(this, method);
    if !more && prev_state >= 0 && active() {
        close_trained_page(unsafe { rd(this as usize, OFF_ITER_THIS.load(Ordering::Acquire)) });
    }
    more
}

fn close_trained_page(seq: usize) {
    if seq == 0 {
        return;
    }
    let step = unsafe { *((seq + OFF_STEP.load(Ordering::Acquire)) as *const i32) };
    if step != STEP_WAIT_TRAINED.load(Ordering::Acquire) {
        return;
    }
    let page = unsafe { rd(rd(seq, OFF_PARTS.load(Ordering::Acquire)), OFF_DETAIL.load(Ordering::Acquire)) };
    // 這一頁沒有接「關掉之後做什麼」就不碰（按了只會把頁面收掉、流程不會前進）
    if page == 0 || unsafe { rd(page, OFF_ON_CLOSE.load(Ordering::Acquire)) } == 0 {
        warn!("[TrainingResultSkip] 育成完成角色頁還沒準備好（page={:#x}），這一頁請手動按下一步", page);
        return;
    }
    info!("[TrainingResultSkip] 育成完成角色頁：自動按下一步");
    let f: extern "C" fn(*mut Il2CppObject, *const c_void) = unsafe { std::mem::transmute(ON_CLICK_NEXT_ADDR.load(Ordering::Acquire)) };
    f(page as *mut Il2CppObject, null_mut());
}

fn enum_value(class: *mut Il2CppClass, name: &str) -> Option<i32> {
    const FIELD_ATTRIBUTE_LITERAL: i32 = 0x0040;
    let mut iter: *mut c_void = null_mut();
    loop {
        let field = il2cpp_class_get_fields(class, &mut iter);
        if field.is_null() {
            return None;
        }
        if il2cpp_field_get_flags(field) & FIELD_ATTRIBUTE_LITERAL == 0 {
            continue;
        }
        if unsafe { CStr::from_ptr(il2cpp_field_get_name(field)) }.to_bytes() == name.as_bytes() {
            let mut value: i32 = 0;
            il2cpp_field_static_get_value(field, &mut value as *mut i32 as *mut c_void);
            return Some(value);
        }
    }
}

/// 編譯器幫協程產生的類別，名字後面的編號每版可能不同，用開頭比對
fn find_nested_by_prefix(class: *mut Il2CppClass, prefix: &str) -> Option<*mut Il2CppClass> {
    let mut iter: *mut c_void = null_mut();
    loop {
        let nested = il2cpp_class_get_nested_types(class, &mut iter);
        if nested.is_null() {
            return None;
        }
        if unsafe { CStr::from_ptr((*nested).name) }.to_bytes().starts_with(prefix.as_bytes()) {
            return Some(nested);
        }
    }
}

fn field_offset(class: *mut Il2CppClass, name: &CStr) -> usize {
    let field = il2cpp_class_get_field_from_name(class, name.as_ptr());
    if field.is_null() { 0 } else { il2cpp_field_get_offset(field) }
}

pub fn init(umamusume: *const Il2CppImage) {
    let Ok(seq) = get_class(umamusume, c"Gallop", c"SingleModeResultSequence") else {
        warn!("[TrainingResultSkip] 找不到 Gallop.SingleModeResultSequence，不啟用");
        return;
    };
    let content_base = get_class(umamusume, c"Gallop", c"SingleModeResultContentBase").ok();
    let step_enum = find_nested_class(seq, c"Step").ok();
    let parts = find_nested_class(seq, c"SingleModeResultSequenceParts").ok();
    let iter = find_nested_by_prefix(seq, "<WaitTrainedDialog>d__");

    let wait = step_enum.and_then(|c| enum_value(c, "WaitTrainedDialog")).unwrap_or(-1);
    let finish = step_enum.and_then(|c| enum_value(c, "ShowFinishDialog")).unwrap_or(-1);
    let start_step = get_method_addr(seq, c"StartStep", 1);
    let move_next = iter.map_or(0, |c| get_method_addr(c, c"MoveNext", 0));
    let on_click_next = content_base.map_or(0, |c| get_method_addr(c, c"OnClickNext", 0));
    let off_step = field_offset(seq, c"_step");
    let off_parts = field_offset(seq, c"_sequenceParts");
    let off_detail = parts.map_or(0, |c| field_offset(c, c"<TrainedCharacterDetail>k__BackingField"));
    let off_on_close = content_base.map_or(0, |c| field_offset(c, c"onClose"));
    let off_state = iter.map_or(0, |c| field_offset(c, c"<>1__state"));
    let off_this = iter.map_or(0, |c| field_offset(c, c"<>4__this"));

    let ok = wait > 0
        && finish > wait
        && [start_step, move_next, on_click_next, off_step, off_parts, off_detail, off_on_close, off_state, off_this].iter().all(|&x| x != 0);
    if !ok {
        warn!(
            "[TrainingResultSkip] 遊戲函式或欄位對不上（步驟 {}／{}、StartStep {:#x}、MoveNext {:#x}、OnClickNext {:#x}、位移 {:x} {:x} {:x} {:x} {:x} {:x}），不啟用",
            wait, finish, start_step, move_next, on_click_next, off_step, off_parts, off_detail, off_on_close, off_state, off_this
        );
        return;
    }

    if let Ok(tutorial) = get_class(umamusume, c"Gallop", c"TutorialSingleMode") {
        IS_TUTORIAL_ADDR.store(get_method_addr(tutorial, c"get_IsTutorial", 0), Ordering::Release);
        TUTORIAL_CLASS.store(tutorial as usize, Ordering::Release);
    }
    OFF_STEP.store(off_step, Ordering::Release);
    OFF_PARTS.store(off_parts, Ordering::Release);
    OFF_DETAIL.store(off_detail, Ordering::Release);
    OFF_ON_CLOSE.store(off_on_close, Ordering::Release);
    OFF_ITER_STATE.store(off_state, Ordering::Release);
    OFF_ITER_THIS.store(off_this, Ordering::Release);
    ON_CLICK_NEXT_ADDR.store(on_click_next, Ordering::Release);
    STEP_FINISH_DIALOG.store(finish, Ordering::Release);
    STEP_WAIT_TRAINED.store(wait, Ordering::Release);

    new_hook!(start_step, StartStep);
    new_hook!(move_next, WaitTrainedDialog_MoveNext);
}
