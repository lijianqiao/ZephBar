//! 灵动岛状态机与真实搜索交互流转
//!
//! 实现流程：
//! 1. 管理灵动岛 `Hidden / ExpandedBar / ExpandedList / SubMenu / InlinePreview / Settings` 状态与阻尼弹簧同步；
//! 2. 识别前缀指令（`f `、`dir `、`n `、`tr `、`fy `、`cc `）切换左侧轻胶囊模式，空输入按 `Backspace` 自动退出前缀；
//! 3. 支持 `Ctrl + Shift + V` 独立直达剪贴板流、高危脚本二次确认拦截、多行结果内嵌预览与原生设置中心导航；
//! 4. 维护搜索请求自增版本号 `generation: u64`，丢弃慢到来的过期异步结果并驱动所有外部 `UiEffect`。

use crate::core::router::{
    ItemAction, MODE_BAR_TABS, SearchItem, SearchMode, SubActionItem, SubActionKind, parse_prefix,
};
use crate::ui::input::TextInputState;
use crate::ui::layout::{
    CAPSULE_EXPANDED_WIDTH, CORNER_RADIUS_BAR, HEADER_TOTAL_HEIGHT, MAX_VISIBLE_ROWS,
    compute_target_capsule_ex, compute_target_preview, compute_target_settings, mode_tab_rel_x,
    selected_row_target_yh,
};
use crate::ui::settings::{SettingsAction, SettingsSnapshot, SettingsState};
use crate::ui::spring::IslandSprings;

/// 灵动岛主窗口交互状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IslandMode {
    Hidden,
    ExpandedBar,
    ExpandedList,
    SubMenu,
    InlinePreview,
    Settings,
}

/// 高危脚本二次确认挂起状态
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingScriptConfirm {
    pub query_prefix: String,
    pub item_id: String,
    pub title: String,
    pub action: ItemAction,
}

/// 状态机输出给外层窗口与后台工作线程的纯指令
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiEffect {
    None,
    Redraw,
    /// 输入变化：需立即重绘输入框并向 Search Worker 投递带版本号的异步检索
    DispatchSearch {
        generation: u64,
        mode: SearchMode,
        query: String,
    },
    HideWindow,
    /// 执行具体项目动作（含来源查询词供记录 Frecency）
    ExecuteItem {
        query_prefix: String,
        item_id: String,
        action: ItemAction,
    },
    /// 执行二级动作
    ExecuteSubAction {
        query_prefix: String,
        item_id: String,
        primary_action: ItemAction,
        sub_action: SubActionKind,
    },
    /// 执行原生设置中心条目动作
    ExecuteSettings(SettingsAction),
}

/// 灵动岛核心状态容器
#[derive(Debug)]
pub struct IslandState {
    pub mode: IslandMode,
    pub search_mode: SearchMode,
    pub input: TextInputState,
    pub springs: IslandSprings,
    pub results: Vec<SearchItem>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub selected_action: usize,
    pub generation: u64,
    /// 高危脚本二次确认卡片
    pub pending_confirm: Option<PendingScriptConfirm>,
    /// 内嵌多行文本预览标题与正文
    pub preview_title: String,
    pub preview_body: String,
    /// 内嵌预览按 Enter 时覆盖复制的纯文本（例如截图翻译展示对照，但回车只复制干净译文）
    pub preview_copy_override: Option<String>,
    /// 原生设置中心列表状态
    pub settings: SettingsState,
    /// 从已展开的搜索界面切入配置中心时记录返回路径，Esc / 返回箭头优先退回搜索框
    pub settings_return_to_search: bool,
    /// 是否启用全屏免打扰模式（默认开启）
    pub dnd_enabled: bool,
    /// 当前是否正处于全屏游戏/视频免打扰暂停状态
    pub fullscreen_suppressed: bool,
    /// 全局空态动态语义占位符轮播索引
    pub placeholder_index: usize,
    /// 当前鼠标悬停的可视行下标（仅列表/设置模式生效）
    pub hovered_vis_row: Option<usize>,
    /// 用户长按 Ctrl/Alt 超过 300ms 激活渐进式键帽提示
    pub modifier_keycaps_active: bool,
    /// 是否正在等待 300ms 修饰键定时触发（防重复键盘自动连发重置计时器）
    pub keycap_hold_pending: bool,
}

impl Default for IslandState {
    fn default() -> Self {
        Self::new()
    }
}

impl IslandState {
    pub fn new() -> Self {
        Self {
            mode: IslandMode::Hidden,
            search_mode: SearchMode::Global,
            input: TextInputState::new(),
            springs: IslandSprings::new_collapsed(),
            results: Vec::new(),
            selected_index: 0,
            scroll_offset: 0,
            selected_action: 0,
            generation: 0,
            pending_confirm: None,
            preview_title: String::new(),
            preview_body: String::new(),
            preview_copy_override: None,
            settings: SettingsState::default(),
            settings_return_to_search: false,
            dnd_enabled: true,
            fullscreen_suppressed: false,
            placeholder_index: 0,
            hovered_vis_row: None,
            modifier_keycaps_active: false,
            keycap_hold_pending: false,
        }
    }

    /// 渐进式键帽是否应处于可见态（长按 Ctrl/Alt 满 300ms 或鼠标悬停某行）
    pub fn should_show_keycaps(&self) -> bool {
        self.modifier_keycaps_active || self.hovered_vis_row.is_some()
    }

    /// 当前可视窗口内选中行的相对下标以及该行是否有次级元数据可展开
    pub fn selected_vis_row_info(&self) -> (Option<usize>, bool) {
        if self.results.is_empty() {
            return (None, false);
        }
        let vis_idx = self.selected_index.saturating_sub(self.scroll_offset);
        let has_sub = self
            .results
            .get(self.selected_index)
            .is_some_and(SearchItem::has_expandable_subtitle);
        (Some(vis_idx.min(MAX_VISIBLE_ROWS - 1)), has_sub)
    }

    /// 更新鼠标悬停可视行；仅在悬停行变化时更新键帽透明度目标并返回 true
    pub fn set_hovered_row(&mut self, row: Option<usize>) -> bool {
        if self.hovered_vis_row == row {
            return false;
        }
        self.hovered_vis_row = row;
        self.sync_keycap_spring();
        true
    }

    /// 长按 Ctrl/Alt 满 300ms 触发键帽淡入
    pub fn on_modifier_hold_elapsed(&mut self) -> bool {
        self.keycap_hold_pending = false;
        if !self.is_visible() || self.modifier_keycaps_active {
            return false;
        }
        self.modifier_keycaps_active = true;
        self.sync_keycap_spring();
        true
    }

    /// 松开 Ctrl/Alt 或组合键消费后立即收回修饰键键帽
    pub fn on_modifier_released(&mut self) -> bool {
        let was_active = self.modifier_keycaps_active;
        self.keycap_hold_pending = false;
        self.modifier_keycaps_active = false;
        if was_active {
            self.sync_keycap_spring();
        }
        was_active
    }

    fn sync_keycap_spring(&mut self) {
        let target = if self.should_show_keycaps() { 1.0 } else { 0.0 };
        self.springs.keycap_opacity.set_target(target);
    }

    fn sync_selection_spring(&mut self, snap: bool) {
        if let (Some(vis_idx), has_sub) = self.selected_vis_row_info() {
            let (y, h) = selected_row_target_yh(vis_idx, has_sub);
            if snap {
                self.springs.snap_selection(y, h);
            } else {
                self.springs.sel_y.set_target(y);
                self.springs.sel_h.set_target(h);
            }
        }
    }

    /// 是否处于适合温和轮播空态占位符的可见空闲状态
    pub fn should_cycle_placeholder(&self) -> bool {
        self.is_visible()
            && matches!(
                self.mode,
                IslandMode::ExpandedBar | IslandMode::ExpandedList
            )
            && self.search_mode == SearchMode::Global
            && self.input.text().is_empty()
            && !self.input.has_composition()
    }

    /// 推进全局空态占位符轮播索引，返回是否发生可见更新
    pub fn advance_placeholder(&mut self) -> bool {
        if !self.should_cycle_placeholder() {
            return false;
        }
        self.placeholder_index = self.placeholder_index.wrapping_add(1);
        true
    }

    fn sync_mode_slider_target(&mut self) {
        if let Some(idx) = self.search_mode.mode_bar_index() {
            self.springs.mode_slider_x.set_target(mode_tab_rel_x(idx));
        }
    }

    pub fn is_visible(&self) -> bool {
        self.mode != IslandMode::Hidden
    }

    pub fn prefix_label(&self) -> Option<&'static str> {
        self.search_mode.inline_badge_label()
    }

    pub fn active_sub_actions(&self) -> &[SubActionItem] {
        self.results
            .get(self.selected_index)
            .map(|r| r.sub_actions.as_slice())
            .unwrap_or(&[])
    }

    /// 返回当前可见滑动窗口 `(起始绝对下标, 可见候选切片)`（单屏最多 `MAX_VISIBLE_ROWS` 条）
    pub fn visible_results_window(&self) -> (usize, &[SearchItem]) {
        if self.results.is_empty() {
            return (0, &[]);
        }
        let start = self.scroll_offset.min(self.results.len() - 1);
        let end = (start + MAX_VISIBLE_ROWS).min(self.results.len());
        (start, &self.results[start..end])
    }

    fn sync_result_scroll(&mut self) {
        if self.results.is_empty() {
            self.scroll_offset = 0;
            return;
        }
        let max_offset = self.results.len().saturating_sub(MAX_VISIBLE_ROWS);
        if self.selected_index < self.scroll_offset {
            self.scroll_offset = self.selected_index;
        } else if self.selected_index >= self.scroll_offset + MAX_VISIBLE_ROWS {
            self.scroll_offset = self.selected_index + 1 - MAX_VISIBLE_ROWS;
        }
        self.scroll_offset = self.scroll_offset.min(max_offset);
    }

    /// 热键呼出：重置搜索框与前缀，并设定从顶部紧凑灵动岛弹性张开的起点
    pub fn open(&mut self) {
        self.input.clear();
        self.search_mode = SearchMode::Global;
        self.results.clear();
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.selected_action = 0;
        self.pending_confirm = None;
        self.preview_title.clear();
        self.preview_body.clear();
        self.settings.recording_hotkey = None;
        self.settings_return_to_search = false;
        self.generation = self.generation.wrapping_add(1);
        self.placeholder_index = 0;
        self.hovered_vis_row = None;
        self.modifier_keycaps_active = false;
        self.keycap_hold_pending = false;
        self.mode = IslandMode::ExpandedBar;
        self.springs.snap_all(200.0, 34.0, 17.0, 0.0);
        self.springs.snap_mode_slider(mode_tab_rel_x(0));
        self.springs.set_targets(
            CAPSULE_EXPANDED_WIDTH,
            HEADER_TOTAL_HEIGHT,
            CORNER_RADIUS_BAR,
            1.0,
        );
    }

    /// 切换顶部模式选择胶囊（保留当前输入文本并立即以新模式重搜）
    pub fn set_search_mode(&mut self, next_mode: SearchMode) -> UiEffect {
        if self.mode == IslandMode::Hidden || self.mode == IslandMode::Settings {
            return UiEffect::None;
        }
        self.pending_confirm = None;
        if self.mode == IslandMode::InlinePreview || self.mode == IslandMode::SubMenu {
            self.mode = IslandMode::ExpandedBar;
        }
        self.search_mode = next_mode;
        self.sync_mode_slider_target();
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.selected_action = 0;
        self.on_query_changed()
    }

    /// 按偏移量循环切换 5 枚主模式胶囊（搜索 ↔ 计算 ↔ 翻译 ↔ 指令 ↔ 速记）
    pub fn cycle_mode_bar(&mut self, delta: isize) -> UiEffect {
        let len = MODE_BAR_TABS.len() as isize;
        let cur = self.search_mode.mode_bar_index().unwrap_or(0) as isize;
        let next_idx = ((cur + delta) % len + len) % len;
        let target_mode = MODE_BAR_TABS[next_idx as usize].0;
        self.set_search_mode(target_mode)
    }

    /// 独立剪贴板热键（Ctrl + Shift + V）直达剪贴板流模式
    pub fn open_clipboard_mode(&mut self) -> UiEffect {
        self.open();
        self.search_mode = SearchMode::Clipboard;
        UiEffect::DispatchSearch {
            generation: self.generation,
            mode: SearchMode::Clipboard,
            query: String::new(),
        }
    }

    /// 展开原生设置中心面板（保留来源标志：若从搜索条齿轮进入，则平滑形变并支持返回搜索框）
    pub fn open_settings(&mut self, snap: &SettingsSnapshot) {
        let from_visible_search = matches!(
            self.mode,
            IslandMode::ExpandedBar
                | IslandMode::ExpandedList
                | IslandMode::SubMenu
                | IslandMode::InlinePreview
        );
        self.settings_return_to_search = from_visible_search;
        self.input.clear();
        self.search_mode = SearchMode::Global;
        self.results.clear();
        self.pending_confirm = None;
        self.settings.recording_hotkey = None;
        self.generation = self.generation.wrapping_add(1);
        self.settings.rebuild(snap);
        self.mode = IslandMode::Settings;
        if !from_visible_search {
            self.springs.snap_all(200.0, 34.0, 17.0, 0.0);
        }
        self.sync_spring_targets();
    }

    /// 从配置中心平滑退回主搜索输入框（可选预填斜杠指令）
    pub fn exit_settings_to_search(&mut self, prefill: Option<&str>) -> UiEffect {
        self.settings.recording_hotkey = None;
        self.settings_return_to_search = false;
        self.input.clear();
        self.search_mode = SearchMode::Global;
        self.results.clear();
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.selected_action = 0;
        self.pending_confirm = None;
        self.mode = IslandMode::ExpandedBar;
        self.springs.snap_mode_slider(mode_tab_rel_x(0));
        if let Some(text) = prefill {
            self.input.insert_str(text);
        }
        self.sync_spring_targets();
        self.on_query_changed()
    }

    /// 进入内嵌多行输出预览面板（脚本输出 / 长句翻译 / 剪贴板全文）
    pub fn show_inline_preview(&mut self, title: String, body: String) {
        self.show_inline_preview_with_copy(title, body, None);
    }

    /// 进入内嵌预览并指定回车复制文本（为 None 时默认复制预览正文）
    pub fn show_inline_preview_with_copy(
        &mut self,
        title: String,
        body: String,
        copy_override: Option<String>,
    ) {
        self.pending_confirm = None;
        self.preview_title = title;
        self.preview_body = body;
        self.preview_copy_override = copy_override;
        self.mode = IslandMode::InlinePreview;
        self.sync_spring_targets();
    }

    /// 隐藏主窗口并归位内部状态
    pub fn hide(&mut self) {
        self.mode = IslandMode::Hidden;
        self.search_mode = SearchMode::Global;
        self.input.clear();
        self.results.clear();
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.selected_action = 0;
        self.pending_confirm = None;
        self.preview_title.clear();
        self.preview_body.clear();
        self.settings.recording_hotkey = None;
        self.settings_return_to_search = false;
        self.generation = self.generation.wrapping_add(1);
        self.hovered_vis_row = None;
        self.modifier_keycaps_active = false;
        self.keycap_hold_pending = false;
        self.springs.snap_all(180.0, 34.0, 17.0, 0.0);
    }

    /// 输入文本变更：自动探测前缀胶囊、推进 generation 并发起异步检索
    pub fn on_query_changed(&mut self) -> UiEffect {
        if self.mode == IslandMode::Hidden || self.mode == IslandMode::Settings {
            return UiEffect::None;
        }
        self.pending_confirm = None;
        if self.mode == IslandMode::InlinePreview {
            self.mode = IslandMode::ExpandedBar;
        }

        if self.search_mode == SearchMode::Global
            && let Some((new_mode, rest)) = parse_prefix(self.input.text())
        {
            let rest_owned = rest.to_string();
            self.search_mode = new_mode;
            self.sync_mode_slider_target();
            self.input.clear();
            self.input.insert_str(&rest_owned);
        }

        self.generation = self.generation.wrapping_add(1);
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.selected_action = 0;

        UiEffect::DispatchSearch {
            generation: self.generation,
            mode: self.search_mode,
            query: self.input.text().to_string(),
        }
    }

    /// 空文本状态下按 Backspace 拆除左侧前缀胶囊退回全局模式
    pub fn on_backspace(&mut self) -> UiEffect {
        if self.mode == IslandMode::Settings || self.input.has_composition() {
            return UiEffect::None;
        }
        self.pending_confirm = None;
        if self.input.text().is_empty() && self.search_mode != SearchMode::Global {
            self.search_mode = SearchMode::Global;
            self.sync_mode_slider_target();
            return self.on_query_changed();
        }
        if self.input.backspace() {
            self.on_query_changed()
        } else {
            UiEffect::None
        }
    }

    /// 接收 Search Worker 回传的异步搜索结果（自动丢弃过期 generation）
    pub fn apply_search_results(&mut self, generation: u64, items: Vec<SearchItem>) -> bool {
        if generation != self.generation
            || matches!(
                self.mode,
                IslandMode::Hidden | IslandMode::Settings | IslandMode::InlinePreview
            )
        {
            return false;
        }
        let was_bar = self.mode == IslandMode::ExpandedBar;
        self.results = items;
        self.hovered_vis_row = None;
        if self.results.is_empty() {
            self.selected_index = 0;
            self.scroll_offset = 0;
            self.mode = IslandMode::ExpandedBar;
        } else {
            self.selected_index = self.selected_index.min(self.results.len() - 1);
            self.sync_result_scroll();
            if self.mode == IslandMode::ExpandedBar
                || (self.mode == IslandMode::SubMenu && self.active_sub_actions().is_empty())
            {
                self.mode = IslandMode::ExpandedList;
            }
        }
        self.selected_action = 0;
        self.sync_selection_spring(was_bar);
        self.sync_spring_targets();
        true
    }

    pub fn on_key_up(&mut self) -> UiEffect {
        self.pending_confirm = None;
        match self.mode {
            IslandMode::Settings => {
                self.settings.move_up();
                UiEffect::Redraw
            }
            IslandMode::ExpandedList if !self.results.is_empty() => {
                self.selected_index = if self.selected_index == 0 {
                    self.results.len() - 1
                } else {
                    self.selected_index - 1
                };
                self.sync_result_scroll();
                self.sync_selection_spring(false);
                self.sync_spring_targets();
                UiEffect::Redraw
            }
            IslandMode::SubMenu if !self.active_sub_actions().is_empty() => {
                let len = self.active_sub_actions().len();
                self.selected_action = if self.selected_action == 0 {
                    len - 1
                } else {
                    self.selected_action - 1
                };
                UiEffect::Redraw
            }
            _ => UiEffect::None,
        }
    }

    pub fn on_key_down(&mut self) -> UiEffect {
        self.pending_confirm = None;
        match self.mode {
            IslandMode::Settings => {
                self.settings.move_down();
                UiEffect::Redraw
            }
            IslandMode::ExpandedList if !self.results.is_empty() => {
                self.selected_index = (self.selected_index + 1) % self.results.len();
                self.sync_result_scroll();
                self.sync_selection_spring(false);
                self.sync_spring_targets();
                UiEffect::Redraw
            }
            IslandMode::SubMenu if !self.active_sub_actions().is_empty() => {
                let len = self.active_sub_actions().len();
                self.selected_action = (self.selected_action + 1) % len;
                UiEffect::Redraw
            }
            _ => UiEffect::None,
        }
    }

    /// PageUp / PageDown 快速翻页（每次按可见行数跳转，不回绕越界）
    pub fn on_key_page(&mut self, page_down: bool) -> UiEffect {
        self.pending_confirm = None;
        match self.mode {
            IslandMode::Settings if !self.settings.rows.is_empty() => {
                let step = if page_down {
                    crate::ui::settings::SETTINGS_VISIBLE_ROWS as isize
                } else {
                    -(crate::ui::settings::SETTINGS_VISIBLE_ROWS as isize)
                };
                if self.settings.scroll_by(step) {
                    UiEffect::Redraw
                } else {
                    UiEffect::None
                }
            }
            IslandMode::ExpandedList if !self.results.is_empty() => {
                let prev_sel = self.selected_index;
                let prev_off = self.scroll_offset;
                if page_down {
                    self.selected_index =
                        (self.selected_index + MAX_VISIBLE_ROWS).min(self.results.len() - 1);
                } else {
                    self.selected_index = self.selected_index.saturating_sub(MAX_VISIBLE_ROWS);
                }
                self.sync_result_scroll();
                if self.selected_index != prev_sel || self.scroll_offset != prev_off {
                    self.sync_selection_spring(false);
                    self.sync_spring_targets();
                    UiEffect::Redraw
                } else {
                    UiEffect::None
                }
            }
            _ => UiEffect::None,
        }
    }

    /// 鼠标滚轮事件（`wheel_delta > 0` 向上滚，`< 0` 向下滚；首格即平滑滚动可视窗口）
    pub fn on_mouse_wheel(&mut self, wheel_delta: i16) -> UiEffect {
        if wheel_delta == 0 {
            return UiEffect::None;
        }
        self.pending_confirm = None;
        let steps = (wheel_delta.unsigned_abs() / 120).max(1) as usize;
        let scroll_down = wheel_delta < 0;

        match self.mode {
            IslandMode::Settings => {
                let delta = if scroll_down {
                    steps as isize
                } else {
                    -(steps as isize)
                };
                if self.settings.scroll_by(delta) {
                    UiEffect::Redraw
                } else {
                    UiEffect::None
                }
            }
            IslandMode::ExpandedList if !self.results.is_empty() => {
                let prev_sel = self.selected_index;
                let prev_off = self.scroll_offset;
                let max_offset = self.results.len().saturating_sub(MAX_VISIBLE_ROWS);

                if scroll_down {
                    if self.scroll_offset < max_offset {
                        self.scroll_offset = (self.scroll_offset + steps).min(max_offset);
                        if self.selected_index < self.scroll_offset {
                            self.selected_index = self.scroll_offset;
                        }
                    } else {
                        self.selected_index =
                            (self.selected_index + steps).min(self.results.len() - 1);
                    }
                } else if self.scroll_offset > 0 {
                    self.scroll_offset = self.scroll_offset.saturating_sub(steps);
                    let max_vis_idx =
                        (self.scroll_offset + MAX_VISIBLE_ROWS - 1).min(self.results.len() - 1);
                    if self.selected_index > max_vis_idx {
                        self.selected_index = max_vis_idx;
                    }
                } else {
                    self.selected_index = self.selected_index.saturating_sub(steps);
                }

                if self.selected_index != prev_sel || self.scroll_offset != prev_off {
                    self.sync_selection_spring(false);
                    self.sync_spring_targets();
                    UiEffect::Redraw
                } else {
                    UiEffect::None
                }
            }
            _ => UiEffect::None,
        }
    }

    pub fn on_key_tab(&mut self) -> UiEffect {
        self.pending_confirm = None;
        match self.mode {
            IslandMode::ExpandedList if self.input.text().trim_start().starts_with('/') => {
                if let Some(item) = self.results.get(self.selected_index).cloned() {
                    if let ItemAction::PrefillInput(prefill) = item.action {
                        return self.apply_prefill(&prefill);
                    }
                    if let Some(prefill) = item.sub_actions.iter().find_map(|s| {
                        if let SubActionKind::PrefillInput(p) = &s.action {
                            Some(p.clone())
                        } else {
                            None
                        }
                    }) {
                        return self.apply_prefill(&prefill);
                    }
                }
                if !self.active_sub_actions().is_empty() {
                    self.selected_action = 0;
                    self.mode = IslandMode::SubMenu;
                    self.sync_spring_targets();
                    return UiEffect::Redraw;
                }
                UiEffect::None
            }
            IslandMode::ExpandedList
                if !self.input.text().is_empty() && !self.active_sub_actions().is_empty() =>
            {
                self.selected_action = 0;
                self.mode = IslandMode::SubMenu;
                self.sync_spring_targets();
                UiEffect::Redraw
            }
            IslandMode::SubMenu if !self.active_sub_actions().is_empty() => {
                let len = self.active_sub_actions().len();
                self.selected_action = (self.selected_action + 1) % len;
                UiEffect::Redraw
            }
            IslandMode::ExpandedBar | IslandMode::ExpandedList => self.cycle_mode_bar(1),
            _ => UiEffect::None,
        }
    }

    fn apply_prefill(&mut self, text: &str) -> UiEffect {
        self.mode = IslandMode::ExpandedBar;
        self.search_mode = SearchMode::Global;
        self.sync_mode_slider_target();
        self.input.clear();
        self.input.insert_str(text);
        self.on_query_changed()
    }

    pub fn on_key_enter(&mut self) -> UiEffect {
        if let Some(mut pending) = self.pending_confirm.take() {
            match &mut pending.action {
                ItemAction::RunScript { confirm, .. }
                | ItemAction::SystemCommand { confirm, .. }
                | ItemAction::KillProcess { confirm, .. } => {
                    *confirm = false;
                }
                _ => {}
            }
            let stay_open_for_inline = matches!(
                pending.action,
                ItemAction::RunScript {
                    mode: crate::core::scripts::ScriptMode::Inline,
                    ..
                }
            );
            if !stay_open_for_inline {
                self.hide();
            }
            return UiEffect::ExecuteItem {
                query_prefix: pending.query_prefix,
                item_id: pending.item_id,
                action: pending.action,
            };
        }

        let query_prefix = self.input.text().trim().to_string();
        match self.mode {
            IslandMode::Settings => self
                .settings
                .selected_action()
                .map(UiEffect::ExecuteSettings)
                .unwrap_or(UiEffect::None),
            IslandMode::InlinePreview => {
                let text = self
                    .preview_copy_override
                    .clone()
                    .unwrap_or_else(|| self.preview_body.clone());
                if text.is_empty() {
                    return UiEffect::None;
                }
                self.hide();
                UiEffect::ExecuteItem {
                    query_prefix: String::new(),
                    item_id: "preview:copy".to_string(),
                    action: ItemAction::CopyText(text),
                }
            }
            IslandMode::ExpandedList => {
                let Some(item) = self.results.get(self.selected_index).cloned() else {
                    return UiEffect::None;
                };
                match &item.action {
                    ItemAction::SwitchMode { mode, query } => {
                        let next_mode = *mode;
                        let next_query = query.clone();
                        self.mode = IslandMode::ExpandedBar;
                        self.search_mode = next_mode;
                        self.sync_mode_slider_target();
                        self.input.clear();
                        if !next_query.is_empty() {
                            self.input.insert_str(&next_query);
                        }
                        self.selected_index = 0;
                        self.scroll_offset = 0;
                        return self.on_query_changed();
                    }
                    ItemAction::PrefillInput(text) => {
                        let next = text.clone();
                        return self.apply_prefill(&next);
                    }
                    ItemAction::RunScript {
                        title,
                        confirm: true,
                        ..
                    }
                    | ItemAction::SystemCommand {
                        title,
                        confirm: true,
                        ..
                    } => {
                        self.pending_confirm = Some(PendingScriptConfirm {
                            query_prefix,
                            item_id: item.id,
                            title: title.clone(),
                            action: item.action,
                        });
                        return UiEffect::Redraw;
                    }
                    ItemAction::KillProcess {
                        pid,
                        name,
                        confirm: true,
                    } => {
                        self.pending_confirm = Some(PendingScriptConfirm {
                            query_prefix,
                            item_id: item.id,
                            title: format!("结束进程 {name} (PID {pid})"),
                            action: item.action,
                        });
                        return UiEffect::Redraw;
                    }
                    ItemAction::RunScript {
                        mode: crate::core::scripts::ScriptMode::Inline,
                        ..
                    }
                    | ItemAction::TriggerOnlineTranslate { .. }
                    | ItemAction::OcrClipboardImage { .. }
                    | ItemAction::OpenSettings => {
                        return UiEffect::ExecuteItem {
                            query_prefix,
                            item_id: item.id,
                            action: item.action,
                        };
                    }
                    _ => {}
                }
                self.hide();
                UiEffect::ExecuteItem {
                    query_prefix,
                    item_id: item.id,
                    action: item.action,
                }
            }
            IslandMode::SubMenu => {
                let Some(item) = self.results.get(self.selected_index).cloned() else {
                    return UiEffect::None;
                };
                let Some(sub) = item.sub_actions.get(self.selected_action).cloned() else {
                    return UiEffect::None;
                };
                if let SubActionKind::ShowPreview { title, text } = sub.action {
                    self.show_inline_preview(title, text);
                    return UiEffect::Redraw;
                }
                if let SubActionKind::PrefillInput(text) = sub.action {
                    return self.apply_prefill(&text);
                }
                let refresh_only = matches!(
                    sub.action,
                    SubActionKind::TogglePinClipboard(_)
                        | SubActionKind::DeleteClipboard(_)
                        | SubActionKind::ClearUnpinnedClipboard
                        | SubActionKind::DeleteCustomCommand(_)
                );
                if !refresh_only {
                    self.hide();
                } else {
                    self.mode = IslandMode::ExpandedList;
                    self.sync_spring_targets();
                }
                UiEffect::ExecuteSubAction {
                    query_prefix,
                    item_id: item.id,
                    primary_action: item.action,
                    sub_action: sub.action,
                }
            }
            IslandMode::ExpandedBar => {
                if self.search_mode == SearchMode::QuickNote && !query_prefix.is_empty() {
                    self.hide();
                    return UiEffect::ExecuteItem {
                        query_prefix: "n".to_string(),
                        item_id: "quick_note".to_string(),
                        action: ItemAction::AppendNote(query_prefix),
                    };
                }
                UiEffect::None
            }
            IslandMode::Hidden => UiEffect::None,
        }
    }

    /// Esc 分级返回：IME 预编辑 → 高危确认取消 → InlinePreview / SubMenu → ExpandedList / Settings → Hidden
    pub fn on_key_escape(&mut self) -> UiEffect {
        if self.input.has_composition() {
            self.input.cancel_composition();
            return UiEffect::Redraw;
        }
        if self.pending_confirm.take().is_some() {
            return UiEffect::Redraw;
        }
        match self.mode {
            IslandMode::InlinePreview => {
                if self.results.is_empty() {
                    self.hide();
                    UiEffect::HideWindow
                } else {
                    self.mode = IslandMode::ExpandedList;
                    self.sync_spring_targets();
                    UiEffect::Redraw
                }
            }
            IslandMode::SubMenu => {
                self.mode = IslandMode::ExpandedList;
                self.sync_spring_targets();
                UiEffect::Redraw
            }
            IslandMode::Settings => {
                if self.settings_return_to_search {
                    self.exit_settings_to_search(None)
                } else {
                    self.hide();
                    UiEffect::HideWindow
                }
            }
            IslandMode::ExpandedList | IslandMode::ExpandedBar => {
                self.hide();
                UiEffect::HideWindow
            }
            IslandMode::Hidden => UiEffect::None,
        }
    }

    fn sync_spring_targets(&mut self) {
        let (_, sel_has_sub) = self.selected_vis_row_info();
        let target = match self.mode {
            IslandMode::Hidden => {
                self.springs.set_targets(180.0, 34.0, 17.0, 0.0);
                return;
            }
            IslandMode::ExpandedBar => compute_target_capsule_ex(0, false, false),
            IslandMode::ExpandedList => {
                compute_target_capsule_ex(self.results.len(), false, sel_has_sub)
            }
            IslandMode::SubMenu => compute_target_capsule_ex(self.results.len(), true, sel_has_sub),
            IslandMode::InlinePreview => compute_target_preview(),
            IslandMode::Settings => compute_target_settings(),
        };
        self.springs
            .set_targets(target.width, target.height, target.corner_radius, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::scripts::ScriptMode;
    use std::path::PathBuf;

    fn sample_item() -> SearchItem {
        SearchItem {
            id: "app:calc".into(),
            title: "计算器".into(),
            subtitle: r"C:\Windows\System32\calc.exe".into(),
            tag: "应用".into(),
            score: 800,
            color_rgba: None,
            pinned: false,
            action: ItemAction::OpenFile(PathBuf::from(r"C:\Windows\System32\calc.exe")),
            sub_actions: vec![
                SubActionItem {
                    label: "打开".into(),
                    action: SubActionKind::OpenDefault,
                },
                SubActionItem {
                    label: "复制路径".into(),
                    action: SubActionKind::CopyPath(r"C:\Windows\System32\calc.exe".into()),
                },
            ],
        }
    }

    #[test]
    fn prefix_capsule_and_stale_generation_filtering_should_work() {
        let mut state = IslandState::new();
        state.open();
        state.input.insert_str("f 报告");

        let effect = state.on_query_changed();
        assert_eq!(state.search_mode, SearchMode::Files);
        assert_eq!(state.input.text(), "报告");
        assert!(matches!(
            effect,
            UiEffect::DispatchSearch {
                mode: SearchMode::Files,
                ..
            }
        ));

        let stale_gen = state.generation.wrapping_sub(1);
        assert!(!state.apply_search_results(stale_gen, vec![sample_item()]));

        assert!(state.apply_search_results(state.generation, vec![sample_item()]));
        assert_eq!(state.mode, IslandMode::ExpandedList);

        assert_eq!(state.on_key_tab(), UiEffect::Redraw);
        assert_eq!(state.mode, IslandMode::SubMenu);
        assert_eq!(state.on_key_escape(), UiEffect::Redraw);
        assert_eq!(state.mode, IslandMode::ExpandedList);
        assert_eq!(state.on_key_escape(), UiEffect::HideWindow);
        assert_eq!(state.mode, IslandMode::Hidden);
    }

    #[test]
    fn backspace_on_empty_query_should_clear_prefix_pill() {
        let mut state = IslandState::new();
        state.open();
        state.input.insert_str("n ");
        let _ = state.on_query_changed();
        assert_eq!(state.search_mode, SearchMode::QuickNote);
        assert_eq!(state.input.text(), "");

        let _ = state.on_backspace();
        assert_eq!(state.search_mode, SearchMode::Global);
    }

    #[test]
    fn inline_preview_and_high_risk_script_confirm_should_work() {
        let mut state = IslandState::new();
        assert!(matches!(
            state.open_clipboard_mode(),
            UiEffect::DispatchSearch {
                mode: SearchMode::Clipboard,
                ..
            }
        ));

        let danger_script = SearchItem {
            id: "script:clean".into(),
            title: "清理缓存".into(),
            subtitle: "高危".into(),
            tag: "脚本".into(),
            score: 900,
            color_rgba: None,
            pinned: false,
            action: ItemAction::RunScript {
                path: PathBuf::from(r"C:\clean.ps1"),
                title: "清理缓存".into(),
                ext: "ps1".into(),
                mode: ScriptMode::Inline,
                accepts_args: false,
                user_args: None,
                confirm: true,
            },
            sub_actions: Vec::new(),
        };
        assert!(state.apply_search_results(state.generation, vec![danger_script]));

        assert_eq!(state.on_key_enter(), UiEffect::Redraw);
        assert!(state.pending_confirm.is_some());

        assert_eq!(state.on_key_escape(), UiEffect::Redraw);
        assert!(state.pending_confirm.is_none());

        assert_eq!(state.on_key_enter(), UiEffect::Redraw);
        assert!(matches!(state.on_key_enter(), UiEffect::ExecuteItem { .. }));

        state.show_inline_preview("脚本输出".into(), "line1\nline2".into());
        assert_eq!(state.mode, IslandMode::InlinePreview);
        assert_eq!(state.on_key_escape(), UiEffect::Redraw);
        assert_eq!(state.mode, IslandMode::ExpandedList);

        state.show_inline_preview("脚本输出".into(), "line1\nline2".into());
        match state.on_key_enter() {
            UiEffect::ExecuteItem {
                action: ItemAction::CopyText(s),
                ..
            } => assert_eq!(s, "line1\nline2"),
            other => panic!("expected CopyText, got {other:?}"),
        }
    }

    #[test]
    fn mode_bar_switching_should_preserve_input_and_cycle_cleanly() {
        let mut state = IslandState::new();
        state.open();
        assert_eq!(state.search_mode, SearchMode::Global);

        // 空输入按 Tab 依次切换：搜索 -> 计算 -> 翻译 -> 指令 -> 速记 -> 搜索
        let _ = state.on_key_tab();
        assert_eq!(state.search_mode, SearchMode::Calc);
        let _ = state.on_key_tab();
        assert_eq!(state.search_mode, SearchMode::Translate);
        let _ = state.on_key_tab();
        assert_eq!(state.search_mode, SearchMode::Commands);
        let _ = state.on_key_tab();
        assert_eq!(state.search_mode, SearchMode::QuickNote);
        let _ = state.on_key_tab();
        assert_eq!(state.search_mode, SearchMode::Global);

        // 带文本点击切换模式时应保留文本并用新模式重搜
        state.input.insert_str("concurrency");
        let effect = state.set_search_mode(SearchMode::Translate);
        assert_eq!(state.search_mode, SearchMode::Translate);
        assert_eq!(state.input.text(), "concurrency");
        assert!(matches!(
            effect,
            UiEffect::DispatchSearch {
                mode: SearchMode::Translate,
                ..
            }
        ));
    }

    #[test]
    fn result_list_should_scroll_with_arrow_keys_and_mouse_wheel() {
        let mut state = IslandState::new();
        state.open();
        let items: Vec<SearchItem> = (0..12)
            .map(|i| {
                let mut item = sample_item();
                item.id = format!("item:{i}");
                item.title = format!("文件 {i}");
                item
            })
            .collect();
        assert!(state.apply_search_results(state.generation, items));

        let (start, vis) = state.visible_results_window();
        assert_eq!(start, 0);
        assert_eq!(vis.len(), MAX_VISIBLE_ROWS);

        // 连续按方向键下超过第 1 页（5 条），滚动窗口必须跟随推进到第 6、7 条
        for _ in 0..6 {
            assert_eq!(state.on_key_down(), UiEffect::Redraw);
        }
        assert_eq!(state.selected_index, 6);
        assert_eq!(state.scroll_offset, 2);
        let (start2, vis2) = state.visible_results_window();
        assert_eq!(start2, 2);
        assert_eq!(vis2[0].id, "item:2");
        assert_eq!(vis2[4].id, "item:6");

        // 鼠标向下滚 2 格：窗口推进到 4..9，选中项保持在可见区内
        assert_eq!(state.on_mouse_wheel(-240), UiEffect::Redraw);
        assert_eq!(state.scroll_offset, 4);
        assert!(state.selected_index >= 4 && state.selected_index < 9);

        // 鼠标向上滚 10 格：安全停在顶部 0
        assert_eq!(state.on_mouse_wheel(1200), UiEffect::Redraw);
        assert_eq!(state.scroll_offset, 0);

        // 在第 0 项按方向键上回绕到末尾第 11 项，窗口自动切到最后一页
        state.selected_index = 0;
        assert_eq!(state.on_key_up(), UiEffect::Redraw);
        assert_eq!(state.selected_index, 11);
        assert_eq!(state.scroll_offset, 12 - MAX_VISIBLE_ROWS);
    }

    #[test]
    fn prefix_equals_and_chevron_should_switch_mode_and_slider() {
        let mut state = IslandState::new();
        state.open();
        assert!(state.should_cycle_placeholder());
        assert!(state.advance_placeholder());
        assert_eq!(state.placeholder_index, 1);

        // 输入 `=128*4` 自动切入计算模式并将顶栏滑块指向 Calc（索引 1）
        state.input.insert_str("=128*4");
        let _ = state.on_query_changed();
        assert_eq!(state.search_mode, SearchMode::Calc);
        assert_eq!(state.input.text(), "128*4");
        assert_eq!(state.springs.mode_slider_x.target, mode_tab_rel_x(1));
        assert!(!state.should_cycle_placeholder());

        // 清空并按 Backspace 退回全局搜索，再输入 `>` 切入指令模式（索引 3）
        state.input.clear();
        let _ = state.on_backspace();
        assert_eq!(state.search_mode, SearchMode::Global);
        assert_eq!(state.springs.mode_slider_x.target, mode_tab_rel_x(0));

        state.input.insert_str(">");
        let _ = state.on_query_changed();
        assert_eq!(state.search_mode, SearchMode::Commands);
        assert_eq!(state.springs.mode_slider_x.target, mode_tab_rel_x(3));
    }

    #[test]
    fn progressive_keycap_hold_and_hover_state_machine() {
        let mut state = IslandState::new();
        state.open();
        assert!(!state.should_show_keycaps());
        assert_eq!(state.springs.keycap_opacity.target, 0.0);

        // 长按 Ctrl/Alt 满 300ms 触发键帽淡入
        state.keycap_hold_pending = true;
        assert!(state.on_modifier_hold_elapsed());
        assert!(state.should_show_keycaps());
        assert_eq!(state.springs.keycap_opacity.target, 1.0);

        // 松开修饰键后自动收回
        assert!(state.on_modifier_released());
        assert!(!state.should_show_keycaps());
        assert_eq!(state.springs.keycap_opacity.target, 0.0);

        // 鼠标悬停某行显现键帽，重复传同行不触发多余重绘，移出自动收回
        assert!(state.set_hovered_row(Some(1)));
        assert!(!state.set_hovered_row(Some(1)));
        assert!(state.should_show_keycaps());
        assert_eq!(state.springs.keycap_opacity.target, 1.0);

        // 隐藏窗口强制清零悬停与键帽状态
        state.hide();
        assert!(!state.should_show_keycaps());
        assert_eq!(state.hovered_vis_row, None);
    }
}
