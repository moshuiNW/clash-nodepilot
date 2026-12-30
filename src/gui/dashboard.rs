use super::*;

pub(super) fn status(row: &NodeResult, p: Palette) -> (&'static str, Color32) {
    match row.status.as_str() {
        "pending" => ("等待", p.muted),
        "testing" => ("探测延迟", p.accent),
        "latency-done" => ("等待下载", p.muted),
        "download" => ("下载中", p.accent),
        "upload" => ("上传中", p.accent),
        "skipped" => ("仅延迟", p.warn),
        "aborted" => ("已取消", p.muted),
        _ if row.is_failed() => ("失败", p.bad),
        _ if row.is_usable() => ("下载成功", p.ok),
        _ => ("未完成", p.muted),
    }
}

fn speed(v: Option<f64>) -> String {
    match v {
        Some(n) if n > 0. && n < 10485.76 => "<0.01".into(),
        Some(n) if n > 0. => format!("{:.2}", n / 1048576.),
        _ => "—".into(),
    }
}
fn metric(ui: &mut Ui, s: String, c: Color32) {
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.label(RichText::new(s).color(c).monospace());
    });
}

fn sort_button(ui: &mut Ui, view: &mut View, key: Sort, name: &str, p: Palette) {
    let layout = if key == Sort::Name {
        Layout::left_to_right(Align::Center)
    } else {
        Layout::right_to_left(Align::Center)
    };
    ui.with_layout(layout, |ui| {
        let active = view.sort == key;
        let arrow = match (active, view.descending) {
            (false, _) => "",
            (true, true) => " ↓",
            (true, false) => " ↑",
        };
        let label = RichText::new(format!("{name}{arrow}"))
            .size(12.5)
            .color(if active { p.accent } else { p.muted });
        if ui.add(Button::new(label).frame(false)).clicked() {
            view.toggle_sort(key);
        }
    });
}

impl NodePilotApp {
    pub(super) fn footer(&mut self, ctx: &Context, p: Palette) {
        egui::TopBottomPanel::bottom("actions")
            .frame(p.panel())
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let v = &mut self.view;
                    if ui
                        .checkbox(
                            &mut v.only_selected,
                            format!("仅勾选项 ({})", v.selected.len()),
                        )
                        .changed()
                    {
                        v.sync_selection();
                    }
                    if ui
                        .add_enabled(!v.selected.is_empty(), Button::new("清空勾选"))
                        .clicked()
                    {
                        v.clear_selection();
                    }
                    if v.hidden > 0
                        && ui
                            .small_button(
                                RichText::new(format!("{} 项未纳入导出", v.hidden)).color(p.warn),
                            )
                            .on_hover_text("检查当前分类、搜索、导出条件和下载状态")
                            .clicked()
                    {
                        self.pane = Some(Pane::Filters);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let count = self.view.filtered.len();
                        let enabled = count > 0 && !self.session.running() && !self.exporting;
                        if ui
                            .add_enabled(
                                enabled,
                                primary(
                                    if self.exporting {
                                        "正在导出…"
                                    } else {
                                        "预览并导出"
                                    },
                                    p,
                                ),
                            )
                            .on_hover_text("查看重命名、导出 YAML 或启动本机订阅")
                            .clicked()
                        {
                            self.open_preview();
                        }
                        ui.add_space(6.);
                        if self.view.compiled.is_err() {
                            if ui
                                .button(RichText::new("修正筛选条件").color(p.bad))
                                .clicked()
                            {
                                self.pane = Some(Pane::Filters);
                            }
                        } else if count == 0
                            && self.view.only_selected
                            && self.view.selected.is_empty()
                        {
                            ui.label(muted("请选择节点", p));
                        } else if count == 0
                            && !self.view.visible.is_empty()
                            && !self.session.running()
                        {
                            if ui
                                .button(RichText::new("无匹配 · 调整条件").color(p.warn))
                                .clicked()
                            {
                                self.pane = Some(Pane::Filters);
                            }
                        } else {
                            ui.label(
                                RichText::new(format!("可导出  {count} 个"))
                                    .strong()
                                    .color(if count > 0 { p.ok } else { p.muted }),
                            )
                            .on_hover_text("导出范围为当前列表中同时满足导出条件与勾选条件的节点");
                        }
                        ui.separator();
                        ui.label(muted(
                            format!(
                                "显示 {} / {}",
                                self.view.visible.len(),
                                self.session.rows.len()
                            ),
                            p,
                        ));
                    });
                });
            });
    }

    fn summary(&mut self, ui: &mut Ui, p: Palette) {
        let s = &self.session;
        let running = s.running();
        let elapsed = s
            .started
            .map(|t| t.elapsed())
            .unwrap_or(s.elapsed)
            .as_secs();
        let elapsed = format!("{:02}:{:02}", elapsed / 60, elapsed % 60);
        let budget = if s.budget > 0 {
            format!(" / {}", fmt_bytes(s.budget))
        } else {
            String::new()
        };
        ui.horizontal(|ui| {
            if running {
                ui.spinner();
            }
            let title = if s.stopping() {
                "正在停止…"
            } else {
                &s.label
            };
            ui.label(RichText::new(title).size(18.).strong());
            if running && s.total > 0 {
                ui.label(RichText::new(format!("{} / {}", s.done, s.total)).color(p.accent));
            }
            ui.label(muted(elapsed, p));
            if !running {
                ui.add_sized(
                    [ui.available_width().min(220.), 22.],
                    egui::Label::new(muted(&s.source_label, p)).truncate(),
                )
                .on_hover_text(&s.source_label);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(c) = &s.cancel {
                    if ui
                        .add_enabled(
                            !s.stopping(),
                            Button::new(RichText::new("停止测速").color(p.bad)).fill(p.bad_bg),
                        )
                        .clicked()
                    {
                        c.cancel();
                    }
                } else if ui
                    .add_enabled(!self.exporting, Button::new("新建任务"))
                    .clicked()
                {
                    self.setup = true;
                }
                ui.separator();
                ui.label(
                    RichText::new(format!("测速流量  {}{budget}", fmt_bytes(s.bytes)))
                        .color(p.accent),
                )
                .on_hover_text("仅统计上传和下载正文，不含探测、协议开销及在途数据");
            });
        });
        let counts = s.stats.counts;
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 5.), egui::Sense::hover());
        ui.painter().rect_filled(rect, 3, p.border);
        if running {
            let f = (s.done as f32 / s.total.max(1) as f32).min(1.);
            if f > 0. {
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(rect.min, Vec2::new(rect.width() * f, rect.height())),
                    3,
                    p.accent,
                );
            }
        } else {
            let mut x = rect.left();
            for (n, color) in counts
                .iter()
                .skip(1)
                .zip([p.ok, p.warn, p.bad, p.accent, p.muted])
            {
                if *n == 0 {
                    continue;
                }
                let length = rect.width() * *n as f32 / counts[0].max(1) as f32;
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(x, rect.top()),
                        Vec2::new((length - 2.).max(1.), rect.height()),
                    ),
                    2,
                    color,
                );
                x += length;
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("共 {} 个节点", counts[0]));
            ui.separator();
            for (text, i, color) in [
                ("下载成功", 1, p.ok),
                ("仅延迟", 2, p.warn),
                ("失败", 3, p.bad),
                ("进行中", 4, p.accent),
                ("已取消", 5, p.muted),
            ] {
                if i <= 3 || counts[i] > 0 {
                    ui.label(
                        RichText::new(format!("● {text} {}", counts[i]))
                            .size(13.)
                            .color(color),
                    );
                }
            }
            if s.ip_enabled && counts[1] > 0 {
                ui.separator();
                ui.label(muted(
                    format!("出口 IP {}/{}", s.stats.ip_count, counts[1]),
                    p,
                ));
            }
            if counts[1] > 0 {
                ui.separator();
                ui.label(muted(
                    format!(
                        "平均 {}  ·  最快 {}",
                        fmt_speed(s.stats.mean),
                        fmt_speed(s.stats.peak)
                    ),
                    p,
                ));
            }
        });
    }

    fn toolbar(&mut self, ui: &mut Ui, p: Palette) {
        let v = &mut self.view;
        ui.horizontal_wrapped(|ui| {
            for (key, name) in [
                (Tab::All, "全部"),
                (Tab::Good, "下载成功"),
                (Tab::Skipped, "仅延迟"),
                (Tab::Failed, "失败"),
                (Tab::Pending, "进行中"),
                (Tab::Cancelled, "已取消"),
            ] {
                if key == Tab::Pending && !self.session.running()
                    || key == Tab::Cancelled && self.session.stats.counts[5] == 0
                {
                    continue;
                }
                let color = if v.tab == key { p.accent } else { p.muted };
                v.dirty |= ui
                    .selectable_value(&mut v.tab, key, RichText::new(name).color(color))
                    .changed();
            }
            ui.separator();
            v.dirty |= ui
                .add(
                    TextEdit::singleline(&mut v.query)
                        .desired_width(144.)
                        .hint_text("搜索名称或协议"),
                )
                .changed();
            if !v.query.is_empty() && ui.small_button("清除").clicked() {
                v.query.clear();
                v.dirty = true;
            }
            let text = if v.compiled.is_err() {
                RichText::new("筛选有误").color(p.bad)
            } else {
                let label = if !self.prefs.max_latency_filter.trim().is_empty()
                    && self.prefs.max_latency_filter.trim() != "0"
                {
                    format!(
                        "导出条件 · ≤ {} ms",
                        self.prefs
                            .max_latency_filter
                            .trim()
                            .chars()
                            .take(6)
                            .collect::<String>()
                    )
                } else if self.prefs.exclude_datacenter
                    || !self.prefs.include_regex.is_empty()
                    || !self.prefs.exclude_regex.is_empty()
                    || !matches!(self.prefs.min_download_filter.trim(), "" | "0")
                {
                    "导出条件 · 已设限".into()
                } else {
                    "导出条件".into()
                };
                RichText::new(label)
            };
            if ui.button(text).clicked() {
                self.pane = Some(Pane::Filters);
            }
            v.refresh(&self.session.rows);
            if ui
                .add_enabled(!v.visible.is_empty(), Button::new("勾选当前列表"))
                .on_hover_text("勾选当前分类和搜索结果，导出仍应用筛选条件")
                .clicked()
            {
                v.select_visible();
            }
            if ui
                .add_enabled(v.eligible.iter().any(|b| *b), Button::new("仅选可导出项"))
                .clicked()
            {
                v.selected.clear();
                v.selected
                    .extend(v.visible.iter().copied().filter(|&i| v.eligible[i]));
                v.only_selected = true;
                v.sync_selection();
            }
        });
    }

    pub(super) fn dashboard(&mut self, ui: &mut Ui, p: Palette) {
        self.summary(ui, p);
        ui.add_space(6.);
        self.toolbar(ui, p);
        ui.add_space(3.);
        if self.view.visible.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(muted(
                    if self.session.running() && self.session.rows.is_empty() {
                        "准备节点中…"
                    } else {
                        "此范围暂无节点，试试切换分类或清空搜索。"
                    },
                    p,
                ));
            });
            return;
        }

        let wide = ui.available_width()
            > if self.session.ip_enabled {
                1120.
            } else {
                1010.
            };
        let view = &mut self.view;
        let session = &self.session;
        let mut detail = None;
        let mut selection_changed = false;
        Frame::new()
            .fill(p.card)
            .stroke(Stroke::new(1_f32, p.border))
            .corner_radius(9)
            .inner_margin(Margin::symmetric(10, 5))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8., 4.);
                ui.spacing_mut().button_padding = Vec2::new(3., 2.);
                ui.spacing_mut().icon_width = 17.;
                let ink = if self.prefs.dark_mode {
                    Color32::from_rgb(26, 58, 76)
                } else {
                    Color32::from_rgb(213, 234, 250)
                };
                ui.visuals_mut().selection.bg_fill = ink;
                let mut table = TableBuilder::new(ui)
                    .id_salt(("nodes", wide, session.ip_enabled))
                    .striped(true)
                    .min_scrolled_height(32.)
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(Column::exact(24.))
                    .column(Column::remainder().at_least(140.).clip(true))
                    .column(Column::exact(62.))
                    .column(Column::exact(64.));
                if wide {
                    table = table.column(Column::exact(64.)).column(Column::exact(68.));
                }
                if session.ip_enabled {
                    table = table.column(Column::exact(if wide { 143. } else { 121. }));
                }
                table
                    .column(Column::exact(if wide { 152. } else { 97. }))
                    .column(Column::exact(93.))
                    .column(Column::exact(78.))
                    .column(Column::exact(72.))
                    .column(Column::exact(44.))
                    .header(30., |mut row| {
                        row.col(|ui| {
                            ui.label(muted("选", p));
                        });
                        row.col(|ui| sort_button(ui, view, Sort::Name, "节点名称", p));
                        row.col(|ui| {
                            ui.label(muted("协议", p));
                        });
                        row.col(|ui| sort_button(ui, view, Sort::Latency, "延迟", p));
                        if wide {
                            row.col(|ui| sort_button(ui, view, Sort::Jitter, "抖动", p));
                            row.col(|ui| sort_button(ui, view, Sort::Loss, "失败率", p));
                        }
                        if session.ip_enabled {
                            row.col(|ui| {
                                ui.add_space(7.);
                                ui.label(muted("出口 IP", p));
                            });
                        }
                        row.col(|ui| sort_button(ui, view, Sort::Download, "下载 MiB/s", p));
                        row.col(|ui| sort_button(ui, view, Sort::Upload, "上传 MiB/s", p));
                        row.col(|ui| {
                            ui.add_space(7.);
                            ui.label(muted("测速状态", p));
                        });
                        row.col(|ui| {
                            ui.label(muted("解锁 / 检测", p))
                                .on_hover_text("完整解锁数 / 已检测服务数");
                        });
                        row.col(|_| {});
                    })
                    .body(|body| {
                        body.rows(34., view.visible.len(), |mut row| {
                            let i = view.visible[row.index()];
                            let r = &session.rows[i];
                            let mut checked = view.selected.contains(&i);
                            row.set_selected(checked);
                            row.col(|ui| {
                                let inactive = &mut ui.visuals_mut().widgets.inactive;
                                inactive.bg_stroke = Stroke::new(1.3_f32, p.muted);
                                inactive.fg_stroke = Stroke::new(2_f32, p.accent);
                                inactive.corner_radius = CornerRadius::same(3);
                                let tip = view.exclusion(r).map_or_else(
                                    || "勾选此节点".into(),
                                    |reason| format!("可以勾选，暂不导出 · {reason}"),
                                );
                                if ui
                                    .add_sized(
                                        [23., 28.],
                                        egui::Checkbox::without_text(&mut checked),
                                    )
                                    .on_hover_text(tip)
                                    .changed()
                                {
                                    if checked {
                                        view.selected.insert(i);
                                        view.only_selected = true;
                                    } else {
                                        view.selected.remove(&i);
                                    }
                                    selection_changed = true;
                                }
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(RichText::new(&r.name).strong()).truncate(),
                                )
                                .on_hover_text(&r.name);
                            });
                            row.col(|ui| {
                                ui.add(egui::Label::new(muted(&r.proxy_type, p)).truncate())
                                    .on_hover_text(&r.proxy_type);
                            });
                            row.col(|ui| {
                                metric(
                                    ui,
                                    r.latency.map(|n| format!("{n} ms")).unwrap_or("—".into()),
                                    p.text,
                                )
                            });
                            if wide {
                                row.col(|ui| {
                                    metric(
                                        ui,
                                        r.jitter.map(|n| format!("{n} ms")).unwrap_or("—".into()),
                                        p.muted,
                                    )
                                });
                                row.col(|ui| {
                                    metric(
                                        ui,
                                        r.packet_loss
                                            .map(|n| format!("{n:.0}%"))
                                            .unwrap_or("—".into()),
                                        p.muted,
                                    )
                                });
                            }
                            if session.ip_enabled {
                                row.col(|ui| {
                                    ui.add_space(7.);
                                    if let Some(ip) = &r.ip_info {
                                        if ui
                                            .add(
                                                egui::Label::new(
                                                    RichText::new(&ip.ip).size(13.).monospace(),
                                                )
                                                .truncate()
                                                .sense(egui::Sense::click()),
                                            )
                                            .on_hover_text(format!(
                                                "{} · {}\n点击复制 IP",
                                                ip.ip, ip.label
                                            ))
                                            .clicked()
                                        {
                                            ui.ctx().copy_text(ip.ip.clone());
                                        }
                                    } else {
                                        let (msg, color) = if r.ip_error.is_some() {
                                            ("查询失败", p.warn)
                                        } else if session.running()
                                            && !r.is_failed()
                                            && r.status != "skipped"
                                        {
                                            ("待查询", p.muted)
                                        } else {
                                            ("未查询", p.muted)
                                        };
                                        ui.colored_label(color, msg)
                                            .on_hover_text(dialogs::ip_status(r, session));
                                    }
                                });
                            }
                            row.col(|ui| {
                                if wide && r.download_bps.is_some_and(|v| v > 0.) {
                                    ui.add_space(27.);
                                    let (rect, _) = ui.allocate_exact_size(
                                        Vec2::new(49., 5.),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().rect_filled(rect, 3, p.border);
                                    let width = (r.download_bps.unwrap_or_default()
                                        / session.stats.peak.max(1.))
                                        as f32;
                                    ui.painter().rect_filled(
                                        egui::Rect::from_min_size(
                                            rect.min,
                                            Vec2::new(rect.width() * width.min(1.), 5.),
                                        ),
                                        3,
                                        p.accent,
                                    );
                                }
                                metric(ui, speed(r.download_bps), p.accent);
                            });
                            row.col(|ui| metric(ui, speed(r.upload_bps), p.text));
                            row.col(|ui| {
                                ui.add_space(7.);
                                let (status, color) = status(r, p);
                                let label = ui.label(RichText::new(status).size(13.).color(color));
                                if let Some(err) = &r.error {
                                    label.on_hover_text(crate::platform::redact(err));
                                }
                            });
                            row.col(|ui| {
                                let text = r
                                    .unlock
                                    .as_ref()
                                    .map(|u| {
                                        format!(
                                            "{} / {}",
                                            u.iter().filter(|s| s.status == "unlocked").count(),
                                            u.len()
                                        )
                                    })
                                    .unwrap_or_else(|| "—".into());
                                ui.label(muted(text, p));
                            });
                            row.col(|ui| {
                                if ui
                                    .add(
                                        Button::new(RichText::new("详情").color(p.accent))
                                            .frame(false),
                                    )
                                    .clicked()
                                {
                                    detail = Some(i);
                                }
                            });
                        })
                    });
            });
        if selection_changed {
            view.sync_selection();
        }
        if let Some(i) = detail {
            self.pane = Some(Pane::Detail(i));
        }
    }
}
