//! 灵动岛状态机与真实搜索交互流转
//!
//! 实现流程：
//! 1. 管理灵动岛 `Hidden / ExpandedBar / ExpandedList / SubMenu` 状态与阻尼弹簧目标同步；
//! 2. 识别前缀指令（`f `、`dir `、`n `、`tr `、`fy `、`cc `）切换左侧轻胶囊模式，空输入按 `Backspace` 自动退出前缀；
//! 3. 维护搜索请求自增版本号 `generation: u64`，丢弃慢到来的过期异步结果并驱动真实 `SearchItem` 渲染与二级动作；
//! 4. 所有外部副作用（搜索、执行应用/文件、复制、追加笔记、写 Frecency）通过 `UiEffect` 返回给 `AppContext`。

use crate::core::router::{
    ItemAction, SearchItem, SearchMode, SubActionItem, SubActionKind, parse_prefix,
};
use crate::ui::input::TextInputState;
use crate::ui::layout::{
    CAPSULE_EXPANDED_WIDTH, CORNER_RADIUS_BAR, SEARCH_BAR_HEIGHT, compute_target_capsule,
};
use crate::ui::spring::IslandSprings;

/// 灵动岛主窗口交互状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IslandMode {
    Hidden,
    ExpandedBar,
    ExpandedList,
    SubMenu,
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
    pub selected_action: usize,
    pub generation: u64,
    /// 是否启用全屏免打扰模式（默认开启）
    pub dnd_enabled: bool,
    /// 当前是否正处于全屏游戏/视频免打扰暂停状态
    pub fullscreen_suppressed: bool,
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
            selected_action: 0,
            generation: 0,
            dnd_enabled: true,
            fullscreen_suppressed: false,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.mode != IslandMode::Hidden
    }

    pub fn prefix_label(&self) -> Option<&'static str> {
        self.search_mode.badge_label()
    }

    pub fn active_sub_actions(&self) -> &[SubActionItem] {
        self.results
            .get(self.selected_index)
            .map(|r| r.sub_actions.as_slice())
            .unwrap_or(&[])
    }

    /// 热键呼出：重置搜索框与前缀，并设定从顶部紧凑灵动岛弹性张开的起点
    pub fn open(&mut self) {
        self.input.clear();
        self.search_mode = SearchMode::Global;
        self.results.clear();
        self.selected_index = 0;
        self.selected_action = 0;
        self.generation = self.generation.wrapping_add(1);
        self.mode = IslandMode::ExpandedBar;
        self.springs.snap_all(200.0, 34.0, 17.0, 0.0);
        self.springs.set_targets(
            CAPSULE_EXPANDED_WIDTH,
            SEARCH_BAR_HEIGHT,
            CORNER_RADIUS_BAR,
            1.0,
        );
    }

    /// 隐藏主窗口并归位内部状态
    pub fn hide(&mut self) {
        self.mode = IslandMode::Hidden;
        self.search_mode = SearchMode::Global;
        self.input.clear();
        self.results.clear();
        self.selected_index = 0;
        self.selected_action = 0;
        self.generation = self.generation.wrapping_add(1);
        self.springs.snap_all(180.0, 34.0, 17.0, 0.0);
    }

    /// 输入文本变更：自动探测前缀胶囊、推进 generation 并发起异步检索
    pub fn on_query_changed(&mut self) -> UiEffect {
        if self.mode == IslandMode::Hidden {
            return UiEffect::None;
        }

        if self.search_mode == SearchMode::Global
            && let Some((new_mode, rest)) = parse_prefix(self.input.text())
        {
            self.search_mode = new_mode;
            let rest_owned = rest.to_string();
            self.input.clear();
            self.input.insert_str(&rest_owned);
        }

        self.generation = self.generation.wrapping_add(1);
        self.selected_action = 0;

        if self.search_mode == SearchMode::Global && self.input.text().trim().is_empty() {
            self.results.clear();
            self.selected_index = 0;
            self.mode = IslandMode::ExpandedBar;
            self.sync_spring_targets();
            return UiEffect::Redraw;
        }

        UiEffect::DispatchSearch {
            generation: self.generation,
            mode: self.search_mode,
            query: self.input.text().to_string(),
        }
    }

    /// 空文本状态下按 Backspace 拆除左侧前缀胶囊退回全局模式
    pub fn on_backspace(&mut self) -> UiEffect {
        if self.input.has_composition() {
            return UiEffect::None;
        }
        if self.input.text().is_empty() && self.search_mode != SearchMode::Global {
            self.search_mode = SearchMode::Global;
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
        if generation != self.generation || self.mode == IslandMode::Hidden {
            return false;
        }
        self.results = items;
        if self.results.is_empty() {
            self.selected_index = 0;
            self.mode = IslandMode::ExpandedBar;
        } else {
            self.selected_index = self.selected_index.min(self.results.len() - 1);
            if self.mode == IslandMode::ExpandedBar
                || (self.mode == IslandMode::SubMenu && self.active_sub_actions().is_empty())
            {
                self.mode = IslandMode::ExpandedList;
            }
        }
        self.selected_action = 0;
        self.sync_spring_targets();
        true
    }

    pub fn on_key_up(&mut self) -> UiEffect {
        match self.mode {
            IslandMode::ExpandedList if !self.results.is_empty() => {
                self.selected_index = if self.selected_index == 0 {
                    self.results.len() - 1
                } else {
                    self.selected_index - 1
                };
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
        match self.mode {
            IslandMode::ExpandedList if !self.results.is_empty() => {
                self.selected_index = (self.selected_index + 1) % self.results.len();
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

    pub fn on_key_tab(&mut self) -> UiEffect {
        match self.mode {
            IslandMode::ExpandedList if !self.active_sub_actions().is_empty() => {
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
            _ => UiEffect::None,
        }
    }

    pub fn on_key_enter(&mut self) -> UiEffect {
        let query_prefix = self.input.text().trim().to_string();
        match self.mode {
            IslandMode::ExpandedList => {
                let Some(item) = self.results.get(self.selected_index).cloned() else {
                    return UiEffect::None;
                };
                if item.action == ItemAction::None {
                    return UiEffect::None;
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
                self.hide();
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

    /// Esc 分级返回：IME 预编辑 → SubMenu → ExpandedList / ExpandedBar → Hidden
    pub fn on_key_escape(&mut self) -> UiEffect {
        if self.input.has_composition() {
            self.input.cancel_composition();
            return UiEffect::Redraw;
        }
        match self.mode {
            IslandMode::SubMenu => {
                self.mode = IslandMode::ExpandedList;
                self.sync_spring_targets();
                UiEffect::Redraw
            }
            IslandMode::ExpandedList | IslandMode::ExpandedBar => {
                self.hide();
                UiEffect::HideWindow
            }
            IslandMode::Hidden => UiEffect::None,
        }
    }

    fn sync_spring_targets(&mut self) {
        let target = match self.mode {
            IslandMode::Hidden => {
                self.springs.set_targets(180.0, 34.0, 17.0, 0.0);
                return;
            }
            IslandMode::ExpandedBar => compute_target_capsule(0, false),
            IslandMode::ExpandedList => compute_target_capsule(self.results.len(), false),
            IslandMode::SubMenu => compute_target_capsule(self.results.len(), true),
        };
        self.springs
            .set_targets(target.width, target.height, target.corner_radius, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample_item() -> SearchItem {
        SearchItem {
            id: "app:calc".into(),
            title: "计算器".into(),
            subtitle: r"C:\Windows\System32\calc.exe".into(),
            tag: "应用".into(),
            score: 800,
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

        // 过期 generation 结果应被静默忽略
        let stale_gen = state.generation.wrapping_sub(1);
        assert!(!state.apply_search_results(stale_gen, vec![sample_item()]));

        // 最新 generation 结果应展开列表
        assert!(state.apply_search_results(state.generation, vec![sample_item()]));
        assert_eq!(state.mode, IslandMode::ExpandedList);

        // Tab 打开二级菜单，一次 Esc 退回列表，二次 Esc 隐藏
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
}
