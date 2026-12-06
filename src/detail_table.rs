//! 右侧明细表：自绘表头 + 虚拟滚动正文。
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
use std::cell::Cell;
use std::rc::Rc;

use windui::core::{EventCtx, Layout, NodeId, Tree, Widget};
use windui::geometry::Insets;
use windui::event::{Event, Key, KeyEvent, MouseButton, PointerKind};
use windui::prelude::*;
use windui::signal::{Signal, SignalScope};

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
pub fn detail_table(
    rows: Signal<Vec<Vec<String>>>,
    marks: Signal<Vec<RowMark>>,
    sel: Signal<Option<usize>>,
    columns: Vec<(&'static str, f32)>,
    activate: impl Fn(&mut EventCtx, usize) + 'static,
    menu: impl Fn(usize) -> Vec<MenuItem> + 'static,
) -> Element {
    let titles: Vec<&'static str> = columns.iter().map(|(t, _)| *t).collect();
    let widths: Vec<f32> = columns.iter().map(|(_, w)| *w).collect();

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
    for (i, title) in titles.iter().enumerate() {
        header = header.child(
            Element::stack()
                .weight(widths[i])
                .padding_xy(PAD_X, HDR_PAD_Y)
                .child(
                    Element::label(*title)
                        .font_size(11.5)
                        .font_weight(600)
                        .fg_role(Role::TextMuted)
                        .max_lines(1)
                        .truncate(Truncate::End)
                        .width_match()
                        .height(18),
                ),
        );
    }

    let body = Element::col()
        .width_match()
        .widget(Body::new(
            rows,
            marks,
            Rc::new(widths),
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

/// 虚拟滚动正文：按滚动量重建可见行，并接管滚轮 / 键盘。
/// 上次构建的「区间 + 数据版本 + 标记版本 + 选中行」，全同才跳过重建。
type RebuildKey = (usize, usize, u64, u64, i64);

struct Body {
    rows: Signal<Vec<Vec<String>>>,
    /// 与 `rows` 逐行对齐的底色标记。
    marks: Signal<Vec<RowMark>>,
    widths: Rc<Vec<f32>>,
    sel: Signal<Option<usize>>,
    activate: OnActivate,
    menu: RowMenu,
    /// 上次构建的 `(首行, 末行, 数据版本, 标记版本, 选中行)`；五项全同才跳过重建。
    ///
    /// 数据版本必须一起比：只比区间的话，原地换一份同长度数据刷不出来。
    /// 标记版本单独比：只翻「显示注释词条」这类会改变底色但行数不变的场景。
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
        widths: Rc<Vec<f32>>,
        sel: Signal<Option<usize>>,
        activate: OnActivate,
        menu: RowMenu,
    ) -> Self {
        Self {
            rows,
            marks,
            widths,
            sel,
            activate,
            menu,
            last: Cell::new(None),
            signals: SignalScope::new(),
            rem: Cell::new(0),
        }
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

    /// 滚到「让第 `i` 行完整可见」的最小位移。
    fn reveal(&self, ctx: &mut EventCtx, i: usize) {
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
        let top = i as i32 * ROW_H;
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
        let tree = ctx.tree_mut();
        let top = tree.abs_bounds(id).y;
        let scroll_y = scroll_ancestor(tree, id)
            .and_then(|sc| tree.get(sc).map(|n| n.scroll_y))
            .unwrap_or(0);
        if y < top {
            return None;
        }
        let i = ((y - top + scroll_y) / ROW_H) as usize;
        (i < n).then_some(i)
    }

    /// 单个按键 → 新选中行。不认识的键返回 `None`（不消费）。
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
        let n = self.rows.with(Vec::len);
        // 数据换了一份（搜索/筛选/换词库）：选中行作废，免得停在越界或不相干的行上。
        if self.sel.get().is_some_and(|i| i >= n) {
            self.sel.set(None);
        }
        let sel = self.sel.get();
        let id = ctx.id();
        let (scroll_y, view_h) = self.metrics(ctx.tree_mut(), id);
        let (first, mut last) = self.window(scroll_y, view_h, n);
        let key = (first, last, ver, mver, sel.map_or(-1, |i| i as i64));
        if self.last.get() == Some(key) {
            return;
        }
        self.last.set(Some(key));

        // 只克隆可见的那几十行：借用在建行之前放掉，构建闭包写信号会撞双借用。
        let visible: Vec<Vec<String>> = self
            .rows
            .with(|v| v[first.min(v.len())..last.min(v.len())].to_vec());
        // 标记同区间切一份；两边理论上同长，短了就按默认（无色）补，不让它 panic。
        let marks: Vec<RowMark> = self.marks.with(|v| {
            let lo = first.min(v.len());
            let hi = last.min(v.len());
            let mut out = v[lo..hi].to_vec();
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
                let i = first + k;
                let mark = marks.get(k).copied().unwrap_or_default();
                let el = row_el(i, cells, &widths, sel == Some(i), mark, menu.clone());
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
        if k.key == Key::Enter {
            if let Some(i) = self.sel.get() {
                (self.activate)(ctx, i);
                return true;
            }
            return false;
        }
        let id = ctx.id();
        let view_rows = (self.metrics(ctx.tree_mut(), id).1 / ROW_H).max(1) as usize;
        let Some(next) = self.step(k.key, self.sel.get(), n, view_rows) else {
            return false;
        };
        if self.sel.get() != Some(next) {
            self.sel.set(Some(next));
        }
        self.reveal(ctx, next);
        // 至少要重排一次：选中行换了底色、滚动位置也可能变了。
        ctx.mark_layout_dirty();
        true
    }
}

/// 一行正文：`col[ row(单元格…), 分隔线 ]`，整行定高 `ROW_H`。
fn row_el(
    index: usize,
    cells: &[String],
    widths: &[f32],
    selected: bool,
    mark: RowMark,
    menu: RowMenu,
) -> Element {
    // 悬停高亮：库里表格是行内挂 HoverRow；这里用「Enter/Leave 写信号 + bg_when 读信号」，
    // 不自己动画布，颜色仍随主题。
    let hot = signal(false);
    let mut tr = Element::row().width_match().cross(Align::Stretch);
    let base = row_base(&windui::theme::current(), selected, index % 2 == 1, mark);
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
                .weight(widths.get(ci).copied().unwrap_or(1.0))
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
