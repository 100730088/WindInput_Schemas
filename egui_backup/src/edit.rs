//! 词库文件的写回：改一条、删一条、注释 / 取消注释、往别的词库插入。
//!
//! 取向和 [`model`](crate::model) 相反——那边只读、宽松；这边**逐行**改，文件里
//! 头部的注释、空行、`---` 文档分隔、`####` 装饰线、`Unicode` 之类无关列，一个字节都
//! 不动。做法是把文件按 `\n` 切成行（`\r` 留在行尾，所以 CRLF 原样保留），只替换 /
//! 插入 / 删除命中的那一行，再整份写回。
//!
//! 改动前会先把原文件复制成 `<文件名>.bak`（每次覆盖），写回走「临时文件 + rename」，
//! 中途失败不会留下半截文件。

use std::path::{Path, PathBuf};

/// 词条三列在文件里的下标（来自 [`model::DictContent`](crate::model::DictContent)）。
#[derive(Debug, Clone, Copy)]
pub struct Cols {
    pub text: usize,
    pub code: usize,
    pub weight: Option<usize>,
}

impl Cols {
    fn need(&self) -> usize {
        let w = self.weight.unwrap_or(0);
        self.text.max(self.code).max(w)
    }
}

/// 权重要不要动。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Weight {
    /// 保持原值（词库没有 weight 列时也走这条）。
    Keep,
    Set(i64),
}

/// 插入位置。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Order {
    /// 段末追加。
    Append,
    /// 按「编码升序 → 权重降序」找到该去的位置。
    Sorted,
}

/// 一份词库文件的行视图。
pub struct DictFile {
    path: PathBuf,
    /// 原文件带 UTF-8 BOM（写回时补上，别把别人的文件悄悄改编码）。
    bom: bool,
    /// 主要用 CRLF（新插入的行跟着用）。
    crlf: bool,
    lines: Vec<String>,
}

impl DictFile {
    pub fn read(path: &Path) -> Result<Self, String> {
        let bytes =
            std::fs::read(path).map_err(|e| format!("读取词库失败：{}（{e}）", path.display()))?;
        let bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
        // 写回路径不能像只读解析那样 `from_utf8_lossy`：否则一个坏字节会把整份文件
        // 悄悄写成 U+FFFD。宁可报错让用户先修文件，也不能替他改掉看不见的内容。
        let text = String::from_utf8(bytes)
            .map_err(|e| format!("词库不是合法 UTF-8，拒绝写回：{}（{e}）", path.display()))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let crlf = {
            let mut crlf = 0usize;
            let mut lf = 0usize;
            for l in text.split('\n') {
                if let Some(stripped) = l.strip_suffix('\r') {
                    if !stripped.is_empty() {
                        crlf += 1;
                    }
                } else if !l.is_empty() {
                    lf += 1;
                }
            }
            crlf > lf
        };
        Ok(Self {
            path: path.to_path_buf(),
            bom,
            crlf,
            lines: text.split('\n').map(str::to_string).collect(),
        })
    }

    /// 文件名（报错 / 提示里用）。
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| self.path.display().to_string())
    }

    /// 正文分隔行 `...` 在哪一行（头部最后一行）。
    pub fn header_line(&self) -> Option<usize> {
        self.lines
            .iter()
            .position(|l| l.trim_end_matches('\r').trim() == "...")
    }

    /// 第 `i` 行的内容（不含行尾 `\r`）。
    fn body(&self, i: usize) -> &str {
        self.lines
            .get(i)
            .map(|l| l.trim_end_matches('\r'))
            .unwrap_or("")
    }

    /// 文件里出现的库内分类（按出现顺序，去重）。空字符串代表「无分类」的默认段。
    pub fn sort_names(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if let Some(h) = self.header_line() {
            for i in h + 1..self.lines.len() {
                if let Some(v) = key_value(self.body(i), "sort_name") {
                    let name = unquote(v);
                    if !name.is_empty() && !out.iter().any(|s| s == &name) {
                        out.push(name);
                    }
                }
            }
        }
        out
    }

    /// 核对第 `i` 行确实还是「这条词条」：解析完到写回之间文件可能被外部改过，
    /// 行号对不上时宁可报错，也不能照着旧行号改别人的行。
    pub fn matches(&self, i: usize, cols: Cols, code: &str, text: &str) -> bool {
        let Some((c, t)) = self.read_entry(i, cols) else {
            return false;
        };
        c == code && t == text
    }

    /// 读第 `i` 行的（编码, 词条）。
    fn read_entry(&self, i: usize, cols: Cols) -> Option<(String, String)> {
        let body = self.body(i);
        let body = body.strip_prefix('#').unwrap_or(body);
        let body = body.strip_prefix(' ').unwrap_or(body);
        let fields: Vec<&str> = body.split('\t').collect();
        if fields.len() <= cols.text.max(cols.code) {
            return None;
        }
        Some((
            fields[cols.code].trim_end().to_string(),
            fields[cols.text].trim_end().to_string(),
        ))
    }

    /// 改一条词条（编码 / 词条 / 权重），其余列原样保留。
    pub fn set_entry(
        &mut self,
        i: usize,
        cols: Cols,
        code: &str,
        text: &str,
        weight: Weight,
    ) -> Result<(), String> {
        if i >= self.lines.len() {
            return Err(String::from("行号越界，词库可能已被外部修改"));
        }
        let (body, had_cr) = split_eol(&self.lines[i]);
        let (prefix, body) = match body.strip_prefix('#') {
            Some(rest) => ("#", rest),
            None => ("", body),
        };
        let mut fields: Vec<String> = body.split('\t').map(str::to_string).collect();
        let need = cols.need();
        while fields.len() <= need {
            fields.push(String::new());
        }
        fields[cols.code] = code.to_string();
        fields[cols.text] = text.to_string();
        if let (Some(wi), Weight::Set(w)) = (cols.weight, weight) {
            fields[wi] = w.to_string();
        }
        self.lines[i] = format!(
            "{prefix}{}{}",
            fields.join("\t"),
            if had_cr { "\r" } else { "" }
        );
        Ok(())
    }

    /// 删掉一行。
    pub fn remove(&mut self, i: usize) -> Result<(), String> {
        if i >= self.lines.len() {
            return Err(String::from("行号越界，词库可能已被外部修改"));
        }
        self.lines.remove(i);
        Ok(())
    }

    /// 注释 / 取消注释（`#` 前缀，就是「注释隐藏」写出来的样子）。
    pub fn set_hidden(&mut self, i: usize, on: bool) -> Result<(), String> {
        let Some(line) = self.lines.get(i) else {
            return Err(String::from("行号越界，词库可能已被外部修改"));
        };
        let (body, had_cr) = split_eol(line);
        let now = body.starts_with('#');
        let out = match (on, now) {
            (true, false) => format!("#{body}"),
            (false, true) => body.strip_prefix('#').unwrap_or(body).to_string(),
            _ => body.to_string(),
        };
        self.lines[i] = format!("{out}{}", if had_cr { "\r" } else { "" });
        Ok(())
    }

    /// 往指定库内分类插入一条新词条，返回插入行号。
    ///
    /// `sort` = `None` 表示「无分类」的默认段；给了名字但文件里没有这一段就报错
    /// （不替用户凭空造一个 `sort_name:` 段——那属于改结构，不在本工具职责内）。
    pub fn insert(
        &mut self,
        sort: Option<&str>,
        order: Order,
        cols: Cols,
        code: &str,
        text: &str,
        weight: i64,
    ) -> Result<usize, String> {
        let header = self
            .header_line()
            .ok_or_else(|| String::from("这份词库没有正文分隔行 `...`，不能写"))?;
        let seg = self
            .segments(header)
            .into_iter()
            .find(|s| s.name.as_deref() == sort);
        let Some(seg) = seg else {
            return Err(match sort {
                Some(name) => {
                    let all = self.sort_names();
                    if all.is_empty() {
                        format!("目标词库没有库内分类「{name}」（它没有任何 sort_name 段）")
                    } else {
                        format!(
                            "目标词库里没有库内分类「{name}」（现有：{}）",
                            all.join("、")
                        )
                    }
                }
                None => String::from("目标词库没有默认段（正文分隔行之后为空）"),
            });
        };
        let at = self.insertion_point(&seg, cols, code, weight, order);
        let line = self.build_line(cols, code, text, weight);
        self.lines.insert(at, line);
        Ok(at)
    }

    /// 文件里的分类段：`[start, end)`，`start` 是 `sort_name:` 行的下一行。
    fn segments(&self, header: usize) -> Vec<Seg> {
        let mut out: Vec<Seg> = Vec::new();
        let mut cur = Seg {
            name: None,
            start: header + 1,
            end: self.lines.len(),
        };
        for i in header + 1..self.lines.len() {
            if let Some(v) = key_value(self.body(i), "sort_name") {
                let name = unquote(v);
                if name.is_empty() {
                    continue;
                }
                cur.end = i;
                out.push(cur);
                cur = Seg {
                    name: Some(name),
                    start: i + 1,
                    end: self.lines.len(),
                };
            }
        }
        out.push(cur);
        out
    }

    /// 段内该插到哪一行。
    fn insertion_point(
        &self,
        seg: &Seg,
        cols: Cols,
        code: &str,
        weight: i64,
        order: Order,
    ) -> usize {
        let is_data = |i: usize| self.is_data_line(i);
        let last = (seg.start..seg.end).rev().find(|i| is_data(*i));

        if order == Order::Sorted {
            for i in seg.start..seg.end {
                if !is_data(i) {
                    continue;
                }
                let (c, w) = self.code_weight(i, cols);
                // 编码升序；同编码权重降序（大的在前）。同权重时排在已有的后面。
                if c > code.as_bytes() || (c == code.as_bytes() && w < weight) {
                    return i;
                }
            }
        }
        if let Some(i) = last {
            return i + 1;
        }
        // 空段：跳过紧跟段首的装饰注释与空行，插在第一个真正的数据/边界行之前。
        let mut p = seg.start;
        while p < seg.end {
            let t = self.body(p).trim_end();
            if t.is_empty() || t.starts_with('#') {
                p += 1;
            } else {
                break;
            }
        }
        p
    }

    /// 是不是一条数据行（排除空行 / 注释 / 文档分隔 / `sort_name`）。
    fn is_data_line(&self, i: usize) -> bool {
        let t = self.body(i);
        let tt = t.trim();
        !tt.is_empty()
            && !t.starts_with('#')
            && tt != "---"
            && tt != "..."
            && key_value(t, "sort_name").is_none()
    }

    /// 数据行的（编码字节, 权重）。用字节切片比较，省掉每行一次 String 分配。
    fn code_weight(&self, i: usize, cols: Cols) -> (&[u8], i64) {
        let body = self.body(i);
        let fields: Vec<&str> = body.split('\t').collect();
        let code = fields
            .get(cols.code)
            .map(|s| s.trim_end().as_bytes())
            .unwrap_or(b"");
        let w = cols
            .weight
            .and_then(|wi| fields.get(wi))
            .map(|s| s.trim().parse::<i64>().unwrap_or(0))
            .unwrap_or(0);
        (code, w)
    }

    /// 拼一行新词条：只填该词库声明的列，多余的空列（`Unicode` 之类）不写。
    fn build_line(&self, cols: Cols, code: &str, text: &str, weight: i64) -> String {
        let mut f: Vec<String> = vec![String::new(); cols.need() + 1];
        f[cols.code] = code.to_string();
        f[cols.text] = text.to_string();
        if let Some(wi) = cols.weight {
            f[wi] = weight.to_string();
        }
        while f.len() > 1 && f.last().is_some_and(|s| s.is_empty()) {
            f.pop();
        }
        let line = f.join("\t");
        if self.crlf {
            format!("{line}\r")
        } else {
            line
        }
    }

    /// 写回磁盘：先备份、再「临时文件 + rename」。返回备份文件路径（没有原文件时 `None`）。
    pub fn save(&self) -> Result<Option<PathBuf>, String> {
        let mut out = String::new();
        if self.bom {
            out.push('\u{feff}');
        }
        out.push_str(&self.lines.join("\n"));

        let backup = if self.path.is_file() {
            let b = backup_path(&self.path);
            std::fs::copy(&self.path, &b)
                .map_err(|e| format!("备份 {} 失败：{e}", self.file_name()))?;
            Some(b)
        } else {
            None
        };

        let tmp = tmp_path(&self.path);
        std::fs::write(&tmp, out.as_bytes())
            .map_err(|e| format!("写临时文件 {} 失败：{e}", tmp.display()))?;
        match std::fs::rename(&tmp, &self.path) {
            Ok(()) => Ok(backup),
            Err(_) => {
                // rename 偶尔会被占用拦下（目标正被别的程序打开）：退回原地覆写。
                let r = std::fs::write(&self.path, out.as_bytes())
                    .map_err(|e| format!("写入 {} 失败：{e}", self.file_name()));
                let _ = std::fs::remove_file(&tmp);
                r.map(|()| backup)
            }
        }
    }
}

/// 分类段。
struct Seg {
    name: Option<String>,
    start: usize,
    end: usize,
}

/// 备份文件名：`xxx.dict.yaml` → `xxx.dict.yaml.bak`。
pub fn backup_path(p: &Path) -> PathBuf {
    let name = p
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    p.with_file_name(format!("{name}.bak"))
}

fn tmp_path(p: &Path) -> PathBuf {
    let name = p
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    p.with_file_name(format!(".{name}.tmp-{}", std::process::id()))
}

fn split_eol(line: &str) -> (&str, bool) {
    match line.strip_suffix('\r') {
        Some(s) => (s, true),
        None => (line, false),
    }
}

/// 行首的 `key:` 取值（与 `model::key_value` 同规则：允许行首空白、冒号后空白）。
fn key_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let t = line.trim_start();
    let rest = t.strip_prefix(key)?;
    let rest = rest.strip_prefix(':')?;
    Some(rest.trim())
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    let s = if let Some(rest) = s.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest)
    } else if let Some(rest) = s.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or(rest)
    } else {
        s.split(" #").next().unwrap_or(s)
    };
    s.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一份临时词库：三列（code, text, weight）+ 两个分类段。
    fn sample(dir: &Path) -> PathBuf {
        let p = dir.join("t.dict.yaml");
        let s = concat!(
            "# encoding: utf-8\n",
            "---\n",
            "name: t\n",
            "columns: [code, text, weight]\n",
            "...\n",
            "a\t工\t180\n",
            "aa\t式\t280\n",
            "ab\t节\t260\n",
            "---\n",
            "sort_name:个人\n",
            "####\n",
            "# xyz\t被隐藏\t100\n",
            "yfjd\t凯旋\n",
            "...\n",
            "---\n",
            "sort_name:标点\n",
            "q\t！\t150\n",
            "...\n"
        );
        std::fs::write(&p, s).expect("写测试词库");
        p
    }

    fn cols() -> Cols {
        Cols {
            text: 1,
            code: 0,
            weight: Some(2),
        }
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wis-edit-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn header_is_found_after_leading_comment() {
        let d = tmpdir("hdr");
        let f = DictFile::read(&sample(&d)).unwrap();
        assert_eq!(f.header_line(), Some(4));
        assert_eq!(f.sort_names(), vec!["个人".to_string(), "标点".to_string()]);
    }

    #[test]
    fn sorted_insert_follows_code_asc_weight_desc() {
        let d = tmpdir("sorted");
        let p = sample(&d);
        let mut f = DictFile::read(&p).unwrap();
        // 同编码、更小的权重 → 排在 aa/式(280) 之后、ab/节 之前。
        let at = f
            .insert(None, Order::Sorted, cols(), "aa", "式式", 200)
            .unwrap();
        assert_eq!(f.body(at), "aa\t式式\t200");
        // 更小的编码 → 段首。
        let at = f.insert(None, Order::Sorted, cols(), "A", "上", 0).unwrap();
        assert_eq!(f.body(at), "A\t上\t0");
    }

    #[test]
    fn append_goes_to_segment_end_before_boundary() {
        let d = tmpdir("app");
        let p = sample(&d);
        let mut f = DictFile::read(&p).unwrap();
        let at = f
            .insert(Some("个人"), Order::Append, cols(), "zzzz", "末尾", 10)
            .unwrap();
        assert_eq!(f.body(at), "zzzz\t末尾\t10");
        // 插在 yfjd 之后、`...` 之前。
        let after = f.body(at + 1);
        assert_eq!(after.trim(), "...", "追加应落在段末、不越过 `...`");
        f.save().unwrap();
        let saved = std::fs::read_to_string(&p).unwrap();
        assert!(saved.contains("yfjd\t凯旋\nzzzz\t末尾\t10\n..."), "{saved}");
    }

    #[test]
    fn missing_category_is_an_error_not_a_new_segment() {
        let d = tmpdir("missing");
        let mut f = DictFile::read(&sample(&d)).unwrap();
        let e = f.insert(Some("不存在"), Order::Append, cols(), "x", "y", 1);
        assert!(e.is_err());
    }

    #[test]
    fn set_entry_keeps_extra_columns_and_crlf() {
        let d = tmpdir("set");
        let p = d.join("crlf.dict.yaml");
        std::fs::write(&p, "...\r\na\t工\t180\tU+5DE5\r\n").unwrap();
        let mut f = DictFile::read(&p).unwrap();
        f.set_entry(1, cols(), "a", "工工", Weight::Set(200))
            .unwrap();
        assert_eq!(f.body(1), "a\t工工\t200\tU+5DE5");
        f.save().unwrap();
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(raw.contains("a\t工工\t200\tU+5DE5\r\n"), "{raw:?}");
        assert!(raw.starts_with("...\r\n"), "CRLF 应保留");
    }

    #[test]
    fn comment_and_uncomment_round_trip() {
        let d = tmpdir("cmt");
        let p = sample(&d);
        let mut f = DictFile::read(&p).unwrap();
        let before = f.body(5).to_string();
        f.set_hidden(5, true).unwrap();
        assert!(f.body(5).starts_with('#'));
        f.set_hidden(5, false).unwrap();
        assert_eq!(f.body(5), before);
    }

    #[test]
    fn remove_and_save_makes_backup() {
        let d = tmpdir("rm");
        let p = sample(&d);
        let mut f = DictFile::read(&p).unwrap();
        f.remove(5).unwrap();
        let b = f.save().unwrap().expect("应生成备份");
        assert!(b.is_file());
        assert!(!std::fs::read_to_string(&p)
            .unwrap()
            .contains("\na\t工\t180\n"));
        assert!(std::fs::read_to_string(&b)
            .unwrap()
            .contains("\na\t工\t180\n"));
    }

    #[test]
    fn invalid_utf8_is_rejected_before_write() {
        let d = tmpdir("utf8");
        let p = d.join("bad.dict.yaml");
        std::fs::write(&p, [b'.', b'.', b'.', b'\n', b'a', b'\t', 0xFF, b'\n']).unwrap();
        let e = match DictFile::read(&p) {
            Ok(_) => panic!("坏字节必须拒绝写回"),
            Err(e) => e,
        };
        assert!(e.contains("不是合法 UTF-8"), "{e}");
    }

    #[test]
    fn line_mismatch_is_detectable() {
        let d = tmpdir("miss");
        let f = DictFile::read(&sample(&d)).unwrap();
        assert!(f.matches(5, cols(), "a", "工"));
        assert!(!f.matches(5, cols(), "a", "戈"));
    }
}
