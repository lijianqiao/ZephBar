//! iOS 液态玻璃浅白色板与分级主题定义（Design Tokens）
//!
//! 实现流程：
//! 1. 定义纯数据 `ColorRgba` 与 `GlassTheme`，与 Direct2D 具体类型解耦，方便测试与主题切换；
//! 2. 提供两套开箱即用预设：
//!    - Windows 11 (22000+) 液态玻璃：配合底层 `HostBackdropBrush + GaussianBlur`，叠加浅白渐层底色、
//!      3 段式 1px 玻璃折射高光内描边与纯白微光浮起选中卡；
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

    /// 保持 RGB 不变，按给定系数缩放透明度（用于渐进式键帽等淡入淡出效果）
    #[allow(dead_code)]
    pub const fn with_alpha_mul(self, factor: f32) -> Self {
        Self {
            r: self.r,
            g: self.g,
            b: self.b,
            a: self.a * factor,
        }
    }
}

/// 液态玻璃视觉主题参数（所有颜色均由 Direct2D 常驻画刷池复用）
#[derive(Debug, Clone, Copy)]
pub struct GlassTheme {
    /// 背景高斯模糊半径（仅 Win11 HostBackdrop 路径生效）
    pub backdrop_blur_radius: f32,
    /// 胶囊表面顶部渐层底色
    pub surface_top: ColorRgba,
    /// 胶囊表面底部渐层底色
    pub surface_bottom: ColorRgba,
    /// 顶部环境光折射内晕色
    pub sheen_top: ColorRgba,
    /// 1px 玻璃高光描边顶部色（上方入射高光）
    pub border_top: ColorRgba,
    /// 1px 玻璃高光描边中段色（0.45 位置，模拟玻璃折射厚度过渡）
    pub border_mid: ColorRgba,
    /// 1px 玻璃高光描边底部色（柔和收边）
    pub border_bottom: ColorRgba,
    /// 三层柔和外部弥散阴影透明度
    pub shadow_alphas: [f32; 3],
    /// 列表分隔线颜色
    pub divider: ColorRgba,
    /// 主文字颜色（搜索内容、候选题头、核心数值）
    pub text_primary: ColorRgba,
    /// 次要文字颜色（展开后的次级元数据、弱标签）
    pub text_secondary: ColorRgba,
    /// 搜索框空态动态占位符颜色
    pub text_placeholder: ColorRgba,
    /// 选中候选与模式滑块的纯白微光浮起底色
    pub selection_fill: ColorRgba,
    /// 浮起卡片 1px 极细白边
    pub selection_border: ColorRgba,
    /// 浮起卡片极轻悬浮微影
    pub selection_shadow: ColorRgba,
    /// 鼠标悬停非选中行时的轻微反馈底色
    pub hover_fill: ColorRgba,
    /// 顶部 5 枚模式胶囊共用的轻薄磨砂底轨
    pub rail_bg: ColorRgba,
    pub rail_border: ColorRgba,
    /// 主强调色（光标、关键词匹配高亮、激活前缀徽章、开启态开关）
    pub caret: ColorRgba,
    /// 柔和强调底色（前缀徽章、结果柔光底）
    pub accent_soft_bg: ColorRgba,
    /// 文本选区底色
    pub text_selection_bg: ColorRgba,
    /// 中文输入法预编辑下划线颜色
    pub ime_underline: ColorRgba,
    /// 渐进式半透明键帽底色与细边
    pub keycap_bg: ColorRgba,
    pub keycap_border: ColorRgba,
    /// 设置页原生矢量胶囊开关关闭底色与纯白圆钮
    pub switch_off_bg: ColorRgba,
    pub switch_knob: ColorRgba,
    /// 状态微胶囊（ToastPill）底色、高光边与三态微光点
    pub toast_fill: ColorRgba,
    pub toast_border: ColorRgba,
    pub toast_dot_ok: ColorRgba,
    #[allow(dead_code)]
    pub toast_dot_info: ColorRgba,
    #[allow(dead_code)]
    pub toast_dot_warn: ColorRgba,
}

impl GlassTheme {
    /// Windows 11 原生液态玻璃浅白主题（配合背景实时高斯模糊）
    pub const fn win11_liquid_glass() -> Self {
        Self {
            backdrop_blur_radius: 22.0,
            surface_top: ColorRgba::from_rgb8(252, 253, 255, 0.74),
            surface_bottom: ColorRgba::from_rgb8(245, 248, 255, 0.66),
            sheen_top: ColorRgba::from_rgb8(255, 255, 255, 0.44),
            border_top: ColorRgba::from_rgb8(255, 255, 255, 0.95),
            border_mid: ColorRgba::from_rgb8(255, 255, 255, 0.42),
            border_bottom: ColorRgba::from_rgb8(176, 190, 214, 0.48),
            shadow_alphas: [0.045, 0.032, 0.018],
            divider: ColorRgba::from_rgb8(15, 23, 42, 0.075),
            text_primary: ColorRgba::from_rgb8(17, 24, 39, 0.94),
            text_secondary: ColorRgba::from_rgb8(75, 89, 114, 0.84),
            text_placeholder: ColorRgba::from_rgb8(112, 125, 148, 0.66),
            selection_fill: ColorRgba::from_rgb8(255, 255, 255, 0.88),
            selection_border: ColorRgba::from_rgb8(255, 255, 255, 0.98),
            selection_shadow: ColorRgba::from_rgb8(15, 28, 56, 0.055),
            hover_fill: ColorRgba::from_rgb8(255, 255, 255, 0.46),
            rail_bg: ColorRgba::from_rgb8(15, 23, 42, 0.045),
            rail_border: ColorRgba::from_rgb8(255, 255, 255, 0.55),
            caret: ColorRgba::from_rgb8(26, 108, 245, 0.96),
            accent_soft_bg: ColorRgba::from_rgb8(26, 108, 245, 0.11),
            text_selection_bg: ColorRgba::from_rgb8(37, 117, 252, 0.20),
            ime_underline: ColorRgba::from_rgb8(26, 108, 245, 0.85),
            keycap_bg: ColorRgba::from_rgb8(255, 255, 255, 0.78),
            keycap_border: ColorRgba::from_rgb8(15, 23, 42, 0.10),
            switch_off_bg: ColorRgba::from_rgb8(15, 23, 42, 0.14),
            switch_knob: ColorRgba::from_rgb8(255, 255, 255, 0.98),
            toast_fill: ColorRgba::from_rgb8(252, 253, 255, 0.92),
            toast_border: ColorRgba::from_rgb8(255, 255, 255, 0.96),
            toast_dot_ok: ColorRgba::from_rgb8(24, 184, 108, 0.95),
            toast_dot_info: ColorRgba::from_rgb8(26, 108, 245, 0.95),
            toast_dot_warn: ColorRgba::from_rgb8(229, 138, 25, 0.95),
        }
    }

    /// Windows 10 降级浅白磨砂主题（提高表面不透明度以保证无实时毛玻璃时的可读性）
    pub const fn win10_fallback() -> Self {
        let mut theme = Self::win11_liquid_glass();
        theme.backdrop_blur_radius = 0.0;
        theme.surface_top = ColorRgba::from_rgb8(252, 253, 255, 0.95);
        theme.surface_bottom = ColorRgba::from_rgb8(243, 246, 252, 0.93);
        theme.sheen_top = ColorRgba::from_rgb8(255, 255, 255, 0.30);
        theme.border_top = ColorRgba::from_rgb8(255, 255, 255, 0.98);
        theme.border_mid = ColorRgba::from_rgb8(218, 226, 238, 0.65);
        theme.border_bottom = ColorRgba::from_rgb8(166, 180, 204, 0.66);
        theme.shadow_alphas = [0.060, 0.040, 0.022];
        theme.selection_fill = ColorRgba::from_rgb8(255, 255, 255, 0.96);
        theme.selection_border = ColorRgba::from_rgb8(206, 218, 236, 0.85);
        theme.selection_shadow = ColorRgba::from_rgb8(15, 28, 56, 0.070);
        theme.hover_fill = ColorRgba::from_rgb8(255, 255, 255, 0.58);
        theme.rail_bg = ColorRgba::from_rgb8(15, 23, 42, 0.055);
        theme.rail_border = ColorRgba::from_rgb8(255, 255, 255, 0.80);
        theme.accent_soft_bg = ColorRgba::from_rgb8(26, 108, 245, 0.13);
        theme.keycap_bg = ColorRgba::from_rgb8(248, 250, 253, 0.94);
        theme.keycap_border = ColorRgba::from_rgb8(15, 23, 42, 0.14);
        theme
    }
}
