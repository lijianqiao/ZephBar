//! 零外部依赖 GB2312 一级汉字全拼与声母压缩查表（覆盖 3,755 个常用简体汉字，体积 < 4 KB）
//!
//! 实现流程：
//! 1. 利用 GB2312 一级汉字（`0xB0A1..=0xD7F9`）严格按汉语拼音全拼字母升序排列的国标特性，
//!    仅保存 397 个音节边界起始码位即可通过 `partition_point` 在 O(log 397) 内精确映射任意常用汉字的全拼与首字母；
//! 2. 结合 `platform::system_ops::char_to_gb2312_level1_code`（直调 Windows 内置 CP936 转换，零第三方大词表依赖）；
//! 3. 对 `pinyin:` 搜索修饰符同时支持首字母缩写（如 `sn` →「闪念」）、全拼（`shannian` →「闪念」）与中英混排模糊匹配。

use crate::platform::system_ops::char_to_gb2312_level1_code;

/// GB2312 一级汉字 397 个标准拼音音节边界起始码位（严格升序）
const GB2312_PINYIN_BOUNDARIES: &[(u16, &str)] = &[
    (0xB0A1, "a"),
    (0xB0A5, "ai"),
    (0xB0B2, "an"),
    (0xB0B9, "ang"),
    (0xB0BC, "ao"),
    (0xB0C5, "ba"),
    (0xB0D7, "bai"),
    (0xB0DF, "ban"),
    (0xB0EE, "bang"),
    (0xB0FB, "bao"),
    (0xB1AD, "bei"),
    (0xB1BC, "ben"),
    (0xB1C0, "beng"),
    (0xB1C6, "bi"),
    (0xB1E0, "bian"),
    (0xB1EA, "biao"),
    (0xB1EF, "bie"),
    (0xB1F2, "bin"),
    (0xB1F9, "bing"),
    (0xB2A6, "bo"),
    (0xB2B8, "bu"),
    (0xB2C1, "ca"),
    (0xB2C2, "cai"),
    (0xB2CD, "can"),
    (0xB2D6, "cang"),
    (0xB2D9, "cao"),
    (0xB2DE, "ce"),
    (0xB2E3, "ceng"),
    (0xB2E5, "cha"),
    (0xB2F0, "chai"),
    (0xB2F3, "chan"),
    (0xB2FD, "chang"),
    (0xB3AD, "chao"),
    (0xB3B5, "che"),
    (0xB3BB, "chen"),
    (0xB3C5, "cheng"),
    (0xB3D4, "chi"),
    (0xB3E4, "chong"),
    (0xB3E9, "chou"),
    (0xB3F5, "chu"),
    (0xB4A7, "chuai"),
    (0xB4A8, "chuan"),
    (0xB4B0, "chuang"),
    (0xB4B5, "chui"),
    (0xB4BA, "chun"),
    (0xB4C1, "chuo"),
    (0xB4C3, "ci"),
    (0xB4CF, "cong"),
    (0xB4D5, "cou"),
    (0xB4D6, "cu"),
    (0xB4DA, "cuan"),
    (0xB4DE, "cui"),
    (0xB4E5, "cun"),
    (0xB4EA, "cuo"),
    (0xB4EE, "da"),
    (0xB4F4, "dai"),
    (0xB5A4, "dan"),
    (0xB5B1, "dang"),
    (0xB5B6, "dao"),
    (0xB5C3, "de"),
    (0xB5C6, "deng"),
    (0xB5CD, "di"),
    (0xB5DF, "dian"),
    (0xB5F3, "diao"),
    (0xB5F9, "die"),
    (0xB6A1, "ding"),
    (0xB6AA, "diu"),
    (0xB6AB, "dong"),
    (0xB6B5, "dou"),
    (0xB6BD, "du"),
    (0xB6CB, "duan"),
    (0xB6D1, "dui"),
    (0xB6D8, "dun"),
    (0xB6E0, "duo"),
    (0xB6EA, "e"),
    (0xB6F7, "en"),
    (0xB6F8, "er"),
    (0xB7A2, "fa"),
    (0xB7AB, "fan"),
    (0xB7BD, "fang"),
    (0xB7C9, "fei"),
    (0xB7D6, "fen"),
    (0xB7E1, "feng"),
    (0xB7F0, "fo"),
    (0xB7F1, "fou"),
    (0xB7F2, "fu"),
    (0xB8C1, "ga"),
    (0xB8C3, "gai"),
    (0xB8C9, "gan"),
    (0xB8D5, "gang"),
    (0xB8DE, "gao"),
    (0xB8EA, "ge"),
    (0xB8F8, "gei"),
    (0xB8F9, "gen"),
    (0xB8FB, "geng"),
    (0xB9A4, "gong"),
    (0xB9B4, "gou"),
    (0xB9C0, "gu"),
    (0xB9CF, "gua"),
    (0xB9D4, "guai"),
    (0xB9D8, "guan"),
    (0xB9E2, "guang"),
    (0xB9E9, "gui"),
    (0xB9F5, "gun"),
    (0xB9F9, "guo"),
    (0xB9FE, "ha"),
    (0xBAA1, "hai"),
    (0xBAA8, "han"),
    (0xBABB, "hang"),
    (0xBAC5, "hao"),
    (0xBAC7, "he"),
    (0xBADA, "hei"),
    (0xBADB, "hen"),
    (0xBAE0, "heng"),
    (0xBAE4, "hong"),
    (0xBAEE, "hou"),
    (0xBAF4, "hu"),
    (0xBBA8, "hua"),
    (0xBBB3, "huai"),
    (0xBBB6, "huan"),
    (0xBBC4, "huang"),
    (0xBBD2, "hui"),
    (0xBBE8, "hun"),
    (0xBBED, "huo"),
    (0xBBF7, "ji"),
    (0xBCD3, "jia"),
    (0xBCE9, "jian"),
    (0xBDAD, "jiang"),
    (0xBDBB, "jiao"),
    (0xBDD7, "jie"),
    (0xBDED, "jin"),
    (0xBEA5, "jing"),
    (0xBEBD, "jiong"),
    (0xBEBE, "jiu"),
    (0xBED0, "ju"),
    (0xBEEA, "juan"),
    (0xBEEF, "jue"),
    (0xBEFC, "jun"),
    (0xBFA6, "ka"),
    (0xBFAA, "kai"),
    (0xBFAF, "kan"),
    (0xBFB5, "kang"),
    (0xBFBC, "kao"),
    (0xBFC1, "ke"),
    (0xBFCF, "ken"),
    (0xBFD3, "keng"),
    (0xBFD5, "kong"),
    (0xBFD9, "kou"),
    (0xBFDD, "ku"),
    (0xBFE4, "kua"),
    (0xBFE9, "kuai"),
    (0xBFED, "kuan"),
    (0xBFEF, "kuang"),
    (0xBFF7, "kui"),
    (0xC0A4, "kun"),
    (0xC0A9, "kuo"),
    (0xC0AC, "la"),
    (0xC0B4, "lai"),
    (0xC0BC, "lan"),
    (0xC0C9, "lang"),
    (0xC0CC, "lao"),
    (0xC0D5, "le"),
    (0xC0D7, "lei"),
    (0xC0E2, "leng"),
    (0xC0E5, "li"),
    (0xC1A9, "lia"),
    (0xC1AA, "lian"),
    (0xC1BC, "liang"),
    (0xC1C3, "liao"),
    (0xC1D0, "lie"),
    (0xC1E0, "lin"),
    (0xC1E6, "ling"),
    (0xC1EF, "liu"),
    (0xC1FA, "long"),
    (0xC2A5, "lou"),
    (0xC2AC, "lu"),
    (0xC2BF, "lv"),
    (0xC2CD, "luan"),
    (0xC2D3, "lue"),
    (0xC2D5, "lun"),
    (0xC2DE, "luo"),
    (0xC2E8, "ma"),
    (0xC2F1, "mai"),
    (0xC2F9, "man"),
    (0xC3A6, "mang"),
    (0xC3A8, "mao"),
    (0xC3B4, "me"),
    (0xC3BC, "mei"),
    (0xC3C5, "men"),
    (0xC3C8, "meng"),
    (0xC3D0, "mi"),
    (0xC3DE, "mian"),
    (0xC3E7, "miao"),
    (0xC3F0, "mie"),
    (0xC3F1, "min"),
    (0xC3F7, "ming"),
    (0xC3FD, "miu"),
    (0xC3FE, "mo"),
    (0xC4B1, "mou"),
    (0xC4B8, "mu"),
    (0xC4C3, "na"),
    (0xC4C4, "nai"),
    (0xC4CF, "nan"),
    (0xC4D2, "nang"),
    (0xC4D3, "nao"),
    (0xC4D8, "ne"),
    (0xC4DA, "nei"),
    (0xC4DB, "nen"),
    (0xC4DC, "neng"),
    (0xC4DD, "ni"),
    (0xC4E9, "nian"),
    (0xC4EF, "niang"),
    (0xC4F1, "niao"),
    (0xC4F3, "nie"),
    (0xC4FA, "nin"),
    (0xC4FE, "ning"),
    (0xC5A3, "niu"),
    (0xC5A9, "nong"),
    (0xC5AB, "nu"),
    (0xC5AE, "nv"),
    (0xC5AF, "nuan"),
    (0xC5B0, "nue"),
    (0xC5B2, "nuo"),
    (0xC5B6, "o"),
    (0xC5B7, "ou"),
    (0xC5BE, "pa"),
    (0xC5C4, "pai"),
    (0xC5CA, "pan"),
    (0xC5D3, "pang"),
    (0xC5D7, "pao"),
    (0xC5DE, "pei"),
    (0xC5E7, "pen"),
    (0xC5EA, "peng"),
    (0xC5FA, "pi"),
    (0xC6AA, "pian"),
    (0xC6AE, "piao"),
    (0xC6B2, "pie"),
    (0xC6B4, "pin"),
    (0xC6B9, "ping"),
    (0xC6C2, "po"),
    (0xC6CA, "pou"),
    (0xC6CB, "pu"),
    (0xC6DA, "qi"),
    (0xC6FE, "qia"),
    (0xC7A7, "qian"),
    (0xC7BC, "qiang"),
    (0xC7C4, "qiao"),
    (0xC7D0, "qie"),
    (0xC7D7, "qin"),
    (0xC7E0, "qing"),
    (0xC7EE, "qiong"),
    (0xC7F0, "qiu"),
    (0xC7F8, "qu"),
    (0xC8A6, "quan"),
    (0xC8B1, "que"),
    (0xC8BA, "qun"),
    (0xC8BB, "ran"),
    (0xC8BF, "rang"),
    (0xC8C4, "rao"),
    (0xC8C7, "re"),
    (0xC8CB, "ren"),
    (0xC8D3, "reng"),
    (0xC8D5, "ri"),
    (0xC8D6, "rong"),
    (0xC8E0, "rou"),
    (0xC8E7, "ru"),
    (0xC8ED, "ruan"),
    (0xC8EF, "rui"),
    (0xC8F2, "run"),
    (0xC8F4, "ruo"),
    (0xC8F6, "sa"),
    (0xC8F9, "sai"),
    (0xC8FD, "san"),
    (0xC9A3, "sang"),
    (0xC9A6, "sao"),
    (0xC9AB, "se"),
    (0xC9AD, "sen"),
    (0xC9AE, "seng"),
    (0xC9B1, "sha"),
    (0xC9B8, "shai"),
    (0xC9BD, "shan"),
    (0xC9CB, "shang"),
    (0xC9D3, "shao"),
    (0xC9DD, "she"),
    (0xC9EA, "shen"),
    (0xC9FD, "sheng"),
    (0xCAAC, "shi"),
    (0xCAD5, "shou"),
    (0xCAE9, "shu"),
    (0xCBA2, "shua"),
    (0xCBA5, "shuai"),
    (0xCBA9, "shuan"),
    (0xCBAB, "shuang"),
    (0xCBAD, "shui"),
    (0xCBB1, "shun"),
    (0xCBB5, "shuo"),
    (0xCBBF, "si"),
    (0xCBC9, "song"),
    (0xCBD1, "sou"),
    (0xCBD5, "su"),
    (0xCBE1, "suan"),
    (0xCBE4, "sui"),
    (0xCBEF, "sun"),
    (0xCBF4, "suo"),
    (0xCBFA, "ta"),
    (0xCCA5, "tai"),
    (0xCCAE, "tan"),
    (0xCCC0, "tang"),
    (0xCCCD, "tao"),
    (0xCCD8, "te"),
    (0xCCDB, "teng"),
    (0xCCDE, "ti"),
    (0xCCEC, "tian"),
    (0xCCF4, "tiao"),
    (0xCCF9, "tie"),
    (0xCCFC, "ting"),
    (0xCDA8, "tong"),
    (0xCDB5, "tou"),
    (0xCDB9, "tu"),
    (0xCDC4, "tuan"),
    (0xCDC6, "tui"),
    (0xCDCC, "tun"),
    (0xCDD0, "tuo"),
    (0xCDDA, "wa"),
    (0xCDE1, "wai"),
    (0xCDE4, "wan"),
    (0xCDF4, "wang"),
    (0xCDFE, "wei"),
    (0xCEC2, "wen"),
    (0xCECC, "weng"),
    (0xCECE, "wo"),
    (0xCEDA, "wu"),
    (0xCEF4, "xi"),
    (0xCFB9, "xia"),
    (0xCFC9, "xian"),
    (0xCFE7, "xiang"),
    (0xCFFB, "xiao"),
    (0xD0A8, "xie"),
    (0xD0C4, "xin"),
    (0xD0C7, "xing"),
    (0xD0D7, "xiong"),
    (0xD0DD, "xiu"),
    (0xD0E7, "xu"),
    (0xD0FB, "xuan"),
    (0xD1A5, "xue"),
    (0xD1AB, "xun"),
    (0xD1B9, "ya"),
    (0xD1CA, "yan"),
    (0xD1EB, "yang"),
    (0xD1FC, "yao"),
    (0xD2AC, "ye"),
    (0xD2BB, "yi"),
    (0xD2F2, "yin"),
    (0xD3A6, "ying"),
    (0xD3B4, "yo"),
    (0xD3B5, "yong"),
    (0xD3C5, "you"),
    (0xD3D8, "yu"),
    (0xD4A9, "yuan"),
    (0xD4BB, "yue"),
    (0xD4CE, "yun"),
    (0xD4D1, "za"),
    (0xD4D4, "zai"),
    (0xD4DB, "zan"),
    (0xD4DF, "zang"),
    (0xD4E2, "zao"),
    (0xD4F0, "ze"),
    (0xD4F4, "zei"),
    (0xD4F5, "zen"),
    (0xD4F6, "zeng"),
    (0xD4FA, "zha"),
    (0xD5AA, "zhai"),
    (0xD5BC, "zhan"),
    (0xD5C5, "zhang"),
    (0xD5D0, "zhao"),
    (0xD5DA, "zhe"),
    (0xD5E4, "zhen"),
    (0xD5FD, "zheng"),
    (0xD6AE, "zhi"),
    (0xD6D0, "zhong"),
    (0xD6DD, "zhou"),
    (0xD6EC, "zhu"),
    (0xD7A5, "zhua"),
    (0xD7A7, "zhuai"),
    (0xD7A8, "zhuan"),
    (0xD7B0, "zhuang"),
    (0xD7B7, "zhui"),
    (0xD7BB, "zhun"),
    (0xD7BD, "zhuo"),
    (0xD7C8, "zi"),
    (0xD7DA, "zong"),
    (0xD7DE, "zou"),
    (0xD7E2, "zu"),
    (0xD7EA, "zuan"),
    (0xD7EC, "zui"),
    (0xD7F0, "zun"),
    (0xD7F2, "zuo"),
];

/// 查询常用简体汉字的全拼（如 `'闪'` → `Some("shan")`、`'念'` → `Some("nian")`）
#[inline]
pub fn hanzi_full_pinyin(ch: char) -> Option<&'static str> {
    let code = char_to_gb2312_level1_code(ch)?;
    let idx = GB2312_PINYIN_BOUNDARIES.partition_point(|&(start, _)| start <= code);
    idx.checked_sub(1).map(|i| GB2312_PINYIN_BOUNDARIES[i].1)
}

/// 将候选文本转为「小写全拼串」与「拼音首字母串」（非汉字保留小写字符），用于 `pinyin:` 修饰符匹配
pub fn to_full_pinyin_and_initials(candidate: &str) -> (String, String) {
    let mut full = String::with_capacity(candidate.len() * 2);
    let mut initials = String::with_capacity(candidate.len());
    for ch in candidate.chars() {
        if let Some(py) = hanzi_full_pinyin(ch) {
            full.push_str(py);
            if let Some(first) = py.chars().next() {
                initials.push(first);
            }
        } else if ch.is_ascii_alphanumeric() {
            let lo = ch.to_ascii_lowercase();
            full.push(lo);
            initials.push(lo);
        } else {
            let lo = ch.to_lowercase().next().unwrap_or(ch);
            full.push(lo);
        }
    }
    (full, initials)
}

/// 针对 `pinyin:` 修饰符执行「直文 / 拼音首字母 / 全拼」三层匹配，命中返回匹配分
pub fn pinyin_match_score(query_lower: &str, candidate: &str) -> Option<i32> {
    if query_lower.is_empty() {
        return Some(0);
    }
    let cand_lower = candidate.to_lowercase();
    if cand_lower.contains(query_lower) {
        return Some(if cand_lower.starts_with(query_lower) {
            760
        } else {
            580
        });
    }
    if !candidate.bytes().any(|b| b >= 0x80) {
        return None;
    }

    let (full, initials) = to_full_pinyin_and_initials(candidate);
    if initials == query_lower || full == query_lower {
        return Some(720);
    }
    if initials.starts_with(query_lower) || full.starts_with(query_lower) {
        return Some(640);
    }
    if initials.contains(query_lower) {
        return Some(540);
    }
    if full.contains(query_lower) {
        return Some(500);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gb2312_boundary_table_must_be_strictly_sorted() {
        for pair in GB2312_PINYIN_BOUNDARIES.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "GB2312 拼音表未严格升序: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn pinyin_lookup_should_match_both_initials_and_full_pinyin() {
        assert_eq!(hanzi_full_pinyin('闪'), Some("shan"));
        assert_eq!(hanzi_full_pinyin('念'), Some("nian"));
        assert_eq!(hanzi_full_pinyin('微'), Some("wei"));
        assert_eq!(hanzi_full_pinyin('信'), Some("xin"));

        let (full, init) = to_full_pinyin_and_initials("闪念笔记.txt");
        assert!(full.starts_with("shannianbiji"));
        assert!(init.starts_with("snbj"));

        assert!(pinyin_match_score("sn", "闪念笔记.txt").is_some());
        assert!(pinyin_match_score("shannian", "闪念笔记.txt").is_some());
        assert!(pinyin_match_score("baogao", "2026年度报告.pdf").is_some());
        assert!(pinyin_match_score("zzz", "闪念笔记.txt").is_none());
    }
}
