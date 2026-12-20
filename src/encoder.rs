//! 清风 / Rime 风格的词组编码器。
//!
//! 规则来自 `*.schema.toml` 的 `[encoder]` / `[[encoder.rules]]`：
//! `length_equal` / `length_in_range` 选出一条规则，`formula` 是一对对
//! 「第几个字 + 该字第几码」。大写字母选字，小写字母选码；U~Z / u~z
//! 按 Rime 的倒数下标处理（Z/z = 最后一个字 / 最后一码）。
//!
//! 这里只做纯计算：单字编码索引由调用方从已加载词库里建好。

use std::collections::HashMap;

/// 公式里的一对坐标。负数表示从末尾倒数：`-1` = 最后一个。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Coord {
    pub char_index: isize,
    pub code_index: isize,
}

/// 一条取码规则：字数落在 `[min_len, max_len]` 内时用 `coords` 拼码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub min_len: usize,
    pub max_len: usize,
    pub coords: Vec<Coord>,
}

/// `[encoder]` 段。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// 最大词组字数；0 = 不限（实际仍受规则上限约束）。
    pub max_word_length: usize,
    pub rules: Vec<Rule>,
}

impl Config {
    /// 从 TOML 根节点里的 `encoder` 读配置；段缺失时返回空配置。
    pub fn parse(encoder: Option<&toml::Value>) -> Self {
        let Some(encoder) = encoder else {
            return Self::default();
        };
        let max_word_length = encoder
            .get("max_word_length")
            .and_then(as_usize)
            .unwrap_or(0);
        let mut rules = Vec::new();
        let Some(arr) = encoder.get("rules").and_then(|v| v.as_array()) else {
            return Self {
                max_word_length,
                rules,
            };
        };
        for item in arr {
            let Some((min_len, max_len)) = parse_len(item) else {
                continue;
            };
            let Some(formula) = item.get("formula").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(coords) = parse_formula(formula) else {
                continue;
            };
            rules.push(Rule {
                min_len,
                max_len,
                coords,
            });
        }
        Self {
            max_word_length,
            rules,
        }
    }
}

/// 把配置 + 单字编码索引合成一个可直接给 UI 用的编码器。
pub struct Encoder {
    config: Config,
    /// `字 -> 这个字的全部编码`；顺序保持词库出现序，供多编码字生成候选。
    char_codes: HashMap<char, Vec<Vec<char>>>,
}

impl Encoder {
    pub fn new(config: Config, char_codes: HashMap<char, Vec<Vec<char>>>) -> Self {
        Self {
            config,
            char_codes,
        }
    }

    /// 生成全部候选编码（稳定去重，最多 32 条，防止多编码字笛卡尔积爆炸）。
    pub fn candidates(&self, text: &str) -> Vec<String> {
        let chars: Vec<char> = text.trim().chars().collect();
        if chars.is_empty() {
            return Vec::new();
        }
        // 单字不走 formula：直接列出词库里已有的单字编码。
        if chars.len() == 1 {
            return self
                .char_codes
                .get(&chars[0])
                .map(|codes| {
                    codes
                        .iter()
                        .filter(|c| !c.is_empty())
                        .map(|c| c.iter().collect())
                        .take(32)
                        .collect()
                })
                .unwrap_or_default();
        }
        if self.config.max_word_length > 0 && chars.len() > self.config.max_word_length {
            return Vec::new();
        }
        let Some(rule) = self
            .config
            .rules
            .iter()
            .find(|r| chars.len() >= r.min_len && chars.len() <= r.max_len)
        else {
            return Vec::new();
        };

        // 先给每个字取它的整条编码组合，再做笛卡尔积。不能先把「第 1 码 / 第 2 码」
        // 拆开独立取候选，否则一个字的两套编码会被混着拼（cd + xy → cy / xd）。
        // 词组只用该字的**全码**：一级 / 二级简码（如「以」的 c）只是单字快捷输入，
        // 不参与按字取码（全码 nywy 才提供词组首码 n）。单字条目仍保留全部编码。
        let mut options: Vec<Vec<Vec<char>>> = Vec::with_capacity(chars.len());
        for ch in &chars {
            let Some(codes) = self.char_codes.get(ch) else {
                return Vec::new();
            };
            let Some(longest) = codes.iter().filter(|c| !c.is_empty()).map(|c| c.len()).max()
            else {
                return Vec::new();
            };
            let full: Vec<Vec<char>> = codes
                .iter()
                .filter(|c| c.len() == longest)
                .cloned()
                .collect();
            if full.is_empty() {
                return Vec::new();
            }
            options.push(full);
        }
        let mut combos: Vec<Vec<Vec<char>>> = vec![Vec::new()];
        for opts in options {
            let mut next = Vec::with_capacity(combos.len().saturating_mul(opts.len()).min(32));
            for combo in &combos {
                for code in &opts {
                    let mut c = combo.clone();
                    c.push(code.clone());
                    if !next.contains(&c) {
                        next.push(c);
                    }
                    if next.len() >= 32 {
                        break;
                    }
                }
                if next.len() >= 32 {
                    break;
                }
            }
            combos = next;
        }

        let mut out: Vec<String> = Vec::new();
        for combo in combos {
            let mut code = String::new();
            let mut ok = true;
            for coord in &rule.coords {
                let Some(ch_codes) = at(&combo, coord.char_index) else {
                    ok = false;
                    break;
                };
                let Some(c) = at(ch_codes, coord.code_index) else {
                    ok = false;
                    break;
                };
                code.push(*c);
            }
            if ok && !code.is_empty() && !out.contains(&code) {
                out.push(code);
                if out.len() >= 32 {
                    break;
                }
            }
        }
        out
    }

    /// 供「填入编码」按钮使用：取第一候选。
    pub fn primary(&self, text: &str) -> Option<String> {
        self.candidates(text).into_iter().next()
    }

}

fn as_usize(v: &toml::Value) -> Option<usize> {
    v.as_integer().and_then(|i| usize::try_from(i).ok())
}

fn parse_len(item: &toml::Value) -> Option<(usize, usize)> {
    if let Some(n) = item.get("length_equal").and_then(as_usize) {
        return Some((n, n));
    }
    let range = item.get("length_in_range")?.as_array()?;
    if range.len() != 2 {
        return None;
    }
    let min = as_usize(&range[0])?;
    let max = as_usize(&range[1])?;
    (min <= max).then_some((min, max))
}

fn parse_formula(formula: &str) -> Option<Vec<Coord>> {
    if !formula.len().is_multiple_of(2) || !formula.is_ascii() {
        return None;
    }
    let bytes = formula.as_bytes();
    let mut coords = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        coords.push(Coord {
            char_index: coord_index(pair[0], b'A')?,
            code_index: coord_index(pair[1], b'a')?,
        });
    }
    Some(coords)
}

/// A~T/a~t 是正向下标；U~Z/u~z 是倒数下标（Z=-1、Y=-2 … U=-6）。
fn coord_index(b: u8, base: u8) -> Option<isize> {
    if b < base || b > base + 25 {
        return None;
    }
    let off = b - base;
    if off <= 19 {
        Some(off as isize)
    } else {
        Some(off as isize - 26)
    }
}

fn at<T>(items: &[T], idx: isize) -> Option<&T> {
    let i = if idx >= 0 {
        idx as usize
    } else {
        items.len().checked_add_signed(idx)?
    };
    items.get(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conf() -> Config {
        let root: toml::Value = toml::from_str(
            r#"
            [encoder]
            max_word_length = 10
            [[encoder.rules]]
            length_equal = 2
            formula = "AaAbBaBb"
            [[encoder.rules]]
            length_equal = 3
            formula = "AaBaCaCb"
            [[encoder.rules]]
            length_in_range = [4, 10]
            formula = "AaBaCaZa"
            "#,
        )
        .unwrap();
        Config::parse(root.get("encoder"))
    }

    fn index() -> HashMap<char, Vec<Vec<char>>> {
        let mut m = HashMap::new();
        m.insert('一', vec![vec!['a', 'b']]);
        m.insert('二', vec![vec!['c', 'd']]);
        m.insert('三', vec![vec!['e', 'f']]);
        m.insert('四', vec![vec!['g', 'h']]);
        m
    }

    #[test]
    fn parse_rules_and_formula() {
        let c = conf();
        assert_eq!(c.max_word_length, 10);
        assert_eq!(c.rules.len(), 3);
        assert_eq!(
            c.rules[0].coords,
            vec![
                Coord { char_index: 0, code_index: 0 },
                Coord { char_index: 0, code_index: 1 },
                Coord { char_index: 1, code_index: 0 },
                Coord { char_index: 1, code_index: 1 },
            ]
        );
        assert_eq!(c.rules[2].coords[3].char_index, -1);
    }

    #[test]
    fn encode_two_three_and_long_phrases() {
        let e = Encoder::new(conf(), index());
        assert_eq!(e.primary("一二"), Some(String::from("abcd")));
        assert_eq!(e.primary("一二三"), Some(String::from("acef")));
        assert_eq!(e.primary("一二三四"), Some(String::from("aceg")));
    }

    #[test]
    fn missing_char_and_too_long_have_no_code() {
        let e = Encoder::new(conf(), index());
        assert!(e.candidates("一二五").is_empty());
        assert!(e.candidates("一二三四一二三四一二三四").is_empty());
    }

    #[test]
    fn multiple_codes_are_kept_in_order() {
        let mut idx = index();
        idx.insert('二', vec![vec!['c', 'd'], vec!['x', 'y']]);
        let e = Encoder::new(conf(), idx);
        assert_eq!(
            e.candidates("一二"),
            vec![String::from("abcd"), String::from("abxy")]
        );
    }

    #[test]
    fn phrase_uses_full_code_not_short_code() {
        let mut idx = index();
        // 一级简码 c + 全码 ab（对应「以」的 c / nywy）：词组取全码首码 a。
        idx.insert('一', vec![vec!['c'], vec!['a', 'b']]);
        let e = Encoder::new(conf(), idx);
        assert_eq!(e.primary("一二三四"), Some(String::from("aceg")));
        assert!(!e.candidates("一二三四").contains(&String::from("cceg")));
        // 单字条目本身仍保留简码，不能把「c 以」判成错码。
        assert_eq!(
            e.candidates("一"),
            vec![String::from("c"), String::from("ab")]
        );
    }
}
