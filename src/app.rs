//! ZephBar 主应用协调器（串联 Win32 消息循环、异步 Search Worker、真实业务引擎与全屏免打扰）
//!
//! 实现流程：
//! 1. 启动时解析标准/便携目录与热重载配置，打开 SQLite WAL 存储并初始化三层全盘文件引擎；
//! 2. 派发两类轻量工作线程：
//!    - 固定 `Search Worker`（经 `crossbeam-channel` 接收带 `generation` 编号的检索，自动跳过过期请求并 `PostMessageW` 回主线程）；
//!    - 低优先级 `Index 初始化线程`（扫描开始菜单/UWP/PATH 应用并启动本地磁盘增量索引）；
//! 3. UI STA 主线程专职处理热键呼出、60/120Hz 阻尼弹簧动画、IMM32 中文输入法、结果执行与全屏免打扰切换。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::thread;

use crossbeam_channel::{Receiver, Sender, unbounded};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_A, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME,
    VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetWindowLongPtrW, KillTimer, MSG, PostMessageW, PostQuitMessage, SWP_NOACTIVATE, SWP_NOZORDER,
    SetTimer, SetWindowLongPtrW, SetWindowPos, TranslateMessage, WA_INACTIVE, WM_ACTIVATE, WM_CHAR,
    WM_DESTROY, WM_DPICHANGED, WM_HOTKEY, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION,
    WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_NCCREATE, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_TIMER,
};

use crate::core::apps::{AppEntry, launch_app, open_path, reveal_in_explorer, scan_installed_apps};
use crate::core::calc::RateTable;
use crate::core::files::TieredFileSearch;
use crate::core::quick_note::append_quick_note;
use crate::core::router::{
    ItemAction, SearchContext, SearchItem, SearchMode, SubActionKind, run_search,
};
use crate::error::{ZephError, ZephResult};
use crate::platform::clipboard::set_clipboard_text;
use crate::platform::fullscreen::{
    FullscreenHook, WM_APP_FULLSCREEN_CHECK, is_foreground_fullscreen,
};
use crate::platform::graphics::{CaretPixelPos, LiquidGlassRenderer, render_toast_layered_window};
use crate::platform::hotkey::{GlobalHotkey, HOTKEY_ID_TOGGLE};
use crate::platform::ime;
use crate::platform::is_windows_11_or_newer;
use crate::platform::tray::{TrayAction, TrayIcon, WM_APP_TRAY};
use crate::platform::window::{
    QpcClock, ToastWindow, create_main_window, hide_window, position_main_on_cursor_monitor,
    show_and_focus,
};
use crate::storage::config::{AppConfig, ConfigStore};
use crate::storage::db::{StorageDb, now_unix_secs};
use crate::storage::paths::AppPaths;
use crate::ui::layout::{compute_frame_layout, hit_test_capsule};
use crate::ui::state::{IslandMode, IslandState, UiEffect};

/// 定时器 ID：灵动岛弹簧动效（收敛后立即销毁，保证 0.0% 静默 CPU）
const TIMER_ANIM: usize = 1;
/// 定时器 ID：搜索框光标闪烁（仅窗口可见期间运行）
const TIMER_CARET: usize = 2;
/// 定时器 ID：隐藏 3 秒后释放闲置显存/缓存
const TIMER_IDLE_TRIM: usize = 3;
/// 定时器 ID：顶部微胶囊 1.5 秒自动收起
const TIMER_TOAST_HIDE: usize = 4;

/// 自定义消息：Search Worker 异步检索完成
const WM_APP_SEARCH_DONE: u32 = 0x8000 + 0x30;

struct SearchRequest {
    generation: u64,
    mode: SearchMode,
    query: String,
    frecency: HashMap<String, i32>,
    rem_base_px: f32,
    rates: RateTable,
}

struct SearchResponse {
    generation: u64,
    items: Vec<SearchItem>,
}

/// 主应用运行期上下文（严格仅在 UI STA 单线程内访问）
struct AppContext {
    hwnd: HWND,
    dpi: u32,
    clock: QpcClock,
    last_anim_tick: i64,
    anim_running: bool,
    caret_visible: bool,
    last_caret: CaretPixelPos,
    pending_high_surrogate: Option<u16>,

    paths: AppPaths,
    config_store: ConfigStore,
    db: StorageDb,
    rates: RateTable,
    file_search: Arc<TieredFileSearch>,
    search_tx: Sender<SearchRequest>,
    search_rx: Receiver<SearchResponse>,

    state: IslandState,
    renderer: Option<LiquidGlassRenderer>,
    hotkey: Option<GlobalHotkey>,
    tray: Option<TrayIcon>,
    toast: Option<ToastWindow>,
    _fullscreen_hook: Option<FullscreenHook>,
}

impl AppContext {
    fn new(
        paths: AppPaths,
        config_store: ConfigStore,
        db: StorageDb,
        file_search: Arc<TieredFileSearch>,
        search_tx: Sender<SearchRequest>,
        search_rx: Receiver<SearchResponse>,
    ) -> Self {
        let mut state = IslandState::new();
        state.dnd_enabled = config_store.get().dnd_enabled;
        let rates = RateTable::load_or_default(&paths.rates_cache_file());

        Self {
            hwnd: HWND::default(),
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
            paths,
            config_store,
            db,
            rates,
            file_search,
            search_tx,
            search_rx,
            state,
            renderer: None,
            hotkey: None,
            tray: None,
            toast: None,
            _fullscreen_hook: None,
        }
    }

    fn toggle_launcher(&mut self) {
        if self.state.is_visible() {
            self.hide_launcher();
        } else {
            self.open_launcher();
        }
    }

    fn open_launcher(&mut self) {
        let t_start = self.clock.now();

        // 呼出瞬间顺带检查 config.toml 是否被外部编辑，若修改则零重启热重载
        if let Some(updated) = self.config_store.reload_if_modified().cloned() {
            self.apply_config_hot_reload(&updated);
        }

        self.kill_timer(TIMER_IDLE_TRIM);
        let target_dpi = position_main_on_cursor_monitor(self.hwnd);
        if target_dpi != self.dpi {
            self.dpi = target_dpi;
            if let Some(renderer) = &mut self.renderer {
                let _ = renderer.update_dpi(target_dpi);
            }
        }

        self.state.open();
        self.caret_visible = true;
        self.pending_high_surrogate = None;

        let _ = self.state.springs.step(1.0 / 60.0);
        self.render_now();
        show_and_focus(self.hwnd);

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
                self.file_search.active_backend_name()
            );
        }
        let _ = elapsed_ms;

        self.start_anim_timer();
        self.set_timer(TIMER_CARET, 530);
    }

    fn apply_config_hot_reload(&mut self, cfg: &AppConfig) {
        self.state.dnd_enabled = cfg.dnd_enabled;
        self.file_search
            .update_excludes(cfg.index_exclude_dirs.clone());
        self.rates = RateTable::load_or_default(&self.paths.rates_cache_file());
    }

    fn hide_launcher(&mut self) {
        if !self.state.is_visible() {
            return;
        }
        ime::cancel_composition(self.hwnd);
        self.state.hide();
        self.pending_high_surrogate = None;
        self.stop_anim_timer();
        self.kill_timer(TIMER_CARET);
        hide_window(self.hwnd);
        self.set_timer(TIMER_IDLE_TRIM, 3000);
    }

    fn show_toast(&mut self, message: &str) {
        if let Some(toast) = &mut self.toast {
            let dpi = toast.reposition_and_show();
            let _ = render_toast_layered_window(toast.hwnd, message, dpi, 255);
            self.set_timer(TIMER_TOAST_HIDE, 1500);
        }
    }

    fn refresh_fullscreen_dnd(&mut self) {
        if !self.state.dnd_enabled {
            if self.state.fullscreen_suppressed {
                self.state.fullscreen_suppressed = false;
                if let Some(hk) = &mut self.hotkey {
                    let _ = hk.resume();
                }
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
    }

    fn apply_effect(&mut self, effect: UiEffect) {
        match effect {
            UiEffect::None => {}
            UiEffect::Redraw => {
                self.caret_visible = true;
                self.start_anim_timer();
                self.render_now();
            }
            UiEffect::DispatchSearch {
                generation,
                mode,
                query,
            } => {
                self.caret_visible = true;
                self.start_anim_timer();
                self.render_now();

                let frecency = self.db.load_frecency_scores(&query, now_unix_secs());
                let _ = self.search_tx.send(SearchRequest {
                    generation,
                    mode,
                    query,
                    frecency,
                    rem_base_px: self.config_store.get().rem_base_px,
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
                self.hide_launcher();
                self.execute_primary_action(&query_prefix, &item_id, action);
            }
            UiEffect::ExecuteSubAction {
                query_prefix,
                item_id,
                primary_action,
                sub_action,
            } => {
                self.hide_launcher();
                self.execute_sub_action(&query_prefix, &item_id, primary_action, sub_action);
            }
        }
    }

    fn execute_primary_action(&mut self, query_prefix: &str, item_id: &str, action: ItemAction) {
        if !query_prefix.is_empty() && !item_id.starts_with("calc:") {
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
            ItemAction::AppendNote(note) => {
                let target = self
                    .config_store
                    .get()
                    .quick_note_path
                    .as_ref()
                    .filter(|s| !s.trim().is_empty())
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| self.paths.default_inbox_file());
                match append_quick_note(&target, &note) {
                    Ok(_) => self.show_toast("闪念已记录到 Inbox.md"),
                    Err(err) => self.show_toast(&format!("记录失败: {err}")),
                }
            }
            ItemAction::OpenSettings => {
                let _ = open_path(self.config_store.path(), false);
                self.show_toast("已打开 config.toml（Phase 4 接入设置界面）");
            }
            ItemAction::TriggerRebuildIndex => {
                self.file_search.trigger_local_rebuild();
                self.show_toast("已启动后台低优先级重建索引");
            }
            ItemAction::OpenUserDataDir => {
                let _ = open_path(&self.paths.user_data_dir, false);
            }
            ItemAction::None => {}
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
        }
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
        let layout = compute_frame_layout(
            self.state.springs.width.value,
            self.state.springs.height.value,
            self.state.springs.corner_radius.value,
            self.state.results.len(),
            show_submenu,
            self.state.prefix_label(),
        );

        if !hit_test_capsule(layout.capsule, layout.corner_radius, lx, ly) {
            self.hide_launcher();
            return;
        }

        if is_left {
            for (idx, row) in layout.row_rects.iter().enumerate() {
                if row.contains(lx, ly) && idx < self.state.results.len() {
                    self.state.selected_index = idx;
                    let effect = self.state.on_key_enter();
                    self.apply_effect(effect);
                    return;
                }
            }
        }
    }

    fn on_keydown(&mut self, vk: u16) {
        if !self.state.is_visible() {
            return;
        }
        let shift = is_key_down(VK_SHIFT.0 as i32);
        let ctrl = is_key_down(VK_CONTROL.0 as i32);

        if ctrl && vk == VK_A.0 {
            self.state.input.select_all();
            self.apply_effect(UiEffect::Redraw);
            return;
        }

        let effect = match vk {
            x if x == VK_ESCAPE.0 => {
                if self.state.input.has_composition() {
                    ime::cancel_composition(self.hwnd);
                }
                self.state.on_key_escape()
            }
            x if x == VK_UP.0 => self.state.on_key_up(),
            x if x == VK_DOWN.0 => self.state.on_key_down(),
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
                self.state.input.move_left(shift);
                UiEffect::Redraw
            }
            x if x == VK_RIGHT.0 => {
                self.state.input.move_right(shift);
                UiEffect::Redraw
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

    fn on_tray_event(&mut self, lparam: LPARAM) {
        let msg = (lparam.0 as u32) & 0xFFFF;
        if msg == WM_LBUTTONUP {
            self.toggle_launcher();
        } else if msg == WM_RBUTTONUP {
            let action = self.tray.as_ref().and_then(|tray| {
                tray.show_context_menu(self.state.dnd_enabled, self.state.fullscreen_suppressed)
            });
            if let Some(action) = action {
                match action {
                    TrayAction::ToggleLauncher => self.toggle_launcher(),
                    TrayAction::RebuildIndex => {
                        self.file_search.trigger_local_rebuild();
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

/// 启动 ZephBar 主事件循环（含存储、异步 Search Worker 与后台索引服务）
pub fn run() -> ZephResult<()> {
    let paths = AppPaths::resolve_and_init()?;
    let config_store = ConfigStore::load_or_create(paths.config_file())?;
    let db = StorageDb::open(&paths.sqlite_db_file())?;

    let apps_cache = Arc::new(RwLock::new(Vec::<AppEntry>::new()));
    let file_search = Arc::new(TieredFileSearch::new(
        paths.file_index_file(),
        config_store.get().index_exclude_dirs.clone(),
    ));

    let (search_tx, worker_rx) = unbounded::<SearchRequest>();
    let (worker_tx, search_rx) = unbounded::<SearchResponse>();

    let mut ctx = Box::new(AppContext::new(
        paths,
        config_store,
        db,
        Arc::clone(&file_search),
        search_tx,
        search_rx,
    ));
    let ctx_ptr: *mut AppContext = &raw mut *ctx;

    let (hwnd, dpi) = create_main_window(main_wnd_proc, ctx_ptr.cast())?;
    ctx.hwnd = hwnd;
    ctx.dpi = dpi;

    let is_win11 = is_windows_11_or_newer();
    let renderer = LiquidGlassRenderer::new(hwnd, dpi, is_win11)?;
    ctx.renderer = Some(renderer);

    let tray = TrayIcon::create(hwnd)?;
    let hotkey = match GlobalHotkey::register_default(hwnd) {
        Ok(hk) => hk,
        Err(ZephError::HotkeyConflict { shortcut }) => {
            tray.show_warning_balloon(
                "ZephBar 热键冲突",
                &format!("默认热键 {shortcut} 已被其他程序占用，可通过系统托盘单击呼出。"),
            );
            GlobalHotkey::inactive(hwnd)
        }
        Err(err) => return Err(err),
    };
    ctx.hotkey = Some(hotkey);
    ctx.tray = Some(tray);
    ctx.toast = ToastWindow::create().ok();
    ctx._fullscreen_hook = FullscreenHook::install(hwnd);

    // 启动固定 Search Worker 线程（带队列积压跳过，仅处理最新搜索请求）
    let worker_hwnd_raw = hwnd.0 as isize;
    let worker_apps = Arc::clone(&apps_cache);
    let worker_files = Arc::clone(&file_search);
    thread::Builder::new()
        .name("zeph-search-worker".to_string())
        .spawn(move || {
            while let Ok(mut req) = worker_rx.recv() {
                while let Ok(newer) = worker_rx.try_recv() {
                    req = newer;
                }
                let apps_snapshot = worker_apps.read().map(|g| g.clone()).unwrap_or_default();
                let search_ctx = SearchContext {
                    apps: &apps_snapshot,
                    files: Some(&worker_files),
                    frecency: &req.frecency,
                    rem_base_px: req.rem_base_px,
                    rates: &req.rates,
                    limit: 10,
                };
                let items = run_search(req.mode, &req.query, &search_ctx);
                let _ = worker_tx.send(SearchResponse {
                    generation: req.generation,
                    items,
                });
                let target = HWND(worker_hwnd_raw as *mut core::ffi::c_void);
                // SAFETY: 异步唤醒 UI 主线程收取最新检索结果。
                unsafe {
                    let _ = PostMessageW(Some(target), WM_APP_SEARCH_DONE, WPARAM(0), LPARAM(0));
                }
            }
        })
        .map_err(|e| ZephError::Init(format!("创建搜索工作线程失败: {e}")))?;

    // 启动后台索引初始化线程：先扫描应用，再启动本地文件兜底索引（若未装 Everything 则静默全盘建索）
    let bg_apps = Arc::clone(&apps_cache);
    let bg_files = Arc::clone(&file_search);
    thread::Builder::new()
        .name("zeph-index-bootstrap".to_string())
        .spawn(move || {
            let scanned = scan_installed_apps();
            if let Ok(mut guard) = bg_apps.write() {
                *guard = scanned;
            }
            // 启动普通权限本地盘符监听；若已有 .zidx 则秒挂载，无索引且未检测 Everything 时首次后台扫盘
            let need_initial_scan = bg_files.local_indexed_count() == 0
                && bg_files.active_backend_name() == "内置普通权限全盘索引";
            bg_files.start_local_index(need_initial_scan);
        })
        .map_err(|e| ZephError::Init(format!("创建后台索引线程失败: {e}")))?;

    ctx.refresh_fullscreen_dnd();
    if !ctx.state.fullscreen_suppressed {
        ctx.show_toast("ZephBar 已就绪 · Alt + Space");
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
        // SAFETY: WM_NCCREATE 时提取 CREATESTRUCTW 中的 AppContext 指针绑定窗口生命周期。
        unsafe {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
    }

    // SAFETY: GWLP_USERDATA 仅在 run() 存活期间有效。
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut AppContext;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let ctx = unsafe { &mut *ptr };

    match msg {
        WM_HOTKEY if wparam.0 as i32 == HOTKEY_ID_TOGGLE => {
            ctx.toggle_launcher();
            LRESULT(0)
        }
        WM_APP_SEARCH_DONE => {
            ctx.drain_search_responses();
            LRESULT(0)
        }
        WM_APP_FULLSCREEN_CHECK => {
            ctx.refresh_fullscreen_dnd();
            LRESULT(0)
        }
        WM_APP_TRAY => {
            ctx.on_tray_event(lparam);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let state = (wparam.0 & 0xFFFF) as u32;
            if state == WA_INACTIVE {
                ctx.hide_launcher();
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_ANIM => ctx.on_anim_tick(),
                TIMER_CARET => {
                    ctx.caret_visible = !ctx.caret_visible;
                    ctx.render_now();
                }
                TIMER_IDLE_TRIM => {
                    ctx.kill_timer(TIMER_IDLE_TRIM);
                    if !ctx.state.is_visible()
                        && let Some(renderer) = &ctx.renderer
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
                _ => {}
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            ctx.on_keydown((wparam.0 & 0xFFFF) as u16);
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
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            let (x, y) = unpack_lparam_xy(lparam);
            ctx.on_mouse_click(x, y, false);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            ctx.dpi = new_dpi.max(96);
            // SAFETY: 系统提供的建议窗口位置矩形。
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
                let _ = renderer.update_dpi(ctx.dpi);
            }
            ctx.render_now();
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn is_key_down(vk: i32) -> bool {
    // SAFETY: GetKeyState 读取当前消息队列按键状态位。
    unsafe { (GetKeyState(vk) as u16 & 0x8000) != 0 }
}

const fn unpack_lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let raw = lparam.0 as u32;
    let x = (raw & 0xFFFF) as i16 as i32;
    let y = ((raw >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}
