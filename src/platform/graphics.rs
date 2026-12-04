//! 纯原生液态玻璃渲染引擎（DirectComposition + Direct2D + DirectWrite + DWM）
//!
//! 实现流程：
//! 1. Windows 11 (Build 22000+) 下先对主 HWND 启用 `DWMWA_USE_HOSTBACKDROPBRUSH`，并通过
//!    `ICompositorDesktopInterop` 建立 `DesktopWindowTarget` 视觉树；
//! 2. 由于 `Compositor::CreateHostBackdropBrush()` 本身不带模糊，本模块通过 `#[implement]` 手写
//!    `IGraphicsEffect` + `IGraphicsEffectSource` + `IGraphicsEffectD2D1Interop` COM 桥接包装
//!    `CLSID_D2D1GaussianBlur`（`BorderMode::Hard` 防止边缘透黑），再绑定动态圆角裁剪几何体
//!    `CompositionRoundedRectangleGeometry`，实现 60/120fps 无闪烁毛玻璃弹性形变；
//! 3. 前景内容通过 `D3D11 + Direct2D 1.1 + ICompositorInterop::CreateGraphicsDevice` 绘制到
//!    `CompositionDrawingSurface`（使用 RAII Guard 严格保证 `BeginDraw/EndDraw` 成对调用及 Atlas 偏移平移），
//!    绘制柔和圆角外阴影、浅白液态玻璃渐变底、1px 高光描边、ClearType 文字、光标与 IME 预编辑下划线；
//! 4. 独立微胶囊提示窗（`ToastPill`）使用 `ID2D1DCRenderTarget + UpdateLayeredWindow` 离屏绘制 32-bit 预乘
//!    Alpha 位图，与 `WS_EX_TRANSPARENT` 完美配合做到 100% 跨进程鼠标穿透与零抢焦点。

use windows::Foundation::Numerics::{Matrix3x2, Vector2, Vector3};
use windows::Foundation::{IPropertyValue, PropertyValue, Size};
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffect_Impl, IGraphicsEffectSource, IGraphicsEffectSource_Impl,
};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionDrawingSurface, CompositionEffectSourceParameter, CompositionGeometricClip,
    CompositionGraphicsDevice, CompositionRoundedRectangleGeometry, CompositionStretch, Compositor,
    ContainerVisual, SpriteVisual,
};
use windows::Win32::Foundation::{
    COLORREF, D2DERR_RECREATE_TARGET, E_INVALIDARG, HWND, POINT, RECT, SIZE,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PRIMITIVE_BLEND_COPY,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT,
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1DCRenderTarget, ID2D1Device, ID2D1DeviceContext,
    ID2D1Factory1, ID2D1LinearGradientBrush, ID2D1RenderTarget, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_HIT_TEST_METRICS, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, IDXGIDevice, IDXGIDevice3,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, SelectObject,
};
use windows::Win32::System::WinRT::Composition::{
    ICompositionDrawingSurfaceInterop, ICompositorDesktopInterop, ICompositorInterop,
};
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    GRAPHICS_EFFECT_PROPERTY_MAPPING, GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT,
    IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl,
};
use windows::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, implement, w};

use crate::core::router::{ItemKind, MODE_BAR_TABS};
use crate::error::{ZephError, ZephResult};
use crate::ui::layout::{
    HEADER_TOTAL_HEIGHT, IslandLayout, LIST_PADDING_Y, PILL_IDLE_HEIGHT, PILL_IDLE_WIDTH, RectF,
    TOAST_HEIGHT, TOAST_WIDTH, WINDOW_LOGICAL_HEIGHT, WINDOW_LOGICAL_WIDTH,
    compute_frame_layout_ex, compute_highlight_ranges_utf16, compute_preview_body_rect,
    compute_settings_header_layout, compute_settings_row_rects,
};
use crate::ui::settings::{SETTINGS_TABS, SettingsControl};
use crate::ui::state::{IslandMode, IslandState};
use crate::ui::theme::{ColorRgba, GlassTheme};

/// 顶部微胶囊提示的语义色调（驱动左侧 3.5px 微光状态点颜色）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastTone {
    Success,
    Info,
    Warning,
}

/// DirectWrite 计算出的当前输入光标位置（窗口客户区物理像素，供 IMM32 候选框同步）
#[derive(Debug, Clone, Copy)]
pub struct CaretPixelPos {
    pub x: i32,
    pub y: i32,
    pub line_height: i32,
}

/// 包装 Direct2D `CLSID_D2D1GaussianBlur` 的 WinRT Composition 效果桥接
///
/// Windows 11 原生 `CreateHostBackdropBrush()` 仅抓取背后桌面原图，必须经由
/// `IGraphicsEffectD2D1Interop` 接入 Direct2D 高斯模糊才能形成真正的液态毛玻璃。
#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct GaussianBlurEffect {
    source: CompositionEffectSourceParameter,
    standard_deviation: f32,
}

impl IGraphicsEffectSource_Impl for GaussianBlurEffect_Impl {}

impl IGraphicsEffect_Impl for GaussianBlurEffect_Impl {
    fn Name(&self) -> windows::core::Result<HSTRING> {
        Ok(HSTRING::from("ZephGaussianBlur"))
    }

    fn SetName(&self, _name: &HSTRING) -> windows::core::Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for GaussianBlurEffect_Impl {
    fn GetEffectId(&self) -> windows::core::Result<GUID> {
        Ok(CLSID_D2D1GaussianBlur)
    }

    fn GetNamedPropertyMapping(
        &self,
        name: &PCWSTR,
        index: *mut u32,
        mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> windows::core::Result<()> {
        // SAFETY: 由 Composition 引擎传入有效的非空输出指针；我们按 Direct2D 官方属性编号写回。
        let name_str = unsafe { name.to_string() }.unwrap_or_default();
        let prop_idx = match name_str.as_str() {
            "BlurAmount" => 0,
            "Optimization" => 1,
            "BorderMode" => 2,
            _ => return Err(E_INVALIDARG.into()),
        };
        // SAFETY: Composition 引擎回调传入的 index 与 mapping 若非空则指向有效可写输出参数。
        unsafe {
            if !index.is_null() {
                *index = prop_idx;
            }
            if !mapping.is_null() {
                *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
            }
        }
        Ok(())
    }

    fn GetPropertyCount(&self) -> windows::core::Result<u32> {
        Ok(3)
    }

    fn GetProperty(&self, index: u32) -> windows::core::Result<IPropertyValue> {
        // 属性序号严格对应 windows::Win32::Graphics::Direct2D::D2D1_GAUSSIANBLUR_PROP：
        // 0 = STANDARD_DEVIATION (f32), 1 = OPTIMIZATION (1=Balanced), 2 = BORDER_MODE (1=Hard 防止边缘发黑)
        match index {
            0 => PropertyValue::CreateSingle(self.standard_deviation)?.cast(),
            1 => PropertyValue::CreateUInt32(1)?.cast(),
            2 => PropertyValue::CreateUInt32(1)?.cast(),
            _ => Err(E_INVALIDARG.into()),
        }
    }

    fn GetSource(&self, index: u32) -> windows::core::Result<IGraphicsEffectSource> {
        if index == 0 {
            self.source.cast()
        } else {
            Err(E_INVALIDARG.into())
        }
    }

    fn GetSourceCount(&self) -> windows::core::Result<u32> {
        Ok(1)
    }
}

/// RAII 守卫：确保 `ICompositionDrawingSurfaceInterop::BeginDraw` 无论成功或早退都成对调用 `EndDraw`
struct SurfaceDrawGuard<'a> {
    interop: &'a ICompositionDrawingSurfaceInterop,
}

impl Drop for SurfaceDrawGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: 仅在 BeginDraw 成功后构造该守卫，保证每次 BeginDraw 都有且仅有一次 EndDraw。
        unsafe {
            let _ = self.interop.EndDraw();
        }
    }
}

/// 绑定在 `ID2D1Device` 上的主题常驻纯色画刷池（避免 60/120Hz 每帧重复创建销毁 COM 画刷）
struct CachedBrushes {
    shadows: [ID2D1SolidColorBrush; 3],
    text_primary: ID2D1SolidColorBrush,
    text_secondary: ID2D1SolidColorBrush,
    text_placeholder: ID2D1SolidColorBrush,
    caret: ID2D1SolidColorBrush,
    divider: ID2D1SolidColorBrush,
    selection_fill: ID2D1SolidColorBrush,
    selection_border: ID2D1SolidColorBrush,
    selection_shadow: ID2D1SolidColorBrush,
    hover_fill: ID2D1SolidColorBrush,
    rail_bg: ID2D1SolidColorBrush,
    rail_border: ID2D1SolidColorBrush,
    text_selection_bg: ID2D1SolidColorBrush,
    ime_underline: ID2D1SolidColorBrush,
    pill_active_bg: ID2D1SolidColorBrush,
    pill_active_border: ID2D1SolidColorBrush,
    pill_idle_bg: ID2D1SolidColorBrush,
    badge_default_bg: ID2D1SolidColorBrush,
    switch_off_bg: ID2D1SolidColorBrush,
    switch_knob: ID2D1SolidColorBrush,
    confirm_bg: ID2D1SolidColorBrush,
    confirm_fg: ID2D1SolidColorBrush,
    scrollbar_thumb: ID2D1SolidColorBrush,
}

impl CachedBrushes {
    fn create(d2d_device: &ID2D1Device, theme: &GlassTheme) -> ZephResult<Self> {
        // SAFETY: Direct2D 1.1 中同一 ID2D1Device 创建的纯色画刷可在该设备任意 DeviceContext（含 CompositionDrawingSurface）上安全复用。
        unsafe {
            let dc = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let shadows = [
                create_solid_brush(
                    &dc,
                    ColorRgba::from_rgb8(15, 28, 56, theme.shadow_alphas[0]),
                )?,
                create_solid_brush(
                    &dc,
                    ColorRgba::from_rgb8(15, 28, 56, theme.shadow_alphas[1]),
                )?,
                create_solid_brush(
                    &dc,
                    ColorRgba::from_rgb8(15, 28, 56, theme.shadow_alphas[2]),
                )?,
            ];
            Ok(Self {
                shadows,
                text_primary: create_solid_brush(&dc, theme.text_primary)?,
                text_secondary: create_solid_brush(&dc, theme.text_secondary)?,
                text_placeholder: create_solid_brush(&dc, theme.text_placeholder)?,
                caret: create_solid_brush(&dc, theme.caret)?,
                divider: create_solid_brush(&dc, theme.divider)?,
                selection_fill: create_solid_brush(&dc, theme.selection_fill)?,
                selection_border: create_solid_brush(&dc, theme.selection_border)?,
                selection_shadow: create_solid_brush(&dc, theme.selection_shadow)?,
                hover_fill: create_solid_brush(&dc, theme.hover_fill)?,
                rail_bg: create_solid_brush(&dc, theme.rail_bg)?,
                rail_border: create_solid_brush(&dc, theme.rail_border)?,
                text_selection_bg: create_solid_brush(&dc, theme.text_selection_bg)?,
                ime_underline: create_solid_brush(&dc, theme.ime_underline)?,
                pill_active_bg: create_solid_brush(&dc, theme.accent_soft_bg)?,
                pill_active_border: create_solid_brush(
                    &dc,
                    ColorRgba::from_rgb8(26, 108, 245, 0.28),
                )?,
                pill_idle_bg: create_solid_brush(&dc, ColorRgba::from_rgb8(255, 255, 255, 0.34))?,
                badge_default_bg: create_solid_brush(&dc, theme.accent_soft_bg)?,
                switch_off_bg: create_solid_brush(&dc, theme.switch_off_bg)?,
                switch_knob: create_solid_brush(&dc, theme.switch_knob)?,
                confirm_bg: create_solid_brush(&dc, ColorRgba::from_rgb8(220, 68, 55, 0.14))?,
                confirm_fg: create_solid_brush(&dc, ColorRgba::from_rgb8(180, 35, 24, 0.96))?,
                scrollbar_thumb: create_solid_brush(&dc, ColorRgba::from_rgb8(20, 28, 42, 0.22))?,
            })
        }
    }
}

/// 主灵动岛液态玻璃渲染器
pub struct LiquidGlassRenderer {
    hwnd: HWND,
    is_win11: bool,
    dpi: u32,
    theme: GlassTheme,

    // WinRT Composition 视觉树
    _compositor: Compositor,
    _target: DesktopWindowTarget,
    root_visual: ContainerVisual,
    backdrop_visual: Option<SpriteVisual>,
    backdrop_clip_geom: Option<CompositionRoundedRectangleGeometry>,
    content_visual: SpriteVisual,
    /// 独立 GPU 闪烁光标层（530ms 闪烁仅切换可见性，零 BeginDraw / 零整窗重绘）
    caret_visual: SpriteVisual,

    // D3D11 / Direct2D / DirectWrite 核心设备与表面
    _d3d_device: ID3D11Device,
    dxgi_device: IDXGIDevice,
    _d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    /// 固定 (0,0) 原点离屏绘制上下文与缓冲（彻底消除 125%/150%/175% DPI 下 Atlas 槽位奇偶跳变）
    offscreen_dc: ID2D1DeviceContext,
    backbuffer: Option<ID2D1Bitmap1>,
    _graphics_device: CompositionGraphicsDevice,
    _surface: CompositionDrawingSurface,
    surface_interop: ICompositionDrawingSurfaceInterop,
    brushes: CachedBrushes,

    // DirectWrite 复用字体样式（零内嵌中文字体）
    dwrite_factory: IDWriteFactory,
    fmt_search: IDWriteTextFormat,
    fmt_title: IDWriteTextFormat,
    fmt_value_primary: IDWriteTextFormat,
    fmt_subtitle: IDWriteTextFormat,
    fmt_tag: IDWriteTextFormat,
    fmt_action: IDWriteTextFormat,
    fmt_keycap: IDWriteTextFormat,
    fmt_multiline: IDWriteTextFormat,

    /// 本次是否成功启用了 Win11 原生毛玻璃（用于诊断日志与降级底色选择）
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub backdrop_active: bool,
}

impl LiquidGlassRenderer {
    /// 为指定主窗口初始化整套液态玻璃合成与 Direct2D 渲染管线
    pub fn new(hwnd: HWND, dpi: u32, is_win11: bool) -> ZephResult<Self> {
        let scale = dpi as f32 / 96.0;
        let phys_w = (WINDOW_LOGICAL_WIDTH * scale).ceil();
        let phys_h = (WINDOW_LOGICAL_HEIGHT * scale).ceil();

        // 1. Win11 非打包 Win32 应用必须先启用 DWMWA_USE_HOSTBACKDROPBRUSH，否则 HostBackdropBrush 会变纯黑
        if is_win11 {
            let enable: i32 = 1;
            // SAFETY: hwnd 为有效顶层窗口，传入 4 字节 BOOL 标志。
            unsafe {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_HOSTBACKDROPBRUSH,
                    (&raw const enable).cast(),
                    std::mem::size_of::<i32>() as u32,
                );
            }
        }

        // 2. 创建 WinRT Compositor 并绑定桌面 HWND
        let compositor = Compositor::new()?;
        let desktop_interop: ICompositorDesktopInterop = compositor.cast()?;
        // SAFETY: hwnd 由当前 UI STA 线程创建，且 DispatcherQueue 已预先初始化。
        let target = unsafe { desktop_interop.CreateDesktopWindowTarget(hwnd, true)? };

        let root_visual = compositor.CreateContainerVisual()?;
        root_visual.SetSize(Vector2::new(phys_w, phys_h))?;
        target.SetRoot(&root_visual)?;

        // 3. 创建 D3D11 (硬件优先，失败自动回退 WARP) + Direct2D 1.1 设备 + DirectWrite 工厂
        let d3d_device = create_d3d11_device()?;
        let dxgi_device: IDXGIDevice = d3d_device.cast()?;
        // SAFETY: 单线程 STA 工厂选项，无需内部锁开销。
        let d2d_factory: ID2D1Factory1 =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        // SAFETY: dxgi_device 有效且支持 BGRA。
        let d2d_device = unsafe { d2d_factory.CreateDevice(&dxgi_device)? };

        let compositor_interop: ICompositorInterop = compositor.cast()?;
        // SAFETY: 传入有效 ID2D1Device 供 Composition 创建共享 GPU 绘图表面设备。
        let graphics_device = unsafe { compositor_interop.CreateGraphicsDevice(&d2d_device)? };

        // 4. 尝试构建 Win11 HostBackdropBrush + 自定义 GaussianBlur 毛玻璃底层，失败自动降级 Win10 主题
        let (backdrop_visual, backdrop_clip_geom, theme, backdrop_active) = if is_win11 {
            let win11_theme = GlassTheme::win11_liquid_glass();
            match create_backdrop_layer(
                &compositor,
                phys_w,
                phys_h,
                win11_theme.backdrop_blur_radius,
            ) {
                Ok((visual, geom)) => {
                    root_visual.Children()?.InsertAtBottom(&visual)?;
                    (Some(visual), Some(geom), win11_theme, true)
                }
                Err(_) => (None, None, GlassTheme::win10_fallback(), false),
            }
        } else {
            (None, None, GlassTheme::win10_fallback(), false)
        };

        // 5. 构建前景 Direct2D 绘图表面（覆盖整个固定窗口，便于无裁切绘制柔和圆角外阴影）
        let surface = graphics_device.CreateDrawingSurface(
            Size {
                Width: phys_w,
                Height: phys_h,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let surface_interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        let surface_brush = compositor.CreateSurfaceBrushWithSurface(&surface)?;
        surface_brush.SetStretch(CompositionStretch::None)?;

        let content_visual = compositor.CreateSpriteVisual()?;
        content_visual.SetSize(Vector2::new(phys_w, phys_h))?;
        content_visual.SetBrush(&surface_brush)?;
        root_visual.Children()?.InsertAtTop(&content_visual)?;

        // 5b. 独立 GPU 闪烁光标 SpriteVisual（由 DWM 合成闪烁，无需每 530ms 触发整窗 Direct2D 重绘）
        let caret_visual = compositor.CreateSpriteVisual()?;
        let caret_color = Color {
            A: (theme.caret.a * 255.0).round() as u8,
            R: (theme.caret.r * 255.0).round() as u8,
            G: (theme.caret.g * 255.0).round() as u8,
            B: (theme.caret.b * 255.0).round() as u8,
        };
        let caret_brush = compositor.CreateColorBrushWithColor(caret_color)?;
        caret_visual.SetBrush(&caret_brush)?;
        caret_visual.SetSize(Vector2::new(
            (1.8 * scale).round().max(2.0),
            (24.0 * scale).round(),
        ))?;
        caret_visual.SetIsVisible(false)?;
        root_visual.Children()?.InsertAtTop(&caret_visual)?;

        // SAFETY: 在同一 D2D1 设备上创建固定 (0,0) 原点离屏上下文，复用全部 CachedBrushes。
        let offscreen_dc =
            unsafe { d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)? };

        // 6. 创建共享 DirectWrite 工厂并缓存常用系统字体样式
        // SAFETY: 共享工厂由系统管理字体缓存，不内嵌大体积中文字体。
        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let fmt_search = create_text_format(
            &dwrite_factory,
            19.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let fmt_title = create_text_format(
            &dwrite_factory,
            14.0,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let fmt_value_primary = create_text_format(
            &dwrite_factory,
            14.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        )?;
        let fmt_subtitle = create_text_format(
            &dwrite_factory,
            11.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let fmt_tag = create_text_format(
            &dwrite_factory,
            11.0,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        )?;
        let fmt_action = create_text_format(
            &dwrite_factory,
            12.0,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let fmt_keycap = create_text_format(
            &dwrite_factory,
            11.0,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let fmt_multiline = create_multiline_format(&dwrite_factory, 13.5)?;
        let brushes = CachedBrushes::create(&d2d_device, &theme)?;

        Ok(Self {
            hwnd,
            is_win11,
            dpi,
            theme,
            _compositor: compositor,
            _target: target,
            root_visual,
            backdrop_visual,
            backdrop_clip_geom,
            content_visual,
            caret_visual,
            _d3d_device: d3d_device,
            dxgi_device,
            _d2d_factory: d2d_factory,
            _d2d_device: d2d_device,
            offscreen_dc,
            backbuffer: None,
            _graphics_device: graphics_device,
            _surface: surface,
            surface_interop,
            brushes,
            dwrite_factory,
            fmt_search,
            fmt_title,
            fmt_value_primary,
            fmt_subtitle,
            fmt_tag,
            fmt_action,
            fmt_keycap,
            fmt_multiline,
            backdrop_active,
        })
    }

    /// 跨显示器切换 DPI 时原地调整合成尺寸与绘图表面，不重建整套 D3D 设备
    pub fn update_dpi(&mut self, new_dpi: u32) -> ZephResult<()> {
        if self.dpi == new_dpi || new_dpi == 0 {
            return Ok(());
        }
        self.dpi = new_dpi;
        let scale = new_dpi as f32 / 96.0;
        let phys_w = (WINDOW_LOGICAL_WIDTH * scale).ceil();
        let phys_h = (WINDOW_LOGICAL_HEIGHT * scale).ceil();

        self.root_visual.SetSize(Vector2::new(phys_w, phys_h))?;
        self.content_visual.SetSize(Vector2::new(phys_w, phys_h))?;
        if let Some(backdrop) = &self.backdrop_visual {
            backdrop.SetSize(Vector2::new(phys_w, phys_h))?;
        }
        // DPI 变更时释放旧离屏缓冲，下一帧按新物理像素尺寸重建
        // SAFETY: 解除目标绑定后安全释放离屏位图。
        unsafe {
            self.offscreen_dc.SetTarget(None);
        }
        self.backbuffer = None;
        // SAFETY: 调整 CompositionDrawingSurface 物理像素大小与窗口一致。
        unsafe {
            self.surface_interop.Resize(SIZE {
                cx: phys_w as i32,
                cy: phys_h as i32,
            })?;
        }
        Ok(())
    }

    /// 零重绘切换 GPU 独立闪烁光标可见性（530ms 闪烁 0% CPU/GPU 负载，杜绝 Atlas 槽位切换抖动）
    pub fn set_caret_visible(&self, visible: bool) {
        let _ = self.caret_visual.SetIsVisible(visible);
    }

    /// 隐藏 3 秒后主动释放离屏缓冲并修剪闲置 DXGI 显存，确保静默专用工作集 ≤ 12 MB
    pub fn trim_idle_resources(&mut self) {
        let _ = self.caret_visual.SetIsVisible(false);
        // SAFETY: 解除绑定后再释放离屏缓冲，确保 COM 引用计数归零即刻归还显存。
        unsafe {
            self.offscreen_dc.SetTarget(None);
        }
        self.backbuffer = None;
        if let Ok(dxgi3) = self.dxgi_device.cast::<IDXGIDevice3>() {
            // SAFETY: Trim 为 DXGI 1.3 标准空闲内存归还提示，不会销毁活跃设备上下文。
            unsafe {
                dxgi3.Trim();
            }
        }
    }

    fn ensure_backbuffer(&mut self) -> ZephResult<ID2D1Bitmap1> {
        if let Some(ref bmp) = self.backbuffer {
            return Ok(bmp.clone());
        }
        let scale = self.dpi as f32 / 96.0;
        let phys_w = (WINDOW_LOGICAL_WIDTH * scale).ceil().max(1.0) as u32;
        let phys_h = (WINDOW_LOGICAL_HEIGHT * scale).ceil().max(1.0) as u32;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: self.dpi as f32,
            dpiY: self.dpi as f32,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            ..Default::default()
        };
        // SAFETY: offscreen_dc 与当前设备绑定，尺寸非零且创建 D2D1_BITMAP_OPTIONS_TARGET 离屏目标位图。
        let bmp = unsafe {
            self.offscreen_dc
                .CreateBitmap(
                    D2D_SIZE_U {
                        width: phys_w,
                        height: phys_h,
                    },
                    None,
                    0,
                    &props,
                )
                .map_err(map_device_error)?
        };
        self.backbuffer = Some(bmp.clone());
        Ok(bmp)
    }

    /// 设备丢失时重建自身
    pub fn recreate(&mut self) -> ZephResult<()> {
        let rebuilt = Self::new(self.hwnd, self.dpi, self.is_win11)?;
        *self = rebuilt;
        Ok(())
    }

    /// 渲染当前灵动岛帧，并返回搜索框光标的精确物理像素坐标供 IMM32 候选框同步
    pub fn render(
        &mut self,
        state: &IslandState,
        caret_visible: bool,
    ) -> ZephResult<Option<CaretPixelPos>> {
        let scale = self.dpi as f32 / 96.0;
        let opacity = state.springs.opacity.value.clamp(0.0, 1.0);
        let show_submenu = state.mode == IslandMode::SubMenu;
        let (sel_vis_idx, sel_has_sub) = state.selected_vis_row_info();
        let layout = compute_frame_layout_ex(
            state.springs.width.value,
            state.springs.height.value,
            state.springs.corner_radius.value,
            state.results.len(),
            show_submenu,
            state.prefix_label(),
            sel_vis_idx,
            sel_has_sub,
        );

        // 1. 同步更新底层毛玻璃圆角裁剪几何体（GPU 属性直接赋值，无窗口 resize 闪烁）
        self.root_visual.SetOpacity(opacity)?;
        if let Some(geom) = &self.backdrop_clip_geom {
            geom.SetOffset(Vector2::new(
                layout.capsule.left * scale,
                layout.capsule.top * scale,
            ))?;
            geom.SetSize(Vector2::new(
                layout.capsule.width() * scale,
                layout.capsule.height() * scale,
            ))?;
            geom.SetCornerRadius(Vector2::new(
                layout.corner_radius * scale,
                layout.corner_radius * scale,
            ))?;
        }

        // 2. 先在固定 (0, 0) 原点的离屏 ID2D1Bitmap1 上完成全部矢量与 ClearType 文字绘制：
        //    彻底隔绝 DirectComposition Atlas 随机 update_offset 导致的 125%/150%/175% DPI 1px 基线跳变
        let backbuffer = self.ensure_backbuffer()?;
        let dc = self.offscreen_dc.clone();
        // SAFETY: offscreen_dc 仅在 UI STA 单线程内使用，BeginDraw/EndDraw 严格成对并在结束后解绑目标位图。
        let caret_pos = unsafe {
            dc.SetTarget(&backbuffer);
            dc.BeginDraw();
            dc.SetDpi(self.dpi as f32, self.dpi as f32);
            dc.SetTransform(&Matrix3x2::identity());
            dc.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            let draw_res: ZephResult<Option<CaretPixelPos>> = (|| {
                self.draw_capsule_chrome(&dc, &layout)?;
                let clip_rect = D2D_RECT_F {
                    left: layout.capsule.left,
                    top: layout.capsule.top,
                    right: layout.capsule.right,
                    bottom: layout.capsule.bottom,
                };
                dc.PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                let inner_res = if state.mode == IslandMode::Settings {
                    self.draw_settings_panel(&dc, &layout, state)?;
                    Ok(None)
                } else {
                    let c = self.draw_search_bar(&dc, &layout, state, scale)?;
                    if state.mode == IslandMode::InlinePreview {
                        self.draw_inline_preview(&dc, &layout, state)?;
                        Ok(None)
                    } else {
                        self.draw_mode_bar(&dc, &layout, state)?;
                        self.draw_candidate_list(&dc, &layout, state)?;
                        self.draw_submenu(&dc, &layout, state)?;
                        if let Some(pending) = &state.pending_confirm {
                            self.draw_confirm_overlay(&dc, &layout, &pending.title)?;
                        }
                        Ok(c)
                    }
                };
                dc.PopAxisAlignedClip();
                inner_res
            })();

            let end_res = dc.EndDraw(None, None).map_err(map_device_error);
            dc.SetTarget(None);
            end_res?;
            draw_res?
        };

        // 3. 将固定原点离屏位图按 1:1 整数物理像素矩形直接 COPY 到 DirectComposition Atlas 槽位
        //    （显式指定物理像素 dest_rect，完全免疫 SetDpi(96) 与 backbuffer 144 DPI 间的缩放比例偏差）
        let mut update_offset = POINT::default();
        // SAFETY: BeginDraw 成功后立刻交由 SurfaceDrawGuard 托管，保证任何分支都会调用 EndDraw。
        let surface_dc: ID2D1DeviceContext =
            match unsafe { self.surface_interop.BeginDraw(None, &raw mut update_offset) } {
                Ok(dc) => dc,
                Err(err) => return Err(map_device_error(err)),
            };
        let _guard = SurfaceDrawGuard {
            interop: &self.surface_interop,
        };
        let phys_w = (WINDOW_LOGICAL_WIDTH * scale).ceil();
        let phys_h = (WINDOW_LOGICAL_HEIGHT * scale).ceil();
        let dest_rect = D2D_RECT_F {
            left: update_offset.x as f32,
            top: update_offset.y as f32,
            right: update_offset.x as f32 + phys_w,
            bottom: update_offset.y as f32 + phys_h,
        };
        // SAFETY: SetDpi(96) + Identity 变换 + 显式物理像素 dest_rect 保证精确 1:1 像素直拷，零二次缩放与透明残影。
        unsafe {
            surface_dc.SetDpi(96.0, 96.0);
            surface_dc.SetTransform(&Matrix3x2::identity());
            surface_dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            surface_dc.DrawBitmap(
                &backbuffer,
                Some(&dest_rect),
                1.0,
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
                None,
            );
        }

        // 4. 同步独立 GPU 闪烁光标层坐标与可见性
        if let Some(pos) = caret_pos {
            let _ = self
                .caret_visual
                .SetOffset(Vector3::new(pos.x as f32, pos.y as f32, 0.0));
            let _ = self.caret_visual.SetSize(Vector2::new(
                (1.8 * scale).round().max(2.0),
                (24.0 * scale).round(),
            ));
            let _ = self.caret_visual.SetIsVisible(caret_visible);
        } else {
            let _ = self.caret_visual.SetIsVisible(false);
        }

        Ok(caret_pos)
    }

    /// 绘制液态玻璃外壳：柔和圆角外阴影 + 浅白渐层玻璃底 + 顶部微光 + 1px 渐变高光描边
    unsafe fn draw_capsule_chrome(
        &self,
        dc: &ID2D1DeviceContext,
        layout: &IslandLayout,
    ) -> ZephResult<()> {
        let cap = layout.capsule;
        let r = layout.corner_radius;

        // SAFETY: 调用方已保证 dc 处于有效的 BeginDraw 会话且所有 COM 对象在同一 UI STA 线程内访问。
        unsafe {
            // 1. 三层柔和圆角扩散投影（自然贴合任意圆角，无直角黑框，复用常驻阴影画刷）
            let shadow_layers: &[(f32, f32)] = &[(2.0, 4.0), (6.0, 10.0), (12.0, 18.0)];
            for (&(spread, y_shift), shadow_brush) in
                shadow_layers.iter().zip(self.brushes.shadows.iter())
            {
                let shadow_rect = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cap.left - spread * 0.5,
                        top: cap.top + y_shift - spread * 0.3,
                        right: cap.right + spread * 0.5,
                        bottom: cap.bottom + y_shift + spread * 0.7,
                    },
                    radiusX: r + spread * 0.4,
                    radiusY: r + spread * 0.4,
                };
                dc.FillRoundedRectangle(&shadow_rect, shadow_brush);
            }

            // 2. 浅白液态玻璃上下线性渐变底色
            let fill_brush = create_vertical_gradient(
                dc,
                cap.top,
                cap.bottom,
                self.theme.surface_top,
                self.theme.surface_bottom,
            )?;
            let cap_rr = to_rounded_rect(cap, r);
            dc.FillRoundedRectangle(&cap_rr, &fill_brush);

            // 3. 顶部 24 DIP 环境光折射内晕（增强玻璃通透厚度感）
            let sheen_bottom = (cap.top + 24.0).min(cap.bottom);
            let sheen_brush = create_vertical_gradient(
                dc,
                cap.top,
                sheen_bottom,
                self.theme.sheen_top,
                ColorRgba::from_rgb8(255, 255, 255, 0.0),
            )?;
            let sheen_rect =
                RectF::new(cap.left + 1.0, cap.top + 1.0, cap.right - 1.0, sheen_bottom);
            dc.FillRoundedRectangle(
                &to_rounded_rect(sheen_rect, (r - 1.0).max(0.0)),
                &sheen_brush,
            );

            // 4. 1px 三段式玻璃高光内描边（上方纯白折射高光 → 中段柔光过渡 → 底部冷灰蓝收边）
            let border_brush = create_vertical_gradient_3(
                dc,
                cap.top,
                cap.bottom,
                self.theme.border_top,
                0.45,
                self.theme.border_mid,
                self.theme.border_bottom,
            )?;
            let border_rect = RectF::new(
                cap.left + 0.5,
                cap.top + 0.5,
                cap.right - 0.5,
                cap.bottom - 0.5,
            );
            dc.DrawRoundedRectangle(&to_rounded_rect(border_rect, r), &border_brush, 1.0, None);
        }

        Ok(())
    }

    /// 绘制搜索框内容（极简搜索图标、文本/占位符、选区、IME 预编辑下划线）并返回光标物理坐标（光标由独立 GPU 层闪烁）
    unsafe fn draw_search_bar(
        &self,
        dc: &ID2D1DeviceContext,
        layout: &IslandLayout,
        state: &IslandState,
        scale: f32,
    ) -> ZephResult<Option<CaretPixelPos>> {
        let bar = layout.search_text_rect;
        if bar.width() < 40.0 || bar.height() < 24.0 {
            return Ok(None);
        }

        // SAFETY: 调用方已保证 dc 处于有效的 BeginDraw 会话且所有 D2D/DirectWrite 接口在同一 UI STA 线程访问。
        unsafe {
            // 左侧极简 1.6px 放大镜图标（纯矢量绘制，无位图锯齿）
            let icon_cx = layout.capsule.left + 28.0;
            let icon_cy = bar.top + bar.height() * 0.5 - 1.0;
            dc.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 {
                        x: icon_cx,
                        y: icon_cy,
                    },
                    radiusX: 7.0,
                    radiusY: 7.0,
                },
                &self.brushes.text_secondary,
                1.6,
                None,
            );
            dc.DrawLine(
                Vector2 {
                    x: icon_cx + 5.0,
                    y: icon_cy + 5.0,
                },
                Vector2 {
                    x: icon_cx + 9.2,
                    y: icon_cy + 9.2,
                },
                &self.brushes.text_secondary,
                1.7,
                None,
            );

            // 右侧极简 1.5px 线性设置齿轮图标（点击或按 Ctrl+, 直达配置中心）
            if let Some(gear_rect) = layout.settings_btn_rect {
                let gcx = (gear_rect.left + gear_rect.right) * 0.5;
                let gcy = (gear_rect.top + gear_rect.bottom) * 0.5;
                dc.FillRoundedRectangle(
                    &to_rounded_rect(gear_rect, 8.0),
                    &self.brushes.pill_idle_bg,
                );
                // 齿轮外圈与内轴圆
                dc.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { x: gcx, y: gcy },
                        radiusX: 5.2,
                        radiusY: 5.2,
                    },
                    &self.brushes.text_secondary,
                    1.5,
                    None,
                );
                dc.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { x: gcx, y: gcy },
                        radiusX: 2.0,
                        radiusY: 2.0,
                    },
                    &self.brushes.text_secondary,
                    1.3,
                    None,
                );
                // 6 枚等角齿轮外齿
                for step in 0..6 {
                    let angle = (step as f32) * core::f32::consts::FRAC_PI_3;
                    let (sin_a, cos_a) = angle.sin_cos();
                    dc.DrawLine(
                        Vector2 {
                            x: gcx + cos_a * 5.2,
                            y: gcy + sin_a * 5.2,
                        },
                        Vector2 {
                            x: gcx + cos_a * 7.6,
                            y: gcy + sin_a * 7.6,
                        },
                        &self.brushes.text_secondary,
                        1.6,
                        None,
                    );
                }
            }

            // 若已进入前缀胶囊模式，在放大镜右侧渲染紧凑圆角前缀徽章
            if let (Some(pill_rect), Some(label)) = (layout.prefix_pill_rect, state.prefix_label())
            {
                dc.FillRoundedRectangle(
                    &to_rounded_rect(pill_rect, 8.0),
                    &self.brushes.pill_active_bg,
                );
                dc.DrawRoundedRectangle(
                    &to_rounded_rect(pill_rect, 8.0),
                    &self.brushes.pill_active_border,
                    0.8,
                    None,
                );
                draw_single_line(
                    &self.dwrite_factory,
                    dc,
                    label,
                    &self.fmt_action,
                    &self.brushes.caret,
                    pill_rect,
                )?;
            }

            // 直接复用 layout.search_text_rect.left 作为文本、光标与 IMM32 的唯一坐标真源
            let text_left = bar.left;
            let text_width = (bar.right - text_left).max(16.0);
            let text_height = bar.height();

            let snap = state.input.display_snapshot();
            if snap.text.is_empty() {
                // 空态按当前模式与轮播索引展示单行语义占位提示，不堆砌多余说明
                let placeholder_w: Vec<u16> = state
                    .search_mode
                    .placeholder_at(state.placeholder_index)
                    .encode_utf16()
                    .collect();
                let text_layout: IDWriteTextLayout = self.dwrite_factory.CreateTextLayout(
                    &placeholder_w,
                    &self.fmt_search,
                    text_width,
                    text_height,
                )?;
                dc.DrawTextLayout(
                    Vector2 {
                        x: text_left,
                        y: bar.top,
                    },
                    &text_layout,
                    &self.brushes.text_placeholder,
                    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                );

                // 空态回传精确光标坐标，交由独立 GPU 光标层与 IMM32 候选框同步
                let caret_top = bar.top + (text_height - 24.0) * 0.5;
                return Ok(Some(CaretPixelPos {
                    x: (text_left * scale).round() as i32,
                    y: (caret_top * scale).round() as i32,
                    line_height: (26.0 * scale).round() as i32,
                }));
            }

            // 有输入文本时构建 DirectWrite TextLayout，精确支持选区、光标和 IME 预编辑下划线
            let wide: Vec<u16> = snap.text.encode_utf16().collect();
            let text_layout: IDWriteTextLayout = self.dwrite_factory.CreateTextLayout(
                &wide,
                &self.fmt_search,
                text_width,
                text_height,
            )?;

            // 1. 若有选区则绘制浅蓝半透明选区底色
            if let Some((sel_start, sel_end)) = snap.selection_utf16
                && sel_end > sel_start
                && let (Some(x1), Some(x2)) = (
                    hit_test_x(&text_layout, sel_start),
                    hit_test_x(&text_layout, sel_end),
                )
            {
                let sel_rect = RectF::new(
                    text_left + x1.min(x2),
                    bar.top + (text_height - 26.0) * 0.5,
                    text_left + x1.max(x2),
                    bar.top + (text_height + 26.0) * 0.5,
                );
                dc.FillRoundedRectangle(
                    &to_rounded_rect(sel_rect, 4.0),
                    &self.brushes.text_selection_bg,
                );
            }

            // 2. 绘制文本主体
            dc.DrawTextLayout(
                Vector2 {
                    x: text_left,
                    y: bar.top,
                },
                &text_layout,
                &self.brushes.text_primary,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );

            // 3. 若处于中文输入法预编辑中，绘制蓝色细下划线标示未上屏拼音
            if let Some((comp_start, comp_end)) = snap.composition_utf16
                && comp_end > comp_start
                && let (Some(x1), Some(x2)) = (
                    hit_test_x(&text_layout, comp_start),
                    hit_test_x(&text_layout, comp_end),
                )
            {
                let line_y = bar.top + (text_height + 24.0) * 0.5;
                dc.DrawLine(
                    Vector2 {
                        x: text_left + x1,
                        y: line_y,
                    },
                    Vector2 {
                        x: text_left + x2,
                        y: line_y,
                    },
                    &self.brushes.ime_underline,
                    1.6,
                    None,
                );
            }

            // 4. 精确计算输入光标坐标，交由独立 GPU 光标层闪烁并回传物理坐标给 IMM32
            let mut caret_x_rel = 0.0f32;
            let mut caret_y_rel = 0.0f32;
            let mut metrics = DWRITE_HIT_TEST_METRICS::default();
            let _ = text_layout.HitTestTextPosition(
                snap.caret_utf16,
                false,
                &raw mut caret_x_rel,
                &raw mut caret_y_rel,
                &raw mut metrics,
            );
            let caret_x = (text_left + caret_x_rel).min(bar.right);
            let caret_top = bar.top + (text_height - 24.0) * 0.5;

            Ok(Some(CaretPixelPos {
                x: (caret_x * scale).round() as i32,
                y: (caret_top * scale).round() as i32,
                line_height: (26.0 * scale).round() as i32,
            }))
        }
    }

    /// 绘制搜索框下方的轻薄磨砂单轨与纯白阻尼滑块（搜索 · 计算 · 翻译 · 指令 · 速记）
    unsafe fn draw_mode_bar(
        &self,
        dc: &ID2D1DeviceContext,
        layout: &IslandLayout,
        state: &IslandState,
    ) -> ZephResult<()> {
        let Some(rail_rect) = layout.mode_rail_rect else {
            return Ok(());
        };
        if layout.mode_pill_rects.is_empty() || rail_rect.bottom > layout.capsule.bottom - 2.0 {
            return Ok(());
        }

        let active_idx = state.search_mode.mode_bar_index();
        // SAFETY: 调用方已保证 dc 处于有效的 BeginDraw 会话。
        unsafe {
            // 1. 单一轻薄磨砂底轨（收敛 5 枚割裂边框，保持呼吸留白）
            let rail_rr = to_rounded_rect(rail_rect, 10.0);
            dc.FillRoundedRectangle(&rail_rr, &self.brushes.rail_bg);
            dc.DrawRoundedRectangle(&rail_rr, &self.brushes.rail_border, 0.8, None);

            // 2. 纯白阻尼滑动高亮滑块（由 mode_slider_x 弹簧驱动横向丝滑位移）
            if active_idx.is_some() {
                let slider_rect = RectF::from_xywh(
                    rail_rect.left + state.springs.mode_slider_x.value,
                    rail_rect.top + crate::ui::layout::MODE_RAIL_PAD,
                    crate::ui::layout::MODE_PILL_WIDTH,
                    crate::ui::layout::MODE_PILL_HEIGHT,
                );
                let sh_rect = RectF::new(
                    slider_rect.left,
                    slider_rect.top + 1.5,
                    slider_rect.right,
                    slider_rect.bottom + 1.5,
                );
                dc.FillRoundedRectangle(
                    &to_rounded_rect(sh_rect, 7.5),
                    &self.brushes.selection_shadow,
                );
                let slider_rr = to_rounded_rect(slider_rect, 7.5);
                dc.FillRoundedRectangle(&slider_rr, &self.brushes.selection_fill);
                dc.DrawRoundedRectangle(&slider_rr, &self.brushes.selection_border, 0.9, None);
            }

            // 3. 居中渲染 5 个模式名（激活项纯黑微强调，非激活项柔和次要色）
            for (idx, (pill_rect, &(_, label))) in layout
                .mode_pill_rects
                .iter()
                .zip(MODE_BAR_TABS.iter())
                .enumerate()
            {
                let brush = if active_idx == Some(idx) {
                    &self.brushes.text_primary
                } else {
                    &self.brushes.text_secondary
                };
                draw_single_line(
                    &self.dwrite_factory,
                    dc,
                    label,
                    &self.fmt_action,
                    brush,
                    *pill_rect,
                )?;
            }
        }

        Ok(())
    }

    /// 绘制高信噪比候选列表（滑行纯白浮起选卡、语义矢量图标、关键词高亮、选中按需展开元数据与渐进式键帽）
    unsafe fn draw_candidate_list(
        &self,
        dc: &ID2D1DeviceContext,
        layout: &IslandLayout,
        state: &IslandState,
    ) -> ZephResult<()> {
        let Some(div_y) = layout.divider_y else {
            return Ok(());
        };
        let cap = layout.capsule;

        // SAFETY: 调用方已保证 dc 处于有效的 BeginDraw 会话。
        unsafe {
            // 1. 极细分隔线
            dc.DrawLine(
                Vector2 {
                    x: cap.left + 16.0,
                    y: div_y,
                },
                Vector2 {
                    x: cap.right - 16.0,
                    y: div_y,
                },
                &self.brushes.divider,
                1.0,
                None,
            );

            let (start_idx, visible_items) = state.visible_results_window();
            if visible_items.is_empty() {
                return Ok(());
            }

            // 2. 鼠标悬停非选中行时渲染轻微透明高亮
            if let Some(hover_idx) = state.hovered_vis_row
                && start_idx + hover_idx != state.selected_index
                && let Some(hrow) = layout.row_rects.get(hover_idx)
                && hrow.bottom <= cap.bottom - 4.0
            {
                dc.FillRoundedRectangle(&to_rounded_rect(*hrow, 10.0), &self.brushes.hover_fill);
            }

            // 3. 阻尼滑行的纯白微光浮起选中卡片（由 sel_y / sel_h 弹簧驱动 Y 轴与高度平滑形变）
            let list_origin_y = cap.top + HEADER_TOTAL_HEIGHT + LIST_PADDING_Y;
            let card_top = list_origin_y + state.springs.sel_y.value;
            let card_bottom = (card_top + state.springs.sel_h.value).min(cap.bottom - 6.0);
            if card_bottom > card_top + 16.0 {
                let card_rect =
                    RectF::new(cap.left + 10.0, card_top, cap.right - 10.0, card_bottom);
                let sh_rect = RectF::new(
                    card_rect.left,
                    card_rect.top + 2.0,
                    card_rect.right,
                    card_rect.bottom + 2.0,
                );
                dc.FillRoundedRectangle(
                    &to_rounded_rect(sh_rect, 12.0),
                    &self.brushes.selection_shadow,
                );
                let rr = to_rounded_rect(card_rect, 12.0);
                dc.FillRoundedRectangle(&rr, &self.brushes.selection_fill);
                dc.DrawRoundedRectangle(&rr, &self.brushes.selection_border, 1.0, None);
            }

            let keycap_alpha = state.springs.keycap_opacity.value.clamp(0.0, 1.0);
            let query_text = state.input.text();

            for (vis_idx, (row, item)) in layout
                .row_rects
                .iter()
                .zip(visible_items.iter())
                .enumerate()
            {
                if row.bottom > cap.bottom - 4.0 {
                    break;
                }

                let abs_idx = start_idx + vis_idx;
                let is_selected = abs_idx == state.selected_index;
                let is_hovered = state.hovered_vis_row == Some(vis_idx);
                let show_sub = is_selected && item.has_expandable_subtitle();
                let show_row_keycaps = keycap_alpha > 0.02
                    && ((state.modifier_keycaps_active && is_selected) || is_hovered);

                // 左侧 24×24 语义图标槽（颜色项绘真实色块，其余绘 1.4px 纯矢量图标）
                let icon_y = if show_sub {
                    row.top + 8.0
                } else {
                    row.top + (row.height() - 24.0) * 0.5
                };
                let badge_rect = RectF::from_xywh(row.left + 12.0, icon_y, 24.0, 24.0);
                if let Some(swatch) = item.color_rgba {
                    let swatch_brush = create_solid_brush(dc, swatch)?;
                    dc.FillRoundedRectangle(&to_rounded_rect(badge_rect, 7.0), &swatch_brush);
                    dc.DrawRoundedRectangle(
                        &to_rounded_rect(badge_rect, 7.0),
                        &self.brushes.divider,
                        0.9,
                        None,
                    );
                } else {
                    draw_item_kind_icon(
                        dc,
                        badge_rect,
                        item.kind(),
                        &self.brushes.badge_default_bg,
                        if is_selected {
                            &self.brushes.caret
                        } else {
                            &self.brushes.text_secondary
                        },
                    );
                }

                // 右侧预留区宽度：显示键帽时预留约 140px，常规轻标签预留 88px
                let right_reserve = if show_row_keycaps { 146.0 } else { 94.0 };
                let title_x = row.left + 46.0;
                let title_w = (row.width() - 46.0 - right_reserve).max(40.0);
                let title_y = if show_sub {
                    row.top + 7.0
                } else {
                    row.top + (row.height() - 20.0) * 0.5
                };

                // 主标题支持关键词匹配高亮（DirectWrite SetDrawingEffect + SemiBold）
                let hl_ranges = compute_highlight_ranges_utf16(&item.title, query_text);
                draw_highlighted_single_line(
                    &self.dwrite_factory,
                    dc,
                    &item.title,
                    &self.fmt_title,
                    &self.brushes.text_primary,
                    &self.brushes.caret,
                    &hl_ranges,
                    RectF::from_xywh(title_x, title_y, title_w, 20.0),
                )?;

                // 次级元数据（文件路径、大小、汇率日期等）默认隐藏，仅在选中行卡片内部按需展开
                if show_sub {
                    draw_single_line(
                        &self.dwrite_factory,
                        dc,
                        &item.subtitle,
                        &self.fmt_subtitle,
                        &self.brushes.text_secondary,
                        RectF::from_xywh(
                            title_x,
                            row.top + 30.0,
                            (row.width() - 62.0).max(40.0),
                            18.0,
                        ),
                    )?;
                }

                // 右侧区域：渐进式键帽优先，默认仅展示克制轻标签或计算/译文核心强调
                if show_row_keycaps {
                    let kc_y = if show_sub {
                        row.top + 8.0
                    } else {
                        row.top + (row.height() - 20.0) * 0.5
                    };
                    let verb = format!("↵ {}", item.primary_verb());
                    let caps: &[&str] = if !item.sub_actions.is_empty() {
                        &[verb.as_str(), "Tab 动作"]
                    } else {
                        &[verb.as_str()]
                    };
                    draw_keycap_group(
                        &self.dwrite_factory,
                        dc,
                        &self.fmt_keycap,
                        &self.theme,
                        row.right - 12.0,
                        kc_y,
                        caps,
                        keycap_alpha,
                    )?;
                } else {
                    let tag_text = if item.pinned {
                        format!("置顶 · {}", item.tag)
                    } else {
                        item.tag.clone()
                    };
                    let tag_y = if show_sub {
                        row.top + 8.0
                    } else {
                        row.top + (row.height() - 20.0) * 0.5
                    };
                    let (tag_fmt, tag_brush) = if item.kind() == ItemKind::Calc {
                        (&self.fmt_value_primary, &self.brushes.caret)
                    } else {
                        (&self.fmt_tag, &self.brushes.text_secondary)
                    };
                    draw_single_line(
                        &self.dwrite_factory,
                        dc,
                        &tag_text,
                        tag_fmt,
                        tag_brush,
                        RectF::from_xywh(row.right - 90.0, tag_y, 78.0, 20.0),
                    )?;
                }
            }

            // 结果多于单屏可视行数时，在右侧边缘绘制 3px 极简半透明滚动指示条
            if state.results.len() > visible_items.len()
                && let (Some(first_row), Some(last_row)) =
                    (layout.row_rects.first(), layout.row_rects.last())
            {
                draw_scrollbar_thumb(
                    dc,
                    &self.brushes.scrollbar_thumb,
                    cap.right - 6.5,
                    first_row.top + 4.0,
                    last_row.bottom.min(cap.bottom - 8.0) - 4.0,
                    state.results.len(),
                    visible_items.len(),
                    start_idx,
                );
            }
        }

        Ok(())
    }

    /// 绘制 Tab 二级动作栏
    unsafe fn draw_submenu(
        &self,
        dc: &ID2D1DeviceContext,
        layout: &IslandLayout,
        state: &IslandState,
    ) -> ZephResult<()> {
        let Some(sub_rect) = layout.submenu_rect else {
            return Ok(());
        };
        // SAFETY: 调用方已保证 dc 处于有效的 BeginDraw 会话。
        unsafe {
            dc.DrawLine(
                Vector2 {
                    x: sub_rect.left + 4.0,
                    y: sub_rect.top,
                },
                Vector2 {
                    x: sub_rect.right - 4.0,
                    y: sub_rect.top,
                },
                &self.brushes.divider,
                1.0,
                None,
            );

            let actions = state.active_sub_actions();
            let count = actions.len().max(1) as f32;
            let slot_w = (sub_rect.width() / count).min(130.0);
            for (i, action) in actions.iter().enumerate() {
                let pill = RectF::from_xywh(
                    sub_rect.left + i as f32 * (slot_w + 8.0),
                    sub_rect.top + 6.0,
                    slot_w,
                    28.0,
                );
                let brush = if i == state.selected_action {
                    dc.FillRoundedRectangle(
                        &to_rounded_rect(pill, 10.0),
                        &self.brushes.selection_fill,
                    );
                    &self.brushes.text_primary
                } else {
                    &self.brushes.text_secondary
                };
                draw_single_line(
                    &self.dwrite_factory,
                    dc,
                    &action.label,
                    &self.fmt_action,
                    brush,
                    pill,
                )?;
            }
        }

        Ok(())
    }

    /// 绘制内嵌多行输出面板（脚本 stdout / 长句译文 / 剪贴板全文）
    unsafe fn draw_inline_preview(
        &self,
        dc: &ID2D1DeviceContext,
        layout: &IslandLayout,
        state: &IslandState,
    ) -> ZephResult<()> {
        let Some(body_rect) = compute_preview_body_rect(layout.capsule) else {
            return Ok(());
        };
        let cap = layout.capsule;
        let header_y = cap.top + crate::ui::layout::SEARCH_BAR_HEIGHT;

        // SAFETY: 调用方已保证 dc 处于有效的 BeginDraw 会话。
        unsafe {
            dc.DrawLine(
                Vector2 {
                    x: cap.left + 16.0,
                    y: header_y,
                },
                Vector2 {
                    x: cap.right - 16.0,
                    y: header_y,
                },
                &self.brushes.divider,
                1.0,
                None,
            );

            let title_rect = RectF::new(
                body_rect.left,
                body_rect.top - 4.0,
                body_rect.right,
                body_rect.top + 18.0,
            );
            draw_single_line(
                &self.dwrite_factory,
                dc,
                &state.preview_title,
                &self.fmt_title,
                &self.brushes.text_primary,
                title_rect,
            )?;

            let content_rect = RectF::new(
                body_rect.left,
                body_rect.top + 22.0,
                body_rect.right,
                body_rect.bottom,
            );
            let wide: Vec<u16> = state.preview_body.encode_utf16().collect();
            let text_layout = self.dwrite_factory.CreateTextLayout(
                &wide,
                &self.fmt_multiline,
                content_rect.width(),
                content_rect.height(),
            )?;
            dc.DrawTextLayout(
                Vector2 {
                    x: content_rect.left,
                    y: content_rect.top,
                },
                &text_layout,
                &self.brushes.text_primary,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );

            // 内嵌预览去掉常驻底部提示条；按住 Ctrl/Alt 时渐进浮现极简键帽
            let keycap_alpha = state.springs.keycap_opacity.value.clamp(0.0, 1.0);
            if keycap_alpha > 0.02 {
                draw_keycap_group(
                    &self.dwrite_factory,
                    dc,
                    &self.fmt_keycap,
                    &self.theme,
                    cap.right - 16.0,
                    cap.bottom - 28.0,
                    &["↵ 复制", "Esc 返回"],
                    keycap_alpha,
                )?;
            }
        }
        Ok(())
    }

    /// 高危脚本执行前在胶囊底部渲染轻量二次确认提示条
    unsafe fn draw_confirm_overlay(
        &self,
        dc: &ID2D1DeviceContext,
        layout: &IslandLayout,
        title: &str,
    ) -> ZephResult<()> {
        let cap = layout.capsule;
        if cap.height() < crate::ui::layout::SEARCH_BAR_HEIGHT + 34.0 {
            return Ok(());
        }
        let bar = RectF::new(
            cap.left + 12.0,
            cap.bottom - 34.0,
            cap.right - 12.0,
            cap.bottom - 6.0,
        );
        // SAFETY: 调用方已保证 dc 处于有效的 BeginDraw 会话。
        unsafe {
            dc.FillRoundedRectangle(&to_rounded_rect(bar, 10.0), &self.brushes.confirm_bg);
            draw_single_line(
                &self.dwrite_factory,
                dc,
                &format!("确认执行「{title}」？Enter 确认 · Esc 取消"),
                &self.fmt_action,
                &self.brushes.confirm_fg,
                bar,
            )?;
        }
        Ok(())
    }

    /// 绘制原生四分栏配置中心面板（常规 · 快捷键 · 搜索语法 · 引擎）
    unsafe fn draw_settings_panel(
        &self,
        dc: &ID2D1DeviceContext,
        layout: &IslandLayout,
        state: &IslandState,
    ) -> ZephResult<()> {
        let cap = layout.capsule;
        if cap.height() < 120.0 {
            return Ok(());
        }

        // SAFETY: 调用方已保证 dc 处于有效的 BeginDraw 会话。
        unsafe {
            let hdr = compute_settings_header_layout(cap);
            // 左上角返回搜索栏按钮
            dc.FillRoundedRectangle(
                &to_rounded_rect(hdr.back_btn_rect, 8.0),
                &self.brushes.pill_idle_bg,
            );
            draw_single_line(
                &self.dwrite_factory,
                dc,
                "←",
                &self.fmt_action,
                &self.brushes.text_primary,
                hdr.back_btn_rect,
            )?;

            draw_single_line(
                &self.dwrite_factory,
                dc,
                "配置中心",
                &self.fmt_title,
                &self.brushes.text_primary,
                hdr.title_rect,
            )?;

            // 顶部 4 枚极简分栏胶囊
            for (idx, (&(tab, label), &tab_rect)) in
                SETTINGS_TABS.iter().zip(hdr.tab_rects.iter()).enumerate()
            {
                let active = state.settings.active_tab == tab;
                let rr = to_rounded_rect(tab_rect, 9.0);
                if active {
                    dc.FillRoundedRectangle(&rr, &self.brushes.pill_active_bg);
                    dc.DrawRoundedRectangle(&rr, &self.brushes.pill_active_border, 0.9, None);
                } else {
                    dc.FillRoundedRectangle(&rr, &self.brushes.pill_idle_bg);
                }
                let text_brush = if active {
                    &self.brushes.caret
                } else {
                    &self.brushes.text_secondary
                };
                draw_single_line(
                    &self.dwrite_factory,
                    dc,
                    label,
                    &self.fmt_action,
                    text_brush,
                    tab_rect,
                )?;
                let _ = idx;
            }

            dc.DrawLine(
                Vector2 {
                    x: cap.left + 16.0,
                    y: cap.top + 48.0,
                },
                Vector2 {
                    x: cap.right - 16.0,
                    y: cap.top + 48.0,
                },
                &self.brushes.divider,
                1.0,
                None,
            );

            let (start_idx, visible_rows) = state.settings.visible_window();
            let rects = compute_settings_row_rects(cap, visible_rows.len());
            for (i, (row_rect, row)) in rects.iter().zip(visible_rows.iter()).enumerate() {
                // 新分组首行上方绘制 1px 极细分组线，用留白与分组替代文字说明
                if i > 0 && row.group_start {
                    dc.DrawLine(
                        Vector2 {
                            x: row_rect.left + 12.0,
                            y: row_rect.top,
                        },
                        Vector2 {
                            x: row_rect.right - 12.0,
                            y: row_rect.top,
                        },
                        &self.brushes.divider,
                        0.8,
                        None,
                    );
                }

                let abs_idx = start_idx + i;
                let is_selected = abs_idx == state.settings.selected;
                let is_hovered = state.hovered_vis_row == Some(i);
                if is_selected {
                    let sh_rect = RectF::new(
                        row_rect.left,
                        row_rect.top + 2.0,
                        row_rect.right,
                        row_rect.bottom + 2.0,
                    );
                    dc.FillRoundedRectangle(
                        &to_rounded_rect(sh_rect, 11.0),
                        &self.brushes.selection_shadow,
                    );
                    let rr = to_rounded_rect(*row_rect, 11.0);
                    dc.FillRoundedRectangle(&rr, &self.brushes.selection_fill);
                    dc.DrawRoundedRectangle(&rr, &self.brushes.selection_border, 1.0, None);
                } else if is_hovered {
                    dc.FillRoundedRectangle(
                        &to_rounded_rect(*row_rect, 10.0),
                        &self.brushes.hover_fill,
                    );
                }

                let has_sub = !row.subtitle.is_empty();
                let title_w = (row_rect.width() - 156.0).max(80.0);
                if has_sub {
                    draw_single_line(
                        &self.dwrite_factory,
                        dc,
                        &row.title,
                        &self.fmt_title,
                        &self.brushes.text_primary,
                        RectF::from_xywh(row_rect.left + 14.0, row_rect.top + 5.0, title_w, 19.0),
                    )?;
                    draw_single_line(
                        &self.dwrite_factory,
                        dc,
                        &row.subtitle,
                        &self.fmt_subtitle,
                        &self.brushes.text_secondary,
                        RectF::from_xywh(row_rect.left + 14.0, row_rect.top + 24.0, title_w, 17.0),
                    )?;
                } else {
                    draw_single_line(
                        &self.dwrite_factory,
                        dc,
                        &row.title,
                        &self.fmt_title,
                        &self.brushes.text_primary,
                        RectF::from_xywh(
                            row_rect.left + 14.0,
                            row_rect.top + (row_rect.height() - 20.0) * 0.5,
                            title_w,
                            20.0,
                        ),
                    )?;
                }

                // 右侧自解释控件：矢量胶囊开关 / 紧凑动作药丸 / 状态或热键徽章
                match &row.control {
                    SettingsControl::Toggle(on) => {
                        let sw_w = 34.0;
                        let sw_h = 18.0;
                        let sw_rect = RectF::from_xywh(
                            row_rect.right - 14.0 - sw_w,
                            row_rect.top + (row_rect.height() - sw_h) * 0.5,
                            sw_w,
                            sw_h,
                        );
                        draw_toggle_switch(
                            dc,
                            sw_rect,
                            *on,
                            &self.brushes.caret,
                            &self.brushes.switch_off_bg,
                            &self.brushes.switch_knob,
                            &self.brushes.selection_shadow,
                        );
                    }
                    SettingsControl::ActionPill { label, accent } => {
                        let pill_w =
                            (label.chars().count() as f32 * 11.5 + 22.0).clamp(52.0, 128.0);
                        let pill_h = 24.0;
                        let pill_rect = RectF::from_xywh(
                            row_rect.right - 14.0 - pill_w,
                            row_rect.top + (row_rect.height() - pill_h) * 0.5,
                            pill_w,
                            pill_h,
                        );
                        let rr = to_rounded_rect(pill_rect, 8.0);
                        if *accent {
                            dc.FillRoundedRectangle(&rr, &self.brushes.pill_active_bg);
                            dc.DrawRoundedRectangle(
                                &rr,
                                &self.brushes.pill_active_border,
                                0.9,
                                None,
                            );
                        } else {
                            dc.FillRoundedRectangle(&rr, &self.brushes.rail_bg);
                            dc.DrawRoundedRectangle(&rr, &self.brushes.rail_border, 0.8, None);
                        }
                        let fg = if *accent {
                            &self.brushes.caret
                        } else {
                            &self.brushes.text_primary
                        };
                        draw_single_line(
                            &self.dwrite_factory,
                            dc,
                            label,
                            &self.fmt_keycap,
                            fg,
                            pill_rect,
                        )?;
                    }
                    SettingsControl::ValueBadge { label, highlight } => {
                        let badge_w =
                            (label.chars().count() as f32 * 9.5 + 22.0).clamp(58.0, 134.0);
                        let badge_h = 22.0;
                        let badge_rect = RectF::from_xywh(
                            row_rect.right - 14.0 - badge_w,
                            row_rect.top + (row_rect.height() - badge_h) * 0.5,
                            badge_w,
                            badge_h,
                        );
                        let rr = to_rounded_rect(badge_rect, 7.0);
                        if *highlight {
                            dc.FillRoundedRectangle(&rr, &self.brushes.confirm_bg);
                        } else {
                            dc.FillRoundedRectangle(&rr, &self.brushes.rail_bg);
                        }
                        let fg = if *highlight {
                            &self.brushes.confirm_fg
                        } else {
                            &self.brushes.text_secondary
                        };
                        draw_single_line(
                            &self.dwrite_factory,
                            dc,
                            label,
                            &self.fmt_keycap,
                            fg,
                            badge_rect,
                        )?;
                    }
                }
            }

            if state.settings.rows.len() > visible_rows.len()
                && let (Some(first_row), Some(last_row)) = (rects.first(), rects.last())
            {
                draw_scrollbar_thumb(
                    dc,
                    &self.brushes.scrollbar_thumb,
                    cap.right - 6.5,
                    first_row.top + 4.0,
                    last_row.bottom - 4.0,
                    state.settings.rows.len(),
                    visible_rows.len(),
                    start_idx,
                );
            }

            // 移除设置页常驻底部快捷键说明条；仅长按 Ctrl/Alt 满 300ms 时在右下角淡入极简键帽
            let keycap_alpha = state.springs.keycap_opacity.value.clamp(0.0, 1.0);
            if state.modifier_keycaps_active && keycap_alpha > 0.02 {
                draw_keycap_group(
                    &self.dwrite_factory,
                    dc,
                    &self.fmt_keycap,
                    &self.theme,
                    cap.right - 16.0,
                    cap.bottom - 26.0,
                    &["←→ 切分栏", "↵ 切换", "Esc 返回"],
                    keycap_alpha,
                )?;
            }
        }

        Ok(())
    }
}

/// 绘制 34×18 DIP 原生矢量胶囊开关（开启为强调蓝，关闭为柔和磨砂灰，内嵌纯白悬浮圆钮）
unsafe fn draw_toggle_switch(
    dc: &ID2D1DeviceContext,
    rect: RectF,
    on: bool,
    on_brush: &ID2D1SolidColorBrush,
    off_brush: &ID2D1SolidColorBrush,
    knob_brush: &ID2D1SolidColorBrush,
    shadow_brush: &ID2D1SolidColorBrush,
) {
    let radius = rect.height() * 0.5;
    let knob_d = (rect.height() - 4.0).max(8.0);
    let knob_r = knob_d * 0.5;
    let knob_cx = if on {
        rect.right - 2.0 - knob_r
    } else {
        rect.left + 2.0 + knob_r
    };
    let knob_cy = (rect.top + rect.bottom) * 0.5;
    // SAFETY: 调用方已保证 dc 处于有效的 BeginDraw 会话且画刷归属同一设备。
    unsafe {
        let track_brush = if on { on_brush } else { off_brush };
        dc.FillRoundedRectangle(&to_rounded_rect(rect, radius), track_brush);
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: Vector2 {
                    x: knob_cx,
                    y: knob_cy + 1.0,
                },
                radiusX: knob_r,
                radiusY: knob_r,
            },
            shadow_brush,
        );
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: Vector2 {
                    x: knob_cx,
                    y: knob_cy,
                },
                radiusX: knob_r,
                radiusY: knob_r,
            },
            knob_brush,
        );
    }
}

/// 在列表右侧边缘绘制 3px 极简液态玻璃滚动滑块（纯视觉进度指示，零多余文字）
#[allow(clippy::too_many_arguments)]
unsafe fn draw_scrollbar_thumb(
    dc: &ID2D1DeviceContext,
    thumb_brush: &ID2D1SolidColorBrush,
    x: f32,
    track_top: f32,
    track_bottom: f32,
    total_items: usize,
    visible_items: usize,
    scroll_offset: usize,
) {
    let track_h = track_bottom - track_top;
    if track_h < 24.0 || total_items <= visible_items || visible_items == 0 {
        return;
    }
    let ratio = (visible_items as f32 / total_items as f32).clamp(0.14, 1.0);
    let thumb_h = (track_h * ratio).max(22.0).min(track_h);
    let max_offset = (total_items - visible_items).max(1) as f32;
    let progress = (scroll_offset as f32 / max_offset).clamp(0.0, 1.0);
    let thumb_y = track_top + (track_h - thumb_h) * progress;

    let rect = RectF::from_xywh(x, thumb_y, 3.0, thumb_h);
    // SAFETY: 调用方已保证 dc 处于有效的 BeginDraw 会话且 thumb_brush 归属同一 D2D 设备。
    unsafe {
        dc.FillRoundedRectangle(&to_rounded_rect(rect, 1.5), thumb_brush);
    }
}

/// 渲染独立跨进程穿透的顶部微胶囊提示窗（使用 `ID2D1DCRenderTarget + UpdateLayeredWindow`）
///
/// 采用 32-bit 预乘 Alpha 离屏位图，配合 `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`
/// 实现 100% 跨进程鼠标穿透与零抢占焦点。
pub fn render_toast_layered_window(
    hwnd: HWND,
    tone: ToastTone,
    text: &str,
    dpi: u32,
    alpha_byte: u8,
) -> ZephResult<()> {
    render_layered_pill_window(
        hwnd,
        tone,
        text,
        dpi,
        alpha_byte,
        TOAST_WIDTH,
        TOAST_HEIGHT,
        12.0,
        8.0,
        12.5,
        true,
    )
}

/// 渲染可选顶部常驻极窄灵动岛（`PillIdle`，极简微光点 + `"闪念"`，单击展开主栏）
pub fn render_pill_idle_layered_window(hwnd: HWND, dpi: u32) -> ZephResult<()> {
    render_layered_pill_window(
        hwnd,
        ToastTone::Info,
        "闪念",
        dpi,
        242,
        PILL_IDLE_WIDTH,
        PILL_IDLE_HEIGHT,
        8.0,
        6.0,
        11.5,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_layered_pill_window(
    hwnd: HWND,
    tone: ToastTone,
    text: &str,
    dpi: u32,
    alpha_byte: u8,
    canvas_w: f32,
    pill_h: f32,
    pad_x: f32,
    pad_top: f32,
    font_size: f32,
    auto_fit_width: bool,
) -> ZephResult<()> {
    let scale = dpi as f32 / 96.0;
    let phys_w = ((canvas_w + pad_x * 2.0) * scale).ceil() as i32;
    let phys_h = ((pill_h + pad_top * 2.0) * scale).ceil() as i32;
    let theme = GlassTheme::win11_liquid_glass();
    let dot_color = match tone {
        ToastTone::Success => theme.toast_dot_ok,
        ToastTone::Info => theme.toast_dot_info,
        ToastTone::Warning => theme.toast_dot_warn,
    };

    // SAFETY: 在 UI 线程中创建临时内存 DC 与 32-bit DIB 位图，绘制完毕后立即释放所有 GDI 句柄。
    unsafe {
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.is_invalid() {
            return Err(ZephError::Init("创建微胶囊内存 DC 失败".to_string()));
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: phys_w,
                biHeight: -phys_h, // Top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
        let dib = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &raw mut bits, None, 0)?;
        let old_obj = SelectObject(mem_dc, dib.into());

        // 清零像素保证外圈完全透明（alpha = 0）
        if !bits.is_null() {
            core::ptr::write_bytes(bits.cast::<u8>(), 0, (phys_w * phys_h * 4) as usize);
        }

        let draw_res: ZephResult<()> = (|| {
            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi as f32,
                dpiY: dpi as f32,
                ..Default::default()
            };
            let rt: ID2D1DCRenderTarget = d2d_factory.CreateDCRenderTarget(&rt_props)?;
            let bind_rect = RECT {
                left: 0,
                top: 0,
                right: phys_w,
                bottom: phys_h,
            };
            rt.BindDC(mem_dc, &bind_rect)?;
            rt.BeginDraw();

            rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            // 预测量文本真实像素宽度，将 Toast 胶囊自适应收紧并水平居中于固定画布（零窗口 resize 闪烁）
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let fmt = create_text_format(
                &dwrite,
                font_size,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;
            let wide: Vec<u16> = text.encode_utf16().collect();
            let actual_pill_w = if auto_fit_width {
                let layout = dwrite.CreateTextLayout(&wide, &fmt, canvas_w - 40.0, pill_h)?;
                let mut metrics = DWRITE_TEXT_METRICS::default();
                let _ = layout.GetMetrics(&raw mut metrics);
                (metrics.width + 44.0).clamp(112.0, canvas_w)
            } else {
                canvas_w
            };
            let pill_left = pad_x + (canvas_w - actual_pill_w) * 0.5;
            let pill = RectF::from_xywh(pill_left, pad_top, actual_pill_w, pill_h);
            let r = pill_h * 0.5;

            // 柔和外投影（保证浮于主液态玻璃窗之上时仍有清晰层次感）
            let shadow_brush = rt.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.06,
                    g: 0.11,
                    b: 0.22,
                    a: 0.11,
                },
                None,
            )?;
            rt.FillRoundedRectangle(
                &to_rounded_rect(
                    RectF::from_xywh(pill.left, pill.top + 3.0, pill.width(), pill.height()),
                    r,
                ),
                &shadow_brush,
            );

            // 浅白玻璃胶囊体、1px 柔和外轮廓与内高光描边
            let fill_brush = rt.CreateSolidColorBrush(&to_d2d_color(theme.toast_fill), None)?;
            let outer_rim_brush =
                rt.CreateSolidColorBrush(&to_d2d_color(theme.keycap_border), None)?;
            let border_brush = rt.CreateSolidColorBrush(&to_d2d_color(theme.toast_border), None)?;
            rt.FillRoundedRectangle(&to_rounded_rect(pill, r), &fill_brush);
            rt.DrawRoundedRectangle(&to_rounded_rect(pill, r), &outer_rim_brush, 1.0, None);
            rt.DrawRoundedRectangle(
                &to_rounded_rect(
                    RectF::from_xywh(
                        pill.left + 0.75,
                        pill.top + 0.75,
                        pill.width() - 1.5,
                        pill.height() - 1.5,
                    ),
                    (r - 0.75).max(0.0),
                ),
                &border_brush,
                0.75,
                None,
            );

            // 左侧 3.5px 语义微光状态点
            let dot_brush = rt.CreateSolidColorBrush(&to_d2d_color(dot_color), None)?;
            let dot_x = if auto_fit_width {
                pill.left + 16.0
            } else {
                pill.left + 32.0
            };
            rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 {
                        x: dot_x,
                        y: pill.top + pill.height() * 0.5,
                    },
                    radiusX: 3.5,
                    radiusY: 3.5,
                },
                &dot_brush,
            );

            // 文本提示
            let text_brush = rt.CreateSolidColorBrush(&to_d2d_color(theme.text_primary), None)?;
            let text_rect = D2D_RECT_F {
                left: dot_x + 11.0,
                top: pill.top,
                right: pill.right - 12.0,
                bottom: pill.bottom,
            };
            rt.DrawText(
                &wide,
                &fmt,
                &text_rect,
                &text_brush,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            rt.EndDraw(None, None)?;
            Ok(())
        })();

        if draw_res.is_ok() {
            let src_pt = POINT { x: 0, y: 0 };
            let win_size = SIZE {
                cx: phys_w,
                cy: phys_h,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: alpha_byte,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                None,
                Some(&win_size),
                Some(mem_dc),
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }

        let _ = SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem_dc);

        draw_res
    }
}

fn create_backdrop_layer(
    compositor: &Compositor,
    phys_w: f32,
    phys_h: f32,
    blur_radius: f32,
) -> ZephResult<(SpriteVisual, CompositionRoundedRectangleGeometry)> {
    let host_backdrop = compositor.CreateHostBackdropBrush()?;
    // 必须提前创建并复用同一个 CompositionEffectSourceParameter 实例：
    // Windows Composition 的 CreateEffectFactory 会多次调用 GetSource(0) 并按指针索引同一节点。
    let source = CompositionEffectSourceParameter::Create(&HSTRING::from("backdrop"))?;
    let effect: IGraphicsEffect = GaussianBlurEffect {
        source,
        standard_deviation: blur_radius,
    }
    .into();

    let factory = compositor.CreateEffectFactory(&effect)?;
    let effect_brush = factory.CreateBrush()?;
    effect_brush.SetSourceParameter(&HSTRING::from("backdrop"), &host_backdrop)?;

    let visual = compositor.CreateSpriteVisual()?;
    visual.SetSize(Vector2::new(phys_w, phys_h))?;
    visual.SetBrush(&effect_brush)?;

    let geom = compositor.CreateRoundedRectangleGeometry()?;
    let clip: CompositionGeometricClip = compositor.CreateGeometricClipWithGeometry(&geom)?;
    visual.SetClip(&clip)?;

    Ok((visual, geom))
}

fn create_d3d11_device() -> ZephResult<ID3D11Device> {
    let mut device: Option<ID3D11Device> = None;
    // SAFETY: 优先尝试硬件加速 D3D11 设备，若运行于无 GPU / 远程桌面环境自动回退 WARP 软件管线。
    let hw = unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&raw mut device),
            None,
            None,
        )
    };
    if hw.is_ok()
        && let Some(dev) = device
    {
        return Ok(dev);
    }

    let mut warp_dev: Option<ID3D11Device> = None;
    // SAFETY: 硬件加速不可用时安全回退 Microsoft Basic Render (WARP) 软件光栅化管线。
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&raw mut warp_dev),
            None,
            None,
        )?;
    }
    warp_dev.ok_or_else(|| ZephError::Init("创建 D3D11 设备失败".to_string()))
}

fn create_text_format(
    factory: &IDWriteFactory,
    font_size: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
) -> ZephResult<IDWriteTextFormat> {
    // SAFETY: 复用系统自带 Microsoft YaHei UI，不内嵌大体积中文字体。
    unsafe {
        let fmt = factory.CreateTextFormat(
            w!("Microsoft YaHei UI"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            font_size,
            w!("zh-CN"),
        )?;
        fmt.SetTextAlignment(align)?;
        fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        let ellipsis = factory.CreateEllipsisTrimmingSign(&fmt)?;
        fmt.SetTrimming(&trimming, &ellipsis)?;
        Ok(fmt)
    }
}

fn create_multiline_format(
    factory: &IDWriteFactory,
    font_size: f32,
) -> ZephResult<IDWriteTextFormat> {
    // SAFETY: 多行自动换行格式，用于内嵌脚本输出与译文预览。
    unsafe {
        let fmt = factory.CreateTextFormat(
            w!("Microsoft YaHei UI"),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            font_size,
            w!("zh-CN"),
        )?;
        fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        let ellipsis = factory.CreateEllipsisTrimmingSign(&fmt)?;
        fmt.SetTrimming(&trimming, &ellipsis)?;
        Ok(fmt)
    }
}

unsafe fn draw_single_line(
    factory: &IDWriteFactory,
    dc: &ID2D1DeviceContext,
    text: &str,
    fmt: &IDWriteTextFormat,
    brush: &ID2D1SolidColorBrush,
    rect: RectF,
) -> ZephResult<()> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: 调用方已保证 factory、dc、fmt、brush 均为同一线程有效 COM 对象且 dc 处于 BeginDraw 周期内。
    unsafe {
        let layout = factory.CreateTextLayout(&wide, fmt, rect.width(), rect.height())?;
        dc.DrawTextLayout(
            Vector2 {
                x: rect.left,
                y: rect.top,
            },
            &layout,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
        );
    }
    Ok(())
}

/// 绘制支持关键词匹配高亮的单行文本（利用 DirectWrite 局部 DrawingEffect + SemiBold 零额外布局开销）
#[allow(clippy::too_many_arguments)]
unsafe fn draw_highlighted_single_line(
    factory: &IDWriteFactory,
    dc: &ID2D1DeviceContext,
    text: &str,
    fmt: &IDWriteTextFormat,
    base_brush: &ID2D1SolidColorBrush,
    accent_brush: &ID2D1SolidColorBrush,
    ranges: &[(u32, u32)],
    rect: RectF,
) -> ZephResult<()> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: 调用方已保证 factory、dc、fmt、brush 均为有效 COM 对象且 dc 处于 BeginDraw 周期内。
    unsafe {
        let layout = factory.CreateTextLayout(&wide, fmt, rect.width(), rect.height())?;
        for &(start, length) in ranges {
            if length > 0 && (start + length) as usize <= wide.len() {
                let range = DWRITE_TEXT_RANGE {
                    startPosition: start,
                    length,
                };
                let _ = layout.SetDrawingEffect(accent_brush, range);
                let _ = layout.SetFontWeight(DWRITE_FONT_WEIGHT_SEMI_BOLD, range);
            }
        }
        dc.DrawTextLayout(
            Vector2 {
                x: rect.left,
                y: rect.top,
            },
            &layout,
            base_brush,
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
        );
    }
    Ok(())
}

/// 在右侧右对齐绘制一组渐进式半透明键帽（如 `↵ 打开`、`Tab 动作`）
#[allow(clippy::too_many_arguments)]
unsafe fn draw_keycap_group(
    factory: &IDWriteFactory,
    dc: &ID2D1DeviceContext,
    fmt: &IDWriteTextFormat,
    theme: &GlassTheme,
    right_edge: f32,
    top: f32,
    labels: &[&str],
    alpha: f32,
) -> ZephResult<()> {
    let mut cursor_right = right_edge;
    let cap_h = 20.0;
    let gap = 5.0;

    // SAFETY: 调用方已保证 dc 处于有效的 BeginDraw 会话且所有 COM 对象归属同一线程。
    unsafe {
        let bg = create_solid_brush(dc, theme.keycap_bg.with_alpha_mul(alpha))?;
        let border = create_solid_brush(dc, theme.keycap_border.with_alpha_mul(alpha))?;
        let fg = create_solid_brush(dc, theme.text_secondary.with_alpha_mul(alpha))?;
        for &label in labels.iter().rev() {
            let est_w = (label.chars().count() as f32 * 10.5 + 14.0).clamp(44.0, 84.0);
            let rect = RectF::from_xywh(cursor_right - est_w, top, est_w, cap_h);
            let rr = to_rounded_rect(rect, 6.0);
            dc.FillRoundedRectangle(&rr, &bg);
            dc.DrawRoundedRectangle(&rr, &border, 0.8, None);
            draw_single_line(factory, dc, label, fmt, &fg, rect)?;
            cursor_right = rect.left - gap;
        }
    }
    Ok(())
}

/// 在 24×24 槽内绘制 1.4px 极简 D2D 纯矢量语义图标（零位图内存开销，清晰区分 9 类条目）
unsafe fn draw_item_kind_icon(
    dc: &ID2D1DeviceContext,
    rect: RectF,
    kind: ItemKind,
    bg_brush: &ID2D1SolidColorBrush,
    stroke_brush: &ID2D1SolidColorBrush,
) {
    let cx = (rect.left + rect.right) * 0.5;
    let cy = (rect.top + rect.bottom) * 0.5;
    // SAFETY: 调用方已保证 dc 处于有效的 BeginDraw 会话且所有画刷归属同一 D2D 设备。
    unsafe {
        dc.FillRoundedRectangle(&to_rounded_rect(rect, 7.0), bg_brush);
        match kind {
            ItemKind::App => {
                // 极简四格微应用方框
                let box_r = RectF::from_xywh(cx - 4.8, cy - 4.8, 9.6, 9.6);
                dc.DrawRoundedRectangle(&to_rounded_rect(box_r, 2.4), stroke_brush, 1.35, None);
                dc.DrawLine(
                    Vector2 { x: cx, y: cy - 4.4 },
                    Vector2 { x: cx, y: cy + 4.4 },
                    stroke_brush,
                    1.0,
                    None,
                );
                dc.DrawLine(
                    Vector2 { x: cx - 4.4, y: cy },
                    Vector2 { x: cx + 4.4, y: cy },
                    stroke_brush,
                    1.0,
                    None,
                );
            }
            ItemKind::File => {
                // 极简文档轮廓 + 两条内容横线
                let doc = RectF::from_xywh(cx - 4.2, cy - 5.2, 8.4, 10.4);
                dc.DrawRoundedRectangle(&to_rounded_rect(doc, 1.6), stroke_brush, 1.3, None);
                dc.DrawLine(
                    Vector2 {
                        x: cx - 2.2,
                        y: cy - 1.2,
                    },
                    Vector2 {
                        x: cx + 2.2,
                        y: cy - 1.2,
                    },
                    stroke_brush,
                    1.1,
                    None,
                );
                dc.DrawLine(
                    Vector2 {
                        x: cx - 2.2,
                        y: cy + 1.8,
                    },
                    Vector2 {
                        x: cx + 1.2,
                        y: cy + 1.8,
                    },
                    stroke_brush,
                    1.1,
                    None,
                );
            }
            ItemKind::Folder => {
                // 极简文件夹轮廓 + 顶部小耳标
                let body = RectF::from_xywh(cx - 5.2, cy - 2.8, 10.4, 7.4);
                dc.DrawRoundedRectangle(&to_rounded_rect(body, 1.8), stroke_brush, 1.35, None);
                dc.DrawLine(
                    Vector2 {
                        x: cx - 4.4,
                        y: cy - 4.6,
                    },
                    Vector2 {
                        x: cx - 0.6,
                        y: cy - 4.6,
                    },
                    stroke_brush,
                    1.4,
                    None,
                );
            }
            ItemKind::Calc => {
                // 极简 `=` 符号
                dc.DrawLine(
                    Vector2 {
                        x: cx - 4.2,
                        y: cy - 2.0,
                    },
                    Vector2 {
                        x: cx + 4.2,
                        y: cy - 2.0,
                    },
                    stroke_brush,
                    1.5,
                    None,
                );
                dc.DrawLine(
                    Vector2 {
                        x: cx - 4.2,
                        y: cy + 2.0,
                    },
                    Vector2 {
                        x: cx + 4.2,
                        y: cy + 2.0,
                    },
                    stroke_brush,
                    1.5,
                    None,
                );
            }
            ItemKind::Translate => {
                // 极简互译双向折线
                dc.DrawLine(
                    Vector2 {
                        x: cx - 4.6,
                        y: cy - 2.2,
                    },
                    Vector2 {
                        x: cx + 4.6,
                        y: cy - 2.2,
                    },
                    stroke_brush,
                    1.35,
                    None,
                );
                dc.DrawLine(
                    Vector2 {
                        x: cx + 2.0,
                        y: cy - 4.6,
                    },
                    Vector2 {
                        x: cx + 4.6,
                        y: cy - 2.2,
                    },
                    stroke_brush,
                    1.35,
                    None,
                );
                dc.DrawLine(
                    Vector2 {
                        x: cx + 4.6,
                        y: cy + 2.2,
                    },
                    Vector2 {
                        x: cx - 4.6,
                        y: cy + 2.2,
                    },
                    stroke_brush,
                    1.35,
                    None,
                );
                dc.DrawLine(
                    Vector2 {
                        x: cx - 2.0,
                        y: cy + 4.6,
                    },
                    Vector2 {
                        x: cx - 4.6,
                        y: cy + 2.2,
                    },
                    stroke_brush,
                    1.35,
                    None,
                );
            }
            ItemKind::Clipboard => {
                // 极简剪贴板夹板轮廓
                let board = RectF::from_xywh(cx - 4.4, cy - 4.6, 8.8, 9.8);
                dc.DrawRoundedRectangle(&to_rounded_rect(board, 1.8), stroke_brush, 1.3, None);
                dc.DrawLine(
                    Vector2 {
                        x: cx - 2.0,
                        y: cy - 5.2,
                    },
                    Vector2 {
                        x: cx + 2.0,
                        y: cy - 5.2,
                    },
                    stroke_brush,
                    1.6,
                    None,
                );
            }
            ItemKind::Note => {
                // 极简速记三条横线
                for dy in [-3.2, 0.0, 3.2] {
                    let right_x = if dy > 1.0 { cx + 1.8 } else { cx + 4.4 };
                    dc.DrawLine(
                        Vector2 {
                            x: cx - 4.4,
                            y: cy + dy,
                        },
                        Vector2 {
                            x: right_x,
                            y: cy + dy,
                        },
                        stroke_brush,
                        1.35,
                        None,
                    );
                }
            }
            ItemKind::Settings => {
                dc.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { x: cx, y: cy },
                        radiusX: 4.4,
                        radiusY: 4.4,
                    },
                    stroke_brush,
                    1.4,
                    None,
                );
                dc.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { x: cx, y: cy },
                        radiusX: 1.6,
                        radiusY: 1.6,
                    },
                    stroke_brush,
                    1.2,
                    None,
                );
            }
            ItemKind::Command => {
                // 极简终端 `>_`
                dc.DrawLine(
                    Vector2 {
                        x: cx - 4.4,
                        y: cy - 2.8,
                    },
                    Vector2 { x: cx - 1.2, y: cy },
                    stroke_brush,
                    1.4,
                    None,
                );
                dc.DrawLine(
                    Vector2 {
                        x: cx - 4.4,
                        y: cy + 2.8,
                    },
                    Vector2 { x: cx - 1.2, y: cy },
                    stroke_brush,
                    1.4,
                    None,
                );
                dc.DrawLine(
                    Vector2 {
                        x: cx + 0.6,
                        y: cy + 2.6,
                    },
                    Vector2 {
                        x: cx + 4.4,
                        y: cy + 2.6,
                    },
                    stroke_brush,
                    1.4,
                    None,
                );
            }
        }
    }
}

fn hit_test_x(layout: &IDWriteTextLayout, utf16_pos: u32) -> Option<f32> {
    let mut x = 0.0f32;
    let mut y = 0.0f32;
    let mut metrics = DWRITE_HIT_TEST_METRICS::default();
    // SAFETY: HitTestTextPosition 写入有效栈变量。
    unsafe {
        layout
            .HitTestTextPosition(utf16_pos, false, &raw mut x, &raw mut y, &raw mut metrics)
            .ok()?;
    }
    Some(x)
}

unsafe fn create_solid_brush(
    dc: &ID2D1DeviceContext,
    color: ColorRgba,
) -> ZephResult<ID2D1SolidColorBrush> {
    // SAFETY: 调用方已保证 dc 为有效 D2D 设备上下文。
    Ok(unsafe { dc.CreateSolidColorBrush(&to_d2d_color(color), None)? })
}

unsafe fn create_vertical_gradient(
    dc: &ID2D1DeviceContext,
    top: f32,
    bottom: f32,
    top_color: ColorRgba,
    bottom_color: ColorRgba,
) -> ZephResult<ID2D1LinearGradientBrush> {
    let stops = [
        D2D1_GRADIENT_STOP {
            position: 0.0,
            color: to_d2d_color(top_color),
        },
        D2D1_GRADIENT_STOP {
            position: 1.0,
            color: to_d2d_color(bottom_color),
        },
    ];
    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
        startPoint: Vector2 { x: 0.0, y: top },
        endPoint: Vector2 { x: 0.0, y: bottom },
    };
    // SAFETY: 调用方已保证 dc 为有效 D2D 设备上下文，stops 为栈上固定 2 元素数组。
    unsafe {
        let collection = ID2D1RenderTarget::CreateGradientStopCollection(
            dc,
            &stops,
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
        )?;
        Ok(dc.CreateLinearGradientBrush(&props, None, &collection)?)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn create_vertical_gradient_3(
    dc: &ID2D1DeviceContext,
    top: f32,
    bottom: f32,
    top_color: ColorRgba,
    mid_pos: f32,
    mid_color: ColorRgba,
    bottom_color: ColorRgba,
) -> ZephResult<ID2D1LinearGradientBrush> {
    let stops = [
        D2D1_GRADIENT_STOP {
            position: 0.0,
            color: to_d2d_color(top_color),
        },
        D2D1_GRADIENT_STOP {
            position: mid_pos,
            color: to_d2d_color(mid_color),
        },
        D2D1_GRADIENT_STOP {
            position: 1.0,
            color: to_d2d_color(bottom_color),
        },
    ];
    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
        startPoint: Vector2 { x: 0.0, y: top },
        endPoint: Vector2 { x: 0.0, y: bottom },
    };
    // SAFETY: 调用方已保证 dc 为有效 D2D 设备上下文，stops 为栈上固定 3 元素数组。
    unsafe {
        let collection = ID2D1RenderTarget::CreateGradientStopCollection(
            dc,
            &stops,
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
        )?;
        Ok(dc.CreateLinearGradientBrush(&props, None, &collection)?)
    }
}

const fn to_d2d_color(c: ColorRgba) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

const fn to_rounded_rect(r: RectF, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        },
        radiusX: radius,
        radiusY: radius,
    }
}

fn map_device_error(err: windows::core::Error) -> ZephError {
    let code = err.code();
    if code == D2DERR_RECREATE_TARGET
        || code == DXGI_ERROR_DEVICE_REMOVED
        || code == DXGI_ERROR_DEVICE_RESET
    {
        ZephError::GraphicsDeviceLost
    } else {
        ZephError::Windows(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::is_windows_11_or_newer;
    use crate::platform::window::init_dispatcher_queue;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

    struct TestComGuard;
    impl Drop for TestComGuard {
        fn drop(&mut self) {
            // SAFETY: 与测试线程内 CoInitializeEx 成对释放 COM STA。
            unsafe {
                CoUninitialize();
            }
        }
    }

    #[test]
    fn backdrop_blur_effect_factory_should_succeed_on_win11() {
        // SAFETY: 测试线程独立初始化 COM STA。
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let _com = TestComGuard;

        // 1. 验证 Direct2D 1.1 主题画刷池可在硬件/WARP 设备上成功预创建（无头 CI 与真机均可运行）
        let d3d = create_d3d11_device().expect("d3d11");
        let dxgi: IDXGIDevice = d3d.cast().expect("dxgi");
        // SAFETY: 测试线程中创建临时单线程 D2D1 工厂与设备验证画刷池。
        let d2d_device = unsafe {
            let factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).expect("d2d factory");
            factory.CreateDevice(&dxgi).expect("d2d device")
        };
        let theme = GlassTheme::win11_liquid_glass();
        assert!(CachedBrushes::create(&d2d_device, &theme).is_ok());

        // 2. Win11 桌面环境下验证 HostBackdropBrush + GaussianBlur 合成管线（无桌面会话的无头 CI 环境自动跳过）
        if !is_windows_11_or_newer() || std::env::var_os("CI").is_some() {
            return;
        }
        let _dq = init_dispatcher_queue().expect("dispatcher queue");
        let compositor = Compositor::new().expect("compositor");
        let res = create_backdrop_layer(&compositor, 640.0, 58.0, 24.0);
        assert!(res.is_ok(), "create_backdrop_layer failed: {:?}", res.err());
    }
}
