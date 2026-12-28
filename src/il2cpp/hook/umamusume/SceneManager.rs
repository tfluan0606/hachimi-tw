use std::sync::atomic::{self, AtomicBool, AtomicI32};

use crate::{il2cpp::{symbols::get_method_addr, types::*}, windows::wnd_hook};

use super::SceneDefine::view_id;

static SPLASH_SHOWN: AtomicBool = AtomicBool::new(false);
pub fn is_splash_shown() -> bool {
    SPLASH_SHOWN.load(atomic::Ordering::Acquire)
}

/// 最近一次切換到的 view id（給只在某些畫面生效的 hook 判斷用，不必從別的執行緒碰 il2cpp）
static CURRENT_VIEW_ID: AtomicI32 = AtomicI32::new(0);
pub fn current_view_id() -> i32 {
    CURRENT_VIEW_ID.load(atomic::Ordering::Relaxed)
}

// 繁中(Komoe) client 的 ChangeView：2.30.5（2026-12-27）起是 **7** 個參數，尾端多了 fadeInDuration
// （之前是 6 個，到 isFastDestroy 為止）。依 il2cpp dump：
//   Gallop.SceneManager::ChangeView(Gallop.SceneDefine.ViewId nextViewId, Gallop.IViewInfo viewInfo,
//       System.Action callbackOnChangeViewCancel, System.Action callbackOnChangeViewAccept,
//       System.Boolean forceChange, System.Boolean isFastDestroy, System.Single fadeInDuration) -> System.Void
type ChangeViewFn = extern "C" fn(
    this: *mut Il2CppObject, next_view_id: i32, view_info: *mut Il2CppObject,
    callback_on_change_view_cancel: *mut Il2CppObject, callback_on_change_view_accept: *mut Il2CppObject,
    force_change: bool, is_fast_destroy: bool, fade_in_duration: f32
);
extern "C" fn ChangeView(
    this: *mut Il2CppObject, next_view_id: i32, view_info: *mut Il2CppObject,
    callback_on_change_view_cancel: *mut Il2CppObject, callback_on_change_view_accept: *mut Il2CppObject,
    force_change: bool, is_fast_destroy: bool, fade_in_duration: f32
) {
    get_orig_fn!(ChangeView, ChangeViewFn)(
        this, next_view_id, view_info, callback_on_change_view_cancel, callback_on_change_view_accept,
        force_change, is_fast_destroy, fade_in_duration
    );
    let prev_view_id = CURRENT_VIEW_ID.swap(next_view_id, atomic::Ordering::Relaxed);
    if next_view_id == view_id::SPLASH {
        SPLASH_SHOWN.store(true, atomic::Ordering::Release);
        wnd_hook::drain_wm_size_buffer();
    }

    crate::windows::discord::on_view_changed(next_view_id);
    super::StoryOpeningSkip::on_view_changed(next_view_id);
    crate::core::plugin_api::notify_view_changed(this, prev_view_id, next_view_id);
}

static mut GETCURRENTVIEWID_ADDR: usize = 0;
impl_addr_wrapper_fn!(GetCurrentViewId, GETCURRENTVIEWID_ADDR, i32, this: *mut Il2CppObject);

pub fn init(umamusume: *const Il2CppImage) {
    get_class_or_return!(umamusume, Gallop, SceneManager);

    let ChangeView_addr = get_method_addr(SceneManager, c"ChangeView", 7);

    unsafe {
        GETCURRENTVIEWID_ADDR = get_method_addr(SceneManager, c"GetCurrentViewId", 0);
    }

    new_hook!(ChangeView_addr, ChangeView);
}
