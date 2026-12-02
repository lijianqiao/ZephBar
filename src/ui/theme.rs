//! iOS 液态玻璃浅白色板与分级主题定义
//!
//! 实现流程：
//! 1. 定义纯数据 `ColorRgba` 与 `GlassTheme`，与 Direct2D 具体类型解耦，方便测试与主题切换；
//! 2. 提供两套开箱即用预设：
//!    - Windows 11 (22000+) 液态玻璃：配合底层 `HostBackdropBrush + GaussianBlur`，叠加高通透浅白渐变与 1px 玻璃高光描边；
//!    - Windows 10 优雅降级：提升底色不透明度并保留高光描边与克制投影，确保无毛玻璃时依然通透清晰。

/// 归一化浮点 RGBA 颜色（范围 0.0..=1.0）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorRgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl ColorRgba {
    /// 从 0..=255 RGB 整数与 0.0..=1.0 透明度构造颜色
    pub const fn from_rgb8(r: u8, g: u8, b: u8, a: f32) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a,
        }
    }
}

/// 液态玻璃视觉主题参数
#[derive(Debug, Clone, Copy)]
pub struct GlassTheme {
    /// 背景高斯模糊半径（仅 Win11 HostBackdrop 路径生效）
    pub backdrop_blur_radius: f32,
    /// 胶囊表面顶部渐层底色
    pub surface_top: ColorRgba,
    /// 胶囊表面底部渐层底色
    pub surface_bottom: ColorRgba,
    /// 1px 玻璃高光描边顶部色（模拟上方环境光折射高光）
    pub border_top: ColorRgba,
    /// 1px 玻璃高光描边底部色（柔和收边）
    pub border_bottom: ColorRgba,
    /// 列表分隔线颜色
    pub divider: ColorRgba,
    /// 主文字颜色（搜索内容、候选题头）
    pub text_primary: ColorRgba,
    /// 次要文字颜色（副标题、快捷键提示）
    pub text_secondary: ColorRgba,
    /// 搜索框空态占位文字颜色
    pub text_placeholder: ColorRgba,
    /// 选中候选高亮底色
    pub selection_fill: ColorRgba,
    /// 选中候选高亮细边色
    pub selection_border: ColorRgba,
    /// 输入光标颜色
    pub caret: ColorRgba,
    /// 文本选区底色
    pub text_selection_bg: ColorRgba,
    /// 中文输入法预编辑下划线颜色
    pub ime_underline: ColorRgba,
    /// 状态微胶囊底色与高光边
    pub toast_fill: ColorRgba,
    pub toast_border: ColorRgba,
}

impl GlassTheme {
    /// Windows 11 原生液态玻璃浅白主题（配合背景实时高斯模糊）
    pub const fn win11_liquid_glass() -> Self {
        Self {
            backdrop_blur_radius: 20.0,
            surface_top: ColorRgba::from_rgb8(255, 255, 255, 0.72),
            surface_bottom: ColorRgba::from_rgb8(244, 247, 252, 0.62),
            border_top: ColorRgba::from_rgb8(255, 255, 255, 0.92),
            border_bottom: ColorRgba::from_rgb8(186, 198, 218, 0.45),
            divider: ColorRgba::from_rgb8(15, 23, 42, 0.08),
            text_primary: ColorRgba::from_rgb8(18, 24, 38, 0.94),
            text_secondary: ColorRgba::from_rgb8(82, 96, 122, 0.85),
            text_placeholder: ColorRgba::from_rgb8(116, 128, 150, 0.72),
            selection_fill: ColorRgba::from_rgb8(255, 255, 255, 0.68),
            selection_border: ColorRgba::from_rgb8(255, 255, 255, 0.88),
            caret: ColorRgba::from_rgb8(26, 108, 245, 0.96),
            text_selection_bg: ColorRgba::from_rgb8(37, 117, 252, 0.20),
            ime_underline: ColorRgba::from_rgb8(26, 108, 245, 0.85),
            toast_fill: ColorRgba::from_rgb8(252, 253, 255, 0.90),
            toast_border: ColorRgba::from_rgb8(255, 255, 255, 0.95),
        }
    }

    /// Windows 10 降级浅白磨砂主题（提高表面不透明度以保证文字可读性）
    pub const fn win10_fallback() -> Self {
        let mut theme = Self::win11_liquid_glass();
        theme.backdrop_blur_radius = 0.0;
        theme.surface_top = ColorRgba::from_rgb8(252, 253, 255, 0.94);
        theme.surface_bottom = ColorRgba::from_rgb8(243, 246, 251, 0.92);
        theme.border_top = ColorRgba::from_rgb8(255, 255, 255, 0.96);
        theme.border_bottom = ColorRgba::from_rgb8(170, 184, 206, 0.60);
        theme
    }
}
