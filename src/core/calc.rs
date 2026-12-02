//! 零依赖递归下降数学表达式求值器 + 进制 / 单位 / 缓存汇率换算
//!
//! 实现流程：
//! 1. 先检查是否为换算语法（`<值/表达式> to <目标单位/进制/币种>`），支持：
//!    - 进制互转：`0xff to dec`、`255 to hex`、`0b1010 to dec`、`42 to bin`、`0o755 to dec`；
//!    - 存储/长度/重量/温度与 CSS `px ↔ rem`（使用配置项 `rem_base_px`）；
//!    - 货币汇率换算（从 `RateTable` 读取本地缓存或内置兜底汇率，副标题附带汇率日期）；
//! 2. 非换算语法时进入零依赖递归下降数学解析器（四则、幂、`%`、括号、正负号、`pi`/`e` 与常用三角/对数/取整函数）；
//! 3. 防误触守卫：纯单个普通数字（如 `2026`）或单个词 `e` 不触发计算器，避免抢占文件搜索候选位。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// 计算器输出卡片数据
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalcOutput {
    /// 主展示结果（同时也是回车写入剪贴板的值）
    pub formatted: String,
    /// 副标题说明（例如 `= 1130` 或 `汇率参考 (2026-12-01)`）
    pub subtitle: String,
}

/// 货币汇率缓存表（基准币种为 USD）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RateTable {
    pub updated_at: String,
    pub rates_to_usd: HashMap<String, f64>,
}

impl Default for RateTable {
    fn default() -> Self {
        let mut m = HashMap::new();
        m.insert("USD".to_string(), 1.0);
        m.insert("CNY".to_string(), 7.24);
        m.insert("RMB".to_string(), 7.24);
        m.insert("EUR".to_string(), 0.94);
        m.insert("GBP".to_string(), 0.79);
        m.insert("JPY".to_string(), 151.5);
        m.insert("HKD".to_string(), 7.78);
        m.insert("TWD".to_string(), 32.4);
        m.insert("KRW".to_string(), 1395.0);
        m.insert("SGD".to_string(), 1.34);
        m.insert("AUD".to_string(), 1.54);
        m.insert("CAD".to_string(), 1.40);
        Self {
            updated_at: "内置离线参考".to_string(),
            rates_to_usd: m,
        }
    }
}

impl RateTable {
    pub fn load_or_default(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }
}

/// 统一计算入口：自动兼容末尾等号与全角运算符，依次尝试进制/单位/汇率换算与纯数学求值
pub fn evaluate_query(input: &str, rem_base_px: f32, rates: &RateTable) -> Option<CalcOutput> {
    let normalized = normalize_calc_input(input);
    if normalized.is_empty() {
        return None;
    }

    if let Some(out) = try_evaluate_conversion(&normalized, rem_base_px, rates) {
        return Some(out);
    }

    try_evaluate_math(&normalized)
}

/// 独立「计算」模式求值入口：除主结果外，对整数与裸数字自动展开十六进制 / 二进制 / 八进制卡片
pub fn evaluate_calc_mode_items(
    input: &str,
    rem_base_px: f32,
    rates: &RateTable,
) -> Vec<CalcOutput> {
    let normalized = normalize_calc_input(input);
    if normalized.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    if let Some(primary) = evaluate_query(&normalized, rem_base_px, rates) {
        let maybe_int = primary.formatted.parse::<i128>().ok();
        out.push(primary);
        if let Some(int_val) = maybe_int {
            append_radix_cards(int_val, false, &mut out);
        }
        return out;
    }

    // 独立计算模式下输入单个整数（如 255、0xff、0b1010）也自动展示多进制换算
    if let Some(int_val) = parse_integer_literal(&normalized) {
        append_radix_cards(int_val, true, &mut out);
    }

    out
}

fn append_radix_cards(val: i128, include_dec: bool, out: &mut Vec<CalcOutput>) {
    if include_dec {
        out.push(CalcOutput {
            formatted: val.to_string(),
            subtitle: "十进制 (DEC) · 回车复制".to_string(),
        });
    }
    if val >= 0 {
        out.push(CalcOutput {
            formatted: format!("0x{val:x}"),
            subtitle: "十六进制 (HEX) · 回车复制".to_string(),
        });
        if val <= u32::MAX as i128 {
            out.push(CalcOutput {
                formatted: format!("0b{val:b}"),
                subtitle: "二进制 (BIN) · 回车复制".to_string(),
            });
        }
        out.push(CalcOutput {
            formatted: format!("0o{val:o}"),
            subtitle: "八进制 (OCT) · 回车复制".to_string(),
        });
    }
}

/// 规整用户输入：移除尾部 `=`/`＝` 并将中文输入法全角运算符与括号统一转为半角
pub fn normalize_calc_input(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let mapped = match ch {
            '＋' => '+',
            '－' | '−' => '-',
            '×' | '＊' => '*',
            '÷' | '／' => '/',
            '（' => '(',
            '）' => ')',
            '，' => ',',
            '％' => '%',
            '＾' => '^',
            '＝' => '=',
            '　' => ' ',
            other => other,
        };
        out.push(mapped);
    }
    out.trim()
        .trim_end_matches(|c: char| c.is_whitespace() || c == '=')
        .trim()
        .to_string()
}

fn try_evaluate_conversion(input: &str, rem_base_px: f32, rates: &RateTable) -> Option<CalcOutput> {
    let lower = input.to_lowercase();
    let (left_raw, target_raw) = split_conversion_target(&lower)?;
    let target = target_raw.trim();
    if target.is_empty() {
        return None;
    }

    // 1. 尝试带进制前缀的整数转换（如 0xff to dec / 255 to hex / 0b1010 to hex）
    if matches!(target, "dec" | "hex" | "bin" | "oct")
        && let Some(int_val) = parse_integer_literal(left_raw.trim())
    {
        let formatted = match target {
            "dec" => int_val.to_string(),
            "hex" => format!("0x{int_val:x}"),
            "bin" => format!("0b{int_val:b}"),
            "oct" => format!("0o{int_val:o}"),
            _ => unreachable!(),
        };
        return Some(CalcOutput {
            formatted: formatted.clone(),
            subtitle: format!(
                "进制换算 · {trimmed_display} = {formatted}",
                trimmed_display = input.trim()
            ),
        });
    }

    // 2. 拆出左端“数值 + 源单位”
    let (val, src_unit) = parse_value_and_unit(left_raw.trim())?;
    let src_u = src_unit.to_ascii_lowercase();

    // 3. CSS px ↔ rem
    let base = if rem_base_px > 0.0 {
        rem_base_px as f64
    } else {
        16.0
    };
    if src_u == "px" && target == "rem" {
        let res = val / base;
        let formatted = format!("{} rem", format_number(res));
        return Some(CalcOutput {
            formatted,
            subtitle: format!("CSS 换算 (1rem = {}px)", format_number(base)),
        });
    }
    if src_u == "rem" && target == "px" {
        let res = val * base;
        let formatted = format!("{} px", format_number(res));
        return Some(CalcOutput {
            formatted,
            subtitle: format!("CSS 换算 (1rem = {}px)", format_number(base)),
        });
    }

    // 4. 温度换算 (c / f / k)
    if let Some(temp_res) = convert_temperature(val, &src_u, target) {
        let unit_label = target.to_ascii_uppercase();
        return Some(CalcOutput {
            formatted: format!("{} °{unit_label}", format_number(temp_res)),
            subtitle: "温度换算".to_string(),
        });
    }

    // 5. 线性物理单位换算（存储、长度、重量、时间）
    if let Some((factor_src, factor_dst, category)) = linear_unit_factor(&src_u)
        .zip(linear_unit_factor(target))
        .and_then(|((fs, cs), (fd, cd))| (cs == cd).then_some((fs, fd, cs)))
    {
        let res = val * factor_src / factor_dst;
        return Some(CalcOutput {
            formatted: format!("{} {target}", format_number(res)),
            subtitle: format!("{category}换算"),
        });
    }

    // 6. 货币汇率换算
    let src_cur = src_u.to_ascii_uppercase();
    let dst_cur = target.to_ascii_uppercase();
    if let (Some(&r_src), Some(&r_dst)) = (
        rates.rates_to_usd.get(&src_cur),
        rates.rates_to_usd.get(&dst_cur),
    ) && r_src > 0.0
    {
        let res = (val / r_src) * r_dst;
        return Some(CalcOutput {
            formatted: format!("{:.2} {dst_cur}", res),
            subtitle: format!("汇率参考 ({})", rates.updated_at),
        });
    }

    None
}

fn split_conversion_target(lower: &str) -> Option<(&str, &str)> {
    if let Some((l, r)) = lower.rsplit_once(" to ") {
        Some((l, r))
    } else if let Some((l, r)) = lower.rsplit_once(" in ") {
        Some((l, r))
    } else {
        lower.rsplit_once("->")
    }
}

fn parse_integer_literal(s: &str) -> Option<i128> {
    let clean = s.replace('_', "");
    if let Some(hex) = clean.strip_prefix("0x") {
        i128::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = clean.strip_prefix("0b") {
        i128::from_str_radix(bin, 2).ok()
    } else if let Some(oct) = clean.strip_prefix("0o") {
        i128::from_str_radix(oct, 8).ok()
    } else {
        clean.parse::<i128>().ok()
    }
}

fn parse_value_and_unit(s: &str) -> Option<(f64, String)> {
    let mut num_end = 0usize;
    for (idx, ch) in s.char_indices() {
        if ch.is_ascii_digit() || ch == '.' || (idx == 0 && (ch == '-' || ch == '+')) {
            num_end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if num_end == 0 {
        return None;
    }
    let num: f64 = s[..num_end].parse().ok()?;
    let unit = s[num_end..].trim();
    if unit.is_empty() || !unit.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some((num, unit.to_string()))
}

fn convert_temperature(val: f64, src: &str, dst: &str) -> Option<f64> {
    let celsius = match src {
        "c" | "celsius" => val,
        "f" | "fahrenheit" => (val - 32.0) * 5.0 / 9.0,
        "k" | "kelvin" => val - 273.15,
        _ => return None,
    };
    match dst {
        "c" | "celsius" => Some(celsius),
        "f" | "fahrenheit" => Some(celsius * 9.0 / 5.0 + 32.0),
        "k" | "kelvin" => Some(celsius + 273.15),
        _ => None,
    }
}

fn linear_unit_factor(unit: &str) -> Option<(f64, &'static str)> {
    match unit {
        // 存储（以 Byte 为基准；十进制 KB/MB 与二进制 KiB/MiB 区分清楚）
        "b" | "byte" | "bytes" => Some((1.0, "存储")),
        "kb" => Some((1000.0, "存储")),
        "mb" => Some((1_000_000.0, "存储")),
        "gb" => Some((1_000_000_000.0, "存储")),
        "tb" => Some((1_000_000_000_000.0, "存储")),
        "kib" => Some((1024.0, "存储")),
        "mib" => Some((1024.0 * 1024.0, "存储")),
        "gib" => Some((1024.0 * 1024.0 * 1024.0, "存储")),
        "tib" => Some((1024.0 * 1024.0 * 1024.0 * 1024.0, "存储")),

        // 长度（以米为基准）
        "mm" => Some((0.001, "长度")),
        "cm" => Some((0.01, "长度")),
        "m" => Some((1.0, "长度")),
        "km" => Some((1000.0, "长度")),
        "in" | "inch" => Some((0.0254, "长度")),
        "ft" | "foot" => Some((0.3048, "长度")),
        "yd" => Some((0.9144, "长度")),
        "mi" | "mile" => Some((1609.344, "长度")),

        // 重量（以克为基准）
        "mg" => Some((0.001, "重量")),
        "g" => Some((1.0, "重量")),
        "kg" => Some((1000.0, "重量")),
        "t" | "ton" => Some((1_000_000.0, "重量")),
        "oz" => Some((28.349523125, "重量")),
        "lb" | "lbs" => Some((453.59237, "重量")),

        // 时间（以秒为基准）
        "ms" => Some((0.001, "时间")),
        "s" | "sec" => Some((1.0, "时间")),
        "min" => Some((60.0, "时间")),
        "h" | "hr" | "hour" => Some((3600.0, "时间")),
        "d" | "day" => Some((86400.0, "时间")),

        _ => None,
    }
}

/// 数学表达式求值（要求含操作符、括号或函数调用，避免纯数字 `2026` 或单词 `e` 误触）
fn try_evaluate_math(input: &str) -> Option<CalcOutput> {
    let tokens = tokenize_math(input)?;
    if !has_math_intent(&tokens) {
        return None;
    }

    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
    };
    let value = parser.parse_expr()?;
    if parser.pos != tokens.len() || !value.is_finite() {
        return None;
    }

    let formatted = format_number(value);
    Some(CalcOutput {
        formatted: formatted.clone(),
        subtitle: format!("计算结果 · 回车复制 {formatted}"),
    })
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Num(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    LParen,
    RParen,
    Comma,
}

fn tokenize_math(input: &str) -> Option<Vec<Token>> {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            b'-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            b'*' => {
                tokens.push(Token::Star);
                i += 1;
            }
            b'/' => {
                tokens.push(Token::Slash);
                i += 1;
            }
            b'%' => {
                tokens.push(Token::Percent);
                i += 1;
            }
            b'^' => {
                tokens.push(Token::Caret);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            b'0'..=b'9' | b'.' => {
                // 支持表达式中直接混用 0x / 0b / 0o 整数字面量（如 0xff + 1 =）
                if b == b'0' && i + 2 < bytes.len() {
                    let prefix = bytes[i + 1].to_ascii_lowercase();
                    if matches!(prefix, b'x' | b'b' | b'o') {
                        let radix = match prefix {
                            b'x' => 16,
                            b'b' => 2,
                            _ => 8,
                        };
                        let start = i + 2;
                        let mut end = start;
                        while end < bytes.len()
                            && (bytes[end] == b'_' || (bytes[end] as char).is_digit(radix))
                        {
                            end += 1;
                        }
                        if end > start {
                            let digits = input[start..end].replace('_', "");
                            let val = i128::from_str_radix(&digits, radix).ok()? as f64;
                            tokens.push(Token::Num(val));
                            i = end;
                            continue;
                        }
                    }
                }
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                    i += 1;
                }
                let val: f64 = input[start..i].parse().ok()?;
                tokens.push(Token::Num(val));
            }
            b'a'..=b'z' | b'A'..=b'Z' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                tokens.push(Token::Ident(input[start..i].to_ascii_lowercase()));
            }
            _ => return None,
        }
    }

    (!tokens.is_empty()).then_some(tokens)
}

fn has_math_intent(tokens: &[Token]) -> bool {
    tokens.iter().any(|t| {
        matches!(
            t,
            Token::Plus
                | Token::Minus
                | Token::Star
                | Token::Slash
                | Token::Percent
                | Token::Caret
                | Token::LParen
        )
    })
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn parse_expr(&mut self) -> Option<f64> {
        let mut lhs = self.parse_term()?;
        while let Some(tok) = self.peek() {
            match tok {
                Token::Plus => {
                    self.pos += 1;
                    lhs += self.parse_term()?;
                }
                Token::Minus => {
                    self.pos += 1;
                    lhs -= self.parse_term()?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<f64> {
        let mut lhs = self.parse_power()?;
        while let Some(tok) = self.peek() {
            match tok {
                Token::Star => {
                    self.pos += 1;
                    lhs *= self.parse_power()?;
                }
                Token::Slash => {
                    self.pos += 1;
                    let rhs = self.parse_power()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs /= rhs;
                }
                Token::Percent => {
                    self.pos += 1;
                    let rhs = self.parse_power()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs %= rhs;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_power(&mut self) -> Option<f64> {
        let base = self.parse_unary()?;
        if matches!(self.peek(), Some(Token::Caret)) {
            self.pos += 1;
            let exp = self.parse_power()?;
            Some(base.powf(exp))
        } else {
            Some(base)
        }
    }

    fn parse_unary(&mut self) -> Option<f64> {
        match self.peek() {
            Some(Token::Plus) => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(Token::Minus) => {
                self.pos += 1;
                Some(-self.parse_unary()?)
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Option<f64> {
        let tok = self.peek()?.clone();
        match tok {
            Token::Num(v) => {
                self.pos += 1;
                Some(v)
            }
            Token::LParen => {
                self.pos += 1;
                let v = self.parse_expr()?;
                if !matches!(self.peek(), Some(Token::RParen)) {
                    return None;
                }
                self.pos += 1;
                Some(v)
            }
            Token::Ident(name) => {
                self.pos += 1;
                if matches!(self.peek(), Some(Token::LParen)) {
                    self.pos += 1;
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        loop {
                            args.push(self.parse_expr()?);
                            if matches!(self.peek(), Some(Token::Comma)) {
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                    }
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        return None;
                    }
                    self.pos += 1;
                    eval_function(&name, &args)
                } else {
                    match name.as_str() {
                        "pi" => Some(std::f64::consts::PI),
                        "e" => Some(std::f64::consts::E),
                        _ => None,
                    }
                }
            }
            _ => None,
        }
    }
}

fn eval_function(name: &str, args: &[f64]) -> Option<f64> {
    match (name, args) {
        ("sqrt", [x]) if *x >= 0.0 => Some(x.sqrt()),
        ("abs", [x]) => Some(x.abs()),
        ("sin", [x]) => Some(x.sin()),
        ("cos", [x]) => Some(x.cos()),
        ("tan", [x]) => Some(x.tan()),
        ("ln", [x]) if *x > 0.0 => Some(x.ln()),
        ("log", [x]) | ("log10", [x]) if *x > 0.0 => Some(x.log10()),
        ("log2", [x]) if *x > 0.0 => Some(x.log2()),
        ("round", [x]) => Some(x.round()),
        ("floor", [x]) => Some(x.floor()),
        ("ceil", [x]) => Some(x.ceil()),
        ("pow", [a, b]) => Some(a.powf(*b)),
        ("min", [a, b]) => Some(a.min(*b)),
        ("max", [a, b]) => Some(a.max(*b)),
        _ => None,
    }
}

fn format_number(v: f64) -> String {
    if (v - v.round()).abs() < 1e-10 && v.abs() < 1e15 {
        return format!("{}", v.round() as i64);
    }
    let s = format!("{v:.8}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn math_expressions_should_evaluate_accurately_and_avoid_bare_numbers() {
        let rates = RateTable::default();
        assert_eq!(
            evaluate_query("(1280 * 0.85) + 42", 16.0, &rates)
                .unwrap()
                .formatted,
            "1130"
        );
        assert_eq!(
            evaluate_query("2^10", 16.0, &rates).unwrap().formatted,
            "1024"
        );
        let pi_res = evaluate_query("sqrt(144) * pi", 16.0, &rates).unwrap();
        assert!(pi_res.formatted.starts_with("37.69911"));

        // 纯数字或单词不触发计算器，避免污染文件搜索
        assert!(evaluate_query("2026", 16.0, &rates).is_none());
        assert!(evaluate_query("e", 16.0, &rates).is_none());
        assert!(evaluate_query("=", 16.0, &rates).is_none());
    }

    #[test]
    fn trailing_equals_fullwidth_operators_and_radix_math_should_work() {
        let rates = RateTable::default();
        assert_eq!(evaluate_query("1+1=", 16.0, &rates).unwrap().formatted, "2");
        assert_eq!(
            evaluate_query("1 + 1 =", 16.0, &rates).unwrap().formatted,
            "2"
        );
        assert_eq!(
            evaluate_query("（12＋8）×3＝", 16.0, &rates)
                .unwrap()
                .formatted,
            "60"
        );
        assert_eq!(
            evaluate_query("100÷4=", 16.0, &rates).unwrap().formatted,
            "25"
        );
        assert_eq!(
            evaluate_query("0xff + 1 =", 16.0, &rates)
                .unwrap()
                .formatted,
            "256"
        );
        assert_eq!(
            evaluate_query("100 usd to cny =", 16.0, &rates)
                .unwrap()
                .formatted,
            "724.00 CNY"
        );

        let mode_items = evaluate_calc_mode_items("255", 16.0, &rates);
        assert_eq!(mode_items[0].formatted, "255");
        assert_eq!(mode_items[1].formatted, "0xff");
        assert_eq!(mode_items[2].formatted, "0b11111111");
        assert_eq!(mode_items[3].formatted, "0o377");
    }

    #[test]
    fn base_unit_and_currency_conversions_should_work() {
        let rates = RateTable::default();
        assert_eq!(
            evaluate_query("0xff to dec", 16.0, &rates)
                .unwrap()
                .formatted,
            "255"
        );
        assert_eq!(
            evaluate_query("255 to hex", 16.0, &rates)
                .unwrap()
                .formatted,
            "0xff"
        );
        assert_eq!(
            evaluate_query("1024 mib to gib", 16.0, &rates)
                .unwrap()
                .formatted,
            "1 gib"
        );
        assert_eq!(
            evaluate_query("100 px to rem", 16.0, &rates)
                .unwrap()
                .formatted,
            "6.25 rem"
        );
        assert_eq!(
            evaluate_query("100 px to rem", 20.0, &rates)
                .unwrap()
                .formatted,
            "5 rem"
        );
        let fx = evaluate_query("100 usd to cny", 16.0, &rates).unwrap();
        assert_eq!(fx.formatted, "724.00 CNY");
        assert!(fx.subtitle.contains("汇率参考"));
    }
}
