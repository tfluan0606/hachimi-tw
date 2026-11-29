use crate::{core::Hachimi, il2cpp::{symbols::get_method_addr, types::*}};

type UpdateFn = extern "C" fn(update_type: i32, delta_time: f32, independent_time: f32);
extern "C" fn Update(update_type: i32, mut delta_time: f32, mut independent_time: f32) {
    // 育成結算排名對話框開著時暫停 UI 加速（加速會讓它的「下一步」按鈕不出現，見該模組）
    crate::il2cpp::hook::umamusume::DialogSingleModeResultUpdateRankScoreRanking::tick();
    let scale = if crate::il2cpp::hook::umamusume::DialogSingleModeResultUpdateRankScoreRanking::PAUSE_UI_SPEED.load(std::sync::atomic::Ordering::Acquire) {
        1.0
    } else {
        Hachimi::instance().config.load().ui_animation_scale
    };
    if scale != 1.0 {
        delta_time *= scale;
        independent_time *= scale;
    }
    get_orig_fn!(Update, UpdateFn)(update_type, delta_time, independent_time);
}

pub fn init(DOTween: *const Il2CppImage) {
    get_class_or_return!(DOTween, "DG.Tweening.Core", TweenManager);

    let Update_addr = get_method_addr(TweenManager, c"Update", 3);

    new_hook!(Update_addr, Update);
}