//! 灵动岛状态机与 Phase 1 演示交互流转
//!
//! 实现流程：
//! 1. 管理灵动岛的 `Hidden / ExpandedBar / ExpandedList / SubMenu` 状态转换与弹簧目标同步；
//! 2. 处理方向键、`Tab` 二级动作、`Enter` 执行反馈以及 `Esc` 分级返回（二级菜单 → 主搜索框 → 隐藏）；
//! 3. 所有副作用通过 `UiEffect` 枚举返回给外层 `App` 执行，确保本模块 100% 纯逻辑可单测。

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

/// Phase 1 占位演示候选（仅用于验证列表展开动效、高亮切换与键盘交互）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DemoItem {
    pub id: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub tag: &'static str,
}

/// 二级动作项
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubAction {
    pub id: &'static str,
    pub label: &'static str,
}

/// 状态机输出给外层窗口/系统的纯指令
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiEffect {
    None,
    Redraw,
    HideWindow,
    /// 隐藏主面板并在屏幕顶部弹出独立跨进程穿透微胶囊提示
    ShowToastAndHide(String),
}

const DEMO_ITEMS: &[DemoItem] = &[
    DemoItem {
        id: "demo-calc",
        title: "实时计算演示",
        subtitle: "Phase 2 接入表达式求值与单位换算",
        tag: "计算",
    },
    DemoItem {
        id: "demo-files",
        title: "全盘文件秒搜",
        subtitle: "Phase 2/4 接入 Everything / 普通全盘索引 / USN 服务",
        tag: "文件",
    },
    DemoItem {
        id: "demo-clip",
        title: "剪贴板历史流",
        subtitle: "Phase 3 接入隐私过滤与自动回填",
        tag: "剪贴板",
    },
    DemoItem {
        id: "demo-note",
        title: "闪念快捕 Inbox.md",
        subtitle: "Phase 2 接入 n 前缀一键追加笔记",
        tag: "速记",
    },
    DemoItem {
        id: "demo-script",
        title: "自定义小脚本",
        subtitle: "Phase 3 接入静默微胶囊与内嵌输出预览",
        tag: "脚本",
    },
];

const DEMO_ACTIONS: &[SubAction] = &[
    SubAction {
        id: "open",
        label: "打开",
    },
    SubAction {
        id: "copy-path",
        label: "复制路径",
    },
    SubAction {
        id: "reveal",
        label: "定位文件夹",
    },
];

/// 灵动岛核心状态容器
#[derive(Debug)]
pub struct IslandState {
    pub mode: IslandMode,
    pub input: TextInputState,
    pub springs: IslandSprings,
    pub filtered: Vec<DemoItem>,
    pub selected_index: usize,
    pub sub_actions: &'static [SubAction],
    pub selected_action: usize,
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
            input: TextInputState::new(),
            springs: IslandSprings::new_collapsed(),
            filtered: Vec::new(),
            selected_index: 0,
            sub_actions: DEMO_ACTIONS,
            selected_action: 0,
            dnd_enabled: true,
            fullscreen_suppressed: false,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.mode != IslandMode::Hidden
    }

    /// 热键呼出：重置搜索框并设置灵动岛从顶部弹性展开的起始帧与目标帧
    pub fn open(&mut self) {
        self.input.clear();
        self.filtered.clear();
        self.selected_index = 0;
        self.selected_action = 0;
        self.mode = IslandMode::ExpandedBar;
        // 从顶部灵动岛紧凑胶囊尺寸起跳，弹性张开到搜索条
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
        self.input.clear();
        self.filtered.clear();
        self.selected_index = 0;
        self.selected_action = 0;
        self.springs.snap_all(180.0, 34.0, 17.0, 0.0);
    }

    /// 当搜索文本发生变化时刷新占位候选并更新目标胶囊高度
    pub fn on_query_changed(&mut self) -> UiEffect {
        if self.mode == IslandMode::Hidden {
            return UiEffect::None;
        }

        let query = self.input.text().trim();
        if query.is_empty() {
            self.filtered.clear();
            self.selected_index = 0;
            self.selected_action = 0;
            self.mode = IslandMode::ExpandedBar;
            self.sync_spring_targets();
            return UiEffect::Redraw;
        }

        let query_lower = query.to_lowercase();
        self.filtered = DEMO_ITEMS
            .iter()
            .copied()
            .filter(|item| {
                item.title.to_lowercase().contains(&query_lower)
                    || item.subtitle.to_lowercase().contains(&query_lower)
                    || item.tag.to_lowercase().contains(&query_lower)
            })
            .collect();

        if self.filtered.is_empty() {
            self.selected_index = 0;
            self.mode = IslandMode::ExpandedBar;
        } else {
            self.selected_index = self.selected_index.min(self.filtered.len() - 1);
            self.mode = IslandMode::ExpandedList;
        }
        self.selected_action = 0;
        self.sync_spring_targets();
        UiEffect::Redraw
    }

    pub fn on_key_up(&mut self) -> UiEffect {
        match self.mode {
            IslandMode::ExpandedList if !self.filtered.is_empty() => {
                self.selected_index = if self.selected_index == 0 {
                    self.filtered.len() - 1
                } else {
                    self.selected_index - 1
                };
                UiEffect::Redraw
            }
            IslandMode::SubMenu if !self.sub_actions.is_empty() => {
                self.selected_action = if self.selected_action == 0 {
                    self.sub_actions.len() - 1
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
            IslandMode::ExpandedList if !self.filtered.is_empty() => {
                self.selected_index = (self.selected_index + 1) % self.filtered.len();
                UiEffect::Redraw
            }
            IslandMode::SubMenu if !self.sub_actions.is_empty() => {
                self.selected_action = (self.selected_action + 1) % self.sub_actions.len();
                UiEffect::Redraw
            }
            _ => UiEffect::None,
        }
    }

    pub fn on_key_tab(&mut self) -> UiEffect {
        match self.mode {
            IslandMode::ExpandedList if !self.filtered.is_empty() => {
                self.selected_action = 0;
                self.mode = IslandMode::SubMenu;
                self.sync_spring_targets();
                UiEffect::Redraw
            }
            IslandMode::SubMenu => {
                self.selected_action = (self.selected_action + 1) % self.sub_actions.len();
                UiEffect::Redraw
            }
            _ => UiEffect::None,
        }
    }

    pub fn on_key_enter(&mut self) -> UiEffect {
        match self.mode {
            IslandMode::ExpandedList => {
                if let Some(item) = self.filtered.get(self.selected_index).copied() {
                    self.hide();
                    UiEffect::ShowToastAndHide(format!("已触发：{}", item.title))
                } else {
                    UiEffect::None
                }
            }
            IslandMode::SubMenu => {
                if let (Some(item), Some(action)) = (
                    self.filtered.get(self.selected_index).copied(),
                    self.sub_actions.get(self.selected_action).copied(),
                ) {
                    self.hide();
                    UiEffect::ShowToastAndHide(format!("{} · {}", action.label, item.title))
                } else {
                    UiEffect::None
                }
            }
            IslandMode::ExpandedBar => {
                let text = self.input.text().trim().to_string();
                if text.is_empty() {
                    UiEffect::None
                } else {
                    self.hide();
                    UiEffect::ShowToastAndHide(format!("已捕获：{text}"))
                }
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
            IslandMode::ExpandedList => compute_target_capsule(self.filtered.len(), false),
            IslandMode::SubMenu => compute_target_capsule(self.filtered.len(), true),
        };
        self.springs
            .set_targets(target.width, target.height, target.corner_radius, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_query_and_escape_hierarchy_should_work() {
        let mut state = IslandState::new();
        assert_eq!(state.mode, IslandMode::Hidden);

        state.open();
        assert_eq!(state.mode, IslandMode::ExpandedBar);
        assert_eq!(state.springs.width.target, CAPSULE_EXPANDED_WIDTH);
        assert_eq!(state.springs.height.target, SEARCH_BAR_HEIGHT);
        assert_eq!(state.springs.corner_radius.target, CORNER_RADIUS_BAR);

        // 输入内容展开候选列表
        state.input.insert_str("演示");
        assert_eq!(state.on_query_changed(), UiEffect::Redraw);
        assert_eq!(state.mode, IslandMode::ExpandedList);
        assert!(!state.filtered.is_empty());

        // Tab 进入二级动作菜单
        assert_eq!(state.on_key_tab(), UiEffect::Redraw);
        assert_eq!(state.mode, IslandMode::SubMenu);

        // 第一次 Esc 仅从二级动作退回列表
        assert_eq!(state.on_key_escape(), UiEffect::Redraw);
        assert_eq!(state.mode, IslandMode::ExpandedList);

        // 第二次 Esc 隐藏主窗口
        assert_eq!(state.on_key_escape(), UiEffect::HideWindow);
        assert_eq!(state.mode, IslandMode::Hidden);
    }

    #[test]
    fn enter_on_selected_item_should_trigger_toast_and_hide() {
        let mut state = IslandState::new();
        state.open();
        state.input.insert_str("计算");
        let _ = state.on_query_changed();

        let effect = state.on_key_enter();
        match effect {
            UiEffect::ShowToastAndHide(msg) => assert!(msg.contains("实时计算演示")),
            other => panic!("预期弹出微胶囊并隐藏，实际得到: {other:?}"),
        }
        assert_eq!(state.mode, IslandMode::Hidden);
    }

    #[test]
    fn arrow_keys_should_wrap_selection() {
        let mut state = IslandState::new();
        state.open();
        state.input.insert_str("Phase");
        let _ = state.on_query_changed();
        let count = state.filtered.len();
        assert!(count >= 2);
        assert_eq!(state.selected_index, 0);

        let _ = state.on_key_up();
        assert_eq!(state.selected_index, count - 1);

        let _ = state.on_key_down();
        assert_eq!(state.selected_index, 0);
    }
}
