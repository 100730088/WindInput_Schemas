//! WindInput_Schemas —— WindInput 输入法方案 / 词库浏览与检索工具。
//!
//! 顶部是方案文件（`*.schema.toml`）的路径栏；左侧列出方案 `[[dictionaries]]` 引用的
//! 每个词库文件（主标题取词库 YAML 头部 `name:`，副标题是文件名）；右侧是选中词库的
//! 全部词条（虚拟滚动表格，几万行也不卡），支持即时检索、右键复制与**就地编辑**
//! （修改 / 复制到 / 移动到 / 删除 / 注释隐藏，都会先备份成 `.bak` 再写回）。

// 双击启动不要弹控制台黑窗：release 用 Windows GUI 子系统。
// debug 保留控制台，方便 `cargo run` 时看 panic / 调试输出。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod detail_table;
mod edit;
mod encoder;
mod model;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windui::core::EventCtx;
use windui::event::{CursorShape, Key, MenuRequest};
use windui::prelude::*;


/// 首次启动默认指向的方案文件（探测不到清风配置时的兜底）。
const DEFAULT_SCHEMA: &str = r"R:\Temp\schemas\ime_wubi86.schema.toml";

/// 加词窗口的稳定 key：确认窗写入成功后要跨窗口关掉它。
const ADD_WINDOW_KEY: &str = "windinput-schemas:add-entry";

/// 左列最上面那行「全部已启用词条」的虚拟 key（不是方案里真实存在的词库）。
const ALL_KEY: &str = "#all:enabled";

/// 「全部注释词条」的虚拟 key：所有词库里被 `#` 注释掉的那些条目合成一张表。
const ALL_COM_KEY: &str = "#all:commented";

/// 程序图标：📝。PNG 编译进 exe，运行时解码成 RGBA 交给窗口（任务栏 / Alt-Tab）。
/// `Window::icon` 不会继承主窗设置，所以每个窗口都各调一次。
fn memo_icon() -> IconSource {
    let img = windui::render::image::Image::from_png_bytes(include_bytes!("memo_icon.png"))
        .expect("内置程序图标解码失败");
    WindowIcon::from_image(&img)
        .expect("内置程序图标像素无效")
        .into()
}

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
    marks: Signal<Vec<detail_table::RowMark>>,
    /// 右侧表格的选中行（真实行下标）：单击 / ↑↓ / PageUp·Dn 都写它，换视图即清空。
    row_sel: Signal<Option<usize>>,
    /// 搜索框文本。
    query: Signal<String>,
    /// 匹配模式（分段控件的下标）：0 = 模糊（子串包含），1 = 精确（整串相等）。默认精确。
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

/// 词组编码检查窗口尺寸。
const CHECK_W: i32 = 780;
const CHECK_H: i32 = 560;

/// 检查一条词条的编码是否符合当前方案的 `[encoder]` 规则。
///
/// `Encoder::candidates` 已包含单字直取、多字 formula、多编码字候选展开与字数上限；
/// 这里只把「规则没覆盖 / 单字码缺失 / 无候选」统一归为“无法自动推算”，不算编码错误。
fn check_entry_code(enc: &encoder::Encoder, e: &model::Entry) -> CodeCheckRow {
    let text = e.text.trim();
    let candidates = enc.candidates(text);
    let expect = candidates.first().cloned().unwrap_or_default();
    let ok = if candidates.is_empty() {
        true
    } else {
        candidates.iter().any(|c| c == &e.code)
    };
    CodeCheckRow {
        dict_idx: 0,
        ei: 0,
        dict: String::new(),
        display_line: e.line + 1,
        code: e.code.clone(),
        expect,
        text: text.to_string(),
        ok,
    }
}

/// 按当前方案逐条核对编码：单字查词库原码，词组按 `[encoder]` 规则推算。
///
/// 范围固定为方案里启用的词库、且未注释的词条——注释词条本来就不参与输入，
/// 和「全部已启用词条」视图保持一致，不受搜索 / 重复筛选影响。
fn check_phrase_codes(st: &Rc<Store>) -> Result<(String, Vec<CodeCheckRow>), String> {
    let schema = st
        .schema
        .borrow()
        .clone()
        .ok_or_else(|| String::from("还没有载入方案文件"))?;
    let enc = encoder::Encoder::new(schema.encoder.clone(), build_char_codes(st));
    let cache = st.cache.borrow();

    let mut rows = Vec::new();
    let mut checked = 0usize;
    for (di, d) in schema.dicts.iter().enumerate().filter(|(_, d)| d.is_enabled()) {
        let Some(content) = cache.get(&d.key) else {
            continue;
        };
        for (ei, e) in content.entries.iter().enumerate().filter(|(_, e)| !e.commented) {
            checked += 1;
            let mut row = check_entry_code(&enc, e);
            row.dict = d.dict_name();
            // 右键「修正」要靠这两个下标回查原词条；写回时仍用原编码核对行号。
            row.dict_idx = di as u32;
            row.ei = ei as u32;
            rows.push(row);
        }
    }
    let title = if enc_has_rules(&schema.encoder) {
        format!(
            "按方案 [{}] 的 encoder 规则核对 {checked} 条已启用词条；单字按词库原码，词组按公式推算。规则未覆盖 / 缺单字码的词条标为「—」并跳过。",
            schema.name.trim()
        )
    } else {
        format!(
            "方案 [{}] 没有配置 [encoder]，只能核对单字原码；词组按「跳过」处理。",
            schema.name.trim()
        )
    };
    Ok((title, rows))
}

/// 方案是否至少有一条可用的取码规则（决定结果窗顶部那句提示）。
fn enc_has_rules(cfg: &encoder::Config) -> bool {
    cfg.max_word_length > 0 || !cfg.rules.is_empty()
}

/// 标题栏上的统计串；首次打开与点「刷新」共用同一份算法。
fn code_check_title(rows: &[CodeCheckRow]) -> String {
    let bad = rows.iter().filter(|r| !r.ok).count();
    let skipped = rows.iter().filter(|r| r.expect.is_empty()).count();
    let checked = rows.len();
    format!(
        "{checked} 条  ·  {} 条编码错误  ·  {skipped} 条跳过",
        fmt_count(bad)
    )
}

/// 「检查词组编码」结果窗口：标题栏统计 + 刷新 / 筛选 + 明细表 + 底部说明。
fn open_code_check(ctx: &mut EventCtx, st: &Rc<Store>, ui: &Ui) {
    let (summary, rows) = match check_phrase_codes(st) {
        Ok(v) => v,
        Err(e) => {
            ctx.toast_err(e);
            return;
        }
    };
    let title = code_check_title(&rows);
    let report = code_check_report(&rows);
    // 统计 / 说明 / 清单 / 明细都放进信号，刷新时一并更新，不必重开窗口。
    let summary_sig = signal(summary);
    let title_sig = signal(title);
    let report_sig = signal(report);
    let rows_sig = signal(rows);
    let st_w = st.clone();
    let ui_w = ui.clone();

    ctx.open_window(
        Window::new(String::from("词组编码检查"), CHECK_W, CHECK_H)
            .icon(memo_icon())
            .resizable(true)
            .centered(true)
            .frameless(true)
            .content(move || {
                code_check_body(
                    &st_w,
                    &ui_w,
                    summary_sig,
                    title_sig,
                    report_sig,
                    rows_sig,
                )
            }),
    );
}

/// 结果窗里的可复制清单（只列错误，附上来源 / 行号 / 建议编码）。
fn code_check_report(rows: &[CodeCheckRow]) -> String {
    let mut out = String::from("词条\t当前编码\t建议编码\t词库\t行号\n");
    for r in rows.iter().filter(|r| !r.ok) {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            r.text,
            r.code,
            if r.expect.is_empty() { "—" } else { &r.expect },
            r.dict,
            r.display_line
        ));
    }
    out
}

/// 一条检查结果转成主窗口明细表的行数据。
/// 列序：编码 / 词条 / 状态 / 建议编码 / 词条来源 / 行号。
fn code_check_cells(r: &CodeCheckRow) -> Vec<String> {
    vec![
        r.code.clone(),
        r.text.clone(),
        String::from(if !r.ok {
            "错误"
        } else if r.expect.is_empty() {
            "—"
        } else {
            "正确"
        }),
        if r.expect.is_empty() {
            String::new()
        } else {
            r.expect.clone()
        },
        r.dict.clone(),
        r.display_line.to_string(),
    ]
}

/// 检查窗口的自定义标题栏：统计串走信号，刷新后直接变，不必重建窗口。
fn check_title_bar(sub: Signal<String>) -> Element {
    Element::row()
        .width_match()
        .height(36)
        .padding_edges(Insets::new(16, 0, 0, 0))
        .spacing(9)
        .cross(Align::Center)
        .bg_role(Role::Surface)
        .border_role(Role::Divider, 1)
        .border_edges(Edges::BOTTOM)
        .window_drag()
        .child(
            Element::label("词组编码检查")
                .font_size(12.5)
                .font_weight(600)
                .fg_role(Role::TextSubtle)
                .max_lines(1),
        )
        .child(
            Element::label_signal(sub)
                .font_size(12.5)
                .fg_role(Role::Text)
                .max_lines(1)
                .truncate(Truncate::End),
        )
        .child(Element::flex_spacer())
        .child(
            Element::row()
                .height(36)
                .cross(Align::Center)
                .spacing(0)
                .child(Element::window_button(WindowButtonKind::Minimize))
                .child(Element::window_button(WindowButtonKind::Maximize))
                .child(Element::window_button(WindowButtonKind::Close)),
        )
}

fn code_check_body(
    st: &Rc<Store>,
    ui: &Ui,
    summary: Signal<String>,
    title: Signal<String>,
    report: Signal<String>,
    rows: Signal<Vec<CodeCheckRow>>,
) -> Element {
    // 打开即只看错误：检查窗口本来就是拿来修错的，正确条目要手动展开才看。
    let only_bad = signal(true);
    let table_rows = signal(Vec::<Vec<String>>::new());
    let table_marks = signal(Vec::<detail_table::RowMark>::new());
    let table_sel = signal(None);
    let visible = signal(Vec::<CodeCheckRow>::new());

    // 切筛选、点刷新都走这一条重建路径，行号与右键定位保持对齐。
    let rebuild = {
        let (rows_r, only_bad_r) = (rows, only_bad);
        let (table_rows_r, table_marks_r, table_sel_r, visible_r) =
            (table_rows, table_marks, table_sel, visible);
        Rc::new(move || {
            let picked: Vec<CodeCheckRow> = rows_r.with(|all| {
                all.iter()
                    .filter(|r| !only_bad_r.get() || !r.ok)
                    .cloned()
                    .collect()
            });
            table_rows_r.set(picked.iter().map(code_check_cells).collect());
            table_marks_r.set(
                picked
                    .iter()
                    .map(|r| detail_table::RowMark { dup_code: !r.ok })
                    .collect(),
            );
            table_sel_r.set(None);
            visible_r.set(picked);
        })
    };
    rebuild();

    let click_rows = table_rows;
    let menu_rows = {
        let visible_m = visible;
        let st_menu = st.clone();
        let ui_menu = ui.clone();
        move |row: usize| -> Vec<MenuItem> {
            let Some(r) = visible_m.with(|v| v.get(row).cloned()) else {
                return Vec::new();
            };
            // 正确 / 跳过的条目没有建议编码，不给「修正」。
            if r.ok || r.expect.is_empty() {
                return Vec::new();
            }
            let Some(t) = info_of(&st_menu, r.dict_idx, r.ei) else {
                return Vec::new();
            };
            // t.code 原样留给写回核对行号；只给编码框预填建议值。
            let expect = r.expect.clone();
            let st_click = st_menu.clone();
            let ui_click = ui_menu.clone();
            vec![MenuItem::run(
                "修正",
                move |ctx| {
                    open_edit_dialog_with_code(
                        ctx,
                        st_click.clone(),
                        ui_click.clone(),
                        t.clone(),
                        Some(expect.clone()),
                    );
                },
                false,
            )]
        }
    };

    let toggle = {
        let only_bad_t = only_bad;
        let rebuild_t = rebuild.clone();
        Element::row()
            .padding_xy(9, 4)
            .corner(5.0)
            .clickable()
            .cursor(CursorShape::Hand)
            .tooltip("默认只看错误；点一下查看全部，再点恢复")
            .bg_when(move || {
                if only_bad_t.get() {
                    windui::theme::current().palette.accent.scale_alpha(0.18)
                } else {
                    Color::TRANSPARENT
                }
            })
            .child(
                Element::label("只看错误")
                    .font_size(11.0)
                    .max_lines(1)
                    .fg_role_signal(
                        only_bad.map(|v| if *v { Role::AccentText } else { Role::TextMuted }),
                    ),
            )
            .on_click(move |_| {
                let v = !only_bad.get();
                only_bad.set(v);
                rebuild_t();
            })
    };
    let copy_btn = {
        let report_c = report;
        Element::button("复制错误清单")
            .neutral()
            .outline()
            .small()
            .on_click(move |ctx| {
                ctx.clipboard_set(&report_c.get());
                ctx.toast("已复制错误清单");
            })
    };
    let refresh_btn = {
        let st_r = st.clone();
        let rows_r = rows;
        let summary_r = summary;
        let title_r = title;
        let report_r = report;
        let rebuild_r = rebuild.clone();
        Element::button("刷新")
            .neutral()
            .outline()
            .small()
            .tooltip("按当前方案重新检查并更新下方列表")
            .on_click(move |ctx| match check_phrase_codes(&st_r) {
                Ok((s, fresh)) => {
                    let t = code_check_title(&fresh);
                    let r = code_check_report(&fresh);
                    rows_r.set(fresh);
                    summary_r.set(s);
                    title_r.set(t);
                    report_r.set(r);
                    rebuild_r();
                    ctx.toast_ok("已重新检查词组编码");
                }
                Err(e) => ctx.toast_err(e),
            })
    };

    Element::col()
        .fill()
        .bg_role(Role::Bg)
        .child(check_title_bar(title))
        .child(
            Element::row()
                .width_match()
                .padding_xy(14, 10)
                .cross(Align::Center)
                .spacing(8)
                .child(toggle)
                .child(Element::flex_spacer())
                .child(copy_btn)
                .child(refresh_btn),
        )
        .child(
            Element::stack()
                .weight(1.0)
                .width_match()
                .child(detail_table::detail_table(
                    table_rows,
                    table_marks,
                    table_sel,
                    vec![
                        ("编码", 0.70),
                        ("词条", 1.35),
                        ("状态", 0.55),
                        ("建议编码", 0.85),
                        ("词条来源", 1.15),
                        ("行号", 0.45),
                    ],
                    move |ctx: &mut EventCtx, row: usize| {
                        if let Some(t) =
                            click_rows.with(|v| v.get(row).and_then(|r| r.get(1)).cloned())
                        {
                            ctx.clipboard_set(&t);
                            ctx.toast(format!("已复制「{t}」"));
                        }
                    },
                    menu_rows,
                )),
        )
        .child(
            Element::col()
                .width_match()
                .padding_xy(14, 10)
                .spacing(4)
                .child(
                    Element::label_signal(summary)
                        .font_size(11.0)
                        .fg_role(Role::TextSubtle)
                        .max_lines(3)
                        .width_match(),
                ),
        )
}

/// 当前视图里「重复」的标记，按行下标对齐（下标就是右侧表格的行号）：
/// `by_code[i]` = 第 i 行的编码在视图里出现 ≥2 次，`by_text[i]` 同理看词条文字。
///
/// 用行下标而不是字符串集合：筛选时一次 bool 判断，不必逐行做 map 查询 / 小写化。
struct DupFlags {
    by_code: Vec<bool>,
    by_text: Vec<bool>,
}

/// 一条词组编码检查结果。
#[derive(Clone, PartialEq)]
struct CodeCheckRow {
    /// 方案里的词库下标 + 词条下标：右键「修正」据此回查原条目。
    dict_idx: u32,
    ei: u32,
    dict: String,
    /// 源文件行号（1 基），只用于展示 / 复制清单；写回定位仍走 `TargetInfo::line`。
    display_line: usize,
    code: String,
    expect: String,
    text: String,
    ok: bool,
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
    let mut bo = format!("base_order（分档）= {}", d.base_order);
    if let Some(w) = d.default_weight {
        bo.push_str(&format!("  ·  default_weight = {w}"));
    }
    lines.push(bo);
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
                marks.push(detail_table::RowMark {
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
                marks.push(detail_table::RowMark {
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
    ui.d_counts
        .set(if needle.is_empty() && !any_dup && (!want_com || only_com) {
            detail
        } else {
            format!("命中 {} / {} 条", fmt_count(shown), fmt_count(total))
        });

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

fn fmt_count(n: usize) -> String {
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
        if !p.is_empty()
            && !paths
                .iter()
                .any(|x: &String| x.eq_ignore_ascii_case(&p))
        {
            paths.push(p);
        }
    }
    // 路径分隔符会破坏 signal==选项 的相等判定（打勾靠它）：
    // argv 里的 `X:/...` 经 Path 处理后仍是正斜杠，而 schema_folders 生成的是反斜杠。
    // 当前目录若与某个候选只是分隔符不同，就把 signal 对齐到候选文本，勾才会出现。
    let norm = |s: &str| s.replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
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
            p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("toml"))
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
    if name.len() > SUFFIX.len() && name[name.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX)
    {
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
    v.get("schema")?
        .get("active")?
        .as_str()
        .map(str::to_string)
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
fn apply_folder(ctx: Option<&mut EventCtx>, st: &Rc<Store>, ui: &Ui, raw: &str) {
    ui.schema_dir.set(resolve_folder(ui, raw));
    refresh_folder_candidates(ui);
    let pairs = schema_file_pairs(&ui.schema_dir.get());
    let shorts: Vec<String> = pairs.iter().map(|(s, _)| s.clone()).collect();
    let fulls: Vec<String> = pairs.into_iter().map(|(_, f)| f).collect();
    ui.schema_opts.set(shorts.clone());
    ui.schema_paths.set(fulls);
    if shorts.is_empty() {
        ui.schema_file.set(String::new());
        ui.status.set(String::from("这个文件夹下没有 *.toml 方案文件"));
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
fn apply_schema_file(ctx: &mut EventCtx, st: &Rc<Store>, ui: &Ui, raw: &str) {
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
    let err = out.try_clone().map_err(|e| format!("建临时文件失败：{e}"))?;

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

    let child = cmd.spawn().map_err(|e| format!("启动 {} 失败：{e}", exe.display()))?;
    *st.restart.borrow_mut() = Some(RestartJob {
        child,
        log,
        started: Instant::now(),
    });
    ui.status
        .set(format!("正在重启服务：wind_input restart（{}）", exe.display()));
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
fn poll_restart(ctx: &mut EventCtx, st: &Store, ui: &Ui) {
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
fn restart_service_click(ctx: &mut EventCtx, st: &Rc<Store>, ui: &Ui) {
    if st.restart.borrow().is_some() {
        ctx.toast("上一次重启还没结束，稍等一下…");
        return;
    }
    let Some(exe) = running_wind_input() else {
        let m = String::from(
            "WindInput 服务未运行：没找到正在运行的 wind_input.exe，无法重启",
        );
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

/// 「重启服务」按钮：状态点放在文字前，绿 = 服务在线，红 = 没找到进程。
fn svc_button(st: &Rc<Store>, ui: &Ui) -> Element {
    let click = {
        let st_c = st.clone();
        let ui_c = ui.clone();
        move |ctx: &mut EventCtx| restart_service_click(ctx, &st_c, &ui_c)
    };

    // 状态点放在按钮**里面**、文字前面：绿 = 找到正在运行的服务进程，红 = 没找到
    // （此时点按钮必然失败）。
    //
    // 不能直接用 `Element::button` —— 按钮只有一个文字标签，塞不进第二种颜色。
    // 所以按「描边小按钮」的样子自绘一个（同高、圆角、1px 分隔线描边），
    // `clickable()` 自带 hover 叠层与手型光标，点起来和真按钮没有区别。
    //
    // 圆点用**小方块+圆角**画（与左列词库名前面那个点同一尺寸 6×6），不用 `●` 字形：
    // 字形的大小随字号与字体走，跟左列的点对不齐，而且 8 号字打出来只有 4~5px。
    let dot = Element::col()
        .width(6)
        .height(6)
        .corner(3.0)
        .bg_when({
            let alive = ui.svc_alive;
            move || {
                if alive.get() {
                    Role::Success
                } else {
                    Role::Danger
                }
                .resolve(&windui::theme::current())
            }
        })
        .tooltip(ui.svc_alive.map(|a| {
            String::from(if *a {
                "WindInput 服务在线：已找到正在运行的 wind_input.exe"
            } else {
                "没找到正在运行的 wind_input.exe：服务未运行，点按钮会失败"
            })
        }));

    Element::row()
        .cross(Align::Center)
        .spacing(6)
        .height(windui::theme::current().metrics.control_h_sm)
        .padding_xy(10, 0)
        .corner(6.0)
        .border_role(Role::TextMuted, 1)
        .clickable()
        .cursor(CursorShape::Hand)
        .tooltip(ui.svc_tip)
        .child(dot)
        .child(
            Element::label("重启服务")
                .font_size(12.5)
                .max_lines(1)
                .fg_role(Role::Text),
        )
        .on_click(click)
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

fn main() {
    #[cfg(all(windows, not(debug_assertions)))]
    silence_stdio();

    let ui = Ui::new();
    let st = Rc::new(Store::default());

    // 位置参数：`WindInput_Schemas.exe <方案.schema.toml> [edit]`
    //
    // 只认 argv[1] / argv[2]：`--click 1085 132` 这类参数**值**同样不以 `-` 开头，
    // 把它们也当位置参数会误判。第三个参数写 `edit` 时只开加词窗口，不建主窗口
    // （从别的工具 / 快捷方式直接「往词库里加一条」时用，不必先看整张表）。
    let argv: Vec<String> = std::env::args().collect();
    let pos_schema = argv.get(1).filter(|a| !a.starts_with('-')).cloned();
    let edit_only = pos_schema.is_some() && argv.get(2).is_some_and(|a| a.eq_ignore_ascii_case("edit"));

    let start = pos_schema
        .or_else(|| arg_value("--schema"))
        .unwrap_or_else(default_program_schema);
    // 参数路径拆成两栏：左文件夹、右文件名。再刷新左栏自动探测候选和右栏 toml 列表。
    let (start_dir, start_file) = split_schema_path(&start);
    ui.schema_dir.set(start_dir);
    ui.schema_file.set(strip_schema_suffix(&start_file));
    refresh_folder_candidates(&ui);
    let pairs = schema_file_pairs(&ui.schema_dir.get());
    ui.schema_opts
        .set(pairs.iter().map(|(s, _)| s.clone()).collect());
    ui.schema_paths
        .set(pairs.into_iter().map(|(_, f)| f).collect());
    if let Err(e) = load_path(&st, &ui, &start) {
        ui.summary.set(format!("载入失败：{e}"));
        ui.status.set(e);
        ui.hint.set(String::from("请在上方选择一份 *.schema.toml"));
    }

    // —— 主题：每次启动都深色（不读也不写任何配置文件）；`--theme light` 仅供调试/截图用 ——
    let mut want_dark = true;
    if let Some(v) = arg_value("--theme") {
        want_dark = !v.trim().eq_ignore_ascii_case("light");
    }

    if edit_only {
        run_edit_only(&st, ui, want_dark);
        return;
    }

    // `--dict <id|name|文件名片段>`：便于从命令行 / 快捷方式直接定位到某张词库。
    if let Some(want) = arg_value("--dict") {
        let key = ui.dicts.with(|v| {
            v.iter()
                .filter(|r| !r.header)
                .find(|r| r.key == want || r.name == want || r.name.contains(&want))
                .or_else(|| {
                    v.iter()
                        .filter(|r| !r.header)
                        .find(|r| r.file_name.contains(&want))
                })
                .map(|r| r.key.clone())
        });
        if let Some(k) = key {
            let _ = select(&st, &ui, &k);
        }
    }
    if let Some(q) = arg_value("--search") {
        ui.query.set(q);
        apply_filter(&st, &ui);
    }

    let dark = signal(want_dark);

    let mut app = App::new("WindInput词库管理", 1180, 760)
        // 无系统标题栏：方案文件那一行直接画进标题栏（自绘标题栏 + 自带窗口按钮）。
        .frameless()
        .icon(memo_icon())
        .theme(app_theme(want_dark));
    let theme_h = app.theme_handle();

    // Ctrl+F 聚焦搜索框；Esc 只清空搜索，**绝不关闭主窗口**。
    // 框架的兜底是「shortcut 返回 false 就关窗」，所以这里无论搜索框空不空都返回 true 吃掉 Esc。
    let focus_search = signal(0u64);
    let app = {
        let ui_k = ui.clone();
        app.on_shortcut(move |_ctx, ev| {
            if !ev.pressed {
                return false;
            }
            if ev.ctrl && matches!(ev.key, Key::Char('f')) {
                focus_search.update(|n| *n += 1);
                return true;
            }
            if ev.key == Key::Escape {
                if !ui_k.query.get().trim().is_empty() {
                    ui_k.query.set(String::new());
                }
                return true;
            }
            false
        })
    };

    // 输入即筛：text_input 没有 on_change，这里用 150ms 的一条轮询比信号版本号。
    // 回调没写信号时框架不出帧（「空闲零 CPU」），所以轮询本身不产生绘制成本。
    let last_query = Rc::new(Cell::new(ui.query.version()));
    // 服务进程状态不必跟着 150ms 的节奏查：每 15 拍（≈2.25s）扫一次进程表就够。
    // 只有值真的变了才写信号 —— `Signal::set` 无论如何都会整窗重画。
    let ticks = Rc::new(Cell::new(0u32));
    let app = {
        let st_i = st.clone();
        let ui_i = ui.clone();
        let last = last_query.clone();
        let ticks_i = ticks.clone();
        app.on_interval(Duration::from_millis(150), move |ctx| {
            let v = ui_i.query.version();
            if v != last.get() {
                last.set(v);
                apply_filter(&st_i, &ui_i);
            }
            poll_restart(ctx, &st_i, &ui_i);
            poll_service_status(&st_i, &ui_i, &ticks_i);
        })
    };

    let ratio = signal(0.26f32);
    let root = Element::col()
        .fill()
        .bg_role(Role::Bg)
        .on_drop_files({
            let st_d = st.clone();
            let ui_d = ui.clone();
            move |ctx, paths| {
                let Some(p) = paths
                    .iter()
                    .find(|p| {
                        let n = p.to_string_lossy().to_ascii_lowercase();
                        n.ends_with(".toml")
                    })
                    .cloned()
                else {
                    ctx.toast_err("请拖入一份 *.schema.toml");
                    return;
                };
                let s = p.display().to_string();
                let before = ui_d.loaded_path.get();
                apply_schema_file(ctx, &st_d, &ui_d, &s);
                if ui_d.loaded_path.get() != before {
                    ctx.toast(format!("已载入 {}", p.display()));
                }
            }
        })
        .child(title_bar(&ui, &st, dark, theme_h.clone()))
        .child(
            Element::split_opts(
                Axis::Horizontal,
                sidebar(&ui, &st),
                detail_pane(&ui, &st, focus_search),
                ratio,
                SplitOpts {
                    thickness: 6,
                    min: 0.16,
                    max: 0.55,
                },
            )
            .weight(1.0),
        )
        .child(status_bar(&ui));

    app.screenshot_from_args().content(root).run();
}

/// `WindInput_Schemas.exe <方案.schema.toml> edit`：只开加词窗口（没有主窗口）。
///
/// 主窗口那套信号（搜索 / 筛选 / 表格）一概不建：这里只需要「写一条新词条」，
/// 重码列表也是直接扫 `st.cache` 得来的，用不上表格那套。
fn run_edit_only(st: &Rc<Store>, ui: Ui, want_dark: bool) {
    let init = add_init(st);
    let app = App::new("加词", ADD_W, add_height())
        .frameless()
        .icon(memo_icon())
        // 与主窗里的加词子窗共用 key，确认写入后可由确认窗跨窗口关闭。
        .single_window(ADD_WINDOW_KEY)
        // 单开加词窗时居中显示：命令直通车一键唤起，别落到角落里。
        .centered()
        .theme(app_theme(want_dark));
    // 单开加词窗也要收重启结果：否则勾选「写入后重启服务」后，`wind_input restart`
    // 的子进程没人 try_wait，状态栏永远停在「正在重启」。
    let st_p = st.clone();
    let ui_p = ui.clone();
    let ticks = Rc::new(Cell::new(0u32));
    let app = app.on_interval(Duration::from_millis(150), move |ctx| {
        poll_restart(ctx, &st_p, &ui_p);
        poll_service_status(&st_p, &ui_p, &ticks);
    });

    let Some(init) = init else {
        // 方案里一张能写的词库都没有：给句说明，别开个空窗让人干瞪眼。
        let file_name = add_title_text(st);
        let file_name = if file_name.is_empty() {
            loaded_file_name(&ui)
        } else {
            file_name
        };
        let body = Element::col()
            .fill()
            .bg_role(Role::Bg)
            .child(popup_title_bar("加词", file_name))
            .child(
                Element::col()
                    .fill()
                    .padding(18)
                    .child(
                        Element::label("这份方案里没有可写入的词库（[[dictionaries]] 全都不存在）")
                            .font_size(12.0)
                            .fg_role(Role::TextMuted)
                            .width_match(),
                    ),
            );
        app.screenshot_from_args().content(body).run();
        return;
    };

    let body = add_body(st.clone(), ui, init);
    app.screenshot_from_args().content(body).run();
}

/// 自绘标题栏（窗口是无边框的）：程序标题 + 方案文件路径栏 + 工具按钮 + 窗口按钮。
/// 整条可拖动移窗；输入框与按钮是可聚焦控件，不会被当成拖动区吞掉点击。
fn title_bar(ui: &Ui, st: &Rc<Store>, dark: Signal<bool>, theme_h: ThemeHandle) -> Element {
    // 左栏：文件夹，可手输 / 下拉选自动探测目录 / 用「浏览…」选。
    let dir_input = {
        let st_c = st.clone();
        let ui_c = ui.clone();
        Element::combo_box(ui.schema_dir, Vec::<String>::new())
            .options_signal(ui.dir_opts)
            .width(320)
            .on_commit(move |ctx| {
                apply_folder(Some(ctx), &st_c, &ui_c, &ui_c.schema_dir.get());
            })
    };

    // 右栏：上面文件夹里的 *.toml，只显示文件名（长路径在弹层里会折行裁字）。
    let file_input = {
        let st_c = st.clone();
        let ui_c = ui.clone();
        Element::combo_box(ui.schema_file, Vec::<String>::new())
            .options_signal(ui.schema_opts)
            .width(240)
            .on_commit(move |ctx| {
                apply_schema_file(ctx, &st_c, &ui_c, &ui_c.schema_file.get());
            })
    };

    let browse = {
        let st_c = st.clone();
        let ui_c = ui.clone();
        Element::button("浏览…").small().on_click(move |ctx| {
            let start = ui_c.schema_dir.get();
            let mut dlg = PickDialog::new().title("选择 WindInput 方案文件夹");
            if Path::new(&start).is_dir() {
                dlg = dlg.directory(&start);
            }
            let st_r = st_c.clone();
            let ui_r = ui_c.clone();
            ctx.request_pick_folder(dlg, move |picked| {
                let Some(p) = picked else { return };
                apply_folder(None, &st_r, &ui_r, &p.display().to_string());
            });
        })
    };

    let reload = {
        let st_c = st.clone();
        let ui_c = ui.clone();
        Element::button("重新加载")
            .neutral()
            .outline()
            .small()
            .on_click(move |ctx| {
                // 服务刚起来的话，这一下就能扫到两个自动探测的 schemas 目录。
                refresh_folder_candidates(&ui_c);
                let pairs = schema_file_pairs(&ui_c.schema_dir.get());
                ui_c.schema_opts
                    .set(pairs.iter().map(|(s, _)| s.clone()).collect());
                ui_c.schema_paths
                    .set(pairs.into_iter().map(|(_, f)| f).collect());
                let p = schema_full_path(&ui_c);
                if let Err(e) = load_path(&st_c, &ui_c, &p) {
                    ui_c.status.set(e.clone());
                    ctx.toast_err(e);
                }
            })
    };

    // 左上角 ☰ 菜单：把「主题切换 / 帮助」收进这里，标题栏不再平铺这两个按钮。
    // 文案随主题走：当前深色时显示「浅色」，点它就切过去（只在本次运行内生效）。
    let menu_btn = {
        let theme_m = theme_h.clone();
        Element::button("☰")
            .neutral()
            .outline()
            .small()
            .width(34)
            .tooltip("菜单：切换主题 / 打开帮助")
            .on_click(move |ctx| {
                // `dark` 是 Copy 信号：直接按值捕获，不要在每次点击时再 clone。
                let d = dark;
                let t = theme_m.clone();
                let theme_item = MenuItem::run(
                    String::from(if d.get() { "浅色" } else { "深色" }),
                    move |ctx| {
                        let v = !d.get();
                        d.set(v);
                        t.set(app_theme(v));
                        ctx.toast(if v {
                            "已切换到深色模式"
                        } else {
                            "已切换到浅色模式"
                        });
                    },
                    false,
                );
                let items = vec![
                    theme_item,
                    MenuItem::separator(),
                    MenuItem::run("帮助", open_help, false),
                ];
                let mut req = MenuRequest::below(ctx.bounds(), items);
                req.click_through = false;
                ctx.show_menu_request(req);
            })
    };

    Element::row()
        .width_match()
        .height(46)
        .padding_edges(Insets::new(16, 0, 0, 0))
        .spacing(9)
        .cross(Align::Center)
        .bg_role(Role::Surface)
        .border_role(Role::Divider, 1)
        .border_edges(Edges::BOTTOM)
        .window_drag()
        // 左上角 ☰：主题 / 帮助都在它的菜单里。
        .child(menu_btn)
        .child(
            Element::label("WindInput词库管理")
                .font_size(12.5)
                .font_weight(600)
                .fg_role(Role::Text)
                .max_lines(1),
        )
        .child(dir_input)
        .child(file_input)
        // 浏览 / 重新加载 紧贴双栏路径区右侧；服务按钮与窗口按钮留在最右。
        .child(browse)
        .child(reload)
        .child(Element::flex_spacer())
        // 切完外观顺手就能让服务重新读配置 / 词库。
        .child(svc_button(st, ui))
        .child(
            Element::row()
                .height(46)
                .cross(Align::Center)
                .spacing(0)
                .child(Element::window_button(WindowButtonKind::Minimize))
                .child(Element::window_button(WindowButtonKind::Maximize))
                .child(Element::window_button(WindowButtonKind::Close)),
        )
}

/// 帮助窗口尺寸。
const HELP_W: i32 = 560;
const HELP_H: i32 = 540;

/// 「帮助」按钮：简要使用说明 + 清风输入法命令直通车配置（可一键复制）。
fn open_help(ctx: &mut EventCtx) {
    ctx.open_window(
        Window::new("使用说明", HELP_W, HELP_H)
            .icon(memo_icon())
            .resizable(true)
            .centered(true)
            .frameless(true)
            .content(help_body),
    );
}

/// 帮助窗标题栏：与确认框同款窄条，只带标题与关闭按钮。
fn help_title_bar() -> Element {
    Element::row()
        .width_match()
        .height(36)
        .padding_edges(Insets::new(16, 0, 0, 0))
        .cross(Align::Center)
        .bg_role(Role::Surface)
        .border_role(Role::Divider, 1)
        .border_edges(Edges::BOTTOM)
        .window_drag()
        .child(
            Element::label("使用说明")
                .font_size(13.0)
                .font_weight(600)
                .fg_role(Role::Text)
                .max_lines(1),
        )
        .child(Element::flex_spacer())
        .child(Element::window_button(WindowButtonKind::Close))
}

/// 命令直通车的两条配置原文：展示与「复制」共用这一份（raw string 保住反斜杠）。
const CC_COMMANDS: [&str; 2] = [
    r#"$CC("📝词库管理",proc.run("${USER_DATA}\Tools\WindInput_Schemas.exe", "${USER_DATA}\schemas\ime_wubi86.schema.toml"))"#,
    r#"$CC("📥快捷加词",proc.run("${USER_DATA}\Tools\WindInput_Schemas.exe", "${USER_DATA}\schemas\ime_wubi86.schema.toml","edit"))"#,
];

fn help_body() -> Element {
    let head = |s: &str| {
        Element::label(String::from(s))
            .font_size(13.0)
            .font_weight(600)
            .fg_role(Role::Text)
            .max_lines(1)
            .width_match()
    };
    let line = |s: &str| {
        Element::label(String::from(s))
            .font_size(12.5)
            .fg_role(Role::TextMuted)
            .max_lines(4)
            .width_match()
    };
    let cmd = |s: &str| {
        Element::label(String::from(s))
            .font_size(12.0)
            .fg_role(Role::Text)
            .max_lines(4)
            .width_match()
    };
    let mut body = Element::scroll()
        .fill()
        .padding_edges(Insets::new(14, 16, 14, 16))
        .spacing(8)
        .child(head("基本用法"))
        .child(line(
            "路径分两栏：左边输入 / 浏览选择方案文件夹，右边下拉选择该文件夹下的 *.toml；文件夹下拉里还有运行中 wind_input.exe 的 data\\schemas 与 userdata\\schemas，「重新加载」可刷新候选。",
        ))
        .child(line(
            "左侧选中词库后，右侧列出词条：双击复制词条；右键可修改 / 复制到 / 移动到 / 直接删除 / 注释隐藏（注释词条编码前带 #）。",
        ))
        .child(line(
            "顶部「重复编码 / 重复词条 / 显示注释词条」用于筛选查看；「检查词组编码」按当前方案的 [encoder] 规则核对编码，词组只用单字全码（简码不参与），默认只看错误，错误行右键「修正」会预填建议编码并打开修改窗口，「刷新」可重新检查。所有写回都会先把目标文件备份为同名 .bak。",
        ))
        .child(head("快捷加词"))
        .child(line(
            "启动参数带 edit 时只开加词窗口（屏幕居中）：输入编码与词条后选「追加」（加到分类最下面）或「插入」（按编码升序、权重降序放到位）。",
        ))
        .child(line(
            "下方实时列出编码或词条相同的现有词条，悬停可看全被截断的文本；勾选「写入后重启服务」时，写入成功会自动重启 WindInput 服务。",
        ))
        .child(head("配合清风输入法命令直通车"))
        .child(line("把下面两条加进命令直通车配置，即可从输入法内一键唤起："));
    for c in CC_COMMANDS {
        body = body.child(cmd(c));
    }
    body = body
        .child(line("📝词库管理：打开主窗口，浏览 / 编辑全部词库。"))
        .child(line("📥快捷加词：直接弹出快捷加词窗口，打字时遇到缺词随手补一条。"))
        .child(line(
            "使用前请把 WindInput_Schemas.exe 放到 ${USER_DATA}\\Tools\\ 下；方案路径按自己的实际文件调整。",
        ));

    let copy = Element::button("复制命令直通车配置")
        .neutral()
        .outline()
        .small()
        .on_click(|ctx| {
            ctx.clipboard_set(&CC_COMMANDS.join("\n"));
            ctx.toast("已复制两条命令直通车配置");
        });
    Element::col()
        .fill()
        .bg_role(Role::Bg)
        .child(help_title_bar())
        .child(body)
        .child(
            Element::row()
                .width_match()
                .cross(Align::Center)
                .padding_edges(Insets::new(0, 16, 12, 16))
                .child(copy),
        )
}

/// 往注释条的段列表里追加一段：空串和重复段都跳过。
fn push_part(parts: &mut Vec<String>, v: &str) {
    let v = v.trim();
    if !v.is_empty() && !parts.iter().any(|p| p == v) {
        parts.push(v.to_string());
    }
}

/// 左列的分组标题（「已启用 / 未启用」），左侧一道短竖条上色以示区分。
fn group_label(d: &DictRow) -> Element {
    Element::row()
        .width_match()
        .padding_edges(Insets::new(14, 11, 14, 5))
        .spacing(5)
        .cross(Align::Center)
        .child(
            Element::col()
                .width(2)
                .height(9)
                .corner(1.0)
                .bg_role(if d.enabled {
                    Role::Success
                } else {
                    Role::TextDisabled
                }),
        )
        .child(
            Element::label(d.name.clone())
                .font_size(10.5)
                .font_weight(600)
                .fg_role(Role::TextSubtle)
                .max_lines(1)
                .truncate(Truncate::End)
                .weight(1.0),
        )
}

fn sidebar(ui: &Ui, st: &Rc<Store>) -> Element {
    let header = Element::row()
        .width_match()
        .height(34)
        .padding_xy(14, 0)
        .cross(Align::Center)
        .child(
            Element::label("词库")
                .font_size(12.5)
                .font_weight(600)
                .fg_role(Role::Text),
        )
        .child(Element::flex_spacer())
        .child(
            Element::label_signal(ui.caption)
                .font_size(11.0)
                .fg_role(Role::TextMuted),
        );

    let list = Element::list_signal(ui.dicts, |d: &DictRow| d.key.clone(), {
        let sel = ui.sel;
        let st_c = st.clone();
        let ui_c = ui.clone();
        move |d: DictRow| {
            // 分组标题行：只是分隔，不渲染成条目、不响应点击。
            if d.header {
                return group_label(&d);
            }
            let key_bg = d.key.clone();
            let key_click = d.key.clone();
            let key_sel = d.key.clone();
            let key_sel2 = d.key.clone();
            let st_click = st_c.clone();
            let ui_click = ui_c.clone();
            let exists = d.exists;

            let title = if d.name.trim().is_empty() {
                d.label.clone()
            } else {
                d.name.clone()
            };
            // 徽章跟标题重名时（如方案 label 就叫「主库」）不重复显示
            let show_badge = !d.badge.is_empty() && d.badge != title;
            // 注释条：只放方案里的 label（人读的名字），文件名只留在悬停提示里不占行。
            let mut parts: Vec<String> = Vec::with_capacity(1);
            push_part(&mut parts, &d.label);
            // label 没有时，退回 YAML 里的 name:（聚合行的标题已写过名字，别再重复一遍）。
            if parts.is_empty() && !d.key.starts_with("#all:") {
                push_part(&mut parts, &d.name);
            }
            let sub = parts.join("  ·  ");

            // 选中行：标题转强调色（走信号，选中态变化不必重建行）
            let enabled = d.enabled;
            let title_role = sel.map(move |s| {
                if s == &key_sel {
                    Role::AccentText
                } else if !exists {
                    Role::TextDisabled
                } else if enabled {
                    Role::Text
                } else {
                    Role::TextMuted
                }
            });

            // 词库名左边的小圆点：绿 = 方案里启用（会参与打字），灰 = 未启用；
            // 「全部注释词条」那行用黄点——它是第三个聚合视图，不是某张被停用的词库。
            let is_com_row = d.key == ALL_COM_KEY;
            let dot = Element::col()
                .width(6)
                .height(6)
                .corner(3.0)
                .bg_role(if is_com_row {
                    Role::Warning
                } else if enabled {
                    Role::Success
                } else {
                    Role::TextDisabled
                });

            let head = Element::row()
                .width_match()
                .cross(Align::Center)
                .spacing(6)
                .child(dot)
                .child(
                    Element::label(title)
                        .font_size(12.5)
                        .font_weight(500)
                        .fg_role_signal(title_role)
                        .max_lines(1)
                        .truncate(Truncate::End)
                        .weight(1.0),
                );

            let mut foot = Element::row()
                .width_match()
                .cross(Align::Center)
                .spacing(6)
                .child(
                    Element::label(sub)
                        .font_size(10.5)
                        .fg_role(if enabled {
                            Role::TextMuted
                        } else {
                            Role::TextSubtle
                        })
                        .max_lines(1)
                        .truncate(Truncate::End)
                        .weight(1.0),
                );
            if let Some(n) = d.count {
                foot = foot.child(
                    Element::label(fmt_count(n))
                        .font_size(10.5)
                        .fg_role(Role::TextSubtle),
                );
            }

            let mut head_row = head;
            if show_badge {
                head_row = head_row.child(Element::badge(d.badge.clone()));
            }

            // 左侧 3px 竖条：选中时点亮为强调色（列表感的"当前项"标记）
            let bar = Element::col()
                .width(3)
                .corner(2.0)
                .margin_xy(0, 6)
                .bg_when(move || {
                    if sel.get() == key_sel2 {
                        windui::theme::current().palette.accent_text()
                    } else {
                        Color::TRANSPARENT
                    }
                });

            let mut row = Element::row()
                .width_match()
                .cross(Align::Stretch)
                .bg_when(move || {
                    if sel.get() == key_bg {
                        windui::theme::current().palette.selected_soft()
                    } else {
                        Color::TRANSPARENT
                    }
                })
                .clickable()
                .on_click(move |ctx| {
                    if let Err(e) = select(&st_click, &ui_click, &key_click) {
                        ui_click.status.set(e.clone());
                        ui_click.hint.set(e.clone());
                        ctx.toast_err(e);
                    }
                })
                .on_context_menu({
                    let path_txt = d.abs_path.display().to_string();
                    let path_reveal = d.abs_path.clone();
                    let path_open = d.abs_path.clone();
                    move || {
                        // 聚合行（全部已启用 / 全部注释）底下没有具体文件，右键没内容可给。
                        if path_txt.is_empty() {
                            return Vec::new();
                        }
                        let shown = path_txt.clone();
                        let reveal = path_reveal.clone();
                        let open = path_open.clone();
                        vec![
                            MenuItem::run(
                                "复制词库路径",
                                move |ctx| {
                                    ctx.clipboard_set(&shown);
                                    ctx.toast("已复制词库路径");
                                },
                                false,
                            ),
                            MenuItem::separator(),
                            MenuItem::run(
                                "在文件管理器中显示",
                                move |_| reveal_path(&reveal),
                                false,
                            ),
                            MenuItem::run("用默认程序打开", move |_| open_path(&open), false),
                        ]
                    }
                })
                .child(bar)
                .child(
                    Element::col()
                        .weight(1.0)
                        .padding_edges(Insets::new(8, 7, 14, 7))
                        .spacing(1)
                        .child(head_row)
                        .child(foot),
                );
            if !d.tooltip.is_empty() {
                row = row.tooltip(d.tooltip.clone());
            }
            row
        }
    })
    .weight(1.0);

    Element::col()
        .height_match()
        .bg_role(Role::Surface)
        .border_role(Role::Divider, 1)
        .border_edges(Edges::RIGHT)
        .child(header)
        .child(Element::divider())
        .child(list)
}

/// 搜索栏上的开关式小按钮：激活时强调色淡底 + 强调色文字，未激活时是安静灰字。
///
/// 用 `clickable()` 容器而不是 `Element::button`——按钮的变体（实底 / 描边）是构建时
/// 定死的，没法随信号改；容器配 `bg_when` + `fg_role_signal` 才能「点一下就亮」。
fn dup_pill(label: &str, on: Signal<bool>, tip: &str, st: &Rc<Store>, ui: &Ui) -> Element {
    let st_c = st.clone();
    let ui_c = ui.clone();
    let name = label.to_string();
    Element::row()
        .padding_xy(9, 4)
        .corner(5.0)
        .clickable()
        .cursor(CursorShape::Hand)
        .tooltip(tip)
        .bg_when(move || {
            if on.get() {
                // 与分段控件选中段的淡底同一路：强调色压一点透明度。
                windui::theme::current().palette.accent.scale_alpha(0.18)
            } else {
                Color::TRANSPARENT
            }
        })
        .child(
            Element::label(label)
                .font_size(11.0)
                .max_lines(1)
                .fg_role_signal(on.map(|v| if *v { Role::AccentText } else { Role::TextMuted })),
        )
        .on_click(move |ctx| {
            let v = !on.get();
            on.set(v);
            apply_filter(&st_c, &ui_c);
            ctx.toast(if v {
                format!("已开启「{name}」")
            } else {
                format!("已关闭「{name}」")
            });
        })
}

/// 明细行的右键菜单（菜单在弹出那一刻才构建，取的是当时那行的内容）。
///
/// 列顺序：编码 / 词条 / 权重 / 词库分档 / 词条来源 / 库内分类。
///
/// 结构：编辑类动作在上（修改 / 复制到 / 移动到 / 删除 / 注释），复制类动作全部收进
/// 「复制文本」二级菜单——剪贴板那几项用得频繁但没什么可犹豫的，收起来后菜单一眼只剩
/// 真正会改文件的那几项。
fn entry_menu(st: &Rc<Store>, ui: &Ui, row: usize) -> Vec<MenuItem> {
    let (c, t, w, f, src, sort) = ui
        .rows
        .with(|v| {
            v.get(row).map(|r| {
                (
                    r[0].clone(),
                    r[1].clone(),
                    r[2].clone(),
                    r[3].clone(),
                    r[4].clone(),
                    r[5].clone(),
                )
            })
        })
        .unwrap_or_default();
    // 注释行在编码列上是 `#i`，但「复制编码 / 复制整行」要的仍是 `i`：
    // 显示用的记号不能进剪贴板，所以先把这一列剥干净再用。
    let c = strip_tag(&c).to_string();
    let line = {
        let mut cols = vec![c.clone(), t.clone()];
        if !w.is_empty() {
            cols.push(w.clone());
        }
        cols.push(f.clone());
        cols.push(src.clone());
        if !sort.is_empty() {
            cols.push(sort.clone());
        }
        cols.join("\t")
    };
    let pair = format!("{t}\t{c}");

    let copy_items = vec![
        MenuItem::run(
            "复制词条",
            {
                let t = t.clone();
                move |ctx| {
                    ctx.clipboard_set(&t);
                    ctx.toast("已复制词条");
                }
            },
            false,
        ),
        MenuItem::run(
            "复制编码",
            {
                let c = c.clone();
                move |ctx| {
                    ctx.clipboard_set(&c);
                    ctx.toast("已复制编码");
                }
            },
            false,
        ),
        MenuItem::run(
            "复制「词条 + 编码」",
            move |ctx| {
                ctx.clipboard_set(&pair);
                ctx.toast("已复制");
            },
            false,
        ),
        MenuItem::separator(),
        MenuItem::run(
            "复制词库名",
            move |ctx| {
                ctx.clipboard_set(&src);
                ctx.toast("已复制词库名");
            },
            false,
        ),
        MenuItem::separator(),
        MenuItem::run(
            "复制整行（编码 · 词条 · 权重 · 分档 · 来源 · 分类）",
            move |ctx| {
                ctx.clipboard_set(&line);
                ctx.toast("已复制整行");
            },
            false,
        ),
    ];

    // 定位不到具体条目（理论上不会：每行都登记过来源）时只给复制，不给改文件的入口。
    let Some(tg) = target_info(st, row) else {
        return copy_items;
    };

    let edit = {
        let (st, ui, tg) = (st.clone(), ui.clone(), tg.clone());
        MenuItem::run(
            "修改…",
            move |ctx| open_edit_dialog(ctx, st.clone(), ui.clone(), tg.clone()),
            false,
        )
    };
    let copy_to = {
        let (st, ui, tg) = (st.clone(), ui.clone(), tg.clone());
        MenuItem::run(
            "复制到…",
            move |ctx| open_place_dialog(ctx, st.clone(), ui.clone(), tg.clone(), false),
            false,
        )
    };
    let move_to = {
        let (st, ui, tg) = (st.clone(), ui.clone(), tg.clone());
        MenuItem::run(
            "移动到…",
            move |ctx| open_place_dialog(ctx, st.clone(), ui.clone(), tg.clone(), true),
            false,
        )
    };
    let del = {
        let (st, ui, tg) = (st.clone(), ui.clone(), tg.clone());
        MenuItem::run(
            "直接删除…",
            move |ctx| confirm_delete(ctx, st.clone(), ui.clone(), tg.clone()),
            false,
        )
        .danger()
    };
    let hide = {
        let (st, ui, tg2) = (st.clone(), ui.clone(), tg.clone());
        let on = !tg.commented;
        let label = if on {
            "注释隐藏…"
        } else {
            "取消注释（显示）…"
        };
        MenuItem::run(
            label,
            move |ctx| confirm_hide(ctx, st.clone(), ui.clone(), tg2.clone(), on),
            false,
        )
    };

    vec![
        edit,
        MenuItem::separator(),
        copy_to,
        move_to,
        MenuItem::separator(),
        del,
        hide,
        MenuItem::separator(),
        MenuItem::submenu("复制文本", copy_items),
    ]
}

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
    Ok(format!("已删除「{}」，原文件备份为 {}.bak", t.text, f.file_name()))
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
fn done(ctx: &mut EventCtx, st: &Rc<Store>, ui: &Ui, msg: String, dicts: &[u32], keep: Option<usize>) {
    ui.status.set(msg.clone());
    ctx.toast_ok(msg);
    refresh_after_write(st, ui, dicts, keep);
    ctx.request_close();
}

fn fail(ctx: &mut EventCtx, ui: &Ui, e: String) {
    ui.status.set(e.clone());
    ctx.toast_err(e);
}

// —— 修改 ——

/// 修改窗照抄加词窗的行结构 / 控件宽度 / 高度，只是把双下拉改成只读展示、
/// 底部改成「修改」，因此尺寸常量直接复用加词窗。
const EDIT_W: i32 = ADD_W;
const EDIT_PAD: i32 = 18;
/// 底部内边距单独收小，按钮行下方不留大块空白（上/左/右仍是 EDIT_PAD）。
const EDIT_BOTTOM_PAD: i32 = 6;
const EDIT_SPACING: i32 = 10;
const EDIT_FIELD_H: i32 = 30;
const EDIT_FIELD_GAP: i32 = 8;
const EDIT_INPUT_W: i32 = 190;
const EDIT_WEIGHT_W: i32 = 148;
const EDIT_FILL_BTN_W: i32 = 64;
const EDIT_FILL_BTN_MIN_W: i32 = EDIT_WEIGHT_W + EDIT_FIELD_GAP + EDIT_FILL_BTN_W;

/// 修改窗与加词窗的字段、列表、底部按钮行数完全相同，高度直接用同一套算法。
fn edit_height(_t: &TargetInfo) -> i32 {
    add_height()
}

fn open_edit_dialog(ctx: &mut EventCtx, st: Rc<Store>, ui: Ui, t: TargetInfo) {
    open_edit_dialog_with_code(ctx, st, ui, t, None);
}

/// 同一个修改窗口，但编码框可以预填一份建议值。
///
/// `t.code` 保持原样：写回时靠它核对源文件行，换成建议值会误判「文件被外部改动」。
fn open_edit_dialog_with_code(
    ctx: &mut EventCtx,
    st: Rc<Store>,
    ui: Ui,
    t: TargetInfo,
    initial_code: Option<String>,
) {
    let title = format!("修改词条 — {}", t.dict_name);
    let h = edit_height(&t);
    ctx.open_window(
        Window::new(title, EDIT_W, h)
            .icon(memo_icon())
            .modal(true)
            .resizable(false)
            .centered(true)
            // 和修改确认弹窗一样不要系统标题栏：关闭走下方「取消」按钮。
            .frameless(true)
            .content(move || edit_body(st, ui, t, initial_code.clone())),
    );
}

/// 加词窗口里的两字标签：不撑固定 60px，间距与「目标词库、分类」行一致。
fn short_field_label(label: &str) -> Element {
    Element::label(label)
        .font_size(12.0)
        .fg_role(Role::TextMuted)
        .max_lines(1)
}

/// 两个下拉框同一行：一个「目标词库、分类」标签，后面紧跟词库与分类两个下拉框。
/// 控件都不挂 weight（保持 Wrap 内容自适应），由各自的 `min_width` 兜底宽度。
fn dropdown_pair_row(dict: Element, sort: Element) -> Element {
    Element::row()
        .width_match()
        .cross(Align::Center)
        .spacing(8)
        .child(
            Element::label("目标词库、分类")
                .font_size(12.0)
                .fg_role(Role::TextMuted)
                .max_lines(1),
        )
        .child(dict)
        .child(sort)
}

/// 目标词库 / 分类的只读展示：位置、宽度和加词窗的下拉一致，但不可点。
fn readonly_pair_row(dict: &str, sort: &str) -> Element {
    let boxed = |s: &str| {
        let tip = s.to_string();
        Element::row()
            .height(EDIT_FIELD_H)
            .min_width(DROPDOWN_MIN_W)
            .padding_xy(10, 0)
            .corner(4.0)
            .border_role(Role::Divider, 1)
            .cross(Align::Center)
            .tooltip(tip)
            .child(
                Element::label(s.to_string())
                    .font_size(12.0)
                    .fg_role(Role::Text)
                    .max_lines(1)
                    .truncate(Truncate::End)
                    .width_match(),
            )
    };
    Element::row()
        .width_match()
        .cross(Align::Center)
        .spacing(EDIT_FIELD_GAP)
        .child(
            Element::label("目标词库、分类")
                .font_size(12.0)
                .fg_role(Role::TextMuted)
                .max_lines(1),
        )
        .child(boxed(dict))
        .child(boxed(sort))
}

fn edit_body(
    st: Rc<Store>,
    ui: Ui,
    t: TargetInfo,
    initial_code: Option<String>,
) -> Element {
    // 只有编码框用预填值；词条 / 权重仍取原条目。
    let code = signal(initial_code.unwrap_or_else(|| t.code.clone()));
    let text = signal(t.text.clone());
    let weight = signal(t.weight.map(|w| w.to_string()).unwrap_or_default());
    // 底部勾选框与加词窗共用同一份状态。
    let restart_after = ui.restart_after;
    let t_ok = t.clone();
    let st_ok = st.clone();
    let ui_ok = ui.clone();

    let no_weight = !t.has_weight;
    let mut w_input = Element::text_input(weight, "整数，可留空")
        .numeric()
        .height(EDIT_FIELD_H)
        .width_match();
    if no_weight {
        w_input = w_input
            .disabled(true)
            .tooltip("这份词库的 columns 里没有 weight 列，权重不会写进文件");
    }

    // 与加词窗同一套自动编码按钮：词改了就能重新算一遍。
    let encoder = build_encoder(&st);
    let auto_button_text = {
        let enc = encoder.clone();
        text.map(move |v| auto_fill_caption(enc.primary(v)))
    };
    let auto_ready = {
        let enc = encoder.clone();
        text.map(move |v| enc.primary(v).is_some())
    };

    // 与加词窗同一套「现有词条」列表：编码一变就重扫；词条框没有 on_change，
    // 在它的 on_commit/on_submit 里把 code 原值重设一次，逼派生信号跟着重算。
    let hits = {
        let st_h = st.clone();
        let text_h = text;
        code.map(move |c| {
            let c = c.trim();
            let t = text_h.get();
            let t = t.trim();
            if c.is_empty() && t.is_empty() {
                None
            } else {
                Some(find_conflicts(&st_h, c, t, 200))
            }
        })
    };
    let shown_hits = hits.map(|o| o.clone().unwrap_or_default());
    let hit_count = hits.map(|o| match o {
        None => String::from("输入编码或词条后显示"),
        Some(v) if v.is_empty() => String::from("没有相同词条"),
        Some(v) => {
            let off = v.iter().filter(|h| !h.enabled).count();
            if off == 0 {
                format!("{} 条", v.len())
            } else {
                format!("{} 条（含 {off} 条在未启用词库）", v.len())
            }
        }
    });
    let hit_sel: Signal<Option<String>> = signal(None);

    /// 小号单元格：权重决定列宽，超出即截尾。
    fn cell(s: String, w: f32, size: f32, muted: bool) -> Element {
        if muted {
            Element::label(s)
                .font_size(size)
                .weight(w)
                .max_lines(1)
                .truncate(Truncate::End)
                .fg_role(Role::TextMuted)
        } else {
            Element::label(s)
                .font_size(size)
                .weight(w)
                .max_lines(1)
                .truncate(Truncate::End)
        }
    }

    fn cell_tip(s: String, w: f32, size: f32, muted: bool) -> Element {
        let tip = s.clone();
        cell(s, w, size, muted).tooltip(tip)
    }

    fn hit_cell(s: String, w: f32, size: f32, hit: bool) -> Element {
        let tip = s.clone();
        let e = cell(s, w, size, false);
        if hit {
            e.bg(Color::hex(0x2563EB))
                .corner(3.0)
                .padding_edges(Insets::new(4, 0, 4, 0))
        } else {
            e
        }
        .tooltip(tip)
    }

    fn source_cell(h: &CodeHit, size: f32) -> Element {
        let tip = if h.enabled {
            h.source.clone()
        } else {
            format!("{}（未启用词库）", h.source)
        };
        Element::row()
            .weight(1.0)
            .cross(Align::Center)
            .spacing(5)
            .child(
                Element::col()
                    .width(6)
                    .height(6)
                    .corner(3.0)
                    .bg_role(if h.enabled {
                        Role::Success
                    } else {
                        Role::TextDisabled
                    }),
            )
            .child(cell(h.source.clone(), 1.0, size, !h.enabled).tooltip(tip))
    }

    let sort_name = if t.sort.trim().is_empty() {
        String::from("（无分类）")
    } else {
        t.sort.clone()
    };
    let title_sub = format!("{}  {}", t.dict_name, t.file_name);

    Element::col()
        .fill()
        .bg_role(Role::Bg)
        .child(popup_title_bar("修改词条", title_sub))
        .child(
            Element::col()
                .width_match()
                .weight(1.0)
                .padding_edges(Insets::new(
                    EDIT_PAD,
                    EDIT_PAD,
                    EDIT_PAD,
                    EDIT_BOTTOM_PAD,
                ))
                .spacing(EDIT_SPACING)
                .child(
                    Element::row()
                        .width_match()
                        .cross(Align::Center)
                        .spacing(EDIT_FIELD_GAP)
                        .child(short_field_label("编码"))
                        .child(
                            Element::text_input(code, "例如 wqvb")
                                .height(EDIT_FIELD_H)
                                .width(EDIT_INPUT_W),
                        )
                        .child(
                            Element::label("权重")
                                .font_size(12.0)
                                .fg_role(Role::TextMuted)
                                .max_lines(1)
                                .width(36),
                        )
                        .child(
                            Element::stack()
                                .width(EDIT_WEIGHT_W)
                                .height(EDIT_FIELD_H)
                                .child(w_input)
                                .child({
                                    Element::leaf()
                                        .fill()
                                        .corner(6.0)
                                        .border(Color::hex(0xE04040), 2)
                                        .visible_when(move || no_weight)
                                }),
                        )
                        .child(
                            Element::label("⚠")
                                .font_size(17.0)
                                .fg_role(Role::Warning)
                                .visible_when(move || no_weight)
                                .tooltip("目标词库没有 weight 列，权重不会写进文件"),
                        ),
                )
                .child(
                    Element::row()
                        .width_match()
                        .cross(Align::Center)
                        .spacing(EDIT_FIELD_GAP)
                        .child(short_field_label("词条"))
                        .child(
                            Element::text_input(text, "词条文字")
                                .height(EDIT_FIELD_H)
                                .width(EDIT_INPUT_W)
                                .autofocus()
                                .on_commit({
                                    let c = code;
                                    move |_| c.set(c.get())
                                })
                                .on_submit({
                                    let c = code;
                                    move |_| c.set(c.get())
                                }),
                        )
                        .child(
                            Element::row()
                                .cross(Align::Center)
                                .height(EDIT_FIELD_H)
                                .min_width(EDIT_FILL_BTN_MIN_W)
                                .padding_xy(10, 0)
                                .corner(4.0)
                                .border_role(Role::TextMuted, 1)
                                .enabled_signal(auto_ready)
                                .clickable()
                                .child(
                                    Element::label_signal(auto_button_text)
                                        .font_size(14.0)
                                        .fg_role(Role::TextMuted)
                                        .width_match()
                                        .text_align(Align::Start)
                                        .max_lines(1)
                                        .truncate(Truncate::End),
                                )
                                .on_click({
                                    let enc = encoder;
                                    move |ctx| {
                                        if let Some(c) = enc.primary(&text.get()) {
                                            code.set(c);
                                            ctx.toast_ok("已填入自动编码");
                                        }
                                    }
                                }),
                        ),
                )
                .child(readonly_pair_row(&t.dict_name, &sort_name))
                .child(Element::divider())
                .child(
                    Element::row()
                        .width_match()
                        .cross(Align::Center)
                        .spacing(8)
                        .child(
                            Element::label("编码或词条相同的现有词条")
                                .font_size(11.5)
                                .font_weight(600)
                                .fg_role(Role::TextMuted)
                                .max_lines(1),
                        )
                        .child(Element::flex_spacer())
                        .child(
                            Element::label_signal(hit_count)
                                .font_size(11.0)
                                .fg_role(Role::TextSubtle)
                                .max_lines(1),
                        ),
                )
                .child({
                    let (list_st, list_ui, list_code) = (st.clone(), ui.clone(), code);
                    Element::switcher(text.map(|t: &String| t.clone()), move |_| {
                        Element::col()
                            .width_match()
                            .height(ADD_LIST_H)
                            .bg_role(Role::Surface)
                            .border_role(Role::Divider, 1)
                            .corner(6.0)
                            .child(
                                Element::row()
                                    .width_match()
                                    .spacing(6)
                                    .padding_edges(Insets::new(10, 5, 10, 5))
                                    .bg_role(Role::SurfaceAlt)
                                    .child(cell(String::from("编码"), 0.7, 12.5, true))
                                    .child(cell(String::from("词条"), 1.4, 12.5, true))
                                    .child(cell(String::from("权重"), 0.4, 12.5, true))
                                    .child(cell(String::from("词条来源"), 1.0, 12.5, true)),
                            )
                            .child(Element::divider())
                            .child(
                                Element::list_signal(shown_hits, |h: &CodeHit| h.key(), {
                                    let st_m = list_st.clone();
                                    let ui_m = list_ui.clone();
                                    let code_m = list_code;
                                    move |h: CodeHit| {
                                        let (st_r, ui_r, h_r) =
                                            (st_m.clone(), ui_m.clone(), h.clone());
                                        let src = source_cell(&h, 13.5);
                                        let key = h.key();
                                        let why = h.why;
                                        let hit_code =
                                            matches!(why, HitWhy::Code | HitWhy::Both);
                                        let hit_text =
                                            matches!(why, HitWhy::Text | HitWhy::Both);
                                        let (bg_sel, click_sel, click_key) =
                                            (hit_sel, hit_sel, key.clone());
                                        let bg_key = key.clone();
                                        Element::row()
                                            .width_match()
                                            .cross(Align::Center)
                                            .spacing(6)
                                            .padding_edges(Insets::new(10, 5, 10, 5))
                                            .bg_when(move || {
                                                if bg_sel.get().as_deref() == Some(bg_key.as_str())
                                                {
                                                    windui::theme::current()
                                                        .palette
                                                        .accent
                                                        .scale_alpha(0.16)
                                                } else {
                                                    Color::TRANSPARENT
                                                }
                                            })
                                            .clickable()
                                            .cursor(CursorShape::Hand)
                                            .child(hit_cell(h.code, 0.7, 13.5, hit_code))
                                            .child(hit_cell(h.text, 1.4, 13.5, hit_text))
                                            .child(cell_tip(h.weight, 0.4, 13.5, true))
                                            .child(src)
                                            .on_click(move |_| {
                                                click_sel.set(Some(click_key.clone()))
                                            })
                                            .on_context_menu(move || {
                                                hit_menu(&st_r, &ui_r, &h_r, code_m)
                                            })
                                    }
                                })
                                .weight(1.0),
                            )
                    })
                })
                .child(
                    Element::row()
                        .width_match()
                        .cross(Align::Center)
                        .spacing(EDIT_FIELD_GAP)
                        .child(svc_button(&st, &ui))
                        .child(
                            Element::checkbox("写入后重启服务", restart_after)
                                .font_size(11.5)
                                .height(EDIT_FIELD_H),
                        )
                        .child(Element::flex_spacer())
                        .child(
                            Element::button("修改").on_click({
                                let restart_click = restart_after;
                                move |ctx| {
                                    let raw_code = code.get();
                                    let raw_text = text.get();
                                    let raw_weight = weight.get();
                                    match commit_edit(
                                        &st_ok,
                                        &ui_ok,
                                        &t_ok,
                                        &raw_code,
                                        &raw_text,
                                        &raw_weight,
                                    ) {
                                        Ok(m) => {
                                            done(
                                                ctx,
                                                &st_ok,
                                                &ui_ok,
                                                m,
                                                &[t_ok.dict],
                                                ui_ok.row_sel.get(),
                                            );
                                            if restart_click.get() {
                                                restart_service_click(ctx, &st_ok, &ui_ok);
                                            }
                                        }
                                        Err(e) => fail(ctx, &ui_ok, e),
                                    }
                                }
                            }),
                        )
                        .child(
                            Element::button("取消")
                                .danger()
                                .on_click(|ctx| ctx.request_close()),
                        ),
                ),
        )
}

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
        return Err(String::from("编码 / 词条里不能再有制表符（列是用 Tab 分的）"));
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
    /// 词库在方案里的下标 + 条目在词库里的下标：右键「注释隐藏 / 直接删除」靠它定位。
    dict: u32,
    ei: u32,
    /// 这张词库在方案里是否启用——词库名前面那个绿点 / 灰点按它上色。
    enabled: bool,
    /// 是靠编码命中、词条命中，还是两边都撞上了。列表里高亮对应单元格显示。
    why: HitWhy,
}

/// 现有词条的命中原因。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HitWhy {
    Code,
    Text,
    Both,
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
fn validate_add(raw_code: &str, raw_text: &str, raw_weight: &str) -> Result<(String, String, i64), String> {
    let code = raw_code.trim();
    let text = raw_text.trim_end();
    if code.is_empty() || text.trim().is_empty() {
        return Err(String::from("编码和词条都不能为空"));
    }
    if code.contains('\t') || text.contains('\t') {
        return Err(String::from("编码 / 词条里不能再有制表符（列是用 Tab 分的）"));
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

/// 全局主题：悬停提示立即弹出，不做默认 500ms 等待。
fn app_theme(dark: bool) -> Theme {
    let mut theme = if dark { Theme::dark() } else { Theme::default() };
    theme.tooltip.delay_ms = Some(0);
    theme
}

/// 加词窗口：宽 500，高度由 `add_height()` 按内容累加（列表固定 5 行）。
const ADD_W: i32 = 500;
const ADD_PAD: i32 = 18;
/// 底部内边距单独收小：按钮行下方不留一大块空白（上/左/右仍是 ADD_PAD）。
const ADD_BOTTOM_PAD: i32 = 6;
const ADD_SPACING: i32 = 10;
const ADD_TITLE_H: i32 = 36; // popup_title_bar 自绘标题栏
const ADD_FIELD_H: i32 = 30; // 编码 / 词条 / 下拉 / 按钮行
/// 「目标词库、分类」行的标签与控件间距：两字标签也按这个间距，不再被 60px 标签撑开。
const ADD_FIELD_GAP: i32 = 8;
/// 词条 / 编码输入框同宽；权重输入框单独定宽。
const ADD_INPUT_W: i32 = 190;
const ADD_WEIGHT_W: i32 = 148;
const ADD_FILL_BTN_W: i32 = 64;
/// 填入按钮至少占原「自动编码显示框 + 间距 + 按钮」的总宽，右端位置保持不变。
const ADD_FILL_BTN_MIN_W: i32 = ADD_WEIGHT_W + ADD_FIELD_GAP + ADD_FILL_BTN_W;
/// 现有词条列表高度：约能完整看到 5 行（表头约 20 + 5×31）。
/// 用固定值而不是 `flex`：列表变高时不能把底部按钮挤出去。
const ADD_LIST_H: i32 = 175;

/// 填入编码按钮的文案：有候选编码时把编码显示在冒号后，没有时只保留动作名。
fn auto_fill_caption(code: Option<String>) -> String {
    match code {
        Some(code) => format!("填入编码：{code}"),
        None => String::from("填入编码"),
    }
}

/// 加词窗口高度：按内容累加，不写死。
/// 顶层 = 自绘标题栏 + 内层 col(padding 18 / spacing 10, weight 1.0)；
/// 内层 7 个子项：编码权重 / 词条 / 双下拉 / 分隔线 /
/// 列表标题 / 固定高列表 / 底部按钮，共 6 个间距。
/// 无 weight 列的警示符号叠在权重输入框内，不额外占一行高。
fn add_height() -> i32 {
    let line = |size: f32| (size * 1.45).ceil() as i32;
    ADD_TITLE_H
        + ADD_PAD + ADD_BOTTOM_PAD
        + ADD_FIELD_H // 编码 / 权重
        + ADD_FIELD_H // 词条
        + ADD_FIELD_H // 双下拉行
        + 1 // divider
        + line(11.5) // 列表标题 + 命中条数
        + ADD_LIST_H
        + ADD_FIELD_H // 底部按钮行
        + 6 * ADD_SPACING
        + 4 // 行高随字体 / 主题浮动，留一点余量
}
/// 下拉框最小宽：两个下拉同一行，各占一半内容区（加词窗 464/2≈232），
/// 取 160 留出 label 与间距后不会挤压；长选项仍由 WindUI 自动加宽。
const DROPDOWN_MIN_W: i32 = 160;

/// 「加词」窗口的入参。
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

/// 从已加载词库里建「单字 → 编码列表」索引；注释行不参与自动编码。
fn build_char_codes(st: &Store) -> HashMap<char, Vec<Vec<char>>> {
    let mut map: HashMap<char, Vec<Vec<char>>> = HashMap::new();
    let Some(schema) = st.schema.borrow().clone() else {
        return map;
    };
    let cache = st.cache.borrow();
    for d in &schema.dicts {
        let Some(content) = cache.get(&d.key) else {
            continue;
        };
        for e in &content.entries {
            if e.commented || e.code.is_empty() {
                continue;
            }
            let mut chars = e.text.chars();
            let Some(ch) = chars.next() else {
                continue;
            };
            if chars.next().is_some() {
                continue;
            }
            let code: Vec<char> = e.code.chars().collect();
            let codes = map.entry(ch).or_default();
            if !codes.contains(&code) {
                codes.push(code);
            }
        }
    }
    map
}

/// 加词窗口用的词组编码器：规则来自当前 `[encoder]`，单字码来自已加载词库。
fn build_encoder(st: &Store) -> Rc<encoder::Encoder> {
    let config = st
        .schema
        .borrow()
        .as_ref()
        .map(|s| s.encoder.clone())
        .unwrap_or_default();
    Rc::new(encoder::Encoder::new(config, build_char_codes(st)))
}

fn open_add_dialog(ctx: &mut EventCtx, st: Rc<Store>, ui: Ui) {
    let Some(init) = add_init(&st) else {
        fail(ctx, &ui, String::from("方案里没有可写入的词库"));
        return;
    };
    ctx.open_window(
        Window::new(String::from("加词"), ADD_W, add_height())
            .icon(memo_icon())
            .single(ADD_WINDOW_KEY)
            .modal(true)
            .resizable(false)
            .centered(true)
            // 窗口完全不要标题栏（连自绘的标题也不用）：顶部留一条透明拖动带，
            // 想移动就从窗口最上沿拖；关闭用底部「取消」或 Esc。
            .frameless(true)
            .content(move || add_body(st, ui, init)),
    );
}

/// 当前方案的文件名（带 .schema.toml 后缀），用于加词窗标题栏显示「正在操作哪个文件」。
/// 载入失败时 `loaded_path` 为空，退回两栏拼出的路径再取文件名。
fn loaded_file_name(ui: &Ui) -> String {
    let raw = ui.loaded_path.get();
    let path = if raw.trim().is_empty() {
        schema_full_path(ui)
    } else {
        raw
    };
    Path::new(&path)
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| path)
}

/// 加词窗口标题文字：方案名（文件里的 name 字段）+ 方案文件名。
/// 主窗口概览行取的是同一份 `st.schema.name`，这里共用，保证两处一致。
fn add_title_text(st: &Rc<Store>) -> String {
    let schema = st.schema.borrow();
    let name = schema
        .as_ref()
        .map(|s| s.name.trim().to_string())
        .unwrap_or_default();
    let file = schema.as_ref().map(|s| s.file_name()).unwrap_or_default();
    match (name.is_empty(), file.is_empty()) {
        (false, false) => format!("{}  {}", name, file),
        (false, true) => name,
        (true, false) => file,
        (true, true) => String::new(),
    }
}

/// 弹窗自绘标题栏：和主窗口同一套高度 / 配色 / 窗口按钮，
/// 左侧主标题 + 副标题，右侧最小化 / 最大化 / 关闭。加词窗与修改词条窗共用。
fn popup_title_bar(main: &str, sub: String) -> Element {
    Element::row()
        .width_match()
        .height(36)
        .padding_edges(Insets::new(16, 0, 0, 0))
        .spacing(9)
        .cross(Align::Center)
        .bg_role(Role::Surface)
        .border_role(Role::Divider, 1)
        .border_edges(Edges::BOTTOM)
        .window_drag()
        .child(
            Element::label(main)
                .font_size(12.5)
                .font_weight(600)
                .fg_role(Role::TextSubtle)
                .max_lines(1),
        )
        .child(
            Element::label(sub)
                .font_size(12.5)
                .fg_role(Role::Text)
                .max_lines(1)
                .truncate(Truncate::End),
        )
        .child(Element::flex_spacer())
        .child(
            Element::row()
                .height(36)
                .cross(Align::Center)
                .spacing(0)
                .child(Element::window_button(WindowButtonKind::Minimize))
                .child(Element::window_button(WindowButtonKind::Maximize))
                .child(Element::window_button(WindowButtonKind::Close)),
        )
}

fn add_body(st: Rc<Store>, ui: Ui, init: AddInit) -> Element {
    let mut file_name = add_title_text(&st);
    if file_name.is_empty() {
        file_name = loaded_file_name(&ui);
    }
    let AddInit { list, sorts, def } = init;
    let names: Vec<String> = list.iter().map(|(_, n)| n.clone()).collect();
    let dict_sel = signal(def);
    let sort_sel = signal(0usize);
    let code = signal(String::new());
    let text = signal(String::new());
    let weight = signal(String::new());
    // 左下角勾选框与所有确认窗共用 Ui 上的同一份状态：在哪边勾都同步。
    let restart_after = ui.restart_after;

    // 词组自动编码：规则来自当前方案 [encoder]，单字码来自已加载词库。
    let encoder = build_encoder(&st);
    let auto_button_text = {
        let enc = encoder.clone();
        text.map(move |t| auto_fill_caption(enc.primary(t)))
    };
    let auto_ready = {
        let enc = encoder.clone();
        text.map(move |t| enc.primary(t).is_some())
    };

    // 分类选项跟着目标词库走：选项 0 恒为「（无分类）」。
    let sorts_opt = sorts.clone();
    let sort_opts = dict_sel.map(move |i| {
        let mut v = vec![String::from("（无分类）")];
        if let Some(c) = sorts_opt.get(*i) {
            v.extend(c.iter().cloned());
        }
        v
    });

    // 目标词库没有 weight 列：权重框描红边 + 右侧警示符号共用这一判定。
    let no_weight: Rc<dyn Fn() -> bool> = {
        let st_w = st.clone();
        let list_w = list.clone();
        Rc::new(move || {
            let Some((d, _)) = list_w.get(dict_sel.get()) else {
                return false;
            };
            !has_weight_col(&st_w, *d)
        })
    };
    // 现有词条：编码一变就重扫；词条框是普通 Signal，没有 on_change，
    // 所以在它的 on_commit/on_submit 里把 code 原值重设一次，逼这条派生信号跟着重算。
    // `None` = 两个框都空着，`Some(空的)` = 输了但没撞上——文案不同，别用空 Vec 混着表示。
    let hits = {
        let st_h = st.clone();
        let text_h = text;
        code.map(move |c| {
            let c = c.trim();
            let t = text_h.get();
            let t = t.trim();
            if c.is_empty() && t.is_empty() {
                None
            } else {
                Some(find_conflicts(&st_h, c, t, 200))
            }
        })
    };
    let shown_hits = hits.map(|o| o.clone().unwrap_or_default());
    let hit_count = hits.map(|o| match o {
        None => String::from("输入编码或词条后显示"),
        Some(v) if v.is_empty() => String::from("没有相同词条"),
        Some(v) => {
            // 停在未启用词库里的条目不算真撞车，分开说清楚。
            let off = v.iter().filter(|h| !h.enabled).count();
            if off == 0 {
                format!("{} 条", v.len())
            } else {
                format!("{} 条（含 {off} 条在未启用词库）", v.len())
            }
        }
    });
    // 列表里当前点中的那一行（按去重键记，换一次查询自然不再高亮）。
    let hit_sel: Signal<Option<String>> = signal(None);

    /// 小号单元格：权重决定列宽，超出即截尾。
    fn cell(s: String, w: f32, size: f32, muted: bool) -> Element {
        if muted {
            Element::label(s)
                .font_size(size)
                .weight(w)
                .max_lines(1)
                .truncate(Truncate::End)
                .fg_role(Role::TextMuted)
        } else {
            Element::label(s)
                .font_size(size)
                .weight(w)
                .max_lines(1)
                .truncate(Truncate::End)
        }
    }

    /// 数据格：自带悬停提示，文字被省略号截掉时悬停能看全。
    /// tooltip 文案与正文相同，windui 会在「未截断」时自动压掉浮层——短文本不打扰。
    fn cell_tip(s: String, w: f32, size: f32, muted: bool) -> Element {
        let tip = s.clone();
        cell(s, w, size, muted).tooltip(tip)
    }

    /// 编码 / 词条格：这一格若是命中原因（编码命中 / 词条命中 / 两者），
    /// 就用固定蓝色 #2563EB 作底色高亮，取代原来的「命中」列。字体保持普通数据格的颜色。
    fn hit_cell(s: String, w: f32, size: f32, hit: bool) -> Element {
        let tip = s.clone();
        let e = cell(s, w, size, false);
        if hit {
            e.bg(Color::hex(0x2563EB))
                .corner(3.0)
                .padding_edges(Insets::new(4, 0, 4, 0))
        } else {
            e
        }
        .tooltip(tip)
    }

    /// 「词条来源」那一列：前面一个 6px 的圆点，绿 = 该词库启用、灰 = 未启用。
    /// 词库名往往比这一列长得多，截断后靠悬停提示看全；未启用时顺带说明状态。
    fn source_cell(h: &CodeHit, size: f32) -> Element {
        let tip = if h.enabled {
            h.source.clone()
        } else {
            format!("{}（未启用词库）", h.source)
        };
        Element::row()
            .weight(1.0)
            .cross(Align::Center)
            .spacing(5)
            .child(
                Element::col()
                    .width(6)
                    .height(6)
                    .corner(3.0)
                    .bg_role(if h.enabled {
                        Role::Success
                    } else {
                        Role::TextDisabled
                    }),
            )
            .child(cell(h.source.clone(), 1.0, size, !h.enabled).tooltip(tip))
    }

    let put = |label: &str, order: edit::Order, primary: bool| -> Element {
        // 闭包要 'static：把 &str 变成拥有的 String，别让按钮标签借到闭包外的临时值。
        let label = label.to_string();
        let btn_label = label.clone();
        let (st_c, ui_c) = (st.clone(), ui.clone());
        let (list_c, sorts_c) = (list.clone(), sorts.clone());
        let make = move |ctx: &mut EventCtx| {
            let Some((dst, dst_name)) = list_c.get(dict_sel.get()).cloned() else {
                ctx.toast_err("先选一个目标词库");
                return;
            };
            let opts = sorts_c.get(dict_sel.get()).cloned().unwrap_or_default();
            // 下拉把越界索引显示成「最后一项」，这里按同一规则夹一次。
            let idx = sort_sel.get().min(opts.len());
            let sort = if idx == 0 {
                None
            } else {
                opts.get(idx - 1).cloned()
            };
            let raw_code = code.get();
            let raw_text = text.get();
            let raw_weight = weight.get();
            // 先校验，错了就别弹确认框；通过了把值带走，确认后只做写文件。
            let (vc, vt, vw) = match validate_add(&raw_code, &raw_text, &raw_weight) {
                Ok(v) => v,
                Err(e) => {
                    fail(ctx, &ui_c, e);
                    return;
                }
            };
            let sort_name = sort.clone().unwrap_or_else(|| String::from("（无分类）"));
            let lines = vec![
                format!("编码 {vc} · 权重 {vw}"),
                format!("词条 {vt}"),
                format!("目标：{dst_name} · {sort_name}"),
            ];
            let (run_st, run_ui, run_sort) = (st_c.clone(), ui_c.clone(), sort.clone());
            let restart_after_run = restart_after;
            let run = Rc::new(move |ctx: &mut EventCtx| {
                let spot = AddSpot {
                    dst,
                    sort: run_sort.as_deref(),
                    order,
                };
                match apply_add(&run_st, spot, &vc, &vt, vw) {
                    Ok(m) => {
                        done(ctx, &run_st, &run_ui, m, &[dst], None);
                        // 只有左下角勾上了才重启；写失败绝不碰服务。
                        if restart_after_run.get() {
                            restart_service_click(ctx, &run_st, &run_ui);
                        }
                        // done 关闭的是确认窗；再把加词窗也关掉（edit 单开时就是主窗）。
                        // 写失败 / 点取消都不会走到这里，加词窗保留，方便继续输入。
                        ctx.close_window(ADD_WINDOW_KEY);
                    }
                    Err(e) => fail(ctx, &run_ui, e),
                }
            });
            open_confirm(
                ctx,
                "确认加词",
                format!("即将{label}这一条："),
                lines,
                &label,
                false,
                restart_after,
                run,
            );
        };
        let tip = match order {
            edit::Order::Sorted => "插入：按「编码升序 → 权重降序」放到位",
            edit::Order::Append => "追加：加到该分类的最下面",
        };
        let mut b = Element::button(btn_label).on_click(make).tooltip(tip);
        if !primary {
            b = b.neutral().outline();
        }
        b
    };

    Element::col()
        .fill()
        .bg_role(Role::Bg)
        .child(popup_title_bar("加词", file_name))
        .child(
            Element::col()
                .width_match()
                .weight(1.0)
                .padding_edges(Insets::new(
                    ADD_PAD,
                    ADD_PAD,
                    ADD_PAD,
                    ADD_BOTTOM_PAD,
                ))
                .spacing(ADD_SPACING)
                // 编码 / 权重同行：两字标签用自然宽度，间距与下方「目标词库、分类」一致。
                .child(
                    Element::row()
                        .width_match()
                        .cross(Align::Center)
                        .spacing(ADD_FIELD_GAP)
                        .child(short_field_label("编码"))
                        .child(
                            Element::text_input(code, "例如 wqvb")
                                .height(ADD_FIELD_H)
                                .width(ADD_INPUT_W),
                        )
                        .child(
                            Element::label("权重")
                                .font_size(12.0)
                                .fg_role(Role::TextMuted)
                                .max_lines(1)
                                .width(36),
                        )
                        .child(
                            Element::stack()
                                .width(ADD_WEIGHT_W)
                                .height(ADD_FIELD_H)
                                .child(
                                    Element::text_input(weight, "整数，可留空")
                                        .numeric()
                                        .height(ADD_FIELD_H)
                                        .width_match(),
                                )
                                // 无 weight 列时叠一层红色描边；leaf 不吞指针事件，
                                // 不会挡住下面输入框的点击。完整原因在符号的悬停提示里。
                                .child({
                                    let f = no_weight.clone();
                                    Element::leaf()
                                        .fill()
                                        .corner(6.0)
                                        .border(Color::hex(0xE04040), 2)
                                        .visible_when(move || f())
                                }),
                        )
                        // 目标词库无 weight 列时，在输入框右侧放一个警示符号；
                        // 完整原因放进悬停提示（延迟已设为 0，即刻显示）。
                        .child(
                            Element::label("⚠")
                                .font_size(17.0)
                                .fg_role(Role::Warning)
                                .visible_when({
                                    let f = no_weight.clone();
                                    move || f()
                                })
                                .tooltip("目标词库没有 weight 列，权重不会写进文件"),
                        ),
                )
                // 词条同行右边显示自动编码，并按一下填回编码框。
                .child(
                    Element::row()
                        .width_match()
                        .cross(Align::Center)
                        .spacing(ADD_FIELD_GAP)
                        .child(short_field_label("词条"))
                        .child(
                            Element::text_input(text, "词条文字")
                                .height(ADD_FIELD_H)
                                .width(ADD_INPUT_W)
                                .autofocus()
                                // text_input 没有 on_change：回车 / 失焦时把 code 原值重写一次，
                                // 逼「编码或词条」那份派生列表跟着重算。
                                .on_commit({
                                    let c = code;
                                    move |_| c.set(c.get())
                                })
                                .on_submit({
                                    let c = code;
                                    move |_| c.set(c.get())
                                }),
                        )
                        .child(
                            // WindUI 的 button 固定居中文字；用可点击容器复刻描边按钮，
                            // 让动态文案在固定宽度里左对齐。
                            Element::row()
                                .cross(Align::Center)
                                .height(ADD_FIELD_H)
                                .min_width(ADD_FILL_BTN_MIN_W)
                                .padding_xy(10, 0)
                                .corner(4.0)
                                .border_role(Role::TextMuted, 1)
                                .enabled_signal(auto_ready)
                                .clickable()
                                .child(
                                    Element::label_signal(auto_button_text)
                                        .font_size(14.0)
                                        .fg_role(Role::TextMuted)
                                        .width_match()
                                        .text_align(Align::Start)
                                        .max_lines(1)
                                        .truncate(Truncate::End),
                                )
                                .on_click({
                                    let enc = encoder;
                                    move |ctx| {
                                        if let Some(c) = enc.primary(&text.get()) {
                                            code.set(c);
                                            ctx.toast_ok("已填入自动编码");
                                        }
                                    }
                                }),
                        ),
                )
                .child(dropdown_pair_row(
                    Element::dropdown(names, dict_sel)
                        .min_width(DROPDOWN_MIN_W)
                        .height(30),
                    Element::dropdown_signal(sort_opts, sort_sel)
                        .min_width(DROPDOWN_MIN_W)
                        .height(30),
                ))
                .child(Element::divider())
                .child(
                    Element::row()
                        .width_match()
                        .cross(Align::Center)
                        .spacing(8)
                        .child(
                            Element::label("编码或词条相同的现有词条")
                                .font_size(11.5)
                                .font_weight(600)
                                .fg_role(Role::TextMuted)
                                .max_lines(1),
                        )
                        .child(Element::flex_spacer())
                        .child(
                            Element::label_signal(hit_count)
                                .font_size(11.0)
                                .fg_role(Role::TextSubtle)
                                .max_lines(1),
                        ),
                )
                // 词条框是普通 Signal：它变了不会推高派生列表的版本号。
                // 用 switcher 以词条内容为 key，词条一改就把整块列表子树重建一次，
                // 这样「编码或词条相同」两种输入都能实时刷新。
                .child({
                    let (list_st, list_ui, list_code) = (st.clone(), ui.clone(), code);
                    Element::switcher(text.map(|t: &String| t.clone()), move |_| {
                        Element::col()
                            .width_match()
                            .height(ADD_LIST_H)
                        .bg_role(Role::Surface)
                        .border_role(Role::Divider, 1)
                        .corner(6.0)
                        .child(
                            Element::row()
                                .width_match()
                                .spacing(6)
                                .padding_edges(Insets::new(10, 5, 10, 5))
                                .bg_role(Role::SurfaceAlt)
                                .child(cell(String::from("编码"), 0.7, 12.5, true))
                                .child(cell(String::from("词条"), 1.4, 12.5, true))
                                .child(cell(String::from("权重"), 0.4, 12.5, true))
                                .child(cell(String::from("词条来源"), 1.0, 12.5, true)),
                        )
                        .child(Element::divider())
                        .child(
                            Element::list_signal(shown_hits, |h: &CodeHit| h.key(), {
                                let st_m = list_st.clone();
                                let ui_m = list_ui.clone();
                                let code_m = list_code;
                                move |h: CodeHit| {
                                    // 右键：就地注释隐藏 / 删除这一条（都走二次确认）。
                                    let (st_r, ui_r, h_r) =
                                        (st_m.clone(), ui_m.clone(), h.clone());
                                    // 来源那格要先建：`h` 的字段接下来会被逐个移进 label。
                                    let src = source_cell(&h, 13.5);
                                    let key = h.key();
                                    // 命中原因改为高亮对应单元格（编码 / 词条 / 两者都亮）。
                                    let why = h.why;
                                    let hit_code =
                                        matches!(why, HitWhy::Code | HitWhy::Both);
                                    let hit_text =
                                        matches!(why, HitWhy::Text | HitWhy::Both);
                                    // 左键点中的行用强调色淡底高亮；再点别的行就换过去。
                                    let (bg_sel, click_sel, click_key) =
                                        (hit_sel, hit_sel, key.clone());
                                    let bg_key = key.clone();
                                    Element::row()
                                        .width_match()
                                        .cross(Align::Center)
                                        .spacing(6)
                                        .padding_edges(Insets::new(10, 5, 10, 5))
                                        .bg_when(move || {
                                            if bg_sel.get().as_deref() == Some(bg_key.as_str()) {
                                                windui::theme::current()
                                                    .palette
                                                    .accent
                                                    .scale_alpha(0.16)
                                            } else {
                                                Color::TRANSPARENT
                                            }
                                        })
                                        .clickable()
                                        .cursor(CursorShape::Hand)
                                        .child(hit_cell(h.code, 0.7, 13.5, hit_code))
                                        .child(hit_cell(h.text, 1.4, 13.5, hit_text))
                                        .child(cell_tip(h.weight, 0.4, 13.5, true))
                                        .child(src)
                                        .on_click(move |_| {
                                            click_sel.set(Some(click_key.clone()))
                                        })
                                        .on_context_menu(move || {
                                            hit_menu(&st_r, &ui_r, &h_r, code_m)
                                        })
                                }
                            })
                                .weight(1.0),
                            )
                    })
                })
                .child(
                    Element::row()
                        .width_match()
                        .cross(Align::Center)
                        .spacing(8)
                        .child(svc_button(&st, &ui))
                        .child(
                            Element::checkbox("写入后重启服务", restart_after)
                                .font_size(11.5)
                                .height(30),
                        )
                        .child(Element::flex_spacer())
                        .child(put("插入", edit::Order::Sorted, true))
                        .child(put("追加", edit::Order::Append, false))
                        .child(
                            Element::button("取消")
                                .danger()
                                .on_click(|ctx| ctx.request_close()),
                        ),
                ),
        )
}

// —— 加词窗口的重码行：右键修改 / 移动 / 复制 / 注释 / 删除 ——

/// 重码列表里某一行（`h` 已定位到词库 + 条目）的右键菜单。
fn hit_menu(st: &Rc<Store>, ui: &Ui, h: &CodeHit, code: Signal<String>) -> Vec<MenuItem> {
    // 定位不到具体条目时不给改文件的入口（宁可什么都不给，也别改错行）。
    let Some(t) = info_of(st, h.dict, h.ei) else {
        return Vec::new();
    };
    // 最上面先给「修改…」：和主窗口词条右键是同一个编辑窗 / 同一套写回逻辑。
    let edit = {
        let (st, ui, t) = (st.clone(), ui.clone(), t.clone());
        MenuItem::run(
            "修改…",
            move |ctx| open_edit_dialog(ctx, st.clone(), ui.clone(), t.clone()),
            false,
        )
    };
    let move_to = {
        let (st, ui, t) = (st.clone(), ui.clone(), t.clone());
        MenuItem::run(
            "移动到…",
            move |ctx| open_place_dialog(ctx, st.clone(), ui.clone(), t.clone(), true),
            false,
        )
    };
    let copy_to = {
        let (st, ui, t) = (st.clone(), ui.clone(), t.clone());
        MenuItem::run(
            "复制到…",
            move |ctx| open_place_dialog(ctx, st.clone(), ui.clone(), t.clone(), false),
            false,
        )
    };
    let hide = {
        let (st, ui, t) = (st.clone(), ui.clone(), t.clone());
        MenuItem::run(
            "注释隐藏…",
            move |ctx| confirm_hit_hide(ctx, st.clone(), ui.clone(), t.clone(), code),
            false,
        )
    };
    let del = {
        let (st, ui, t) = (st.clone(), ui.clone(), t.clone());
        MenuItem::run(
            "直接删除…",
            move |ctx| confirm_hit_delete(ctx, st.clone(), ui.clone(), t.clone(), code),
            false,
        )
        .danger()
    };
    vec![
        edit,
        MenuItem::separator(),
        move_to,
        copy_to,
        MenuItem::separator(),
        hide,
        MenuItem::separator(),
        del,
    ]
}

/// 重码行写完之后的收尾：刷新主窗口视图 / 左列计数，再逼重码列表重算一遍。
///
/// 列表是「编码信号 → 重码数组」的派生信号，源不写它就不会重算；把同一个值再写一遍
/// 只是为了让版本号往前滚一格（`set` 不在乎值变没变）。
fn done_in_add(ctx: &mut EventCtx, st: &Rc<Store>, ui: &Ui, msg: String, dict: u32, code: Signal<String>) {
    ui.status.set(msg.clone());
    ctx.toast_ok(msg);
    refresh_after_write(st, ui, &[dict], None);
    code.set(code.get());
    ctx.request_close();
}

fn confirm_hit_delete(ctx: &mut EventCtx, st: Rc<Store>, ui: Ui, t: TargetInfo, code: Signal<String>) {
    let lines = vec![
        t.brief(),
        format!(
            "{}  ·  第 {} 行{}",
            t.file_name,
            t.line + 1,
            if t.sort.is_empty() {
                String::new()
            } else {
                format!("  ·  分类 {}", t.sort)
            }
        ),
    ];
    let restart_after = ui.restart_after;
    let run = Rc::new(move |ctx: &mut EventCtx| match apply_delete(&st, &t) {
        Ok(m) => {
            done_in_add(ctx, &st, &ui, m, t.dict, code);
            if restart_after.get() {
                restart_service_click(ctx, &st, &ui);
            }
        }
        Err(e) => fail(ctx, &ui, e),
    });
    open_confirm(
        ctx,
        "确认删除词条",
        String::from("删除后这一行会从词库文件里消失（可恢复：同名 .bak）。"),
        lines,
        "删除",
        true,
        restart_after,
        run,
    );
}

fn confirm_hit_hide(ctx: &mut EventCtx, st: Rc<Store>, ui: Ui, t: TargetInfo, code: Signal<String>) {
    let lines = vec![
        t.brief(),
        format!(
            "{}  ·  第 {} 行{}",
            t.file_name,
            t.line + 1,
            if t.sort.is_empty() {
                String::new()
            } else {
                format!("  ·  分类 {}", t.sort)
            }
        ),
        String::from("注释隐藏 = 在这一行前面加 #，输入法不再读它，但文件里还留着。"),
    ];
    let restart_after = ui.restart_after;
    let run = Rc::new(move |ctx: &mut EventCtx| match apply_hide(&st, &t, true) {
        Ok(m) => {
            done_in_add(ctx, &st, &ui, m, t.dict, code);
            if restart_after.get() {
                restart_service_click(ctx, &st, &ui);
            }
        }
        Err(e) => fail(ctx, &ui, e),
    });
    open_confirm(
        ctx,
        "确认注释隐藏",
        String::from("这一条会被注释掉，不再参与输入。"),
        lines,
        "注释隐藏",
        false,
        restart_after,
        run,
    );
}

// —— 复制到 / 移动到 ——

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

/// 移动 / 复制窗尺寸：宽固定，高按内容算，不写死 360。
const PLACE_W: i32 = 560;
const PLACE_PAD: i32 = 18;
/// 底部内边距单独收小，按钮行下方不留大块空白（上/左/右仍是 PLACE_PAD）。
const PLACE_BOTTOM_PAD: i32 = 6;
const PLACE_SPACING: i32 = 10;
const PLACE_TITLE_H: i32 = 36; // popup_title_bar 自绘标题栏（和修改/加词窗同一套）
const PLACE_FIELD_H: i32 = 30;
const PLACE_BTN_H: i32 = 30;
/// 最后一行说明到按钮行的小间距，让按钮往上贴近下拉框。
const PLACE_TIP_GAP: i32 = 4;

/// 按内容算移动 / 复制窗高度：标题 + 信息行 + 分隔线 + 两个下拉字段
/// + 两行说明 + 小间距 + 按钮行 + 内边距 + 各项间距。说明行按字宽估算换行。
fn place_height(moving: bool, sort: &str) -> i32 {
    let avail = (PLACE_W - PLACE_PAD * 2) as f32;
    let rows = |s: &str, size: f32| -> i32 {
        let w: f32 = s
            .chars()
            .map(|c| if c.is_ascii() { size * 0.55 } else { size })
            .sum();
        ((w / avail).ceil() as i32).clamp(1, 2)
    };
    let tip1 = "追加：加到目标分类的最下面；插入：按「编码升序 → 权重降序」放到位。";
    let tip2 = if moving {
        "移动 = 复制到目标 + 从当前词库删掉这条。写入前会把两个文件都备份为 .bak。"
    } else {
        "复制 = 当前词库保留这一条，目标词库再加一条。写入前会把目标文件备份为 .bak。"
    };
    // 信息行可能带分类名，字多时占两行；这里按最坏情况估一次。
    let info = format!("kwwl  ·  词库名  ·  {}", if sort.is_empty() { "无分类" } else { sort });
    let info_h = (rows(&info, 11.0) as f32 * 11.0 * 1.45).ceil() as i32;
    let tip_h = |s: &str| (rows(s, 11.0) as f32 * 11.0 * 1.45).ceil() as i32;
    // 自绘标题栏 36px 独立在最外；内层 padding 18/6 + spacing 10，
    // 内层顶层 4 项：信息 / 分隔线 / 1 行双下拉字段 / 说明组(2 行+按钮)，3 个间距。
    // 说明组内部 tip1 / tip2 / 按钮之间各一个 TIP_GAP。与修改窗 edit_height 同构，
    // 保证几个弹窗按钮下方的留白一致（不再像系统标题栏那样多留 30px）。
    PLACE_TITLE_H
        + PLACE_PAD + PLACE_BOTTOM_PAD
        + info_h
        + 1 // divider
        + PLACE_FIELD_H
        + tip_h(tip1)
        + PLACE_TIP_GAP
        + tip_h(tip2)
        + PLACE_TIP_GAP
        + PLACE_BTN_H
        + 3 * PLACE_SPACING
        + 4 // 行高浮动余量
}

fn open_place_dialog(ctx: &mut EventCtx, st: Rc<Store>, ui: Ui, t: TargetInfo, moving: bool) {
    let list = target_dicts(&st);
    if list.is_empty() {
        fail(ctx, &ui, String::from("方案里没有可写入的词库"));
        return;
    }
    let sorts = Rc::new(dict_sorts(&st));
    let def = list
        .iter()
        .position(|(i, _)| *i == t.dict)
        .unwrap_or(0);
    let def_sort = sorts
        .get(def)
        .and_then(|names| names.iter().position(|n| n == &t.sort))
        .map(|i| i + 1)
        .unwrap_or(0);
    let title = if moving { "移动到词库" } else { "复制到词库" };
    let h = place_height(moving, &t.sort);
    ctx.open_window(
        Window::new(title, PLACE_W, h)
            .icon(memo_icon())
            .modal(true)
            .resizable(false)
            .centered(true)
            .frameless(true)
            .content(move || {
                place_body(
                    st,
                    ui,
                    t,
                    PlaceInit {
                        moving,
                        list,
                        sorts,
                        def,
                        def_sort,
                    },
                )
            }),
    );
}

/// 「复制到 / 移动到」对话框的入参（打包成一个结构：八个参数 clippy 要嫌多）。
struct PlaceInit {
    moving: bool,
    list: Vec<(u32, String)>,
    sorts: Rc<Vec<Vec<String>>>,
    def: usize,
    def_sort: usize,
}

fn place_body(st: Rc<Store>, ui: Ui, t: TargetInfo, init: PlaceInit) -> Element {
    let PlaceInit {
        moving,
        list,
        sorts,
        def,
        def_sort,
    } = init;
    let names: Vec<String> = list.iter().map(|(_, n)| n.clone()).collect();
    let dict_sel = signal(def);
    let sort_sel = signal(def_sort);

    // 分类选项跟着目标词库走：选项 0 恒为「（无分类）」，其后是那张词库自己的分类。
    let sorts_opt = sorts.clone();
    let sort_opts = dict_sel.map(move |i| {
        let mut v = vec![String::from("（无分类）")];
        if let Some(c) = sorts_opt.get(*i) {
            v.extend(c.iter().cloned());
        }
        v
    });

    let btn = |label: &str, sorted: bool, primary: bool| -> Element {
        let (st_c, ui_c, t_c) = (st.clone(), ui.clone(), t.clone());
        let (list_c, sorts_c) = (list.clone(), sorts.clone());
        let make = move |ctx: &mut EventCtx| {
            let Some((dst, _)) = list_c.get(dict_sel.get()).cloned() else {
                ctx.toast_err("先选一个目标词库");
                return;
            };
            // 下拉把越界索引显示成「最后一项」，这里按同一规则夹一次，
            // 免得「看到的是 A 分类、实际写进默认段」这种静默错位。
            let opts = sorts_c
                .get(dict_sel.get())
                .cloned()
                .unwrap_or_default();
            let idx = sort_sel.get().min(opts.len());
            let sort = if idx == 0 {
                None
            } else {
                opts.get(idx - 1).cloned()
            };
            let msg = apply_place(
                &st_c,
                &t_c,
                dst,
                sort.as_deref(),
                if sorted {
                    edit::Order::Sorted
                } else {
                    edit::Order::Append
                },
                moving,
            );
            match msg {
                Ok(m) => done(ctx, &st_c, &ui_c, m, &[t_c.dict, dst], ui_c.row_sel.get()),
                Err(e) => fail(ctx, &ui_c, e),
            }
        };
        let mut b = Element::button(label).on_click(make);
        if !primary {
            b = b.neutral().outline();
        }
        b
    };

    let title_sub = format!("{}  {}", t.dict_name, t.file_name);
    Element::col()
        .fill()
        .bg_role(Role::Bg)
        .child(popup_title_bar(
            if moving {
                "移动到词库"
            } else {
                "复制到词库"
            },
            title_sub,
        ))
        .child(
            Element::col()
                .width_match()
                .padding_edges(Insets::new(
                    PLACE_PAD,
                    PLACE_PAD,
                    PLACE_PAD,
                    PLACE_BOTTOM_PAD,
                ))
                .spacing(PLACE_SPACING)
                .child(
                    Element::label(format!(
                        "{}  ·  {}  ·  {}",
                        t.brief(),
                        t.dict_name,
                        if t.sort.is_empty() {
                            String::from("无分类")
                        } else {
                            t.sort.clone()
                        }
                    ))
                    .font_size(11.0)
                    .fg_role(Role::TextMuted)
                    .max_lines(1)
                    .truncate(Truncate::End),
                )
                .child(Element::divider())
                .child(dropdown_pair_row(
                    Element::dropdown(names, dict_sel)
                        .min_width(DROPDOWN_MIN_W)
                        .height(30),
                    Element::dropdown_signal(sort_opts, sort_sel)
                        .min_width(DROPDOWN_MIN_W)
                        .height(30),
                ))
                .child(
                    Element::col()
                        .width_match()
                        .spacing(PLACE_TIP_GAP)
                        .child(
                            Element::label(
                                "追加：加到目标分类的最下面；插入：按「编码升序 → 权重降序」放到位。",
                            )
                            .font_size(11.0)
                            .fg_role(Role::TextSubtle)
                            .max_lines(2)
                            .width_match(),
                        )
                        .child(
                            Element::label(if moving {
                                "移动 = 复制到目标 + 从当前词库删掉这条。写入前会把两个文件都备份为 .bak。"
                            } else {
                                "复制 = 当前词库保留这一条，目标词库再加一条。写入前会把目标文件备份为 .bak。"
                            })
                            .font_size(11.0)
                            .fg_role(Role::TextSubtle)
                            .max_lines(2)
                            .width_match(),
                        )
                        .child(
                            Element::row()
                                .width_match()
                                .cross(Align::Center)
                                .spacing(8)
                                .child(Element::flex_spacer())
                                .child(btn("插入", true, true))
                                .child(btn("追加", false, false))
                                .child(
                                    Element::button("取消")
                                        .danger()
                                        .on_click(|ctx| ctx.request_close()),
                                ),
                        ),
                ),
        )
}

// —— 删除 / 注释（二次确认）——

fn confirm_delete(ctx: &mut EventCtx, st: Rc<Store>, ui: Ui, t: TargetInfo) {
    let lines = vec![
        t.brief(),
        format!(
            "{}  ·  第 {} 行{}",
            t.file_name,
            t.line + 1,
            if t.sort.is_empty() {
                String::new()
            } else {
                format!("  ·  分类 {}", t.sort)
            }
        ),
    ];
    let restart_after = ui.restart_after;
    let run = Rc::new(move |ctx: &mut EventCtx| match apply_delete(&st, &t) {
        Ok(m) => {
            done(ctx, &st, &ui, m, &[t.dict], ui.row_sel.get());
            if restart_after.get() {
                restart_service_click(ctx, &st, &ui);
            }
        }
        Err(e) => fail(ctx, &ui, e),
    });
    open_confirm(
        ctx,
        "确认删除词条",
        String::from("删除后这一行会从词库文件里消失（可恢复：同名 .bak）。"),
        lines,
        "删除",
        true,
        restart_after,
        run,
    );
}

fn confirm_hide(ctx: &mut EventCtx, st: Rc<Store>, ui: Ui, t: TargetInfo, on: bool) {
    let lines = vec![
        t.brief(),
        format!(
            "{}  ·  第 {} 行{}",
            t.file_name,
            t.line + 1,
            if t.sort.is_empty() {
                String::new()
            } else {
                format!("  ·  分类 {}", t.sort)
            }
        ),
        String::from(if on {
            "注释隐藏 = 在这一行前面加 `#`，输入法不再读它，但文件里还留着。"
        } else {
            "取消注释 = 去掉行首的 `#`，让这一条重新生效。"
        }),
    ];
    let restart_after = ui.restart_after;
    let run = Rc::new(move |ctx: &mut EventCtx| match apply_hide(&st, &t, on) {
        Ok(m) => {
            done(ctx, &st, &ui, m, &[t.dict], ui.row_sel.get());
            if restart_after.get() {
                restart_service_click(ctx, &st, &ui);
            }
        }
        Err(e) => fail(ctx, &ui, e),
    });
    open_confirm(
        ctx,
        if on {
            "确认注释隐藏"
        } else {
            "确认取消注释"
        },
        if on {
            String::from("这一条会被注释掉，不再参与输入。")
        } else {
            String::from("这一条会恢复生效。")
        },
        lines,
        if on { "注释隐藏" } else { "取消注释" },
        false,
        restart_after,
        run,
    );
}

/// 通用二次确认框：窄一点，备份提示放标题栏，正文只留「一句话 + 细节」。
const CONFIRM_W: i32 = 380;
const CONFIRM_PAD: i32 = 10;
/// 底部内边距单独收小，按钮行下方不留大块空白（上/左/右仍是 CONFIRM_PAD）。
const CONFIRM_BOTTOM_PAD: i32 = 6;
const CONFIRM_SPACING: i32 = 9;
const CONFIRM_TITLE_H: i32 = 36;
const CONFIRM_BTN_H: i32 = 30;

/// 按正文实际行数算窗口高度，不留被 flex_spacer 撑出来的大片空白。
/// 各类确认框行数不同（加词 3 行 / 删除 2 行 / 注释 3 行且带长句）：写死一个高度
/// 要么短框空一大截，要么长框把按钮压到文字上，所以按内容量体裁衣。
fn confirm_height(head: &str, lines: &[String]) -> i32 {
    let avail = (CONFIRM_W - CONFIRM_PAD * 2) as f32;
    // 粗估一段文字占几行：中文按字号算宽、ASCII 按 0.55 字号（偏保守）。
    // label 都设了 max_lines(2)，实际最多显示 2 行，估算也照此封顶。
    let rows = |s: &str, size: f32| -> i32 {
        let w: f32 = s
            .chars()
            .map(|c| if c.is_ascii() { size * 0.55 } else { size })
            .sum();
        ((w / avail).ceil() as i32).clamp(1, 2)
    };
    let head_h = (rows(head, 12.5) as f32 * 12.5 * 1.45).ceil() as i32;
    let lines_h: i32 = lines
        .iter()
        .map(|l| (rows(l, 15.0) as f32 * 15.0 * 1.45).ceil() as i32)
        .sum();
    // 子元素 = head + N 行明细 + 底部按钮行，相邻间距共 N+1 个。
    CONFIRM_TITLE_H
        + CONFIRM_PAD + CONFIRM_BOTTOM_PAD
        + head_h
        + lines_h
        + (lines.len() as i32 + 1) * CONFIRM_SPACING
        + CONFIRM_BTN_H
        + 4 // 行高随字体/主题浮动，留一点余量别把按钮压到文字上
}

/// 确认框标题栏：和加词窗口同款，标题后面直接写清楚会先备份 .bak。
fn confirm_title_bar(title: String) -> Element {
    Element::row()
        .width_match()
        .height(CONFIRM_TITLE_H)
        .padding_edges(Insets::new(16, 0, 0, 0))
        .spacing(9)
        .cross(Align::Center)
        .bg_role(Role::Surface)
        .border_role(Role::Divider, 1)
        .border_edges(Edges::BOTTOM)
        .window_drag()
        .child(
            Element::label(title)
                .font_size(13.0)
                .font_weight(600)
                .fg_role(Role::Text)
                .max_lines(1),
        )
        .child(Element::flex_spacer())
        .child(
            Element::label("写入前会把目标文件备份为 .bak。")
                .font_size(10.5)
                .fg_role(Role::TextSubtle)
                .max_lines(1),
        )
        .child(Element::window_button(WindowButtonKind::Close))
}

// 这里 8 个参数都是一次性文案 / 回调，打包成 struct 反而让 5 处调用更难读。
#[allow(clippy::too_many_arguments)]
fn open_confirm(
    ctx: &mut EventCtx,
    title: &str,
    head: String,
    lines: Vec<String>,
    ok_label: &str,
    danger: bool,
    restart_after: Signal<bool>,
    run: Rc<dyn Fn(&mut EventCtx)>,
) {
    let title = title.to_string();
    let head = head.to_string();
    let ok_label = ok_label.to_string();
    let h = confirm_height(&head, &lines);
    ctx.open_window(
        Window::new(title.clone(), CONFIRM_W, h)
            .icon(memo_icon())
            .modal(true)
            .resizable(false)
            .centered(true)
            .frameless(true)
            .content(move || {
                confirm_body(
                    title.clone(),
                    head,
                    lines,
                    ok_label,
                    danger,
                    restart_after,
                    run,
                )
            }),
    );
}

fn confirm_body(
    title: String,
    head: String,
    lines: Vec<String>,
    ok_label: String,
    danger: bool,
    restart_after: Signal<bool>,
    run: Rc<dyn Fn(&mut EventCtx)>,
) -> Element {
    let mut inner = Element::col()
        .width_match()
        .weight(1.0)
        .padding_edges(Insets::new(
            CONFIRM_PAD,
            CONFIRM_PAD,
            CONFIRM_PAD,
            CONFIRM_BOTTOM_PAD,
        ))
        .spacing(CONFIRM_SPACING)
        .child(
            // 提示行用正文原来的小号灰字，不加粗；明细行反过来用大号正文字。
            Element::label(head)
                .font_size(12.5)
                .fg_role(Role::TextMuted)
                .max_lines(2)
                .width_match(),
        );
    for l in lines {
        inner = inner.child(
            Element::label(l)
                .font_size(15.0)
                .fg_role(Role::Text)
                .max_lines(2)
                .width_match(),
        );
    }
    let mut ok = Element::button(ok_label);
    if danger {
        ok = ok.danger();
    }
    let ok = ok.on_click(move |ctx| run(ctx));
    Element::col()
        .fill()
        .bg_role(Role::Bg)
        .child(confirm_title_bar(title))
        .child(
            inner
                .child(Element::flex_spacer())
                .child(
                    Element::row()
                        .width_match()
                        .cross(Align::Center)
                        .spacing(8)
                        .child(
                            Element::checkbox("重启服务", restart_after)
                                .font_size(11.5)
                                .height(30)
                                .tooltip("勾选后，写入成功会自动重启 WindInput 服务（与加词窗口同一开关）"),
                        )
                        .child(Element::flex_spacer())
                        .child(ok)
                        .child(
                            Element::button("取消")
                                .danger()
                                .on_click(|ctx| ctx.request_close()),
                        ),
                ),
        )
}

fn detail_pane(ui: &Ui, st: &Rc<Store>, focus_search: Signal<u64>) -> Element {

    let desc = ui.d_desc;
    let badge = ui.d_badge;
    let head = Element::col()
        .width_match()
        .spacing(3)
        .child(
            Element::row()
                .width_match()
                .cross(Align::Center)
                .spacing(8)
                .child(
                    Element::label_signal(ui.d_title)
                        .font_size(16.0)
                        .font_weight(600)
                        .fg_role(Role::Text)
                        .max_lines(1)
                        .truncate(Truncate::End)
                        .weight(1.0),
                )
                .child(
                    Element::badge(ui.d_badge).visible_when(move || !badge.get().trim().is_empty()),
                )
                .child(
                    Element::label_signal(ui.d_counts)
                        .font_size(11.5)
                        .fg_role(Role::TextMuted),
                ),
        )
        .child(
            Element::label_signal(ui.d_sub)
                .font_size(11.0)
                .fg_role(Role::TextMuted)
                .width_match(),
        )
        .child(
            Element::label_signal(ui.d_desc)
                .font_size(11.5)
                .fg_role(Role::TextSubtle)
                .width_match()
                .visible_when(move || !desc.get().trim().is_empty()),
        );

    let search = Element::row()
        .width_match()
        .spacing(8)
        .cross(Align::Center)
        .child({
            // 匹配模式在搜索框左边：从左往右读成「用哪种方式 · 找什么」。
            // 分段控件绑 ui.mode（0 = 模糊，1 = 精确），点击即生效并立刻重筛。
            let st_c = st.clone();
            let ui_c = ui.clone();
            Element::segmented(vec!["模糊匹配", "精确匹配"], ui.mode)
                .tooltip("模糊匹配：词条 / 编码包含搜索词即命中；精确匹配：整串完全相同才命中")
                .on_segment_change(move |ctx, i| {
                    apply_filter(&st_c, &ui_c);
                    ctx.toast(if i == 1 {
                        "精确匹配：整串相同才命中"
                    } else {
                        "模糊匹配：包含搜索词即命中"
                    });
                })
        })
        .child({
            let st_c = st.clone();
            let ui_c = ui.clone();
            Element::text_input(ui.query, "搜索词条或编码…（Ctrl+F）")
                .weight(1.0)
                .focus_select_all_when(focus_search)
                .on_commit(move |_| apply_filter(&st_c, &ui_c))
        })
        .child({
            let ui_c = ui.clone();
            Element::icon_button("✕")
                .tooltip("清空搜索")
                .on_click(move |_| ui_c.query.set(String::new()))
        })
        // 两个开关式筛选贴在搜索栏最右：激活后只看重复项，再叠加搜索词。
        .child(dup_pill(
            "重复编码",
            ui.dup_code,
            "只显示编码出现 2 次及以上的词条（多字词共用同一编码）",
            st,
            ui,
        ))
        .child(dup_pill(
            "重复词条",
            ui.dup_text,
            "只显示词条文字出现 2 次及以上的词条（同一词在不同词库 / 编码里重复）",
            st,
            ui,
        ))
        // 被「注释隐藏」压掉的行默认不出现，需要时在这儿翻出来看（也能右键取消注释）。
        .child(dup_pill(
            "显示注释词条",
            ui.show_commented,
            "把被 # 注释掉的词条也列出来（右键可「取消注释」恢复）",
            st,
            ui,
        ))
        // 「加词」跟在筛选开关后面：前半截是「看什么」，它开始进入「改什么」。
        .child({
            let st_a = st.clone();
            let ui_a = ui.clone();
            Element::button("加词")
                .neutral()
                .outline()
                .tooltip("往指定词库 / 库内分类里新加一条词条（会先备份为 .bak）")
                .on_click(move |ctx| open_add_dialog(ctx, st_a.clone(), ui_a.clone()))
        })
        .child({
            let st_c = st.clone();
            let ui_c = ui.clone();
            Element::button("检查词组编码")
                .neutral()
                .outline()
                .tooltip("按当前方案的 encoder 规则逐条核对词组编码是否与自动编码一致")
                .on_click(move |ctx| open_code_check(ctx, &st_c, &ui_c))
        });

    let table = detail_table::detail_table(
        ui.rows,
        ui.marks,
        ui.row_sel,
        vec![
            // 列宽是**相对权重**：表格始终撑满可用宽度（框架按权重瓜分）。
            ("编码", 0.60),
            ("词条", 1.80),
            ("权重", 0.40),
            ("词库分档", 0.66),
            ("词条来源", 1.02),
            ("库内分类", 0.60),
        ],
        {
            let rows = ui.rows;
            move |ctx: &mut EventCtx, row: usize| {
                // 双击 / 回车：复制词条（第二列）。
                if let Some(t) = rows.with(|v| v.get(row).map(|r| r[1].clone())) {
                    ctx.clipboard_set(&t);
                    ctx.toast(format!("已复制「{t}」"));
                }
            }
        },
        {
            let st_m = st.clone();
            let ui_m = ui.clone();
            move |row: usize| entry_menu(&st_m, &ui_m, row)
        },
    );

    let empty_hint = Element::col()
        .align_xy(Align::Center, Align::Center)
        .spacing(4)
        .visible_when({
            let empty = ui.empty;
            move || empty.get()
        })
        .child(
            Element::label_signal(ui.hint)
                .font_size(13.0)
                .fg_role(Role::TextMuted),
        );

    let body = Element::stack()
        .weight(1.0)
        .width_match()
        .child(table)
        .child(empty_hint);

    Element::col()
        .height_match()
        .bg_role(Role::Bg)
        .padding_xy(18, 14)
        .spacing(8)
        .child(head)
        .child(Element::divider())
        .child(search)
        .child(body)
}

fn status_bar(ui: &Ui) -> Element {
    Element::row()
        .width_match()
        .height(28)
        .padding_xy(16, 0)
        .cross(Align::Center)
        .spacing(10)
        .bg_role(Role::Surface)
        .border_role(Role::Divider, 1)
        .border_edges(Edges::TOP)
        // 方案概览：原来在路径栏下方那行，现在挪到底部状态栏。
        .child(
            Element::label_signal(ui.summary)
                .font_size(11.0)
                .fg_role(Role::TextMuted)
                .max_lines(1)
                .truncate(Truncate::End)
                .weight(1.0),
        )
        .child(
            Element::label_signal(ui.status)
                .font_size(11.0)
                .fg_role(Role::TextMuted)
                .max_lines(1)
                .truncate(Truncate::End)
                .width(250),
        )
        .child(
            Element::label("↑↓/PgUp·PgDn 导航 · Enter 复制 · 右键编辑 · Ctrl+F 搜索")
                .font_size(10.5)
                .fg_role(Role::TextSubtle),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_fill_caption_shows_primary_code() {
        assert_eq!(auto_fill_caption(Some(String::from("abcd"))), "填入编码：abcd");
        assert_eq!(auto_fill_caption(None), "填入编码");
    }

    #[test]
    fn tooltip_delay_is_zero() {
        assert_eq!(app_theme(false).tooltip.delay_ms(), 0);
        assert_eq!(app_theme(true).tooltip.delay_ms(), 0);
    }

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
        assert!(got[0].ends_with("a.TOML") && got[1].ends_with("b.toml"), "{got:?}");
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
        assert_eq!(
            active_schema_name(&root),
            Some(String::from("ime_wubi86"))
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn default_schema_in_picks_first_file_of_program_folder() {
        let dir = std::env::temp_dir().join(format!("wis_default_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b.schema.toml"), "").unwrap();
        std::fs::write(dir.join("a.schema.toml"), "").unwrap();
        let first = dir.join("a.schema.toml").display().to_string();
        let folders = vec![dir.display().to_string(), String::from(r"X:\other\userdata\schemas")];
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
        assert_eq!(split_schema_path("only.toml"), (String::from("."), String::from("only.toml")));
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
        ui.schema_dir.set(String::from("X:/Program/WindInput/userdata/schemas"));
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
        assert!(ui.loaded_path.get().ends_with("other.toml"), "{}", ui.loaded_path.get());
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
    fn confirm_height_grows_with_content_and_never_clips() {
        let short = confirm_height("即将插入这一条：", &[]);
        let three = confirm_height(
            "即将插入这一条：",
            &[
                String::from("编码 kwwl · 权重 0"),
                String::from("词条 sss"),
                String::from("目标：Default · (无分类)"),
            ],
        );
        let long = confirm_height(
            "这一条会被注释掉，不再参与输入。",
            &[
                String::from("a  ·  工  ·  180"),
                String::from("wubi_word_jidian.dict.yaml  ·  第 1234 行  ·  分类 一级字"),
                String::from("注释隐藏 = 在这一行前面加 `#`，输入法不再读它，但文件里还留着。"),
            ],
        );
        // 再矮也容得下标题栏 + 上下内边距 + 底部按钮行。
        assert!(short >= CONFIRM_TITLE_H + CONFIRM_PAD + CONFIRM_BOTTOM_PAD + CONFIRM_BTN_H);
        assert!(three > short);
        // 带长句换行的注释确认框不能比加词确认框还矮，否则按钮会压到文字上。
        assert!(long >= three, "long={long} three={three}");
        // max_lines(2) 封顶，别把窗口撑得没边。
        assert!(long < 320, "{long}");
    }

    #[test]
    fn edit_height_matches_add_height() {
        let t = TargetInfo {
            dict: 0,
            dict_name: String::from("wubi86"),
            file_name: String::from("wubi86_General_Level1.dict.yaml"),
            code: String::from("a"),
            text: String::from("工"),
            weight: Some(180),
            sort: String::new(),
            commented: false,
            has_weight: true,
            line: 15,
        };
        // 修改窗与加词窗字段 / 列表 / 按钮行数相同，高度必须共用一套算法。
        assert_eq!(edit_height(&t), add_height());
        assert_eq!(EDIT_W, ADD_W);
    }

    #[test]
    fn place_height_fits_content_and_is_reasonable() {
        let h = place_height(false, "");
        // 至少容得下自绘标题栏 + 内边距 + 一行双下拉字段 + 按钮行。
        assert!(h >= PLACE_TITLE_H + PLACE_PAD + PLACE_BOTTOM_PAD + PLACE_FIELD_H + PLACE_BTN_H);
        // 带分类名/长文案也不该比不带时矮。
        assert!(place_height(false, "一级简码与二级简码合并分类超长名字示例") >= h);
        assert!(place_height(true, "") >= h);
        assert!(h < 400, "{h}");
    }

    #[test]
    fn add_height_fits_content_and_is_not_too_tall() {
        let h = add_height();
        // 至少容得下标题 + 内边距 + 四个字段行 + 固定列表 + 按钮行。
        assert!(h >= ADD_TITLE_H + ADD_PAD + ADD_BOTTOM_PAD + ADD_FIELD_H * 4 + ADD_LIST_H);
        // 合并下拉为一行后不该再有原来写死 536 那么高的空白。
        assert!(h < 520, "{h}");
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
        assert_eq!(b.matches("yfjd\t刘雨晨").count(), 1, "同文件移动只该剩一条：{b}");
        assert!(!b.contains("####\nyfjd"), "原位置应已删除：{b}");
    }

    #[test]
    fn move_to_other_file_deletes_from_source() {
        let (st, dir) = fixture("xfile");
        let t = info_of(&st, 1, 0).unwrap(); // B / 个人 / 刘雨晨
        apply_place(&st, &t, 0, None, edit::Order::Append, true).unwrap();
        assert!(!read(&dir.join("b.dict.yaml")).contains("刘雨晨"));
        let a = read(&dir.join("a.dict.yaml"));
        assert!(a.contains("aa\t式\t280\nyfjd\t刘雨晨\t0"), "应追加到 A 库末尾：{a}");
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
        assert!(s.contains("\na\t工\t180\n"), "应保留原权重 180 并去掉首尾空白：{s}");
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
        assert_eq!(
            (hits[0].code.as_str(), hits[0].text.as_str()),
            ("a", "工")
        );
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
    fn code_check_flags_wrong_phrase_and_skips_unmapped_entries() {
        let (st, _dir) = fixture("codecheck");
        // 单字「工」的原码 a：对 / 错两种情况都能查出来。
        let mut right = model::Entry {
            text: "工".into(),
            code: "a".into(),
            ..model::Entry::default()
        };
        let enc = encoder::Encoder::new(
            encoder::Config::default(),
            build_char_codes(&st),
        );
        assert!(check_entry_code(&enc, &right).ok);
        right.code = "z".into();
        let bad = check_entry_code(&enc, &right);
        assert!(!bad.ok);
        assert_eq!(bad.expect, "a");
        assert_eq!(bad.display_line, right.line + 1);

        // 方案没有 encoder 规则时，三字词没有可推算编码，按“跳过”处理。
        let phrase = model::Entry {
            text: "刘雨辰".into(),
            code: "q".into(),
            ..model::Entry::default()
        };
        let skipped = check_entry_code(&enc, &phrase);
        assert!(skipped.ok);
        assert!(skipped.expect.is_empty());
    }

    #[test]
    fn code_check_report_lists_only_wrong_entries() {
        let rows = vec![
            CodeCheckRow {
                dict_idx: 0,
                ei: 0,
                dict: "A".into(),
                display_line: 3,
                code: "x".into(),
                expect: "a".into(),
                text: "工".into(),
                ok: false,
            },
            CodeCheckRow {
                dict_idx: 0,
                ei: 1,
                dict: "A".into(),
                display_line: 8,
                code: "aa".into(),
                expect: "aa".into(),
                text: "式".into(),
                ok: true,
            },
        ];
        let report = code_check_report(&rows);
        assert!(report.contains("工\tx\ta\tA\t3"));
        assert!(!report.contains("式"));
    }

    #[test]
    fn code_check_rows_point_back_to_source_entries() {
        let (st, _dir) = fixture("checkidx");
        let (_summary, rows) = check_phrase_codes(&st).unwrap();
        let row = rows.iter().find(|r| r.text == "式").unwrap();
        // 右键「修正」靠这两个下标回查原条目，字段必须和源文件一致。
        let t = info_of(&st, row.dict_idx, row.ei).unwrap();
        assert_eq!(t.text, row.text);
        assert_eq!(t.code, row.code);
        assert_eq!(t.line + 1, row.display_line);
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
        assert_eq!(ui.marks.get()[0], detail_table::RowMark { dup_code: false });
    }
}
