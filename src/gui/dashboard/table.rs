//! Responsive, virtualized node table. The original row index identifies a
//! node across sorting, filtering, right-click menus and background updates.
use super::*;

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

fn ip_cell(ui: &mut Ui, session: &Session, i: usize, redundant: bool, p: Palette) {
    let r = &session.rows[i];
    ui.add_space(7.);
    if let Some(ip) = &r.ip_info {
        if ui
            .add(
                egui::Label::new(
                    RichText::new(&ip.ip)
                        .size(13.)
                        .monospace()
                        .color(if redundant { p.warn } else { p.text }),
                )
                .truncate()
                .sense(egui::Sense::click()),
            )
            .on_hover_text(format!(
                "{} · {}\n{}点击复制 IP",
                ip.ip,
                ip.label,
                if redundant {
                    "同 IP 已有更快节点，本项不导出。"
                } else {
                    ""
                }
            ))
            .clicked()
        {
            ui.ctx().copy_text(ip.ip.clone());
        }
    } else {
        let (msg, color) = if r.ip_error.is_some() {
            ("查询失败", p.warn)
        } else if session.running()
            && session.retest.is_none_or(|id| id == i)
            && !r.is_failed()
            && r.status != "skipped"
        {
            ("待查询", p.muted)
        } else {
            ("未查询", p.muted)
        };
        ui.colored_label(color, msg)
            .on_hover_text(crate::platform::redact(dialogs::ip_status(r, session)));
    }
}

impl NodePilotApp {
    pub(super) fn results_table(&mut self, ui: &mut Ui, p: Palette) {
        let session = &self.session;
        let cfg = session.parameters.as_ref().map(|p| &p.config);
        let native = cfg.is_some_and(|c| c.compare_native);
        let upload = cfg.is_some_and(|c| c.upload_enabled);
        let services = cfg.is_some_and(|c| c.unlock_enabled);
        let unit = self.prefs.unit;
        let speed = |v: Option<f64>| v.map(|n| unit.format(n)).unwrap_or_else(|| "—".into());
        let retest_enabled = self.can_retest();
        let mut retest = None;
        // Prioritize configured measurements. The detail pane always includes
        // protocol, jitter and failure rate when their columns do not fit.
        let extra = ui.available_width()
            - 520.
            - if native { 72. } else { 0. }
            - if session.ip_enabled { 126. } else { 0. }
            - if upload { 94. } else { 0. }
            - if services { 72. } else { 0. };
        let protocol = extra >= 75.;
        let wide = extra >= 235.;
        let download_width = if wide { 155. } else { 126. };
        let view = &mut self.view;
        let mut detail = None;
        let mut selection_changed = false;
        Frame::new()
            .fill(p.card)
            .stroke(Stroke::new(1_f32, p.border))
            .corner_radius(9)
            .inner_margin(Margin::symmetric(10, 5))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6., 4.);
                ui.spacing_mut().button_padding = Vec2::new(3., 2.);
                ui.spacing_mut().icon_width = 17.;
                ui.spacing_mut().scroll = egui::style::ScrollStyle::thin();
                ui.style_mut().interaction.selectable_labels = false;
                let ink = if self.prefs.dark_mode {
                    Color32::from_rgb(26, 58, 76)
                } else {
                    Color32::from_rgb(213, 234, 250)
                };
                ui.visuals_mut().selection.bg_fill = ink;
                let mut table = TableBuilder::new(ui)
                    .id_salt((
                        "nodes",
                        wide,
                        protocol,
                        native,
                        upload,
                        services,
                        session.ip_enabled,
                    ))
                    .sense(egui::Sense::click())
                    .striped(true)
                    .min_scrolled_height(32.)
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(Column::exact(24.))
                    .column(Column::remainder().at_least(88.).clip(true));
                if protocol {
                    table = table.column(Column::exact(56.));
                }
                table = table.column(Column::exact(66.));
                if native {
                    table = table.column(Column::exact(66.));
                }
                if wide {
                    table = table.column(Column::exact(64.)).column(Column::exact(68.));
                }
                if session.ip_enabled {
                    table = table.column(Column::exact(if wide { 143. } else { 121. }));
                }
                table = table.column(Column::exact(download_width));
                if upload {
                    table = table.column(Column::exact(88.));
                }
                table = table.column(Column::exact(76.));
                if services {
                    table = table.column(Column::exact(66.));
                }
                table
                    .column(Column::exact(42.))
                    .header(30., |mut row| {
                        row.col(|ui| {
                            ui.label(muted("选", p));
                        });
                        row.col(|ui| sort_button(ui, view, Sort::Name, "节点名称", p));
                        if protocol {
                            row.col(|ui| {
                                ui.label(muted("协议", p));
                            });
                        }
                        row.col(|ui| {
                            sort_button(
                                ui,
                                view,
                                Sort::Latency,
                                if native { "HTTP" } else { "延迟" },
                                p,
                            )
                        });
                        if native {
                            row.col(|ui| sort_button(ui, view, Sort::Native, "内核", p));
                        }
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
                        row.col(|ui| {
                            sort_button(
                                ui,
                                view,
                                Sort::Download,
                                &format!("下载 {}", unit.label()),
                                p,
                            )
                        });
                        if upload {
                            row.col(|ui| {
                                sort_button(
                                    ui,
                                    view,
                                    Sort::Upload,
                                    &format!("上传 {}", unit.label()),
                                    p,
                                )
                            });
                        }
                        row.col(|ui| {
                            ui.add_space(7.);
                            ui.label(muted("测速状态", p));
                        });
                        if services {
                            row.col(|ui| {
                                ui.label(muted("解锁 / 检测", p))
                                    .on_hover_text("完整解锁数 / 已检测服务数");
                            });
                        }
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
                                let tip = if view.redundant.contains(&i) {
                                    "同一出口 IP 已保留下载更快的节点".into()
                                } else {
                                    view.exclusion(r).map_or_else(
                                        || "勾选此节点".into(),
                                        |reason| format!("可以勾选，暂不导出 · {reason}"),
                                    )
                                };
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
                                .on_hover_text(format!(
                                    "{} · {}\n右键查看详情或单独复测",
                                    r.name, r.proxy_type
                                ));
                            });
                            if protocol {
                                row.col(|ui| {
                                    ui.add(egui::Label::new(muted(&r.proxy_type, p)).truncate())
                                        .on_hover_text(&r.proxy_type);
                                });
                            }
                            row.col(|ui| {
                                metric(
                                    ui,
                                    r.latency.map(|n| format!("{n} ms")).unwrap_or("—".into()),
                                    p.text,
                                )
                            });
                            if native {
                                row.col(|ui| {
                                    if let Some(reason) = &r.native_error {
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                ui.colored_label(p.warn, "未测得")
                                                    .on_hover_text(crate::platform::redact(reason));
                                            },
                                        );
                                    } else {
                                        metric(
                                            ui,
                                            r.native_latency
                                                .map(|v| format!("{v} ms"))
                                                .unwrap_or_else(|| "—".into()),
                                            p.muted,
                                        );
                                    }
                                });
                            }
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
                                    ip_cell(ui, session, i, view.redundant.contains(&i), p)
                                });
                            }
                            row.col(|ui| {
                                ui.add_space(5.);
                                curve::draw(
                                    ui,
                                    r,
                                    &self.prefs,
                                    p,
                                    Vec2::new(download_width - 78., 24.),
                                );
                                let rate = if r.status == "download" {
                                    live_speed(r)
                                } else {
                                    r.download_bps
                                };
                                metric(ui, speed(rate), p.accent);
                            });
                            if upload {
                                row.col(|ui| metric(ui, speed(r.upload_bps), p.text));
                            }
                            row.col(|ui| {
                                ui.add_space(7.);
                                let (status, color) = status(r, p);
                                let label = ui.label(RichText::new(status).size(13.).color(color));
                                if let Some(err) = &r.error {
                                    label.on_hover_text(crate::platform::redact(err));
                                }
                            });
                            if services {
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
                            }
                            row.col(|ui| {
                                if ui
                                    .add(
                                        Button::new(RichText::new("详情").color(p.accent))
                                            .frame(false),
                                    )
                                    .on_hover_text("查看速度曲线、检测详情和复测入口")
                                    .clicked()
                                {
                                    detail = Some(i);
                                }
                            });
                            let mut response = row.response();
                            response.id = egui::Id::new(("node_actions", i));
                            response.context_menu(|ui| {
                                ui.set_max_width(240.);
                                ui.add(egui::Label::new(muted(&r.name, p)).truncate());
                                ui.separator();
                                if ui.button("节点详情").clicked() {
                                    detail = Some(i);
                                    ui.close_menu();
                                }
                                if ui
                                    .add_enabled(retest_enabled, Button::new("复测此节点"))
                                    .clicked()
                                {
                                    retest = Some(i);
                                    ui.close_menu();
                                }
                            });
                        })
                    });
            });
        if selection_changed {
            view.sync_selection(&session.rows);
        }
        if let Some(i) = retest {
            self.request_retest = Some(i);
        }
        if let Some(i) = detail {
            self.pane = Some(Pane::Detail(i));
        }
    }
}
