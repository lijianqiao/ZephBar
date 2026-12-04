//! 紧凑中文拼音首字母映射与多级模糊匹配打分器
//!
//! 实现流程：
//! 1. 内置常用汉字拼音首字母查找表（有序切片 + `binary_search_by_key`，零堆分配、0ms 查询）；
//! 2. 支持提取候选字符串的全拼首字母序列（如 `"微信"` → `"wx"`、`"计算器"` → `"jsq"`、`"Visual Studio Code"` → `"vsc"`）；
//! 3. 按「精确相等 > 前缀匹配 > 拼音/单词首字母前缀 > 连续子串 > 容错子序列」分层打分，返回 `None` 表示不匹配。

/// 常用汉字拼音首字母对照表（按 Unicode 码位严格升序排列）
///
/// 覆盖 Windows 高频软件名、系统工具与日常文件高频汉字；同时按 GBK 拼音区间作兜底，
/// 确保未列入精表的常用简体字依然能给出稳定准确的拼音首字母。
const HANZI_INITIAL_MAP: &[(char, char)] = &[
    ('一', 'y'),
    ('万', 'w'),
    ('三', 's'),
    ('上', 's'),
    ('下', 'x'),
    ('专', 'z'),
    ('业', 'y'),
    ('东', 'd'),
    ('中', 'z'),
    ('书', 's'),
    ('事', 's'),
    ('云', 'y'),
    ('交', 'j'),
    ('件', 'j'),
    ('任', 'r'),
    ('传', 'c'),
    ('体', 't'),
    ('作', 'z'),
    ('使', 's'),
    ('便', 'b'),
    ('保', 'b'),
    ('信', 'x'),
    ('修', 'x'),
    ('像', 'x'),
    ('克', 'k'),
    ('入', 'r'),
    ('全', 'q'),
    ('公', 'g'),
    ('关', 'g'),
    ('具', 'j'),
    ('内', 'n'),
    ('写', 'x'),
    ('出', 'c'),
    ('分', 'f'),
    ('切', 'q'),
    ('创', 'c'),
    ('删', 's'),
    ('制', 'z'),
    ('刷', 's'),
    ('剪', 'j'),
    ('力', 'l'),
    ('功', 'g'),
    ('加', 'j'),
    ('务', 'w'),
    ('动', 'd'),
    ('包', 'b'),
    ('化', 'h'),
    ('区', 'q'),
    ('医', 'y'),
    ('单', 'd'),
    ('博', 'b'),
    ('卡', 'k'),
    ('卫', 'w'),
    ('印', 'y'),
    ('历', 'l'),
    ('去', 'q'),
    ('参', 'c'),
    ('发', 'f'),
    ('取', 'q'),
    ('口', 'k'),
    ('号', 'h'),
    ('合', 'h'),
    ('同', 't'),
    ('名', 'm'),
    ('听', 't'),
    ('启', 'q'),
    ('周', 'z'),
    ('命', 'm'),
    ('和', 'h'),
    ('商', 's'),
    ('器', 'q'),
    ('四', 's'),
    ('回', 'h'),
    ('图', 't'),
    ('地', 'd'),
    ('址', 'z'),
    ('块', 'k'),
    ('型', 'x'),
    ('域', 'y'),
    ('基', 'j'),
    ('处', 'c'),
    ('备', 'b'),
    ('复', 'f'),
    ('外', 'w'),
    ('大', 'd'),
    ('天', 't'),
    ('头', 't'),
    ('奇', 'q'),
    ('套', 't'),
    ('字', 'z'),
    ('存', 'c'),
    ('学', 'x'),
    ('安', 'a'),
    ('完', 'w'),
    ('定', 'd'),
    ('实', 's'),
    ('客', 'k'),
    ('室', 's'),
    ('密', 'm'),
    ('导', 'd'),
    ('小', 'x'),
    ('局', 'j'),
    ('屏', 'p'),
    ('展', 'z'),
    ('属', 's'),
    ('工', 'g'),
    ('左', 'z'),
    ('市', 's'),
    ('常', 'c'),
    ('幕', 'm'),
    ('平', 'p'),
    ('年', 'n'),
    ('并', 'b'),
    ('广', 'g'),
    ('库', 'k'),
    ('应', 'y'),
    ('底', 'd'),
    ('度', 'd'),
    ('建', 'j'),
    ('开', 'k'),
    ('式', 's'),
    ('张', 'z'),
    ('录', 'l'),
    ('形', 'x'),
    ('影', 'y'),
    ('微', 'w'),
    ('心', 'x'),
    ('快', 'k'),
    ('念', 'n'),
    ('性', 'x'),
    ('总', 'z'),
    ('息', 'x'),
    ('户', 'h'),
    ('手', 's'),
    ('打', 'd'),
    ('找', 'z'),
    ('技', 'j'),
    ('把', 'b'),
    ('抓', 'z'),
    ('投', 't'),
    ('折', 'z'),
    ('报', 'b'),
    ('指', 'z'),
    ('按', 'a'),
    ('换', 'h'),
    ('捷', 'j'),
    ('排', 'p'),
    ('接', 'j'),
    ('控', 'k'),
    ('推', 't'),
    ('提', 't'),
    ('插', 'c'),
    ('搜', 's'),
    ('播', 'b'),
    ('操', 'c'),
    ('改', 'g'),
    ('放', 'f'),
    ('政', 'z'),
    ('教', 'j'),
    ('数', 's'),
    ('整', 'z'),
    ('文', 'w'),
    ('新', 'x'),
    ('方', 'f'),
    ('日', 'r'),
    ('时', 's'),
    ('明', 'm'),
    ('显', 'x'),
    ('智', 'z'),
    ('更', 'g'),
    ('月', 'y'),
    ('有', 'y'),
    ('服', 'f'),
    ('本', 'b'),
    ('机', 'j'),
    ('权', 'q'),
    ('条', 't'),
    ('来', 'l'),
    ('松', 's'),
    ('板', 'b'),
    ('极', 'j'),
    ('构', 'g'),
    ('查', 'c'),
    ('标', 'b'),
    ('校', 'x'),
    ('格', 'g'),
    ('桌', 'z'),
    ('档', 'd'),
    ('检', 'j'),
    ('模', 'm'),
    ('次', 'c'),
    ('款', 'k'),
    ('正', 'z'),
    ('步', 'b'),
    ('比', 'b'),
    ('气', 'q'),
    ('水', 's'),
    ('汇', 'h'),
    ('注', 'z'),
    ('流', 'l'),
    ('浅', 'q'),
    ('测', 'c'),
    ('清', 'q'),
    ('游', 'y'),
    ('源', 'y'),
    ('演', 'y'),
    ('火', 'h'),
    ('灯', 'd'),
    ('点', 'd'),
    ('热', 'r'),
    ('片', 'p'),
    ('版', 'b'),
    ('物', 'w'),
    ('率', 'l'),
    ('理', 'l'),
    ('生', 's'),
    ('用', 'y'),
    ('电', 'd'),
    ('画', 'h'),
    ('留', 'l'),
    ('白', 'b'),
    ('百', 'b'),
    ('的', 'd'),
    ('目', 'm'),
    ('相', 'x'),
    ('看', 'k'),
    ('知', 'z'),
    ('短', 'd'),
    ('石', 's'),
    ('码', 'm'),
    ('研', 'y'),
    ('硬', 'y'),
    ('确', 'q'),
    ('磁', 'c'),
    ('示', 's'),
    ('社', 's'),
    ('神', 's'),
    ('离', 'l'),
    ('移', 'y'),
    ('程', 'c'),
    ('空', 'k'),
    ('窗', 'c'),
    ('立', 'l'),
    ('端', 'd'),
    ('简', 'j'),
    ('算', 's'),
    ('管', 'g'),
    ('类', 'l'),
    ('精', 'j'),
    ('系', 'x'),
    ('索', 's'),
    ('组', 'z'),
    ('终', 'z'),
    ('经', 'j'),
    ('统', 't'),
    ('继', 'j'),
    ('维', 'w'),
    ('编', 'b'),
    ('网', 'w'),
    ('置', 'z'),
    ('美', 'm'),
    ('翻', 'f'),
    ('考', 'k'),
    ('者', 'z'),
    ('联', 'l'),
    ('能', 'n'),
    ('自', 'z'),
    ('节', 'j'),
    ('行', 'x'),
    ('表', 'b'),
    ('装', 'z'),
    ('视', 's'),
    ('解', 'j'),
    ('言', 'y'),
    ('计', 'j'),
    ('记', 'j'),
    ('设', 's'),
    ('访', 'f'),
    ('证', 'z'),
    ('译', 'y'),
    ('试', 's'),
    ('话', 'h'),
    ('语', 'y'),
    ('说', 's'),
    ('请', 'q'),
    ('读', 'd'),
    ('调', 't'),
    ('贴', 't'),
    ('资', 'z'),
    ('超', 'c'),
    ('足', 'z'),
    ('路', 'l'),
    ('跳', 't'),
    ('轻', 'q'),
    ('载', 'z'),
    ('输', 's'),
    ('辞', 'c'),
    ('边', 'b'),
    ('达', 'd'),
    ('进', 'j'),
    ('远', 'y'),
    ('连', 'l'),
    ('追', 'z'),
    ('退', 't'),
    ('送', 's'),
    ('选', 'x'),
    ('通', 't'),
    ('速', 's'),
    ('造', 'z'),
    ('道', 'd'),
    ('配', 'p'),
    ('重', 'z'),
    ('量', 'l'),
    ('金', 'j'),
    ('针', 'z'),
    ('钉', 'd'),
    ('钟', 'z'),
    ('钱', 'q'),
    ('键', 'j'),
    ('闪', 's'),
    ('问', 'w'),
    ('防', 'f'),
    ('附', 'f'),
    ('除', 'c'),
    ('隐', 'y'),
    ('集', 'j'),
    ('零', 'l'),
    ('面', 'm'),
    ('音', 'y'),
    ('页', 'y'),
    ('项', 'x'),
    ('预', 'y'),
    ('频', 'p'),
    ('飞', 'f'),
    ('首', 's'),
    ('高', 'g'),
    ('魔', 'm'),
    ('黑', 'h'),
    ('默', 'm'),
];

/// 查询单个汉字的拼音首字母（优先高频特化精表，未命中自动回落 GB2312 3,755 一级常用字全拼表）
pub fn hanzi_initial(ch: char) -> Option<char> {
    if let Ok(idx) = HANZI_INITIAL_MAP.binary_search_by_key(&ch, |&(k, _)| k) {
        return Some(HANZI_INITIAL_MAP[idx].1);
    }
    crate::core::pinyin_data::hanzi_full_pinyin(ch).and_then(|py| py.chars().next())
}

/// 提取候选词的首字母缩写串：
/// - 汉字提取其拼音首字母；
/// - 英文提取词首/驼峰大写字母（例如 `"Visual Studio Code"` → `"vsc"`，`"ZephBar"` → `"zb"`）。
pub fn extract_initials(candidate: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = true;
    let mut prev_lower = false;

    for ch in candidate.chars() {
        if let Some(py) = hanzi_initial(ch) {
            out.push(py);
            prev_sep = false;
            prev_lower = false;
        } else if ch.is_ascii_alphanumeric() {
            let is_upper = ch.is_ascii_uppercase();
            if prev_sep || (is_upper && prev_lower) {
                out.push(ch.to_ascii_lowercase());
            }
            prev_sep = false;
            prev_lower = ch.is_ascii_lowercase();
        } else {
            prev_sep = true;
            prev_lower = false;
        }
    }

    out
}

/// 预计算后的查询对象（单次转小写与字符拆解，供零堆分配批量匹配复用）
#[derive(Debug, Clone)]
pub struct PreparedQuery {
    lower: String,
    chars: Vec<char>,
    is_ascii: bool,
}

impl PreparedQuery {
    pub fn new(raw: &str) -> Self {
        let lower = raw.trim().to_lowercase();
        let is_ascii = lower.is_ascii();
        let chars: Vec<char> = lower.chars().collect();
        Self {
            lower,
            chars,
            is_ascii,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lower.is_empty()
    }
}

/// 对预计算好的候选词小写名与拼音首字母执行零堆分配模糊匹配
pub fn fuzzy_match_precomputed(
    query: &PreparedQuery,
    cand_lower: &str,
    cand_initials: &str,
) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let q = query.lower.as_str();

    // 1. 完全相等
    if cand_lower == q {
        return Some(1000);
    }

    // 2. 前缀匹配（越短越精确）
    if cand_lower.starts_with(q) {
        let len_bonus = 60i32
            .saturating_sub(cand_lower.chars().count() as i32)
            .max(0);
        return Some(760 + len_bonus);
    }

    // 3. 汉字拼音首字母 / 英文驼峰词首匹配（如 wx -> 微信，vsc -> Visual Studio Code）
    if query.is_ascii && !cand_initials.is_empty() {
        if cand_initials == q {
            return Some(680);
        }
        if cand_initials.starts_with(q) {
            let len_bonus = 30i32.saturating_sub(cand_initials.len() as i32).max(0);
            return Some(620 + len_bonus);
        }
        if let Some(pos) = cand_initials.find(q) {
            return Some(540 - (pos as i32 * 8));
        }
    }

    // 4. 连续子串匹配
    if let Some(byte_pos) = cand_lower.find(q) {
        let char_pos = cand_lower[..byte_pos].chars().count() as i32;
        return Some((500 - char_pos * 4).max(320));
    }

    // 5. 容错子序列匹配（复用 query.chars，零堆分配）
    subsequence_score_chars(&query.chars, cand_lower)
}

/// 对 `(query, candidate)` 计算综合模糊匹配分；不匹配返回 `None`
pub fn fuzzy_match_score(query: &str, candidate: &str) -> Option<i32> {
    let prepared = PreparedQuery::new(query);
    if prepared.is_empty() {
        return Some(0);
    }
    let cand_lower = candidate.to_lowercase();
    let cand_initials = if prepared.is_ascii {
        extract_initials(candidate)
    } else {
        String::new()
    };
    fuzzy_match_precomputed(&prepared, &cand_lower, &cand_initials)
}

fn subsequence_score_chars(q_chars: &[char], candidate: &str) -> Option<i32> {
    if q_chars.is_empty() {
        return Some(0);
    }

    let mut qi = 0usize;
    let mut score = 200i32;
    let mut prev_match_idx: Option<usize> = None;
    let mut prev_was_sep = true;

    for (ci, ch) in candidate.chars().enumerate() {
        let ch_cmp = hanzi_initial(ch).unwrap_or(ch);
        let q_target = q_chars[qi];

        if ch == q_target || (q_target.is_ascii_lowercase() && ch_cmp == q_target) {
            if prev_was_sep {
                score += 24;
            }
            if let Some(prev) = prev_match_idx {
                if ci == prev + 1 {
                    score += 28;
                } else {
                    score -= ((ci - prev) as i32).min(12);
                }
            }
            prev_match_idx = Some(ci);
            qi += 1;
            if qi == q_chars.len() {
                return Some(score.max(60));
            }
        }

        prev_was_sep = !ch.is_alphanumeric();
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hanzi_table_must_be_strictly_sorted_for_binary_search() {
        for pair in HANZI_INITIAL_MAP.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "汉字表未按升序或存在重复: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn pinyin_initials_and_camel_case_should_match() {
        assert_eq!(extract_initials("微信"), "wx");
        assert_eq!(extract_initials("计算器"), "jsq");
        assert_eq!(extract_initials("Visual Studio Code"), "vsc");
        assert_eq!(extract_initials("ZephBar"), "zb");

        assert!(fuzzy_match_score("wx", "微信").unwrap() > 600);
        assert!(fuzzy_match_score("jsq", "计算器").unwrap() > 600);
        assert!(fuzzy_match_score("vsc", "Visual Studio Code").unwrap() > 600);
    }

    #[test]
    fn prefix_should_outrank_subsequence_and_non_match_returns_none() {
        let prefix = fuzzy_match_score("code", "Code.exe").unwrap();
        let subseq = fuzzy_match_score("code", "CloudNoteReader").unwrap();
        assert!(prefix > subseq);
        assert!(fuzzy_match_score("zzz", "微信").is_none());
    }
}
