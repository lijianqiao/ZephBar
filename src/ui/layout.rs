//! 灵动岛逻辑像素布局与圆角命中计算
//!
//! 实现流程：
//! 1. 定义固定透明合成窗口的逻辑尺寸与液态玻璃胶囊的基础排版参数；
//! 2. 根据当前动画帧的胶囊宽高算出搜索输入区、分隔线、候选列表行与二级动作栏的精确矩形；
//! 3. 提供圆角矩形精确命中函数 `hit_test_capsule`，用于展开态判断点击是否落在胶囊外部以立即隐藏。

/// 主合成窗口固定逻辑宽度（留出左右与底部投影呼吸空间，避免 resize 闪烁）
pub const WINDOW_LOGICAL_WIDTH: f32 = 720.0;
/// 主合成窗口固定逻辑高度（留足搜索栏 + 模式胶囊条 + 5 条候选 + 二级动作栏空间）
pub const WINDOW_LOGICAL_HEIGHT: f32 = 496.0;
/// 胶囊距离屏幕顶部的留白（灵动岛悬浮感）
pub const CAPSULE_TOP_MARGIN: f32 = 14.0;
/// 展开态液态玻璃条标准逻辑宽度
pub const CAPSULE_EXPANDED_WIDTH: f32 = 640.0;
/// 搜索栏单行高度
pub const SEARCH_BAR_HEIGHT: f32 = 54.0;
/// 顶部模式选择磨砂轨道区域高度（搜索 · 计算 · 翻译 · 指令 · 速记）
pub const MODE_BAR_HEIGHT: f32 = 38.0;
/// 搜索栏 + 模式选择条合并头部高度
pub const HEADER_TOTAL_HEIGHT: f32 = SEARCH_BAR_HEIGHT + MODE_BAR_HEIGHT;
/// 顶部模式磨砂轨道内单个页签尺寸与间距
pub const MODE_TAB_COUNT: usize = 5;
pub const MODE_PILL_WIDTH: f32 = 58.0;
pub const MODE_PILL_HEIGHT: f32 = 24.0;
pub const MODE_PILL_GAP: f32 = 4.0;
pub const MODE_RAIL_PAD: f32 = 3.0;
/// 候选列表非选中紧凑单行高度（高信噪比：仅图标 + 主标题 + 右侧轻标签/核心值）
pub const LIST_ROW_COMPACT_HEIGHT: f32 = 40.0;
/// 候选列表当前选中展开行高度（卡片内展开次级元数据如路径/体积/汇率日期）
pub const LIST_ROW_SELECTED_HEIGHT: f32 = 56.0;
/// 候选列表当前选中行无副标题时的微展开高度
pub const LIST_ROW_SELECTED_NO_SUB_HEIGHT: f32 = 44.0;
/// 设置页单行高度（去冗长小字后紧凑排布，单屏可舒适展示 7 行）
pub const LIST_ROW_HEIGHT: f32 = 46.0;
/// 列表上下内边距
pub const LIST_PADDING_Y: f32 = 8.0;
/// 二级动作栏高度
pub const SUBMENU_HEIGHT: f32 = 40.0;
/// 仅搜索栏时的胶囊圆角半径
pub const CORNER_RADIUS_BAR: f32 = 22.0;
/// 展开列表时的液态玻璃圆角半径
pub const CORNER_RADIUS_EXPANDED: f32 = 20.0;
/// 独立状态微胶囊（ToastPill）画布最大逻辑宽度与胶囊高度（实际胶囊宽度按文案自动收缩于 124..=216 DIP）
pub const TOAST_WIDTH: f32 = 240.0;
pub const TOAST_HEIGHT: f32 = 34.0;
/// 可选顶部常驻极窄灵动岛（PillIdle）逻辑尺寸
pub const PILL_IDLE_WIDTH: f32 = 116.0;
pub const PILL_IDLE_HEIGHT: f32 = 24.0;
/// 原生设置中心面板目标高度
pub const SETTINGS_CAPSULE_HEIGHT: f32 = 396.0;
/// Phase 1 最多同时展示的候选行数
pub const MAX_VISIBLE_ROWS: usize = 5;
/// 内嵌多行文本预览面板高度（脚本输出 / 长句翻译）
pub const INLINE_PREVIEW_HEIGHT: f32 = 228.0;

/// 逻辑像素矩形
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectF {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl RectF {
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn from_xywh(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }

    pub fn width(&self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    pub fn height(&self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }
}

/// 灵动岛目标几何尺寸
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CapsuleTarget {
    pub width: f32,
    pub height: f32,
    pub corner_radius: f32,
}

/// 某一动画帧下的完整布局区域
#[derive(Debug, Clone)]
pub struct IslandLayout {
    pub capsule: RectF,
    pub corner_radius: f32,
    pub prefix_pill_rect: Option<RectF>,
    pub search_text_rect: RectF,
    /// 搜索栏最右侧的设置齿轮图标按钮区域
    pub settings_btn_rect: Option<RectF>,
    /// 顶部 5 枚模式胶囊共用的轻薄磨砂底轨区域
    pub mode_rail_rect: Option<RectF>,
    /// 搜索框下方的 5 枚模式选择胶囊区域（搜索 / 计算 / 翻译 / 指令 / 速记）
    pub mode_pill_rects: Vec<RectF>,
    pub divider_y: Option<f32>,
    pub row_rects: Vec<RectF>,
    pub submenu_rect: Option<RectF>,
}

/// 配置中心顶部导航栏（返回按钮 + 4 枚分栏胶囊）布局区域
#[derive(Debug, Clone, Copy)]
pub struct SettingsHeaderLayout {
    pub back_btn_rect: RectF,
    pub title_rect: RectF,
    pub tab_rects: [RectF; 4],
}

/// 计算第 `idx` 枚顶部模式滑块相对于 `mode_rail_rect.left` 的目标横坐标
pub const fn mode_tab_rel_x(idx: usize) -> f32 {
    MODE_RAIL_PAD + idx as f32 * (MODE_PILL_WIDTH + MODE_PILL_GAP)
}

/// 根据可见候选数与是否展开二级动作，计算灵动岛目标尺寸（默认选中行带副标题展开）
#[cfg(test)]
pub fn compute_target_capsule(visible_rows: usize, show_submenu: bool) -> CapsuleTarget {
    compute_target_capsule_ex(visible_rows, show_submenu, true)
}

/// 变高列表版本：仅当前选中行展开至 56 DIP（无副标题 44 DIP），其余非选中行保持 40 DIP 紧凑单行
pub fn compute_target_capsule_ex(
    visible_rows: usize,
    show_submenu: bool,
    selected_has_subtitle: bool,
) -> CapsuleTarget {
    let clamped_rows = visible_rows.min(MAX_VISIBLE_ROWS);
    if clamped_rows == 0 {
        return CapsuleTarget {
            width: CAPSULE_EXPANDED_WIDTH,
            height: HEADER_TOTAL_HEIGHT,
            corner_radius: CORNER_RADIUS_BAR,
        };
    }

    let sel_h = if selected_has_subtitle {
        LIST_ROW_SELECTED_HEIGHT
    } else {
        LIST_ROW_SELECTED_NO_SUB_HEIGHT
    };
    let list_height =
        (clamped_rows - 1) as f32 * LIST_ROW_COMPACT_HEIGHT + sel_h + LIST_PADDING_Y * 2.0;
    let submenu_extra = if show_submenu { SUBMENU_HEIGHT } else { 0.0 };
    let max_capsule_height = WINDOW_LOGICAL_HEIGHT - CAPSULE_TOP_MARGIN - 16.0;

    CapsuleTarget {
        width: CAPSULE_EXPANDED_WIDTH,
        height: (HEADER_TOTAL_HEIGHT + list_height + submenu_extra).min(max_capsule_height),
        corner_radius: CORNER_RADIUS_EXPANDED,
    }
}

/// 计算当前选中行相对于列表起点（`capsule.top + HEADER_TOTAL_HEIGHT + LIST_PADDING_Y`）的目标 `(rel_y, height)`
pub const fn selected_row_target_yh(
    selected_vis_idx: usize,
    selected_has_subtitle: bool,
) -> (f32, f32) {
    let rel_y = selected_vis_idx as f32 * LIST_ROW_COMPACT_HEIGHT;
    let h = if selected_has_subtitle {
        LIST_ROW_SELECTED_HEIGHT
    } else {
        LIST_ROW_SELECTED_NO_SUB_HEIGHT
    };
    (rel_y, h)
}

/// 计算查询词在候选标题中命中的 UTF-16 `(start, length)` 高亮区间（优先连续子串，次选模糊子序列）
pub fn compute_highlight_ranges_utf16(title: &str, query: &str) -> Vec<(u32, u32)> {
    let q = query.trim();
    if q.is_empty() || title.is_empty() {
        return Vec::new();
    }
    // 跳过纯前缀或结构化操作符 token，提取首个有效关键词片段
    let effective = q
        .trim_start_matches(['/', '!', '(', '<', '"'])
        .split(|c: char| c.is_whitespace() || matches!(c, '|' | ')' | '>'))
        .find(|tok| !tok.is_empty() && !tok.contains(':'))
        .unwrap_or("")
        .trim_matches(['*', '?', '"']);
    if effective.is_empty() {
        return Vec::new();
    }

    let title_chars: Vec<(u32, u32, char)> = {
        let mut out = Vec::new();
        let mut u16_pos = 0u32;
        for ch in title.chars() {
            let len16 = ch.len_utf16() as u32;
            out.push((u16_pos, len16, ch.to_ascii_lowercase()));
            u16_pos += len16;
        }
        out
    };
    let needle: Vec<char> = effective.chars().map(|c| c.to_ascii_lowercase()).collect();
    if needle.is_empty() || needle.len() > title_chars.len() {
        return Vec::new();
    }

    // 1. 优先精确连续子串匹配
    for i in 0..=title_chars.len() - needle.len() {
        if (0..needle.len()).all(|j| title_chars[i + j].2 == needle[j]) {
            let start = title_chars[i].0;
            let last = title_chars[i + needle.len() - 1];
            return vec![(start, (last.0 + last.1) - start)];
        }
    }

    // 2. 次选有序子序列匹配并合并相邻区间
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    let mut ni = 0usize;
    for &(u16_pos, len16, ch) in &title_chars {
        if ch == needle[ni] {
            if let Some(last) = ranges.last_mut()
                && last.0 + last.1 == u16_pos
            {
                last.1 += len16;
            } else {
                ranges.push((u16_pos, len16));
            }
            ni += 1;
            if ni == needle.len() {
                return ranges;
            }
        }
    }
    Vec::new()
}

/// 计算内嵌多行输出预览面板的目标尺寸
pub fn compute_target_preview() -> CapsuleTarget {
    let max_capsule_height = WINDOW_LOGICAL_HEIGHT - CAPSULE_TOP_MARGIN - 16.0;
    CapsuleTarget {
        width: CAPSULE_EXPANDED_WIDTH,
        height: (SEARCH_BAR_HEIGHT + INLINE_PREVIEW_HEIGHT).min(max_capsule_height),
        corner_radius: CORNER_RADIUS_EXPANDED,
    }
}

/// 根据胶囊整体区域计算内嵌多行预览正文矩形
pub fn compute_preview_body_rect(capsule: RectF) -> Option<RectF> {
    if capsule.height() <= SEARCH_BAR_HEIGHT + 40.0 {
        return None;
    }
    Some(RectF::new(
        capsule.left + 20.0,
        capsule.top + SEARCH_BAR_HEIGHT + 12.0,
        capsule.right - 20.0,
        capsule.bottom - 34.0,
    ))
}

/// 计算原生设置中心面板的目标尺寸
pub fn compute_target_settings() -> CapsuleTarget {
    let max_capsule_height = WINDOW_LOGICAL_HEIGHT - CAPSULE_TOP_MARGIN - 16.0;
    CapsuleTarget {
        width: CAPSULE_EXPANDED_WIDTH,
        height: SETTINGS_CAPSULE_HEIGHT.min(max_capsule_height),
        corner_radius: CORNER_RADIUS_EXPANDED,
    }
}

/// 计算配置中心顶栏（返回按钮 + 4 枚分栏胶囊：常规 / 快捷键 / 搜索语法 / 引擎）
pub fn compute_settings_header_layout(capsule: RectF) -> SettingsHeaderLayout {
    let back_btn_rect = RectF::from_xywh(capsule.left + 16.0, capsule.top + 12.0, 28.0, 26.0);
    let title_rect = RectF::from_xywh(capsule.left + 48.0, capsule.top + 12.0, 100.0, 26.0);
    let tab_h = 26.0;
    let tab_y = capsule.top + 12.0;
    let gap = 6.0;
    let w0 = 54.0;
    let w1 = 68.0;
    let w2 = 76.0;
    let w3 = 54.0;
    let total_tabs_w = w0 + w1 + w2 + w3 + gap * 3.0;
    let start_x = capsule.right - 16.0 - total_tabs_w;
    let tab0 = RectF::from_xywh(start_x, tab_y, w0, tab_h);
    let tab1 = RectF::from_xywh(tab0.right + gap, tab_y, w1, tab_h);
    let tab2 = RectF::from_xywh(tab1.right + gap, tab_y, w2, tab_h);
    let tab3 = RectF::from_xywh(tab2.right + gap, tab_y, w3, tab_h);
    SettingsHeaderLayout {
        back_btn_rect,
        title_rect,
        tab_rects: [tab0, tab1, tab2, tab3],
    }
}

/// 计算设置中心当前页各列表行矩形区域（移除常驻底部提示条后释放底部空间）
pub fn compute_settings_row_rects(capsule: RectF, visible_count: usize) -> Vec<RectF> {
    if capsule.height() < 120.0 {
        return Vec::new();
    }
    let mut rects = Vec::with_capacity(visible_count);
    let mut cursor_y = capsule.top + 54.0;
    for _ in 0..visible_count {
        if cursor_y + LIST_ROW_HEIGHT > capsule.bottom - 12.0 {
            break;
        }
        rects.push(RectF::new(
            capsule.left + 12.0,
            cursor_y,
            capsule.right - 12.0,
            cursor_y + LIST_ROW_HEIGHT,
        ));
        cursor_y += LIST_ROW_HEIGHT;
    }
    rects
}

/// 根据当前弹簧插值出的宽高圆角，计算各 UI 区域矩形（默认选中第 0 行带副标题）
#[cfg(test)]
pub fn compute_frame_layout(
    capsule_width: f32,
    capsule_height: f32,
    corner_radius: f32,
    visible_rows: usize,
    show_submenu: bool,
    prefix_label: Option<&str>,
) -> IslandLayout {
    compute_frame_layout_ex(
        capsule_width,
        capsule_height,
        corner_radius,
        visible_rows,
        show_submenu,
        prefix_label,
        (visible_rows > 0).then_some(0),
        true,
    )
}

/// 变高列表完整布局计算：仅 `selected_vis_idx` 展开至 `56 DIP`（无副标题 `44 DIP`），其余行保持 `40 DIP` 单行
#[allow(clippy::too_many_arguments)]
pub fn compute_frame_layout_ex(
    capsule_width: f32,
    capsule_height: f32,
    corner_radius: f32,
    visible_rows: usize,
    show_submenu: bool,
    prefix_label: Option<&str>,
    selected_vis_idx: Option<usize>,
    selected_has_subtitle: bool,
) -> IslandLayout {
    let left = (WINDOW_LOGICAL_WIDTH - capsule_width) * 0.5;
    let capsule = RectF::from_xywh(left, CAPSULE_TOP_MARGIN, capsule_width, capsule_height);
    let clamped_radius = corner_radius
        .min(capsule_width * 0.5)
        .min(capsule_height * 0.5);

    // 搜索栏文本区域：直接输出真实文本起点（放大镜中心在 left+28），彻底解除布局层与渲染层的偏移耦合
    let bar_bottom = (capsule.top + SEARCH_BAR_HEIGHT).min(capsule.bottom);
    let mut text_left = capsule.left + 50.0;
    let prefix_pill_rect = prefix_label.map(|label| {
        let pill_w = (label.chars().count() as f32 * 12.5 + 20.0).max(46.0);
        let pill_h = 24.0;
        let pill_y = capsule.top + (SEARCH_BAR_HEIGHT - pill_h) * 0.5;
        let pill_x = capsule.left + 48.0;
        text_left = pill_x + pill_w + 10.0;
        RectF::from_xywh(pill_x, pill_y, pill_w, pill_h)
    });

    let settings_btn_rect =
        (capsule_width >= 300.0 && bar_bottom - capsule.top >= 36.0).then(|| {
            RectF::from_xywh(
                capsule.right - 44.0,
                capsule.top + (SEARCH_BAR_HEIGHT - 28.0) * 0.5,
                28.0,
                28.0,
            )
        });
    let text_right = settings_btn_rect
        .map(|r| r.left - 10.0)
        .unwrap_or(capsule.right - 24.0);

    let search_text_rect = RectF::new(
        text_left,
        capsule.top,
        text_right.max(text_left + 16.0),
        bar_bottom,
    );

    // 搜索栏下方的轻薄磨砂单轨 + 5 枚模式页签区域（由纯白阻尼滑块标识激活项）
    let mut mode_rail_rect = None;
    let mut mode_pill_rects = Vec::new();
    if capsule_height >= HEADER_TOTAL_HEIGHT - 8.0 && capsule_width >= 380.0 {
        let rail_w = MODE_RAIL_PAD * 2.0
            + MODE_TAB_COUNT as f32 * MODE_PILL_WIDTH
            + (MODE_TAB_COUNT - 1) as f32 * MODE_PILL_GAP;
        let rail_h = MODE_PILL_HEIGHT + MODE_RAIL_PAD * 2.0;
        let rail_x = capsule.left + 18.0;
        let rail_y = capsule.top + SEARCH_BAR_HEIGHT;
        mode_rail_rect = Some(RectF::from_xywh(rail_x, rail_y, rail_w, rail_h));
        mode_pill_rects.reserve(MODE_TAB_COUNT);
        for i in 0..MODE_TAB_COUNT {
            mode_pill_rects.push(RectF::from_xywh(
                rail_x + mode_tab_rel_x(i),
                rail_y + MODE_RAIL_PAD,
                MODE_PILL_WIDTH,
                MODE_PILL_HEIGHT,
            ));
        }
    }

    let clamped_rows = visible_rows.min(MAX_VISIBLE_ROWS);
    let has_list = clamped_rows > 0 && capsule_height > HEADER_TOTAL_HEIGHT + 8.0;
    let divider_y = has_list.then_some(capsule.top + HEADER_TOTAL_HEIGHT);

    let mut row_rects = Vec::with_capacity(if has_list { clamped_rows } else { 0 });
    if has_list {
        let mut cursor_y = capsule.top + HEADER_TOTAL_HEIGHT + LIST_PADDING_Y;
        let sel_h = if selected_has_subtitle {
            LIST_ROW_SELECTED_HEIGHT
        } else {
            LIST_ROW_SELECTED_NO_SUB_HEIGHT
        };
        for idx in 0..clamped_rows {
            let row_h = if selected_vis_idx == Some(idx) {
                sel_h
            } else {
                LIST_ROW_COMPACT_HEIGHT
            };
            row_rects.push(RectF::new(
                capsule.left + 10.0,
                cursor_y,
                capsule.right - 10.0,
                cursor_y + row_h,
            ));
            cursor_y += row_h;
        }
    }

    let submenu_rect = if has_list && show_submenu {
        let top = (capsule.bottom - SUBMENU_HEIGHT).max(capsule.top + HEADER_TOTAL_HEIGHT);
        Some(RectF::new(
            capsule.left + 12.0,
            top,
            capsule.right - 12.0,
            capsule.bottom - 6.0,
        ))
    } else {
        None
    };

    IslandLayout {
        capsule,
        corner_radius: clamped_radius,
        prefix_pill_rect,
        search_text_rect,
        settings_btn_rect,
        mode_rail_rect,
        mode_pill_rects,
        divider_y,
        row_rects,
        submenu_rect,
    }
}

/// 判断逻辑坐标 `(x, y)` 是否命中圆角胶囊内部（精确排除四个圆角外的小三角区域）
pub fn hit_test_capsule(capsule: RectF, corner_radius: f32, x: f32, y: f32) -> bool {
    if !capsule.contains(x, y) {
        return false;
    }

    let r = corner_radius
        .max(0.0)
        .min(capsule.width() * 0.5)
        .min(capsule.height() * 0.5);
    if r <= 0.0 {
        return true;
    }

    let inner_left = capsule.left + r;
    let inner_right = capsule.right - r;
    let inner_top = capsule.top + r;
    let inner_bottom = capsule.bottom - r;

    let dx = if x < inner_left {
        inner_left - x
    } else if x > inner_right {
        x - inner_right
    } else {
        0.0
    };

    let dy = if y < inner_top {
        inner_top - y
    } else if y > inner_bottom {
        y - inner_bottom
    } else {
        0.0
    };

    dx * dx + dy * dy <= r * r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_capsule_should_grow_with_rows_and_clamp_max() {
        let bar_only = compute_target_capsule(0, false);
        assert_eq!(bar_only.width, CAPSULE_EXPANDED_WIDTH);
        assert_eq!(bar_only.height, HEADER_TOTAL_HEIGHT);

        let three_rows = compute_target_capsule(3, false);
        assert!(three_rows.height > bar_only.height);

        let ten_rows = compute_target_capsule(10, false);
        let five_rows = compute_target_capsule(MAX_VISIBLE_ROWS, false);
        assert_eq!(ten_rows.height, five_rows.height);

        let with_sub = compute_target_capsule(3, true);
        assert_eq!(with_sub.height, three_rows.height + SUBMENU_HEIGHT);
    }

    #[test]
    fn frame_layout_should_center_capsule_horizontally() {
        let layout = compute_frame_layout(640.0, 260.0, 22.0, 3, false, None);
        assert_eq!(layout.capsule.left, (WINDOW_LOGICAL_WIDTH - 640.0) * 0.5);
        assert_eq!(layout.capsule.top, CAPSULE_TOP_MARGIN);
        assert_eq!(layout.mode_pill_rects.len(), 5);
        assert_eq!(layout.row_rects.len(), 3);
        assert!(layout.divider_y.is_some());
    }

    #[test]
    fn hit_test_capsule_should_exclude_outer_corner_pixels() {
        let rect = RectF::from_xywh(40.0, 14.0, 640.0, 58.0);
        // 中心点必命中
        assert!(hit_test_capsule(rect, 24.0, 360.0, 43.0));
        // 胶囊正下方空白区必不命中
        assert!(!hit_test_capsule(rect, 24.0, 360.0, 120.0));
        // 矩形左上角最顶点在圆角弧外，不应命中
        assert!(!hit_test_capsule(rect, 24.0, 41.0, 15.0));
    }

    #[test]
    fn prefix_badge_and_search_text_rect_should_never_overlap() {
        let plain = compute_frame_layout(640.0, 92.0, 22.0, 0, false, None);
        assert!(plain.prefix_pill_rect.is_none());
        assert!(plain.search_text_rect.left >= plain.capsule.left + 48.0);
        assert!(plain.mode_rail_rect.is_some());

        for label in ["文件", "文件夹", "剪贴板"] {
            let with_badge = compute_frame_layout(640.0, 92.0, 22.0, 0, false, Some(label));
            let pill = with_badge.prefix_pill_rect.unwrap();
            assert!(
                with_badge.search_text_rect.left >= pill.right + 8.0,
                "label={label}: text_left={} pill_right={}",
                with_badge.search_text_rect.left,
                pill.right
            );
            assert!(with_badge.search_text_rect.width() > 350.0);
        }
    }

    #[test]
    fn variable_row_heights_should_expand_only_selected_row() {
        let target_with_sub = compute_target_capsule_ex(5, false, true);
        let expected_h = HEADER_TOTAL_HEIGHT
            + LIST_PADDING_Y * 2.0
            + 4.0 * LIST_ROW_COMPACT_HEIGHT
            + LIST_ROW_SELECTED_HEIGHT;
        assert_eq!(target_with_sub.height, expected_h);

        let target_no_sub = compute_target_capsule_ex(5, false, false);
        assert_eq!(
            target_no_sub.height,
            expected_h - (LIST_ROW_SELECTED_HEIGHT - LIST_ROW_SELECTED_NO_SUB_HEIGHT)
        );

        let layout = compute_frame_layout_ex(
            640.0,
            target_with_sub.height,
            20.0,
            5,
            false,
            None,
            Some(2),
            true,
        );
        assert_eq!(layout.row_rects.len(), 5);
        for (i, r) in layout.row_rects.iter().enumerate() {
            if i == 2 {
                assert_eq!(r.height(), LIST_ROW_SELECTED_HEIGHT);
            } else {
                assert_eq!(r.height(), LIST_ROW_COMPACT_HEIGHT);
            }
            if i > 0 {
                assert_eq!(r.top, layout.row_rects[i - 1].bottom);
            }
        }

        let hl = compute_highlight_ranges_utf16("年度报告_2026.pdf", "报告");
        assert_eq!(hl, vec![(2, 2)]);
    }
}
