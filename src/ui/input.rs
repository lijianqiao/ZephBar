//! 自绘搜索输入框纯文本与中文输入法（IME）状态机
//!
//! 实现流程：
//! 1. 在 Safe Rust 中严格按 UTF-8 字符边界维护已提交文本、光标偏移与选区；
//! 2. 单独维护中文输入法正在拼写的预编辑串（`ImeComposition`），确保预编辑不污染底层搜索关键词；
//! 3. 对渲染与 IMM32 层提供 `DisplaySnapshot`，将字节偏移精确转换为 DirectWrite 所需的 UTF-16 码元索引，
//!    防止中英文混排或 Emoji 下光标与拼音候选框偏移。

/// 输入法正在拼写的预编辑状态（如未上屏的拼音 `zhong'wen`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImeComposition {
    pub text: String,
    /// 预编辑串内部光标位置（按 Unicode 标量字符数计）
    pub cursor_chars: usize,
}

/// 供 DirectWrite 排版与 IMM32 光标定位使用的合并显示快照
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplaySnapshot {
    /// 合并预编辑串后的完整显示文本
    pub text: String,
    /// 主光标的 UTF-16 码元偏移（供 DirectWrite HitTestTextPosition 使用）
    pub caret_utf16: u32,
    /// 选中范围的 UTF-16 起止偏移
    pub selection_utf16: Option<(u32, u32)>,
    /// 预编辑串的 UTF-16 起止偏移（用于绘制虚线下划线）
    pub composition_utf16: Option<(u32, u32)>,
}

/// 纯逻辑输入框状态
#[derive(Debug, Default, Clone)]
pub struct TextInputState {
    text: String,
    /// 光标在 `text` 中的 UTF-8 字节偏移
    cursor: usize,
    /// 选区起始锚点（UTF-8 字节偏移）
    anchor: Option<usize>,
    /// 当前活跃的中文输入法预编辑状态
    composition: Option<ImeComposition>,
}

impl TextInputState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn has_composition(&self) -> bool {
        self.composition.is_some()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.anchor = None;
        self.composition = None;
    }

    pub fn insert_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        self.delete_selection();
        self.text.insert(self.cursor, ch);
        self.cursor += ch.len_utf8();
    }

    pub fn insert_str(&mut self, s: &str) {
        let filtered: String = s.chars().filter(|c| !c.is_control()).collect();
        if filtered.is_empty() {
            return;
        }
        self.delete_selection();
        self.text.insert_str(self.cursor, &filtered);
        self.cursor += filtered.len();
    }

    pub fn backspace(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }
        let Some((prev_idx, _)) = self.text[..self.cursor].char_indices().next_back() else {
            return false;
        };
        self.text.drain(prev_idx..self.cursor);
        self.cursor = prev_idx;
        true
    }

    pub fn delete(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }
        let Some(next_ch) = self.text[self.cursor..].chars().next() else {
            return false;
        };
        let end = self.cursor + next_ch.len_utf8();
        self.text.drain(self.cursor..end);
        true
    }

    pub fn move_left(&mut self, extend_selection: bool) {
        if !extend_selection && let Some((start, _)) = self.selection_byte_range() {
            self.cursor = start;
            self.anchor = None;
            return;
        }
        self.update_anchor(extend_selection);
        if let Some((prev_idx, _)) = self.text[..self.cursor].char_indices().next_back() {
            self.cursor = prev_idx;
        }
        self.collapse_empty_selection();
    }

    pub fn move_right(&mut self, extend_selection: bool) {
        if !extend_selection && let Some((_, end)) = self.selection_byte_range() {
            self.cursor = end;
            self.anchor = None;
            return;
        }
        self.update_anchor(extend_selection);
        if let Some(next_ch) = self.text[self.cursor..].chars().next() {
            self.cursor += next_ch.len_utf8();
        }
        self.collapse_empty_selection();
    }

    pub fn move_home(&mut self, extend_selection: bool) {
        self.update_anchor(extend_selection);
        self.cursor = 0;
        self.collapse_empty_selection();
    }

    pub fn move_end(&mut self, extend_selection: bool) {
        self.update_anchor(extend_selection);
        self.cursor = self.text.len();
        self.collapse_empty_selection();
    }

    pub fn select_all(&mut self) {
        if self.text.is_empty() {
            self.anchor = None;
            self.cursor = 0;
        } else {
            self.anchor = Some(0);
            self.cursor = self.text.len();
        }
    }

    pub fn selected_text(&self) -> Option<&str> {
        let (start, end) = self.selection_byte_range()?;
        Some(&self.text[start..end])
    }

    pub fn cut_selection(&mut self) -> Option<String> {
        let (start, end) = self.selection_byte_range()?;
        let cut = self.text[start..end].to_string();
        self.text.drain(start..end);
        self.cursor = start;
        self.anchor = None;
        Some(cut)
    }

    pub fn set_composition(&mut self, text: String, cursor_chars: usize) {
        if text.is_empty() {
            self.composition = None;
            return;
        }
        // 开始中文拼写前若存在选区，先清理掉待替换文本，与原生输入框体验一致
        self.delete_selection();
        let max_chars = text.chars().count();
        self.composition = Some(ImeComposition {
            text,
            cursor_chars: cursor_chars.min(max_chars),
        });
    }

    pub fn commit_composition(&mut self, result: &str) {
        self.composition = None;
        self.insert_str(result);
    }

    pub fn cancel_composition(&mut self) {
        self.composition = None;
    }

    pub fn display_snapshot(&self) -> DisplaySnapshot {
        let prefix = &self.text[..self.cursor];
        let suffix = &self.text[self.cursor..];
        let prefix_utf16 = utf16_len(prefix);

        if let Some(comp) = &self.composition {
            let mut merged = String::with_capacity(self.text.len() + comp.text.len());
            merged.push_str(prefix);
            merged.push_str(&comp.text);
            merged.push_str(suffix);

            let comp_utf16_len = utf16_len(&comp.text);
            let comp_caret_prefix: String = comp.text.chars().take(comp.cursor_chars).collect();
            let comp_caret_utf16 = utf16_len(&comp_caret_prefix);

            return DisplaySnapshot {
                text: merged,
                caret_utf16: prefix_utf16 + comp_caret_utf16,
                selection_utf16: None,
                composition_utf16: Some((prefix_utf16, prefix_utf16 + comp_utf16_len)),
            };
        }

        let selection_utf16 = self
            .selection_byte_range()
            .map(|(start, end)| (utf16_len(&self.text[..start]), utf16_len(&self.text[..end])));

        DisplaySnapshot {
            text: self.text.clone(),
            caret_utf16: prefix_utf16,
            selection_utf16,
            composition_utf16: None,
        }
    }

    fn selection_byte_range(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        if anchor == self.cursor {
            None
        } else if anchor < self.cursor {
            Some((anchor, self.cursor))
        } else {
            Some((self.cursor, anchor))
        }
    }

    fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection_byte_range() else {
            return false;
        };
        self.text.drain(start..end);
        self.cursor = start;
        self.anchor = None;
        true
    }

    fn update_anchor(&mut self, extend_selection: bool) {
        if extend_selection {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
    }

    fn collapse_empty_selection(&mut self) {
        if self.anchor == Some(self.cursor) {
            self.anchor = None;
        }
    }
}

fn utf16_len(s: &str) -> u32 {
    s.encode_utf16().count() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_and_backspace_should_respect_utf8_boundaries() {
        let mut input = TextInputState::new();
        input.insert_str("闪念Zeph");
        assert_eq!(input.text(), "闪念Zeph");

        input.move_left(false);
        input.move_left(false);
        input.insert_char('!');
        assert_eq!(input.text(), "闪念Ze!ph");

        assert!(input.backspace());
        assert_eq!(input.text(), "闪念Zeph");

        input.move_home(false);
        input.move_right(false);
        assert!(input.backspace());
        assert_eq!(input.text(), "念Zeph");
    }

    #[test]
    fn select_all_and_type_should_replace_existing_text() {
        let mut input = TextInputState::new();
        input.insert_str("旧文本");
        input.select_all();
        assert_eq!(input.selected_text(), Some("旧文本"));

        input.insert_str("新查询");
        assert_eq!(input.text(), "新查询");
        assert_eq!(input.selected_text(), None);
    }

    #[test]
    fn ime_composition_should_compute_exact_utf16_offsets_and_commit() {
        let mut input = TextInputState::new();
        input.insert_str("搜🔍");
        // "搜" 占 1 个 UTF-16 码元，"🔍"（U+1F50D）占 2 个 UTF-16 码元，共 3
        input.set_composition("wenjian".to_string(), 7);

        let snap = input.display_snapshot();
        assert_eq!(snap.text, "搜🔍wenjian");
        assert_eq!(snap.composition_utf16, Some((3, 10)));
        assert_eq!(snap.caret_utf16, 10);

        // 取消预编辑不应影响原有已提交文本
        input.cancel_composition();
        assert_eq!(input.text(), "搜🔍");

        // 再次预编辑并上屏提交
        input.set_composition("wen".to_string(), 3);
        input.commit_composition("文件");
        assert_eq!(input.text(), "搜🔍文件");
        assert!(!input.has_composition());
        assert_eq!(input.display_snapshot().caret_utf16, 5);
    }
}
