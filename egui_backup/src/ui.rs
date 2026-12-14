//! egui 界面层。业务逻辑全部在 `crate` 根模块，这里只负责把状态画出来并把点击翻译成调用。
//! 布局不追求和 windui 版逐像素一致：深色配色、双栏路径、词库列表 + 词条表格、各种确认窗都保留。

use super::*;
use eframe::egui;
use egui::{Color32, Context, Ui as EgUi};

/// 确认窗里要执行的动作（捕获好数据，点确认时再fn一次）。
type ConfirmAction = Box<dyn FnOnce(&mut AppState)>;

struct Confirm {
    title: String,
    head: String,
    lines: Vec<String>,
    ok: String,
    danger: bool,
    action: ConfirmAction,
}

/// 加词窗的局部输入状态。
struct AddDlg {
    dict: usize,
    code: String,
    text: String,
    weight: String,
    sort: usize,
    hits: Vec<CodeHit>,
    hit_sel: Option<usize>,
    /// 命中结果表自己的滚动 offset / 视口高度（鼠标滚轮与键盘翻页共用）。
    hit_scroll: f32,
    hit_view_h: f32,
    init: Option<AddInit>,
}

impl AddDlg {
    fn new(init: AddInit) -> Self {
        Self {
            dict: init.def,
            code: String::new(),
            text: String::new(),
            weight: String::new(),
            sort: 0,
            hits: Vec::new(),
            hit_sel: None,
            hit_scroll: 0.0,
            hit_view_h: 170.0,
            init: Some(init),
        }
    }
}

/// 编辑词条窗。
struct EditDlg {
    t: TargetInfo,
    code: String,
    text: String,
    weight: String,
}

/// 复制到 / 移动到窗。
struct PlaceDlg {
    t: TargetInfo,
    moving: bool,
    dict: usize,
    sort: usize,
}

struct AppState {
    st: Rc<Store>,
    ui: Ui,
    dark: bool,
    edit_only: bool,
    /// 主程序加词独立窗口：是否已居中。
    add_win_centered: bool,
    /// 加词窗口内容实际尺寸（由表格列宽 + 各行高度算出，用来定窗口大小）。
    add_size_hint: Option<egui::Vec2>,
    /// egui 自己的窗口开关。
    show_help: bool,
    show_add: bool,
    edit_dlg: Option<EditDlg>,
    place_dlg: Option<PlaceDlg>,
    confirm: Option<Confirm>,
    add: Option<AddDlg>,
    focus_search: bool,
    /// 每 150ms 的轮询时间戳。
    last_tick: Instant,
    ticks: Cell<u32>,
    last_query_ver: u64,
    /// 表格滚动位置（自己算可见行，避免几万行每帧全画）。
    table_scroll: f32,
    /// 左侧词库列表滚动位置（同样每帧强制注入 ScrollArea）。
    left_scroll: f32,
    /// 表格视口高度，键盘翻页用。
    table_view_h: f32,
    /// 加词窗命中表屏幕区域（鼠标滚轮只在这块区域生效）。
    add_table_rect: Option<egui::Rect>,
    /// 左侧词库栏宽度（自绘分隔线拖动）。
    side_width: f32,
    /// 轻量 toast（kind: 0 普通 1 成功 2 失败）。
    toasts: Vec<(u8, String, Instant)>,
    ctx: Ctx,
}

impl AppState {
    fn new(st: Rc<Store>, ui: Ui, dark: bool, edit_only: bool) -> Self {
        Self {
            st,
            ui,
            dark,
            edit_only,
            add_win_centered: false,
            add_size_hint: None,
            show_help: false,
            show_add: false,
            edit_dlg: None,
            place_dlg: None,
            confirm: None,
            add: None,
            focus_search: false,
            last_tick: Instant::now(),
            ticks: Cell::new(0),
            last_query_ver: 0,
            table_scroll: 0.0,
            left_scroll: 0.0,
            table_view_h: 480.0,
            add_table_rect: None,
            side_width: 260.0,
            toasts: Vec::new(),
            ctx: Ctx::default(),
        }
    }

    fn pump(&mut self) {
        for (kind, msg) in self.ctx.take_toasts() {
            self.toasts.push((kind, msg, Instant::now()));
        }
    }

    fn open_add(&mut self) {
        match add_init(&self.st) {
            Some(init) => {
                self.add = Some(AddDlg::new(init));
                self.show_add = true;
                self.add_win_centered = false;
            }
            None => self.fail(String::from("方案里没有可写入的词库")),
        }
    }

    fn open_confirm(
        &mut self,
        title: &str,
        head: String,
        lines: Vec<String>,
        ok: &str,
        danger: bool,
        action: ConfirmAction,
    ) {
        self.confirm = Some(Confirm {
            title: title.to_string(),
            head,
            lines,
            ok: ok.to_string(),
            danger,
            action,
        });
    }

    fn fail(&mut self, e: String) {
        fail(&mut self.ctx, &self.ui, e);
        self.pump();
    }

    fn finish(&mut self, msg: String, dicts: &[u32], keep: Option<usize>) {
        done(&mut self.ctx, &self.st, &self.ui, msg, dicts, keep);
        self.pump();
    }

    fn apply_theme(&self, ctx: &Context) {
        let mut visuals = if self.dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.panel_fill = if self.dark {
            Color32::from_rgb(30, 30, 30)
        } else {
            Color32::from_rgb(245, 245, 245)
        };
        visuals.window_fill = visuals.panel_fill;
        visuals.widgets.inactive.bg_fill = if self.dark {
            Color32::from_rgb(45, 45, 48)
        } else {
            Color32::from_rgb(225, 225, 228)
        };
        if self.dark {
            // egui 默认正文是灰 140，界面看着发灰；整体提亮但保留层级。
            visuals.widgets.noninteractive.fg_stroke.color = Color32::from_gray(225);
            visuals.widgets.inactive.fg_stroke.color = Color32::from_gray(232);
            visuals.widgets.open.fg_stroke.color = Color32::from_gray(238);
            visuals.widgets.hovered.fg_stroke.color = Color32::from_gray(245);
            visuals.widgets.active.fg_stroke.color = Color32::WHITE;
        }
        ctx.set_visuals(visuals);
        ctx.all_styles_mut(|s| {
            let f = |size| egui::FontId::proportional(size);
            s.text_styles.insert(egui::TextStyle::Body, f(14.0));
            s.text_styles.insert(egui::TextStyle::Button, f(13.5));
            s.text_styles.insert(egui::TextStyle::Heading, f(17.0));
            s.text_styles.insert(egui::TextStyle::Small, f(12.0));
            s.text_styles.insert(egui::TextStyle::Monospace, f(13.0));
            s.visuals.popup_shadow = egui::Shadow::NONE;
            s.visuals.window_shadow = egui::Shadow::NONE;
        });
    }

    /// 定时轮询：搜索变化 → 过滤；重启进程状态；服务在线状态。
    fn poll(&mut self) {
        if self.last_tick.elapsed() < Duration::from_millis(150) {
            return;
        }
        self.last_tick = Instant::now();
        let v = self.ui.query.version();
        if v != self.last_query_ver {
            self.last_query_ver = v;
            apply_filter(&self.st, &self.ui);
        }
        poll_restart(&mut self.ctx, &self.st, &self.ui);
        poll_service_status(&self.st, &self.ui, &self.ticks);
        self.pump();
    }

    // ---------------- 主窗口 ----------------

    fn top_bar(&mut self, ui: &mut EgUi) {
        let st = self.st.clone();
        let state = self.ui.clone();
        let mut dark = self.dark;
        let mut want_help = false;
        let mut reload = false;
        let mut browse = false;
        // 顶栏空白处拖动：必须在按钮之前注册，使其位于交互栈底层，
        // 否则覆盖整个顶栏的 drag 区会拦住下面的下拉框和按钮（点不了）。
        // 0.28 的 ui.interact_bg 天然在底层，0.38 移除后要手动保证注册顺序。
        let top_drag = ui.interact(
            ui.max_rect(),
            ui.scope_id().with("top_bar_drag"),
            egui::Sense::drag(),
        );
        if top_drag.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        ui.horizontal_centered(|ui| {
            ui.menu_button("☰", |ui| {
                let label = if dark { "浅色" } else { "深色" };
                if ui.button(label).clicked() {
                    dark = !dark;
                    ui.close();
                }
                if ui.button("帮助").clicked() {
                    want_help = true;
                    ui.close();
                }
            });
            let (title_rect, title_drag) =
                ui.allocate_exact_size(egui::vec2(128.0, 20.0), egui::Sense::drag());
            ui.painter().text(
                title_rect.left_center() + egui::vec2(1.0, 0.0),
                egui::Align2::LEFT_CENTER,
                "WindInput词库管理",
                egui::FontId::proportional(13.0),
                ui.visuals().text_color(),
            );
            if title_drag.drag_started() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            ui.separator();

            let dir = state.schema_dir.get();
            egui::ComboBox::from_id_salt("schema_dir")
                .selected_text(if dir.is_empty() {
                    "选择文件夹".to_string()
                } else {
                    dir.clone()
                })
                .width(300.0)
                .show_ui(ui, |ui| {
                    for opt in state.dir_opts.get() {
                        if ui.selectable_label(opt == dir, opt.as_str()).clicked() {
                            apply_folder(None, &st, &state, &opt);
                        }
                    }
                });

            let file = state.schema_file.get();
            egui::ComboBox::from_id_salt("schema_file")
                .selected_text(if file.is_empty() {
                    "选择方案".to_string()
                } else {
                    file.clone()
                })
                .width(180.0)
                .show_ui(ui, |ui| {
                    for opt in state.schema_opts.get() {
                        if ui.selectable_label(opt == file, opt.as_str()).clicked() {
                            apply_schema_file(&mut Ctx::default(), &st, &state, &opt);
                        }
                    }
                });

            if ui.button("浏览…").clicked() {
                browse = true;
            }
            if ui.button("重新加载").clicked() {
                reload = true;
            }
            ui.separator();
            let dot = if state.svc_alive.get() {
                Color32::from_rgb(60, 190, 110)
            } else {
                Color32::from_rgb(190, 80, 80)
            };
            let resp = ui.add(egui::Button::new("  重启服务"));
            let btn_rect = resp.rect;
            ui.painter()
                .circle_filled(btn_rect.left_center() + egui::vec2(8.0, 0.0), 3.5, dot);
            if resp.clicked() {
                restart_service_click(&mut Ctx::default(), &st, &state);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let win_btn = |ui: &mut EgUi, label: &str| {
                    ui.add(
                        egui::Button::new(egui::RichText::new(label).size(13.0))
                            .small()
                            .min_size(egui::vec2(24.0, 20.0)),
                    )
                };
                if win_btn(ui, "×").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if win_btn(ui, "□").clicked() {
                    let max = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
                }
                if win_btn(ui, "−").clicked() {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            });
        });
        self.dark = dark;
        if want_help {
            self.show_help = true;
        }
        if reload {
            let p = schema_full_path(&self.ui);
            apply_schema_file(&mut self.ctx, &self.st, &self.ui, &p);
            self.pump();
        }
        if browse {
            if let Some(p) = rfd::FileDialog::new()
                .add_filter("方案文件", &["toml"])
                .pick_file()
            {
                let s = p.display().to_string();
                apply_schema_file(&mut self.ctx, &self.st, &self.ui, &s);
                self.pump();
            }
        }
    }

    fn side_panel(&mut self, ui: &mut EgUi) {
        let st = self.st.clone();
        let state = self.ui.clone();
        let mut err: Option<String> = None;

        let rows = state.dicts.get();
        let sel = state.sel.get();
        let left_off = self.left_scroll;
        let side_out = egui::ScrollArea::vertical()
            .vertical_scroll_offset(left_off)
            .show(ui, |ui| {
                let visuals = ui.visuals().clone();
                const ROW_H: f32 = 42.0;
                for r in rows {
                    if r.header {
                        ui.add_space(2.0);
                        ui.label(egui::RichText::new(&r.name).weak().size(13.0));
                        ui.add_space(2.0);
                        continue;
                    }
                    let name = if r.name.is_empty() {
                        r.file_name.clone()
                    } else {
                        r.name.clone()
                    };
                    let desc = if r.description.trim().is_empty() {
                        r.file_name.clone()
                    } else {
                        r.description.clone()
                    };
                    // 列表右侧只显示未注释词条数；启用/总数放在悬停提示最后一行。
                    let count_text = match r.count {
                        None => String::from("—"),
                        Some(n) => crate::fmt_count(n),
                    };
                    let mut tip = r.tooltip.clone();
                    if !tip.is_empty() && r.key != ALL_KEY && r.key != ALL_COM_KEY {
                        if let Some(n) = r.count {
                            let cache = st.cache.borrow();
                            let total = cache.get(&r.key).map_or(0, |c| c.entries.len());
                            tip.push_str(&format!(
                                "\n启用词条/总词条：{}/{}",
                                crate::fmt_count(n),
                                crate::fmt_count(total)
                            ));
                        }
                    }
                    // 状态点放在词库名前面：绿 = 启用，灰 = 未启用；「全部注释词条」是黄点。
                    let dot = if r.key == ALL_COM_KEY {
                        Color32::from_rgb(220, 170, 60)
                    } else if r.enabled {
                        Color32::from_rgb(60, 190, 110)
                    } else {
                        Color32::from_gray(110)
                    };

                    let is_sel = r.key == sel;
                    let (row_rect, resp) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), ROW_H),
                        egui::Sense::click(),
                    );
                    let p = ui.painter();
                    if is_sel {
                        p.rect_filled(
                            row_rect,
                            egui::CornerRadius::same(4),
                            visuals.selection.bg_fill,
                        );
                    } else if resp.hovered() {
                        p.rect_filled(
                            row_rect,
                            egui::CornerRadius::same(4),
                            visuals.widgets.hovered.bg_fill,
                        );
                    }
                    let first_y = row_rect.top() + 13.0;
                    let second_y = row_rect.top() + 30.0;
                    p.circle_filled(egui::pos2(row_rect.left() + 11.0, first_y), 3.5, dot);
                    let text_color = if is_sel {
                        visuals.widgets.active.text_color()
                    } else {
                        visuals.text_color()
                    };
                    let weak_color = if is_sel {
                        visuals.widgets.active.text_color()
                    } else {
                        visuals.weak_text_color()
                    };
                    p.with_clip_rect(egui::Rect::from_min_max(
                        egui::pos2(row_rect.left() + 22.0, row_rect.top()),
                        egui::pos2(row_rect.right() - 40.0, row_rect.bottom()),
                    ))
                    .text(
                        egui::pos2(row_rect.left() + 22.0, first_y),
                        egui::Align2::LEFT_CENTER,
                        &name,
                        egui::FontId::proportional(15.0),
                        text_color,
                    );
                    if !r.badge.is_empty() {
                        p.text(
                            egui::pos2(row_rect.right() - 7.0, first_y),
                            egui::Align2::RIGHT_CENTER,
                            &r.badge,
                            egui::FontId::proportional(12.0),
                            weak_color,
                        );
                    }
                    p.with_clip_rect(egui::Rect::from_min_max(
                        egui::pos2(row_rect.left() + 22.0, row_rect.top()),
                        egui::pos2(row_rect.right() - 58.0, row_rect.bottom()),
                    ))
                    .text(
                        egui::pos2(row_rect.left() + 22.0, second_y),
                        egui::Align2::LEFT_CENTER,
                        &desc,
                        egui::FontId::proportional(13.0),
                        weak_color,
                    );
                    p.text(
                        egui::pos2(row_rect.right() - 7.0, second_y),
                        egui::Align2::RIGHT_CENTER,
                        &count_text,
                        egui::FontId::proportional(13.0),
                        weak_color,
                    );

                    if resp.clicked() {
                        if r.key == ALL_KEY {
                            let _ = select_merged(&st, &state, false);
                        } else if r.key == ALL_COM_KEY {
                            let _ = select_merged(&st, &state, true);
                        } else if let Err(e) = select(&st, &state, &r.key) {
                            err = Some(e);
                        }
                    }
                    resp.on_hover_text(tip);
                }
            });
        self.left_scroll = side_out.state.clamped_offset().y;

        if let Some(e) = err {
            self.fail(e);
        }
    }

    /// 搜索框：照 WindInput_Dict / WindInput_Symbol 的做法——胶囊底 + 手绘放大镜 +
    /// 有内容时的清除键，文字本体用 `frame(false)` 的 `TextEdit`。
    fn search_box(&mut self, ui: &mut EgUi, rect: egui::Rect) {
        let id = egui::Id::unique("schema_search_edit");
        let focused = ui.memory(|m| m.has_focus(id));
        let visuals = ui.visuals().clone();
        let fill = visuals.extreme_bg_color;
        let border = if focused {
            visuals.selection.bg_fill
        } else {
            visuals.widgets.inactive.bg_stroke.color
        };
        let muted = visuals.weak_text_color();

        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(10), fill);
        ui.painter().rect_stroke(
            rect,
            egui::CornerRadius::same(10),
            egui::Stroke::new(1.0_f32, border),
            egui::StrokeKind::Middle,
        );
        let mag = egui::pos2(rect.left() + 12.0, rect.center().y);
        ui.painter()
            .circle_stroke(mag, 4.0, egui::Stroke::new(1.2_f32, muted));
        ui.painter().line_segment(
            [
                egui::pos2(mag.x + 3.0, mag.y + 3.0),
                egui::pos2(mag.x + 6.5, mag.y + 6.5),
            ],
            egui::Stroke::new(1.2_f32, muted),
        );

        let mut q = self.ui.query.get();
        let has_clear = !q.is_empty();
        let right = rect.right() - if has_clear { 22.0 } else { 8.0 };
        let edit_rect = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 24.0, rect.top() + 1.0),
            egui::pos2(right.max(rect.left() + 30.0), rect.bottom() - 1.0),
        );
        let need_focus = self.focus_search;
        let mut changed = false;
        let mut requested = false;
        ui.scope_builder(egui::UiBuilder::new().max_rect(edit_rect), |ui| {
            let resp = ui.add_sized(
                edit_rect.size(),
                egui::TextEdit::singleline(&mut q)
                    .id(id)
                    .frame(egui::Frame::NONE)
                    .margin(egui::Margin::ZERO)
                    .font(egui::FontId::proportional(14.0))
                    .align(egui::Align2::LEFT_CENTER),
            );
            changed = resp.changed();
            if need_focus {
                resp.request_focus();
                requested = true;
            }
        });
        // 输入框提示文字自己画成垂直居中，不依赖 TextEdit 的 hint_text 位置。
        if q.is_empty() {
            ui.painter().text(
                egui::pos2(edit_rect.left(), edit_rect.center().y),
                egui::Align2::LEFT_CENTER,
                "搜索编码或词条",
                egui::FontId::proportional(14.0),
                muted,
            );
        }
        if changed {
            self.ui.query.set(q);
            apply_filter(&self.st, &self.ui);
        }
        if requested {
            self.focus_search = false;
        }

        if has_clear {
            let cr = egui::Rect::from_center_size(
                egui::pos2(rect.right() - 12.0, rect.center().y),
                egui::vec2(14.0, 14.0),
            );
            let cresp = ui.interact(
                cr,
                egui::Id::unique("schema_search_clear"),
                egui::Sense::click(),
            );
            if cresp.hovered() {
                ui.painter()
                    .circle_filled(cr.center(), 7.0, Color32::from_white_alpha(18));
            }
            let color = if cresp.hovered() {
                visuals.text_color()
            } else {
                muted
            };
            let stroke = egui::Stroke::new(1.2_f32, color);
            let k = 3.0;
            ui.painter().line_segment(
                [
                    egui::pos2(cr.center().x - k, cr.center().y - k),
                    egui::pos2(cr.center().x + k, cr.center().y + k),
                ],
                stroke,
            );
            ui.painter().line_segment(
                [
                    egui::pos2(cr.center().x + k, cr.center().y - k),
                    egui::pos2(cr.center().x - k, cr.center().y + k),
                ],
                stroke,
            );
            if cresp.clicked() {
                self.ui.query.set(String::new());
                apply_filter(&self.st, &self.ui);
            }
        }
    }

    fn detail_panel(&mut self, ui: &mut EgUi) {
        let state = self.ui.clone();
        let st = self.st.clone();

        ui.horizontal(|ui| {
            ui.heading(state.d_title.get());
            let badge = state.d_badge.get();
            if !badge.is_empty() {
                ui.label(egui::RichText::new(badge).small().weak());
            }
            let summary = state.summary.get();
            if !summary.is_empty() {
                ui.add(egui::Label::new(egui::RichText::new(summary).small().weak()).truncate());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(state.d_counts.get());
            });
        });
        let desc = state.d_desc.get();
        if !desc.is_empty() {
            ui.label(egui::RichText::new(desc).small().weak());
        }
        ui.separator();

        let mut want_add = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let (search_rect, _) =
                ui.allocate_exact_size(egui::vec2(220.0, 28.0), egui::Sense::hover());
            self.search_box(ui, search_rect);

            // 搜索框和模式按钮之间留一段明显间距。
            ui.add_space(12.0);

            let exact = state.mode.get() == 1;
            let mode_label = if exact { "精确" } else { "模糊" };
            let next_mode = if exact { 0 } else { 1 };
            let mode_resp = ui.selectable_label(true, mode_label);
            if mode_resp.clicked() {
                state.mode.set(next_mode);
                apply_filter(&st, &state);
            }
            mode_resp.on_hover_text(format!("点击切换为{}", if exact { "模糊" } else { "精确" }));

            let mut dup_code = state.dup_code.get();
            if ui.checkbox(&mut dup_code, "重码编码").clicked() {
                state.dup_code.set(dup_code);
                apply_filter(&st, &state);
            }
            let mut dup_text = state.dup_text.get();
            if ui.checkbox(&mut dup_text, "重码词条").clicked() {
                state.dup_text.set(dup_text);
                apply_filter(&st, &state);
            }
            let mut show_commented = state.show_commented.get();
            if ui.checkbox(&mut show_commented, "注释词条").clicked() {
                state.show_commented.set(show_commented);
                apply_filter(&st, &state);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let add_btn = egui::Button::new(egui::RichText::new("＋ 加词").size(14.0))
                    .min_size(egui::vec2(78.0, 28.0));
                if ui.add(add_btn).clicked() {
                    want_add = true;
                }
            });
        });
        if want_add {
            self.open_add();
        }
        ui.separator();
        self.table(ui);
    }

    /// 自己算可见区间的虚拟表格：几万行也只画视口里那几十行。
    /// 列用真正的表头 + 等宽网格线，不再靠文字之间塞 separator 充数列。
    fn table(&mut self, ui: &mut EgUi) {
        const HEADERS: [&str; 6] = ["编码", "词条", "权重", "词库分档", "词条来源", "库内分类"];
        const WEIGHTS: [f32; 6] = [0.60, 1.80, 0.40, 0.66, 1.02, 0.60];
        let rows = self.ui.rows.get();
        let marks = self.ui.marks.get();
        let sel = self.ui.row_sel.get();
        let row_h = 26.0_f32;
        let head_h = 22.0_f32;

        let total_w = (ui.available_width() - 12.0).max(400.0);
        let weight_sum: f32 = WEIGHTS.iter().sum();
        let widths: Vec<f32> = WEIGHTS.iter().map(|w| total_w * w / weight_sum).collect();
        let grid = ui.visuals().widgets.noninteractive.bg_stroke.color;
        // 表头必须是不透明实底：下面 ScrollArea 里的行会后画，不能透出表头。
        let head_bg = ui.visuals().panel_fill;
        let mut x0 = ui.cursor().min.x;

        // 表头：固定一行，不跟着滚动。
        let (head_rect, _) =
            ui.allocate_exact_size(egui::vec2(total_w, head_h), egui::Sense::hover());
        ui.painter().rect_filled(head_rect, 0.0, head_bg);
        let mut x = x0;
        for (j, label) in HEADERS.iter().enumerate() {
            let cell = egui::Rect::from_min_size(
                egui::pos2(x, head_rect.top()),
                egui::vec2(widths[j], head_h),
            );
            ui.painter().text(
                cell.left_center() + egui::vec2(5.0, 0.0),
                egui::Align2::LEFT_CENTER,
                *label,
                egui::FontId::proportional(12.0),
                ui.visuals().strong_text_color(),
            );
            x += widths[j];
            if j + 1 < HEADERS.len() {
                ui.painter()
                    .vline(x, head_rect.y_range(), egui::Stroke::new(1.0_f32, grid));
            }
        }
        ui.painter().hline(
            head_rect.x_range(),
            head_rect.bottom(),
            egui::Stroke::new(1.0_f32, grid),
        );
        x0 = head_rect.left();

        let scroll = egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .vertical_scroll_offset(self.table_scroll);
        let out = scroll.show(ui, |ui| {
            // 自绘单元格会用 with_clip_rect 覆盖 ScrollArea 的视口裁剪；
            // 这里必须取交集，否则滚动上去的行会画进固定表头，和列名重叠。
            let mut scroll_clip = ui.clip_rect();
            // ScrollArea 默认还有 2px clip_rect_margin，收紧到表头下沿，彻底不越界。
            scroll_clip.min.y = scroll_clip.min.y.max(head_rect.bottom());
            let visible = scroll_clip.height();
            self.table_view_h = visible;
            let start = (self.table_scroll / row_h).floor().max(0.0) as usize;
            let end = (((self.table_scroll + visible) / row_h).ceil() as usize + 2).min(rows.len());
            let start = start.min(rows.len());

            ui.add_space(start as f32 * row_h);
            for (i, row) in rows.iter().enumerate().take(end).skip(start) {
                let is_sel = sel == Some(i);
                let bg = if is_sel {
                    Some(Color32::from_rgb(35, 85, 130))
                } else if marks.get(i).is_some_and(|m| m.dup_code) {
                    Some(Color32::from_rgb(72, 62, 28))
                } else {
                    None
                };
                let (row_rect, resp) =
                    ui.allocate_exact_size(egui::vec2(total_w, row_h), egui::Sense::click());
                // 底色先画，文字后画——否则重码行会变成盖住文字的色块。
                if let Some(bg) = bg {
                    ui.painter()
                        .with_clip_rect(row_rect.intersect(scroll_clip))
                        .rect_filled(row_rect, 0.0, bg);
                }
                let text_y = row_rect.center().y.round();
                let mut x = x0;
                for (j, cell) in row.iter().enumerate() {
                    let cell_rect = egui::Rect::from_min_size(
                        egui::pos2(x, row_rect.top()),
                        egui::vec2(widths.get(j).copied().unwrap_or(80.0), row_h),
                    );
                    let color = if is_sel {
                        Color32::from_rgb(235, 243, 252)
                    } else {
                        ui.visuals().text_color()
                    };
                    ui.painter()
                        .with_clip_rect(cell_rect.intersect(scroll_clip))
                        .text(
                            egui::pos2(cell_rect.left() + 5.0, text_y),
                            egui::Align2::LEFT_CENTER,
                            cell.as_str(),
                            egui::FontId::proportional(15.0),
                            color,
                        );
                    x += widths.get(j).copied().unwrap_or(80.0);
                    if j + 1 < row.len() {
                        ui.painter().with_clip_rect(scroll_clip).vline(
                            x,
                            row_rect.y_range(),
                            egui::Stroke::new(1.0_f32, grid),
                        );
                    }
                }
                if resp.clicked() || resp.secondary_clicked() {
                    self.ui.row_sel.set(Some(i));
                }
                self.row_menu(&resp, i);
            }
            ui.add_space((rows.len().saturating_sub(end)) as f32 * row_h);
        });
        self.table_scroll = out.state.clamped_offset().y;
    }

    fn row_menu(&mut self, resp: &egui::Response, row: usize) {
        resp.context_menu(|ui| {
            let t = target_info(&self.st, row);
            let row_data = self.ui.rows.get().get(row).cloned().unwrap_or_default();
            ui.menu_button("复制文本", |ui| {
                if ui.button("编码").clicked() {
                    if let Some(c) = row_data.first() {
                        ui.ctx().copy_text(c.clone());
                    }
                    ui.close();
                }
                if ui.button("词条").clicked() {
                    if let Some(c) = row_data.get(1) {
                        ui.ctx().copy_text(c.clone());
                    }
                    ui.close();
                }
                if ui.button("编码 + 词条").clicked() {
                    let s = row_data
                        .iter()
                        .take(2)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" ");
                    ui.ctx().copy_text(s);
                    ui.close();
                }
            });
            let Some(t) = t else {
                return;
            };
            if ui.button("修改…").clicked() {
                let code = row_data.first().cloned().unwrap_or_default();
                let text = row_data.get(1).cloned().unwrap_or_default();
                let weight = row_data
                    .get(2)
                    .cloned()
                    .unwrap_or_else(|| t.weight.unwrap_or(0).to_string());
                self.edit_dlg = Some(EditDlg {
                    t: t.clone(),
                    code,
                    text,
                    weight,
                });
                ui.close();
            }
            if ui.button("复制到…").clicked() {
                self.place_dlg = Some(PlaceDlg {
                    t: t.clone(),
                    moving: false,
                    dict: 0,
                    sort: 0,
                });
                ui.close();
            }
            if ui.button("移动到…").clicked() {
                self.place_dlg = Some(PlaceDlg {
                    t: t.clone(),
                    moving: true,
                    dict: 0,
                    sort: 0,
                });
                ui.close();
            }
            ui.separator();
            if ui.button("删除…").clicked() {
                self.confirm_delete(&t);
                ui.close();
            }
            let hide = !t.commented;
            let label = if hide {
                "注释隐藏…"
            } else {
                "取消注释…"
            };
            if ui.button(label).clicked() {
                self.confirm_hide(&t, hide);
                ui.close();
            }
        });
    }

    fn status_bar(&mut self, ui: &mut EgUi) {
        ui.horizontal(|ui| {
            ui.label(self.ui.status.get());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(self.ui.caption.get());
            });
        });
    }

    fn confirm_delete(&mut self, t: &TargetInfo) {
        let t = t.clone();
        self.open_confirm(
            "确认删除",
            String::from("即将删除这一条："),
            vec![
                format!("{} / {}", t.code, t.text),
                write_hint(&meta_at(&self.st, t.dict).unwrap()),
            ],
            "删除",
            true,
            Box::new(move |app| match apply_delete(&app.st, &t) {
                Ok(m) => app.finish(m, &[t.dict], None),
                Err(e) => app.fail(e),
            }),
        );
    }

    fn confirm_hide(&mut self, t: &TargetInfo, on: bool) {
        let t = t.clone();
        let verb = if on { "注释隐藏" } else { "取消注释" };
        self.open_confirm(
            "确认修改",
            format!("即将{verb}这一条："),
            vec![format!("{} / {}", t.code, t.text)],
            verb,
            false,
            Box::new(move |app| match apply_hide(&app.st, &t, on) {
                Ok(m) => app.finish(m, &[t.dict], None),
                Err(e) => app.fail(e),
            }),
        );
    }

    // ---------------- 弹窗 ----------------

    fn draw_help(&mut self, ctx: &Context) {
        if !self.show_help {
            return;
        }
        egui::Window::new("使用说明")
            .open(&mut self.show_help)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label("WindInput 词库管理器：选择方案文件后，左侧选词库，右侧检索 / 编辑词条。");
                ui.label("所有写操作都会先把原文件备份为 .bak，写回按行核对，失败不动原文件。");
                ui.separator();
                ui.heading("清风输入法命令直通车");
                for c in CC_COMMANDS {
                    ui.label(egui::RichText::new((*c).to_string()).monospace().small());
                    if ui.button("复制这一条").clicked() {
                        ui.ctx().copy_text(c.to_string());
                    }
                }
                if ui.button("复制全部").clicked() {
                    ui.ctx().copy_text(CC_COMMANDS.join("\n"));
                }
            });
    }

    fn draw_add(&mut self, ctx: &Context, root_ui: &mut EgUi) {
        if !self.show_add {
            return;
        }
        if self.add.is_none() {
            if let Some(init) = add_init(&self.st) {
                self.add = Some(AddDlg::new(init));
            }
        }
        let mut d = self.add.take().expect("add dialog initialized");
        let file_name = loaded_file_name(&self.ui);
        let schema_name = self
            .st
            .schema
            .borrow()
            .as_ref()
            .map(|s| s.name.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| file_name.clone());
        let st = self.st.clone();
        let dicts: Vec<(u32, String)> = d.init.as_ref().map(|i| i.list.clone()).unwrap_or_default();
        let sorts_all: Vec<Vec<String>> = d
            .init
            .as_ref()
            .map(|i| (*i.sorts).clone())
            .unwrap_or_default();
        let hits = find_conflicts(&st, &d.code, &d.text, 12);
        d.hits = hits.clone();
        let mut open = true;
        let user_open = true;
        let mut commit: Option<bool> = None;
        let mut hit_action: Option<(CodeHit, bool)> = None;
        let mut restart = self.ui.restart_after.get();
        let mut add_table_rect: Option<egui::Rect> = None;

        // 内容闭包不引用 self / ctx，主程序作为 egui 浮窗、命令行 edit_only
        // 直接画进主窗口，两种容器复用同一份绘制代码。
        let (widths, total_w) = add_dialog_widths(ctx);

        let mut body = |ui: &mut EgUi| -> egui::Vec2 {
            // 自绘标题栏：两个窗口都关掉系统装饰，这一行负责拖动与关闭。
            let (title_rect, title_resp) =
                ui.allocate_exact_size(egui::vec2(total_w, 24.0), egui::Sense::drag());
            // 内容起始 y，最后用它和底行 bottom 求内容实际高度（与窗口当前尺寸无关，
            // 避免拿 CentralPanel 铺满的 rect 当内容尺寸导致窗口无限增大）。
            let content_top = title_rect.top();
            let close_rect = egui::Rect::from_min_size(
                egui::pos2(title_rect.right() - 22.0, title_rect.top()),
                egui::vec2(22.0, 24.0),
            );
            let close_resp = ui.interact(
                close_rect,
                egui::Id::unique("add_title_close"),
                egui::Sense::click(),
            );
            let p = ui.painter();
            // 标题栏背景铺满窗口最上面一整条（含 CentralPanel 的内边距），
            // 上、左、右都到窗口边缘；也盖掉 resize 帧可能露出的那 1px 亮边。
            let screen = ui.ctx().input(|i| i.viewport_rect());
            let header_bg =
                egui::Rect::from_min_max(screen.min, egui::pos2(screen.max.x, title_rect.bottom()));
            p.with_clip_rect(screen).rect_filled(
                header_bg,
                egui::CornerRadius::same(0),
                ui.visuals().extreme_bg_color,
            );
            p.text(
                header_bg.center(),
                egui::Align2::CENTER_CENTER,
                format!("{}  {}", schema_name, file_name),
                egui::FontId::proportional(15.0),
                ui.visuals().strong_text_color(),
            );
            let mark_color = if close_resp.hovered() {
                Color32::from_rgb(220, 100, 100)
            } else {
                ui.visuals().weak_text_color()
            };
            p.text(
                close_rect.center(),
                egui::Align2::CENTER_CENTER,
                "×",
                egui::FontId::proportional(16.0),
                mark_color,
            );
            if close_resp.clicked() {
                open = false;
            }
            if title_resp.drag_started() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }

            ui.horizontal(|ui| {
                ui.label("写入词库");
                let name = dicts
                    .get(d.dict)
                    .map(|(_, n)| n.clone())
                    .unwrap_or_default();
                egui::ComboBox::from_id_salt("add_dict")
                    .selected_text(name)
                    .show_ui(ui, |ui| {
                        for (i, (_, n)) in dicts.iter().enumerate() {
                            if ui.selectable_label(i == d.dict, n).clicked() {
                                d.dict = i;
                                d.sort = 0;
                            }
                        }
                    });
                let sorts = sorts_all.get(d.dict).cloned().unwrap_or_default();
                let sort_name = sorts
                    .get(d.sort.saturating_sub(1))
                    .cloned()
                    .unwrap_or_else(|| String::from("（无分类）"));
                egui::ComboBox::from_id_salt("add_sort")
                    .selected_text(sort_name)
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(d.sort == 0, "（无分类）").clicked() {
                            d.sort = 0;
                        }
                        for (i, s) in sorts.iter().enumerate() {
                            if ui.selectable_label(d.sort == i + 1, s).clicked() {
                                d.sort = i + 1;
                            }
                        }
                    });
            });
            ui.horizontal(|ui| {
                // 标签与输入框等高居中，避免首个标签被动态行高顶高。
                let lbl = |ui: &mut EgUi, text: &str| {
                    ui.add_sized([32.0, 22.0], egui::Label::new(text));
                };
                lbl(ui, "编码");
                ui.add_sized(
                    [120.0, 22.0],
                    egui::TextEdit::singleline(&mut d.code).align(egui::Align2::LEFT_CENTER),
                );
                lbl(ui, "词条");
                ui.add_sized(
                    [200.0, 22.0],
                    egui::TextEdit::singleline(&mut d.text).align(egui::Align2::LEFT_CENTER),
                );
                lbl(ui, "权重");
                ui.add_sized(
                    [70.0, 22.0],
                    egui::TextEdit::singleline(&mut d.weight).align(egui::Align2::LEFT_CENTER),
                );
            });

            // 表格列宽由字符数算出，是窗口宽度的唯一基准。
            // 与主窗口同款自绘表格：固定表头 + 可滚动数据行。
            const HIT_HEADERS: [&str; 5] = ["编码", "词条", "权重", "词条来源", "库内分类"];
            let row_h = 28.0_f32;
            let head_h = 22.0_f32;
            // 查询列表只显示 5 条结果（表头另算），窗口高度随之内收。
            let list_h = row_h * 5.0;
            let grid = ui.visuals().widgets.noninteractive.bg_stroke.color;
            let head_bg = ui.visuals().panel_fill;
            let x0 = ui.cursor().min.x;

            // auto_sized 下 separator 会按可用宽度（全屏）画满，把窗口撑到主窗口
            // 那么大；这里按表格宽度自绘横线，窗口宽度就只由内容决定。
            let sep1 = ui
                .allocate_exact_size(
                    egui::vec2(total_w, ui.spacing().item_spacing.y),
                    egui::Sense::hover(),
                )
                .0;
            ui.painter().hline(
                sep1.x_range(),
                sep1.center().y,
                egui::Stroke::new(1.0_f32, grid),
            );

            let (head_rect, _) =
                ui.allocate_exact_size(egui::vec2(total_w, head_h), egui::Sense::hover());
            ui.painter().rect_filled(head_rect, 0.0, head_bg);
            let mut hx = x0;
            for (j, label) in HIT_HEADERS.iter().enumerate() {
                ui.painter().text(
                    egui::pos2(hx + 5.0, head_rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    *label,
                    egui::FontId::proportional(13.0),
                    ui.visuals().strong_text_color(),
                );
                hx += widths[j];
                if j + 1 < HIT_HEADERS.len() {
                    ui.painter()
                        .vline(hx, head_rect.y_range(), egui::Stroke::new(1.0_f32, grid));
                }
            }
            ui.painter().hline(
                head_rect.x_range(),
                head_rect.bottom(),
                egui::Stroke::new(1.0_f32, grid),
            );

            let scroll_y = d.hit_scroll;
            let hit_out = egui::ScrollArea::vertical()
                .max_height(list_h)
                // 横向跟随表格实际宽度，纵向保持 5 行高度；配合窗口 auto_sized，
                // 窗口右缘正好贴住表格，不再留空白。
                .auto_shrink([true, false])
                .scroll_bar_visibility(
                    egui::containers::scroll_area::ScrollBarVisibility::AlwaysVisible,
                )
                .vertical_scroll_offset(scroll_y)
                .show(ui, |ui| {
                    // 行高严格等于 row_h：默认 item_spacing.y 会把每行撑高，
                    // 使 5 行装不进 list_h，第五行被截成半行。
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let mut scroll_clip = ui.clip_rect();
                    scroll_clip.min.y = scroll_clip.min.y.max(head_rect.bottom());
                    let visible = scroll_clip.height();
                    d.hit_view_h = visible;
                    let start = (scroll_y / row_h).floor().max(0.0) as usize;
                    let end = (((scroll_y + visible) / row_h).ceil() as usize + 2).min(hits.len());
                    let start = start.min(hits.len());

                    ui.add_space(start as f32 * row_h);
                    for (i, h) in hits.iter().enumerate().take(end).skip(start) {
                        let is_sel = d.hit_sel == Some(i);
                        let (row_rect, resp) = ui
                            .allocate_exact_size(egui::vec2(total_w, row_h), egui::Sense::click());
                        if is_sel {
                            ui.painter()
                                .with_clip_rect(row_rect.intersect(scroll_clip))
                                .rect_filled(row_rect, 0.0, ui.visuals().selection.bg_fill);
                        }
                        let cells = [
                            h.code.as_str(),
                            h.text.as_str(),
                            h.weight.as_str(),
                            h.source.as_str(),
                            h.sort.as_str(),
                        ];
                        let hit_code = matches!(h.why, HitWhy::Code | HitWhy::Both);
                        let hit_text = matches!(h.why, HitWhy::Text | HitWhy::Both);
                        let text_color = if is_sel {
                            Color32::from_rgb(235, 243, 252)
                        } else {
                            ui.visuals().text_color()
                        };
                        let text_y = row_rect.center().y.round();
                        let mut cx = x0;
                        for (j, cell) in cells.iter().enumerate() {
                            let cell_rect = egui::Rect::from_min_size(
                                egui::pos2(cx, row_rect.top()),
                                egui::vec2(widths[j], row_h),
                            );
                            let matched = (j == 0 && hit_code) || (j == 1 && hit_text);
                            if matched {
                                ui.painter()
                                    .with_clip_rect(cell_rect.intersect(scroll_clip))
                                    .rect_filled(cell_rect, 0.0, Color32::from_rgb(120, 92, 30));
                            }
                            ui.painter()
                                .with_clip_rect(cell_rect.intersect(scroll_clip))
                                .text(
                                    egui::pos2(cell_rect.left() + 5.0, text_y),
                                    egui::Align2::LEFT_CENTER,
                                    *cell,
                                    egui::FontId::proportional(16.0),
                                    text_color,
                                );
                            cx += widths[j];
                            if j + 1 < cells.len() {
                                ui.painter().with_clip_rect(scroll_clip).vline(
                                    cx,
                                    row_rect.y_range(),
                                    egui::Stroke::new(1.0_f32, grid),
                                );
                            }
                        }
                        if resp.clicked() || resp.secondary_clicked() {
                            d.hit_sel = Some(i);
                        }
                        resp.context_menu(|ui| {
                            if ui.button("复制文本").clicked() {
                                ui.ctx().copy_text(format!("{} {}", h.code, h.text));
                                ui.close();
                            }
                            if ui.button("删除这一条…").clicked() {
                                hit_action = Some((h.clone(), false));
                                ui.close();
                            }
                            if ui.button("注释隐藏…").clicked() {
                                hit_action = Some((h.clone(), true));
                                ui.close();
                            }
                        });
                    }
                    ui.add_space((hits.len().saturating_sub(end)) as f32 * row_h);
                    add_table_rect = Some(egui::Rect::from_min_max(
                        head_rect.min,
                        egui::pos2(head_rect.right(), ui.cursor().min.y.max(head_rect.bottom())),
                    ));
                });
            d.hit_scroll = hit_out.state.clamped_offset().y;

            // 同样按表格宽度自绘分隔线，避免撑宽窗口。
            let sep2 = ui
                .allocate_exact_size(
                    egui::vec2(total_w, ui.spacing().item_spacing.y),
                    egui::Sense::hover(),
                )
                .0;
            ui.painter().hline(
                sep2.x_range(),
                sep2.center().y,
                egui::Stroke::new(1.0_f32, grid),
            );

            // 底部行限制在表格宽度内：left_to_right/right_to_left 会按可用宽度
            // 把按钮推到最右，在 auto_sized 下可用宽度是全屏，会把窗口撑大。
            let bottom_h = 26.0_f32;
            let (bottom_rect, _) =
                ui.allocate_exact_size(egui::vec2(total_w, bottom_h), egui::Sense::hover());
            ui.scope_builder(egui::UiBuilder::new().max_rect(bottom_rect), |ui| {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::BOTTOM), |ui| {
                    ui.checkbox(&mut restart, "写入后重启服务");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::BOTTOM), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        // 自绘按钮：文字用 painter 按 galley 几何中心画，避免 egui Button
                        // 的基线让中文字形下边距偏大；高度收一点，上下边距一致。
                        // right_to_left 下添加顺序与视觉顺序相反，先加的排最右。
                        let btn = |ui: &mut EgUi, label: &str| {
                            let (rect, resp) = ui
                                .allocate_exact_size(egui::vec2(68.0, 26.0), egui::Sense::click());
                            let visuals = *ui.style().interact(&resp);
                            ui.painter()
                                .rect_filled(rect, visuals.corner_radius, visuals.bg_fill);
                            ui.painter().rect_stroke(
                                rect,
                                visuals.corner_radius,
                                visuals.bg_stroke,
                                egui::StrokeKind::Middle,
                            );
                            ui.painter().text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                label,
                                egui::FontId::proportional(16.0),
                                visuals.text_color(),
                            );
                            resp
                        };
                        if btn(ui, "取消").clicked() {
                            open = false;
                        }
                        if btn(ui, "追加").clicked() {
                            commit = Some(false);
                        }
                        if btn(ui, "插入").clicked() {
                            commit = Some(true);
                        }
                    });
                });
            });
            // 内容实际包围盒：宽取表格固定宽度，高取首行到末行，均不依赖窗口当前尺寸。
            let content_h = bottom_rect.bottom() - content_top;
            egui::vec2(total_w, content_h)
        };

        let add_vp = egui::ViewportId::from_hash_of("windinput_add_win");
        let measured: Option<egui::Vec2>;
        if self.edit_only {
            // 命令行单独启用：内容直画进主窗口，无系统标题栏、无浮窗、无黑底。
            let content = egui::CentralPanel::default_margins()
                .show(root_ui, |ui| body(ui))
                .inner;
            measured = Some(add_dialog_window_size(root_ui, content));
            // Esc 关闭加词窗口。
            if root_ui.ctx().input(|i| i.key_pressed(egui::Key::Escape)) {
                open = false;
            }
        } else {
            // 主程序：加词用独立的系统窗口（egui 子 viewport），不再是叠在主窗口上的浮窗。
            let title = format!("{}  {}", schema_name, file_name);
            let mut close_req = false;
            let size = self.add_size_hint.unwrap_or_else(add_dialog_initial_size);
            let mut win = egui::ViewportBuilder::default()
                .with_title(title)
                .with_decorations(false)
                .with_resizable(false)
                .with_inner_size(size);
            if !self.add_win_centered {
                if let Some(pos) = centered_position(size) {
                    win = win.with_position(pos);
                    self.add_win_centered = true;
                }
            }
            let hint = self.add_size_hint;
            let mut child_target = None;
            ctx.show_viewport_immediate(add_vp, win, |vp_ui: &mut EgUi, class| {
                if class == egui::ViewportClass::EmbeddedWindow {
                    // 后端不支持多 viewport 时，0.38 已经把内容包进浮窗，直接绘制即可。
                    body(vp_ui);
                } else {
                    let content = egui::CentralPanel::default_margins()
                        .show(vp_ui, |ui| body(ui))
                        .inner;
                    let target = add_dialog_window_size(vp_ui, content);
                    if hint.is_none_or(|old| (old - target).length() > 1.0) {
                        child_target = Some(target);
                        // 关键：尺寸命令必须发给子 viewport，否则会改主窗口大小。
                        vp_ui
                            .ctx()
                            .send_viewport_cmd_to(add_vp, egui::ViewportCommand::InnerSize(target));
                    }
                    close_req = vp_ui.ctx().input(|i| {
                        i.viewport().close_requested() || i.key_pressed(egui::Key::Escape)
                    });
                }
            });
            measured = child_target;
            if close_req {
                open = false;
            }
        }
        // edit_only 时当前 viewport 就是主窗口；主程序的子窗口命令已在闭包内发出。
        if let Some(size) = measured {
            if self
                .add_size_hint
                .is_none_or(|old| (old - size).length() > 1.0)
            {
                self.add_size_hint = Some(size);
                if self.edit_only {
                    root_ui
                        .ctx()
                        .send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
                }
            }
        }
        self.add_table_rect = if open { add_table_rect } else { None };

        open = open && user_open;
        self.ui.restart_after.set(restart);
        self.add = Some(d);
        self.show_add = open;
        if let Some((hit, hide)) = hit_action {
            self.confirm_hit(&hit, hide);
        }
        if let Some(insert) = commit {
            self.add_commit(insert);
        }
        if !self.show_add {
            self.add = None;
            // 子窗口销毁后下次打开要重新居中。
            self.add_win_centered = false;
        }
    }

    fn confirm_hit(&mut self, h: &CodeHit, hide: bool) {
        let t = match info_of(&self.st, h.dict, h.ei) {
            Some(t) => t,
            None => return,
        };
        if hide {
            self.confirm_hide(&t, true);
        } else {
            self.confirm_delete(&t);
        }
    }

    fn add_commit(&mut self, insert: bool) {
        let Some(dlg) = self.add.as_ref() else { return };
        let dict_idx = dlg.dict;
        let sort_idx = dlg.sort;
        let code = dlg.code.clone();
        let text = dlg.text.clone();
        let weight = dlg.weight.clone();
        let init = dlg.init.clone().expect("init always present");
        let sorts = init.sorts.get(dict_idx).cloned().unwrap_or_default();
        let sort = if sort_idx == 0 {
            None
        } else {
            sorts.get(sort_idx - 1).cloned()
        };
        let label = if insert { "插入" } else { "追加" };
        let order = if insert {
            edit::Order::Sorted
        } else {
            edit::Order::Append
        };
        let dict_name = init
            .list
            .get(dict_idx)
            .map(|(_, n)| n.clone())
            .unwrap_or_default();
        let sort_name = sort.clone().unwrap_or_else(|| String::from("（无分类）"));
        let ui = self.ui.clone();
        let restart = ui.restart_after.get();
        self.open_confirm(
            "确认加词",
            format!("即将{label}这一条："),
            vec![
                format!("词库：{dict_name}　分类：{sort_name}"),
                format!("编码：{code}　词条：{text}　权重：{weight}"),
            ],
            label,
            false,
            Box::new(move |app| {
                let spot = AddSpot {
                    dst: dict_idx as u32,
                    sort: sort.as_deref(),
                    order,
                };
                match apply_add(&app.st, spot, &code, &text, weight.parse().unwrap_or(0)) {
                    Ok(m) => {
                        app.finish(m, &[dict_idx as u32], None);
                        if restart {
                            restart_service_click(&mut app.ctx, &app.st, &app.ui);
                            app.pump();
                        }
                        app.show_add = false;
                        app.add = None;
                    }
                    Err(e) => app.fail(e),
                }
            }),
        );
    }

    fn draw_edit(&mut self, ctx: &Context) {
        let Some(dlg) = self.edit_dlg.as_ref() else {
            return;
        };
        let t = dlg.t.clone();
        let mut code = dlg.code.clone();
        let mut text = dlg.text.clone();
        let mut weight = dlg.weight.clone();
        let st = self.st.clone();
        let mut open = true;
        let mut user_open = true;
        let mut apply = false;
        egui::Window::new(format!("修改词条 — {}", t.dict_name))
            .open(&mut user_open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("编码");
                    ui.add_sized([120.0, 22.0], egui::TextEdit::singleline(&mut code));
                });
                ui.horizontal(|ui| {
                    ui.label("词条");
                    ui.add_sized([240.0, 22.0], egui::TextEdit::singleline(&mut text));
                });
                if t.has_weight {
                    ui.horizontal(|ui| {
                        ui.label("权重");
                        ui.add_sized([80.0, 22.0], egui::TextEdit::singleline(&mut weight));
                    });
                }
                if let Ok(meta) = meta_at(&st, t.dict) {
                    ui.label(egui::RichText::new(write_hint(&meta)).small().weak());
                }
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        open = false;
                    }
                    if ui.button("确认").clicked() {
                        apply = true;
                    }
                });
            });
        open = open && user_open;
        if apply {
            let (c, x, w) = (code.clone(), text.clone(), weight.clone());
            self.open_confirm(
                "确认修改",
                String::from("即将修改这一条："),
                vec![c.clone(), x.clone()],
                "修改",
                false,
                Box::new(
                    move |app| match commit_edit(&app.st, &app.ui, &t, &c, &x, &w) {
                        Ok(m) => app.finish(m, &[t.dict], None),
                        Err(e) => app.fail(e),
                    },
                ),
            );
        }
        if !open {
            self.edit_dlg = None;
        }
    }

    fn draw_place(&mut self, ctx: &Context) {
        let Some(dlg) = self.place_dlg.as_ref() else {
            return;
        };
        let t = dlg.t.clone();
        let moving = dlg.moving;
        let mut dict = dlg.dict;
        let mut sort = dlg.sort;
        let lists = target_dicts(&self.st);
        let sorts = dict_sorts(&self.st);
        let mut open = true;
        let mut user_open = true;
        let mut apply: Option<edit::Order> = None;
        let verb = if moving { "移动" } else { "复制" };
        egui::Window::new(format!("{verb}词条"))
            .open(&mut user_open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(t.brief());
                ui.horizontal(|ui| {
                    ui.label("目标词库");
                    let name = lists.get(dict).map(|(_, n)| n.clone()).unwrap_or_default();
                    egui::ComboBox::from_id_salt("place_dict")
                        .selected_text(name)
                        .show_ui(ui, |ui| {
                            for (i, (_, n)) in lists.iter().enumerate() {
                                if ui.selectable_label(i == dict, n).clicked() {
                                    dict = i;
                                    sort = 0;
                                }
                            }
                        });
                });
                let cur_sorts = sorts.get(dict).cloned().unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.label("分类");
                    let name = if sort == 0 {
                        String::from("（无分类）")
                    } else {
                        cur_sorts.get(sort - 1).cloned().unwrap_or_default()
                    };
                    egui::ComboBox::from_id_salt("place_sort")
                        .selected_text(name)
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(sort == 0, "（无分类）").clicked() {
                                sort = 0;
                            }
                            for (i, s) in cur_sorts.iter().enumerate() {
                                if ui.selectable_label(sort == i + 1, s).clicked() {
                                    sort = i + 1;
                                }
                            }
                        });
                });
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        open = false;
                    }
                    if ui.button("追加").clicked() {
                        apply = Some(edit::Order::Append);
                    }
                    if ui.button("插入").clicked() {
                        apply = Some(edit::Order::Sorted);
                    }
                });
            });
        open = open && user_open;
        if let Some(order) = apply {
            let dst = lists.get(dict).map(|(i, _)| *i).unwrap_or(0);
            let s = if sort == 0 {
                None
            } else {
                sorts.get(dict).and_then(|v| v.get(sort - 1)).cloned()
            };
            self.place_apply(&t, dst, s.as_deref(), order, moving);
        }
        if !open {
            self.place_dlg = None;
        }
    }

    fn place_apply(
        &mut self,
        t: &TargetInfo,
        dst: u32,
        sort: Option<&str>,
        order: edit::Order,
        moving: bool,
    ) {
        let t = t.clone();
        let sort = sort.map(str::to_string);
        let verb = if moving { "移动" } else { "复制" };
        self.open_confirm(
            "确认操作",
            format!("即将{verb}这一条："),
            vec![t.brief()],
            verb,
            false,
            Box::new(move |app| {
                match apply_place(&app.st, &t, dst, sort.as_deref(), order, moving) {
                    Ok(m) => app.finish(m, &[t.dict, dst], None),
                    Err(e) => app.fail(e),
                }
            }),
        );
    }

    fn draw_confirm(&mut self, ctx: &Context) {
        let Some(c) = self.confirm.as_ref() else {
            return;
        };
        let title = c.title.clone();
        let head = c.head.clone();
        let lines = c.lines.clone();
        let ok = c.ok.clone();
        let danger = c.danger;
        let is_add = title == "确认加词";
        let mut open = true;
        let mut user_open = true;
        let mut accept = false;
        let mut restart = self.ui.restart_after.get();
        egui::Window::new(title)
            .open(&mut user_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                let base = if is_add { 16.0 } else { 14.0 };
                ui.label(egui::RichText::new(&head).size(base));
                for l in &lines {
                    let mut rich = egui::RichText::new(l).size(base);
                    if danger {
                        rich = rich.color(Color32::from_rgb(220, 100, 100));
                    }
                    ui.label(rich);
                }
                ui.separator();
                // 加词窗：取消/确认与「重启服务」同行，按钮靠右；其他确认窗保持原布局。
                if is_add {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut restart, "重启服务");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(&ok).clicked() {
                                accept = true;
                            }
                            if ui.button("取消").clicked() {
                                open = false;
                            }
                        });
                    });
                } else {
                    ui.checkbox(&mut restart, "重启服务");
                    ui.horizontal(|ui| {
                        if ui.button("取消").clicked() {
                            open = false;
                        }
                        if ui.button(&ok).clicked() {
                            accept = true;
                        }
                    });
                }
            });
        open = open && user_open;
        self.ui.restart_after.set(restart);
        if accept {
            if let Some(c) = self.confirm.take() {
                (c.action)(self);
            }
        } else if !open {
            self.confirm = None;
        }
    }

    fn draw_toasts(&mut self, ctx: &Context) {
        self.toasts
            .retain(|(_, _, t)| t.elapsed() < Duration::from_secs(4));
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-12.0, -40.0))
            .show(ctx, |ui| {
                for (kind, msg, _) in &self.toasts {
                    let color = match kind {
                        1 => Color32::from_rgb(45, 120, 75),
                        2 => Color32::from_rgb(150, 55, 55),
                        _ => Color32::from_rgb(60, 60, 65),
                    };
                    egui::Frame::new()
                        .fill(color)
                        .inner_margin(egui::vec2(8.0, 5.0))
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new(msg).color(Color32::WHITE).size(13.0));
                        });
                }
            });
    }
}

impl eframe::App for AppState {
    // 无边框窗口 resize 那一帧内容还没铺满，若用 eframe 默认的半透明清屏色，
    // 顶部会闪出一条白/灰条。这里让底色与主题背景一致。
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.apply_theme(&ctx);
        self.poll();

        // 滚轮手动累加：本布局用 allocate_ui_with_layout 包住左右两栏，
        // ScrollArea 的内部 offset state 每帧会丢，滚轮增量无法自然累积。
        // 改用原始滚轮增量（桌面端每格 40pt）并乘 2，约等于一次滚 3 行。
        // 按鼠标所在栏累加到自己的 offset，每帧再通过 vertical_scroll_offset 强制注入。
        // 0.38 起 raw_scroll_delta 被移除，改为从原始滚轮事件换算回点数。
        let raw_wheel_y = ctx.input(|i| {
            i.raw
                .events
                .iter()
                .map(|e| match e {
                    egui::Event::MouseWheel { delta, unit, .. } => match unit {
                        egui::MouseWheelUnit::Point => delta.y,
                        egui::MouseWheelUnit::Line => delta.y * 40.0,
                        egui::MouseWheelUnit::Page => delta.y * i.viewport_rect().height(),
                    },
                    _ => 0.0,
                })
                .sum::<f32>()
        });
        let wheel_px = -raw_wheel_y * 2.0;
        if wheel_px != 0.0 {
            let hover = ctx.input(|i| i.pointer.hover_pos());
            let left_w = self.side_width;
            if let Some(p) = hover {
                if self.show_add && self.add_table_rect.is_some_and(|r| r.contains(p)) {
                    if let Some(d) = self.add.as_mut() {
                        d.hit_scroll = (d.hit_scroll + wheel_px).max(0.0);
                    }
                } else if p.x < left_w {
                    self.left_scroll = (self.left_scroll + wheel_px).max(0.0);
                } else {
                    self.table_scroll = (self.table_scroll + wheel_px).max(0.0);
                }
            }
        }
        // smoothed 增量会跨帧残留，每帧都清掉，避免 ScrollArea 再叠加一次。
        ctx.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);

        // Esc 只清空搜索，绝不关主窗口；Ctrl+F 聚焦搜索。
        let mut esc = false;
        let mut ctrl_f = false;
        ctx.input(|i| {
            esc = i.key_pressed(egui::Key::Escape);
            ctrl_f = i.key_pressed(egui::Key::F) && i.modifiers.ctrl;
        });
        if esc && !self.ui.query.get().is_empty() {
            self.ui.query.set(String::new());
            apply_filter(&self.st, &self.ui);
        }
        if ctrl_f {
            self.focus_search = true;
        }

        // 拖入 *.schema.toml：与路径栏回车走同一条载入链路。
        let mut dropped: Option<PathBuf> = None;
        let mut nav: Option<i32> = None;
        ctx.input(|i| {
            for f in &i.raw.dropped_files {
                let p = f.path();
                if !p.as_os_str().is_empty() {
                    dropped = Some(p.to_path_buf());
                    break;
                }
            }
            if i.key_pressed(egui::Key::ArrowDown) {
                nav = Some(1);
            } else if i.key_pressed(egui::Key::ArrowUp) {
                nav = Some(-1);
            } else if i.key_pressed(egui::Key::PageDown) {
                nav = Some(15);
            } else if i.key_pressed(egui::Key::PageUp) {
                nav = Some(-15);
            }
        });
        if let Some(p) = dropped {
            let s = p.display().to_string();
            apply_schema_file(&mut self.ctx, &self.st, &self.ui, &s);
            self.pump();
        }
        if let Some(delta) = nav {
            if self.show_add {
                // 加词窗开着时方向键 / PageUp / PageDown 只作用于命中结果表。
                if let Some(d) = self.add.as_mut() {
                    let len = d.hits.len();
                    if len > 0 {
                        let step = if delta.abs() > 1 { delta / 3 } else { delta };
                        let cur = d.hit_sel.unwrap_or(0) as i32;
                        let next = (cur + step).clamp(0, len as i32 - 1) as usize;
                        d.hit_sel = Some(next);
                        let row_h = 28.0_f32;
                        let top = next as f32 * row_h;
                        let view = d.hit_view_h;
                        let target = if top < d.hit_scroll {
                            top
                        } else if top + row_h > d.hit_scroll + view - row_h {
                            (top + row_h - view).max(0.0)
                        } else {
                            d.hit_scroll
                        };
                        d.hit_scroll = target;
                    }
                }
            } else {
                let len = self.ui.rows.get().len();
                if len > 0 {
                    let cur = self.ui.row_sel.get().unwrap_or(0) as i32;
                    let next = (cur + delta).clamp(0, len as i32 - 1) as usize;
                    self.ui.row_sel.set(Some(next));
                    let row_h = 26.0_f32;
                    let top = next as f32 * row_h;
                    let view = self.table_view_h;
                    let target = if top < self.table_scroll {
                        top
                    } else if top + row_h > self.table_scroll + view - row_h {
                        (top + row_h - view).max(0.0)
                    } else {
                        self.table_scroll
                    };
                    self.table_scroll = target;
                }
            }
        }

        if self.edit_only {
            // 尺寸与居中已在建窗时算好，这里不再改位置，避免首帧闪一下。
            self.draw_add(&ctx, ui);
            // 关闭浮窗（取消 / 提交）或用户点系统关闭 → 关闭整个命令行窗口。
            let close_requested = ctx.input(|i| i.viewport().close_requested());
            if !self.show_add || close_requested {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else {
            // 0.38 里面板都在根 Ui 上依次添加，CentralPanel 必须最后加。
            egui::Panel::top("top")
                .default_size(36.0)
                .show(ui, |ui| self.top_bar(ui));
            egui::Panel::bottom("bottom").show(ui, |ui| self.status_bar(ui));
            egui::CentralPanel::default_margins().show(ui, |ui| {
                let h = ui.available_height();
                let max_left = (ui.available_width() - 320.0).max(180.0);
                self.side_width = self.side_width.clamp(180.0, max_left);
                let left_w = self.side_width;
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(left_w, h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| self.side_panel(ui),
                    );
                    let (div_rect, div_resp) =
                        ui.allocate_exact_size(egui::vec2(4.0, h), egui::Sense::drag());
                    let color = ui.visuals().widgets.noninteractive.bg_stroke.color;
                    ui.painter().rect_filled(div_rect, 0.0, color);
                    if div_resp.dragged() {
                        self.side_width =
                            (self.side_width + div_resp.drag_delta().x).clamp(180.0, max_left);
                    }
                    div_resp.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
                    let right_w = ui.available_width();
                    ui.allocate_ui_with_layout(
                        egui::vec2(right_w, h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| self.detail_panel(ui),
                    );
                });
            });
            self.draw_add(&ctx, ui);
        }
        self.draw_edit(&ctx);
        self.draw_place(&ctx);
        self.draw_confirm(&ctx);
        self.draw_help(&ctx);
        self.draw_toasts(&ctx);
    }
}

/// 当前方案文件名（带后缀），加词窗标题栏用。
fn loaded_file_name(ui: &Ui) -> String {
    let p = ui.loaded_path.get();
    if p.is_empty() {
        Path::new(&schema_full_path(ui))
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        Path::new(&p)
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// 加词窗表格列宽（字体实测），窗口宽度与表格共用这一份基准。
fn add_dialog_widths(ctx: &Context) -> (Vec<f32>, f32) {
    let font = egui::FontId::proportional(16.0);
    let (en, zh) = ctx.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.glyph_width(&font, '中')));
    let pad = 10.0_f32;
    let widths = vec![
        en * 8.0 + pad,
        zh * 10.0 + pad,
        en * 6.0 + pad,
        en * 20.0 + pad,
        zh * 6.0 + pad,
    ];
    let total: f32 = widths.iter().sum();
    (widths, total)
}

/// 由「内容实际尺寸」推算加词窗大小。
/// 关键：绝不能用 CentralPanel 的 response.rect——0.38 里它被
/// `expand_to_include_rect(ui.max_rect())` 撑成整个窗口，拿它再设窗口尺寸会每帧
/// 累加 margin，窗口无限增大。这里只接收 body 绘制时量出的内容包围盒，四边
/// 对称地加同一个间距，结果稳定收敛（上下与左右空白一致，不再右下偏大）。
fn add_dialog_window_size(ui: &EgUi, content: egui::Vec2) -> egui::Vec2 {
    let panel = egui::Frame::central_panel(ui.style());
    let pm = panel.inner_margin;
    // CentralPanel 自身四边各留 pm；再叠加一层相同的边距，让可见留白
    // 上下左右一致，避免出现「下方一大块空白、上方没有」的错位。
    let m = f32::from(pm.left) + f32::from(pm.right);
    content + egui::vec2(m, m)
}

fn add_dialog_initial_size() -> egui::Vec2 {
    let probe = Context::default();
    setup_fonts(&probe);
    let (_, table_w) = add_dialog_widths(&probe);
    // 标题24 + 词库行24 + 输入行22 + 结果标签16 + 表头22 + 5行140 + 按钮行26
    // + 两条分隔线与各控件间距约 40 + CentralPanel 内边距 16。
    egui::vec2(
        table_w + 24.0,
        24.0 + 24.0 + 22.0 + 16.0 + 22.0 + 140.0 + 26.0 + 40.0 + 16.0,
    )
}

/// 主屏尺寸（逻辑像素），用来在窗口创建时就摆到中心，避免左上闪一下。
#[cfg(windows)]
fn primary_screen_size() -> Option<egui::Vec2> {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetSystemMetrics(index: i32) -> i32;
        fn GetDpiForSystem() -> u32;
    }
    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;
    unsafe {
        let scale = (GetDpiForSystem() as f32 / 96.0).max(1.0);
        let w = GetSystemMetrics(SM_CXSCREEN) as f32 / scale;
        let h = GetSystemMetrics(SM_CYSCREEN) as f32 / scale;
        if w > 1.0 && h > 1.0 {
            Some(egui::vec2(w, h))
        } else {
            None
        }
    }
}

#[cfg(not(windows))]
fn primary_screen_size() -> Option<egui::Vec2> {
    None
}

/// 计算窗口左上角位置：屏幕中心减去窗口尺寸的一半。
fn centered_position(size: egui::Vec2) -> Option<egui::Pos2> {
    primary_screen_size()
        .map(|screen| egui::pos2((screen.x - size.x) / 2.0, (screen.y - size.y) / 2.0))
}

pub fn run() -> eframe::Result<()> {
    #[cfg(all(windows, not(debug_assertions)))]
    silence_stdio();

    let ui = Ui::new();
    let st = Rc::new(Store::default());

    let argv: Vec<String> = std::env::args().collect();
    let pos_schema = argv.get(1).filter(|a| !a.starts_with('-')).cloned();
    let edit_only =
        pos_schema.is_some() && argv.get(2).is_some_and(|a| a.eq_ignore_ascii_case("edit"));
    let start = pos_schema
        .or_else(|| arg_value("--schema"))
        .unwrap_or_else(default_program_schema);
    let (start_dir, start_file) = split_schema_path(&start);
    ui.schema_dir.set(start_dir);
    ui.schema_file.set(strip_schema_suffix(&start_file));
    refresh_folder_candidates(&ui);
    let pairs = schema_file_pairs(&ui.schema_dir.get());
    ui.schema_opts
        .set(pairs.iter().map(|(s, _)| s.clone()).collect());
    ui.schema_paths
        .set(pairs.into_iter().map(|(_, f)| f).collect());

    let mut ctx = Ctx::default();
    if let Err(e) = load_path(&st, &ui, &start) {
        ui.summary.set(format!("载入失败：{e}"));
        ui.status.set(e.clone());
        ui.hint.set(String::from("请在上方选择一份 *.schema.toml"));
        ctx.toast_err(e);
    }

    let mut dark = true;
    if let Some(v) = arg_value("--theme") {
        dark = !v.trim().eq_ignore_ascii_case("light");
    }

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

    let mut app = AppState::new(st, ui, dark, edit_only);
    if edit_only && add_init(&app.st).is_some() {
        app.open_add();
    }
    app.pump();

    // 命令行单独启用加词：内容直画进主窗口，无系统标题栏，自绘标题行负责拖动 / 关闭。
    // 尺寸与居中位置在建窗时就设好，避免先在左上角闪一下。
    let size = if edit_only {
        add_dialog_initial_size()
    } else {
        egui::vec2(1180.0, 760.0)
    };
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size(size)
        .with_resizable(!edit_only)
        // 两种模式都用自绘标题栏，不再显示系统装饰。
        .with_decorations(false);
    if edit_only {
        if let Some(pos) = centered_position(size) {
            viewport = viewport.with_position(pos);
        }
    }
    let opts = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "WindInput词库管理",
        opts,
        Box::new(move |cc| {
            setup_fonts(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
}

fn setup_fonts(ctx: &Context) {
    let mut fonts = egui::FontDefinitions::default();
    // 黑体是 ttf，ab_glyph 直接认；微软雅黑是 ttc，某些版本解析不稳。
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\simhei.ttf") {
        fonts
            .font_data
            .insert("cn".to_owned(), egui::FontData::from_owned(bytes).into());
    }
    if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        fam.insert(0, "cn".to_owned());
    }
    if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        fam.push("cn".to_owned());
    }
    ctx.set_fonts(fonts);
}
