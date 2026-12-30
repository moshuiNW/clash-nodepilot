use super::setup::section;
use super::*;

fn unlock_text(key: &str, p: Palette) -> (&'static str, Color32) {
    match key {
        "unlocked" => ("完整解锁", p.ok),
        "originals_only" => ("仅自制内容", p.warn),
        "web_only" => ("仅网页", p.warn),
        "app_only" => ("仅应用", p.warn),
        "reachable" => ("页面可达", p.accent),
        "blocked" => ("受限", p.bad),
        "challenge" => ("需验证", p.warn),
        "timeout" => ("超时", p.warn),
        "failed" => ("失败", p.bad),
        _ => ("未确认", p.muted),
    }
}

pub(super) fn ip_status<'a>(r: &'a NodeResult, session: &Session) -> &'a str {
    if !session.ip_enabled {
        return "未启用 IP 检测";
    }
    if let Some(error) = &r.ip_error {
        return error;
    }
    if r.is_failed() || r.status == "skipped" {
        return "未获得下载样本，已跳过 IP 查询";
    }
    if session.stopping() || !session.running() {
        return "任务已结束，未完成 IP 查询";
    }
    "等待出口 IP 检测"
}

impl NodePilotApp {
    pub(super) fn dialog(&mut self, ctx: &Context, p: Palette) {
        let Some(pane) = self.pane else { return };
        let (title, id) = match pane {
            Pane::Logs => ("任务日志", "logs"),
            Pane::Settings => ("测速设置", "settings"),
            Pane::Parameters => ("本次测速参数", "parameters"),
            Pane::Filters => ("导出条件", "filters"),
            Pane::Preview => ("导出预览", "preview"),
            Pane::Detail(_) => ("节点详情", "detail"),
        };
        let mut close = false;
        let height = ctx.screen_rect().height();
        let footer = matches!(pane, Pane::Settings | Pane::Filters | Pane::Preview);
        let area = egui::Modal::default_area(id.into()).default_size(Vec2::new(688., height - 32.));
        let response = egui::Modal::new(id.into())
            .area(area)
            .frame(card(p))
            .show(ctx, |ui| {
                ui.set_max_height(height - 76.);
                if height < 680. {
                    ui.spacing_mut().item_spacing.y = 4.;
                }
                ui.set_width((ctx.screen_rect().width() - 100.).min(650.));
                ui.horizontal(|ui| {
                    ui.heading(title);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("关闭").clicked() {
                            close = true;
                        }
                        if pane == Pane::Logs && ui.button("清空日志").clicked() {
                            self.logs.clear();
                        }
                    });
                });
                ui.separator();
                ScrollArea::vertical()
                    .id_salt(id)
                    .max_height(height - if footer { 196. } else { 130. })
                    .auto_shrink([false, true])
                    .stick_to_bottom(pane == Pane::Logs)
                    .show(ui, |ui| match pane {
                        Pane::Logs => {
                            if self.logs.is_empty() {
                                ui.label(muted("暂无日志", p));
                            }
                            for line in &self.logs {
                                ui.label(RichText::new(line).monospace());
                            }
                        }
                        Pane::Settings => self.settings(ui, p),
                        Pane::Parameters => {
                            if let Some(params) = &self.session.parameters {
                                params.details(ui, p);
                            }
                        }
                        Pane::Detail(i) => self.details(ui, p, i),
                        Pane::Filters => self.filters(ui, p),
                        Pane::Preview => self.preview_ui(ui, p),
                    });
                if pane == Pane::Preview {
                    ui.separator();
                    self.preview_actions(ui, p);
                } else if footer {
                    ui.separator();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(primary("完成", p)).clicked() {
                            close = true;
                        }
                        ui.label(muted("改动即时生效", p));
                    });
                }
            });
        if close || response.should_close() {
            self.preview = None;
            self.pane = None;
        }
    }

    fn details(&self, ui: &mut Ui, p: Palette, i: usize) {
        let Some(row) = self.session.rows.get(i) else {
            return;
        };
        ui.label(RichText::new(&row.name).strong().size(17.));
        let (text, col) = dashboard::status(row, p);
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(col, text);
            ui.label(muted(format!("{} · {}", row.proxy_type, row.origin), p));
        });
        if let Some(reason) = &row.error {
            ui.colored_label(p.warn, crate::platform::redact(reason));
        }
        if let Some(time) = row
            .tested_at
            .and_then(chrono::DateTime::from_timestamp_millis)
        {
            let local = time.with_timezone(&chrono::Local);
            ui.label(muted(
                format!("最近检测  {}", local.format("%Y-%m-%d %H:%M:%S")),
                p,
            ));
        }
        section(ui, "传输记录", p);
        ui.horizontal_wrapped(|ui| {
            let ms = |n: Option<u64>| n.map(|v| format!("{v} ms")).unwrap_or_else(|| "—".into());
            ui.label(format!("延迟  {}", ms(row.latency)));
            ui.separator();
            ui.label(format!("抖动  {}", ms(row.jitter)));
            ui.separator();
            ui.label(format!(
                "HTTP 探测失败率  {}",
                row.packet_loss
                    .map(|v| format!("{v:.1}%"))
                    .unwrap_or_else(|| "—".into())
            ));
        });
        for (direction, speed, size) in [
            ("下载", row.download_bps, row.download_bytes),
            ("上传", row.upload_bps, row.upload_bytes),
        ] {
            ui.horizontal(|ui| {
                ui.label(direction);
                ui.strong(speed.map(fmt_speed).unwrap_or_else(|| "未测得速度".into()));
                ui.label(muted(format!("传输 {}", fmt_bytes(size)), p));
            });
        }
        section(ui, "出口 IP", p);
        if let Some(ip) = &row.ip_info {
            ui.horizontal_wrapped(|ui| {
                ui.strong(&ip.ip);
                if ui.small_button("复制 IP").clicked() {
                    ui.ctx().copy_text(ip.ip.clone());
                }
                if let Some(country) = &ip.country {
                    ui.label(country);
                }
                if let Some(org) = &ip.asn_org {
                    ui.label(org);
                }
            });
            ui.label(muted(&ip.label, p));
            if let Some(reason) = &ip.fallback_reason {
                ui.label(muted(
                    format!("地址来自备用查询，主查询未取得地址（{reason}）"),
                    p,
                ));
            }
        } else {
            ui.label(muted(ip_status(row, &self.session), p));
        }
        section(ui, "服务检测", p);
        if let Some(checks) = row.unlock.as_ref().filter(|v| !v.is_empty()) {
            for check in checks {
                let (label, color) = unlock_text(&check.status, p);
                ui.horizontal_wrapped(|ui| {
                    ui.strong(&check.name);
                    ui.colored_label(color, label);
                    if let Some(region) = &check.region {
                        ui.label(region);
                    }
                    ui.label(muted(crate::platform::redact(&check.detail), p));
                });
            }
        } else {
            ui.label(muted(
                if self
                    .session
                    .parameters
                    .as_ref()
                    .is_some_and(|v| v.config.unlock_enabled)
                {
                    "尚无服务检测结果"
                } else {
                    "本次未启用服务检测"
                },
                p,
            ));
        }
    }

    fn filters(&mut self, ui: &mut Ui, p: Palette) {
        ui.label(muted(
            "导出取当前分类、搜索及下列条件的交集。数值留空或设为 0 表示不限。",
            p,
        ));
        let mut reasons = std::collections::BTreeMap::new();
        for &i in &self.view.visible {
            if let Some(reason) = self.view.exclusion(&self.session.rows[i]) {
                *reasons.entry(reason).or_insert(0) += 1;
            }
        }
        if !reasons.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for (reason, num) in reasons {
                    ui.colored_label(p.warn, format!("{reason} · {num} 个"));
                }
            });
        }
        let prefs = &mut self.prefs;
        let mut changed = false;
        egui::Grid::new("filter_form")
            .spacing([18., 10.])
            .show(ui, |ui| {
                for (label, value, hint) in [
                    ("最大延迟 (ms)", &mut prefs.max_latency_filter, "不限"),
                    ("最低下载 (MiB/s)", &mut prefs.min_download_filter, "不限"),
                    ("名称包含（正则）", &mut prefs.include_regex, "香港|HK"),
                    ("名称排除（正则）", &mut prefs.exclude_regex, "流量|到期"),
                ] {
                    ui.label(label);
                    changed |= ui
                        .add(
                            TextEdit::singleline(value)
                                .hint_text(hint)
                                .desired_width(280.),
                        )
                        .changed();
                    ui.end_row();
                }
            });
        changed |= ui
            .checkbox(&mut prefs.include_skipped, "允许仅测延迟、跳过下载的节点")
            .changed();
        changed |= ui
            .checkbox(
                &mut prefs.exclude_datacenter,
                "排除机房、代理、VPN 和 IP 检测未知的节点",
            )
            .changed();
        if prefs.exclude_datacenter && !self.session.ip_enabled {
            ui.colored_label(p.warn, "本次未启用 IP 检测，启用此条件会排除全部节点。");
        }
        if ui.button("清除导出限制").clicked() {
            prefs.max_latency_filter.clear();
            prefs.min_download_filter.clear();
            prefs.include_regex.clear();
            prefs.exclude_regex.clear();
            prefs.include_skipped = false;
            prefs.exclude_datacenter = false;
            changed = true;
        }
        if changed {
            self.view.recompile(prefs);
            self.view.refresh(&self.session.rows);
        }
        if let Err(error) = &self.view.compiled {
            ui.colored_label(p.bad, error);
        } else {
            ui.colored_label(
                p.ok,
                format!("符合全部条件的节点  {} 个", self.view.filtered.len()),
            );
        }
    }

    fn preview_ui(&mut self, ui: &mut Ui, p: Palette) {
        let Some(preview) = self.preview.as_mut() else {
            return;
        };
        let prefs = &mut self.prefs;
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            changed |= ui.checkbox(&mut prefs.proxies_only, "仅 proxies").changed();
            changed |= ui.checkbox(&mut prefs.rename, "重命名节点").changed();
            ui.checkbox(&mut prefs.validate_core, "发布前执行 Mihomo 校验");
        });
        if !prefs.proxies_only {
            ui.horizontal_wrapped(|ui| {
                ui.label("主策略组");
                changed |= ui
                    .add(TextEdit::singleline(&mut prefs.group_name).desired_width(180.))
                    .changed();
                changed |= ui
                    .checkbox(&mut prefs.include_auto_groups, "自动与故障转移组")
                    .changed();
                ui.checkbox(&mut prefs.keep_original_rules, "保留规则");
            });
        }
        if prefs.rename {
            ui.horizontal(|ui| {
                ui.label("命名模板");
                let hint = concat!(
                    "{{.Name}} {{.Flag}} {{.CountryCode}} {{.Index}} {{.Speed}} ",
                    "{{.UploadSpeed}} {{.LatencyMs}} {{.Unlock}} {{.IpType}} {{.ExitIP}}"
                );
                changed |= ui
                    .add(
                        TextEdit::singleline(&mut prefs.rename_template)
                            .hint_text("默认按地区、序号和速度命名")
                            .desired_width(f32::INFINITY),
                    )
                    .on_hover_text(hint)
                    .changed();
            });
        }
        if changed {
            preview.names =
                export_names(&preview.items, &prefs.export_options(&self.session.source))
                    .map_err(|e| e.to_string());
        }
        section(ui, &format!("将导出 {} 个节点", preview.items.len()), p);
        match &preview.names {
            Ok(names) => {
                let spacing = ui.spacing().item_spacing.y;
                let shown = if ui.ctx().screen_rect().height() < 680. {
                    3.
                } else {
                    5.
                };
                ScrollArea::vertical()
                    .id_salt("names")
                    .max_height(shown * (26. + spacing) - spacing)
                    .scroll_bar_visibility(
                        egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                    )
                    .show_rows(ui, 26., names.len(), |ui, range| {
                        for i in range {
                            ui.horizontal(|ui| {
                                ui.label(muted(format!("{:>3}", i + 1), p));
                                ui.add(egui::Label::new(&names[i]).truncate())
                                    .on_hover_text(format!(
                                        "原名  {}\n输出  {}",
                                        preview.items[i].name, names[i]
                                    ));
                            });
                        }
                    });
            }
            Err(msg) => {
                ui.colored_label(p.bad, msg);
            }
        }
        section(ui, "导出位置", p);
        let mut pick = false;
        ui.horizontal(|ui| {
            self.custom_output |= ui
                .add(
                    TextEdit::singleline(&mut self.output)
                        .desired_width((ui.available_width() - 100.).max(150.)),
                )
                .changed();
            pick = ui.button("另存为").clicked();
        });
        let path = PathBuf::from(self.output.trim());

        if !prefs.validate_core {
            ui.colored_label(p.warn, "已关闭内核校验，文件及本机订阅仅执行结构检查。");
        } else if self.core.is_none() {
            ui.colored_label(p.bad, "请先选择有效内核。");
        }
        if path.is_file() {
            ui.colored_label(p.warn, "目标文件已存在，导出将替换其内容。");
        }
        if pick {
            self.pick(ui.ctx(), Pick::Output);
        }
    }

    fn preview_actions(&mut self, ui: &mut Ui, p: Palette) {
        let Some(preview) = self.preview.as_ref() else {
            return;
        };
        let prefs = &self.prefs;
        let valid = preview.names.is_ok() && (!prefs.validate_core || self.core.is_some());
        let path = PathBuf::from(self.output.trim());
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    valid && !self.output.trim().is_empty() && !path.is_dir(),
                    primary(
                        if prefs.validate_core {
                            "校验并导出 YAML"
                        } else {
                            "导出 YAML"
                        },
                        p,
                    ),
                )
                .clicked()
            {
                action = Some(false);
            }
            if ui
                .add_enabled(valid, Button::new("启动本机订阅"))
                .on_hover_text("仅监听本机，自动复制新链接并停止旧订阅")
                .clicked()
            {
                action = Some(true);
            }
            ui.label(muted("文件与订阅使用同一份节点列表", p));
        });
        if let Some(serve) = action {
            self.export(ui.ctx(), serve);
        }
    }
}
