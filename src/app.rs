//! ZephBar 主应用协调器（串联 Win32 消息循环、异步 Search Worker、2 线程 IO 池与全屏免打扰）
//!
//! 实现流程：
//! 1. 启动时解析标准/便携目录与热重载配置，打开 SQLite WAL 存储并初始化三层全盘文件引擎；
//! 2. 派发轻量后台工作线程：
//!    - 固定 `Search Worker`（接收带 `generation` 编号的检索，自动跳过过期请求并 `PostMessageW` 回主线程）；
//!    - 固定 `2 线程 IO 池`（处理剪贴板 WIC 图片压缩/SQLite 写入与 LRU 清理、无黑框脚本执行、WinHTTP 在线翻译与汇率刷新）；
//!    - 低优先级 `Index 初始化线程`（扫描应用、scripts/ 自定义脚本、`ZDCT` 离线词典与本地文件增量索引）；
//! 3. UI STA 主线程专职处理双全局热键、零轮询剪贴板通知、60/120Hz 阻尼弹簧动画、IMM32 中文输入法与全屏免打扰。

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_A, VK_BACK, VK_C, VK_CONTROL,
    VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT,
    VK_OEM_COMMA, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT, VK_TAB, VK_UP, VK_V, VK_X,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetForegroundWindow, GetMessageW, GetWindowLongPtrW, KillTimer, MSG, PostMessageW,
    PostQuitMessage, SWP_NOACTIVATE, SWP_NOZORDER, SetTimer, SetWindowLongPtrW, SetWindowPos,
    TranslateMessage, WA_INACTIVE, WM_ACTIVATE, WM_CHAR, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY,
    WM_DPICHANGED, WM_ENDSESSION, WM_HOTKEY, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION,
    WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCCREATE, WM_QUERYENDSESSION, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_TIMER,
};

/// Win32 标准鼠标移出窗口客户区消息（与 `TrackMouseEvent(TME_LEAVE)` 配对）
const WM_MOUSELEAVE: u32 = 0x02A3;

use crate::core::apps::{AppEntry, launch_app, open_path, reveal_in_explorer, scan_installed_apps};
use crate::core::calc::RateTable;
use crate::core::clipboard_mgr::{
    ContextSuggestion, RecentClipboardContext, persist_clipboard_payload,
};
use crate::core::converter::ConvertTarget;
use crate::core::devtools::format_remaining_secs;
use crate::core::files::TieredFileSearch;
use crate::core::quick_note::{QuickNoteEntry, append_quick_note, read_recent_notes};
use crate::core::router::{
    ItemAction, MODE_BAR_TABS, SearchContext, SearchItem, SearchMode, SubActionKind,
    SystemCommandKind, run_search_fast, supplement_file_results,
};
use crate::core::scripts::{ScriptEntry, ScriptMode, execute_script, scan_scripts};
use crate::core::translate::{
    OfflineDictionary, OnlineTranslation, refresh_exchange_rates, translate_online,
};
use crate::core::updater::{
    ReleaseInfo, UpdateCheckOutcome, UpdateUiState, check_latest_release,
    download_and_verify_release, launch_update_installer,
};
use crate::error::{ZephError, ZephResult};
use crate::platform::autostart::{is_autostart_enabled, set_autostart_enabled};
use crate::platform::clipboard::{
    ClipboardListener, ClipboardPayload, capture_clipboard_payload, get_clipboard_text,
    paste_text_to_previous_window, read_clipboard_image_source, set_clipboard_text,
};
use crate::platform::converter::{ConvertOutcome, execute_conversion};
use crate::platform::credential::{
    delete_translate_api_key, load_translate_api_key, save_translate_api_key,
};
use crate::platform::fullscreen::{
    FullscreenHook, WM_APP_FULLSCREEN_CHECK, is_foreground_fullscreen,
};
use crate::platform::graphics::{
    CaretPixelPos, LiquidGlassRenderer, ToastTone, render_pill_idle_layered_window,
    render_toast_layered_window,
};
use crate::platform::hotkey::{
    GlobalHotkey, HOTKEY_ID_CLIPBOARD, HOTKEY_ID_TOGGLE, format_hotkey_from_vk, is_modifier_vk,
};
use crate::platform::ime;
use crate::platform::is_windows_11_or_newer;
use crate::platform::ocr::{OcrImageSource, recognize_source};
use crate::platform::process::ProcessOutput;
use crate::platform::system_ops::{
    activate_window, empty_recycle_bin, local_utc_offset_secs, lock_workstation, play_timer_chime,
    shutdown_or_restart, suspend_sleep, terminate_process_by_pid, toggle_system_mute,
};
use crate::platform::tray::{TrayAction, TrayIcon, WM_APP_TRAY};
use crate::platform::window::{
    PillIdleWindow, QpcClock, ToastWindow, WM_APP_PILL_CLICK, create_main_window, hide_window,
    pick_folder_dialog, position_main_on_cursor_monitor, show_and_focus,
};
use crate::service::{ServiceStateKind, query_service_status, request_elevated_service_action};
use crate::storage::config::{AppConfig, ConfigStore, CustomCommandConfig};
use crate::storage::db::{ClipKind, ClipRecord, StorageDb, now_unix_secs};
use crate::storage::paths::{AppPaths, BootstrapConfig, migrate_directory, write_bootstrap_atomic};
use crate::ui::layout::{
    compute_frame_layout_ex, compute_settings_header_layout, compute_settings_row_rects,
    hit_test_capsule,
};
use crate::ui::settings::{
    HotkeyTarget, SETTINGS_TABS, SettingsAction, SettingsSnapshot, SettingsTab,
};
use crate::ui::state::{IslandMode, IslandState, UiEffect};

/// 定时器 ID：灵动岛弹簧动效（收敛后立即销毁，保证 0.0% 静默 CPU）
const TIMER_ANIM: usize = 1;
/// 定时器 ID：搜索框光标闪烁（仅窗口可见期间运行）
const TIMER_CARET: usize = 2;
/// 定时器 ID：隐藏 3 秒后释放闲置显存/缓存
const TIMER_IDLE_TRIM: usize = 3;
/// 定时器 ID：顶部微胶囊 1.5 秒自动收起
const TIMER_TOAST_HIDE: usize = 4;
/// 定时器 ID：翻译模式停顿 300ms 防抖触发在线请求
const TIMER_TRANSLATE_DEBOUNCE: usize = 5;
/// 定时器 ID：灵动岛倒计时秒级检查（仅存在活跃倒计时时挂载，归零立即销毁）
const TIMER_COUNTDOWN_TICK: usize = 6;
/// 定时器 ID：启动 5 秒后执行一次自动更新静默检查（触发后立即销毁，静默期 0% CPU）
const TIMER_AUTO_UPDATE_DELAY: usize = 7;
/// 定时器 ID：全局空态动态语义占位符 4.5s 温和轮播（键入首字或隐藏即刻销毁，静默期 0% CPU）
const TIMER_PLACEHOLDER_CYCLE: usize = 8;
/// 定时器 ID：按住 Ctrl/Alt 满 300ms 显现渐进式键帽（松开/组合键消耗/隐藏立即销毁，0% 静默 CPU）
const TIMER_KEYCAP_HOLD: usize = 9;

/// 自定义消息：Search Worker 异步检索完成
const WM_APP_SEARCH_DONE: u32 = 0x8000 + 0x30;
/// 自定义消息：IO 线程池异步任务完成
const WM_APP_IO_DONE: u32 = 0x8000 + 0x31;

struct ActiveTimer {
    id: u64,
    label: String,
    deadline_unix: i64,
}

struct SearchRequest {
    generation: u64,
    mode: SearchMode,
    query: String,
    now_ts: i64,
    tz_offset_secs: i64,
    own_hwnd_raw: isize,
    active_timers: Vec<(u64, String, u64)>,
    recent_context: Option<ContextSuggestion>,
    rem_base_px: f32,
    rates: RateTable,
}

struct SearchResponse {
    generation: u64,
    items: Vec<SearchItem>,
}

enum IoTask {
    PersistClipboard {
        payload: ClipboardPayload,
        max_items: usize,
        max_days: u32,
        max_image_mb: u64,
    },
    RunScript {
        entry: ScriptEntry,
        user_args: Option<String>,
    },
    TranslateOnline {
        query: String,
        mode: String,
        provider: String,
        api_url: String,
        model: String,
        manual: bool,
    },
    RefreshRates {
        cache_path: PathBuf,
    },
    RefreshUserAssets {
        scripts_dir: PathBuf,
        notes_path: PathBuf,
    },
    OcrImage {
        source: OcrImageSource,
        translate: bool,
        mode: String,
        provider: String,
        api_url: String,
        model: String,
    },
    ConvertFiles {
        sources: Vec<PathBuf>,
        target: ConvertTarget,
    },
    CheckUpdate {
        is_portable: bool,
        manual: bool,
    },
    DownloadUpdate {
        info: ReleaseInfo,
        updates_dir: PathBuf,
        manual: bool,
    },
}

enum IoResult {
    ClipboardSnapshot(Arc<[ClipRecord]>),
    UserAssetsRefreshed {
        scripts: Arc<[ScriptEntry]>,
        recent_notes: Arc<[QuickNoteEntry]>,
    },
    ScriptFinished {
        title: String,
        mode: ScriptMode,
        result: ZephResult<ProcessOutput>,
    },
    TranslateFinished {
        query: String,
        manual: bool,
        result: ZephResult<OnlineTranslation>,
    },
    OcrFinished {
        translate: bool,
        result: ZephResult<(String, Option<OnlineTranslation>)>,
    },
    ConvertFinished {
        result: ZephResult<ConvertOutcome>,
    },
    UpdateChecked {
        manual: bool,
        result: ZephResult<UpdateCheckOutcome>,
    },
    UpdateDownloaded {
        info: ReleaseInfo,
        manual: bool,
        result: ZephResult<PathBuf>,
    },
    RatesUpdated(RateTable),
}

struct SharedSearchData {
    apps: RwLock<Arc<[AppEntry]>>,
    scripts: RwLock<Arc<[ScriptEntry]>>,
    custom_commands: RwLock<Arc<[CustomCommandConfig]>>,
    default_search_url: RwLock<String>,
    clipboard: RwLock<Arc<[ClipRecord]>>,
    recent_notes: RwLock<Arc<[QuickNoteEntry]>>,
    offline_dict: RwLock<Option<Arc<OfflineDictionary>>>,
    online_translation: RwLock<Option<(String, String, String)>>,
    files: Arc<TieredFileSearch>,
    latest_search_gen: AtomicU64,
}

struct WorkerChannels {
    search_tx: Sender<SearchRequest>,
    search_rx: Receiver<SearchResponse>,
    io_tx: Sender<IoTask>,
    io_rx: Receiver<IoResult>,
}

/// 主应用运行期上下文（严格仅在 UI STA 单线程内访问）
struct AppContext {
    hwnd: HWND,
    prev_hwnd: HWND,
    dpi: u32,
    clock: QpcClock,
    last_anim_tick: i64,
    anim_running: bool,
    caret_visible: bool,
    last_caret: CaretPixelPos,
    pending_high_surrogate: Option<u16>,
    pending_translate_query: Option<String>,
    suppress_blur_hide: bool,
    /// 记录 Win32 主窗口当前是否处于真实可见态，防止状态机先置 Hidden 导致跳过 `ShowWindow(SW_HIDE)`
    window_shown: bool,
    /// 是否已注册一次 `TrackMouseEvent(TME_LEAVE)` 跟踪光标离开（零轮询）
    tracking_mouse_leave: bool,
    tz_offset_secs: i64,
    active_timers: Vec<ActiveTimer>,
    next_timer_id: u64,
    update_state: UpdateUiState,

    paths: AppPaths,
    config_store: ConfigStore,
    db: StorageDb,
    rates: RateTable,
    recent_clipboard: RecentClipboardContext,
    shared: Arc<SharedSearchData>,
    search_tx: Sender<SearchRequest>,
    search_rx: Receiver<SearchResponse>,
    io_tx: Sender<IoTask>,
    io_rx: Receiver<IoResult>,

    state: IslandState,
    renderer: Option<LiquidGlassRenderer>,
    hotkey: Option<GlobalHotkey>,
    tray: Option<TrayIcon>,
    toast: Option<ToastWindow>,
    pill_idle: Option<PillIdleWindow>,
    _clipboard_listener: Option<ClipboardListener>,
    _fullscreen_hook: Option<FullscreenHook>,
}

impl AppContext {
    fn new(
        paths: AppPaths,
        config_store: ConfigStore,
        db: StorageDb,
        shared: Arc<SharedSearchData>,
        ch: WorkerChannels,
    ) -> Self {
        let mut state = IslandState::new();
        state.dnd_enabled = config_store.get().dnd_enabled;
        let rates = RateTable::load_or_default(&paths.rates_cache_file());

        Self {
            hwnd: HWND::default(),
            prev_hwnd: HWND::default(),
            dpi: 96,
            clock: QpcClock::new(),
            last_anim_tick: 0,
            anim_running: false,
            caret_visible: true,
            last_caret: CaretPixelPos {
                x: 96,
                y: 30,
                line_height: 26,
            },
            pending_high_surrogate: None,
            pending_translate_query: None,
            suppress_blur_hide: false,
            window_shown: false,
            tracking_mouse_leave: false,
            tz_offset_secs: local_utc_offset_secs(),
            active_timers: Vec::new(),
            next_timer_id: 1,
            update_state: UpdateUiState::Idle,
            paths,
            config_store,
            db,
            rates,
            recent_clipboard: RecentClipboardContext::default(),
            shared,
            search_tx: ch.search_tx,
            search_rx: ch.search_rx,
            io_tx: ch.io_tx,
            io_rx: ch.io_rx,
            state,
            renderer: None,
            hotkey: None,
            tray: None,
            toast: None,
            pill_idle: None,
            _clipboard_listener: None,
            _fullscreen_hook: None,
        }
    }

    fn toggle_launcher(&mut self) {
        if should_hide_os_window(self.state.is_visible(), self.window_shown) {
            self.hide_launcher();
        } else {
            self.open_launcher(false);
        }
    }

    fn open_launcher(&mut self, clipboard_direct: bool) {
        let t_start = self.clock.now();

        // 呼出前记录原本处于焦点中的外部窗口，用于剪贴板选中回填后自动归还焦点与模拟 Ctrl+V
        // SAFETY: 读取当前前台窗口句柄。
        let fg = unsafe { GetForegroundWindow() };
        if !fg.0.is_null() && fg != self.hwnd {
            self.prev_hwnd = fg;
        }

        // 呼出瞬间检查 config.toml 是否被外部编辑，若修改则零重启热重载
        if let Some(updated) = self.config_store.reload_if_modified().cloned() {
            self.apply_config_hot_reload(&updated);
        }

        self.kill_timer(TIMER_IDLE_TRIM);
        self.kill_timer(TIMER_PLACEHOLDER_CYCLE);
        let target_dpi = position_main_on_cursor_monitor(self.hwnd);
        if target_dpi != self.dpi {
            self.dpi = target_dpi;
            if let Some(renderer) = &mut self.renderer {
                let _ = renderer.update_dpi(target_dpi);
            }
        }

        if clipboard_direct {
            let effect = self.state.open_clipboard_mode();
            self.apply_effect(effect);
        } else {
            self.state.open();
            let effect = self.state.on_query_changed();
            self.apply_effect(effect);
        }

        self.caret_visible = true;
        self.pending_high_surrogate = None;

        let _ = self.state.springs.step(1.0 / 60.0);
        self.render_now();
        self.sync_pill_idle_visibility();
        self.window_shown = true;
        self.focus_main_window();

        // 首帧上屏后异步刷新 scripts/ 与 Inbox.md 最近记录，确保热呼出主线程零磁盘扫描阻塞
        let _ = self.io_tx.try_send(IoTask::RefreshUserAssets {
            scripts_dir: self.paths.scripts_dir(),
            notes_path: self.resolve_quick_note_path(),
        });

        let elapsed_ms = self.clock.elapsed_ms(t_start, self.clock.now());
        #[cfg(debug_assertions)]
        {
            let backdrop = self
                .renderer
                .as_ref()
                .map(|r| r.backdrop_active)
                .unwrap_or(false);
            println!(
                "[ZephBar] 热呼出首帧耗时: {elapsed_ms:.2} ms (DPI={}, Win11毛玻璃={backdrop}, 文件引擎={})",
                self.dpi,
                self.shared.files.active_backend_name()
            );
        }
        let _ = elapsed_ms;

        self.start_anim_timer();
        self.set_timer(TIMER_CARET, 530);
        self.sync_placeholder_timer();
    }

    fn sync_shared_config_views(&self, cfg: &AppConfig) {
        if let Ok(mut guard) = self.shared.custom_commands.write() {
            *guard = Arc::from(cfg.custom_commands.clone());
        }
        if let Ok(mut guard) = self.shared.default_search_url.write() {
            *guard = cfg.default_search_url.clone();
        }
    }

    fn apply_config_hot_reload(&mut self, cfg: &AppConfig) {
        self.state.dnd_enabled = cfg.dnd_enabled;
        self.shared
            .files
            .update_excludes(cfg.index_exclude_dirs.clone());
        self.sync_shared_config_views(cfg);
        self.rates = RateTable::load_or_default(&self.paths.rates_cache_file());
        if let Some(hk) = &mut self.hotkey {
            let _ = hk.update_toggle_hotkey(&cfg.hotkey);
            let _ = hk.update_clipboard_hotkey(&cfg.clipboard_hotkey);
        }
        if is_autostart_enabled() != cfg.auto_start {
            let _ = set_autostart_enabled(cfg.auto_start);
        }
        self.sync_pill_idle_visibility();
    }

    fn sync_pill_idle_visibility(&mut self) {
        let should_show = self.config_store.get().island_persistent
            && !self.state.is_visible()
            && !self.state.fullscreen_suppressed;
        if let Some(pill) = &mut self.pill_idle {
            if should_show {
                let dpi = pill.reposition_and_show();
                let _ = render_pill_idle_layered_window(pill.hwnd, dpi);
            } else {
                pill.hide();
            }
        }
    }

    fn hide_launcher(&mut self) {
        if !should_hide_os_window(self.state.is_visible(), self.window_shown) {
            return;
        }
        if self.state.settings.recording_hotkey.is_some() {
            self.state.settings.recording_hotkey = None;
            if !self.state.fullscreen_suppressed
                && let Some(hk) = &mut self.hotkey
            {
                let _ = hk.resume();
            }
        }
        self.window_shown = false;
        ime::cancel_composition(self.hwnd);
        if self.state.is_visible() {
            self.state.hide();
        }
        self.shared
            .latest_search_gen
            .store(self.state.generation, Ordering::Release);
        self.pending_high_surrogate = None;
        self.pending_translate_query = None;
        self.kill_timer(TIMER_TRANSLATE_DEBOUNCE);
        self.stop_anim_timer();
        self.kill_timer(TIMER_CARET);
        self.kill_timer(TIMER_PLACEHOLDER_CYCLE);
        self.kill_timer(TIMER_KEYCAP_HOLD);
        self.tracking_mouse_leave = false;
        hide_window(self.hwnd);
        self.sync_pill_idle_visibility();
        self.set_timer(TIMER_IDLE_TRIM, 3000);
    }

    fn build_settings_snapshot(&self) -> SettingsSnapshot {
        let cfg = self.config_store.get();
        SettingsSnapshot {
            hotkey: cfg.hotkey.clone(),
            clipboard_hotkey: cfg.clipboard_hotkey.clone(),
            dnd_enabled: cfg.dnd_enabled,
            island_persistent: cfg.island_persistent,
            auto_start: cfg.auto_start,
            auto_update: cfg.auto_update,
            update_state: self.update_state.clone(),
            auto_paste: cfg.auto_paste,
            quick_note_format: cfg.quick_note_format.clone(),
            default_search_url: cfg.default_search_url.clone(),
            custom_commands: cfg.custom_commands.clone(),
            active_backend: self.shared.files.active_backend_name().to_string(),
            service_state: query_service_status(),
            user_data_dir: self.paths.user_data_dir.display().to_string(),
            cache_data_dir: self.paths.cache_data_dir.display().to_string(),
            is_portable: self.paths.is_portable,
            has_api_key: load_translate_api_key().is_some(),
            translate_mode: cfg.translate_mode.clone(),
            translate_provider: cfg.translate_provider.clone(),
            translate_model: cfg.translate_model.clone(),
        }
    }

    fn open_settings_panel(&mut self) {
        self.kill_timer(TIMER_IDLE_TRIM);
        self.kill_timer(TIMER_CARET);
        self.kill_timer(TIMER_PLACEHOLDER_CYCLE);
        let target_dpi = position_main_on_cursor_monitor(self.hwnd);
        if target_dpi != self.dpi {
            self.dpi = target_dpi;
            if let Some(renderer) = &mut self.renderer {
                let _ = renderer.update_dpi(target_dpi);
            }
        }
        let snap = self.build_settings_snapshot();
        self.state.open_settings(&snap);
        let _ = self.state.springs.step(1.0 / 60.0);
        self.render_now();
        self.sync_pill_idle_visibility();
        self.window_shown = true;
        self.focus_main_window();
        self.start_anim_timer();
    }

    fn focus_main_window(&self) {
        show_and_focus(self.hwnd);
        self.raise_toast_if_visible();
    }

    fn raise_toast_if_visible(&self) {
        if let Some(toast) = &self.toast {
            toast.raise_if_visible();
        }
    }

    fn show_toast(&mut self, message: &str) {
        self.show_toast_for(message, 1500);
    }

    fn show_toast_for(&mut self, message: &str, duration_ms: u32) {
        let tone = infer_toast_tone(message);
        if let Some(toast) = &mut self.toast {
            let (x, y, w, h, dpi) = toast.target_rect();
            let _ = render_toast_layered_window(toast.hwnd, tone, message, dpi, 255);
            toast.show_topmost_at(x, y, w, h);
            self.set_timer(TIMER_TOAST_HIDE, duration_ms);
        }
    }

    fn on_countdown_tick(&mut self) {
        let now = now_unix_secs();
        let mut expired: Vec<String> = Vec::new();
        self.active_timers.retain(|t| {
            if now >= t.deadline_unix {
                expired.push(t.label.clone());
                false
            } else {
                true
            }
        });
        if self.active_timers.is_empty() {
            self.kill_timer(TIMER_COUNTDOWN_TICK);
        }
        if !expired.is_empty() {
            play_timer_chime();
            let joined = expired.join("、");
            self.show_toast_for(&format!("时间到：{joined}"), 4500);
        }
    }

    fn refresh_fullscreen_dnd(&mut self) {
        if !self.state.dnd_enabled {
            if self.state.fullscreen_suppressed {
                self.state.fullscreen_suppressed = false;
                if let Some(hk) = &mut self.hotkey {
                    let _ = hk.resume();
                }
                self.sync_pill_idle_visibility();
            }
            return;
        }

        let wl_owned = self.config_store.get().dnd_whitelist.clone();
        let wl_refs: Vec<&str> = wl_owned.iter().map(String::as_str).collect();
        let in_fullscreen = is_foreground_fullscreen(self.hwnd, &wl_refs);
        if in_fullscreen == self.state.fullscreen_suppressed {
            return;
        }

        self.state.fullscreen_suppressed = in_fullscreen;
        if in_fullscreen {
            if let Some(hk) = &mut self.hotkey {
                hk.suspend();
            }
            if self.state.is_visible() {
                self.hide_launcher();
            }
        } else if let Some(hk) = &mut self.hotkey {
            let _ = hk.resume();
        }
        self.sync_pill_idle_visibility();
    }

    fn apply_effect(&mut self, effect: UiEffect) {
        match effect {
            UiEffect::None => {}
            UiEffect::Redraw => {
                self.caret_visible = true;
                self.sync_placeholder_timer();
                if self.state.springs.is_animating() {
                    self.start_anim_timer();
                }
                self.render_now();
            }
            UiEffect::DispatchSearch {
                generation,
                mode,
                query,
            } => {
                // 立即刷新原子最新代数，毫秒级打断后台正在执行的旧全盘扫描
                self.shared
                    .latest_search_gen
                    .store(generation, Ordering::Release);
                self.caret_visible = true;
                self.set_timer(TIMER_CARET, 530);
                self.sync_placeholder_timer();
                self.start_anim_timer();
                self.render_now();

                // 翻译模式下停顿 300ms 防抖发起在线请求
                self.kill_timer(TIMER_TRANSLATE_DEBOUNCE);
                if mode == SearchMode::Translate && query.trim().chars().count() >= 2 {
                    self.pending_translate_query = Some(query.trim().to_string());
                    self.set_timer(TIMER_TRANSLATE_DEBOUNCE, 300);
                } else {
                    self.pending_translate_query = None;
                }

                let now_ts = now_unix_secs();
                let rem_base_px = self.config_store.get().rem_base_px;
                let recent_context = if matches!(mode, SearchMode::Global | SearchMode::Translate)
                    && query.trim().is_empty()
                {
                    self.recent_clipboard
                        .detect(now_ts, rem_base_px, &self.rates)
                } else {
                    None
                };
                let active_timers = self
                    .active_timers
                    .iter()
                    .map(|t| {
                        let rem = (t.deadline_unix - now_ts).max(0) as u64;
                        (t.id, t.label.clone(), rem)
                    })
                    .collect();
                let _ = self.search_tx.send(SearchRequest {
                    generation,
                    mode,
                    query,
                    now_ts,
                    tz_offset_secs: self.tz_offset_secs,
                    own_hwnd_raw: self.hwnd.0 as isize,
                    active_timers,
                    recent_context,
                    rem_base_px,
                    rates: self.rates.clone(),
                });
            }
            UiEffect::HideWindow => {
                self.hide_launcher();
            }
            UiEffect::ExecuteItem {
                query_prefix,
                item_id,
                action,
            } => {
                let keep_open = matches!(
                    action,
                    ItemAction::RunScript {
                        mode: ScriptMode::Inline,
                        ..
                    } | ItemAction::TriggerOnlineTranslate { .. }
                        | ItemAction::OcrClipboardImage { .. }
                        | ItemAction::OpenSettings
                );
                if !keep_open {
                    self.hide_launcher();
                }
                self.execute_primary_action(&query_prefix, &item_id, action);
            }
            UiEffect::ExecuteSubAction {
                query_prefix,
                item_id,
                primary_action,
                sub_action,
            } => {
                let keep_open = matches!(
                    sub_action,
                    SubActionKind::TogglePinClipboard(_)
                        | SubActionKind::DeleteClipboard(_)
                        | SubActionKind::ClearUnpinnedClipboard
                );
                if !keep_open {
                    self.hide_launcher();
                }
                self.execute_sub_action(&query_prefix, &item_id, primary_action, sub_action);
            }
            UiEffect::ExecuteSettings(action) => {
                self.execute_settings_action(action);
            }
        }
    }

    fn execute_settings_action(&mut self, action: SettingsAction) {
        let mut toast_msg: Option<String> = None;

        match action {
            SettingsAction::ToggleDnd => {
                let mut cfg = self.config_store.get().clone();
                cfg.dnd_enabled = !cfg.dnd_enabled;
                self.state.dnd_enabled = cfg.dnd_enabled;
                let _ = self.config_store.update(cfg);
                self.refresh_fullscreen_dnd();
                toast_msg = Some(if self.state.dnd_enabled {
                    "全屏免打扰已开启".into()
                } else {
                    "全屏免打扰已关闭".into()
                });
            }
            SettingsAction::ToggleIslandPersistent => {
                let mut cfg = self.config_store.get().clone();
                cfg.island_persistent = !cfg.island_persistent;
                let next = cfg.island_persistent;
                let _ = self.config_store.update(cfg);
                self.sync_pill_idle_visibility();
                toast_msg = Some(if next {
                    "顶栏灵动岛已开".into()
                } else {
                    "顶栏灵动岛已关".into()
                });
            }
            SettingsAction::ToggleAutoStart => {
                let mut cfg = self.config_store.get().clone();
                let next = !cfg.auto_start;
                match set_autostart_enabled(next) {
                    Ok(()) => {
                        cfg.auto_start = next;
                        let _ = self.config_store.update(cfg);
                        toast_msg = Some(if next {
                            "开机自启已开".into()
                        } else {
                            "开机自启已关".into()
                        });
                    }
                    Err(err) => toast_msg = Some(format!("自启失败: {err}")),
                }
            }
            SettingsAction::ToggleAutoUpdate => {
                let mut cfg = self.config_store.get().clone();
                cfg.auto_update = !cfg.auto_update;
                let next = cfg.auto_update;
                let _ = self.config_store.update(cfg);
                toast_msg = Some(if next {
                    "自动更新已开".into()
                } else {
                    "自动更新已关".into()
                });
            }
            SettingsAction::CheckForUpdates => {
                self.dispatch_update_check(true);
                return;
            }
            SettingsAction::DownloadAvailableUpdate => {
                if let UpdateUiState::Available { info } = self.update_state.clone() {
                    let ver = info.version.clone();
                    self.update_state = UpdateUiState::Downloading {
                        version: ver.clone(),
                    };
                    if self
                        .io_tx
                        .try_send(IoTask::DownloadUpdate {
                            info,
                            updates_dir: self.paths.updates_cache_dir(),
                            manual: true,
                        })
                        .is_ok()
                    {
                        toast_msg = Some(format!("正在后台下载并校验 v{ver}..."));
                    } else {
                        self.update_state =
                            UpdateUiState::Failed("后台任务队列繁忙，请稍后重试".into());
                        toast_msg = Some("后台任务队列繁忙，请稍后重试".into());
                    }
                }
            }
            SettingsAction::ApplyReadyUpdate => {
                if let UpdateUiState::Ready { info, package_path } = self.update_state.clone() {
                    // 先隐藏界面、摘除托盘图标并刷盘 SQLite WAL，拉起安装器后立即彻底终止进程，
                    // 确保 Windows 内核瞬间释放 ZephBar.exe 文件锁，避免覆写报 DeleteFile code 5
                    self.hide_launcher();
                    let _ = self.db.checkpoint_truncate();
                    match launch_update_installer(&package_path, info.is_portable_asset) {
                        Ok(()) => {
                            self.tray = None;
                            std::process::exit(0);
                        }
                        Err(err) => {
                            toast_msg = Some(format!("{err}"));
                        }
                    }
                }
            }
            SettingsAction::OpenReleasePage(url) => {
                if is_allowed_http_url(&url) {
                    self.hide_launcher();
                    let _ = open_path(std::path::Path::new(&url), false);
                    return;
                }
            }
            SettingsAction::ToggleAutoPaste => {
                let mut cfg = self.config_store.get().clone();
                cfg.auto_paste = !cfg.auto_paste;
                let next = cfg.auto_paste;
                let _ = self.config_store.update(cfg);
                toast_msg = Some(if next {
                    "自动粘贴已开".into()
                } else {
                    "自动粘贴已关".into()
                });
            }
            SettingsAction::ToggleQuickNoteFormat => {
                let mut cfg = self.config_store.get().clone();
                let next_md = !cfg.quick_note_format.trim().eq_ignore_ascii_case("md");
                cfg.quick_note_format = if next_md {
                    "md".to_string()
                } else {
                    "txt".to_string()
                };
                let _ = self.config_store.update(cfg);
                self.refresh_recent_notes();
                toast_msg = Some(if next_md {
                    "速记：Inbox.md".into()
                } else {
                    "速记：Inbox.txt".into()
                });
            }
            SettingsAction::CycleDefaultSearchEngine => {
                let mut cfg = self.config_store.get().clone();
                let lower = cfg.default_search_url.to_ascii_lowercase();
                let (next_url, tip) = if lower.contains("bing.com") {
                    (
                        "https://www.google.com/search?q={q}",
                        "默认网页搜索：Google",
                    )
                } else if lower.contains("google.com") {
                    ("https://www.baidu.com/s?wd={q}", "默认网页搜索：百度")
                } else {
                    (
                        "https://www.bing.com/search?q={q}",
                        "默认网页搜索：必应 Bing",
                    )
                };
                cfg.default_search_url = next_url.to_string();
                self.sync_shared_config_views(&cfg);
                let _ = self.config_store.update(cfg);
                toast_msg = Some(tip.to_string());
            }
            SettingsAction::StartRecordHotkey(target) => {
                if let Some(hk) = &mut self.hotkey {
                    hk.suspend();
                }
                let snap = self.build_settings_snapshot();
                self.state.settings.set_recording(Some(target), &snap);
                self.render_now();
                return;
            }
            SettingsAction::DeleteCustomCommand(trigger) => {
                let mut cfg = self.config_store.get().clone();
                let before = cfg.custom_commands.len();
                cfg.custom_commands
                    .retain(|c| !c.trigger.eq_ignore_ascii_case(&trigger));
                if cfg.custom_commands.len() != before {
                    self.sync_shared_config_views(&cfg);
                    let _ = self.config_store.update(cfg);
                    toast_msg = Some(format!("已删除自定义指令 /{trigger}"));
                }
            }
            SettingsAction::PrefillCommand(text) => {
                self.cancel_hotkey_recording();
                let effect = self.state.exit_settings_to_search(Some(&text));
                self.apply_effect(effect);
                return;
            }
            SettingsAction::InfoOnly => {
                return;
            }
            SettingsAction::ToggleUsnService => {
                let install = query_service_status() == ServiceStateKind::NotInstalled;
                match request_elevated_service_action(install) {
                    Ok(()) => {
                        toast_msg = Some(if install {
                            "请在 UAC 中确认安装 ZephIndexSvc".into()
                        } else {
                            "请在 UAC 中确认卸载 ZephIndexSvc".into()
                        });
                    }
                    Err(err) => toast_msg = Some(format!("授权未完成: {err}")),
                }
            }
            SettingsAction::RebuildLocalIndex => {
                self.shared.files.trigger_local_rebuild();
                toast_msg = Some("已启动后台低优先级重建索引".into());
            }
            SettingsAction::MigrateUserDir => {
                self.run_directory_migration(true);
                return;
            }
            SettingsAction::MigrateCacheDir => {
                self.run_directory_migration(false);
                return;
            }
            SettingsAction::CycleTranslateMode => {
                let mut cfg = self.config_store.get().clone();
                let (next_mode, tip) = match cfg.translate_mode.trim().to_ascii_lowercase().as_str()
                {
                    "free" => ("cloud", "翻译模式：仅云端 API"),
                    "cloud" => ("auto", "翻译模式：自动（云端优先 / 免费兜底）"),
                    _ => ("free", "翻译模式：仅免费公共接口"),
                };
                cfg.translate_mode = next_mode.to_string();
                let _ = self.config_store.update(cfg);
                toast_msg = Some(tip.to_string());
            }
            SettingsAction::SaveApiKeyFromClipboard => {
                if let Some(raw) = get_clipboard_text() {
                    let trimmed = raw.trim();
                    if trimmed.len() >= 8 {
                        match save_translate_api_key(trimmed) {
                            Ok(()) => {
                                toast_msg = Some("API Key 已加密写入 Windows 凭据管理器".into());
                            }
                            Err(err) => toast_msg = Some(format!("写入凭据失败: {err}")),
                        }
                    } else {
                        toast_msg = Some("请先复制有效 API Key 到剪贴板再导入".into());
                    }
                } else {
                    toast_msg = Some("剪贴板中无可用文本密钥".into());
                }
            }
            SettingsAction::DeleteApiKey => {
                if delete_translate_api_key().is_ok() {
                    toast_msg = Some("已从凭据管理器移除 API Key".into());
                }
            }
            SettingsAction::ClearUnpinnedClipboard => {
                if let Ok(imgs) = self.db.clear_unpinned_clipboard() {
                    for p in imgs {
                        let _ = fs::remove_file(p);
                    }
                    self.refresh_clipboard_snapshot();
                    toast_msg = Some("已清空未置顶剪贴板历史".into());
                }
            }
            SettingsAction::OpenConfigFile => {
                self.hide_launcher();
                let _ = open_path(self.config_store.path(), false);
                return;
            }
            SettingsAction::OpenScriptsDir => {
                self.hide_launcher();
                let _ = open_path(&self.paths.scripts_dir(), false);
                return;
            }
        }

        let snap = self.build_settings_snapshot();
        self.state.settings.rebuild(&snap);
        self.render_now();
        if let Some(msg) = toast_msg {
            self.show_toast(&msg);
        }
    }

    fn run_directory_migration(&mut self, is_user_dir: bool) {
        if self.paths.is_portable {
            self.show_toast("便携模式下不可修改数据目录");
            return;
        }
        let title = if is_user_dir {
            "选择新的 ZephBar 用户数据目录（配置与脚本）"
        } else {
            "选择新的 ZephBar 本地缓存与索引目录"
        };

        self.suppress_blur_hide = true;
        let picked = pick_folder_dialog(self.hwnd, title);
        self.suppress_blur_hide = false;

        let Some(new_dir) = picked else {
            self.focus_main_window();
            return;
        };

        let target = new_dir.join("ZephBar");
        let old_dir = if is_user_dir {
            self.paths.user_data_dir.clone()
        } else {
            let _ = self.db.checkpoint_truncate();
            self.paths.cache_data_dir.clone()
        };

        match migrate_directory(&old_dir, &target) {
            Ok(copied_files) => {
                let mut boot = BootstrapConfig {
                    user_data_dir: Some(self.paths.user_data_dir.clone()),
                    cache_data_dir: Some(self.paths.cache_data_dir.clone()),
                };
                if is_user_dir {
                    boot.user_data_dir = Some(target);
                } else {
                    boot.cache_data_dir = Some(target);
                }
                match write_bootstrap_atomic(&self.paths.bootstrap_file, &boot) {
                    Ok(()) => {
                        self.show_toast(&format!(
                            "已迁移 {copied_files} 个文件（旧目录保留），重启生效"
                        ));
                    }
                    Err(err) => self.show_toast(&format!("写引导配置失败: {err}")),
                }
            }
            Err(err) => self.show_toast(&format!("迁移失败: {err}")),
        }

        let snap = self.build_settings_snapshot();
        self.state.settings.rebuild(&snap);
        self.focus_main_window();
        self.render_now();
    }

    fn execute_primary_action(&mut self, query_prefix: &str, item_id: &str, action: ItemAction) {
        if !query_prefix.is_empty() && !item_id.starts_with("calc:") && !item_id.starts_with("ctx:")
        {
            let _ = self
                .db
                .record_frecency(query_prefix, item_id, now_unix_secs());
        }

        match action {
            ItemAction::LaunchApp(target) => {
                if let Err(err) = launch_app(&target, false) {
                    self.show_toast(&format!("启动失败: {err}"));
                }
            }
            ItemAction::OpenFile(path) => {
                if let Err(err) = open_path(&path, false) {
                    self.show_toast(&format!("打开失败: {err}"));
                }
            }
            ItemAction::CopyText(text) => {
                if set_clipboard_text(&text).is_ok() {
                    self.show_toast(&format!("已复制：{text}"));
                } else {
                    self.show_toast("写入剪贴板失败");
                }
            }
            ItemAction::PasteClipboardItem {
                kind,
                content,
                image_path,
                ..
            } => {
                let text_to_paste = if kind == ClipKind::Image {
                    image_path
                        .map(|p| p.display().to_string())
                        .unwrap_or(content)
                } else {
                    content
                };
                let auto_paste = self.config_store.get().auto_paste;
                if paste_text_to_previous_window(&text_to_paste, self.prev_hwnd, auto_paste).is_ok()
                {
                    if !auto_paste {
                        self.show_toast("已复制到剪贴板");
                    }
                } else {
                    self.show_toast("写入剪贴板失败");
                }
            }
            ItemAction::RunScript {
                path,
                title,
                ext,
                mode,
                accepts_args,
                user_args,
                ..
            } => {
                let entry = ScriptEntry::new(
                    item_id.to_string(),
                    title.clone(),
                    title.clone(),
                    path,
                    ext,
                    mode,
                    accepts_args,
                    false,
                );
                if mode == ScriptMode::Inline {
                    self.show_toast("正在执行脚本...");
                }
                if self
                    .io_tx
                    .try_send(IoTask::RunScript { entry, user_args })
                    .is_err()
                {
                    self.show_toast("后台任务繁忙，请稍后重试");
                }
            }
            ItemAction::TriggerOnlineTranslate { text } => {
                let cfg = self.config_store.get().clone();
                if self
                    .io_tx
                    .try_send(IoTask::TranslateOnline {
                        query: text,
                        mode: cfg.translate_mode,
                        provider: cfg.translate_provider,
                        api_url: cfg.translate_api_url,
                        model: cfg.translate_model,
                        manual: true,
                    })
                    .is_ok()
                {
                    self.show_toast("正在请求在线翻译...");
                } else {
                    self.show_toast("后台翻译队列繁忙，请稍后重试");
                }
            }
            ItemAction::AppendNote(note) => {
                let target = self.resolve_quick_note_path();
                let file_name = target
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Inbox.txt")
                    .to_string();
                match append_quick_note(&target, &note) {
                    Ok(_) => {
                        self.refresh_recent_notes();
                        self.show_toast(&format!("闪念已记录到 {file_name}"));
                    }
                    Err(err) => self.show_toast(&format!("记录失败: {err}")),
                }
            }
            ItemAction::OpenUrl(url) => {
                if is_allowed_http_url(&url) {
                    let _ = open_path(std::path::Path::new(url.trim()), false);
                } else {
                    self.show_toast("已拦截非 HTTP/HTTPS 外部链接");
                }
            }
            ItemAction::OpenSettings => {
                self.open_settings_panel();
            }
            ItemAction::TriggerRebuildIndex => {
                self.shared.files.trigger_local_rebuild();
                self.show_toast("已启动后台低优先级重建索引");
            }
            ItemAction::OpenUserDataDir => {
                let _ = open_path(&self.paths.user_data_dir, false);
            }
            ItemAction::OpenQuickNoteFile => {
                let target = self.resolve_quick_note_path();
                if !target.exists() {
                    if let Some(parent) = target.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let _ = fs::write(&target, "");
                }
                let _ = open_path(&target, false);
            }
            ItemAction::ClearUnpinnedClipboard => {
                if let Ok(imgs) = self.db.clear_unpinned_clipboard() {
                    for p in imgs {
                        let _ = fs::remove_file(p);
                    }
                    self.refresh_clipboard_snapshot();
                    self.show_toast("已清空未置顶剪贴板历史");
                }
            }
            ItemAction::SaveCustomCommand(new_cmd) => {
                let trigger = new_cmd.trigger.clone();
                let mut cfg = self.config_store.get().clone();
                cfg.custom_commands
                    .retain(|c| !c.trigger.eq_ignore_ascii_case(&trigger));
                cfg.custom_commands.push(new_cmd);
                self.sync_shared_config_views(&cfg);
                if self.config_store.update(cfg).is_ok() {
                    self.show_toast(&format!("已保存自定义指令 /{trigger}"));
                } else {
                    self.show_toast("保存自定义指令失败");
                }
            }
            ItemAction::DeleteCustomCommand(trigger) => {
                let mut cfg = self.config_store.get().clone();
                let before = cfg.custom_commands.len();
                cfg.custom_commands
                    .retain(|c| !c.trigger.eq_ignore_ascii_case(&trigger));
                if cfg.custom_commands.len() != before {
                    self.sync_shared_config_views(&cfg);
                    let _ = self.config_store.update(cfg);
                    self.show_toast(&format!("已删除自定义指令 /{trigger}"));
                }
            }
            ItemAction::SystemCommand { kind, title, .. } => {
                let res: ZephResult<()> = match kind {
                    SystemCommandKind::Lock => lock_workstation(),
                    SystemCommandKind::Sleep => suspend_sleep(),
                    SystemCommandKind::Shutdown => shutdown_or_restart(false),
                    SystemCommandKind::Restart => shutdown_or_restart(true),
                    SystemCommandKind::EmptyRecycleBin => empty_recycle_bin(),
                    SystemCommandKind::ToggleMute => {
                        toggle_system_mute();
                        Ok(())
                    }
                    SystemCommandKind::OpenHosts => {
                        let hosts = PathBuf::from(r"C:\Windows\System32\drivers\etc\hosts");
                        reveal_in_explorer(&hosts)
                    }
                    SystemCommandKind::OpenEnvVars => std::process::Command::new("rundll32.exe")
                        .args(["sysdm.cpl,EditEnvironmentVariables"])
                        .spawn()
                        .map(|_| ())
                        .map_err(|e| ZephError::Init(format!("打开环境变量面板失败: {e}"))),
                };
                match res {
                    Ok(()) => {
                        if matches!(
                            kind,
                            SystemCommandKind::EmptyRecycleBin | SystemCommandKind::ToggleMute
                        ) {
                            self.show_toast(&format!("{title} 已执行"));
                        }
                    }
                    Err(err) => self.show_toast(&format!("{err}")),
                }
            }
            ItemAction::StartTimer { secs, label } => {
                let id = self.next_timer_id;
                self.next_timer_id = self.next_timer_id.wrapping_add(1);
                let deadline_unix = now_unix_secs().saturating_add(secs as i64);
                let was_empty = self.active_timers.is_empty();
                self.active_timers.push(ActiveTimer {
                    id,
                    label: label.clone(),
                    deadline_unix,
                });
                if was_empty {
                    self.set_timer(TIMER_COUNTDOWN_TICK, 1000);
                }
                self.show_toast(&format!(
                    "已开始：{label}（{}）",
                    format_remaining_secs(secs)
                ));
            }
            ItemAction::CancelTimer(id) => {
                let before = self.active_timers.len();
                self.active_timers.retain(|t| t.id != id);
                if self.active_timers.is_empty() {
                    self.kill_timer(TIMER_COUNTDOWN_TICK);
                }
                if self.active_timers.len() != before {
                    self.show_toast("已取消倒计时");
                }
            }
            ItemAction::SwitchWindow { hwnd, title } => {
                if let Err(err) = activate_window(hwnd) {
                    self.show_toast(&format!("切换「{title}」失败: {err}"));
                }
            }
            ItemAction::KillProcess { pid, name, .. } => match terminate_process_by_pid(pid) {
                Ok(()) => self.show_toast(&format!("已结束进程 {name} (PID {pid})")),
                Err(err) => self.show_toast(&format!("{err}")),
            },
            ItemAction::OcrClipboardImage { translate } => {
                self.dispatch_clipboard_ocr(translate);
            }
            ItemAction::ConvertFiles {
                sources,
                target,
                label,
            } => {
                self.dispatch_file_conversion(sources, target, &label);
            }
            ItemAction::SwitchMode { .. } | ItemAction::PrefillInput(_) => {}
        }
    }

    fn execute_sub_action(
        &mut self,
        query_prefix: &str,
        item_id: &str,
        primary: ItemAction,
        sub: SubActionKind,
    ) {
        if !query_prefix.is_empty() {
            let _ = self
                .db
                .record_frecency(query_prefix, item_id, now_unix_secs());
        }

        match sub {
            SubActionKind::OpenDefault => self.execute_primary_action("", item_id, primary),
            SubActionKind::RevealInExplorer(path) => {
                let _ = reveal_in_explorer(&path);
            }
            SubActionKind::CopyPath(path_str) => {
                if set_clipboard_text(&path_str).is_ok() {
                    self.show_toast("已复制完整路径");
                }
            }
            SubActionKind::RunAsAdmin(path) => {
                if let Err(err) = open_path(&path, true) {
                    self.show_toast(&format!("提权运行失败: {err}"));
                }
            }
            SubActionKind::TogglePinClipboard(id) => {
                if let Ok(pinned) = self.db.toggle_clipboard_pin(id) {
                    self.refresh_clipboard_snapshot();
                    self.show_toast(if pinned {
                        "已置顶剪贴板条目"
                    } else {
                        "已取消置顶"
                    });
                }
            }
            SubActionKind::DeleteClipboard(id) => {
                if let Ok(maybe_img) = self.db.delete_clipboard_item(id) {
                    if let Some(p) = maybe_img {
                        let _ = fs::remove_file(p);
                    }
                    self.refresh_clipboard_snapshot();
                    self.show_toast("已删除剪贴板记录");
                }
            }
            SubActionKind::ClearUnpinnedClipboard => {
                if let Ok(imgs) = self.db.clear_unpinned_clipboard() {
                    for p in imgs {
                        let _ = fs::remove_file(p);
                    }
                    self.refresh_clipboard_snapshot();
                    self.show_toast("已清空未置顶历史（置顶项已保留）");
                }
            }
            SubActionKind::ShowPreview { title, text } => {
                self.state.show_inline_preview(title, text);
                self.render_now();
                self.start_anim_timer();
            }
            SubActionKind::DeleteCustomCommand(trigger) => {
                let mut cfg = self.config_store.get().clone();
                let before = cfg.custom_commands.len();
                cfg.custom_commands
                    .retain(|c| !c.trigger.eq_ignore_ascii_case(&trigger));
                if cfg.custom_commands.len() != before {
                    self.sync_shared_config_views(&cfg);
                    let _ = self.config_store.update(cfg);
                    self.show_toast(&format!("已删除自定义指令 /{trigger}"));
                    if self.state.is_visible() {
                        let effect = self.state.on_query_changed();
                        self.apply_effect(effect);
                    }
                }
            }
            SubActionKind::ConvertFile {
                source,
                target,
                label,
            } => {
                self.dispatch_file_conversion(vec![source], target, &label);
            }
            SubActionKind::PrefillInput(_) => {}
        }
    }

    fn resolve_quick_note_path(&self) -> PathBuf {
        let cfg = self.config_store.get();
        cfg.quick_note_path
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                self.paths
                    .default_inbox_file_for_format(&cfg.quick_note_format)
            })
    }

    fn cancel_hotkey_recording(&mut self) {
        if self.state.settings.recording_hotkey.is_some() {
            self.state.settings.recording_hotkey = None;
            if !self.state.fullscreen_suppressed
                && let Some(hk) = &mut self.hotkey
            {
                let _ = hk.resume();
            }
        }
    }

    fn finish_record_hotkey(&mut self, target: HotkeyTarget, vk: u16) {
        if vk == VK_ESCAPE.0 {
            self.cancel_hotkey_recording();
            let snap = self.build_settings_snapshot();
            self.state.settings.rebuild(&snap);
            self.render_now();
            self.show_toast("已取消热键录制");
            return;
        }
        if is_modifier_vk(vk) {
            return;
        }

        let ctrl = is_key_down(VK_CONTROL.0 as i32);
        let alt = is_key_down(VK_MENU.0 as i32);
        let shift = is_key_down(VK_SHIFT.0 as i32);
        let win = is_key_down(VK_LWIN.0 as i32) || is_key_down(VK_RWIN.0 as i32);

        let Some(combo) = format_hotkey_from_vk(ctrl, alt, shift, win, vk) else {
            self.show_toast("需包含 Ctrl / Alt / Win 修饰键或 F1~F12");
            return;
        };

        // 先恢复热键管理器至非挂起态，让系统真实校验目标组合键是否被其他软件占用
        self.state.settings.recording_hotkey = None;
        if let Some(hk) = &mut self.hotkey
            && !self.state.fullscreen_suppressed
        {
            let _ = hk.resume();
        }

        let update_res = if let Some(hk) = &mut self.hotkey {
            match target {
                HotkeyTarget::Toggle => hk.update_toggle_hotkey(&combo),
                HotkeyTarget::Clipboard => hk.update_clipboard_hotkey(&combo),
            }
        } else {
            Ok(combo.clone())
        };

        match update_res {
            Ok(canonical) => {
                let mut cfg = self.config_store.get().clone();
                match target {
                    HotkeyTarget::Toggle => cfg.hotkey = canonical.clone(),
                    HotkeyTarget::Clipboard => cfg.clipboard_hotkey = canonical.clone(),
                }
                let _ = self.config_store.update(cfg);
                let snap = self.build_settings_snapshot();
                self.state.settings.rebuild(&snap);
                self.render_now();
                let label = match target {
                    HotkeyTarget::Toggle => "全局呼出热键",
                    HotkeyTarget::Clipboard => "剪贴板热键",
                };
                self.show_toast(&format!("{label}已更新为 {canonical}"));
            }
            Err(err) => {
                let snap = self.build_settings_snapshot();
                self.state.settings.rebuild(&snap);
                self.render_now();
                self.show_toast(&format!("{err}"));
            }
        }
    }

    fn refresh_recent_notes(&self) {
        let target = self.resolve_quick_note_path();
        let notes: Arc<[QuickNoteEntry]> = Arc::from(read_recent_notes(&target, 5));
        if let Ok(mut guard) = self.shared.recent_notes.write() {
            *guard = notes;
        }
    }

    fn refresh_clipboard_snapshot(&mut self) {
        let items: Arc<[ClipRecord]> = Arc::from(self.db.query_clipboard_items("", 120));
        if let Ok(mut guard) = self.shared.clipboard.write() {
            *guard = items;
        }
        if self.state.is_visible() && self.state.search_mode == SearchMode::Clipboard {
            let effect = self.state.on_query_changed();
            self.apply_effect(effect);
        }
    }

    fn dispatch_file_conversion(
        &mut self,
        sources: Vec<PathBuf>,
        target: ConvertTarget,
        label: &str,
    ) {
        if self
            .io_tx
            .try_send(IoTask::ConvertFiles { sources, target })
            .is_ok()
        {
            self.show_toast(&format!("正在转换：{label}..."));
        } else {
            self.show_toast("后台任务队列繁忙，请稍后重试");
        }
    }

    fn dispatch_update_check(&mut self, manual: bool) {
        if matches!(
            self.update_state,
            UpdateUiState::Checking | UpdateUiState::Downloading { .. }
        ) {
            if manual {
                self.show_toast("更新任务正在进行中...");
            }
            return;
        }
        self.update_state = UpdateUiState::Checking;
        self.refresh_settings_if_visible();
        if self
            .io_tx
            .try_send(IoTask::CheckUpdate {
                is_portable: self.paths.is_portable,
                manual,
            })
            .is_ok()
        {
            if manual {
                self.show_toast("正在检查新版本...");
            }
        } else {
            self.update_state = UpdateUiState::Failed("后台任务队列繁忙，请稍后重试".into());
            self.refresh_settings_if_visible();
            if manual {
                self.show_toast("后台任务队列繁忙，请稍后重试");
            }
        }
    }

    fn refresh_settings_if_visible(&mut self) {
        if self.state.is_visible() && self.state.mode == IslandMode::Settings {
            let snap = self.build_settings_snapshot();
            self.state.settings.rebuild(&snap);
            self.render_now();
        }
    }

    fn dispatch_clipboard_ocr(&mut self, translate: bool) {
        let Some(source) = read_clipboard_image_source() else {
            self.show_toast("剪贴板中未检测到截图或图片文件");
            return;
        };
        let cfg = self.config_store.get().clone();
        if self
            .io_tx
            .try_send(IoTask::OcrImage {
                source,
                translate,
                mode: cfg.translate_mode,
                provider: cfg.translate_provider,
                api_url: cfg.translate_api_url,
                model: cfg.translate_model,
            })
            .is_ok()
        {
            self.show_toast(if translate {
                "正在离线识别截图并翻译..."
            } else {
                "正在离线识别截图文字..."
            });
        } else {
            self.show_toast("后台任务队列繁忙，请稍后重试");
        }
    }

    fn on_clipboard_update(&mut self) {
        let excluded = self.config_store.get().clipboard_excluded_apps.clone();
        let Some(payload) = capture_clipboard_payload(&excluded) else {
            return;
        };
        let now = now_unix_secs();
        match &payload {
            ClipboardPayload::Text(t) => self.recent_clipboard.record_text(t, now),
            ClipboardPayload::Image(_) => self.recent_clipboard.record_image(now),
            ClipboardPayload::Files(files) => {
                self.recent_clipboard.record_files(files.clone(), now)
            }
        }
        let cfg = self.config_store.get();
        let _ = self.io_tx.try_send(IoTask::PersistClipboard {
            payload,
            max_items: cfg.clipboard_max_items,
            max_days: cfg.clipboard_max_days,
            max_image_mb: cfg.clipboard_max_image_mb,
        });
    }

    fn drain_search_responses(&mut self) {
        let mut latest: Option<SearchResponse> = None;
        while let Ok(resp) = self.search_rx.try_recv() {
            latest = Some(resp);
        }
        if let Some(resp) = latest
            && self.state.apply_search_results(resp.generation, resp.items)
        {
            self.start_anim_timer();
            self.render_now();
        }
    }

    fn drain_io_results(&mut self) {
        while let Ok(res) = self.io_rx.try_recv() {
            match res {
                IoResult::ClipboardSnapshot(items) => {
                    if let Ok(mut guard) = self.shared.clipboard.write() {
                        *guard = items;
                    }
                    if self.state.is_visible() && self.state.search_mode == SearchMode::Clipboard {
                        let effect = self.state.on_query_changed();
                        self.apply_effect(effect);
                    }
                }
                IoResult::UserAssetsRefreshed {
                    scripts,
                    recent_notes,
                } => {
                    if let Ok(mut guard) = self.shared.scripts.write() {
                        *guard = scripts;
                    }
                    if let Ok(mut guard) = self.shared.recent_notes.write() {
                        *guard = recent_notes;
                    }
                    if self.state.is_visible()
                        && matches!(
                            self.state.search_mode,
                            SearchMode::Commands | SearchMode::QuickNote
                        )
                    {
                        let effect = self.state.on_query_changed();
                        self.apply_effect(effect);
                    }
                }
                IoResult::ScriptFinished {
                    title,
                    mode,
                    result,
                } => match result {
                    Ok(out) => {
                        if out.timed_out {
                            self.show_toast(&format!("{title} 超时已安全终止"));
                        } else if mode == ScriptMode::Inline {
                            let combined = match (out.stdout.is_empty(), out.stderr.is_empty()) {
                                (false, false) => format!("{}\n{}", out.stdout, out.stderr),
                                (false, true) => out.stdout,
                                (true, false) => out.stderr,
                                (true, true) => "(脚本执行完成，无输出内容)".to_string(),
                            };
                            if self.state.is_visible() {
                                self.state.show_inline_preview(title, combined);
                                self.start_anim_timer();
                                self.render_now();
                            } else {
                                self.show_toast(&format!("{title} 已完成"));
                            }
                        } else if out.success {
                            self.show_toast(&format!("{title} 已完成"));
                        } else {
                            self.show_toast(&format!(
                                "{title} 返回非零 ({:?})",
                                out.exit_code.unwrap_or(-1)
                            ));
                        }
                    }
                    Err(err) => {
                        self.show_toast(&format!("{title} 失败: {err}"));
                    }
                },
                IoResult::TranslateFinished {
                    query,
                    manual,
                    result,
                } => match result {
                    Ok(translated) => {
                        if let Ok(mut guard) = self.shared.online_translation.write() {
                            *guard = Some((
                                query.clone(),
                                translated.text.clone(),
                                translated.engine_label.clone(),
                            ));
                        }
                        if self.state.is_visible() {
                            if self.state.search_mode == SearchMode::Translate {
                                let effect = self.state.on_query_changed();
                                self.apply_effect(effect);
                            } else if manual {
                                self.state.show_inline_preview(
                                    format!("翻译（{}）：{query}", translated.engine_label),
                                    translated.text,
                                );
                                self.start_anim_timer();
                                self.render_now();
                            }
                        }
                    }
                    Err(err) => {
                        if manual {
                            self.show_toast(&err.to_string());
                        }
                    }
                },
                IoResult::OcrFinished { translate, result } => match result {
                    Ok((ocr_text, maybe_translated)) => {
                        if let Some(tr) = maybe_translated {
                            let _ = set_clipboard_text(&tr.text);
                            let preview_body = format!(
                                "【译文 · {}】\n{}\n\n【识别原文】\n{}",
                                tr.engine_label, tr.text, ocr_text
                            );
                            if self.state.is_visible() {
                                self.state.show_inline_preview_with_copy(
                                    format!("截图翻译（{}）· 已自动复制译文", tr.engine_label),
                                    preview_body,
                                    Some(tr.text),
                                );
                                self.start_anim_timer();
                                self.render_now();
                            } else {
                                self.show_toast("截图翻译完成，译文已复制到剪贴板");
                            }
                        } else {
                            let _ = set_clipboard_text(&ocr_text);
                            if self.state.is_visible() {
                                self.state.show_inline_preview(
                                    if translate {
                                        "截图取字（离线 OCR · 翻译失败已保留原文）".to_string()
                                    } else {
                                        "截图取字（离线 OCR · 已自动复制）".to_string()
                                    },
                                    ocr_text,
                                );
                                self.start_anim_timer();
                                self.render_now();
                            } else {
                                self.show_toast("已识别并复制截图文字");
                            }
                        }
                    }
                    Err(err) => {
                        self.show_toast(&format!("{err}"));
                    }
                },
                IoResult::ConvertFinished { result } => match result {
                    Ok(outcome) => {
                        self.show_toast_for(&outcome.summary, 3000);
                        let _ = reveal_in_explorer(&outcome.output_path);
                    }
                    Err(err) => {
                        self.show_toast_for(&format!("{err}"), 3500);
                    }
                },
                IoResult::UpdateChecked { manual, result } => match result {
                    Ok(UpdateCheckOutcome::UpToDate { current }) => {
                        self.update_state = UpdateUiState::UpToDate;
                        self.refresh_settings_if_visible();
                        if manual {
                            self.show_toast(&format!("当前已是最新版本 v{current}"));
                        }
                    }
                    Ok(UpdateCheckOutcome::Available(info)) => {
                        let should_auto_dl =
                            self.config_store.get().auto_update && info.sha256sums_url.is_some();
                        if should_auto_dl {
                            let ver = info.version.clone();
                            self.update_state = UpdateUiState::Downloading {
                                version: ver.clone(),
                            };
                            self.refresh_settings_if_visible();
                            if self
                                .io_tx
                                .try_send(IoTask::DownloadUpdate {
                                    info,
                                    updates_dir: self.paths.updates_cache_dir(),
                                    manual,
                                })
                                .is_ok()
                            {
                                if manual {
                                    self.show_toast(&format!(
                                        "发现新版本 v{ver}，正在后台下载并校验..."
                                    ));
                                }
                            } else {
                                self.update_state =
                                    UpdateUiState::Failed("后台任务队列繁忙，请稍后重试".into());
                                self.refresh_settings_if_visible();
                            }
                        } else {
                            let ver = info.version.clone();
                            self.update_state = UpdateUiState::Available { info };
                            self.refresh_settings_if_visible();
                            if manual {
                                self.show_toast_for(
                                    &format!("发现新版本 v{ver}，点击设置项即可下载更新"),
                                    3000,
                                );
                            }
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        self.update_state = UpdateUiState::Failed(msg.clone());
                        self.refresh_settings_if_visible();
                        if manual {
                            self.show_toast_for(&msg, 3000);
                        }
                    }
                },
                IoResult::UpdateDownloaded {
                    info,
                    manual,
                    result,
                } => match result {
                    Ok(package_path) => {
                        let ver = info.version.clone();
                        self.update_state = UpdateUiState::Ready { info, package_path };
                        self.refresh_settings_if_visible();
                        if !self.state.fullscreen_suppressed || manual {
                            self.show_toast_for(
                                &format!("新版本 v{ver} 已校验就绪，打开设置一键升级"),
                                3500,
                            );
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        self.update_state = UpdateUiState::Failed(msg.clone());
                        self.refresh_settings_if_visible();
                        if manual {
                            self.show_toast_for(&msg, 3500);
                        }
                    }
                },
                IoResult::RatesUpdated(table) => {
                    self.rates = table;
                }
            }
        }
    }

    fn render_now(&mut self) {
        if !self.state.is_visible() {
            return;
        }
        let Some(renderer) = &mut self.renderer else {
            return;
        };

        let result = match renderer.render(&self.state, self.caret_visible) {
            Ok(pos) => Ok(pos),
            Err(ZephError::GraphicsDeviceLost) => {
                if renderer.recreate().is_ok() {
                    renderer.render(&self.state, self.caret_visible)
                } else {
                    Ok(None)
                }
            }
            Err(err) => Err(err),
        };

        if let Ok(Some(caret)) = result {
            self.last_caret = caret;
            ime::sync_caret_position(self.hwnd, caret.x, caret.y, caret.line_height);
        }
    }

    fn on_anim_tick(&mut self) {
        if !self.state.is_visible() {
            self.stop_anim_timer();
            return;
        }
        let now = self.clock.now();
        let dt = self.clock.elapsed_secs(self.last_anim_tick, now);
        self.last_anim_tick = now;

        let still_moving = self.state.springs.step(dt);
        self.render_now();
        if !still_moving {
            self.stop_anim_timer();
        }
    }

    fn on_mouse_click(&mut self, phys_x: i32, phys_y: i32, is_left: bool) {
        if !self.state.is_visible() {
            return;
        }
        let scale = self.dpi as f32 / 96.0;
        let lx = phys_x as f32 / scale;
        let ly = phys_y as f32 / scale;

        let show_submenu = self.state.mode == IslandMode::SubMenu;
        let visible_rows = if self.state.mode == IslandMode::InlinePreview {
            0
        } else {
            self.state.results.len()
        };
        let (sel_vis_idx, sel_has_sub) = self.state.selected_vis_row_info();
        let layout = compute_frame_layout_ex(
            self.state.springs.width.value,
            self.state.springs.height.value,
            self.state.springs.corner_radius.value,
            visible_rows,
            show_submenu,
            self.state.prefix_label(),
            sel_vis_idx,
            sel_has_sub,
        );

        if !hit_test_capsule(layout.capsule, layout.corner_radius, lx, ly) {
            self.hide_launcher();
            return;
        }

        if is_left && self.state.mode == IslandMode::Settings {
            let hdr = compute_settings_header_layout(layout.capsule);
            if hdr.back_btn_rect.contains(lx, ly) {
                self.cancel_hotkey_recording();
                let effect = self.state.exit_settings_to_search(None);
                self.apply_effect(effect);
                self.set_timer(TIMER_CARET, 530);
                return;
            }
            for (idx, tab_rect) in hdr.tab_rects.iter().enumerate() {
                if tab_rect.contains(lx, ly)
                    && let Some(&(tab, _)) = SETTINGS_TABS.get(idx)
                {
                    self.cancel_hotkey_recording();
                    let snap = self.build_settings_snapshot();
                    self.state.settings.set_tab(tab, &snap);
                    self.render_now();
                    return;
                }
            }
            let (_, vis) = self.state.settings.visible_window();
            let rects = compute_settings_row_rects(layout.capsule, vis.len());
            for (idx, row) in rects.iter().enumerate() {
                if row.contains(lx, ly) {
                    if let Some(action) = self.state.settings.action_at_visible(idx) {
                        self.execute_settings_action(action);
                    }
                    return;
                }
            }
            return;
        }

        if is_left
            && let Some(gear_rect) = layout.settings_btn_rect
            && gear_rect.contains(lx, ly)
        {
            self.open_settings_panel();
            return;
        }

        if is_left && self.state.mode != IslandMode::InlinePreview {
            for (idx, pill) in layout.mode_pill_rects.iter().enumerate() {
                if pill.contains(lx, ly)
                    && let Some(&(mode, _)) = MODE_BAR_TABS.get(idx)
                {
                    let effect = self.state.set_search_mode(mode);
                    self.apply_effect(effect);
                    return;
                }
            }
            let (start_idx, vis_items) = self.state.visible_results_window();
            let vis_len = vis_items.len();
            for (vis_idx, row) in layout.row_rects.iter().enumerate() {
                if row.contains(lx, ly) && vis_idx < vis_len {
                    self.state.selected_index = start_idx + vis_idx;
                    let effect = self.state.on_key_enter();
                    self.apply_effect(effect);
                    return;
                }
            }
        }
    }

    fn on_mouse_move(&mut self, phys_x: i32, phys_y: i32) {
        if !self.state.is_visible() {
            return;
        }
        if !self.tracking_mouse_leave {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: 注册一次性鼠标离开窗口事件，绝不产生轮询开销。
            unsafe {
                let _ = TrackMouseEvent(&raw mut tme);
            }
            self.tracking_mouse_leave = true;
        }

        let scale = self.dpi as f32 / 96.0;
        let lx = phys_x as f32 / scale;
        let ly = phys_y as f32 / scale;

        let hovered = if self.state.mode == IslandMode::Settings {
            let layout = compute_frame_layout_ex(
                self.state.springs.width.value,
                self.state.springs.height.value,
                self.state.springs.corner_radius.value,
                0,
                false,
                None,
                None,
                false,
            );
            let (_, vis) = self.state.settings.visible_window();
            let rects = compute_settings_row_rects(layout.capsule, vis.len());
            rects.iter().position(|r| r.contains(lx, ly))
        } else if matches!(
            self.state.mode,
            IslandMode::ExpandedList | IslandMode::SubMenu
        ) {
            let (sel_vis_idx, sel_has_sub) = self.state.selected_vis_row_info();
            let layout = compute_frame_layout_ex(
                self.state.springs.width.value,
                self.state.springs.height.value,
                self.state.springs.corner_radius.value,
                self.state.results.len(),
                self.state.mode == IslandMode::SubMenu,
                self.state.prefix_label(),
                sel_vis_idx,
                sel_has_sub,
            );
            let (_, vis) = self.state.visible_results_window();
            layout
                .row_rects
                .iter()
                .take(vis.len())
                .position(|r| r.contains(lx, ly))
        } else {
            None
        };

        if self.state.set_hovered_row(hovered) {
            self.start_anim_timer();
            self.render_now();
        }
    }

    fn on_mouse_leave(&mut self) {
        self.tracking_mouse_leave = false;
        if self.state.set_hovered_row(None) {
            self.start_anim_timer();
            self.render_now();
        }
    }

    fn cancel_modifier_keycap_hold(&mut self) {
        self.kill_timer(TIMER_KEYCAP_HOLD);
        if self.state.on_modifier_released() {
            self.start_anim_timer();
            self.render_now();
        }
    }

    fn on_keyup(&mut self, vk: u16) {
        if vk == VK_CONTROL.0 || vk == VK_MENU.0 {
            let still_down = is_key_down(VK_CONTROL.0 as i32) || is_key_down(VK_MENU.0 as i32);
            if !still_down {
                self.cancel_modifier_keycap_hold();
            }
        }
    }

    fn on_keydown(&mut self, vk: u16) {
        if !self.state.is_visible() {
            return;
        }

        // 若配置中心正处于热键按键录制态，优先拦截组合键而不触发常规导航
        if self.state.mode == IslandMode::Settings
            && let Some(target) = self.state.settings.recording_hotkey
        {
            self.finish_record_hotkey(target, vk);
            return;
        }

        // 旁路监听 Ctrl/Alt 修饰键 300ms 长按以显现渐进式键帽，绝不拦截任何组合快捷键
        if vk == VK_CONTROL.0 || vk == VK_MENU.0 {
            if !self.state.keycap_hold_pending && !self.state.modifier_keycaps_active {
                self.state.keycap_hold_pending = true;
                self.set_timer(TIMER_KEYCAP_HOLD, 300);
            }
            return;
        } else if self.state.keycap_hold_pending || self.state.modifier_keycaps_active {
            self.cancel_modifier_keycap_hold();
        }

        let shift = is_key_down(VK_SHIFT.0 as i32);
        let ctrl = is_key_down(VK_CONTROL.0 as i32);

        // Ctrl + , 随时直达配置中心（配置页内再次按 Ctrl+, 退回搜索框）
        if ctrl && vk == VK_OEM_COMMA.0 {
            if self.state.mode == IslandMode::Settings {
                let effect = self.state.exit_settings_to_search(None);
                self.apply_effect(effect);
                self.set_timer(TIMER_CARET, 530);
            } else {
                self.open_settings_panel();
            }
            return;
        }

        // 配置中心内支持 ← / → / Tab / Ctrl+1~4 快速切换四大分栏
        if self.state.mode == IslandMode::Settings {
            if ctrl && (0x31..=0x34).contains(&vk) {
                let idx = (vk - 0x31) as usize;
                if let Some(tab) = SettingsTab::from_index(idx) {
                    let snap = self.build_settings_snapshot();
                    self.state.settings.set_tab(tab, &snap);
                    self.render_now();
                    return;
                }
            }
            if vk == VK_LEFT.0 || (vk == VK_TAB.0 && shift) {
                let snap = self.build_settings_snapshot();
                self.state.settings.cycle_tab(-1, &snap);
                self.render_now();
                return;
            }
            if vk == VK_RIGHT.0 || vk == VK_TAB.0 {
                let snap = self.build_settings_snapshot();
                self.state.settings.cycle_tab(1, &snap);
                self.render_now();
                return;
            }
        }

        if ctrl && vk == VK_A.0 {
            self.state.input.select_all();
            self.apply_effect(UiEffect::Redraw);
            return;
        }
        if ctrl && vk == VK_C.0 {
            let copied = self
                .state
                .input
                .selected_text()
                .map(str::to_string)
                .or_else(|| {
                    self.state
                        .results
                        .get(self.state.selected_index)
                        .map(|item| item.title.clone())
                });
            if let Some(text) = copied
                && !text.is_empty()
                && set_clipboard_text(&text).is_ok()
            {
                self.show_toast("已复制到剪贴板");
            }
            return;
        }
        if ctrl && vk == VK_X.0 {
            if let Some(cut) = self.state.input.cut_selection() {
                let _ = set_clipboard_text(&cut);
                let effect = self.state.on_query_changed();
                self.apply_effect(effect);
            }
            return;
        }
        if ctrl && vk == VK_V.0 {
            let prefer_image = self.state.search_mode == SearchMode::Translate
                || self.state.input.text().trim().eq_ignore_ascii_case("/ocr");
            if prefer_image && read_clipboard_image_source().is_some() {
                let translate = !self.state.input.text().trim().eq_ignore_ascii_case("/ocr");
                self.dispatch_clipboard_ocr(translate);
                return;
            }
            if let Some(text) = get_clipboard_text()
                && !text.is_empty()
            {
                let single_line = text.replace(['\r', '\n'], " ");
                self.state.input.insert_str(&single_line);
                let effect = self.state.on_query_changed();
                self.apply_effect(effect);
                return;
            }
            // 剪贴板无文本时自动探测截图位图/图片文件，直接识图翻译
            if read_clipboard_image_source().is_some() {
                self.dispatch_clipboard_ocr(true);
            }
            return;
        }

        // Ctrl + 1 ~ Ctrl + 5 随时一键直达顶部模式选择条（搜索/计算/翻译/指令/速记）
        if ctrl && (0x31..=0x35).contains(&vk) {
            let idx = (vk - 0x31) as usize;
            if let Some(&(mode, _)) = MODE_BAR_TABS.get(idx) {
                let effect = self.state.set_search_mode(mode);
                self.apply_effect(effect);
                return;
            }
        }

        let empty_for_mode_nav = !shift
            && !ctrl
            && self.state.input.text().is_empty()
            && !self.state.input.has_composition()
            && matches!(
                self.state.mode,
                IslandMode::ExpandedBar | IslandMode::ExpandedList
            );

        let effect = match vk {
            x if x == VK_ESCAPE.0 => {
                if self.state.input.has_composition() {
                    ime::cancel_composition(self.hwnd);
                }
                self.state.on_key_escape()
            }
            x if x == VK_UP.0 => self.state.on_key_up(),
            x if x == VK_DOWN.0 => self.state.on_key_down(),
            x if x == VK_PRIOR.0 => self.state.on_key_page(false),
            x if x == VK_NEXT.0 => self.state.on_key_page(true),
            x if x == VK_TAB.0 => self.state.on_key_tab(),
            x if x == VK_RETURN.0 => self.state.on_key_enter(),
            x if x == VK_BACK.0 => self.state.on_backspace(),
            x if x == VK_DELETE.0 => {
                if !self.state.input.has_composition() && self.state.input.delete() {
                    self.state.on_query_changed()
                } else {
                    UiEffect::None
                }
            }
            x if x == VK_LEFT.0 => {
                if empty_for_mode_nav {
                    self.state.cycle_mode_bar(-1)
                } else {
                    self.state.input.move_left(shift);
                    UiEffect::Redraw
                }
            }
            x if x == VK_RIGHT.0 => {
                if empty_for_mode_nav {
                    self.state.cycle_mode_bar(1)
                } else {
                    self.state.input.move_right(shift);
                    UiEffect::Redraw
                }
            }
            x if x == VK_HOME.0 => {
                self.state.input.move_home(shift);
                UiEffect::Redraw
            }
            x if x == VK_END.0 => {
                self.state.input.move_end(shift);
                UiEffect::Redraw
            }
            _ => UiEffect::None,
        };

        self.apply_effect(effect);
    }

    fn on_char(&mut self, code_unit: u16) {
        if !self.state.is_visible() || self.state.input.has_composition() {
            return;
        }

        if (0xD800..=0xDBFF).contains(&code_unit) {
            self.pending_high_surrogate = Some(code_unit);
            return;
        }
        let ch = if (0xDC00..=0xDFFF).contains(&code_unit) {
            let Some(high) = self.pending_high_surrogate.take() else {
                return;
            };
            let pair = [high, code_unit];
            match char::decode_utf16(pair).next() {
                Some(Ok(c)) => c,
                _ => return,
            }
        } else {
            self.pending_high_surrogate = None;
            match char::from_u32(code_unit as u32) {
                Some(c) => c,
                None => return,
            }
        };

        if ch.is_control() {
            return;
        }
        self.state.input.insert_char(ch);
        let effect = self.state.on_query_changed();
        self.apply_effect(effect);
    }

    fn on_ime_composition(&mut self, lparam: LPARAM) -> bool {
        let update = ime::read_composition(self.hwnd, lparam);
        let mut handled = false;

        if let Some(committed) = update.committed {
            self.state.input.commit_composition(&committed);
            let effect = self.state.on_query_changed();
            self.apply_effect(effect);
            handled = true;
        }

        if let Some((comp_text, cursor_chars)) = update.composition {
            if comp_text.is_empty() {
                self.state.input.cancel_composition();
            } else {
                self.state.input.set_composition(comp_text, cursor_chars);
            }
            self.apply_effect(UiEffect::Redraw);
            handled = true;
        }

        handled
    }

    fn execute_tray_action(&mut self, action: TrayAction) {
        match action {
            TrayAction::ToggleLauncher => self.toggle_launcher(),
            TrayAction::OpenSettings => self.open_settings_panel(),
            TrayAction::RebuildIndex => {
                self.shared.files.trigger_local_rebuild();
                self.show_toast("正在后台重建本地全盘索引");
            }
            TrayAction::OpenConfigDir => {
                let _ = open_path(&self.paths.user_data_dir, false);
            }
            TrayAction::ToggleFullscreenDnd => {
                self.state.dnd_enabled = !self.state.dnd_enabled;
                let mut cfg = self.config_store.get().clone();
                cfg.dnd_enabled = self.state.dnd_enabled;
                let _ = self.config_store.update(cfg);
                self.refresh_fullscreen_dnd();
                let tip = if self.state.dnd_enabled {
                    "全屏免打扰已开启"
                } else {
                    "全屏免打扰已关闭"
                };
                self.show_toast(tip);
            }
            TrayAction::Exit => {
                // SAFETY: 发送 WM_QUIT 干净退出消息循环。
                unsafe {
                    PostQuitMessage(0);
                }
            }
        }
    }

    fn start_anim_timer(&mut self) {
        if !self.anim_running {
            self.last_anim_tick = self.clock.now();
            self.set_timer(TIMER_ANIM, 8);
            self.anim_running = true;
        }
    }

    fn stop_anim_timer(&mut self) {
        if self.anim_running {
            self.kill_timer(TIMER_ANIM);
            self.anim_running = false;
        }
    }

    fn sync_placeholder_timer(&self) {
        if self.state.should_cycle_placeholder() {
            self.set_timer(TIMER_PLACEHOLDER_CYCLE, 4500);
        } else {
            self.kill_timer(TIMER_PLACEHOLDER_CYCLE);
        }
    }

    fn set_timer(&self, id: usize, elapse_ms: u32) {
        // SAFETY: hwnd 有效且在 UI 主线程操作定时器。
        unsafe {
            let _ = SetTimer(Some(self.hwnd), id, elapse_ms, None);
        }
    }

    fn kill_timer(&self, id: usize) {
        // SAFETY: hwnd 有效。
        unsafe {
            let _ = KillTimer(Some(self.hwnd), id);
        }
    }
}

/// 启动 ZephBar 主事件循环（含存储、异步 Search Worker、2 线程 IO 池与后台索引服务）
pub fn run() -> ZephResult<()> {
    let paths = AppPaths::resolve_and_init()?;
    let config_store = ConfigStore::load_or_create(paths.config_file())?;
    let db = StorageDb::open(&paths.sqlite_db_file())?;

    let initial_clips = db.query_clipboard_items("", 120);
    let file_search = Arc::new(TieredFileSearch::new(
        paths.file_index_file(),
        config_store.get().index_exclude_dirs.clone(),
    ));
    let initial_notes_path = config_store
        .get()
        .quick_note_path
        .as_ref()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            paths.default_inbox_file_for_format(&config_store.get().quick_note_format)
        });
    let initial_notes = read_recent_notes(&initial_notes_path, 5);
    let shared = Arc::new(SharedSearchData {
        apps: RwLock::new(Arc::from(Vec::new())),
        scripts: RwLock::new(Arc::from(scan_scripts(&paths.scripts_dir()))),
        custom_commands: RwLock::new(Arc::from(config_store.get().custom_commands.clone())),
        default_search_url: RwLock::new(config_store.get().default_search_url.clone()),
        clipboard: RwLock::new(Arc::from(initial_clips)),
        recent_notes: RwLock::new(Arc::from(initial_notes)),
        offline_dict: RwLock::new(None),
        online_translation: RwLock::new(None),
        files: Arc::clone(&file_search),
        latest_search_gen: AtomicU64::new(0),
    });

    let (search_tx, worker_rx) = unbounded::<SearchRequest>();
    let (worker_tx, search_rx) = unbounded::<SearchResponse>();
    let (io_tx, io_worker_rx) = bounded::<IoTask>(32);
    let (io_worker_tx, io_rx) = unbounded::<IoResult>();

    let rates_path = paths.rates_cache_file();
    let dict_path = paths.dict_file();
    let db_path = paths.sqlite_db_file();
    let clip_images_dir = paths.clipboard_images_dir();

    let ctx_cell = Box::new(RefCell::new(AppContext::new(
        paths,
        config_store,
        db,
        Arc::clone(&shared),
        WorkerChannels {
            search_tx,
            search_rx,
            io_tx: io_tx.clone(),
            io_rx,
        },
    )));
    let ctx_ptr: *const RefCell<AppContext> = &raw const *ctx_cell;

    let (hwnd, dpi) = create_main_window(main_wnd_proc, ctx_ptr.cast_mut().cast())?;
    {
        let mut ctx = ctx_cell.borrow_mut();
        ctx.hwnd = hwnd;
        ctx.dpi = dpi;

        let is_win11 = is_windows_11_or_newer();
        let renderer = LiquidGlassRenderer::new(hwnd, dpi, is_win11)?;
        ctx.renderer = Some(renderer);

        let tray = TrayIcon::create(hwnd)?;
        let toggle_spec = ctx.config_store.get().hotkey.clone();
        let clip_spec = ctx.config_store.get().clipboard_hotkey.clone();
        let hotkey = match GlobalHotkey::register_from_config(hwnd, &toggle_spec, &clip_spec) {
            Ok(hk) => hk,
            Err(ZephError::HotkeyConflict { shortcut }) => {
                tray.show_warning_balloon(
                    "ZephBar 热键冲突",
                    &format!("热键 {shortcut} 已被其他程序占用，可通过托盘打开配置页修改热键。"),
                );
                GlobalHotkey::inactive(hwnd, &toggle_spec, &clip_spec)
            }
            Err(err) => return Err(err),
        };
        ctx.hotkey = Some(hotkey);
        ctx.tray = Some(tray);
        ctx.toast = ToastWindow::create().ok();
        ctx.pill_idle = PillIdleWindow::create(hwnd).ok();
        ctx._clipboard_listener = Some(ClipboardListener::register(hwnd));
        ctx._fullscreen_hook = FullscreenHook::install(hwnd);
    }

    // 启动固定 Search Worker 线程（带队列积压跳过 + 零拷贝 Arc 快照 + 独立 WAL 读连接查 Frecency）
    let worker_hwnd_raw = hwnd.0 as isize;
    let worker_shared = Arc::clone(&shared);
    let search_db_path = db_path.clone();
    thread::Builder::new()
        .name("zeph-search-worker".to_string())
        .spawn(move || {
            let mut search_db = StorageDb::open(&search_db_path).ok();
            while let Ok(mut req) = worker_rx.recv() {
                while let Ok(newer) = worker_rx.try_recv() {
                    req = newer;
                }
                let req_gen = req.generation;
                let is_cancelled =
                    || worker_shared.latest_search_gen.load(Ordering::Acquire) != req_gen;
                if is_cancelled() {
                    continue;
                }

                // 仅递增 4 次原子引用计数（零 Vec/String 深拷贝）
                let apps_snap: Arc<[AppEntry]> = worker_shared
                    .apps
                    .read()
                    .map(|g| Arc::clone(&*g))
                    .unwrap_or_else(|_| Arc::from(Vec::new()));
                let scripts_snap: Arc<[ScriptEntry]> = worker_shared
                    .scripts
                    .read()
                    .map(|g| Arc::clone(&*g))
                    .unwrap_or_else(|_| Arc::from(Vec::new()));
                let custom_cmds_snap: Arc<[CustomCommandConfig]> = worker_shared
                    .custom_commands
                    .read()
                    .map(|g| Arc::clone(&*g))
                    .unwrap_or_else(|_| Arc::from(Vec::new()));
                let default_search_snap: String = worker_shared
                    .default_search_url
                    .read()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| "https://www.bing.com/search?q={q}".to_string());
                let clips_snap: Arc<[ClipRecord]> = worker_shared
                    .clipboard
                    .read()
                    .map(|g| Arc::clone(&*g))
                    .unwrap_or_else(|_| Arc::from(Vec::new()));
                let notes_snap: Arc<[QuickNoteEntry]> = worker_shared
                    .recent_notes
                    .read()
                    .map(|g| Arc::clone(&*g))
                    .unwrap_or_else(|_| Arc::from(Vec::new()));
                let dict_snap = worker_shared
                    .offline_dict
                    .read()
                    .ok()
                    .and_then(|g| g.clone());
                let online_snap = worker_shared
                    .online_translation
                    .read()
                    .ok()
                    .and_then(|g| g.clone());
                let online_pair = online_snap
                    .as_ref()
                    .map(|(src, dst, label)| (src.as_str(), dst.as_str(), label.as_str()));

                if search_db.is_none() {
                    search_db = StorageDb::open(&search_db_path).ok();
                }
                let frecency = if req.query.trim().is_empty() {
                    search_db
                        .as_ref()
                        .map(|db_conn| db_conn.load_global_frecency_scores(req.now_ts))
                        .unwrap_or_default()
                } else {
                    search_db
                        .as_ref()
                        .map(|db_conn| db_conn.load_frecency_scores(&req.query, req.now_ts))
                        .unwrap_or_default()
                };

                let search_ctx = SearchContext {
                    apps: &apps_snap,
                    scripts: &scripts_snap,
                    custom_commands: &custom_cmds_snap,
                    default_search_url: &default_search_snap,
                    files: Some(&worker_shared.files),
                    clipboard_items: &clips_snap,
                    recent_notes: &notes_snap,
                    recent_context: req.recent_context.as_ref(),
                    offline_dict: dict_snap.as_ref(),
                    online_translation: online_pair,
                    frecency: &frecency,
                    rem_base_px: req.rem_base_px,
                    rates: &req.rates,
                    now_ts: req.now_ts,
                    tz_offset_secs: req.tz_offset_secs,
                    own_hwnd_raw: req.own_hwnd_raw,
                    active_timers: &req.active_timers,
                    limit: 30,
                };

                let target = HWND(worker_hwnd_raw as *mut core::ffi::c_void);
                let fast = run_search_fast(req.mode, &req.query, &search_ctx);

                // 阶段 1：非空即时命中（或无需补充文件时）0~1ms 先上屏，避免等待全盘文件检索
                if (!fast.items.is_empty() || !fast.need_file_supplement) && !is_cancelled() {
                    let _ = worker_tx.send(SearchResponse {
                        generation: req_gen,
                        items: fast.items.clone(),
                    });
                    // SAFETY: 异步唤醒 UI 主线程收取阶段 1 检索结果。
                    unsafe {
                        let _ =
                            PostMessageW(Some(target), WM_APP_SEARCH_DONE, WPARAM(0), LPARAM(0));
                    }
                }

                // 阶段 2：按需执行可随时中断的全盘文件补充检索
                if fast.need_file_supplement
                    && !is_cancelled()
                    && let Some(merged) = supplement_file_results(
                        req.mode,
                        &req.query,
                        &search_ctx,
                        fast.items,
                        &is_cancelled,
                    )
                    && !is_cancelled()
                {
                    let _ = worker_tx.send(SearchResponse {
                        generation: req_gen,
                        items: merged,
                    });
                    // SAFETY: 异步唤醒 UI 主线程收取合并后的完整检索结果。
                    unsafe {
                        let _ =
                            PostMessageW(Some(target), WM_APP_SEARCH_DONE, WPARAM(0), LPARAM(0));
                    }
                }
            }
        })
        .map_err(|e| ZephError::Init(format!("创建搜索工作线程失败: {e}")))?;

    // 启动固定 2 线程轻量 IO 池（剪贴板图片 WIC 编码落盘、脚本执行、WinHTTP 翻译与汇率更新）
    for worker_idx in 0..2 {
        let rx = io_worker_rx.clone();
        let tx = io_worker_tx.clone();
        let w_db_path = db_path.clone();
        let w_images_dir = clip_images_dir.clone();
        let io_hwnd_raw = hwnd.0 as isize;

        thread::Builder::new()
            .name(format!("zeph-io-{worker_idx}"))
            .spawn(move || {
                let mut local_db: Option<StorageDb> = None;
                while let Ok(task) = rx.recv() {
                    let out = match task {
                        IoTask::PersistClipboard {
                            payload,
                            max_items,
                            max_days,
                            max_image_mb,
                        } => {
                            if local_db.is_none() {
                                local_db = StorageDb::open(&w_db_path).ok();
                            }
                            let Some(db_conn) = local_db.as_ref() else {
                                continue;
                            };
                            persist_clipboard_payload(
                                db_conn,
                                &w_images_dir,
                                payload,
                                max_items,
                                max_days,
                                max_image_mb,
                            );
                            IoResult::ClipboardSnapshot(Arc::from(
                                db_conn.query_clipboard_items("", 120),
                            ))
                        }
                        IoTask::RunScript { entry, user_args } => IoResult::ScriptFinished {
                            title: entry.title.clone(),
                            mode: entry.mode,
                            result: execute_script(&entry, user_args.as_deref()),
                        },
                        IoTask::TranslateOnline {
                            query,
                            mode,
                            provider,
                            api_url,
                            model,
                            manual,
                        } => {
                            let res = translate_online(&query, &mode, &provider, &api_url, &model);
                            IoResult::TranslateFinished {
                                query,
                                manual,
                                result: res,
                            }
                        }
                        IoTask::RefreshRates { cache_path } => {
                            match refresh_exchange_rates(&cache_path) {
                                Ok(table) => IoResult::RatesUpdated(table),
                                Err(_) => continue,
                            }
                        }
                        IoTask::RefreshUserAssets {
                            scripts_dir,
                            notes_path,
                        } => IoResult::UserAssetsRefreshed {
                            scripts: Arc::from(scan_scripts(&scripts_dir)),
                            recent_notes: Arc::from(read_recent_notes(&notes_path, 5)),
                        },
                        IoTask::OcrImage {
                            source,
                            translate,
                            mode,
                            provider,
                            api_url,
                            model,
                        } => {
                            let res = recognize_source(&source).map(|ocr_text| {
                                if translate {
                                    let tr = translate_online(
                                        &ocr_text, &mode, &provider, &api_url, &model,
                                    )
                                    .ok();
                                    (ocr_text, tr)
                                } else {
                                    (ocr_text, None)
                                }
                            });
                            IoResult::OcrFinished {
                                translate,
                                result: res,
                            }
                        }
                        IoTask::ConvertFiles { sources, target } => IoResult::ConvertFinished {
                            result: execute_conversion(&sources, target),
                        },
                        IoTask::CheckUpdate {
                            is_portable,
                            manual,
                        } => IoResult::UpdateChecked {
                            manual,
                            result: check_latest_release(is_portable),
                        },
                        IoTask::DownloadUpdate {
                            info,
                            updates_dir,
                            manual,
                        } => {
                            let res = download_and_verify_release(&info, &updates_dir);
                            IoResult::UpdateDownloaded {
                                info,
                                manual,
                                result: res,
                            }
                        }
                    };
                    let _ = tx.send(out);
                    let target = HWND(io_hwnd_raw as *mut core::ffi::c_void);
                    // SAFETY: 通知 UI 主线程取回后台 IO 结果。
                    unsafe {
                        let _ = PostMessageW(Some(target), WM_APP_IO_DONE, WPARAM(0), LPARAM(0));
                    }
                }
            })
            .map_err(|e| ZephError::Init(format!("创建 IO 工作线程失败: {e}")))?;
    }

    // 启动后台索引初始化线程：扫描应用、加载/生成 ZDCT 离线词典并启动本地文件增量索引
    let bg_shared = Arc::clone(&shared);
    thread::Builder::new()
        .name("zeph-index-bootstrap".to_string())
        .spawn(move || {
            if let Ok(dict) = OfflineDictionary::open_or_seed(&dict_path)
                && let Ok(mut guard) = bg_shared.offline_dict.write()
            {
                *guard = Some(Arc::new(dict));
            }
            let scanned: Arc<[AppEntry]> = Arc::from(scan_installed_apps());
            if let Ok(mut guard) = bg_shared.apps.write() {
                *guard = scanned;
            }
            let need_initial_scan = bg_shared.files.local_indexed_count() == 0
                && bg_shared.files.active_backend_name() == "内置普通权限全盘索引";
            bg_shared.files.start_local_index(need_initial_scan);
        })
        .map_err(|e| ZephError::Init(format!("创建后台索引线程失败: {e}")))?;

    // 静默派发一次实时汇率缓存刷新（无网时静默忽略并沿用本地缓存）
    let _ = io_tx.try_send(IoTask::RefreshRates {
        cache_path: rates_path,
    });

    {
        let mut ctx = ctx_cell.borrow_mut();
        ctx.refresh_fullscreen_dnd();
        ctx.sync_pill_idle_visibility();
        if !ctx.state.fullscreen_suppressed {
            let hk_label = ctx
                .hotkey
                .as_ref()
                .map(|h| h.toggle_label().to_string())
                .unwrap_or_else(|| ctx.config_store.get().hotkey.clone());
            ctx.show_toast(&format!("ZephBar 已就绪 · {hk_label}"));
        }
        if ctx.config_store.get().auto_update {
            ctx.set_timer(TIMER_AUTO_UPDATE_DELAY, 5000);
        }
    }

    let mut msg = MSG::default();
    // SAFETY: 标准 Win32 主消息循环；静默期 100% 阻塞在 GetMessageW，CPU 0.0%。
    unsafe {
        while GetMessageW(&raw mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
    }

    Ok(())
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        // SAFETY: WM_NCCREATE 时提取 CREATESTRUCTW 中的 RefCell<AppContext> 指针绑定窗口生命周期。
        unsafe {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
    }
    if msg == WM_DESTROY {
        // SAFETY: 窗口销毁瞬间解绑用户数据指针，防止尾随消息继续借用上下文。
        unsafe {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }
        return LRESULT(0);
    }

    // 非业务处理消息在触碰 RefCell 之前直接交由系统处理，避免 ShowWindow / SetWindowPos 同步重入产生借用冲突
    let is_handled_msg = matches!(
        msg,
        WM_HOTKEY
            | WM_CLIPBOARDUPDATE
            | WM_APP_SEARCH_DONE
            | WM_APP_IO_DONE
            | WM_APP_FULLSCREEN_CHECK
            | WM_APP_TRAY
            | WM_APP_PILL_CLICK
            | WM_ACTIVATE
            | WM_CLOSE
            | WM_QUERYENDSESSION
            | WM_ENDSESSION
            | WM_TIMER
            | WM_KEYDOWN
            | WM_SYSKEYDOWN
            | WM_KEYUP
            | WM_SYSKEYUP
            | WM_CHAR
            | WM_IME_STARTCOMPOSITION
            | WM_IME_COMPOSITION
            | WM_IME_ENDCOMPOSITION
            | WM_LBUTTONDOWN
            | WM_RBUTTONDOWN
            | WM_MOUSEMOVE
            | WM_MOUSELEAVE
            | WM_MOUSEWHEEL
            | WM_DPICHANGED
    );
    if !is_handled_msg {
        // SAFETY: 默认消息转发至 Win32 DefWindowProcW。
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: GWLP_USERDATA 在 run() 存活期内指向同一 UI STA 线程上的有效 RefCell<AppContext>。
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<AppContext>;
    if ptr.is_null() {
        // SAFETY: 指针已解绑时退回默认窗口过程。
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: ptr 非空且与主线程生命周期绑定，通过 RefCell 动态借用杜绝重入可变引用别名（Aliasing UB）。
    let cell = unsafe { &*ptr };

    if msg == WM_ACTIVATE && (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE {
        if let Ok(ctx) = cell.try_borrow() {
            ctx.raise_toast_if_visible();
        }
        return LRESULT(0);
    }

    if msg == WM_APP_TRAY {
        let tray_msg = (lparam.0 as u32) & 0xFFFF;
        if tray_msg == WM_LBUTTONUP {
            if let Ok(mut ctx) = cell.try_borrow_mut() {
                ctx.toggle_launcher();
            }
        } else if tray_msg == WM_RBUTTONUP {
            // 在进入 TrackPopupMenu 嵌套模态消息循环前主动释放 RefCell 借用，保证弹窗期间定时器与消息重入零冲突
            let menu_flags = cell.try_borrow().ok().and_then(|ctx| {
                ctx.tray
                    .as_ref()
                    .map(|_| (ctx.state.dnd_enabled, ctx.state.fullscreen_suppressed))
            });
            if let Some((dnd_enabled, fullscreen_suppressed)) = menu_flags
                && let Some(action) =
                    TrayIcon::show_context_menu_for_hwnd(hwnd, dnd_enabled, fullscreen_suppressed)
                && let Ok(mut ctx) = cell.try_borrow_mut()
            {
                ctx.execute_tray_action(action);
            }
        }
        return LRESULT(0);
    }

    let Ok(mut ctx) = cell.try_borrow_mut() else {
        // 若正处于同步 API（如 ShowWindow / 文件夹选择框）重入栈中，安全跳过本次重入回调
        return LRESULT(0);
    };

    match msg {
        WM_HOTKEY if wparam.0 as i32 == HOTKEY_ID_TOGGLE => {
            ctx.toggle_launcher();
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 as i32 == HOTKEY_ID_CLIPBOARD => {
            if ctx.state.is_visible() && ctx.state.search_mode == SearchMode::Clipboard {
                ctx.hide_launcher();
            } else {
                ctx.open_launcher(true);
            }
            LRESULT(0)
        }
        WM_CLIPBOARDUPDATE => {
            ctx.on_clipboard_update();
            LRESULT(0)
        }
        WM_APP_SEARCH_DONE => {
            ctx.drain_search_responses();
            LRESULT(0)
        }
        WM_APP_IO_DONE => {
            ctx.drain_io_results();
            LRESULT(0)
        }
        WM_APP_FULLSCREEN_CHECK => {
            ctx.refresh_fullscreen_dnd();
            LRESULT(0)
        }
        WM_APP_PILL_CLICK => {
            ctx.open_launcher(false);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if !ctx.suppress_blur_hide {
                ctx.hide_launcher();
            }
            LRESULT(0)
        }
        WM_QUERYENDSESSION => LRESULT(1),
        WM_CLOSE | WM_ENDSESSION => {
            if msg == WM_ENDSESSION && wparam.0 == 0 {
                return LRESULT(0);
            }
            ctx.hide_launcher();
            let _ = ctx.db.checkpoint_truncate();
            ctx.tray = None;
            // SAFETY: 响应安装器 Restart Manager / 系统关机优雅退出消息循环。
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_ANIM => ctx.on_anim_tick(),
                TIMER_CARET => {
                    if matches!(
                        ctx.state.mode,
                        IslandMode::Settings | IslandMode::InlinePreview | IslandMode::Hidden
                    ) {
                        ctx.kill_timer(TIMER_CARET);
                        if let Some(renderer) = &ctx.renderer {
                            renderer.set_caret_visible(false);
                        }
                    } else {
                        ctx.caret_visible = !ctx.caret_visible;
                        if let Some(renderer) = &ctx.renderer {
                            renderer.set_caret_visible(ctx.caret_visible);
                        }
                    }
                }
                TIMER_IDLE_TRIM => {
                    ctx.kill_timer(TIMER_IDLE_TRIM);
                    if !ctx.state.is_visible()
                        && let Some(renderer) = &mut ctx.renderer
                    {
                        renderer.trim_idle_resources();
                    }
                }
                TIMER_TOAST_HIDE => {
                    ctx.kill_timer(TIMER_TOAST_HIDE);
                    if let Some(toast) = &ctx.toast {
                        toast.hide();
                    }
                }
                TIMER_TRANSLATE_DEBOUNCE => {
                    ctx.kill_timer(TIMER_TRANSLATE_DEBOUNCE);
                    if let Some(q) = ctx.pending_translate_query.take()
                        && ctx.state.is_visible()
                        && ctx.state.search_mode == SearchMode::Translate
                    {
                        let cfg = ctx.config_store.get().clone();
                        let _ = ctx.io_tx.try_send(IoTask::TranslateOnline {
                            query: q,
                            mode: cfg.translate_mode,
                            provider: cfg.translate_provider,
                            api_url: cfg.translate_api_url,
                            model: cfg.translate_model,
                            manual: false,
                        });
                    }
                }
                TIMER_COUNTDOWN_TICK => ctx.on_countdown_tick(),
                TIMER_AUTO_UPDATE_DELAY => {
                    ctx.kill_timer(TIMER_AUTO_UPDATE_DELAY);
                    if ctx.config_store.get().auto_update {
                        ctx.dispatch_update_check(false);
                    }
                }
                TIMER_PLACEHOLDER_CYCLE => {
                    if ctx.state.advance_placeholder() {
                        ctx.render_now();
                    } else {
                        ctx.kill_timer(TIMER_PLACEHOLDER_CYCLE);
                    }
                }
                TIMER_KEYCAP_HOLD => {
                    ctx.kill_timer(TIMER_KEYCAP_HOLD);
                    if (is_key_down(VK_CONTROL.0 as i32) || is_key_down(VK_MENU.0 as i32))
                        && ctx.state.on_modifier_hold_elapsed()
                    {
                        ctx.start_anim_timer();
                        ctx.render_now();
                    } else {
                        ctx.state.keycap_hold_pending = false;
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            ctx.on_keydown((wparam.0 & 0xFFFF) as u16);
            LRESULT(0)
        }
        WM_KEYUP | WM_SYSKEYUP => {
            ctx.on_keyup((wparam.0 & 0xFFFF) as u16);
            LRESULT(0)
        }
        WM_CHAR => {
            ctx.on_char((wparam.0 & 0xFFFF) as u16);
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION => {
            ime::sync_caret_position(
                hwnd,
                ctx.last_caret.x,
                ctx.last_caret.y,
                ctx.last_caret.line_height,
            );
            LRESULT(0)
        }
        WM_IME_COMPOSITION => {
            if ctx.on_ime_composition(lparam) {
                LRESULT(0)
            } else {
                drop(ctx);
                // SAFETY: 未消费的 IME 组合消息交还系统默认处理。
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_IME_ENDCOMPOSITION => {
            ctx.state.input.cancel_composition();
            ctx.render_now();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = unpack_lparam_xy(lparam);
            ctx.on_mouse_click(x, y, true);
            ctx.raise_toast_if_visible();
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            let (x, y) = unpack_lparam_xy(lparam);
            ctx.on_mouse_click(x, y, false);
            ctx.raise_toast_if_visible();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = unpack_lparam_xy(lparam);
            ctx.on_mouse_move(x, y);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            ctx.on_mouse_leave();
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let wheel_delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
            let effect = ctx.state.on_mouse_wheel(wheel_delta);
            ctx.apply_effect(effect);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            let target_dpi = new_dpi.max(96);
            ctx.dpi = target_dpi;
            // SAFETY: 系统提供的建议窗口位置矩形指针在 WM_DPICHANGED 回调期内有效。
            unsafe {
                let suggested = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Some(renderer) = &mut ctx.renderer {
                let _ = renderer.update_dpi(target_dpi);
            }
            ctx.render_now();
            LRESULT(0)
        }
        _ => {
            drop(ctx);
            // SAFETY: 兜底交由系统默认窗口过程处理。
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

fn is_allowed_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        || trimmed
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
}

fn is_key_down(vk: i32) -> bool {
    // SAFETY: GetKeyState 读取当前消息队列按键状态位。
    unsafe { (GetKeyState(vk) as u16 & 0x8000) != 0 }
}

const fn should_hide_os_window(state_visible: bool, window_shown: bool) -> bool {
    state_visible || window_shown
}

/// 根据提示语义自动匹配微胶囊左侧微光点色调（警示琥珀 / 进行中蓝 / 完成绿）
fn infer_toast_tone(message: &str) -> ToastTone {
    if message.contains("失败")
        || message.contains("错误")
        || message.contains("受限")
        || message.contains("冲突")
        || message.contains("不可")
        || message.contains("未找到")
        || message.contains("超时")
        || message.contains("拦截")
    {
        ToastTone::Warning
    } else if message.contains("正在")
        || message.contains("...")
        || message.contains("请")
        || message.contains("发现新版本")
        || message.contains("已就绪")
    {
        ToastTone::Info
    } else {
        ToastTone::Success
    }
}

const fn unpack_lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let raw = lparam.0 as u32;
    let x = (raw & 0xFFFF) as i16 as i32;
    let y = ((raw >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_window_must_still_hide_after_state_machine_transitions_to_hidden() {
        let mut state = IslandState::new();
        state.open();
        let mut window_shown = true;

        let item = SearchItem {
            id: "file:demo".into(),
            title: "demo.txt".into(),
            subtitle: r"C:\demo.txt".into(),
            tag: "文件".into(),
            score: 800,
            color_rgba: None,
            pinned: false,
            action: ItemAction::OpenFile(PathBuf::from(r"C:\demo.txt")),
            sub_actions: Vec::new(),
        };
        assert!(state.apply_search_results(state.generation, vec![item]));

        // 点击/回车打开文件：状态机先置 Hidden，但宿主窗口尚未真正 SW_HIDE，必须触发隐藏
        let effect = state.on_key_enter();
        assert!(matches!(
            effect,
            UiEffect::ExecuteItem {
                action: ItemAction::OpenFile(_),
                ..
            }
        ));
        assert!(!state.is_visible());
        assert!(should_hide_os_window(state.is_visible(), window_shown));

        // 真正执行完 ShowWindow(SW_HIDE) 后，后续失焦重入不应重复隐藏
        window_shown = false;
        assert!(!should_hide_os_window(state.is_visible(), window_shown));

        // Esc 隐藏同理：状态机先置 Hidden，宿主仍需隐藏 OS 窗口
        state.open();
        window_shown = true;
        assert_eq!(state.on_key_escape(), UiEffect::HideWindow);
        assert!(!state.is_visible());
        assert!(should_hide_os_window(state.is_visible(), window_shown));
    }
}
