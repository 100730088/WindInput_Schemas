//! WindInput 方案文件（`<id>.schema.toml`）与词库文件（`*.dict.yaml`）的解析。
//!
//! 设计取向：**只读、宽松**。方案文件通常由人手写、带大量注释与几十个与本工具无关的
//! 段（`[engine.codetable]`、`[punct.custom_mappings]`、`[[encoder.rules]]` …），所以
//! 不用 serde 做严格结构映射（一个字段类型写歪就整份解析失败），而是把 TOML 解析成
//! `toml::Value` 后按需取键；词库头部同理，只认 `columns:`，其余键一律跳过。
//!
//! 词库正文的规则照抄 WindInput 自己的解析器（见使用文档「词库文件（.dict.yaml）」）：
//! - 正文起点是首个**恰好等于** `...` 的行；找不到就按零条目处理。
//! - 只剥行尾空白，保留行首（全角空格也是词条的一部分）。
//! - `# no comment` 整行命中后，其后的 `#` 行按数据解析。
//! - `columns` 只认 `text` / `code` / `weight`，缺失时退回「第 1 列词条、第 2 列编码、
//!   第 3 列权重」的启发式（权重恒取第 3 列）。
//!
//! 除「读」之外，这里还给每条词条记下它在源文件里的**行号**与**是否被 `#` 注释掉**——
//! 写回（[`crate::edit`]）靠这两项定位要改的那一行，浏览界面靠后者做「显示注释词条」。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::encoder;

// ---------------------------------------------------------------------------
// 方案
// ---------------------------------------------------------------------------

/// 一份 `*.schema.toml` 的解析结果。
#[derive(Debug, Clone, Default)]
pub struct SchemaInfo {
    /// 方案文件本身。
    pub path: PathBuf,
    pub id: String,
    pub name: String,
    pub engine_type: String,
    /// 文件里是否真的出现了 `[[dictionaries]]` 段（混输方案没有）。
    pub has_dict_section: bool,
    pub dicts: Vec<DictMeta>,
    /// `[encoder]` 词组编码规则；缺段时为空配置。
    pub encoder: encoder::Config,
    pub warnings: Vec<String>,
}

impl SchemaInfo {
    pub fn file_name(&self) -> String {
        file_name_of(&self.path)
    }
}

/// 方案里声明的（或被目录扫描出来的）一张词库。
#[derive(Debug, Clone, Default)]
pub struct DictMeta {
    /// 列表选中用的唯一键：声明的词库用 `id`，目录扫描出的用 `dir:<相对路径>`。
    pub key: String,
    /// `[[dictionaries]].id`；目录扫描出的为 `dir:<相对路径>`。
    pub id: String,
    /// `[[dictionaries]].label`（UI 显示名，可能为空）。
    pub label: String,
    pub description: String,
    /// 方案文件里写的相对路径（原样保留，便于展示）。
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub exists: bool,
    /// `rime_codetable` / `rime_pinyin` / `english`。
    pub kind: String,
    /// 主词库（`default = true`）。
    pub is_default: bool,
    pub default_enabled: bool,
    pub enabled: Option<bool>,
    pub base_order: i64,
    pub default_weight: Option<i64>,
    /// 由 `[[dictionary_dirs]]` 自动登记（方案里没有手写声明）。
    pub auto: bool,
    /// 词库 YAML 头部 `name:`。
    pub head_name: String,
    pub head_version: String,
}

impl DictMeta {
    /// 词库名：优先 YAML 头部的 `name:`，其次方案里的 `label`，最后文件名。
    pub fn dict_name(&self) -> String {
        if !self.head_name.trim().is_empty() {
            return self.head_name.trim().to_string();
        }
        if !self.label.trim().is_empty() {
            return self.label.trim().to_string();
        }
        self.file_stem()
    }

    pub fn file_name(&self) -> String {
        file_name_of(&self.abs_path)
    }

    /// 去掉 `.dict.yaml` / `.yaml` 的骨架名，给缺 `name:` 的词库兜底。
    pub fn file_stem(&self) -> String {
        let f = self.file_name();
        let stem = f
            .strip_suffix(".dict.yaml")
            .or_else(|| f.strip_suffix(".dict.yml"))
            .or_else(|| f.strip_suffix(".yaml"))
            .or_else(|| f.strip_suffix(".yml"))
            .unwrap_or(&f);
        stem.to_string()
    }

    /// 生效的启用状态（`enabled` > `default_enabled` > 主词库恒启用）。
    pub fn is_enabled(&self) -> bool {
        if let Some(e) = self.enabled {
            return e;
        }
        if self.is_default {
            return true;
        }
        self.default_enabled
    }
}

/// 读取并解析方案文件。`path` 可以是任意 `.toml`，但按 WindInput 约定应叫
/// `<方案ID>.schema.toml`。
pub fn load_schema(path: &Path) -> Result<SchemaInfo, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("读取方案文件失败：{}（{e}）", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim_start_matches('\u{feff}');
    let root: toml::Value =
        toml::from_str(text).map_err(|e| format!("方案文件不是合法的 TOML：{e}"))?;

    let base_dir = path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));

    let mut info = SchemaInfo {
        path: path.to_path_buf(),
        ..Default::default()
    };

    if let Some(meta) = root.get("schema") {
        info.id = get_str(meta, "id").unwrap_or_default();
        info.name = get_str(meta, "name").unwrap_or_default();
    }
    if info.id.trim().is_empty() {
        // 方案 ID 必须与文件名前缀一致；缺 `id` 时按文件名兜底。
        info.id = file_name_of(path)
            .strip_suffix(".schema.toml")
            .unwrap_or_default()
            .to_string();
    }
    if let Some(engine) = root.get("engine") {
        info.engine_type = get_str(engine, "type").unwrap_or_default();
    }
    info.encoder = encoder::Config::parse(root.get("encoder"));

    // —— [[dictionaries]] ——
    if let Some(arr) = root.get("dictionaries").and_then(|v| v.as_array()) {
        info.has_dict_section = true;
        for (i, item) in arr.iter().enumerate() {
            let rel = get_str(item, "path").unwrap_or_default();

            let mut m = DictMeta {
                id: get_str(item, "id").unwrap_or_else(|| format!("dict_{}", i + 1)),
                label: get_str(item, "label").unwrap_or_default(),
                description: get_str(item, "description").unwrap_or_default(),
                rel_path: rel.clone(),
                kind: get_str(item, "type").unwrap_or_default(),
                is_default: get_bool(item, "default").unwrap_or(false),
                default_enabled: get_bool(item, "default_enabled").unwrap_or(false),
                enabled: get_bool(item, "enabled"),
                base_order: get_integer(item, "base_order").unwrap_or(0),
                default_weight: get_integer(item, "default_weight"),
                auto: false,
                ..Default::default()
            };
            if m.kind.trim().is_empty() {
                m.kind = "rime_codetable".into();
            }
            m.key = format!("d:{}", m.id);
            m.abs_path = resolve(&base_dir, &rel);
            m.exists = m.abs_path.is_file();
            let head = read_dict_head(&m.abs_path);
            m.head_name = head.name;
            m.head_version = head.version;
            if rel.trim().is_empty() {
                info.warnings.push(format!("词库 `{}` 没写 path", m.id));
            } else if !m.exists {
                info.warnings
                    .push(format!("词库文件不存在：{}", m.abs_path.display()));
            }
            info.dicts.push(m);
        }
    }

    // —— [[dictionary_dirs]]：目录里的 *.dict.yaml 自动登记为扩展词库 ——
    if let Some(arr) = root.get("dictionary_dirs").and_then(|v| v.as_array()) {
        let mut seen: HashSet<PathBuf> =
            info.dicts.iter().map(|d| normalize(&d.abs_path)).collect();

        for dir in arr {
            let rel_dir = get_str(dir, "path").unwrap_or_default();
            if rel_dir.trim().is_empty() {
                continue;
            }
            let kind = get_str(dir, "type")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "rime_codetable".into());
            let abs_dir = resolve(&base_dir, &rel_dir);
            let entries = match std::fs::read_dir(&abs_dir) {
                Ok(it) => it,
                Err(_) => {
                    info.warnings
                        .push(format!("扩展词库目录不存在：{}", abs_dir.display()));
                    continue;
                }
            };

            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .filter(|p| {
                    let n = file_name_of(p).to_ascii_lowercase();
                    n.ends_with(".dict.yaml") || n.ends_with(".dict.yml")
                })
                .collect();
            files.sort();

            for file in files {
                if !seen.insert(normalize(&file)) {
                    // 方案里已手写声明（或另一个目录里已扫到）的同一文件，跳过。
                    continue;
                }
                let name = file_name_of(&file);
                let rel = format!("{}/{}", rel_dir.trim_end_matches(['/', '\\']), name);
                let head = read_dict_head(&file);
                let stem = name
                    .strip_suffix(".dict.yaml")
                    .or_else(|| name.strip_suffix(".dict.yml"))
                    .unwrap_or(&name)
                    .to_string();
                info.dicts.push(DictMeta {
                    key: format!("dir:{}", rel),
                    id: format!("dir:{}", rel),
                    label: stem,
                    description: String::new(),
                    rel_path: rel,
                    abs_path: file.clone(),
                    exists: true,
                    kind: kind.clone(),
                    is_default: false,
                    default_enabled: false,
                    enabled: None,
                    base_order: 0,
                    default_weight: None,
                    auto: true,
                    head_name: head.name,
                    head_version: head.version,
                });
            }
        }
    }

    Ok(info)
}

// ---------------------------------------------------------------------------
// 词库
// ---------------------------------------------------------------------------

/// 词库头部里被本工具用到的两个字段（正文解析时会再取一次 `columns`）。
#[derive(Debug, Clone, Default)]
pub struct DictHead {
    pub name: String,
    pub version: String,
}

/// 一条词条。
#[derive(Debug, Clone, Default)]
pub struct Entry {
    pub text: String,
    pub code: String,
    /// 词库没有 weight 列时为 `None`（与「有列但写 0」区分开）。
    pub weight: Option<i64>,
    /// 所属「库内分类」在 [`DictContent::sort_names`] 里的下标；[`NO_SORT`] = 不在任何分类段。
    pub sort: u32,
    /// 这一行在源文件里的行号（0 基，按 `\n` 切分；CRLF 的 `\r` 留在行尾）。
    ///
    /// 写回时按它定位，所以解析完到写回之间文件不能被别人改——写回前会再核对一遍。
    pub line: usize,
    /// 被 `#` 注释掉的词条（本工具的「注释隐藏」写出来的那种）。
    /// 默认不显示，只有打开「显示注释词条」时才出现在表格里。
    pub commented: bool,
}

/// 不在任何 `sort_name:` 分类段里的词条，`Entry::sort` 用这个值。
pub const NO_SORT: u32 = u32::MAX;

#[derive(Debug, Clone, Default)]
pub struct DictContent {
    pub name: String,
    pub version: String,
    pub columns: Vec<String>,
    /// 全部词条，**含**被注释掉的那些（`Entry::commented`）。
    pub entries: Vec<Entry>,
    /// 其中没被注释的条数（左列 / 明细里显示的就是它）。
    pub active: usize,
    /// 不同编码的数量（只算未注释的）。
    pub unique_codes: usize,
    /// 权重为 0 的词条数（没配 `default_weight` 时这些词在权重模式下会沉底）。
    pub zero_weight: usize,
    /// 被跳过的行数（列数不足 / 空词条）。
    pub skipped: usize,
    /// 走的是「无 columns」启发式。
    pub guessed_columns: bool,
    /// 库内分类（`---` 分隔的 `sort_name:` 段）名字，按出现顺序去重。
    pub sort_names: Vec<String>,
    /// 解析出的列下标：写回时按它把改过的词条拼回一行。
    pub text_col: usize,
    pub code_col: usize,
    pub weight_col: Option<usize>,
}

impl DictContent {
    pub fn has_weight(&self) -> bool {
        self.weight_col.is_some()
    }

    /// 被注释隐藏的条数。
    pub fn commented_len(&self) -> usize {
        self.entries.len() - self.active
    }

    /// 词条所属的库内分类名；没有分类时是空串。
    pub fn sort_name_of(&self, sort: u32) -> &str {
        if sort == NO_SORT {
            return "";
        }
        self.sort_names
            .get(sort as usize)
            .map(|s| s.as_str())
            .unwrap_or("")
    }
}

/// 只读文件头部（首个 `...` 行之前），够拿 `name:` / `version:` 就行——
/// 词库正文动辄几 MB，为了列表里显示一个名字把整份文件读进来不划算。
pub fn read_dict_head(path: &Path) -> DictHead {
    use std::io::Read;

    let mut out: Vec<u8> = Vec::new();
    if let Ok(mut f) = std::fs::File::open(path) {
        let mut buf = [0u8; 8192];
        while out.len() < 64 * 1024 {
            match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    out.extend_from_slice(&buf[..n]);
                    if contains_sep(&out) {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }
    if out.is_empty() {
        return DictHead::default();
    }
    let text = String::from_utf8_lossy(&out);
    let text = text.trim_start_matches('\u{feff}');
    let mut head = DictHead::default();
    for line in text.lines() {
        let t = line.trim();
        if t == "..." {
            break;
        }
        if let Some(v) = key_value(line, "name") {
            head.name = unquote(v);
        } else if let Some(v) = key_value(line, "version") {
            head.version = unquote(v);
        }
    }
    head
}

/// 完整解析一份词库文件。
pub fn load_dict(meta: &DictMeta) -> Result<DictContent, String> {
    let bytes = std::fs::read(&meta.abs_path)
        .map_err(|e| format!("读取词库失败：{}（{e}）", meta.abs_path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim_start_matches('\u{feff}');

    let mut content = DictContent::default();
    let mut columns: Vec<String> = Vec::new();
    let mut in_header = true;
    let mut sep_found = false;
    let mut block_columns = false;
    // 正文行（`(行号, 内容)`）与逐行对应的库内分类下标。
    let mut body: Vec<(usize, &str)> = Vec::new();
    let mut body_sort: Vec<u32> = Vec::new();
    // `#` 开头的行里「疑似被注释掉的词条」，列下标定下来之后才解析。
    let mut hidden: Vec<(usize, &str)> = Vec::new();
    let mut cur_sort = NO_SORT;
    let mut no_comment = false;

    for (li, line) in text.lines().enumerate() {
        if in_header {
            let t = line.trim();
            if t == "..." {
                in_header = false;
                sep_found = true;
                block_columns = false;
                continue;
            }
            if block_columns {
                // 块序列写法：columns:\n  - text\n  - code
                if let Some(item) = t.strip_prefix('-') {
                    columns.push(unquote(item.trim()));
                    continue;
                }
                block_columns = false;
            }
            if let Some(v) = key_value(line, "name") {
                content.name = unquote(v);
            } else if let Some(v) = key_value(line, "version") {
                content.version = unquote(v);
            } else if let Some(v) = key_value(line, "columns") {
                let v = v.trim();
                if let Some(rest) = v.strip_prefix('[') {
                    let rest = rest.split(']').next().unwrap_or(rest);
                    columns = rest
                        .split(',')
                        .map(|s| unquote(s.trim()))
                        .filter(|s| !s.is_empty())
                        .collect();
                } else if v.is_empty() {
                    block_columns = true;
                }
            }
            continue;
        }

        let t = line.trim_end();
        if t.trim() == "# no comment" {
            no_comment = true;
            continue;
        }
        if t.trim().is_empty() {
            continue;
        }
        if !no_comment && t.starts_with('#') {
            // 注释行：`#` 后面若还是一条「编码/词条/权重」形状的数据，就当作被隐藏的词条
            // 收下来（「显示注释词条」用）。普通说明文字在这里被 `looks_like_code` 挡掉。
            if let Some(rest) = t.strip_prefix('#') {
                let rest = rest.strip_prefix(' ').unwrap_or(rest);
                hidden.push((li, rest));
            }
            continue;
        }
        // `---` / `...` 是段分隔（YAML 文档边界），本身不是词条。
        if t.trim() == "---" || t.trim() == "..." {
            continue;
        }
        // `sort_name:个人` / `sort_name: 个人`：给这一行之后的词条打上库内分类。
        if let Some(v) = key_value(t, "sort_name") {
            let name = unquote(v);
            if !name.is_empty() {
                cur_sort = match content.sort_names.iter().position(|s| s == &name) {
                    Some(i) => i as u32,
                    None => {
                        content.sort_names.push(name);
                        (content.sort_names.len() - 1) as u32
                    }
                };
            }
            continue;
        }
        body.push((li, t));
        body_sort.push(cur_sort);
    }

    if !sep_found {
        return Err(format!(
            "找不到正文分隔行 `...`——这份词库按 0 条解析（{}）",
            meta.file_name()
        ));
    }

    content.columns = columns.clone();
    let body_strs: Vec<&str> = body.iter().map(|(_, l)| *l).collect();
    let idx = resolve_columns(&columns, &body_strs);
    content.guessed_columns = idx.guessed;
    content.text_col = idx.text;
    content.code_col = idx.code;
    content.weight_col = idx.weight;

    // 编码去重直接在 &str 上做，不复制字符串。
    let mut codes: HashSet<&str> = HashSet::with_capacity(body.len());

    content.entries.reserve(body.len());
    for ((li, line), sort) in body.iter().zip(body_sort.iter()) {
        let Some(e) = parse_entry(line, &idx, *sort, *li, false) else {
            content.skipped += 1;
            continue;
        };
        if e.weight == Some(0) {
            content.zero_weight += 1;
        }
        if let Some(f) = line.split('\t').nth(idx.code) {
            // 用 64 位哈希粗算「不同编码数」，几十万条也不会因此慢下来。
            codes.insert(f.trim_end());
        }
        content.active += 1;
        content.entries.push(e);
    }

    // 被注释掉的词条：只认「编码列看起来真的像编码」的行，免得把普通注释里的
    // 制表符当成分隔（`# 2026-09-22 改成 xxx` 这类）。
    for (li, line) in hidden {
        if let Some(e) = parse_entry(line, &idx, NO_SORT, li, true) {
            if looks_like_code(&e.code) {
                content.entries.push(e);
            }
        }
    }
    // 注释行的分类归属不明（`#` 行自己不带 sort_name），按所在段补上：
    // 取「这一行之前最后一个 sort_name」——上面的循环里 hidden 没有记录分类，这里重扫。
    fix_hidden_sorts(&mut content, text);

    content.unique_codes = codes.len();
    Ok(content)
}

/// 给被注释的词条补上库内分类：重扫一遍源文件，记下每个 `sort_name:` 出现的行号，
/// 再看词条行落在哪个区间里。
fn fix_hidden_sorts(content: &mut DictContent, text: &str) {
    if content.sort_names.is_empty() {
        return;
    }
    // `(行号, 分类下标)`，按行号升序。
    let mut marks: Vec<(usize, u32)> = Vec::new();
    for (li, line) in text.lines().enumerate() {
        if let Some(v) = key_value(line.trim_end(), "sort_name") {
            let name = unquote(v);
            if let Some(i) = content.sort_names.iter().position(|s| s == &name) {
                marks.push((li, i as u32));
            }
        }
    }
    if marks.is_empty() {
        return;
    }
    marks.sort_by_key(|(li, _)| *li);
    for e in content.entries.iter_mut().filter(|e| e.commented) {
        let hit = marks
            .iter()
            .rev()
            .find(|(li, _)| *li < e.line)
            .map(|(_, s)| *s);
        if let Some(s) = hit {
            e.sort = s;
        }
    }
}

/// 把一行正文拆成词条（列数不足 / 空词条 / 空编码 → `None`）。
fn parse_entry(line: &str, idx: &ColIdx, sort: u32, li: usize, commented: bool) -> Option<Entry> {
    let fields: Vec<&str> = line.split('\t').collect();
    // 词条/编码两列必须有；权重列允许整行省略（WindInput 会退到 default_weight）。
    let need = idx.text.max(idx.code);
    if fields.len() <= need {
        return None;
    }
    let text = fields[idx.text].trim_end();
    let code = fields[idx.code].trim_end();
    if text.trim().is_empty() || code.trim().is_empty() {
        return None;
    }
    let weight = idx
        .weight
        .filter(|i| *i < fields.len())
        .map(|i| parse_weight(fields[i]));
    Some(Entry {
        text: text.to_string(),
        code: code.to_string(),
        weight,
        sort,
        line: li,
        commented,
    })
}

// ---------------------------------------------------------------------------
// 内部小工具
// ---------------------------------------------------------------------------

struct ColIdx {
    text: usize,
    code: usize,
    weight: Option<usize>,
    guessed: bool,
}

/// `columns` 声明优先；没写就按 WindInput 的启发式投票猜列序（权重恒取第 3 列）。
fn resolve_columns(columns: &[String], body: &[&str]) -> ColIdx {
    let find = |name: &str| columns.iter().position(|c| c.eq_ignore_ascii_case(name));
    let text = find("text");
    let code = find("code");
    let weight = find("weight");

    if let (Some(t), Some(c)) = (text, code) {
        return ColIdx {
            text: t,
            code: c,
            weight,
            guessed: false,
        };
    }

    if !columns.is_empty() {
        // 声明了 columns 却缺 text/code：按声明照用，缺的那个退回占位下标。
        let t = text.unwrap_or(0);
        let c = code.unwrap_or(if t == 0 { 1 } else { 0 });
        return ColIdx {
            text: t,
            code: c,
            weight,
            guessed: false,
        };
    }

    // 无 columns：采样最多 200 行投票。
    let ncols = body
        .iter()
        .take(200)
        .map(|l| l.split('\t').count())
        .max()
        .unwrap_or(0);
    let sample: Vec<Vec<&str>> = body
        .iter()
        .take(200)
        .map(|l| l.split('\t').collect())
        .collect();
    let mut code_like: Vec<usize> = Vec::new();
    for col in 0..ncols {
        let vals: Vec<&str> = sample
            .iter()
            .filter_map(|f| f.get(col).copied())
            .filter(|v| !v.trim().is_empty())
            .collect();
        if !vals.is_empty() && vals.iter().all(|v| looks_like_code(v)) {
            code_like.push(col);
        }
    }

    if code_like.len() == 1 {
        let c = code_like[0];
        let t = if c == 0 { 1 } else { 0 };
        ColIdx {
            text: t.min(ncols.saturating_sub(1)),
            code: c,
            weight: (ncols >= 3).then_some(2),
            guessed: true,
        }
    } else {
        ColIdx {
            text: 0,
            code: if ncols >= 2 { 1 } else { 0 },
            weight: (ncols >= 3).then_some(2),
            guessed: true,
        }
    }
}

/// 「像编码」：纯 ASCII，且只由小写字母、数字与码表里少数几个符号组成。
fn looks_like_code(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && s.chars().all(|c| {
            c.is_ascii_lowercase()
                || c.is_ascii_digit()
                || matches!(
                    c,
                    ';' | '/' | '\\' | '.' | ',' | '\'' | '[' | ']' | '=' | '-' | '_'
                )
        })
}

fn parse_weight(s: &str) -> i64 {
    let s = s.trim();
    if s.is_empty() {
        return 0;
    }
    // Rime 的 `50%` 相对权重语法 WindInput 未实现，落到 0。
    s.parse::<i64>().unwrap_or(0)
}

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
        // 无引号：允许行尾注释
        s.split(" #").next().unwrap_or(s)
    };
    s.trim().to_string()
}

fn contains_sep(bytes: &[u8]) -> bool {
    bytes
        .split(|b| *b == b'\n')
        .any(|l| l.strip_suffix(b"\r").unwrap_or(l) == b"...")
}

fn get_str(v: &toml::Value, key: &str) -> Option<String> {
    match v.get(key)? {
        toml::Value::String(s) => Some(s.clone()),
        toml::Value::Integer(i) => Some(i.to_string()),
        toml::Value::Float(f) => Some(f.to_string()),
        toml::Value::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

fn get_bool(v: &toml::Value, key: &str) -> Option<bool> {
    v.get(key).and_then(|x| x.as_bool())
}

fn get_integer(v: &toml::Value, key: &str) -> Option<i64> {
    v.get(key).and_then(|x| x.as_integer())
}

fn resolve(base: &Path, rel: &str) -> PathBuf {
    if rel.trim().is_empty() {
        return base.to_path_buf();
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(rel)
    }
}

fn normalize(p: &Path) -> PathBuf {
    // 只做大小写归一（Windows 大小写不敏感），够用来给「同一文件」去重。
    PathBuf::from(p.to_string_lossy().to_lowercase().replace('\\', "/"))
}

fn file_name_of(p: &Path) -> String {
    p.file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| p.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = r"R:\Temp\schemas\ime_wubi86.schema.toml";

    #[test]
    fn parse_real_schema_and_dicts() {
        let p = Path::new(SCHEMA);
        if !p.exists() {
            eprintln!("跳过：本机没有 {SCHEMA}");
            return;
        }
        let info = load_schema(p).expect("方案应能解析");
        assert_eq!(info.id, "ime_wubi86");
        assert!(!info.dicts.is_empty());
        assert!(info.dicts.iter().filter(|d| d.is_default).count() <= 1);

        for d in &info.dicts {
            if !d.exists {
                eprintln!("{} 缺文件", d.dict_name());
                continue;
            }
            let c = load_dict(d).expect("词库应能解析");
            eprintln!(
                "{:<24} {:<28} {:>7} 条  列={:?} 编码={} 零权重={}",
                d.id,
                d.dict_name(),
                c.entries.len(),
                c.columns,
                c.unique_codes,
                c.zero_weight
            );
            assert!(!c.entries.is_empty(), "{} 解析出 0 条", d.file_name());
            for e in &c.entries {
                assert!(!e.text.is_empty() && !e.code.is_empty());
            }
        }
    }

    #[test]
    fn header_name_is_read() {
        let p = Path::new(SCHEMA);
        if !p.exists() {
            return;
        }
        let info = load_schema(p).unwrap();
        let main = info.dicts.iter().find(|d| d.is_default).unwrap();
        assert_eq!(main.head_name, "Default");
    }

    #[test]
    fn columns_flow_and_block() {
        assert_eq!(unquote("[code, text]"), "[code, text]");
        assert_eq!(unquote("\"wubi\""), "wubi");
        assert_eq!(parse_weight("480"), 480);
        assert_eq!(parse_weight("50%"), 0);
        assert!(looks_like_code("aabg"));
        assert!(!looks_like_code("恭恭敬敬"));
    }
}
