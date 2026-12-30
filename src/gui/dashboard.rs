pub(super) mod curve;
mod table;
use super::*;

pub(super) fn status(row: &NodeResult, p: Palette) -> (&'static str, Color32) {
    match row.status.as_str() {
        "pending" => ("等待", p.muted),
        "testing" => ("探测延迟", p.accent),
        "latency-done" => ("等待下载", p.muted),
        "download" => ("下载中", p.accent),
        "upload" => ("上传中", p.accent),
        "skipped" => (skip_reason(row), p.warn),
        "aborted" => ("已取消", p.muted),
        _ if row.is_failed() => ("失败", p.bad),
        _ if row.is_usable() => ("下载成功", p.ok),
        _ => ("未完成", p.muted),
    }
}

/// Curves are concatenated in source order. During a new source's warmup
/// the last sample still belongs to the previous source.
pub(super) fn live_speed(row: &NodeResult) -> Option<f64> {
    if row.status != "download"
        || row.source_samples.last().is_some_and(|s| {
            s.bps.is_none()
                && s.error.is_none()
                && (s.bytes <= s.warmup_bytes || s.transfer_ms < 250.)
        })
    {
        return None;
    }
    row.curve_bps.last().copied()
}

fn skip_reason(row: &NodeResult) -> &'static str {
    let reason = row.error.as_deref().unwrap_or_default();
    if reason.contains("早停") || reason.contains("提前停止") {
        "达标早停"
    } else if reason.contains("延迟") {
        "延迟超限"
    } else if reason.contains("流量") || reason.contains("额度") {
        "流量受限"
    } else {
        "跳过下载"
    }
}

fn node_counts(ui: &mut Ui, session: &Session, p: Palette) {
    let imports = session.imports;
    let total = session.rows.len();
    let original = imports.original.max(imports.parsed).max(total);
    let label = if original > total {
        format!("列表 {total} / 原始 {original}")
    } else {
        format!("共 {total} 个节点")
    };
    ui.menu_button(format!("{label} ▾"), |ui| {
        ui.strong("节点统计");
        ui.separator();
        for (name, count) in [
            ("原始节点条目", original),
            ("Provider 过滤", imports.provider_filtered),
            (
                "无效或不可测",
                original.saturating_sub(imports.provider_filtered + imports.parsed.max(total)),
            ),
            ("解析成功", imports.parsed.max(total)),
            ("重复连接配置", imports.duplicates),
            ("超出数量上限", imports.limited),
            ("列表节点", total),
            ("内核端口不可用", imports.unavailable),
        ] {
            ui.label(format!("{name}    {count}"));
        }
        if session.stats.counts[Tab::Skipped as usize] > 0 {
            ui.separator();
            ui.label(muted("已测延迟，跳过下载", p));
            let mut skipped = std::collections::BTreeMap::new();
            for row in session.rows.iter().filter(|r| r.status == "skipped") {
                *skipped.entry(skip_reason(row)).or_insert(0usize) += 1;
            }
            for (reason, count) in skipped {
                ui.colored_label(p.warn, format!("{reason}    {count}"));
            }
        }
    })
    .response
    .on_hover_text("查看解析、去重、数量限制和跳过原因");
}

impl NodePilotApp {
    pub(super) fn can_retest(&self) -> bool {
        !self.session.running() && !self.exporting && !self.checking && !self.closing
    }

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
                        v.sync_selection(&self.session.rows);
                    }
                    if ui
                        .add_enabled(!v.selected.is_empty(), Button::new("清空勾选"))
                        .clicked()
                    {
                        v.clear_selection(&self.session.rows);
                    }
                    if v.hidden > 0
                        && ui
                            .small_button(
                                RichText::new(format!("{} 项未纳入导出", v.hidden)).color(p.warn),
                            )
                            .on_hover_text("查看分类、搜索、下载状态、导出限制和同 IP 去重情况")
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
                        if !self.view.redundant.is_empty() {
                            ui.label(muted(
                                format!("同 IP 去除 {}", self.view.redundant.len()),
                                p,
                            ))
                            .on_hover_text(
                                "符合条件的同一出口 IP 只导出下载最快的节点，列表保留全部结果",
                            );
                        }
                        if ui.available_width() > 145. {
                            ui.separator();
                            ui.label(muted(
                                format!(
                                    "显示 {} / {}",
                                    self.view.visible.len(),
                                    self.session.rows.len()
                                ),
                                p,
                            ));
                        }
                    });
                });
            });
    }

    fn summary(&mut self, ui: &mut Ui, p: Palette) {
        let s = &self.session;
        let running = s.running();
        let elapsed = s
            .started
            .map(|t| s.prior_elapsed.saturating_add(t.elapsed()))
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
            if let Some(row) = s.stats.live.filter(|_| running).and_then(|i| s.rows.get(i)) {
                let space = (ui.available_width() - 454.).min(300.);
                if space > 166. {
                    if space >= 222. {
                        ui.add_sized(
                            [space - 172., 24.],
                            egui::Label::new(muted(&row.name, p)).truncate(),
                        )
                        .on_hover_text(&row.name);
                    }
                    curve::draw(ui, row, &self.prefs, p, Vec2::new(58., 23.));
                    if let Some(speed) = live_speed(row) {
                        ui.colored_label(p.accent, self.prefs.unit.speed(speed));
                    }
                }
            } else if !running {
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
                self.prefs.unit.picker(ui);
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
            node_counts(ui, s, p);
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
                        self.prefs.unit.speed(s.stats.mean),
                        self.prefs.unit.speed(s.stats.peak)
                    ),
                    p,
                ));
            }
        });
    }

    fn toolbar(&mut self, ui: &mut Ui, p: Palette) {
        let v = &mut self.view;
        if v.tab == Tab::Cancelled && self.session.stats.counts[Tab::Cancelled as usize] == 0 {
            v.tab = Tab::All;
            v.dirty = true;
        }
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
                } else if self.prefs.fastest_per_ip
                    || self.prefs.exclude_datacenter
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
                v.select_visible(&self.session.rows);
            }
            if ui
                .add_enabled(v.has_eligible, Button::new("仅选可导出项"))
                .clicked()
            {
                v.select_exportable(&self.session.rows);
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

        self.results_table(ui, p);
    }
}
