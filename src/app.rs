//! ZephBar 主应用协调器（串联 Win32 消息循环、灵动岛状态机、液态玻璃渲染与全屏免打扰）
//!
//! 实现流程：
//! 1. 在 UI STA 线程上创建主灵动岛交互窗口、独立跨进程穿透微胶囊窗、液态玻璃渲染器、全局热键、
//!    系统托盘以及 `SetWinEventHook` 全屏免打扰监听；
//! 2. 消息循环驱动全部事件：
//!    - `WM_HOTKEY`：高精度打点热呼出，同步渲染首帧并启动 120Hz 阻尼弹簧定时器；
//!    - `WM_TIMER`：弹簧一旦收敛立即销毁动画定时器回归 0.0% 静默 CPU；隐藏 3 秒后调用 DXGI Trim 回收闲置显存；
//!    - `WM_KEYDOWN` / `WM_CHAR` / `WM_IME_*`：驱动纯逻辑输入框与 IMM32 中文输入法候选框精准跟随；
//!    - `WM_APP_FULLSCREEN_CHECK`：进入全屏游戏/视频时自动注销热键（不吞键），退出后无缝恢复。

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_A, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME,
    VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetWindowLongPtrW, KillTimer, MSG, PostQuitMessage, SWP_NOACTIVATE, SWP_NOZORDER, SetTimer,
    SetWindowLongPtrW, SetWindowPos, TranslateMessage, WA_INACTIVE, WM_ACTIVATE, WM_CHAR,
    WM_DESTROY, WM_DPICHANGED, WM_HOTKEY, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION,
    WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_NCCREATE, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_TIMER,
};

use crate::error::{ZephError, ZephResult};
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

    state: IslandState,
    renderer: Option<LiquidGlassRenderer>,
    hotkey: Option<GlobalHotkey>,
    tray: Option<TrayIcon>,
    toast: Option<ToastWindow>,
    _fullscreen_hook: Option<FullscreenHook>,
}

impl AppContext {
    fn new() -> Self {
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
            state: IslandState::new(),
            renderer: None,
            hotkey: None,
            tray: None,
            toast: None,
            _fullscreen_hook: None,
        }
    }

    /// 响应全局热键或托盘点击，切换主搜索条显隐
    fn toggle_launcher(&mut self) {
        if self.state.is_visible() {
            self.hide_launcher();
        } else {
            self.open_launcher();
        }
    }

    /// 热呼出主搜索条，并记录微秒级首帧耗时用于验证 ≤ 16ms 红线
    fn open_launcher(&mut self) {
        let t_start = self.clock.now();

        // 停止闲置清理定时器，定位到当前鼠标所在屏幕并同步 DPI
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

        // 先绘制出灵动岛起始展开帧，再激活显示窗口（避免白屏/黑块闪烁）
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
                "[ZephBar] 热呼出首帧耗时: {elapsed_ms:.2} ms (DPI={}, Win11毛玻璃={backdrop})",
                self.dpi
            );
        }
        let _ = elapsed_ms;

        self.start_anim_timer();
        self.set_timer(TIMER_CARET, 530);
    }

    /// 隐藏主搜索条：取消残留中文拼音、销毁动画与光标定时器、启动 3 秒显存修剪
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

    /// 在屏幕顶部居中弹出独立跨进程穿透微胶囊提示（1.5 秒自动收起）
    fn show_toast(&mut self, message: &str) {
        if let Some(toast) = &mut self.toast {
            let dpi = toast.reposition_and_show();
            let _ = render_toast_layered_window(toast.hwnd, message, dpi, 255);
            self.set_timer(TIMER_TOAST_HIDE, 1500);
        }
    }

    /// 评估前台全屏游戏/视频免打扰状态并动态暂停/恢复全局热键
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

        let in_fullscreen = is_foreground_fullscreen(self.hwnd, &[]);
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
            #[cfg(debug_assertions)]
            println!("[ZephBar] 检测到全屏游戏/视频，已自动注销热键（零吞键模式）");
        } else {
            if let Some(hk) = &mut self.hotkey {
                let _ = hk.resume();
            }
            #[cfg(debug_assertions)]
            println!("[ZephBar] 已退出全屏，热键 Alt + Space 自动恢复");
        }
    }

    /// 根据状态机返回的 `UiEffect` 执行渲染、隐藏或微胶囊反馈
    fn apply_effect(&mut self, effect: UiEffect) {
        match effect {
            UiEffect::None => {}
            UiEffect::Redraw => {
                self.caret_visible = true;
                self.start_anim_timer();
                self.render_now();
            }
            UiEffect::HideWindow => {
                self.hide_launcher();
            }
            UiEffect::ShowToastAndHide(msg) => {
                self.hide_launcher();
                self.show_toast(&msg);
            }
        }
    }

    /// 立刻渲染当前帧，捕获 `GraphicsDeviceLost` 自动重建图形资源并同步 IMM32 光标位置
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
                #[cfg(debug_assertions)]
                println!("[ZephBar] 检测到 Direct2D 设备丢失，正在自动重建渲染资源...");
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
            // 弹簧已完全收敛，立刻停掉刷新定时器回归 0.0% CPU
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
            self.state.filtered.len(),
            show_submenu,
        );

        // 展开态点击胶囊外透明空白区域 → 立即失焦收起
        if !hit_test_capsule(layout.capsule, layout.corner_radius, lx, ly) {
            self.hide_launcher();
            return;
        }

        // 左键点击某条候选行时选中并执行演示反馈
        if is_left {
            for (idx, row) in layout.row_rects.iter().enumerate() {
                if row.contains(lx, ly) && idx < self.state.filtered.len() {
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
            x if x == VK_BACK.0 => {
                if !self.state.input.has_composition() && self.state.input.backspace() {
                    self.state.on_query_changed()
                } else {
                    UiEffect::None
                }
            }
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

        // 处理 UTF-16 代理对（支持 Emoji 等增补平面字符）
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
                    TrayAction::TestToast => self.show_toast("灵动岛穿透微胶囊测试 · 不抢焦点"),
                    TrayAction::ToggleFullscreenDnd => {
                        self.state.dnd_enabled = !self.state.dnd_enabled;
                        self.refresh_fullscreen_dnd();
                        let tip = if self.state.dnd_enabled {
                            "全屏免打扰已开启"
                        } else {
                            "全屏免打扰已关闭"
                        };
                        self.show_toast(tip);
                    }
                    TrayAction::Exit => {
                        // SAFETY: 退出前发出 WM_QUIT 干净结束主消息循环。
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
        // SAFETY: hwnd 有效，停止不存在的定时器在 Win32 中也是安全无害的。
        unsafe {
            let _ = KillTimer(Some(self.hwnd), id);
        }
    }
}

/// 启动 ZephBar Phase 1 主事件循环
pub fn run() -> ZephResult<()> {
    let mut ctx = Box::new(AppContext::new());
    let ctx_ptr: *mut AppContext = &raw mut *ctx;

    let (hwnd, dpi) = create_main_window(main_wnd_proc, ctx_ptr.cast())?;
    ctx.hwnd = hwnd;
    ctx.dpi = dpi;

    let is_win11 = is_windows_11_or_newer();
    let renderer = LiquidGlassRenderer::new(hwnd, dpi, is_win11)?;
    #[cfg(debug_assertions)]
    println!(
        "[ZephBar] 初始化完成: Windows Build={}, Win11毛玻璃={}, DPI={dpi}",
        crate::platform::windows_build_number(),
        renderer.backdrop_active
    );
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

    // 首次启动先检查一次当前是否已处于全屏环境，并展示 1.5s 无焦点顶部就绪微胶囊
    ctx.refresh_fullscreen_dnd();
    if !ctx.state.fullscreen_suppressed {
        ctx.show_toast("ZephBar 已就绪 · Alt + Space");
    }

    // 标准 Win32 消息泵（静默期 100% 阻塞在 GetMessageW，CPU 0.0%）
    let mut msg = MSG::default();
    // SAFETY: GetMessageW/TranslateMessage/DispatchMessageW 为标准 Win32 主消息循环。
    unsafe {
        while GetMessageW(&raw mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // 先销毁窗口并清空 GWLP_USERDATA，再释放 Box<AppContext>，防止退出期回调访问悬垂指针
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
        // SAFETY: WM_NCCREATE 的 lparam 指向 CREATESTRUCTW，其中 lpCreateParams 为 run() 传入的 Box<AppContext> 指针。
        unsafe {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
    }

    // SAFETY: GWLP_USERDATA 仅由主线程在 run() 期间持有，退出销毁窗口前已清零。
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
            // SAFETY: WM_DPICHANGED 的 lparam 指向系统推荐的新物理窗口矩形。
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
    // SAFETY: GetKeyState 读取当前线程消息队列中的按键状态位。
    unsafe { (GetKeyState(vk) as u16 & 0x8000) != 0 }
}

const fn unpack_lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let raw = lparam.0 as u32;
    let x = (raw & 0xFFFF) as i16 as i32;
    let y = ((raw >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}
