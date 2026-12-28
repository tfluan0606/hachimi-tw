use std::sync::atomic;

use serde::{Deserialize, Serialize};

use crate::{
    core::Hachimi,
    il2cpp::{
        hook::UnityEngine_CoreModule::{
            FullScreenMode_ExclusiveFullScreen, FullScreenMode_FullScreenWindow,
            QualitySettings, Screen
        }, symbols::Thread, types::Resolution
    }
};

use super::{utils, wnd_hook};

pub fn is_il2cpp_lib(filename: &str) -> bool {
    filename == "GameAssembly.dll"
}

pub fn is_criware_lib(filename: &str) -> bool {
    filename == "cri_ware_unity.dll"
}

pub fn on_hooking_finished(hachimi: &Hachimi) {
    wnd_hook::init();

    // 一次性 il2cpp dump（偵測分析用）：資料目錄放空檔 `dump_il2cpp` 就會觸發。
    if hachimi.get_data_path("dump_il2cpp").exists() {
        std::thread::spawn(|| {
            let out = Hachimi::instance().get_data_path("il2cpp_dump.txt");
            match crate::il2cpp::dump::dump_all(&out) {
                Ok((c, m)) => info!("il2cpp dump done: {} classes, {} methods -> {}", c, m, out.display()),
                Err(e) => error!("il2cpp dump failed: {}", e)
            }
        });
    }

    // 使用須知：平常由遊戲內介面跳（見 gui.rs 的 NoticeDialog）；介面被關掉的人改用系統訊息框，
    // 放在自己的執行緒上才不會卡住遊戲
    if hachimi.config.load().disable_gui && hachimi.notice_pending() {
        std::thread::spawn(|| {
            use crate::core::hachimi::{NOTICE_PARAGRAPHS, NOTICE_TITLE};
            utils::show_info(NOTICE_TITLE, &NOTICE_PARAGRAPHS.join("\n\n"));
            Hachimi::instance().ack_notice();
        });
    }

    // Kill unity crash handler (just to be safe)
    unsafe {
        if let Err(e) = utils::kill_process_by_name(c"UnityCrashHandler64.exe") {
            warn!("Error occured while trying to kill crash handler: {}", e);
        }
    };

    // Apply vsync
    if hachimi.vsync_count.load(atomic::Ordering::Relaxed) != -1 {
        QualitySettings::set_vSyncCount(1);
    }

    // Apply auto full screen
    if hachimi.config.load().windows.auto_full_screen {
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(2));
            Thread::main_thread().schedule(|| {
                Screen::apply_auto_full_screen(Screen::get_width(), Screen::get_height());
            });
        });
    }

    // Apply game cursor override (hide the game's built-in custom cursor)
    if hachimi.config.load().windows.disable_game_cursor {
        crate::il2cpp::hook::UnityEngine_CoreModule::Cursor::apply();
    }

    // Discord Rich Presence
    if hachimi.config.load().windows.enable_discord_rpc {
        super::discord::start();
    }

    // Clean up the update installer
    _ = std::fs::remove_file(utils::get_tmp_installer_path());
}

#[derive(Deserialize, Serialize, Clone)]
pub struct Config {
    #[serde(default = "Config::default_vsync_count")]
    pub vsync_count: i32,
    #[serde(default)]
    pub load_libraries: Vec<String>,
    /// 停用的外掛（設定頁關掉的，記著才能再打開；不會載入）
    #[serde(default)]
    pub disabled_libraries: Vec<String>,
    /// 外掛更新清單（index.json）的網址；沒設就不檢查外掛更新
    #[serde(default)]
    pub plugin_index_url: Option<String>,
    #[serde(default = "Config::default_menu_open_key")]
    pub menu_open_key: u16,
    #[serde(default)]
    pub auto_full_screen: bool,
    #[serde(default)]
    pub full_screen_mode: FullScreenMode,
    #[serde(default)]
    pub full_screen_res: Resolution,
    #[serde(default)]
    pub resolution_scaling: ResolutionScaling,
    #[serde(default)]
    pub block_minimize_in_full_screen: bool,
    #[serde(default)]
    pub window_always_on_top: bool,
    /// 關閉遊戲內建的自訂滑鼠游標，還原成 Windows 系統游標（預設開啟）
    #[serde(default = "Config::default_disable_game_cursor")]
    pub disable_game_cursor: bool,
    /// 在 Discord 顯示目前的遊戲活動（預設關閉——會把遊玩狀態送到 Discord）
    #[serde(default)]
    pub enable_discord_rpc: bool,
    /// 覆寫遊戲視窗標題；`None` 或空字串＝維持原樣
    #[serde(default)]
    pub custom_title_name: Option<String>,
    /// 選單的「設定」開在遊戲畫面裡，而不是獨立視窗（獨佔全螢幕時切視窗遊戲會縮小）
    #[serde(default)]
    pub settings_in_game: bool
}

impl Config {
    fn default_vsync_count() -> i32 { -1 }
    fn default_menu_open_key() -> u16 { windows::Win32::UI::Input::KeyboardAndMouse::VK_RIGHT.0 }
    fn default_disable_game_cursor() -> bool { true }
}

#[derive(Deserialize, Serialize, Copy, Clone, Default, Eq, PartialEq)]
#[repr(i32)]
pub enum FullScreenMode {
    #[default] ExclusiveFullScreen = FullScreenMode_ExclusiveFullScreen,
    FullScreenWindow = FullScreenMode_FullScreenWindow
}

#[derive(Deserialize, Serialize, Copy, Clone, Default, Eq, PartialEq)]
pub enum ResolutionScaling {
    #[default] Default,
    ScaleToScreenSize,
    ScaleToWindowSize
}

impl ResolutionScaling {
    pub fn is_not_default(&self) -> bool { *self != Self::Default }
}