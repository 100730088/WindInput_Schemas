//! WindInput_Schemas —— WindInput 输入法方案 / 词库浏览与检索工具。
//!
//! 顶部是方案文件（`*.schema.toml`）的路径栏；左侧列出方案 `[[dictionaries]]` 引用的
//! 每个词库文件（主标题取词库 YAML 头部 `name:`，副标题是文件名）；右侧是选中词库的
//! 全部词条（虚拟滚动表格，几万行也不卡），支持即时检索、右键复制与**就地编辑**
//! （修改 / 复制到 / 移动到 / 删除 / 注释隐藏，都会先备份成 `.bak` 再写回）。

// 双击启动不要弹控制台黑窗：release 用 Windows GUI 子系统。
// debug 保留控制台，方便 `cargo run` 时看 panic / 调试输出。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// egui 移植后保留了 windui 时代的一部分纯业务辅助（单测仍在用），统一允许 dead_code。
#![allow(dead_code)]

mod edit;
mod model;
mod ui;

use std::cell::{Cell, RefCell, RefMut};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// windui 的 Signal 是 Copy 句柄；egui 里用 Rc<RefCell> 保持 `.get()/.set()` 写法，
/// 这样几百行业务逻辑可以原样保留，不必改成 egui 的状态管理风格。
#[derive(Clone)]
struct Signal<T> {
    inner: Rc<RefCell<T>>,
    ver: Rc<Cell<u64>>,
}

impl<T> Signal<T> {
    fn new(v: T) -> Self {
        Self {
            inner: Rc::new(RefCell::new(v)),
            ver: Rc::new(Cell::new(0)),
        }
    }

    fn get(&self) -> T
    where
        T: Clone,
    {
        self.inner.borrow().clone()
    }

    fn set(&self, v: T) {
        *self.inner.borrow_mut() = v;
        self.ver.set(self.ver.get() + 1);
    }

    fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        f(&self.inner.borrow())
    }

    fn version(&self) -> u64 {
        self.ver.get()
    }

    fn get_mut(&self) -> RefMut<'_, T> {
        self.inner.borrow_mut()
    }

    fn update<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let mut v = self.inner.borrow_mut();
        let r = f(&mut v);
        self.ver.set(self.ver.get() + 1);
        r
    }
}

fn signal<T>(v: T) -> Signal<T> {
    Signal::new(v)
}

/// 写操作收尾时用的轻量上下文：只收集 toast，窗口开关交给 egui App 自己管。
#[derive(Default)]
struct Ctx {
    toasts: Vec<(u8, String)>,
}

impl Ctx {
    fn push(&mut self, kind: u8, msg: impl Into<String>) {
        self.toasts.push((kind, msg.into()));
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.push(0, msg);
    }

    fn toast_ok(&mut self, msg: impl Into<String>) {
        self.push(1, msg);
    }

    fn toast_err(&mut self, msg: impl Into<String>) {
        self.push(2, msg);
    }

    fn take_toasts(&mut self) -> Vec<(u8, String)> {
        std::mem::take(&mut self.toasts)
    }

    // 旧 UI 层用它们关窗；egui 版由 App 自己的布尔开关控制，这里只保留接口兼容。
    fn request_close(&mut self) {}
    fn force_close(&mut self) {}
    fn close_window(&mut self, _key: impl Into<String>) {}
}

/// 表格行底色标记（原 detail_table 模块随 windui 一起移除）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct RowMark {
    dup_code: bool,
}

/// 首次启动默认指向的方案文件（探测不到清风配置时的兜底）。
const DEFAULT_SCHEMA: &str = r"R:\Temp\schemas\ime_wubi86.schema.toml";

/// 加词窗口的稳定 key：确认窗写入成功后要跨窗口关掉它。
const ADD_WINDOW_KEY: &str = "windinput-schemas:add-entry";

/// 左列最上面那行「全部已启用词条」的虚拟 key（不是方案里真实存在的词库）。
const ALL_KEY: &str = "#all:enabled";

/// 「全部注释词条」的虚拟 key：所有词库里被 `#` 注释掉的那些条目合成一张表。
const ALL_COM_KEY: &str = "#all:commented";

// ---------------------------------------------------------------------------
// 状态
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Ui {
    /// 左栏：方案所在文件夹（可手输 / 下拉选自动探测目录 / 浏览按钮选）。
    schema_dir: Signal<String>,
    /// 左栏下拉候选的短标签（弹层行高固定，长路径会折行裁字）。
    dir_opts: Signal<Vec<String>>,
    /// 与 `dir_opts` 同序的真实文件夹路径，选中短标签后据此映射。
    dir_paths: Signal<Vec<String>>,
    /// 右栏：方案文件的短名（去掉 .schema.toml 后缀）。combo 的勾靠 signal 文本 == 选项文本，
    /// 所以这里必须存短名、且 `schema_opts` 也存短名，勾才会出现在当前项上。
    schema_file: Signal<String>,
    /// 右栏下拉候选：当前 `schema_dir` 下的 *.toml 短名（与 `schema_paths` 同序）。
    schema_opts: Signal<Vec<String>>,
    /// 与 `schema_opts` 同序的完整文件名（含 .schema.toml），拼真实路径时用。
    schema_paths: Signal<Vec<String>>,
    /// 当前已成功载入的路径（路径栏失焦时据此判断要不要重新解析）。
    loaded_path: Signal<String>,
    /// 左侧列表数据。
    dicts: Signal<Vec<DictRow>>,
    /// 当前选中词库的 key。
    sel: Signal<String>,
    /// 右侧表格数据（词条 / 编码 / 权重）。
    rows: Signal<Vec<Vec<String>>>,
    /// 与 `rows` 逐行对齐的底色标记（注释行淡红、重码行淡黄）。
    marks: Signal<Vec<RowMark>>,
    /// 右侧表格的选中行（真实行下标）：单击 / ↑↓ / PageUp·Dn 都写它，换视图即清空。
    row_sel: Signal<Option<usize>>,
    /// 搜索框文本。
    query: Signal<String>,
    /// 匹配模式（搜索行的单按钮显示当前模式，点击切换）：0 = 模糊（子串包含），1 = 精确（整串相等）。默认精确。
    mode: Signal<usize>,
    /// 「重复编码」筛选开关：只看在当前视图里编码出现 ≥2 次的词条。
    dup_code: Signal<bool>,
    /// 「重复词条」筛选开关：只看词条（文字）出现 ≥2 次的词条。
    dup_text: Signal<bool>,
    /// 「显示注释词条」开关：把被 `#` 注释掉的词条也列出来（默认隐藏）。
    show_commented: Signal<bool>,
    /// 写回后是否自动重启服务：加词窗与所有确认窗共用同一个勾选状态。
    restart_after: Signal<bool>,
    /// 「重启服务」按钮前的状态点：true = 找到正在运行的 wind_input.exe（绿点）。
    svc_alive: Signal<bool>,
    /// 「重启服务」按钮的悬停提示。
    svc_tip: Signal<String>,
    status: Signal<String>,
    summary: Signal<String>,
    d_title: Signal<String>,
    d_badge: Signal<String>,
    d_sub: Signal<String>,
    d_desc: Signal<String>,
    d_counts: Signal<String>,
    caption: Signal<String>,
    hint: Signal<String>,
    empty: Signal<bool>,
}

impl Ui {
    fn new() -> Self {
        Self {
            schema_dir: signal(String::new()),
            dir_opts: signal(Vec::new()),
            dir_paths: signal(Vec::new()),
            schema_file: signal(String::new()),
            schema_opts: signal(Vec::new()),
            schema_paths: signal(Vec::new()),
            loaded_path: signal(String::new()),
            dicts: signal(Vec::new()),
            sel: signal(String::new()),
            rows: signal(Vec::new()),
            marks: signal(Vec::new()),
            row_sel: signal(None),
            query: signal(String::new()),
            mode: signal(1usize),
            dup_code: signal(false),
            dup_text: signal(false),
            show_commented: signal(false),
            restart_after: signal(true),
            svc_alive: signal(running_wind_input().is_some()),
            svc_tip: signal(String::from(
                "重启 WindInput 服务（等同 `wind_input restart`）\n                 只在正在运行的进程里找 wind_input.exe，服务没在跑就没法重启",
            )),
            status: signal(String::from("就绪")),
            summary: signal(String::new()),
            d_title: signal(String::from("未选择词库")),
            d_badge: signal(String::new()),
            d_sub: signal(String::from("—")),
            d_desc: signal(String::new()),
            d_counts: signal(String::from("—")),
            caption: signal(String::new()),
            hint: signal(String::from("从左侧选择一个词库")),
            empty: signal(true),
        }
    }
}

/// 左侧列表的一行。
#[derive(Clone, PartialEq)]
struct DictRow {
    key: String,
    /// 分组标题行（「启用 / 停用」），只是视觉分隔，不参与选中。
    header: bool,
    /// 方案里是否默认启用——决定它落在哪一组、以及名字左边的状态点。
    enabled: bool,
    /// 词库文件的绝对路径（右键菜单里复制 / 定位 / 打开用）。
    abs_path: PathBuf,
    /// 词库 YAML 头部的 `name:`。
    name: String,
    /// 文件名。
    file_name: String,
    /// 方案里的 `label`（中文显示名，可能为空）。
    label: String,
    /// 词库 YAML 里的 description，左列第二行显示。
    description: String,
    badge: String,
    tooltip: String,
    count: Option<usize>,
    exists: bool,
}

/// 解析结果缓存：切回已看过的词库不再重新解析文件。
#[derive(Default)]
struct Store {
    schema: RefCell<Option<Rc<model::SchemaInfo>>>,
    cache: RefCell<HashMap<String, Rc<model::DictContent>>>,
    current: RefCell<Option<Current>>,
    /// 当前视图的重复项标记（一个视图算一次；表格里重码行要淡黄底，所以不再懒算）。
    dups: RefCell<Option<Rc<DupFlags>>>,
    /// 与 `ui.rows` 一一对应的来源：这一行的词条来自哪个词库的第几条。
    /// 右键菜单的编辑操作靠它定位到具体文件的具体一行。
    targets: RefCell<Vec<(u32, u32)>>,
    /// 正在进行的一次 `wind_input restart`（UI 线程每 150ms 看一眼退没退）。
    restart: RefCell<Option<RestartJob>>,
}

/// 右侧表格当前的数据来源。
#[derive(Clone)]
enum Current {
    /// 单个词库（meta 装箱：DictMeta 比 AllView 的 Rc 大得多，不装箱 clippy 会嫌枚举胖）。
    One(Box<model::DictMeta>, Rc<model::DictContent>),
    /// 「全部已启用词条」：多张词库合并后的视图。
    All(Rc<AllView>),
}

/// 聚合视图里参与合并的一张词库。
struct AllDict {
    content: Rc<model::DictContent>,
    /// 词库名（YAML 头部的 `name:`），给「词条来源」列用。
    name: String,
    /// 在 `SchemaInfo::dicts` 里的下标（编辑时回查 DictMeta 用）。
    idx: u32,
    base_order: i64,
    /// 预格式化的分档文本（几十万行共用一份，避免每行 to_string）。
    base_order_txt: String,
    has_weight: bool,
}

/// 「全部已启用词条」/「全部注释词条」的合并结果。
struct AllView {
    dicts: Vec<AllDict>,
    /// 已排好的 (词库下标, 词条下标)：先 base_order 升序，同档权重降序。
    order: Vec<(u32, u32)>,
    /// true = 「全部注释词条」视图：只留 `#` 注释掉的条目（不管「显示注释词条」开关）。
    only_commented: bool,
}

/// 当前视图里「重复」的标记，按行下标对齐（下标就是右侧表格的行号）：
/// `by_code[i]` = 第 i 行的编码在视图里出现 ≥2 次，`by_text[i]` 同理看词条文字。
///
/// 用行下标而不是字符串集合：筛选时一次 bool 判断，不必逐行做 map 查询 / 小写化。
struct DupFlags {
    by_code: Vec<bool>,
    by_text: Vec<bool>,
}

// ---------------------------------------------------------------------------
// 载入 / 选中 / 筛选
// ---------------------------------------------------------------------------

fn load_path(st: &Rc<Store>, ui: &Ui, raw: &str) -> Result<(), String> {
    let raw = raw.trim().trim_matches('"');
    if raw.is_empty() {
        return Err(String::from("请先填写方案文件路径"));
    }
    let path = Path::new(raw);
    let info = model::load_schema(path)?;

    let dict_total = info.dicts.len();
    let missing = info.dicts.iter().filter(|d| !d.exists).count();

    // —— 概览行 ——
    let mut bits: Vec<String> = Vec::new();
    if !info.name.trim().is_empty() {
        bits.push(info.name.trim().to_string());
    }
    if !info.id.trim().is_empty() {
        bits.push(info.id.trim().to_string());
    }
    if !info.engine_type.trim().is_empty() {
        bits.push(format!("{} 引擎", info.engine_type.trim()));
    }
    bits.push(format!("{dict_total} 个词库"));
    if missing > 0 {
        bits.push(format!("{missing} 个文件缺失"));
    }
    ui.summary.set(bits.join("  ·  "));

    // 换方案：先清缓存，再把每张词库都读一遍——左列一出来就带条数，
    // 最上面那行「全部已启用词条」也是拿这些正文合并出来的。
    st.cache.borrow_mut().clear();
    *st.current.borrow_mut() = None;
    *st.dups.borrow_mut() = None;
    load_all_dicts(st, &info);
    let rows = build_dict_rows(st, &info);
    let parse_failed: Vec<String> = {
        let cache = st.cache.borrow();
        info.dicts
            .iter()
            .filter(|d| d.exists && !cache.contains_key(&d.key))
            .map(|d| d.file_name())
            .collect()
    };
    let loaded = st.cache.borrow().len();

    // 换方案：选区、搜索框与右侧视图全部归零
    ui.query.set(String::new());
    ui.rows.set(Vec::new());
    ui.marks.set(Vec::new());
    ui.empty.set(true);
    ui.sel.set(String::new());
    ui.dicts.set(rows);
    ui.d_title.set(String::from("未选择词库"));
    ui.d_badge.set(String::new());
    ui.d_sub.set(String::from("—"));
    ui.d_desc.set(String::new());
    ui.d_counts.set(String::from("—"));
    ui.hint.set(String::from("从左侧选择一个词库"));

    // 状态栏只留一句「已载入 X」，概览（方案名 / id / 引擎 / 词库数）交给 summary 那一栏。
    let mut status = format!("已载入 {}", info.file_name());
    if !info.warnings.is_empty() {
        status.push_str(&format!("  ·  {}", info.warnings.join("；")));
    }
    if !parse_failed.is_empty() {
        status.push_str(&format!(
            "  ·  {} 个词库解析失败：{}",
            parse_failed.len(),
            parse_failed.join("、")
        ));
    }
    ui.status.set(status);
    update_caption(ui, loaded, dict_total);

    *st.schema.borrow_mut() = Some(Rc::new(info.clone()));
    ui.loaded_path.set(raw.to_string());

    if !info.has_dict_section {
        ui.hint.set(String::from(
            "这份方案没有 [[dictionaries]] 段（混输方案只引用别的方案）",
        ));
        ui.d_counts.set(String::from("—"));
        return Ok(());
    }

    // 启动默认落到「全部已启用词条」（左列第一行）：把已启用词库合成一张表。
    // 一份已启用词库都读不出来时，才退到主词库（`default = true`）/ 第一张能读的。
    let has_enabled = {
        let cache = st.cache.borrow();
        info.dicts
            .iter()
            .any(|d| d.is_enabled() && d.exists && cache.contains_key(&d.key))
    };

    if has_enabled {
        if let Err(e) = select_merged(st, ui, false) {
            ui.hint.set(e.clone());
            ui.status.set(e);
        }
        return Ok(());
    }

    let target = info
        .dicts
        .iter()
        .find(|d| d.is_default && d.exists)
        .or_else(|| info.dicts.iter().find(|d| d.exists))
        .or_else(|| info.dicts.first());

    if let Some(d) = target {
        let key = d.key.clone();
        if let Err(e) = select(st, ui, &key) {
            ui.hint.set(e.clone());
            ui.status.set(e);
        }
    }
    Ok(())
}

/// 把方案里所有存在的词库读进缓存（解析失败的留在外面，左列那行就没有条数）。
fn load_all_dicts(st: &Store, info: &model::SchemaInfo) {
    let mut cache = st.cache.borrow_mut();
    for d in info.dicts.iter().filter(|d| d.exists) {
        if cache.contains_key(&d.key) {
            continue;
        }
        if let Ok(c) = model::load_dict(d) {
            cache.insert(d.key.clone(), Rc::new(c));
        }
    }
}

/// 左列的完整行表：最上面「全部已启用词条」，然后「已启用 / 未启用」两组。
fn build_dict_rows(st: &Store, info: &model::SchemaInfo) -> Vec<DictRow> {
    let cache = st.cache.borrow();
    let entries: Vec<DictRow> = info
        .dicts
        .iter()
        .map(|d| DictRow {
            key: d.key.clone(),
            header: false,
            enabled: d.is_enabled(),
            abs_path: d.abs_path.clone(),
            name: d.dict_name(),
            file_name: d.file_name(),
            label: d.label.clone(),
            description: d.description.clone(),
            badge: if d.is_default {
                String::from("主库")
            } else if d.auto {
                String::from("目录")
            } else {
                String::new()
            },
            tooltip: dict_tooltip(d),
            count: if d.exists {
                cache.get(&d.key).map(|c| c.active)
            } else {
                None
            },
            exists: d.exists,
        })
        .collect();

    // 聚合行：已启用的词库里能解析出来的总条数。
    let n_on = entries.iter().filter(|r| r.enabled).count();
    let total: usize = entries
        .iter()
        .filter(|r| r.enabled)
        .filter_map(|r| r.count)
        .sum();
    // 「全部注释词条」：把所有词库（启用的和没启用的都算）里被 `#` 压掉的条目合起来。
    let (com_dicts, com_total) = entries.iter().fold((0usize, 0usize), |(nd, n), r| {
        let k = cache.get(&r.key).map_or(0, |c| c.commented_len());
        (nd + usize::from(k > 0), n + k)
    });

    let mut rows: Vec<DictRow> = Vec::with_capacity(entries.len() + 4);
    rows.push(all_row(n_on, total));
    rows.push(com_row(com_dicts, com_total));

    // 按「启用 / 停用」分两组，各自保序，组前插一行标题。
    let (on, off): (Vec<DictRow>, Vec<DictRow>) = entries.into_iter().partition(|r| r.enabled);
    if !on.is_empty() {
        rows.push(group_row("on", "已启用", on.len()));
        rows.extend(on);
    }
    if !off.is_empty() {
        rows.push(group_row("off", "未启用", off.len()));
        rows.extend(off);
    }
    rows
}

/// 「全部已启用词条」：左列最上面那个虚拟词库。
fn all_row(n_dicts: usize, total: usize) -> DictRow {
    DictRow {
        key: String::from(ALL_KEY),
        header: false,
        enabled: true,
        abs_path: PathBuf::new(),
        name: String::from("全部已启用词条"),
        file_name: format!("{n_dicts} 个已启用词库"),
        label: String::new(),
        description: format!("{n_dicts} 个已启用词库"),
        badge: String::from("聚合"),
        tooltip: String::from(
            "把所有已启用词库的词条合成一张表，排序为：编码升序 → 词库分档（base_order）升序 → 权重降序",
        ),
        count: Some(total),
        exists: true,
    }
}

/// 「全部注释词条」：紧随「全部已启用词条」的那一行，只看被 `#` 注释掉的条目。
fn com_row(n_dicts: usize, total: usize) -> DictRow {
    DictRow {
        key: String::from(ALL_COM_KEY),
        header: false,
        // 跟聚合行一样「可用」：它只是个视图，不是某张被停用的词库。
        // 左边那个点靠 key 单独配色（见 `sidebar`），别让 `enabled` 把它染灰。
        enabled: true,
        abs_path: PathBuf::new(),
        name: String::from("全部注释词条"),
        file_name: format!("{n_dicts} 个词库有注释条目"),
        label: String::new(),
        description: format!("{n_dicts} 个词库有注释条目"),
        badge: String::from("注释"),
        tooltip: String::from(
            "把所有词库（含未启用的）里被 # 注释掉的词条合成一张表；右键可「取消注释」恢复",
        ),
        count: Some(total),
        exists: true,
    }
}

/// 行的悬停提示：文件名（最上面，先确认是哪份文件）/ 描述 / 分档（base_order）。
///
/// 启用与否不写进来——左边那个绿/灰圆点已经说明了，悬停里再重复一句只会多占一行。
fn dict_tooltip(d: &model::DictMeta) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(3);
    let file = d.file_name();
    if !file.trim().is_empty() {
        lines.push(file);
    }
    let desc = d.description.trim();
    if !desc.is_empty() {
        lines.push(desc.to_string());
    }
    lines.push(format!("base_order（分档） = {}", d.base_order));
    lines.join("\n")
}

/// 左列的分组标题行（`id` 决定它是「已启用」还是「未启用」那一组）。
fn group_row(id: &str, title: &str, n: usize) -> DictRow {
    DictRow {
        key: format!("#group:{id}"),
        header: true,
        enabled: id == "on",
        abs_path: PathBuf::new(),
        name: format!("{title}（{n}）"),
        file_name: String::new(),
        label: String::new(),
        description: String::new(),
        badge: String::new(),
        tooltip: String::new(),
        count: None,
        exists: true,
    }
}

fn select(st: &Rc<Store>, ui: &Ui, key: &str) -> Result<(), String> {
    if key == ALL_KEY {
        return select_merged(st, ui, false);
    }
    if key == ALL_COM_KEY {
        return select_merged(st, ui, true);
    }
    let schema = st
        .schema
        .borrow()
        .clone()
        .ok_or_else(|| String::from("还没有载入方案文件"))?;
    let meta = schema
        .dicts
        .iter()
        .find(|d| d.key == key)
        .cloned()
        .ok_or_else(|| format!("方案里找不到这个词库：{key}"))?;

    if !meta.exists {
        clear_current(st, ui);
        ui.sel.set(meta.key.clone());
        ui.d_title.set(meta.dict_name());
        ui.d_badge.set(String::from("缺失"));
        ui.d_sub.set(format!("{}（文件不存在）", meta.rel_path));
        ui.d_desc.set(meta.description.clone());
        ui.d_counts.set(String::from("—"));
        ui.hint
            .set(format!("词库文件不存在：{}", meta.abs_path.display()));
        return Err(format!("词库文件不存在：{}", meta.abs_path.display()));
    }

    // 注意：不能把 `cache.borrow()` 的守卫留进 else 分支（那里要 borrow_mut）。
    let cached = st.cache.borrow().get(&meta.key).cloned();
    let content = match cached {
        Some(c) => c,
        None => match model::load_dict(&meta) {
            Ok(c) => {
                let c = Rc::new(c);
                st.cache.borrow_mut().insert(meta.key.clone(), c.clone());
                c
            }
            Err(e) => {
                clear_current(st, ui);
                ui.sel.set(meta.key.clone());
                ui.d_title.set(meta.dict_name());
                ui.d_badge.set(String::from("无法解析"));
                ui.d_sub.set(meta.rel_path.clone());
                ui.d_counts.set(String::from("—"));
                ui.hint.set(e.clone());
                return Err(e);
            }
        },
    };

    ui.sel.set(meta.key.clone());
    ui.d_title.set(meta.dict_name());

    let badge = if meta.is_default {
        String::from("主词库")
    } else if meta.auto {
        String::from("目录扫描")
    } else if meta.is_enabled() {
        String::from("扩展词库")
    } else {
        String::from("未启用")
    };
    ui.d_badge.set(badge);

    let mut sub = format!("{}  ·  {}", meta.rel_path, meta.kind);
    if !content.columns.is_empty() {
        sub.push_str(&format!("  ·  列 [{}]", content.columns.join(", ")));
    }
    if !meta.label.trim().is_empty() && meta.label.trim() != meta.dict_name() {
        sub = format!("{}  ·  {sub}", meta.label.trim());
    }
    if let Some(w) = meta.default_weight {
        sub.push_str(&format!("  ·  default_weight = {w}"));
    }
    if meta.base_order != 0 {
        sub.push_str(&format!("  ·  base_order = {}", meta.base_order));
    }
    ui.d_sub.set(sub);
    ui.d_desc.set(meta.description.clone());

    *st.current.borrow_mut() = Some(Current::One(Box::new(meta.clone()), content.clone()));
    *st.dups.borrow_mut() = None;
    apply_filter(st, ui);

    // 左侧行尾补上条数（只算没被注释的）
    let n = content.active;
    let changed = ui
        .dicts
        .with(|v| v.iter().any(|r| r.key == meta.key && r.count != Some(n)));
    if changed {
        ui.dicts.update(|v| {
            if let Some(r) = v.iter_mut().find(|r| r.key == meta.key) {
                r.count = Some(n);
            }
        });
    }
    let total = schema.dicts.len();
    let loaded = st.cache.borrow().len();
    update_caption(ui, loaded, total);
    Ok(())
}

/// 合并视图：`commented == false` → 「全部已启用词条」，`true` → 「全部注释词条」。
///
/// 两份视图只差三件事：挑哪些词库、留哪些条目（在 `apply_filter` 里按 `only_commented`
/// 筛）、以及头部那几句话。排序、行结构、右键编辑全部共用，所以只有一个实现。
fn select_merged(st: &Rc<Store>, ui: &Ui, commented: bool) -> Result<(), String> {
    let schema = st
        .schema
        .borrow()
        .clone()
        .ok_or_else(|| String::from("还没有载入方案文件"))?;

    let mut dicts: Vec<AllDict> = Vec::new();
    for (di, d) in schema.dicts.iter().enumerate() {
        // 「全部注释词条」不挑启用状态：没启用的词库里被注释掉的条目同样值得看一眼。
        if !(d.exists && (commented || d.is_enabled())) {
            continue;
        }
        let content = match st.cache.borrow().get(&d.key).cloned() {
            Some(c) => c,
            None => match model::load_dict(d) {
                Ok(c) => {
                    let c = Rc::new(c);
                    st.cache.borrow_mut().insert(d.key.clone(), c.clone());
                    c
                }
                Err(_) => continue,
            },
        };
        let has_weight = content.has_weight();
        dicts.push(AllDict {
            content,
            name: d.dict_name(),
            idx: di as u32,
            base_order: d.base_order,
            base_order_txt: d.base_order.to_string(),
            has_weight,
        });
    }

    // 默认排序：编码升序 → 词库分档（base_order）升序 → 权重降序。
    // order 里只放 (词库下标, 词条下标)，比较时回正文取编码/权重，不复制字符串。
    let mut order: Vec<(u32, u32)> = Vec::new();
    for (di, d) in dicts.iter().enumerate() {
        order.extend((0..d.content.entries.len()).map(|ei| (di as u32, ei as u32)));
    }
    let weight_of = |di: u32, ei: u32| {
        let d = &dicts[di as usize];
        if d.has_weight {
            d.content.entries[ei as usize].weight.unwrap_or(0)
        } else {
            0
        }
    };
    // 稳定排序：三项都相同时保持词库内原有顺序。
    order.sort_by(|a, b| {
        let ea = &dicts[a.0 as usize].content.entries[a.1 as usize];
        let eb = &dicts[b.0 as usize].content.entries[b.1 as usize];
        ea.code
            .cmp(&eb.code)
            .then(
                dicts[a.0 as usize]
                    .base_order
                    .cmp(&dicts[b.0 as usize].base_order),
            )
            .then(weight_of(b.0, b.1).cmp(&weight_of(a.0, a.1)))
    });

    // 头部那句「合计 N 条」：已启用视图只算未注释的（注释条目默认不上桌），
    // 注释视图只算注释掉的。
    let total = dicts
        .iter()
        .map(|d| {
            if commented {
                d.content.commented_len()
            } else {
                d.content.active
            }
        })
        .sum::<usize>();
    let n_dicts = dicts.len();

    *st.current.borrow_mut() = Some(Current::All(Rc::new(AllView {
        dicts,
        order,
        only_commented: commented,
    })));
    *st.dups.borrow_mut() = None;

    if commented {
        ui.sel.set(String::from(ALL_COM_KEY));
        ui.d_title.set(String::from("全部注释词条"));
        ui.d_badge.set(String::from("注释"));
        ui.d_sub.set(format!(
            "{n_dicts} 个词库  ·  编码升序 → 分档升序 → 权重降序  ·  合计 {} 条",
            fmt_count(total)
        ));
        ui.d_desc.set(String::from(
            "这些条目在词库文件里被 # 注释掉了，不参与输入；右键「取消注释」即可恢复。",
        ));
    } else {
        ui.sel.set(String::from(ALL_KEY));
        ui.d_title.set(String::from("全部已启用词条"));
        ui.d_badge.set(String::from("聚合"));
        ui.d_sub.set(format!(
            "{n_dicts} 个已启用词库  ·  编码升序 → 分档升序 → 权重降序  ·  合计 {} 条",
            fmt_count(total)
        ));
        ui.d_desc.set(String::new());
    }

    apply_filter(st, ui);
    Ok(())
}

/// 清空右侧视图（选中失败 / 文件缺失时，别让上一张词库的内容留在表格里）。
fn clear_current(st: &Store, ui: &Ui) {
    *st.current.borrow_mut() = None;
    *st.dups.borrow_mut() = None;
    ui.rows.set(Vec::new());
    ui.marks.set(Vec::new());
    ui.empty.set(true);
    ui.d_counts.set(String::from("—"));
}

fn update_caption(ui: &Ui, loaded: usize, total: usize) {
    if total == 0 {
        ui.caption.set(String::from("无"));
    } else if loaded > 0 {
        ui.caption.set(format!("{total} 个 · 已载入 {loaded}"));
    } else {
        ui.caption.set(format!("{total} 个"));
    }
}

/// 按当前搜索词重建右侧表格数据。
fn apply_filter(st: &Rc<Store>, ui: &Ui) {
    let current = st.current.borrow().clone();
    let Some(cur) = current else {
        st.targets.borrow_mut().clear();
        ui.rows.set(Vec::new());
        ui.marks.set(Vec::new());
        ui.empty.set(true);
        ui.d_counts.set(String::from("—"));
        ui.hint.set(String::from("从左侧选择一个词库"));
        return;
    };

    let needle = ui.query.get().trim().to_lowercase();
    let exact = ui.mode.get() == 1;
    let want_code = ui.dup_code.get();
    let want_text = ui.dup_text.get();
    let want_com = ui.show_commented.get();
    let any_dup = want_code || want_text;
    // 重复索引现在**总是**算一次：重码行要淡黄底，不点筛选也得知道哪几行重码。
    // 一个视图只扫一遍（结果缓存在 st.dups），切开关 / 打字都直接复用，不再重复扫。
    let dups = dup_flags(&st.dups, &cur);
    // 本视图在方案里是第几个词库（编辑操作要回查 DictMeta）。
    let one_idx = match &cur {
        Current::One(meta, _) => st
            .schema
            .borrow()
            .as_ref()
            .and_then(|s| s.dicts.iter().position(|d| d.key == meta.key))
            .unwrap_or(0) as u32,
        Current::All(_) => 0,
    };
    // 列顺序：编码 / 词条 / 权重 / 词库分档（base_order）/ 词条来源 / 库内分类
    let (rows, marks, targets, total, detail) = match &cur {
        Current::One(meta, content) => {
            let has_weight = content.has_weight();
            let bo = meta.base_order.to_string();
            let source = meta.dict_name();
            let mut rows = Vec::with_capacity(content.entries.len());
            let mut marks = Vec::with_capacity(content.entries.len());
            let mut targets = Vec::with_capacity(content.entries.len());
            for (i, e) in content.entries.iter().enumerate() {
                if e.commented && !want_com {
                    continue;
                }
                if !keep(&dups, i, want_code, want_text)
                    || !matched(&e.code, &e.text, &needle, exact)
                {
                    continue;
                }
                let weight = match (has_weight, e.weight) {
                    (true, Some(w)) => w.to_string(),
                    _ => String::new(),
                };
                rows.push(vec![
                    code_cell(&e.code, e.commented),
                    e.text.clone(),
                    weight,
                    bo.clone(),
                    source.clone(),
                    content.sort_name_of(e.sort).to_string(),
                ]);
                marks.push(RowMark {
                    dup_code: dups.by_code.get(i).copied().unwrap_or(false),
                });
                targets.push((one_idx, i as u32));
            }
            let detail = if content.sort_names.is_empty() {
                format!(
                    "{} 条  ·  {} 个编码",
                    fmt_count(content.active),
                    fmt_count(content.unique_codes)
                )
            } else {
                format!(
                    "{} 条  ·  {} 个编码  ·  {} 个库内分类",
                    fmt_count(content.active),
                    fmt_count(content.unique_codes),
                    content.sort_names.len()
                )
            };
            // 有被注释隐藏的词条时补一句，免得人以为「删了怎么还少了条」。
            let detail = match content.commented_len() {
                0 => detail,
                n if want_com => format!("{detail}  ·  含 {n} 条注释"),
                n => format!("{detail}  ·  另有 {n} 条已注释"),
            };
            let total = if want_com {
                content.entries.len()
            } else {
                content.active
            };
            (rows, marks, targets, total, detail)
        }
        Current::All(all) => {
            // 「全部注释词条」只留注释掉的；「全部已启用」按开关决定要不要带上注释条目。
            let keep_row = |commented: bool| {
                if all.only_commented {
                    commented
                } else {
                    !commented || want_com
                }
            };
            let mut rows = Vec::with_capacity(all.order.len());
            let mut marks = Vec::with_capacity(all.order.len());
            let mut targets = Vec::with_capacity(all.order.len());
            for (i, (di, ei)) in all.order.iter().enumerate() {
                let d = &all.dicts[*di as usize];
                let e = &d.content.entries[*ei as usize];
                if !keep_row(e.commented) {
                    continue;
                }
                if !keep(&dups, i, want_code, want_text)
                    || !matched(&e.code, &e.text, &needle, exact)
                {
                    continue;
                }
                let weight = match (d.has_weight, e.weight) {
                    (true, Some(w)) => w.to_string(),
                    _ => String::new(),
                };
                rows.push(vec![
                    code_cell(&e.code, e.commented),
                    e.text.clone(),
                    weight,
                    d.base_order_txt.clone(),
                    d.name.clone(),
                    d.content.sort_name_of(e.sort).to_string(),
                ]);
                marks.push(RowMark {
                    dup_code: dups.by_code.get(i).copied().unwrap_or(false),
                });
                targets.push((d.idx, *ei));
            }
            let (total, detail) = if all.only_commented {
                let n = all
                    .order
                    .iter()
                    .filter(|(di, ei)| {
                        all.dicts[*di as usize].content.entries[*ei as usize].commented
                    })
                    .count();
                (
                    n,
                    format!("{} 条注释  ·  {} 个词库", fmt_count(n), all.dicts.len()),
                )
            } else {
                (
                    if want_com {
                        all.order.len()
                    } else {
                        all.dicts.iter().map(|d| d.content.active).sum::<usize>()
                    },
                    format!(
                        "{} 条  ·  {} 个词库",
                        fmt_count(all.order.len()),
                        all.dicts.len()
                    ),
                )
            };
            (rows, marks, targets, total, detail)
        }
    };

    // 「全部注释词条」视图本身就是「只看注释」，两个开关（重复 / 显示注释）不影响它的基数。
    let only_com = matches!(&cur, Current::All(a) if a.only_commented);
    let shown = rows.len();
    ui.d_counts.set(
        if needle.is_empty() && !any_dup && (!want_com || only_com) {
            detail
        } else {
            format!("命中 {} / {} 条", fmt_count(shown), fmt_count(total))
        },
    );

    ui.hint.set(if !rows.is_empty() {
        String::new()
    } else if !needle.is_empty() {
        let q = ui.query.get().trim().to_string();
        if exact {
            format!("没有与「{q}」完全相同的编码或词条")
        } else {
            format!("没有包含「{q}」的编码或词条")
        }
    } else if want_code && want_text {
        String::from("当前视图里没有「编码重复且词条也重复」的词条")
    } else if want_code {
        String::from("当前视图里没有重复的编码")
    } else if want_text {
        String::from("当前视图里没有重复的词条")
    } else if only_com {
        String::from("方案里的词库都没有被 # 注释掉的词条")
    } else {
        match &cur {
            Current::One(..) => String::from("这个词库没有解析出词条（检查 `...` 分隔行）"),
            Current::All(..) => String::from("没有已启用且能解析的词库"),
        }
    });

    ui.empty.set(rows.is_empty());
    *st.targets.borrow_mut() = targets;
    ui.rows.set(rows);
    ui.marks.set(marks);
    // 新数据换了一套行，旧的选中行下标已经没有意义（键盘导航重新按 ↓ 起算）。
    ui.row_sel.set(None);
}

/// 当前视图的重复项标记：第一次要时算一遍存进 Store，之后点来点去直接复用。
fn dup_flags(slot: &RefCell<Option<Rc<DupFlags>>>, cur: &Current) -> Rc<DupFlags> {
    if let Some(d) = slot.borrow().as_ref() {
        return d.clone();
    }
    let items: Vec<(&str, &str)> = match cur {
        Current::One(_, content) => content
            .entries
            .iter()
            .map(|e| (e.code.as_str(), e.text.as_str()))
            .collect(),
        Current::All(all) => all
            .order
            .iter()
            .map(|(di, ei)| {
                let e = &all.dicts[*di as usize].content.entries[*ei as usize];
                (e.code.as_str(), e.text.as_str())
            })
            .collect(),
    };
    let d = Rc::new(scan_dups(&items));
    *slot.borrow_mut() = Some(d.clone());
    d
}

/// 一趟计数、一趟打标：编码 / 词条各自出现 ≥2 次的行标 true。
///
/// 几十万行时这是本工具唯一的重活：**每个视图只扫一次**（结果缓存在 `Store::dups`），
/// 表格里的重码淡黄底和「重复…」两个开关都吃这一份结果，切开关 / 打字都不重算。
fn scan_dups(items: &[(&str, &str)]) -> DupFlags {
    let mut code_cnt: HashMap<&str, u32> = HashMap::with_capacity(items.len());
    let mut text_cnt: HashMap<&str, u32> = HashMap::with_capacity(items.len());
    for (c, t) in items {
        *code_cnt.entry(*c).or_insert(0) += 1;
        *text_cnt.entry(*t).or_insert(0) += 1;
    }
    let mut by_code = vec![false; items.len()];
    let mut by_text = vec![false; items.len()];
    for (i, (c, t)) in items.iter().enumerate() {
        by_code[i] = code_cnt.get(c).is_some_and(|n| *n > 1);
        by_text[i] = text_cnt.get(t).is_some_and(|n| *n > 1);
    }
    DupFlags { by_code, by_text }
}

/// 编码列的显示文本：被 `#` 注释隐藏的行在前面补一个 `#`——和词库文件里的写法一致，
/// 一眼能看出「这条现在不生效」，不必再靠一整行红底提示。
///
/// 只在**显示**上补：右键「复制编码」取的是缓存里的原值（见 `entry_menu` 里的 `strip_tag`）。
fn code_cell(code: &str, commented: bool) -> String {
    if commented {
        format!("#{code}")
    } else {
        code.to_string()
    }
}

/// 去掉 `code_cell` 补上的那个 `#`（编码字符集里没有 `#`，所以剥一个是安全的）。
fn strip_tag(code: &str) -> &str {
    code.strip_prefix('#').unwrap_or(code)
}

/// 两个重复筛选取交集：同时开着时只留「编码重复 且 词条也重复」的行。
fn keep(dups: &Rc<DupFlags>, i: usize, want_code: bool, want_text: bool) -> bool {
    if want_code && !dups.by_code.get(i).copied().unwrap_or(false) {
        return false;
    }
    if want_text && !dups.by_text.get(i).copied().unwrap_or(false) {
        return false;
    }
    true
}

/// 词条/编码里是否含搜索词（needle 已小写，空表示不过滤）。
fn matched(code: &str, text: &str, needle: &str, exact: bool) -> bool {
    if needle.is_empty() {
        return true;
    }
    if exact {
        // 完全匹配：编码或词条整串等于搜索词。
        eq_ci(code, needle) || eq_ci(text, needle)
    } else {
        contains_ci(text, needle) || contains_ci(code, needle)
    }
}

/// 大小写不敏感的整串相等。needle 已是小写，先比原样（零分配），只在真有差异时兜底。
fn eq_ci(hay: &str, needle: &str) -> bool {
    hay == needle || (hay.is_ascii() && hay.eq_ignore_ascii_case(needle))
}

/// 大小写不敏感的子串匹配。needle 已是小写：先走零分配的区分大小写快路径，
/// 只在 haystack 真的含大写字母时才付一次 lowercase 的代价。
fn contains_ci(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if hay.contains(needle) {
        return true;
    }
    if hay.bytes().any(|b| b.is_ascii_uppercase()) {
        hay.to_lowercase().contains(needle)
    } else {
        false
    }
}

pub(crate) fn fmt_count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    let len = s.len();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn arg_value(flag: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    let i = args.iter().position(|a| a == flag)?;
    args.get(i + 1).cloned()
}

/// 在系统文件管理器里定位到这个文件。
fn reveal_path(p: &Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer.exe")
            .arg(format!("/select,{}", p.display()))
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg("-R").arg(p).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open")
            .arg(p.parent().unwrap_or(p))
            .spawn();
    }
}

/// 用系统默认关联程序打开这个文件（词库就是文本，改它得靠外部编辑器）。
fn open_path(p: &Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer.exe").arg(p).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(p).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(p).spawn();
    }
}

// ---------------------------------------------------------------------------
// 重启服务（等价于终端里跑 `wind_input restart`）
// ---------------------------------------------------------------------------
//
// 文档里这条子命令不接参数：服务在线时通过服务通道请求重启（与托盘菜单同一路径），
// 服务没起来就直接把它拉起来。CLI 自己会打印 `✓ …` 或 `⚠ …`，退出码 0/1/2/127。

/// 一次重启任务的轮询句柄：子进程 + 它的输出落在哪个临时文件 + 起跑时刻。
struct RestartJob {
    child: std::process::Child,
    log: PathBuf,
    started: Instant,
}

/// 超过这么久还没退出就不再管它（服务自启后 CLI 应当立刻返回，卡住是别的问题）。
const RESTART_TIMEOUT: Duration = Duration::from_secs(25);

/// 服务进程名。
const WIND_INPUT_EXE: &str = "wind_input.exe";

/// 两个固定候选的真实路径：程序配置 = `<root>\data\schemas`，
/// 用户配置 = `<root>\userdata\schemas`。基准目录优先取运行中 wind_input.exe 所在目录；
/// 服务没跑时从当前方案目录反推两级，这样下拉始终有两项可选（手输路径不受影响）。
fn schema_folders(cur: &str) -> Vec<String> {
    let root = running_wind_input()
        .and_then(|exe| exe.parent().map(|p| p.to_path_buf()))
        .or_else(|| {
            Path::new(cur)
                .parent()
                .and_then(|s| s.parent())
                .map(|r| r.to_path_buf())
        });
    let Some(root) = root else {
        return Vec::new();
    };
    ["data", "userdata"]
        .iter()
        .map(|sub| root.join(sub).join("schemas").display().to_string())
        .collect()
}

/// 刷新左栏下拉：固定两项完整路径。选项文本必须等于 `schema_dir` 里的完整路径，
/// combo_box 才会给当前项打勾（它的勾只认 signal 文本与选项文本完全相等）。
/// 与选项同序的真实路径仍存 `dir_paths` 供 `resolve_folder` 映射；去重、不区分大小写。
fn refresh_folder_candidates(ui: &Ui) {
    let cur = ui.schema_dir.get();
    let mut paths: Vec<String> = Vec::new();
    for p in schema_folders(&cur) {
        if !p.is_empty() && !paths.iter().any(|x: &String| x.eq_ignore_ascii_case(&p)) {
            paths.push(p);
        }
    }
    // 路径分隔符会破坏 signal==选项 的相等判定（打勾靠它）：
    // argv 里的 `X:/...` 经 Path 处理后仍是正斜杠，而 schema_folders 生成的是反斜杠。
    // 当前目录若与某个候选只是分隔符不同，就把 signal 对齐到候选文本，勾才会出现。
    let norm = |s: &str| {
        s.replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    if let Some(aligned) = paths.iter().find(|p| norm(p) == norm(&cur)) {
        ui.schema_dir.set(aligned.clone());
    }
    ui.dir_opts.set(paths.clone());
    ui.dir_paths.set(paths);
}

/// 左栏文本 → 真实文件夹：与某个短标签一致就映射回完整路径，否则当手输路径。
fn resolve_folder(ui: &Ui, raw: &str) -> String {
    let t = raw.trim().trim_matches('"');
    if let Some(i) = ui.dir_opts.get().iter().position(|o| o == t) {
        if let Some(full) = ui.dir_paths.get().get(i) {
            return full.clone();
        }
    }
    t.to_string()
}

/// 把完整路径拆成（文件夹，文件名）；没有文件夹部分时退回 `.`。
fn split_schema_path(raw: &str) -> (String, String) {
    let t = raw.trim().trim_matches('"');
    let p = Path::new(t);
    let file = p
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dir = p
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| d.display().to_string())
        .unwrap_or_else(|| String::from("."));
    (dir, file)
}

/// 当前两栏拼出的完整方案路径。右栏存的是短名（去后缀），这里按 `schema_opts` 的下标
/// 从 `schema_paths` 取回完整文件名；短名不在候选里（手输 / 不带后缀的特殊文件）就原样用。
fn schema_full_path(ui: &Ui) -> String {
    let short = ui.schema_file.get();
    let full = ui
        .schema_opts
        .get()
        .iter()
        .position(|o| o == &short)
        .and_then(|i| ui.schema_paths.get().get(i).cloned())
        .unwrap_or_else(|| short.clone());
    Path::new(&ui.schema_dir.get())
        .join(full)
        .display()
        .to_string()
}

/// 目录下的 `*.toml` 绝对路径，按名字排序；目录不存在或读不了就是空。
fn list_toml_in(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<String> = rd
        .flatten()
        .filter(|e| {
            let p = e.path();
            p.is_file()
                && p.extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("toml"))
        })
        .map(|e| e.path().display().to_string())
        .collect();
    out.sort();
    out
}

/// 去掉方案文件名的 `.schema.toml` 后缀（大小写不敏感），只留主名。
/// 例：`ime_wubi86.schema.toml` → `ime_wubi86`；`a.toml` → `a`。
fn strip_schema_suffix(name: &str) -> String {
    const SUFFIX: &str = ".schema.toml";
    if name.len() > SUFFIX.len() && name[name.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX) {
        name[..name.len() - SUFFIX.len()].to_string()
    } else {
        name.to_string()
    }
}

/// 右栏候选：返回（短名, 完整文件名）同序对。短名去掉 `.schema.toml` 后缀，
/// 既不折行裁字，也让 signal 文本与选项文本一致以显示 combo 的勾。
fn schema_file_pairs(dir: &str) -> Vec<(String, String)> {
    list_toml_in(Path::new(dir))
        .iter()
        .map(|p| {
            let full = Path::new(p)
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.clone());
            (strip_schema_suffix(&full), full)
        })
        .collect()
}

/// 清风自己的默认方案：`userdata\config.toml` 里 `[schema] active`。
/// 这是引擎当前真正启用的方案，比硬编码路径可靠。
fn active_schema_name(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join("userdata").join("config.toml")).ok()?;
    let v: toml::Value = toml::from_str(&text).ok()?;
    v.get("schema")?.get("active")?.as_str().map(str::to_string)
}

/// 从候选文件夹里取兜底方案：第一个是「程序配置」`<root>\data\schemas`，
/// 取它下面按文件名排序的第一份 *.toml。探测不到或目录为空时返回 None。
fn default_schema_in(folders: &[String]) -> Option<String> {
    let dir = folders.first()?;
    let (_, full) = schema_file_pairs(dir).into_iter().next()?;
    Some(Path::new(dir).join(full).display().to_string())
}

/// 无参数启动时默认选中的方案：
/// 1) 运行中 wind_input.exe 的 `userdata\config.toml` 里 `[schema] active` 指定的方案
///    （先 userdata\schemas、再 data\schemas）；
/// 2) 找不到配置 / 服务没跑时退回「程序配置」目录第一份方案；
/// 3) 都没有才退回旧的硬编码路径。
fn default_program_schema() -> String {
    let folders = schema_folders("");
    if let Some(root) = running_wind_input().and_then(|exe| exe.parent().map(Path::to_path_buf)) {
        if let Some(name) = active_schema_name(&root) {
            let file = format!("{name}.schema.toml");
            // 用户配置优先于程序自带：服务当前用的就是它。
            for dir in folders.iter().rev() {
                let p = Path::new(dir).join(&file);
                if p.is_file() {
                    return p.display().to_string();
                }
            }
        }
    }
    default_schema_in(&folders).unwrap_or_else(|| DEFAULT_SCHEMA.to_string())
}

/// 左栏文件夹变了：刷新右栏候选；原文件名不在新文件夹里就改选第一个，
/// 一个都没有就清空并提示，绝不静默留着旧方案的路径。
fn apply_folder(ctx: Option<&mut Ctx>, st: &Rc<Store>, ui: &Ui, raw: &str) {
    ui.schema_dir.set(resolve_folder(ui, raw));
    refresh_folder_candidates(ui);
    let pairs = schema_file_pairs(&ui.schema_dir.get());
    let shorts: Vec<String> = pairs.iter().map(|(s, _)| s.clone()).collect();
    let fulls: Vec<String> = pairs.into_iter().map(|(_, f)| f).collect();
    ui.schema_opts.set(shorts.clone());
    ui.schema_paths.set(fulls);
    if shorts.is_empty() {
        ui.schema_file.set(String::new());
        ui.status
            .set(String::from("这个文件夹下没有 *.toml 方案文件"));
        return;
    }
    let cur = ui.schema_file.get();
    if !shorts.contains(&cur) {
        ui.schema_file.set(shorts[0].clone());
    }
    let p = schema_full_path(ui);
    if p.trim() == ui.loaded_path.get() {
        return;
    }
    if let Err(e) = load_path(st, ui, &p) {
        ui.status.set(e.clone());
        if let Some(ctx) = ctx {
            ctx.toast_err(e);
        }
    }
}

/// 右栏文件名 / 完整路径回车：带分隔符的文本按完整路径解析并回填两栏，
/// 否则只当文件名。拼接后走正常载入链路。
fn apply_schema_file(ctx: &mut Ctx, st: &Rc<Store>, ui: &Ui, raw: &str) {
    let t = raw.trim().trim_matches('"');
    if t.contains('/') || t.contains('\\') {
        let (dir, file) = split_schema_path(t);
        ui.schema_dir.set(dir);
        refresh_folder_candidates(ui);
        let pairs = schema_file_pairs(&ui.schema_dir.get());
        let shorts: Vec<String> = pairs.iter().map(|(s, _)| s.clone()).collect();
        let fulls: Vec<String> = pairs.into_iter().map(|(_, f)| f).collect();
        ui.schema_opts.set(shorts);
        ui.schema_paths.set(fulls);
        // 拖入 / 手输的是完整文件名，回填成短名，保证 signal 与下拉选项一致（打勾）。
        ui.schema_file.set(strip_schema_suffix(&file));
    } else {
        ui.schema_file.set(strip_schema_suffix(t));
    }
    let p = schema_full_path(ui);
    if p.trim() == ui.loaded_path.get() {
        return;
    }
    if let Err(e) = load_path(st, ui, &p) {
        ui.status.set(e.clone());
        ctx.toast_err(e);
    }
}

/// 正在运行的 `wind_input.exe` 的可执行路径（工具快照 + QueryFullProcessImageNameW）。
#[cfg(windows)]
fn running_wind_input() -> Option<PathBuf> {
    use std::ffi::c_void;

    #[repr(C)]
    #[allow(dead_code)] // 布局由系统填，只用得上 pid 与 exe 名两项
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
        fn Process32FirstW(snap: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snap: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn QueryFullProcessImageNameW(
            h: *mut c_void,
            flags: u32,
            buf: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap as isize == -1 {
            return None;
        }
        let mut entry: ProcessEntry32W = std::mem::zeroed();
        entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        let mut found = None;
        let mut more = Process32FirstW(snap, &mut entry);
        while more != 0 {
            if utf16z(&entry.sz_exe_file).eq_ignore_ascii_case(WIND_INPUT_EXE) {
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32_process_id);
                if !h.is_null() {
                    let mut buf = [0u16; 1024];
                    let mut len = buf.len() as u32;
                    if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0 {
                        found = Some(PathBuf::from(utf16z(&buf[..len as usize])));
                    }
                    CloseHandle(h);
                }
                if found.is_some() {
                    break;
                }
            }
            more = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
        found
    }
}

#[cfg(not(windows))]
fn running_wind_input() -> Option<PathBuf> {
    None
}

/// 取以 NUL 结尾的宽字符串（不含 NUL）。
fn utf16z(buf: &[u16]) -> String {
    let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// 拉起 `wind_input restart`：输出写临时文件（不接管道——服务进程可能继承句柄，
/// 读到 EOF 会一直等），结果由 150ms 的轮询取回。
fn run_restart(st: &Rc<Store>, ui: &Ui, exe: &Path) -> Result<(), String> {
    let log = restart_log_path()?;
    let out = std::fs::File::create(&log).map_err(|e| format!("建临时文件失败：{e}"))?;
    let err = out
        .try_clone()
        .map_err(|e| format!("建临时文件失败：{e}"))?;

    let mut cmd = std::process::Command::new(exe);
    cmd.arg("restart")
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW：别弹黑框
    }

    let child = cmd
        .spawn()
        .map_err(|e| format!("启动 {} 失败：{e}", exe.display()))?;
    *st.restart.borrow_mut() = Some(RestartJob {
        child,
        log,
        started: Instant::now(),
    });
    ui.status.set(format!(
        "正在重启服务：wind_input restart（{}）",
        exe.display()
    ));
    Ok(())
}

fn restart_log_path() -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("WindInput_Schemas");
    std::fs::create_dir_all(&dir).map_err(|e| format!("建临时目录失败：{e}"))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    Ok(dir.join(format!("restart-{}-{stamp}.log", std::process::id())))
}

/// 轮询重启进程：退出了就读它打印的东西，成功/失败分别回到状态栏与提示条。
fn poll_restart(ctx: &mut Ctx, st: &Store, ui: &Ui) {
    // 先看有没有活要干（每 150ms 一次，没有就直接返回，零成本）。
    if st.restart.borrow().is_none() {
        return;
    }
    enum Done {
        Exit(Option<i32>),
        Timeout,
        Failed(String),
    }
    let done = {
        let mut slot = st.restart.borrow_mut();
        let Some(job) = slot.as_mut() else { return };
        let state = match job.child.try_wait() {
            Ok(Some(status)) => Some(Done::Exit(status.code())),
            Ok(None) if job.started.elapsed() > RESTART_TIMEOUT => Some(Done::Timeout),
            Ok(None) => None,
            Err(e) => Some(Done::Failed(e.to_string())),
        };
        match state {
            Some(d) => slot.take().map(|j| (d, j.log)),
            None => None,
        }
    };
    let Some((state, log)) = done else { return };
    let raw = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    match state {
        Done::Exit(code) => {
            let (ok, m) = restart_verdict(code, &raw);
            ui.status.set(m.clone());
            if ok {
                ctx.toast(m);
            } else {
                ctx.toast_err(m);
            }
        }
        Done::Timeout => {
            let m = format!(
                "重启请求已发出，但 {} 秒内没有返回（服务可能仍在启动）",
                RESTART_TIMEOUT.as_secs()
            );
            ui.status.set(m.clone());
            ctx.toast_err(m);
        }
        Done::Failed(e) => {
            let m = format!("等待重启进程出错：{e}");
            ui.status.set(m.clone());
            ctx.toast_err(m);
        }
    }
}

/// 服务在线状态点的低频刷新：每 15 拍（≈2.25s）扫一次进程表。
/// 重启过程中旧进程已退、新进程还没起，这个空档别把点闪红。
fn poll_service_status(st: &Store, ui: &Ui, ticks: &Cell<u32>) {
    let n = ticks.get().wrapping_add(1);
    ticks.set(n);
    if !n.is_multiple_of(15) {
        return;
    }
    let alive = running_wind_input().is_some();
    let busy = st.restart.borrow().is_some();
    if alive != ui.svc_alive.get() && (alive || !busy) {
        ui.svc_alive.set(alive);
    }
}

/// 退出码 + CLI 输出 → （成功?, 一句话结论）。
///
/// 成功时优先用 CLI 自己那句（以 `✓` 开头，已去掉记号）；它什么都没打印就退 0
/// （本机 0.x 版本在线重启就是静默的）时兜一句「服务已重启」。失败带上退出码与 stderr
/// 前两行——文档里 1 = 执行失败、2 = 用法错误、127 = 找不到 exe。
fn restart_verdict(code: Option<i32>, raw: &str) -> (bool, String) {
    let msg = first_lines(raw, 2);
    if code == Some(0) {
        let m = if msg.is_empty() {
            String::from("服务已重启")
        } else {
            msg
        };
        (true, m)
    } else {
        let code = code.map(|c| c.to_string()).unwrap_or_else(|| "?".into());
        let m = if msg.is_empty() {
            format!("重启失败（退出码 {code}）")
        } else {
            format!("重启失败（退出码 {code}）：{msg}")
        };
        (false, m)
    }
}

/// 取输出里的前 n 行非空内容，去掉行首的 ✓ / ⚠ 记号。
fn first_lines(text: &str, n: usize) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.trim_start_matches(['✓', '⚠', ' ']).trim().to_string())
        .filter(|l| !l.is_empty())
        .take(n)
        .collect::<Vec<_>>()
        .join("\n")
}

/// 立刻重启服务：按钮点击与「加词后自动重启」共用这一条路径。
///
/// 每次都重新在**正在运行的进程**里认 `wind_input.exe`；不缓存路径、不落盘、
/// 不扫安装目录——服务没在跑就说明「没东西可重启」，直接告诉用户。
fn restart_service_click(ctx: &mut Ctx, st: &Rc<Store>, ui: &Ui) {
    if st.restart.borrow().is_some() {
        ctx.toast("上一次重启还没结束，稍等一下…");
        return;
    }
    let Some(exe) = running_wind_input() else {
        let m = String::from("WindInput 服务未运行：没找到正在运行的 wind_input.exe，无法重启");
        ui.status.set(m.clone());
        ctx.toast_err(m);
        return;
    };
    match run_restart(st, ui, &exe) {
        Ok(()) => ctx.toast(format!("正在重启服务：{}", exe.display())),
        Err(e) => {
            ui.status.set(e.clone());
            ctx.toast_err(e);
        }
    }
}

// ---------------------------------------------------------------------------
// 界面
// ---------------------------------------------------------------------------

/// GUI 子系统下没有控制台：把 stdout/stderr 接到 `NUL`。
///
/// 不接的话，框架里任何一句 `println!`（例如「截屏已保存」）都会因为写 stdout 失败
/// 而 panic —— 双击启动就闪退。接到 NUL 之后这些输出被安静丢弃。
#[cfg(all(windows, not(debug_assertions)))]
fn silence_stdio() {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetStdHandle(kind: u32, handle: *mut c_void) -> i32;
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            sec: *mut c_void,
            disposition: u32,
            flags: u32,
            template: *mut c_void,
        ) -> *mut c_void;
    }
    const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5; // (DWORD)-11
    const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4; // (DWORD)-12
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const SHARE_READ_WRITE: u32 = 0x3;
    const OPEN_EXISTING: u32 = 0x3;
    unsafe {
        let mut name: Vec<u16> = "NUL".encode_utf16().collect();
        name.push(0);
        let h = CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            SHARE_READ_WRITE,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        if !h.is_null() && h as isize != -1 {
            SetStdHandle(STD_OUTPUT_HANDLE, h);
            SetStdHandle(STD_ERROR_HANDLE, h);
        }
    }
}

/// `WindInput_Schemas.exe <方案.schema.toml> edit`：只开加词窗口（没有主窗口）。
///
/// 主窗口那套信号（搜索 / 筛选 / 表格）一概不建：这里只需要「写一条新词条」，
/// 重码列表也是直接扫 `st.cache` 得来的，用不上表格那套。
/// 自绘标题栏（窗口是无边框的）：程序标题 + 方案文件路径栏 + 工具按钮 + 窗口按钮。
/// 整条可拖动移窗；输入框与按钮是可聚焦控件，不会被当成拖动区吞掉点击。
/// 帮助窗口尺寸。
const HELP_W: i32 = 560;
const HELP_H: i32 = 540;

/// 「帮助」按钮：简要使用说明 + 清风输入法命令直通车配置（可一键复制）。
/// 帮助窗标题栏：与确认框同款窄条，只带标题与关闭按钮。
/// 命令直通车的两条配置原文：展示与「复制」共用这一份（raw string 保住反斜杠）。
const CC_COMMANDS: [&str; 2] = [
    r#"$CC("📝词库管理",proc.run("${USER_DATA}\Tools\WindInput_Schemas.exe", "${USER_DATA}\schemas\ime_wubi86.schema.toml"))"#,
    r#"$CC("📥快捷加词",proc.run("${USER_DATA}\Tools\WindInput_Schemas.exe", "${USER_DATA}\schemas\ime_wubi86.schema.toml","edit"))"#,
];

// ---------------------------------------------------------------------------
// 编辑词条（写回词库文件）
// ---------------------------------------------------------------------------
//
// 磁盘格式由 [`edit`] 负责逐行改；这里只做三件事：把「表格的哪一行」翻译成「哪个文件的
// 第几行」，收用户输入，写完把视图与左列计数刷新回来。
//
// 所有写操作都走同一个套路：读完 → 核对行号仍是那条词条 → 改内存 → 备份 + 整份写回。
// 行号核对是最后一道闸：词库在别的编辑器里被改过时，照着旧行号写会改错行。

/// 右键那一行在磁盘上的位置，以及改它需要知道的一切。
#[derive(Clone)]
struct TargetInfo {
    /// 在 `SchemaInfo::dicts` 里的下标。
    dict: u32,
    dict_name: String,
    file_name: String,
    code: String,
    text: String,
    weight: Option<i64>,
    /// 库内分类名（空串 = 不在任何分类段）。
    sort: String,
    commented: bool,
    has_weight: bool,
    /// 源文件里的行号（0 基）。
    line: usize,
}

impl TargetInfo {
    /// 「编码 · 词条」那半句，确认框与错误提示里反复用到。
    fn brief(&self) -> String {
        format!("{}  ·  {}", self.code, self.text)
    }
}

/// 表格第 `row` 行对应的词条信息。
fn target_info(st: &Store, row: usize) -> Option<TargetInfo> {
    let (di, ei) = (*st.targets.borrow()).get(row).copied()?;
    info_of(st, di, ei)
}

/// 方案第 `di` 个词库的第 `ei` 条词条（右键菜单与单元测试共用）。
fn info_of(st: &Store, di: u32, ei: u32) -> Option<TargetInfo> {
    let schema = st.schema.borrow().clone()?;
    let d = schema.dicts.get(di as usize)?;
    let content = st.cache.borrow().get(&d.key).cloned()?;
    let e = content.entries.get(ei as usize)?;
    Some(TargetInfo {
        dict: di,
        dict_name: d.dict_name(),
        file_name: d.file_name(),
        code: e.code.clone(),
        text: e.text.clone(),
        weight: e.weight,
        sort: content.sort_name_of(e.sort).to_string(),
        commented: e.commented,
        has_weight: content.has_weight(),
        line: e.line,
    })
}

/// 方案里第 `idx` 个词库的元信息。
fn meta_at(st: &Store, idx: u32) -> Result<model::DictMeta, String> {
    let schema = st
        .schema
        .borrow()
        .clone()
        .ok_or_else(|| String::from("还没有载入方案文件"))?;
    schema
        .dicts
        .get(idx as usize)
        .cloned()
        .ok_or_else(|| String::from("方案里找不到这个词库"))
}

fn content_at(st: &Store, meta: &model::DictMeta) -> Result<Rc<model::DictContent>, String> {
    st.cache
        .borrow()
        .get(&meta.key)
        .cloned()
        .ok_or_else(|| format!("词库 {} 还没载入", meta.file_name()))
}

fn cols_of(c: &model::DictContent) -> edit::Cols {
    edit::Cols {
        text: c.text_col,
        code: c.code_col,
        weight: c.weight_col,
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().to_lowercase().replace('/', "\\");
    norm(a) == norm(b)
}

/// 写失败时统一的一句话（带上文件名，免得人不知道是哪个词库的事）。
fn write_hint(meta: &model::DictMeta) -> String {
    format!(
        "词库文件已被外部改动（{} 的行号对不上了），请点「重新加载」后再试",
        meta.file_name()
    )
}

/// 修改一条词条。
fn apply_update(
    st: &Store,
    t: &TargetInfo,
    code: &str,
    text: &str,
    weight: edit::Weight,
) -> Result<String, String> {
    let meta = meta_at(st, t.dict)?;
    let content = content_at(st, &meta)?;
    let mut f = edit::DictFile::read(&meta.abs_path)?;
    let cols = cols_of(&content);
    if !f.matches(t.line, cols, &t.code, &t.text) {
        return Err(write_hint(&meta));
    }
    f.set_entry(t.line, cols, code, text, weight)?;
    f.save()?;
    Ok(format!(
        "已修改「{text}」，原文件备份为 {}.bak",
        f.file_name()
    ))
}

/// 删掉一条词条。
fn apply_delete(st: &Store, t: &TargetInfo) -> Result<String, String> {
    let meta = meta_at(st, t.dict)?;
    let content = content_at(st, &meta)?;
    let mut f = edit::DictFile::read(&meta.abs_path)?;
    let cols = cols_of(&content);
    if !f.matches(t.line, cols, &t.code, &t.text) {
        return Err(write_hint(&meta));
    }
    f.remove(t.line)?;
    f.save()?;
    Ok(format!(
        "已删除「{}」，原文件备份为 {}.bak",
        t.text,
        f.file_name()
    ))
}

/// 注释隐藏 / 取消注释。
fn apply_hide(st: &Store, t: &TargetInfo, on: bool) -> Result<String, String> {
    let meta = meta_at(st, t.dict)?;
    let content = content_at(st, &meta)?;
    let mut f = edit::DictFile::read(&meta.abs_path)?;
    let cols = cols_of(&content);
    if !f.matches(t.line, cols, &t.code, &t.text) {
        return Err(write_hint(&meta));
    }
    f.set_hidden(t.line, on)?;
    f.save()?;
    Ok(if on {
        format!("已注释隐藏「{}」（打开「显示注释词条」可再看到它）", t.text)
    } else {
        format!("已恢复「{}」", t.text)
    })
}

/// 复制 / 移动到目标词库的某个库内分类。
///
/// 同文件（目标就是自己的词库）时只在内存里改一份、存一次；跨文件时**先存目标**，
/// 再存源——中途失败宁可留个重复，也不能把源里的词弄丢。
fn apply_place(
    st: &Store,
    t: &TargetInfo,
    dst: u32,
    sort: Option<&str>,
    order: edit::Order,
    moving: bool,
) -> Result<String, String> {
    let src_meta = meta_at(st, t.dict)?;
    let src_content = content_at(st, &src_meta)?;
    let dst_meta = meta_at(st, dst)?;
    let dst_content = content_at(st, &dst_meta)?;
    let weight = t.weight.unwrap_or(0);
    let verb = if moving { "移动" } else { "复制" };
    let where_txt = match sort {
        Some(s) => format!("{} · {}", dst_meta.dict_name(), s),
        None => format!("{} · 无分类", dst_meta.dict_name()),
    };

    if same_file(&src_meta.abs_path, &dst_meta.abs_path) {
        let mut f = edit::DictFile::read(&dst_meta.abs_path)?;
        let cols = cols_of(&dst_content);
        if !f.matches(t.line, cols, &t.code, &t.text) {
            return Err(write_hint(&dst_meta));
        }
        if moving {
            f.remove(t.line)?;
        }
        let at = f.insert(sort, order, cols, &t.code, &t.text, weight)?;
        f.save()?;
        return Ok(format!(
            "已{verb}「{}」到 {where_txt}（第 {} 行）",
            t.text,
            at + 1
        ));
    }

    let mut fd = edit::DictFile::read(&dst_meta.abs_path)?;
    let mut fs = edit::DictFile::read(&src_meta.abs_path)?;
    if moving && !fs.matches(t.line, cols_of(&src_content), &t.code, &t.text) {
        return Err(write_hint(&src_meta));
    }
    let at = fd.insert(sort, order, cols_of(&dst_content), &t.code, &t.text, weight)?;
    fd.save()?;
    if moving {
        fs.remove(t.line)?;
        if let Err(e) = fs.save() {
            return Err(format!(
                "已复制到 {where_txt}，但源词库删除失败：{e}（现在是两条都有）"
            ));
        }
    }
    Ok(format!(
        "已{verb}「{}」到 {where_txt}（第 {} 行）",
        t.text,
        at + 1
    ))
}

/// 重新解析这几张词库并刷新视图。
///
/// `keep` = 刷新后还想选中的行号（删除 / 移动会让行号变化，越界就不选）。
fn refresh_after_write(st: &Rc<Store>, ui: &Ui, dicts: &[u32], keep: Option<usize>) {
    for &d in dicts {
        let Ok(meta) = meta_at(st, d) else { continue };
        match model::load_dict(&meta) {
            Ok(c) => {
                st.cache.borrow_mut().insert(meta.key.clone(), Rc::new(c));
            }
            Err(e) => {
                ui.status.set(e);
            }
        }
    }
    *st.dups.borrow_mut() = None;
    let key = ui.sel.get();
    if key == ALL_KEY {
        let _ = select_merged(st, ui, false);
    } else if key == ALL_COM_KEY {
        let _ = select_merged(st, ui, true);
    } else if !key.is_empty() {
        let _ = select(st, ui, &key);
    }
    refresh_sidebar(ui, st);
    if let Some(i) = keep {
        if i < ui.rows.with(Vec::len) {
            ui.row_sel.set(Some(i));
        }
    }
}

/// 按缓存重算左列每行的条数（写回之后总条数会变，含最上面那两行聚合）。
fn refresh_sidebar(ui: &Ui, st: &Store) {
    // (未注释条数, 注释条数)：两行聚合各取一列。
    let counts: HashMap<String, (usize, usize)> = st
        .cache
        .borrow()
        .iter()
        .map(|(k, v)| (k.clone(), (v.active, v.commented_len())))
        .collect();
    ui.dicts.update(|rows| {
        let mut on_sum = 0usize;
        let mut com_sum = 0usize;
        for r in rows.iter_mut() {
            if r.header || r.key == ALL_KEY || r.key == ALL_COM_KEY {
                continue;
            }
            match counts.get(&r.key) {
                Some((n, c)) => {
                    r.count = Some(*n);
                    if r.enabled {
                        on_sum += *n;
                    }
                    com_sum += *c;
                }
                None => r.count = None,
            }
        }
        for r in rows.iter_mut().filter(|r| r.key == ALL_KEY) {
            r.count = Some(on_sum);
        }
        for r in rows.iter_mut().filter(|r| r.key == ALL_COM_KEY) {
            r.count = Some(com_sum);
        }
    });
}

/// 写成功后的统一收尾：状态栏 + toast + 刷新。
fn done(ctx: &mut Ctx, st: &Rc<Store>, ui: &Ui, msg: String, dicts: &[u32], keep: Option<usize>) {
    ui.status.set(msg.clone());
    ctx.toast_ok(msg);
    refresh_after_write(st, ui, dicts, keep);
    ctx.request_close();
}

fn fail(ctx: &mut Ctx, ui: &Ui, e: String) {
    ui.status.set(e.clone());
    ctx.toast_err(e);
}

// —— 修改 ——

/// 校验「修改」对话框里那三个框，再写回。
///
/// 抽出来是为了能测：对话框的按钮只负责取信号、调用它、收尾。
fn commit_edit(
    st: &Store,
    _ui: &Ui,
    t: &TargetInfo,
    raw_code: &str,
    raw_text: &str,
    raw_weight: &str,
) -> Result<String, String> {
    let code = raw_code.trim();
    let text = raw_text.trim_end();
    if code.is_empty() || text.trim().is_empty() {
        return Err(String::from("编码和词条都不能为空"));
    }
    if code.contains('\t') || text.contains('\t') {
        return Err(String::from(
            "编码 / 词条里不能再有制表符（列是用 Tab 分的）",
        ));
    }
    let w = if !t.has_weight || raw_weight.trim().is_empty() {
        edit::Weight::Keep
    } else {
        match raw_weight.trim().parse::<i64>() {
            Ok(v) => edit::Weight::Set(v),
            Err(_) => return Err(String::from("权重必须是整数")),
        }
    };
    apply_update(st, t, code, text, w)
}

// —— 加词 ——

/// 现有词条列表里的一行：编码或词条与输入相同的某条现有词条。
#[derive(Clone, PartialEq, Eq, Debug)]
struct CodeHit {
    code: String,
    text: String,
    weight: String,
    source: String,
    /// 词条来源文件里的库内分类（`sort_name:` 段），加词窗结果表的「库内分类」列。
    sort: String,
    /// 词库在方案里的下标 + 条目在词库里的下标：右键「注释隐藏 / 直接删除」靠它定位。
    dict: u32,
    ei: u32,
    /// 这张词库在方案里是否启用——词库名前面那个绿点 / 灰点按它上色。
    enabled: bool,
    /// 是靠编码命中、词条命中，还是两边都撞上了。列表里有专门一列显示。
    why: HitWhy,
}

/// 现有词条的命中原因。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HitWhy {
    Code,
    Text,
    Both,
}

impl HitWhy {
    fn label(self) -> &'static str {
        match self {
            HitWhy::Code => "编码",
            HitWhy::Text => "词条",
            HitWhy::Both => "两者",
        }
    }
}

impl CodeHit {
    /// `keyed` 列表的去重键。同一张词库里「编码 + 词条」相同的只会有这一条，
    /// 加上来源就够唯一了（分隔符用不可见字符，免得撞进词条里）。
    fn key(&self) -> String {
        format!("{}\u{1}{}\u{1}{}", self.source, self.code, self.text)
    }
}

/// 方案里第 `idx` 张词库有没有 weight 列（「加词」窗口按它决定权重框的死活）。
fn has_weight_col(st: &Store, idx: u32) -> bool {
    st.schema
        .borrow()
        .as_ref()
        .and_then(|s| s.dicts.get(idx as usize).cloned())
        .and_then(|d| st.cache.borrow().get(&d.key).cloned())
        .map(|c| c.has_weight())
        .unwrap_or(false)
}

/// 当前视图是哪张词库（「全部已启用词条」时没有单一目标，返回 `None`）。
fn current_dict_idx(st: &Store) -> Option<u32> {
    let cur = st.current.borrow().clone()?;
    let key = match &cur {
        Current::One(meta, _) => meta.key.clone(),
        Current::All(_) => return None,
    };
    let schema = st.schema.borrow().clone()?;
    schema
        .dicts
        .iter()
        .position(|d| d.key == key)
        .map(|i| i as u32)
}

/// 扫**所有**词库（含未启用的），收集编码或词条与输入相同的现有词条。
///
/// 直接扫缓存里已解析好的 `entries`，不预建索引：十来万行也就是几毫秒，
/// 而预建一个「编码 → 词条」的索引要为几十万个编码各留一个 `Vec`，值不值另说。
/// 被 `#` 注释掉的条目**不算**——它们现在不参与打字，列出来只会让人以为撞了。
///
/// 未启用的词库也列出来（词库名前给灰点）：同一条压在停用词库里，
/// 等哪天启用它才会真的撞上，要不要在意由人自己判断。启用词库排在前面。
fn find_conflicts(st: &Store, code: &str, text: &str, limit: usize) -> Vec<CodeHit> {
    let code = code.trim();
    let text = text.trim();
    if code.is_empty() && text.is_empty() {
        return Vec::new();
    }
    let Some(schema) = st.schema.borrow().clone() else {
        return Vec::new();
    };
    let cache = st.cache.borrow();
    let mut out = Vec::new();
    for want_on in [true, false] {
        for (di, d) in schema.dicts.iter().enumerate() {
            if !d.exists || d.is_enabled() != want_on {
                continue;
            }
            let Some(c) = cache.get(&d.key) else { continue };
            let has_w = c.has_weight();
            for (ei, e) in c.entries.iter().enumerate() {
                if e.commented {
                    continue;
                }
                let by_code = !code.is_empty() && e.code == code;
                let by_text = !text.is_empty() && e.text == text;
                if !by_code && !by_text {
                    continue;
                }
                out.push(CodeHit {
                    code: e.code.clone(),
                    text: e.text.clone(),
                    weight: match (has_w, e.weight) {
                        (true, Some(w)) => w.to_string(),
                        _ => String::new(),
                    },
                    source: d.dict_name(),
                    sort: c.sort_name_of(e.sort).to_string(),
                    dict: di as u32,
                    ei: ei as u32,
                    enabled: want_on,
                    why: match (by_code, by_text) {
                        (true, true) => HitWhy::Both,
                        (true, false) => HitWhy::Code,
                        (false, true) => HitWhy::Text,
                        (false, false) => unreachable!("上面已经跳过两者都不命中的条目"),
                    },
                });
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

/// 「加词」要写进去的位置（参数按 clippy 的口味打包）。
#[derive(Clone, Copy)]
struct AddSpot<'a> {
    dst: u32,
    sort: Option<&'a str>,
    order: edit::Order,
}

/// 往目标词库的某个分类里新写一条词条。
fn apply_add(
    st: &Store,
    spot: AddSpot,
    code: &str,
    text: &str,
    weight: i64,
) -> Result<String, String> {
    let meta = meta_at(st, spot.dst)?;
    let content = content_at(st, &meta)?;
    let mut f = edit::DictFile::read(&meta.abs_path)?;
    let at = f.insert(spot.sort, spot.order, cols_of(&content), code, text, weight)?;
    f.save()?;
    Ok(format!(
        "已加词「{text}」到 {} · {}（第 {} 行），原文件备份为 {}.bak",
        meta.dict_name(),
        spot.sort.unwrap_or("无分类"),
        at + 1,
        f.file_name()
    ))
}

/// 只校验「加词」三个框，不碰文件。确认框弹出前必须先过这一关。
fn validate_add(
    raw_code: &str,
    raw_text: &str,
    raw_weight: &str,
) -> Result<(String, String, i64), String> {
    let code = raw_code.trim();
    let text = raw_text.trim_end();
    if code.is_empty() || text.trim().is_empty() {
        return Err(String::from("编码和词条都不能为空"));
    }
    if code.contains('\t') || text.contains('\t') {
        return Err(String::from(
            "编码 / 词条里不能再有制表符（列是用 Tab 分的）",
        ));
    }
    // 目标词库没有 weight 列时权重写了也不落盘（`Cols.weight` 为 None），按 0 传即可。
    let weight = if raw_weight.trim().is_empty() {
        0
    } else {
        raw_weight
            .trim()
            .parse::<i64>()
            .map_err(|_| String::from("权重必须是整数"))?
    };
    Ok((code.to_string(), text.to_string(), weight))
}

/// 校验后直接写文件（单测走这条路；正式 UI 先校验→确认→`apply_add`）。
#[cfg(test)]
fn commit_add(
    st: &Store,
    spot: AddSpot,
    raw_code: &str,
    raw_text: &str,
    raw_weight: &str,
) -> Result<String, String> {
    let (code, text, weight) = validate_add(raw_code, raw_text, raw_weight)?;
    apply_add(st, spot, &code, &text, weight)
}

/// 加词窗口：宽 500；高 536 = 36px 标题栏 + 正文 + 5 行列表 + 紧贴列表的底部按钮。
const ADD_W: i32 = 500;
const ADD_H: i32 = 536;
/// 现有词条列表高度：约能完整看到 5 行（表头约 20 + 5×31）。
/// 用固定值而不是 `flex`：列表变高时不能把底部按钮挤出去。
const ADD_LIST_H: i32 = 175;

/// 「加词」窗口的入参。
#[derive(Clone)]
struct AddInit {
    list: Vec<(u32, String)>,
    sorts: Rc<Vec<Vec<String>>>,
    def: usize,
}

/// 把方案里的词库整理成加词窗口的入参（主窗口「加词」按钮与启动参数 `edit` 共用）。
fn add_init(st: &Store) -> Option<AddInit> {
    let list = target_dicts(st);
    if list.is_empty() {
        return None;
    }
    let sorts = Rc::new(dict_sorts(st));
    // 默认 = 当前视图那张词库（「全部…」聚合视图下退回第一张）。
    let def = current_dict_idx(st)
        .and_then(|i| list.iter().position(|(d, _)| *d == i))
        .unwrap_or(0);
    Some(AddInit { list, sorts, def })
}

/// 当前方案的文件名（带 .schema.toml 后缀），用于加词窗标题栏显示「正在操作哪个文件」。
/// 载入失败时 `loaded_path` 为空，退回两栏拼出的路径再取文件名。
/// 加词窗口的标题栏：和主窗口同一套高度 / 配色 / 窗口按钮，
/// 标题后面显示当前正在操作的方案文件名（带 .schema.toml 后缀）。
/// 重码列表里某一行（`h` 已定位到词库 + 条目）的右键菜单。
/// 重码行写完之后的收尾：刷新主窗口视图 / 左列计数，再逼重码列表重算一遍。
///
/// 列表是「编码信号 → 重码数组」的派生信号，源不写它就不会重算；把同一个值再写一遍
/// 只是为了让版本号往前滚一格（`set` 不在乎值变没变）。
fn done_in_add(
    ctx: &mut Ctx,
    st: &Rc<Store>,
    ui: &Ui,
    msg: String,
    dict: u32,
    code: Signal<String>,
) {
    ui.status.set(msg.clone());
    ctx.toast_ok(msg);
    refresh_after_write(st, ui, &[dict], None);
    code.set(code.get());
    ctx.request_close();
}

/// 目标词库候选（只在存在的词库里选）。
fn target_dicts(st: &Store) -> Vec<(u32, String)> {
    let Some(schema) = st.schema.borrow().clone() else {
        return Vec::new();
    };
    schema
        .dicts
        .iter()
        .enumerate()
        .filter(|(_, d)| d.exists)
        .map(|(i, d)| (i as u32, d.dict_name()))
        .collect()
}

/// 每张词库的库内分类名（下拉选项用；不含开头的「（无分类）」）。
fn dict_sorts(st: &Store) -> Vec<Vec<String>> {
    let Some(schema) = st.schema.borrow().clone() else {
        return Vec::new();
    };
    schema
        .dicts
        .iter()
        .enumerate()
        .filter(|(_, d)| d.exists)
        .map(|(_, d)| {
            st.cache
                .borrow()
                .get(&d.key)
                .map(|c| c.sort_names.clone())
                .unwrap_or_default()
        })
        .collect()
}

/// 「复制到 / 移动到」对话框的入参（打包成一个结构：八个参数 clippy 要嫌多）。
struct PlaceInit {
    moving: bool,
    list: Vec<(u32, String)>,
    sorts: Rc<Vec<Vec<String>>>,
    def: usize,
    def_sort: usize,
}

/// 通用二次确认框：窄一点，备份提示放标题栏，正文只留「一句话 + 细节」。
const CONFIRM_W: i32 = 380;
const CONFIRM_PAD: i32 = 10;
const CONFIRM_SPACING: i32 = 9;
const CONFIRM_TITLE_H: i32 = 36;
const CONFIRM_BTN_H: i32 = 30;

/// 按正文实际行数算窗口高度，不留被 flex_spacer 撑出来的大片空白。
/// 各类确认框行数不同（加词 3 行 / 删除 2 行 / 注释 3 行且带长句）：写死一个高度
/// 要么短框空一大截，要么长框把按钮压到文字上，所以按内容量体裁衣。
/// 确认框标题栏：和加词窗口同款，标题后面直接写清楚会先备份 .bak。
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_toml_in_sorts_and_filters() {
        let dir = std::env::temp_dir().join(format!("wis_toml_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b.toml"), "").unwrap();
        std::fs::write(dir.join("a.TOML"), "").unwrap();
        std::fs::write(dir.join("c.yaml"), "").unwrap();
        std::fs::write(dir.join("d.toml.txt"), "").unwrap();
        let got = list_toml_in(&dir);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            got[0].ends_with("a.TOML") && got[1].ends_with("b.toml"),
            "{got:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn active_schema_name_reads_wind_input_config() {
        let root = std::env::temp_dir().join(format!("wis_active_{}", std::process::id()));
        let ud = root.join("userdata");
        std::fs::create_dir_all(&ud).unwrap();
        std::fs::write(
            ud.join("config.toml"),
            "[schema]\nactive = \"ime_wubi86\"\n",
        )
        .unwrap();
        assert_eq!(active_schema_name(&root), Some(String::from("ime_wubi86")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn default_schema_in_picks_first_file_of_program_folder() {
        let dir = std::env::temp_dir().join(format!("wis_default_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b.schema.toml"), "").unwrap();
        std::fs::write(dir.join("a.schema.toml"), "").unwrap();
        let first = dir.join("a.schema.toml").display().to_string();
        let folders = vec![
            dir.display().to_string(),
            String::from(r"X:\other\userdata\schemas"),
        ];
        assert_eq!(default_schema_in(&folders), Some(first));
        assert_eq!(default_schema_in(&[]), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn split_schema_path_splits_argv_into_two_fields() {
        assert_eq!(
            split_schema_path(r"\Temp\schemas\ime_wubi86.schema.toml"),
            (
                String::from(r"\Temp\schemas"),
                String::from("ime_wubi86.schema.toml")
            )
        );
        assert_eq!(
            split_schema_path(r"X:\Program\WindInput\userdata\schemas\a.TOML"),
            (
                String::from(r"X:\Program\WindInput\userdata\schemas"),
                String::from("a.TOML")
            )
        );
        assert_eq!(
            split_schema_path("only.toml"),
            (String::from("."), String::from("only.toml"))
        );
    }

    #[test]
    fn schema_file_names_are_short_and_sorted() {
        let dir = std::env::temp_dir().join(format!("wis_names_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b.toml"), "").unwrap();
        std::fs::write(dir.join("a.toml"), "").unwrap();
        std::fs::write(dir.join("c.yaml"), "").unwrap();
        let fulls: Vec<String> = schema_file_pairs(&dir.display().to_string())
            .into_iter()
            .map(|(_, f)| f)
            .collect();
        assert_eq!(fulls, ["a.toml", "b.toml"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn folder_opts_are_full_paths_for_checkmark() {
        let ui = Ui::new();
        let dir = r"X:\Program\WindInput\userdata\schemas";
        ui.schema_dir.set(dir.to_string());
        refresh_folder_candidates(&ui);
        let opts = ui.dir_opts.get();
        assert!(
            opts.iter().any(|o| o == dir),
            "当前路径应出现在 dir_opts 里才能打勾：dir={dir}, opts={opts:?}"
        );
        // combo 的勾要求 signal 文本严格等于选项文本。
        assert!(
            opts.iter().any(|o| o == &ui.schema_dir.get()),
            "signal 必须与某个选项完全相同才会显示勾：signal={:?}, opts={opts:?}",
            ui.schema_dir.get()
        );
    }

    #[test]
    fn slash_variant_dir_aligns_to_option_text() {
        let ui = Ui::new();
        // argv 传入的路径经 Path 处理后可能保留正斜杠，须对齐到反斜杠选项才能打勾。
        ui.schema_dir
            .set(String::from("X:/Program/WindInput/userdata/schemas"));
        refresh_folder_candidates(&ui);
        let signal = ui.schema_dir.get();
        let opts = ui.dir_opts.get();
        assert!(
            opts.iter().any(|o| o == &signal),
            "正斜杠路径应对齐到某个反斜杠选项：signal={signal}, opts={opts:?}"
        );
    }

    #[test]
    fn strip_schema_suffix_removes_only_schema_toml() {
        assert_eq!(strip_schema_suffix("ime_wubi86.schema.toml"), "ime_wubi86");
        assert_eq!(strip_schema_suffix("IME.SCHEMA.TOML"), "IME");
        assert_eq!(strip_schema_suffix("a.toml"), "a.toml"); // 非 .schema.toml 不动
        assert_eq!(strip_schema_suffix("plain"), "plain");
    }

    #[test]
    fn schema_file_pairs_keep_short_and_full_in_sync() {
        let dir = std::env::temp_dir().join(format!("wis_pairs_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ime_wubi86.schema.toml"), "").unwrap();
        std::fs::write(dir.join("english.schema.toml"), "").unwrap();
        let pairs = schema_file_pairs(&dir.display().to_string());
        // 短名不含后缀；短名与完整名一一对应；排序后 english 在 wubi 前。
        assert_eq!(
            pairs,
            vec![
                (String::from("english"), String::from("english.schema.toml")),
                (
                    String::from("ime_wubi86"),
                    String::from("ime_wubi86.schema.toml")
                ),
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn resolve_folder_maps_short_label_back_to_full_path() {
        let ui = Ui::new();
        let full = r"X:\Program\WindInput\userdata\schemas";
        ui.dir_opts.set(vec![full.to_string()]);
        ui.dir_paths.set(vec![full.to_string()]);
        // 选项文本与真实路径相同 → 既映射得到，也是 combo 打勾的前提。
        assert_eq!(resolve_folder(&ui, full), full);
        assert_eq!(resolve_folder(&ui, r"Y:\typed\folder"), r"Y:\typed\folder");
    }

    #[test]
    fn apply_folder_refreshes_files_and_loads_first() {
        let base = std::env::temp_dir().join(format!("wis_folder_{}", std::process::id()));
        let (d1, d2) = (base.join("a"), base.join("b"));
        for d in [&d1, &d2] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(
                d.join("a.dict.yaml"),
                "name: A\ncolumns: [code, text, weight]\n...\na\t工\t180\n",
            )
            .unwrap();
        }
        std::fs::write(
            d1.join("first.toml"),
            "[schema]\nid = \"f\"\nname = \"F\"\n\n[engine]\ntype = \"codetable\"\n\n[[dictionaries]]\nid = \"a\"\nlabel = \"A\"\npath = \"a.dict.yaml\"\ndefault = true\n",
        )
        .unwrap();
        std::fs::write(
            d2.join("other.toml"),
            "[schema]\nid = \"o\"\nname = \"O\"\n\n[engine]\ntype = \"codetable\"\n\n[[dictionaries]]\nid = \"a\"\nlabel = \"A\"\npath = \"a.dict.yaml\"\ndefault = true\n",
        )
        .unwrap();

        let ui = Ui::new();
        let st = Rc::new(Store::default());
        ui.schema_dir.set(d1.display().to_string());
        ui.schema_file.set(String::from("first.toml"));
        apply_folder(None, &st, &ui, &d2.display().to_string());
        // 非 .schema.toml 的文件名不去后缀，保持原样。
        assert_eq!(ui.schema_file.get(), "other.toml");
        assert!(
            ui.loaded_path.get().ends_with("other.toml"),
            "{}",
            ui.loaded_path.get()
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn schema_full_path_joins_two_fields() {
        let ui = Ui::new();
        ui.schema_dir.set(String::from(r"X:\s\data\schemas"));
        ui.schema_file.set(String::from("ime_pinyin"));
        ui.schema_opts
            .set(vec![String::from("ime_pinyin"), String::from("wubi")]);
        ui.schema_paths.set(vec![
            String::from("ime_pinyin.schema.toml"),
            String::from("wubi.schema.toml"),
        ]);
        assert_eq!(
            schema_full_path(&ui),
            r"X:\s\data\schemas\ime_pinyin.schema.toml"
        );
    }

    #[test]
    fn verdict_success_prefers_cli_words() {
        // CLI 自己会打印 `✓ 服务已重启`，用它那句（去掉记号）。
        assert_eq!(
            restart_verdict(Some(0), "✓ 服务已重启\n"),
            (true, String::from("服务已重启"))
        );
        // 本机 0.x 在线重启是静默的（退出码 0、无输出），兜一句。
        assert_eq!(
            restart_verdict(Some(0), ""),
            (true, String::from("服务已重启"))
        );
    }

    #[test]
    fn verdict_failure_keeps_exit_code_and_two_lines() {
        let (ok, m) = restart_verdict(Some(1), "⚠ 服务未运行\n⚠ 无法启动\n第三行不要");
        assert!(!ok);
        assert!(m.contains("退出码 1"), "{m}");
        assert!(m.contains("服务未运行"), "{m}");
        assert!(!m.contains("第三行"), "{m}");
        // 没有退出码（被信号干掉等）也不能显示成 0。
        let (ok, m) = restart_verdict(None, "");
        assert!(!ok);
        assert!(m.contains("退出码 ?"), "{m}");
    }

    // —— 写回链路：真造一份迷你方案，跑一遍改 / 复制 / 移动 / 删 ——

    /// 临时目录里的一份方案：A 库（无分类、两列三行）+ B 库（有 `标点` / `个人` 两段）。
    fn fixture(tag: &str) -> (Rc<Store>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("wis-wire-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("a.dict.yaml"),
            "---\nname: A\ncolumns: [code, text, weight]\n...\na\t工\t180\naa\t式\t280\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("b.dict.yaml"),
            "---\nname: B\ncolumns: [code, text, weight]\n...\n---\nsort_name:个人\n####\nyfjd\t刘雨晨\n...\n---\nsort_name:标点\nq\t！\t150\n...\n",
        )
        .unwrap();
        let schema_path = dir.join("t.schema.toml");
        std::fs::write(
            &schema_path,
            concat!(
                "[schema]\nid = \"t\"\nname = \"测试方案\"\n\n",
                "[engine]\ntype = \"codetable\"\n\n",
                "[[dictionaries]]\nid = \"a\"\nlabel = \"A库\"\npath = \"a.dict.yaml\"\ndefault = true\n\n",
                "[[dictionaries]]\nid = \"b\"\nlabel = \"B库\"\npath = \"b.dict.yaml\"\n",
            ),
        )
        .unwrap();

        let info = model::load_schema(&schema_path).expect("测试方案应能解析");
        let st = Rc::new(Store::default());
        let mut cache = HashMap::new();
        for d in &info.dicts {
            cache.insert(d.key.clone(), Rc::new(model::load_dict(d).unwrap()));
        }
        *st.cache.borrow_mut() = cache;
        *st.schema.borrow_mut() = Some(Rc::new(info));
        (st, dir)
    }

    fn read(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap()
    }

    #[test]
    fn update_rewrites_one_line_and_keeps_others() {
        let (st, dir) = fixture("upd");
        let t = info_of(&st, 0, 0).expect("A 库第 1 条");
        assert_eq!((t.code.as_str(), t.text.as_str()), ("a", "工"));
        let m = apply_update(&st, &t, "a", "工工", edit::Weight::Set(200)).unwrap();
        assert!(m.contains("已修改"), "{m}");
        let s = read(&dir.join("a.dict.yaml"));
        assert!(s.contains("\na\t工工\t200\n"), "{s}");
        assert!(s.contains("\naa\t式\t280\n"), "别的行不能被碰到：{s}");
        assert!(dir.join("a.dict.yaml.bak").is_file(), "应留下备份");
    }

    #[test]
    fn update_refuses_when_line_no_longer_matches() {
        let (st, dir) = fixture("stale");
        let t = info_of(&st, 0, 0).unwrap();
        // 模拟「加载后文件被外部改过」：把第一行换掉。
        let p = dir.join("a.dict.yaml");
        let s = read(&p).replace("a\t工\t180", "a\t戈\t180");
        std::fs::write(&p, &s).unwrap();
        let e = apply_update(&st, &t, "a", "工工", edit::Weight::Keep).unwrap_err();
        assert!(e.contains("外部改动"), "{e}");
        assert_eq!(read(&p), s, "对不上时一个字节都不能写");
    }

    #[test]
    fn copy_to_other_dict_keeps_source_and_inserts_sorted() {
        let (st, dir) = fixture("copy");
        // B 库第 1 条 = 个人 / 刘雨晨（无权重）
        let t = info_of(&st, 1, 0).unwrap();
        let m = apply_place(&st, &t, 1, Some("标点"), edit::Order::Sorted, false).unwrap();
        assert!(m.contains("已复制"), "{m}");
        let b = read(&dir.join("b.dict.yaml"));
        assert!(b.contains("yfjd\t刘雨晨\n"), "源条目要保留：{b}");
        // q < yfjd，所以新行插在 q 之后、`...` 之前。
        assert!(b.contains("q\t！\t150\nyfjd\t刘雨晨\t0\n..."), "{b}");
        assert!(read(&dir.join("a.dict.yaml")).contains("工"));
    }

    #[test]
    fn move_inside_same_file_removes_then_inserts() {
        let (st, dir) = fixture("move");
        let t = info_of(&st, 1, 0).unwrap(); // 个人 / 刘雨晨
        let m = apply_place(&st, &t, 1, Some("标点"), edit::Order::Sorted, true).unwrap();
        assert!(m.contains("已移动"), "{m}");
        let b = read(&dir.join("b.dict.yaml"));
        assert_eq!(
            b.matches("yfjd\t刘雨晨").count(),
            1,
            "同文件移动只该剩一条：{b}"
        );
        assert!(!b.contains("####\nyfjd"), "原位置应已删除：{b}");
    }

    #[test]
    fn move_to_other_file_deletes_from_source() {
        let (st, dir) = fixture("xfile");
        let t = info_of(&st, 1, 0).unwrap(); // B / 个人 / 刘雨晨
        apply_place(&st, &t, 0, None, edit::Order::Append, true).unwrap();
        assert!(!read(&dir.join("b.dict.yaml")).contains("刘雨晨"));
        let a = read(&dir.join("a.dict.yaml"));
        assert!(
            a.contains("aa\t式\t280\nyfjd\t刘雨晨\t0"),
            "应追加到 A 库末尾：{a}"
        );
    }

    #[test]
    fn delete_and_hide_touch_only_that_line() {
        let (st, dir) = fixture("del");
        let t = info_of(&st, 0, 1).unwrap(); // aa / 式
        apply_delete(&st, &t).unwrap();
        let s = read(&dir.join("a.dict.yaml"));
        assert!(!s.contains("式"), "{s}");

        let t = info_of(&st, 0, 0).unwrap();
        apply_hide(&st, &t, true).unwrap();
        let s = read(&dir.join("a.dict.yaml"));
        assert!(s.contains("\n#a\t工\t180\n"), "{s}");
        // 再解析：这条应进「注释」而不是正文
        let meta = meta_at(&st, 0).unwrap();
        let c = model::load_dict(&meta).unwrap();
        assert_eq!(c.active, 0, "都删/注释光了");
        assert_eq!(c.commented_len(), 1);
    }

    #[test]
    fn refresh_rebuilds_rows_after_write() {
        let (st, dir) = fixture("refresh");
        let ui = Ui::new();
        // 左列行表本来是 `load_path` 建的，这里手动搭一份（测试不走文件选择器）。
        let rows = {
            let schema = st.schema.borrow();
            build_dict_rows(&st, schema.as_ref().unwrap())
        };
        ui.dicts.set(rows);
        ui.sel.set(String::from("d:b"));
        assert!(select(&st, &ui, "d:b").is_ok());
        let before = ui.rows.with(Vec::len);
        assert_eq!(before, 2, "B 库两条");

        let t = info_of(&st, 1, 0).unwrap();
        apply_delete(&st, &t).unwrap();
        refresh_after_write(&st, &ui, &[1], None);
        assert_eq!(ui.rows.with(Vec::len), 1, "删掉一条后表格应只剩一条");
        // 左列计数也要跟着掉
        let n = ui
            .dicts
            .with(|v| v.iter().find(|r| r.key == "d:b").and_then(|r| r.count));
        assert_eq!(n, Some(1), "左列条数 {n:?}");
        let _ = dir;
    }

    #[test]
    fn commit_edit_rejects_bad_input_before_touching_the_file() {
        let (st, dir) = fixture("commit");
        let ui = Ui::new();
        let t = info_of(&st, 0, 0).unwrap();
        let p = dir.join("a.dict.yaml");
        let before = read(&p);

        // 空编码 / 只有空白的词条
        let e = commit_edit(&st, &ui, &t, "  ", "工", "180").unwrap_err();
        assert!(e.contains("不能为空"), "{e}");
        let e = commit_edit(&st, &ui, &t, "a", "  \n ", "").unwrap_err();
        assert!(e.contains("不能为空"), "{e}");
        // 列是用 Tab 分的，框里再出现 Tab 会多切一列
        let e = commit_edit(&st, &ui, &t, "a\tb", "工", "").unwrap_err();
        assert!(e.contains("制表符"), "{e}");
        let e = commit_edit(&st, &ui, &t, "a", "工\t工", "").unwrap_err();
        assert!(e.contains("制表符"), "{e}");
        // 权重框里有内容就必须是整数
        let e = commit_edit(&st, &ui, &t, "a", "工", "1o0").unwrap_err();
        assert!(e.contains("整数"), "{e}");

        assert_eq!(read(&p), before, "校验失败时一个字节都不能写");

        // 空权重 = 不动权重（不是写 0）
        let m = commit_edit(&st, &ui, &t, " a ", "工 \r\n", "").unwrap();
        assert!(m.contains("已修改"), "{m}");
        let s = read(&p);
        assert!(
            s.contains("\na\t工\t180\n"),
            "应保留原权重 180 并去掉首尾空白：{s}"
        );
    }

    #[test]
    fn commit_edit_writes_weight_when_given() {
        let (st, dir) = fixture("commitw");
        let t = info_of(&st, 0, 1).unwrap(); // aa / 式 / 280
        commit_edit(&st, &Ui::new(), &t, "ab", "式", "300").unwrap();
        assert!(read(&dir.join("a.dict.yaml")).contains("\nab\t式\t300\n"));
    }

    /// 「加词」：插入走排序位、追加走段末，两条都得留下备份。
    #[test]
    fn add_inserts_sorted_or_appends_into_the_category() {
        let (st, dir) = fixture("add");
        let spot = AddSpot {
            dst: 1,
            sort: Some("标点"),
            order: edit::Order::Sorted,
        };
        let m = commit_add(&st, spot, " qq ", "句号", "150").unwrap();
        assert!(m.contains("已加词"), "{m}");
        let b = read(&dir.join("b.dict.yaml"));
        // q < qq：插在 q 之后、段末 `...` 之前
        assert!(b.contains("q\t！\t150\nqq\t句号\t150\n..."), "{b}");
        assert!(dir.join("b.dict.yaml.bak").is_file(), "应留下备份");

        // 追加：无视编码顺序，直接落到分类最下面
        let spot = AddSpot {
            dst: 1,
            sort: Some("个人"),
            order: edit::Order::Append,
        };
        commit_add(&st, spot, "a", "追加", "").unwrap();
        let b = read(&dir.join("b.dict.yaml"));
        assert!(b.contains("yfjd\t刘雨晨\na\t追加\t0"), "{b}");
    }

    #[test]
    fn add_rejects_bad_input_before_touching_the_file() {
        let (st, dir) = fixture("addbad");
        let spot = AddSpot {
            dst: 0,
            sort: None,
            order: edit::Order::Append,
        };
        let p = dir.join("a.dict.yaml");
        let before = read(&p);
        for (c, t, w) in [
            ("", "工", "1"),
            ("aa", "   ", ""),
            ("a\tb", "工", ""),
            ("aa", "工\t工", ""),
            ("aa", "工", "１８０"),
        ] {
            assert!(commit_add(&st, spot, c, t, w).is_err(), "{c:?}/{t:?}/{w:?}");
        }
        assert_eq!(read(&p), before, "校验失败时一个字节都不能写");
    }

    /// 现有词条列表收「编码或词条相同 + 没被注释」的条目，停用词库也列。
    #[test]
    fn conflicts_list_same_code_and_skip_hidden_ones() {
        let (st, _dir) = fixture("conf");
        // A 库第 1 条是 a / 工 / 180（A 是主库 → 启用）。
        let hits = find_conflicts(&st, "a", "", 10);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!((hits[0].code.as_str(), hits[0].text.as_str()), ("a", "工"));
        assert_eq!(hits[0].weight, "180");
        assert_eq!(hits[0].source, "A");
        assert!(hits[0].enabled, "主库应当是启用的（绿点）");
        // 定位信息得指得回原条目：右键「注释隐藏 / 直接删除」靠它。
        assert_eq!((hits[0].dict, hits[0].ei), (0, 0));
        assert!(find_conflicts(&st, "", "", 10).is_empty());

        // B 库没启用，但它的条目照样列出来（灰点）：同一个编码压在停用词库里，
        // 等启用那天才会真撞上，看不看得见由人自己判断。
        let hits = find_conflicts(&st, "q", "", 10);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].source, "B");
        assert!(!hits[0].enabled, "B 库没启用，应当是灰点");

        // 注释掉之后就不算重码了（它现在不参与打字）。
        let t = info_of(&st, 0, 0).unwrap();
        apply_hide(&st, &t, true).unwrap();
        let meta = meta_at(&st, 0).unwrap();
        st.cache
            .borrow_mut()
            .insert(meta.key.clone(), Rc::new(model::load_dict(&meta).unwrap()));
        assert!(find_conflicts(&st, "a", "", 10).is_empty());
    }

    #[test]
    fn conflicts_also_match_text_and_mark_why() {
        let (st, _dir) = fixture("conftext");
        // 只输词条：命中的是同一张 A 库里的那一条，原因是「词条」。
        let hits = find_conflicts(&st, "", "式", 10);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!((hits[0].code.as_str(), hits[0].text.as_str()), ("aa", "式"));
        assert_eq!(hits[0].why, HitWhy::Text);

        // 停用词库里的词条也一样列（灰点）。
        let hits = find_conflicts(&st, "", "刘雨晨", 10);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].source, "B");
        assert!(!hits[0].enabled);
        assert_eq!(hits[0].why, HitWhy::Text);

        // 编码和词条同时给，且指向同一条 → 标记「两者」，不能重复列两次。
        let hits = find_conflicts(&st, "a", "工", 10);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].why, HitWhy::Both);
    }

    #[test]
    fn commented_code_is_marked_in_cell_not_in_background() {
        // 注释词条只改编码文字，不再靠染背景区分；剪贴板拿到的仍是干净编码。
        assert_eq!(code_cell("i", true), "#i");
        assert_eq!(code_cell("i", false), "i");
        assert_eq!(strip_tag("#i"), "i");
        assert_eq!(strip_tag("i"), "i");
    }

    #[test]
    fn commented_view_lists_hidden_entries_with_hash_prefix() {
        let (st, _dir) = fixture("comview");
        let t = info_of(&st, 0, 0).unwrap(); // a / 工 / 180
        apply_hide(&st, &t, true).unwrap();
        let meta = meta_at(&st, 0).unwrap();
        st.cache
            .borrow_mut()
            .insert(meta.key.clone(), Rc::new(model::load_dict(&meta).unwrap()));

        let ui = Ui::new();
        select_merged(&st, &ui, true).unwrap();
        let rows = ui.rows.get();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0][0], "#a", "注释词条在编码前加 #");
        assert_eq!(rows[0][1], "工");
        // 注释不再吃底色：这一行没有任何淡染标记。
        assert_eq!(ui.marks.get()[0], RowMark { dup_code: false });
    }
}

fn main() -> eframe::Result<()> {
    #[cfg(all(windows, not(debug_assertions)))]
    silence_stdio();
    ui::run()
}
