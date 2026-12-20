//! 右侧明细表：自绘表头 + 虚拟滚动正文。
//!
//! 表头照 `windui::table_sortable` 的画法：标题 + 右侧定宽箭头槽，点列头循环
//! 「无 → 升序 → 降序 → 无」；正文按显示顺序虚拟滚动，回调仍用原始行号。
//! 列宽也可拖动：表头与正文单元格都用 `weight_when` 读同一个权重信号，手柄只改信号
//! + 请求重排，不重建任何行（与库的 `TableCols` 同一招）。
//!
//! 为什么不用 `Element::table_virtual`：它的滚动容器是库内部造的，应用拿不到句柄，
//! 于是两件事都做不了 ——
//!
//! 1. **滚轮步长写死**：框架里一格滚轮恒等于 48px（`ScrollWidget::wheel_vertical`），
//!    而本表行高 42px，一格只滚「一行多」。要按行滚就得自己处理滚轮；
//! 2. **键盘导航**：`table_virtual` 没有选中行，也没有「把第 N 行滚进视口」的入口。
//!
//! 所以这里照 `VirtualList` 的路子自己写：正文挂在滚动容器**内部**的列上（滚动容器仍用
//! 库自带的 `Element::scroll()`，滚轮/滚动条拖拽/滚动钳制/触摸惯性全部照旧），
//! 正文 widget 在 `on_update` 里按滚动量重建视口内那几十行，两端插空占位撑高。
//! 它比库里的正文多出来的能力只有一个：**能读写祖先滚动节点的 `scroll_y`**
//! （`EventCtx::tree_mut` + `Tree::scroll_range` / `Tree::set_scroll_offset`），
//! 这正是滚轮步长与键盘翻页所需要的。
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windui::core::{EventCtx, Layout, NodeId, Tree, Widget};
use windui::geometry::Insets;
use windui::event::{Event, Key, KeyEvent, MouseButton, PointerKind};
use windui::prelude::*;
use windui::render::{Canvas, Paint};
use windui::signal::{Signal, SignalScope};
use windui::text::TextEngine;

/// 明细正文的字号。表格默认用主题的 `font_sm`（13.0），这里大两档。
pub const FONT: f32 = 15.0;

/// 单元格里的单行文本盒高度（定高，见下面的行高算式）。
pub const TEXT_H: i32 = 21;

/// 单元格上下内边距。行要密，上下各留 6px 就够——再多就吃掉了「一屏多看几行」。
const PAD_Y: i32 = 6;

/// 单元格左右内边距。库里的表格是 14，这里与之对齐。
const PAD_X: i32 = 14;

/// 表头单元格上下内边距（与库里一致）。
const HDR_PAD_Y: i32 = 10;

/// 表头排序箭头的槽宽 / 字号 / 与标题的间距（与 windui 表格默认一致）。
/// 槽位恒占宽，只在活动列显示字形：这样排序前后列宽不跳，标题不够长就自己省略。
const SORT_SLOT: i32 = 14;
const SORT_SIZE: f32 = 10.0;
const SORT_GAP: i32 = 2;

/// 表头列分界手柄的命中区向分界**每侧**外扩的宽度（合起来 8px 抓取带）。
/// 手柄本身零宽、不占布局，这一带只影响命中。
const HANDLE_HIT: i32 = 4;

/// 拖动时每列至少保留的宽度：再窄连标题都放不下，就拖不回来了。
const MIN_COL_W: i32 = 48;

/// 一行正文的槽高 = 文本盒 + 上下内边距 + 行下分隔线。
///
/// 三者必须严丝合缝：文本盒定高、行槽定高、分隔线贴行底，否则差出来的那截背景会露在
/// 分隔线下面，看着像「每行多一条横线」。
pub const ROW_H: i32 = TEXT_H + PAD_Y * 2 + 1;

/// 视口上下各多渲染几行：滚动偏移不必是行高的整数倍，撞界回弹还会让内容整体位移。
const OVERSCAN: usize = 4;

/// 一格滚轮（120）滚几行。Windows 默认「每格 3 行」，这里对齐它。
const WHEEL_ROWS: i32 = 3;

/// 悬停叠层的不透明度（与库里 `theme::HOVER_ALPHA` 同值）。
const HOVER_A: f32 = 0.06;

/// 选中行底色：强调色淡底。
const SEL_A: f32 = 0.16;

/// 重码行的淡黄底：「薄薄一层叠在行底色上」。
///
/// 色相不用主题的 `warning`：那是给**文字**用的（亮色主题里是深棕的 amber-800，
/// 拿来当底色会发褐）。这里固定取 amber-500，深浅由透明度调。
///
/// 注释行**不染色**：它们靠编码前那个 `#` 区分（见 `apply_filter`），一片红底
/// 反而把表格的斑马纹搅乱。
const DUP_A: f32 = 0.22;

/// 一行要额外提示的状态（决定底色淡染）。默认 false = 普通行。
///
/// 单个字段、`Copy`：视口内那几十行每帧都带着它走，别塞字符串。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct RowMark {
    /// 编码在本视图里出现 ≥2 次 → 淡黄底。
    pub dup_code: bool,
}

impl RowMark {
    fn tinted(&self) -> bool {
        self.dup_code
    }
}

/// `top`（带 alpha）叠在 `base` 上的结果：`base` 透明时直接返回 `top`。
fn over(base: Color, top: Color) -> Color {
    if top.a == 0 {
        return base;
    }
    if base.a == 0 {
        return top;
    }
    let a = top.a as f32 / 255.0;
    let mix = |b: u8, t: u8| (b as f32 + (t as f32 - b as f32) * a).round() as u8;
    let out_a = base.a as f32 + a * (255.0 - base.a as f32);
    Color::rgba(
        mix(base.r, top.r),
        mix(base.g, top.g),
        mix(base.b, top.b),
        out_a.min(255.0) as u8,
    )
}

/// 双击 / 回车一行时要做什么（参数：`ctx`、真实行下标）。
type OnActivate = Rc<dyn Fn(&mut EventCtx, usize)>;

/// 一行的右键菜单项（参数：真实行下标；菜单在弹出那一刻才构建）。
type RowMenu = Rc<dyn Fn(usize) -> Vec<MenuItem>>;

/// 明细表：`col[ 表头, 分隔线, 滚动正文 ]`。
///
/// - `rows`：整表数据，写入即刷新（几万行也只建视口内那几十行）。
/// - `marks`：与 `rows` 逐行对齐的底色标记（重码行淡黄），两边必须同长。
/// - `sel`：选中行（真实行下标），键盘导航与单击都写它；应用换视图时置 `None` 即可。
/// - `columns`：`(标题, 权重)`，权重是**相对比例**，表格始终撑满可用宽度。
/// - 表头可点击排序：无 → 升序 → 降序 → 无，箭头在标题右侧的定宽槽里（不挤动列宽）。
pub fn detail_table(
    rows: Signal<Vec<Vec<String>>>,
    marks: Signal<Vec<RowMark>>,
    sel: Signal<Option<usize>>,
    columns: Vec<(&'static str, f32)>,
    activate: impl Fn(&mut EventCtx, usize) + 'static,
    menu: impl Fn(usize) -> Vec<MenuItem> + 'static,
) -> Element {
    // 列宽权重是信号：表头与正文一起读它，拖动手柄只写它 + 请求重排，
    // 不必重建任何行（排序/滚动后新建的行也读同一份，天然对齐）。
    let widths: Signal<Vec<f32>> = signal(columns.iter().map(|(_, w)| *w).collect());
    // 表头排序状态闭合在表内部：表头与正文共享它，调用方不用多传一个信号。
    // None = 应用给的原序；点列头按「无 → 升序 → 降序 → 无」循环。
    let sort = signal(None::<SortKey>);

    // 表头右侧留出滚动条占用的那一条：正文在滚动容器里，可用宽被滚动条扣掉，
    // 不扣的话表头最后一列会比正文右移半个滚动条（看着像列错位）。
    let bar_w = windui::core::scrollbar::occupied_w(0).max(0);
    let mut header = Element::row()
        .width_match()
        .cross(Align::Stretch)
        .padding_edges(Insets {
            left: 0,
            top: 0,
            right: bar_w,
            bottom: 0,
        })
        .bg_role(Role::SurfaceAlt);
    let last_col = columns.len().saturating_sub(1);
    for (i, (title, w)) in columns.iter().enumerate() {
        header = header.child(header_cell(i, *title, *w, sort, widths));
        // 手柄插在两格**之间**、零宽不占布局：正好落在列分界线上，表头/正文逐列对齐。
        if i < last_col {
            header = header.child(col_handle(i, widths));
        }
    }

    let body = Element::col()
        .width_match()
        .widget(Body::new(
            rows,
            marks,
            sort,
            widths,
            sel,
            Rc::new(activate),
            Rc::new(menu),
        ))
        .reactive();

    Element::col()
        .width_match()
        .child(header)
        .child(Element::divider())
        .child(Element::scroll().fill().child(body).weight(1.0))
}

/// 点击第 `ci` 列表头后的下一排序状态：非活动列 → 升序；升序 → 降序；降序 → 取消。
/// 与 windui `table_sortable` 的循环一致；点另一列不继承原方向，从升序重新起。
fn next_sort(current: Option<SortKey>, ci: usize) -> Option<SortKey> {
    match current {
        Some(k) if k.column == ci => match k.order {
            SortOrder::Asc => Some(SortKey::desc(ci)),
            SortOrder::Desc => None,
        },
        _ => Some(SortKey::asc(ci)),
    }
}

/// 单元格比较：两侧都能当数字读就按数值比（权重列 380 < 2048），否则按字符串比。
/// 与 windui 表格同款，避免权重列排成字典序。
fn cmp_cells(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
        (Ok(x), Ok(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
        _ => a.cmp(b),
    }
}

/// 按排序状态求「显示位置 → 原始行下标」的排列。`None` 保持应用给的原序（稳定）。
/// 排序只在状态变化时算一次，结果缓存进 `Body::order`，滚动时不再重排。
fn sorted_order(rows: &[Vec<String>], sort: Option<SortKey>) -> Vec<usize> {
    let mut order: Vec<usize> = (0..rows.len()).collect();
    if let Some(k) = sort {
        order.sort_by(|&a, &b| {
            let va = rows[a].get(k.column).map(String::as_str).unwrap_or("");
            let vb = rows[b].get(k.column).map(String::as_str).unwrap_or("");
            let c = cmp_cells(va, vb);
            match k.order {
                SortOrder::Asc => c,
                SortOrder::Desc => c.reverse(),
            }
        });
    }
    order
}

/// 从共享权重信号读第 `ci` 列权重；信号被回收 / 越界 / 数值非法时回退默认。
fn weight_of(widths: Signal<Vec<f32>>, ci: usize, fallback: f32) -> f32 {
    widths
        .try_with(|v| v.get(ci).copied())
        .flatten()
        .filter(|w| w.is_finite() && *w > 0.0)
        .unwrap_or(fallback)
}

/// 两列拖动前的像素宽与权重，算把分界挪 `dx` 后的新权重：和不变、各留至少 `min` px。
/// 与 windui `TableCols::split_pair` 同款；每次 Move 都相对按下时的快照算，不累积误差。
fn split_pair(
    l_px: i32,
    r_px: i32,
    wl: f32,
    wr: f32,
    dx: i32,
    min: i32,
) -> Option<(f32, f32)> {
    let total = l_px + r_px;
    if total < 2 * min || total <= 0 {
        return None;
    }
    let new_l = (l_px + dx).clamp(min, total - min);
    let pair = wl + wr;
    let nl = pair * new_l as f32 / total as f32;
    Some((nl, pair - nl))
}

/// 一个可排序的表头单元格：标题占剩余宽度（放不下就省略），右侧恒留箭头槽。
/// 整格可点击排序；列宽手柄不在这里，而是作为两格之间的兄弟节点插入（见 `col_handle`）。
fn header_cell(
    ci: usize,
    title: &'static str,
    default_w: f32,
    sort: Signal<Option<SortKey>>,
    widths: Signal<Vec<f32>>,
) -> Element {
    let glyph: Signal<String> = sort.map(move |s| match s {
        Some(k) if k.column == ci => match k.order {
            SortOrder::Asc => "▲",
            SortOrder::Desc => "▼",
        },
        _ => "",
    }.to_string());
    let arrow = Element::label_signal(glyph)
        .font_size(SORT_SIZE)
        .fg_role(Role::TextMuted)
        .width(SORT_SLOT)
        .height(18);
    let title_el = Element::label(title)
        .font_size(11.5)
        .font_weight(600)
        .fg_role(Role::TextMuted)
        .max_lines(1)
        .truncate(Truncate::End)
        .weight(1.0)
        .height(18);
    Element::stack()
        .clickable()
        .on_click(move |_| sort.set(next_sort(sort.get(), ci)))
        .weight_when(move || weight_of(widths, ci, default_w))
        .padding_xy(PAD_X, HDR_PAD_Y)
        .child(
            Element::row()
                .width_match()
                .cross(Align::Center)
                .spacing(SORT_GAP)
                .child(title_el)
                .child(arrow),
        )
}

/// 两列之间的零宽拖动手柄：插在表头行里两个单元格中间，节点边界正好是列分界线。
/// `raised` 由 `ColHandle::on_update` 设置（应用的 widget 无法在构建期设这个字段），
/// 让它先于两侧可点击的单元格受测；命中区靠 `hit_slop` 向两侧各扩 `HANDLE_HIT`。
fn col_handle(ci: usize, widths: Signal<Vec<f32>>) -> Element {
    Element::leaf()
        .width(0)
        .widget(ColHandle::new(ci, widths))
        .reactive()
}

/// 表头分界上的列宽拖动手柄：零宽、不占布局，只在悬停/拖动时画一条分界线。
struct ColHandle {
    ci: usize,
    widths: Signal<Vec<f32>>,
    hot: bool,
    drag: Option<DragStart>,
}

/// 按下那一刻的快照：每次 Move 都相对它算，避免逐帧取整积累漂移。
struct DragStart {
    x: i32,
    l_px: i32,
    r_px: i32,
    wl: f32,
    wr: f32,
    changed: bool,
}

impl ColHandle {
    fn new(ci: usize, widths: Signal<Vec<f32>>) -> Self {
        Self { ci, widths, hot: false, drag: None }
    }

    /// 手柄左右两个表头格的绝对矩形：手柄是表头行的直接子节点，
    /// 紧跟第 `ci` 格之后，故按兄弟下标 `ci` / `ci + 1` 取。
    fn pair_bounds(&self, ctx: &mut EventCtx) -> Option<(Rect, Rect)> {
        let me = ctx.id();
        let tree = ctx.tree_mut();
        let header = tree.get(me)?.parent?;
        let siblings: Vec<NodeId> = tree.get(header)?.children.clone();
        Some((
            tree.abs_bounds(*siblings.get(self.ci)?),
            tree.abs_bounds(*siblings.get(self.ci + 1)?),
        ))
    }

    fn damage(&self, ctx: &mut EventCtx) {
        ctx.mark_dirty_rect(ctx.bounds().inflate(HANDLE_HIT + 2));
    }
}

impl Widget for ColHandle {
    fn on_update(&mut self, ctx: &mut EventCtx) {
        // 提升到兄弟节点之前命中：手柄命中区与两侧可点击表头格重叠，
        // 不抬优先级就会被格子的排序点击抢走（库的零宽手柄也是这么做的）。
        ctx.set_node_raised(ctx.id(), true);
    }

    fn measure(&self, _avail: Size, _style: &Style, _text: &mut dyn TextEngine) -> Size {
        // 零宽：不占布局，节点边界即列分界线；高度由表头行的 Stretch 拉满。
        Size::ZERO
    }

    fn hit_slop(&self) -> Insets {
        Insets { left: HANDLE_HIT, right: HANDLE_HIT, top: 0, bottom: 0 }
    }

    fn paint(
        &self,
        bounds: Rect,
        _content: Rect,
        _focused: bool,
        _enabled: bool,
        canvas: &mut dyn Canvas,
        _style: &Style,
    ) {
        if !self.hot && self.drag.is_none() {
            return;
        }
        let th = windui::theme::current();
        let color = th.table.resize_line(&th.palette);
        // 零宽节点：以边界为中线画 2px 竖线（越出自身矩形，表头行不裁剪）。
        canvas.fill_rect(
            bounds.x as f32 - 1.0,
            bounds.y as f32,
            2.0,
            bounds.h as f32,
            &Paint::fill(color),
        );
    }

    fn on_event(&mut self, ctx: &mut EventCtx, ev: &Event) -> bool {
        let Event::Pointer(p) = ev else { return false };
        match p.kind {
            PointerKind::Enter => { self.hot = true; self.damage(ctx); true }
            PointerKind::Leave => { self.hot = false; self.damage(ctx); true }
            PointerKind::Down if p.button == MouseButton::Left => {
                let Some((l, r)) = self.pair_bounds(ctx) else { return true };
                self.drag = Some(DragStart {
                    x: p.pos.x,
                    l_px: l.w,
                    r_px: r.w,
                    wl: weight_of(self.widths, self.ci, 1.0),
                    wr: weight_of(self.widths, self.ci + 1, 1.0),
                    changed: false,
                });
                ctx.capture();
                self.damage(ctx);
                true
            }
            PointerKind::Move if self.drag.is_some() => {
                let d = self.drag.as_mut().expect("上面已判过");
                if let Some((nl, nr)) =
                    split_pair(d.l_px, d.r_px, d.wl, d.wr, p.pos.x - d.x, MIN_COL_W)
                {
                    let same = self.widths.with(|v| {
                        v.get(self.ci).is_some_and(|w| (*w - nl).abs() < 1e-6)
                            && v.get(self.ci + 1).is_some_and(|w| (*w - nr).abs() < 1e-6)
                    });
                    if !same {
                        let ci = self.ci;
                        self.widths.update(|v| {
                            if ci + 1 < v.len() {
                                v[ci] = nl;
                                v[ci + 1] = nr;
                            }
                        });
                        d.changed = true;
                        // 权重变了要重排；写信号只保证重绘（同库的 handle）。
                        ctx.mark_layout_dirty();
                    }
                }
                true
            }
            PointerKind::Up if self.drag.is_some() => {
                self.drag = None;
                ctx.release_capture();
                self.damage(ctx);
                true
            }
            _ => false,
        }
    }

    fn cursor(&self) -> CursorShape {
        CursorShape::SizeWE
    }

    fn on_removed(&mut self) {
        // 表头重建时手柄被回收，别把「正在拖」的状态留在节点里。
        self.drag = None;
        self.hot = false;
    }
}

/// 虚拟滚动正文：按滚动量重建可见行，并接管滚轮 / 键盘。
/// 上次构建的「区间 + 数据版本 + 标记版本 + 选中行」，全同才跳过重建。
type RebuildKey = (usize, usize, u64, u64, i64, u64);

struct Body {
    rows: Signal<Vec<Vec<String>>>,
    /// 与 `rows` 逐行对齐的底色标记。
    marks: Signal<Vec<RowMark>>,
    /// 与表头共享的排序状态；只影响行的显示顺序，不改变 `rows` 本身。
    sort: Signal<Option<SortKey>>,
    /// 显示位置 → 原始行下标。排序后回调仍拿原始下标，编辑/复制不会指错行。
    order: RefCell<Vec<usize>>,
    /// `order` 是按 (数据版本, 排序版本) 缓存的：滚动/选中不重排。
    order_key: Cell<(u64, u64)>,
    /// 与表头共享的列宽权重信号；单元格用 `weight_when` 读它，拖动时不重建行。
    widths: Signal<Vec<f32>>,
    sel: Signal<Option<usize>>,
    activate: OnActivate,
    menu: RowMenu,
    /// 上次构建的 `(首行, 末行, 数据版本, 标记版本, 选中行, 排序版本)`；六项全同才跳过重建。
    ///
    /// 数据版本必须一起比：只比区间的话，原地换一份同长度数据刷不出来。
    /// 标记版本单独比：只翻「显示注释词条」这类会改变底色但行数不变的场景。
    /// 排序版本单独比：换序后同一区间也得重建。
    last: Cell<Option<RebuildKey>>,
    /// 本轮行的构建期信号，重建时整批回收。
    signals: SignalScope,
    /// 滚轮亚格零头（触控板小增量攒够一格再走）。
    rem: Cell<i32>,
}

impl Body {
    fn new(
        rows: Signal<Vec<Vec<String>>>,
        marks: Signal<Vec<RowMark>>,
        sort: Signal<Option<SortKey>>,
        widths: Signal<Vec<f32>>,
        sel: Signal<Option<usize>>,
        activate: OnActivate,
        menu: RowMenu,
    ) -> Self {
        Self {
            rows,
            marks,
            sort,
            order: RefCell::new(Vec::new()),
            order_key: Cell::new((u64::MAX, u64::MAX)),
            widths,
            sel,
            activate,
            menu,
            last: Cell::new(None),
            signals: SignalScope::new(),
            rem: Cell::new(0),
        }
    }

    /// 按当前数据 + 排序状态刷新行序缓存。无排序时就是原序，开销只有一次克隆下标。
    fn sync_order(&self, n: usize) {
        let key = (self.rows.version(), self.sort.version());
        if self.order_key.get() == key {
            return;
        }
        self.order_key.set(key);
        *self.order.borrow_mut() = sorted_order(
            &self.rows.with(|v| v.clone()),
            self.sort.get(),
        );
        debug_assert_eq!(self.order.borrow().len(), n);
    }

    /// 原始行下标当前落在第几个显示位置（键盘导航按显示顺序走，存回的仍是原始下标）。
    fn display_pos(&self, orig: usize) -> Option<usize> {
        self.order.borrow().iter().position(|&i| i == orig)
    }

    /// 最近的滚动祖先的 (滚动量, 视口高)。视口高取实测边框；首帧还没布局时退回窗口高。
    fn metrics(&self, tree: &Tree, id: NodeId) -> (i32, i32) {
        let Some(sc) = scroll_ancestor(tree, id) else {
            return (0, tree.layout_size.h.max(1));
        };
        let n = match tree.get(sc) {
            Some(n) => n,
            None => return (0, tree.layout_size.h.max(1)),
        };
        let h = n.bounds.h - n.padding.vertical() - n.scroll_bars.h;
        let view_h = if h > ROW_H { h } else { tree.layout_size.h.max(1) };
        (n.scroll_y, view_h)
    }

    /// 当前该渲染的行区间 `[first, last)`。
    fn window(&self, scroll_y: i32, view_h: i32, n: usize) -> (usize, usize) {
        if n == 0 {
            return (0, 0);
        }
        let max_scroll = (n as i32 * ROW_H - view_h).max(0);
        let scroll_y = scroll_y.clamp(0, max_scroll);
        let first = (scroll_y / ROW_H) as usize;
        let first = first.saturating_sub(OVERSCAN).min(n);
        let span = (view_h + ROW_H - 1) / ROW_H + 1;
        let last = first
            .saturating_add(span as usize)
            .saturating_add(OVERSCAN * 2)
            .min(n);
        (first, last)
    }

    /// 滚到「让第 `disp` 个显示位置完整可见」的最小位移。
    fn reveal(&self, ctx: &mut EventCtx, disp: usize) {
        let id = ctx.id();
        let tree = ctx.tree_mut();
        let Some(sc) = scroll_ancestor(tree, id) else {
            return;
        };
        let Some(n) = tree.get(sc) else { return };
        let view_h = (n.bounds.h - n.padding.vertical() - n.scroll_bars.h).max(ROW_H);
        let Some((cur, max)) = tree.scroll_range(sc, Axis::Vertical) else {
            return;
        };
        let top = disp as i32 * ROW_H;
        let target = if top < cur {
            top
        } else if top + ROW_H > cur + view_h {
            top + ROW_H - view_h
        } else {
            return;
        };
        tree.set_scroll_offset(sc, Axis::Vertical, target.clamp(0, max));
        ctx.mark_layout_dirty();
    }

    /// 按像素滚动（滚轮）：正数向下。
    fn scroll_px(&self, ctx: &mut EventCtx, dy: i32) {
        if dy == 0 {
            return;
        }
        let id = ctx.id();
        let tree = ctx.tree_mut();
        let Some(sc) = scroll_ancestor(tree, id) else {
            return;
        };
        let Some((cur, max)) = tree.scroll_range(sc, Axis::Vertical) else {
            return;
        };
        let v = (cur + dy).clamp(0, max);
        if v == cur {
            return;
        }
        tree.set_scroll_offset(sc, Axis::Vertical, v);
        ctx.mark_layout_dirty();
    }

    /// 指针位置落在第几行（真实行下标）：表头在正文之外，故只需换算滚动量。
    fn row_at(&self, ctx: &mut EventCtx, y: i32) -> Option<usize> {
        let id = ctx.id();
        let n = self.rows.with(Vec::len);
        self.sync_order(n);
        let tree = ctx.tree_mut();
        let top = tree.abs_bounds(id).y;
        let scroll_y = scroll_ancestor(tree, id)
            .and_then(|sc| tree.get(sc).map(|n| n.scroll_y))
            .unwrap_or(0);
        if y < top {
            return None;
        }
        let disp = ((y - top + scroll_y) / ROW_H) as usize;
        // 显示位置 → 原始行下标：排序后编辑/复制仍定位到同一条词。
        self.order.borrow().get(disp).copied()
    }

    /// 单个按键 → 下一个**显示位置**（调用方再映射回原始行号）。不认识的键返回 `None`。
    fn step(&self, key: Key, cur: Option<usize>, n: usize, view_rows: usize) -> Option<usize> {
        // 还没有选中行时按 ↓ 应落到**第一行**（而不是第二行），按 ↑ 落到最后一行：
        // 起点取「-1 / n」当虚拟的"在列表之外"，加一减一正好落在两端。
        let toward_end = matches!(key, Key::Up | Key::PageUp);
        let at = match cur {
            Some(i) => i as i32,
            None if toward_end => n as i32,
            None => -1,
        };
        let page = (view_rows.max(1) - 1) as i32;
        let next = match key {
            Key::Down => at + 1,
            Key::Up => at - 1,
            Key::PageDown => at + page.max(1),
            Key::PageUp => at - page.max(1),
            Key::Home => 0,
            Key::End => n as i32 - 1,
            _ => return None,
        };
        Some(next.clamp(0, n as i32 - 1) as usize)
    }
}

impl Widget for Body {
    fn focusable(&self) -> bool {
        true
    }

    fn on_update(&mut self, ctx: &mut EventCtx) {
        let ver = self.rows.version();
        let mver = self.marks.version();
        let sver = self.sort.version();
        let n = self.rows.with(Vec::len);
        self.sync_order(n);
        // 数据换了一份（搜索/筛选/换词库）：选中行作废，免得停在越界或不相干的行上。
        if self.sel.get().is_some_and(|i| i >= n) {
            self.sel.set(None);
        }
        let sel = self.sel.get();
        let id = ctx.id();
        let (scroll_y, view_h) = self.metrics(ctx.tree_mut(), id);
        let (first, mut last) = self.window(scroll_y, view_h, n);
        let key = (first, last, ver, mver, sel.map_or(-1, |i| i as i64), sver);
        if self.last.get() == Some(key) {
            return;
        }
        self.last.set(Some(key));

        // 只克隆可见的那几十行：借用在建行之前放掉，构建闭包写信号会撞双借用。
        // 排序后 [first,last) 是**显示区间**，要经 order 映射回原始行号取数据。
        let idxs: Vec<usize> = {
            let order = self.order.borrow();
            order[first.min(order.len())..last.min(order.len())].to_vec()
        };
        let visible: Vec<Vec<String>> = self.rows.with(|v| {
            idxs.iter()
                .map(|&i| v.get(i).cloned().unwrap_or_default())
                .collect()
        });
        // 标记按原始行号取，再跟着行序走；短了就按默认（无色）补，不让它 panic。
        let marks: Vec<RowMark> = self.marks.with(|v| {
            let mut out: Vec<RowMark> = idxs
                .iter()
                .map(|&i| v.get(i).copied().unwrap_or_default())
                .collect();
            out.resize(visible.len(), RowMark::default());
            out
        });
        last = first + visible.len();

        let widths = self.widths.clone();
        let menu = self.menu.clone();
        let mut signals = std::mem::take(&mut self.signals);
        let tree = ctx.tree_mut();
        let old: Vec<NodeId> = tree.get(id).map(|n| n.children.clone()).unwrap_or_default();
        for c in old {
            tree.remove(c);
        }
        if let Some(n) = tree.get_mut(id) {
            n.children.clear();
        }
        signals.dispose();
        signals.collect(|| {
            if first > 0 {
                push(tree, id, spacer(first as i32 * ROW_H));
            }
            for (k, cells) in visible.iter().enumerate() {
                let disp = first + k;
                let orig = idxs[k];
                let mark = marks.get(k).copied().unwrap_or_default();
                let el = row_el(disp, orig, cells, widths, sel == Some(orig), mark, menu.clone());
                push(tree, id, el);
            }
            if last < n {
                push(tree, id, spacer((n - last) as i32 * ROW_H));
            }
        });
        self.signals = signals;
    }

    fn on_event(&mut self, ctx: &mut EventCtx, ev: &Event) -> bool {
        match ev {
            Event::Pointer(p) => match p.kind {
                // 滚轮：按行滚，并吃掉事件——不消费的话内部滚动容器会再按 48px 滚一次。
                PointerKind::Wheel(delta) => {
                    let mut rem = self.rem.get();
                    let total = -(delta) * WHEEL_ROWS * ROW_H;
                    if total.signum() * rem.signum() < 0 {
                        rem = 0;
                    }
                    let t = total + rem;
                    self.rem.set(t % 120);
                    self.scroll_px(ctx, t / 120);
                    true
                }
                PointerKind::Down if p.button == MouseButton::Left => {
                    let Some(i) = self.row_at(ctx, p.pos.y) else {
                        return false;
                    };
                    ctx.request_focus();
                    if p.click_count >= 2 {
                        (self.activate)(ctx, i);
                        return true;
                    }
                    if self.sel.get() != Some(i) {
                        self.sel.set(Some(i));
                        ctx.mark_layout_dirty();
                    }
                    true
                }
                _ => false,
            },
            Event::Key(k) => self.on_key(ctx, k),
        }
    }
}

impl Body {
    fn on_key(&mut self, ctx: &mut EventCtx, k: &KeyEvent) -> bool {
        if !k.pressed {
            return false;
        }
        let n = self.rows.with(Vec::len);
        if n == 0 {
            return false;
        }
        self.sync_order(n);
        if k.key == Key::Enter {
            // 选中信号存的是原始行号，直接交给调用方。
            if let Some(i) = self.sel.get() {
                (self.activate)(ctx, i);
                return true;
            }
            return false;
        }
        let id = ctx.id();
        let view_rows = (self.metrics(ctx.tree_mut(), id).1 / ROW_H).max(1) as usize;
        // 键盘按「屏幕上看到的方向」走：先换算成显示位置，步进后再映射回原始行号。
        let cur_disp = self.sel.get().and_then(|i| self.display_pos(i));
        let Some(next_disp) = self.step(k.key, cur_disp, n, view_rows) else {
            return false;
        };
        let next = self.order.borrow()[next_disp];
        if self.sel.get() != Some(next) {
            self.sel.set(Some(next));
        }
        self.reveal(ctx, next_disp);
        // 至少要重排一次：选中行换了底色、滚动位置也可能变了。
        ctx.mark_layout_dirty();
        true
    }
}

/// 一行正文：`col[ row(单元格…), 分隔线 ]`，整行定高 `ROW_H`。
///
/// `disp` 是显示位置（定斑马纹），`index` 是原始行号（定选中/菜单/双击的落点）；
/// 排序后两者不同，混用会让右键菜单指到另一条词。
fn row_el(
    disp: usize,
    index: usize,
    cells: &[String],
    widths: Signal<Vec<f32>>,
    selected: bool,
    mark: RowMark,
    menu: RowMenu,
) -> Element {
    // 悬停高亮：库里表格是行内挂 HoverRow；这里用「Enter/Leave 写信号 + bg_when 读信号」，
    // 不自己动画布，颜色仍随主题。
    let hot = signal(false);
    let mut tr = Element::row().width_match().cross(Align::Stretch);
    let base = row_base(&windui::theme::current(), selected, disp % 2 == 1, mark);
    tr = tr.bg_when(move || {
        if hot.get() {
            // 与库里的 `HoverRow` 同款：文字色 6% 叠在**本行底色**之上（不是替换底色），
            // 斑马纹行悬停后因此是"更亮一点"，而不是把条纹抹成平色。
            let th = windui::theme::current();
            over(base, th.palette.text.scale_alpha(HOVER_A))
        } else {
            base
        }
    });
    for (ci, text) in cells.iter().enumerate() {
        tr = tr.child(
            Element::row()
                .weight_when(move || weight_of(widths, ci, 1.0))
                .cross(Align::Center)
                .padding_xy(PAD_X, PAD_Y)
                .child(
                    // 悬停提示与正文同文：框架只在文字真被省略号截断时才弹浮层，
                    // 「词条来源」这类长词库名悬停即可看全，短文本零打扰。
                    Element::label(text.clone())
                        .font_size(FONT)
                        .height(TEXT_H)
                        .max_lines(1)
                        .truncate(Truncate::End)
                        .width_match()
                        .tooltip(text.clone()),
                ),
        );
    }
    tr = tr.widget(Hover::new(hot));
    Element::col()
        .width_match()
        .height(ROW_H)
        .child(tr)
        .child(Element::divider())
        .on_context_menu(move || menu(index))
}

/// 一行在「未悬停」时的底色：选中 → 强调淡底，奇数行 → 斑马纹，偶数行 → 透明；
/// 重码行再往上叠一层薄黄。
///
/// 抽成纯函数只为能被测：颜色对不对，用「色相往哪边偏」断言，比截图稳。
fn row_base(th: &windui::theme::Theme, selected: bool, odd: bool, mark: RowMark) -> Color {
    let p = &th.palette;
    // 标记行不跟斑马纹：斑马纹的两种底一个透明一个偏亮，同一层薄色叠上去深浅不一，
    // 一片重码行看着像"深浅相间"。统一压在 `bg` 上，颜色才齐。
    let mut base = if selected {
        // 选中也先落成不透明底：半透明的底再叠薄色会算成半透明结果。
        over(p.bg, p.accent.scale_alpha(SEL_A))
    } else if mark.tinted() {
        p.bg
    } else if odd {
        p.surface_alt
    } else {
        Color::TRANSPARENT
    };
    if mark.dup_code {
        base = over(base, Color::hex(0xF59E0B).scale_alpha(DUP_A));
    }
    base
}

/// 只负责把悬停进出写成信号（配色交给 `bg_when`，不必自己调画布）。
struct Hover {
    hot: Signal<bool>,
}

impl Hover {
    fn new(hot: Signal<bool>) -> Self {
        Self { hot }
    }
}

impl Widget for Hover {
    fn on_event(&mut self, ctx: &mut EventCtx, ev: &Event) -> bool {
        let Event::Pointer(p) = ev else { return false };
        match p.kind {
            PointerKind::Enter if !self.hot.get() => {
                self.hot.set(true);
                ctx.mark_dirty();
                true
            }
            PointerKind::Leave if self.hot.get() => {
                self.hot.set(false);
                ctx.mark_dirty();
                true
            }
            _ => false,
        }
    }
}

/// 空占位节点：只有高度，不画任何东西，撑出未渲染行的总高。
fn spacer(h: i32) -> Element {
    Element::leaf().width_match().height(h.max(0))
}

fn push(tree: &mut Tree, parent: NodeId, el: Element) {
    let id = el.build(tree);
    tree.add_child(parent, id);
}

/// 最近的滚动祖先。正文 widget 挂在滚动容器**内部**的列上，所以从父节点往上找。
fn scroll_ancestor(tree: &Tree, id: NodeId) -> Option<NodeId> {
    let mut cur = tree.get(id).and_then(|n| n.parent);
    while let Some(p) = cur {
        let node = tree.get(p)?;
        if matches!(node.layout, Layout::Scroll) {
            return Some(p);
        }
        cur = node.parent;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use windui::core::Tree;
    use windui::event::{KeyEvent, MouseButton, PointerEvent, PointerKind};
    use windui::geometry::{Point, Size};
    use windui::text::NullTextEngine;

    /// 造一棵 `600×400` 的树，返回 (树, 根, 选中行信号)。
    fn build(n: usize) -> (Tree, NodeId, Signal<Option<usize>>) {
        let rows: Signal<Vec<Vec<String>>> = signal(
            (0..n)
                .map(|i| vec![format!("code{i}"), format!("词条{i}")])
                .collect(),
        );
        let sel = signal(None);
        let marks: Signal<Vec<RowMark>> = signal(vec![RowMark::default(); n]);
        let el = Element::col().width(600).height(400).child(
            detail_table(
                rows,
                marks,
                sel,
                vec![("编码", 1.0), ("词条", 2.0)],
                |_, _| {},
                |_| Vec::new(),
            )
            .fill(),
        );
        let mut tree = Tree::new();
        let id = el.build(&mut tree);
        tree.root = Some(id);
        let mut te = NullTextEngine;
        tree.layout_root(Size::new(600, 400), &mut te);
        (tree, id, sel)
    }

    fn relayout(tree: &mut Tree) {
        let mut te = NullTextEngine;
        tree.layout_root(Size::new(600, 400), &mut te);
    }

    /// 深度优先找第一个滚动容器。
    fn scroll_of(tree: &Tree, id: NodeId) -> Option<NodeId> {
        let n = tree.get(id)?;
        if matches!(n.layout, Layout::Scroll) {
            return Some(id);
        }
        n.children.iter().find_map(|&c| scroll_of(tree, c))
    }

    #[test]
    fn wheel_scrolls_three_rows_per_notch() {
        let (mut tree, root, _sel) = build(1000);
        let sc = scroll_of(&tree, root).expect("明细表应有滚动容器");
        let mut hover = None;
        let mut cap = None;
        tree.dispatch_pointer(
            PointerEvent::single(PointerKind::Wheel(-120), Point::new(300, 200), MouseButton::Left),
            &mut hover,
            &mut cap,
        );
        relayout(&mut tree);
        assert_eq!(
            tree.get(sc).unwrap().scroll_y,
            WHEEL_ROWS * ROW_H,
            "一格滚轮应滚 {WHEEL_ROWS} 行，而不是框架默认的 48px（约一行）"
        );
        // 反向一格回到顶部：滚轮消费了事件，内部 ScrollWidget 不会再补一次 48px。
        tree.dispatch_pointer(
            PointerEvent::single(PointerKind::Wheel(120), Point::new(300, 200), MouseButton::Left),
            &mut hover,
            &mut cap,
        );
        relayout(&mut tree);
        assert_eq!(tree.get(sc).unwrap().scroll_y, 0);
    }

    #[test]
    fn arrow_and_page_keys_move_selection_and_scroll() {
        let (mut tree, root, sel) = build(1000);
        let sc = scroll_of(&tree, root).expect("明细表应有滚动容器");
        let body = tree.get(sc).unwrap().children[0];

        // 还没有选中行时按 ↓ 落在第一行。
        tree.dispatch_key(KeyEvent::pressed(Key::Down), Some(body));
        assert_eq!(sel.get(), Some(0));
        tree.dispatch_key(KeyEvent::pressed(Key::Down), Some(body));
        assert_eq!(sel.get(), Some(1));
        tree.dispatch_key(KeyEvent::pressed(Key::Up), Some(body));
        assert_eq!(sel.get(), Some(0));

        // 翻页至少走一屏。
        tree.dispatch_key(KeyEvent::pressed(Key::PageDown), Some(body));
        let after_pg = sel.get().unwrap();
        assert!(after_pg >= 5, "PageDown 应走一屏，实际落到 {after_pg}");

        // End 落到末行，并且把视图滚下去（否则选中行在视口外，看不见）。
        tree.dispatch_key(KeyEvent::pressed(Key::End), Some(body));
        assert_eq!(sel.get(), Some(999));
        relayout(&mut tree);
        assert!(tree.get(sc).unwrap().scroll_y > 0, "End 之后视图应跟着滚");

        tree.dispatch_key(KeyEvent::pressed(Key::Home), Some(body));
        assert_eq!(sel.get(), Some(0));
        relayout(&mut tree);
        assert_eq!(tree.get(sc).unwrap().scroll_y, 0, "Home 之后应回到顶部");
    }

    #[test]
    fn sort_cycle_none_asc_desc_none() {
        assert_eq!(next_sort(None, 1), Some(SortKey::asc(1)));
        assert_eq!(next_sort(Some(SortKey::asc(1)), 1), Some(SortKey::desc(1)));
        assert_eq!(next_sort(Some(SortKey::desc(1)), 1), None);
        // 点另一列从升序重新开始，不继承前一列的方向。
        assert_eq!(next_sort(Some(SortKey::desc(1)), 0), Some(SortKey::asc(0)));
    }

    #[test]
    fn sorted_order_compares_numbers_and_keeps_original_when_none() {
        let rows = vec![
            vec!["b".into(), "2048".into()],
            vec!["a".into(), "380".into()],
            vec!["c".into(), "75".into()],
        ];
        assert_eq!(sorted_order(&rows, None), vec![0, 1, 2]);
        // 权重列按数值比，不是 "2048" < "380" 的字典序。
        let asc = sorted_order(&rows, Some(SortKey::asc(1)));
        assert_eq!(asc, vec![2, 1, 0]);
        let desc = sorted_order(&rows, Some(SortKey::desc(1)));
        assert_eq!(desc, vec![0, 1, 2]);
    }

    /// 点表头 → 行按显示顺序重排；键盘/回调拿到的仍是原始行号（编辑不能指错行）。
    #[test]
    fn header_click_sorts_and_keeps_original_row_identity() {
        let rows: Signal<Vec<Vec<String>>> = signal(vec![
            vec!["b".into(), "二".into()],
            vec!["a".into(), "一".into()],
            vec!["c".into(), "三".into()],
        ]);
        let marks = signal(vec![RowMark::default(); 3]);
        let sel = signal(None);
        let activated = Rc::new(RefCell::new(None));
        let got = activated.clone();
        let el = Element::col().width(600).height(400).child(
            detail_table(
                rows,
                marks,
                sel,
                vec![("编码", 1.0), ("词条", 2.0)],
                move |_, row| *got.borrow_mut() = Some(row),
                |_| Vec::new(),
            )
            .fill(),
        );
        let mut tree = Tree::new();
        let root = el.build(&mut tree);
        tree.root = Some(root);
        relayout(&mut tree);

        // root(外层 col) → 表容器 col → [表头, 分隔线, 滚动容器]；表头首格即「编码」列。
        let table = tree.get(root).unwrap().children[0];
        let header = tree.get(table).unwrap().children[0];
        let cell = tree.get(header).unwrap().children[0];
        let b = tree.abs_bounds(cell);
        let mut hover = None;
        let mut cap = None;
        let at = Point::new(b.x + b.w / 2, b.y + b.h / 2);
        tree.dispatch_pointer(
            PointerEvent::single(PointerKind::Down, at, MouseButton::Left),
            &mut hover,
            &mut cap,
        );
        tree.dispatch_pointer(
            PointerEvent::single(PointerKind::Up, at, MouseButton::Left),
            &mut hover,
            &mut cap,
        );
        relayout(&mut tree);

        let sc = scroll_of(&tree, root).unwrap();
        let body = tree.get(sc).unwrap().children[0];
        // 升序后第一行是原第 1 行（编码 a），而不是原第 0 行。
        tree.dispatch_key(KeyEvent::pressed(Key::Down), Some(body));
        assert_eq!(sel.get(), Some(1));
        tree.dispatch_key(KeyEvent::pressed(Key::Enter), Some(body));
        assert_eq!(*activated.borrow(), Some(1), "回调必须拿原始行号");
    }

    #[test]
    fn split_pair_keeps_sum_and_clamps_min_width() {
        let (l, r) = split_pair(200, 400, 1.0, 2.0, 60, 48).unwrap();
        assert!((l + r - 3.0).abs() < 1e-6, "两列权重之和不变");
        assert!(l > 1.0 && r < 2.0, "向右拖：左列变宽、右列变窄");
        // 往左拖到极限也不会把左列压没。
        let (l2, r2) = split_pair(200, 400, 1.0, 2.0, -1000, 48).unwrap();
        assert!(l2 > 0.0 && r2 > 0.0);
        assert!((l2 / 3.0 * 600.0).round() as i32 >= 48, "左列至少留 48px");
    }

    /// 拖表头分界手柄 → 相邻两列一起变宽/变窄，和不变。
    #[test]
    fn drag_header_handle_resizes_adjacent_columns() {
        let (mut tree, root, _sel) = build(50);
        let table = tree.get(root).unwrap().children[0];
        let header = tree.get(table).unwrap().children[0];
        // 表头子节点：cell0, handle0, cell1, handle1, …
        let c0 = tree.get(header).unwrap().children[0];
        let handle = tree.get(header).unwrap().children[1];
        let c1 = tree.get(header).unwrap().children[2];
        let before = (tree.abs_bounds(c0).w, tree.abs_bounds(c1).w);

        let b = tree.abs_bounds(handle);
        let x = b.x + b.w / 2;
        let y = b.y + b.h / 2;
        // 手柄必须正好落在两列的分界线上（零宽，边界 = 左格右边 = 右格左边）。
        let bl = tree.abs_bounds(c0);
        assert_eq!(x, bl.x + bl.w, "手柄应落在第 0/1 列的分界线上");
        let mut hover = None;
        let mut cap = None;
        tree.dispatch_pointer(
            PointerEvent::single(PointerKind::Down, Point::new(x, y), MouseButton::Left),
            &mut hover,
            &mut cap,
        );
        tree.dispatch_pointer(
            PointerEvent::single(PointerKind::Move, Point::new(x + 60, y), MouseButton::Left),
            &mut hover,
            &mut cap,
        );
        relayout(&mut tree);
        tree.dispatch_pointer(
            PointerEvent::single(PointerKind::Up, Point::new(x + 60, y), MouseButton::Left),
            &mut hover,
            &mut cap,
        );
        relayout(&mut tree);

        let after0 = tree.abs_bounds(c0).w;
        let after1 = tree.abs_bounds(c1).w;
        assert!(
            after0 > before.0 + 20,
            "向右拖应加宽左列：{before:?} → ({after0}, {after1})"
        );
        assert!(
            (after0 + after1 - (before.0 + before.1)).abs() <= 2,
            "两列之和应不变：{before:?} → ({after0}, {after1})"
        );
    }

    #[test]
    fn row_height_matches_text_box_and_padding() {
        // 文本盒 + 上下内边距 + 分隔线：三者不严丝合缝，分隔线就会飘在行底之上。
        assert_eq!(ROW_H, TEXT_H + PAD_Y * 2 + 1);
    }

    #[test]
    fn dup_rows_tint_yellow_and_ignore_zebra() {
        let th = windui::theme::current();
        let plain = row_base(&th, false, false, RowMark::default());
        assert_eq!(plain.a, 0, "普通偶数行不该有底色（跟斑马纹一样透）");

        let dup = row_base(&th, false, false, RowMark { dup_code: true });
        // 淡黄 = 黄族：绿高于蓝（暗色下 (75,58,34) 这种）。别断言绝对 RGB，两个主题差得远。
        assert!(dup.g > dup.b, "重码应是暖黄（绿 > 蓝）：{dup:?}");

        // 标记行都得是不透明色，且不跟斑马纹深浅（奇偶同色）。
        let dup_odd = row_base(&th, false, true, RowMark { dup_code: true });
        assert_eq!(dup.a, 255);
        assert_eq!(dup, dup_odd, "奇偶行的标记色必须一致");

        // 注释行不再染色：RowMark 里已经没有 commented 这一位，普通行照旧是斑马纹。
        let odd_plain = row_base(&th, false, true, RowMark::default());
        assert_ne!(odd_plain, plain, "奇数行仍要有斑马纹");
    }
}
