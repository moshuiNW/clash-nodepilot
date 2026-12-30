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

/// A source may include signed paths, URL credentials or query parameters.
/// Display the parsed host only. Never echo invalid URLs in the fallback.
fn source_host(raw: &str) -> String {
    url::Url::parse(raw)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "自定义源".into())
}

fn left_cell(ui: &mut Ui, width: f32, label: egui::Label) -> egui::Response {
    ui.allocate_ui_with_layout(
        Vec2::new(width, 24.),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.add(label.truncate())
        },
    )
    .inner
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
                ui.spacing_mut().scroll = egui::style::ScrollStyle::thin();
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
                        if let Pane::Detail(i) = pane {
                            let enabled = self.can_retest();
                            if ui
                                .add_enabled(
                                    enabled,
                                    Button::new(RichText::new("复测此节点").color(p.accent)),
                                )
                                .clicked()
                            {
                                self.request_retest = Some(i);
                                close = true;
                            }
                        }
                        if pane == Pane::Logs && ui.button("清空日志").clicked() {
                            self.logs.clear();
                        }
                    });
                });
                ui.separator();
                ScrollArea::vertical()
                    .id_salt((id, if let Pane::Detail(i) = pane { i } else { 0 }))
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
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(primary("完成", p)).clicked() {
                                close = true;
                            }
                            ui.label(muted("改动即时生效", p));
                        });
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
        let cfg = self.session.parameters.as_ref().map(|p| &p.config);
        let (text, col) = dashboard::status(row, p);
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(col, text);
            ui.add(egui::Label::new(RichText::new(&row.name).strong().size(17.)).truncate())
                .on_hover_text(&row.name);
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(muted(
                format!(
                    "{} · {}",
                    row.proxy_type,
                    crate::platform::redact(&row.origin)
                ),
                p,
            ));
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
        });
        if let Some(reason) = &row.error {
            ui.colored_label(p.warn, crate::platform::redact(reason));
        }
        ui.horizontal_wrapped(|ui| {
            let ms = |n: Option<u64>| n.map(|v| format!("{v} ms")).unwrap_or_else(|| "—".into());
            ui.label(format!("HTTP 延迟  {}", ms(row.latency)))
                .on_hover_text("采用 HTTP 探测延迟进行筛选");
            if cfg.is_some_and(|c| c.compare_native)
                || row.native_latency.is_some()
                || row.native_error.is_some()
            {
                ui.separator();
                ui.label(format!("内核延迟  {}", ms(row.native_latency)));
            }
            ui.separator();
            ui.label(format!("抖动  {}", ms(row.jitter)));
            ui.separator();
            ui.label(format!(
                "HTTP 失败率  {}",
                row.packet_loss
                    .map(|v| format!("{v:.1}%"))
                    .unwrap_or_else(|| "—".into())
            ));
        });
        if let Some(error) = &row.native_error {
            ui.colored_label(
                p.warn,
                format!("内核延迟未测得 · {}", crate::platform::redact(error)),
            );
        }
        self.transfers(ui, row, p);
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
                    format!(
                        "地址来自备用查询，主查询未取得地址（{}）",
                        crate::platform::redact(reason)
                    ),
                    p,
                ));
            }
        } else {
            ui.label(muted(
                crate::platform::redact(ip_status(row, &self.session)),
                p,
            ));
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

    fn transfers(&self, ui: &mut Ui, row: &NodeResult, p: Palette) {
        let cfg = self.session.parameters.as_ref().map(|p| &p.config);
        let unit = self.prefs.unit;
        let speed = |v: Option<f64>| v.map(|v| unit.speed(v)).unwrap_or_else(|| "—".into());
        let live = row.status == "download";
        let multi = cfg.is_some_and(|c| c.multi_source);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            let (title, value) = if live {
                ("实时下载", dashboard::live_speed(row))
            } else if multi {
                ("下载中位数", row.download_bps)
            } else {
                ("下载", row.download_bps)
            };
            ui.colored_label(
                p.accent,
                RichText::new(format!("{title}  {}", speed(value))).strong(),
            );
            ui.separator();
            ui.label(format!("峰值  {}", speed(row.peak_bps)))
                .on_hover_text("有效采样窗口的最高下载速度");
            ui.separator();
            ui.colored_label(p.ok, format!("稳定值  {}", speed(row.stable_bps)))
                .on_hover_text("有效窗口下载速度的中位数");
        });
        if !row.curve_bps.is_empty() {
            let height = if ui.ctx().screen_rect().height() < 680. {
                66.
            } else {
                92.
            };
            let size = Vec2::new(ui.available_width(), height);
            dashboard::curve::draw(ui, row, &self.prefs, p, size);
            ui.label(muted(
                "每个采样窗口约 250 ms，按测速源顺序排列。绿线标记稳定值。",
                p,
            ));
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(muted(
                format!("累计下载 {}", fmt_bytes(row.download_bytes)),
                p,
            ));
            if cfg.is_some_and(|c| c.upload_enabled) || row.upload_bytes > 0 {
                ui.separator();
                ui.label(format!("上传  {}", speed(row.upload_bps)));
                ui.label(muted(
                    format!("累计上传 {}", fmt_bytes(row.upload_bytes)),
                    p,
                ));
            }
        });
        if row.source_samples.is_empty() {
            return;
        }
        let warmup = cfg.map_or(0, |c| c.download_warmup_ms);
        let title = if multi {
            "下载源明细 · 取有效源速度的中位数"
        } else {
            "下载源明细"
        };
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(p.accent, title);
            if warmup > 0 {
                ui.label(muted(format!("每源最多预热 {warmup} ms"), p));
            }
        });
        if !live
            && row
                .source_samples
                .iter()
                .any(|s| s.bps.is_some() && s.transfer_ms < 1000.)
        {
            ui.colored_label(
                p.warn,
                "部分来源采样不足 1 秒，速度易波动。可检查下载上限或更换测速源。",
            );
        }
        for (i, sample) in row.source_samples.iter().enumerate() {
            ui.horizontal(|ui| {
                let host = source_host(&sample.url);
                left_cell(ui, 185., egui::Label::new(format!("{}  {host}", i + 1)))
                    .on_hover_text(host);
                ui.add_sized(
                    [110., 24.],
                    egui::Label::new(RichText::new(speed(sample.bps)).strong()).truncate(),
                );
                ui.label(muted(
                    format!("传输 {:.2} s", sample.transfer_ms / 1000.),
                    p,
                ));
                ui.label(muted(format!("共 {}", fmt_bytes(sample.bytes)), p));
                if sample.warmup_bytes > 0 {
                    ui.label(muted(
                        format!("含预热 {}", fmt_bytes(sample.warmup_bytes)),
                        p,
                    ));
                }
            });
            if let Some(reason) = &sample.error {
                ui.colored_label(p.warn, crate::platform::redact(reason));
            }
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
        for (label, value, hint) in [
            ("最大 HTTP 延迟 (ms)", &mut prefs.max_latency_filter, "不限"),
            ("最低下载 (MiB/s)", &mut prefs.min_download_filter, "不限"),
            ("名称包含（正则）", &mut prefs.include_regex, "香港|HK"),
            ("名称排除（正则）", &mut prefs.exclude_regex, "流量|到期"),
        ] {
            ui.horizontal(|ui| {
                left_cell(ui, 154., egui::Label::new(label));
                changed |= ui
                    .add(
                        TextEdit::singleline(value)
                            .hint_text(hint)
                            .desired_width(f32::INFINITY),
                    )
                    .changed();
            });
        }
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
        changed |= ui
            .checkbox(
                &mut prefs.fastest_per_ip,
                "同一出口 IP 只导出下载最快的节点",
            )
            .changed();
        if prefs.fastest_per_ip {
            if !self.session.ip_enabled {
                ui.colored_label(p.warn, "未启用出口 IP 检测，未知 IP 节点将分别保留。");
            } else {
                ui.label(muted(
                    "先筛选和勾选，再按 IP 去重。未知 IP 各自保留，原始列表不变。",
                    p,
                ));
            }
        }
        if ui.button("清除导出限制").clicked() {
            prefs.max_latency_filter.clear();
            prefs.min_download_filter.clear();
            prefs.include_regex.clear();
            prefs.exclude_regex.clear();
            prefs.include_skipped = false;
            prefs.exclude_datacenter = false;
            prefs.fastest_per_ip = false;
            changed = true;
        }
        if changed {
            self.view.recompile(prefs);
            self.view.refresh(&self.session.rows);
        }
        if let Err(error) = &self.view.compiled {
            ui.colored_label(p.bad, error);
        } else {
            let kept = self.view.filtered.len();
            let removed = self.view.redundant.len();
            let label = if prefs.fastest_per_ip {
                format!(
                    "符合条件 {} 个  ·  同 IP 去除 {removed} 个  ·  可导出 {kept} 个",
                    kept + removed
                )
            } else {
                format!("可导出 {kept} 个节点")
            };
            ui.colored_label(p.ok, label);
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
        let mut title = format!("将导出 {} 个节点", preview.items.len());
        if prefs.fastest_per_ip {
            title.push_str(&format!(
                "  ·  按出口 IP 去重，已去除 {} 个",
                self.view.redundant.len()
            ));
        }
        section(ui, &title, p);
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

#[cfg(test)]
mod tests {
    #[test]
    fn source_labels_never_echo_paths_credentials_or_query_parameters() {
        assert_eq!(
            super::source_host("https://user:secret@demo.test:9876/private/abc?key=abc#more"),
            "demo.test"
        );
        for value in ["file:///private/abc", "secret/abc?key=abc", "http://"] {
            assert_eq!(super::source_host(value), "自定义源");
        }
    }
}
