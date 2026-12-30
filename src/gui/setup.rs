use super::*;

fn budget(mib: u64) -> String {
    if mib == 0 {
        "不限".into()
    } else {
        format!("{mib} MiB")
    }
}

impl SpeedUnit {
    pub(super) fn picker(&mut self, ui: &mut Ui) {
        egui::ComboBox::from_id_salt("speed_unit")
            .width(82.)
            .selected_text(self.label())
            .show_ui(ui, |ui| {
                for unit in [Self::Mebibytes, Self::Megabytes, Self::Megabits] {
                    ui.selectable_value(self, unit, unit.label());
                }
            })
            .response
            .on_hover_text("切换显示单位，筛选与早停门槛固定使用 MiB/s");
    }
}

fn sources(ui: &mut Ui, prefs: &mut UiPrefs, p: Palette) {
    ui.horizontal_wrapped(|ui| {
        ui.label(muted("下载源", p));
        egui::ComboBox::from_id_salt("download_source")
            .selected_text(prefs.download_source.label())
            .width(136.)
            .show_ui(ui, |ui| {
                for src in DownloadSource::ALL {
                    ui.selectable_value(&mut prefs.download_source, src, src.label());
                }
            });
        ui.label(muted(
            match prefs.download_source {
                DownloadSource::Multi => "Google、Cloudflare、南京大学均分额度，取有效速度中位数",
                DownloadSource::Auto => "优先 Google，下载失败后尝试备用源",
                _ => "仅测指定来源，失败时不切换",
            },
            p,
        ));
    });
}

impl NodePilotApp {
    pub(super) fn setup_panel(&mut self, ui: &mut Ui, p: Palette) {
        let width = ui.available_width().min(856.);
        let top = ((ui.ctx().screen_rect().height() - 580.) * 0.27).clamp(0., 86.);
        ui.add_space(top);
        ui.vertical_centered(|ui| {
            ui.set_max_width(width);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("新建测速任务").size(24.).strong());
                    if !self.session.rows.is_empty() {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("返回上次结果").clicked() {
                                self.setup = false;
                            }
                        });
                    }
                });
                ui.label(muted(
                    "导入节点后测试延迟和传输速度，按结果筛选并导出 YAML。",
                    p,
                ));
                ui.add_space(10.);
                card(p).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.strong("订阅来源");
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("选择文件").clicked() {
                                self.pick(ui.ctx(), Pick::Source);
                            }
                            if ui.button("粘贴").clicked() {
                                if let Some(s) = read_clipboard_text() {
                                    self.prefs.source = s;
                                    self.reveal = false;
                                } else {
                                    self.notify("无法读取剪贴板，请使用 Ctrl+V 粘贴", true);
                                }
                            }
                        });
                    });
                    ScrollArea::vertical()
                        .id_salt("source_text")
                        .max_height(76.)
                        .show(ui, |ui| {
                            ui.add(
                                TextEdit::multiline(&mut self.prefs.source)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(2)
                                    .password(!self.reveal)
                                    .margin(Margin::symmetric(12, 10))
                                    .hint_text(
                                        "粘贴订阅链接、Base64 或多行节点 URI，也可填写本地配置路径",
                                    ),
                            );
                        });
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut self.reveal, "显示内容");
                        if ui
                            .checkbox(&mut self.prefs.remember_source, "记住来源")
                            .changed()
                            && !self.prefs.remember_source
                        {
                            let _ = self.prefs.save();
                        }
                        if self.prefs.remember_source {
                            ui.label(
                                RichText::new("来源将以明文保存到本机偏好设置")
                                    .size(13.)
                                    .color(p.warn),
                            );
                        } else {
                            ui.label(muted("默认仅在本次使用", p));
                        }
                    });
                    ui.add_space(6.);
                    ui.separator();
                    ui.add_space(4.);
                    ui.horizontal(|ui| {
                        ui.strong("测速模式");
                        ui.add_space(6.);
                        for (key, title) in [
                            (TestPreset::Standard, "标准"),
                            (TestPreset::Turbo, "极速"),
                            (TestPreset::Precise, "精准"),
                            (TestPreset::Custom, "自定义"),
                        ] {
                            if ui
                                .selectable_label(self.prefs.preset == key, title)
                                .clicked()
                            {
                                self.prefs.apply_preset(key);
                                if key == TestPreset::Custom {
                                    self.pane = Some(Pane::Settings);
                                }
                            }
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("测速设置").clicked() {
                                self.pane = Some(Pane::Settings);
                            }
                        });
                    });
                    ui.label(muted(
                        format!(
                            "{} · 下载预热 {} ms",
                            self.prefs.preset_summary(),
                            self.prefs.download_warmup()
                        ),
                        p,
                    ));
                    sources(ui, &mut self.prefs, p);
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut self.prefs.upload_enabled, "上传测速");
                        if ui
                            .checkbox(&mut self.prefs.unlock_enabled, "服务解锁")
                            .changed()
                            && self.prefs.unlock_enabled
                        {
                            self.pane = Some(Pane::Settings);
                        }
                        ui.checkbox(&mut self.prefs.ip_quality_enabled, "出口 IP 检测");
                        ui.checkbox(&mut self.prefs.dedup_enabled, "按完整配置去重")
                            .on_hover_text("仅忽略名称差异，保留同入口的不同线路");
                        ui.checkbox(&mut self.prefs.compare_native, "内核延迟对照")
                            .on_hover_text("额外调用 Mihomo 测量同一目标，筛选仍按 HTTP 延迟");
                    });
                    ui.add_space(5.);
                    Frame::new()
                        .fill(p.card_alt)
                        .inner_margin(Margin::symmetric(12, 8))
                        .corner_radius(7)
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.label(muted("节点数量", p));
                                ui.strong(if self.prefs.limit == 0 {
                                    "全部".to_string()
                                } else {
                                    format!("前 {} 个", self.prefs.limit)
                                });
                                ui.separator();
                                ui.label(muted("单节点下载", p));
                                ui.strong(budget(self.prefs.max_download_mb));
                                ui.separator();
                                ui.label(muted("总流量预算", p));
                                ui.label(
                                    RichText::new(budget(self.prefs.traffic_cap_mb))
                                        .strong()
                                        .color(p.accent),
                                );
                                if self.prefs.early_stop_count > 0 {
                                    ui.separator();
                                    ui.label(format!(
                                        "达到 {} 个 ≥ {} MiB/s 时早停",
                                        self.prefs.early_stop_count, self.prefs.early_stop_min_mbs
                                    ));
                                }
                            });
                        });
                    ui.add_space(5.);
                    if self.prefs.fastest_per_ip && !self.prefs.ip_quality_enabled {
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(
                                p.warn,
                                "已设同 IP 只留最快。未检测 IP 时，未知出口全部保留。",
                            );
                            if ui.small_button("开启出口 IP 检测").clicked() {
                                self.prefs.ip_quality_enabled = true;
                            }
                        });
                    }
                    if self.prefs.exclude_datacenter && !self.prefs.ip_quality_enabled {
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(
                                p.warn,
                                "已设置排除机房。未检测出口 IP 时，所有节点都会被筛掉。",
                            );
                            if ui.small_button("取消排除机房").clicked() {
                                self.prefs.exclude_datacenter = false;
                                self.view.recompile(&self.prefs);
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.label(muted(
                            "预算统计上传和下载正文，不含探测、协议开销及在途数据。",
                            p,
                        ));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let ready = self.core.is_some()
                                && !self.checking
                                && !self.prefs.source.trim().is_empty()
                                && !self.exporting;
                            if ui
                                .add_enabled(ready, primary("开始测速", p))
                                .on_disabled_hover_text("请先填写订阅来源并选择有效内核")
                                .clicked()
                            {
                                self.start_test(ui.ctx());
                            }
                        });
                    });
                });
                if !self.prefs.verify_tls {
                    ui.colored_label(
                        p.warn,
                        "当前已关闭测速 TLS 证书校验，请仅在受控环境下使用。",
                    );
                }
                if let Some(warn) = &self.warning {
                    let mut dismissed = false;
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(warn).size(13.).color(p.warn));
                        dismissed = ui.small_button("忽略").clicked();
                    });
                    if dismissed {
                        self.warning = None;
                    }
                }
            });
        });
    }

    pub(super) fn settings(&mut self, ui: &mut Ui, p: Palette) {
        let prefs = &mut self.prefs;
        ui.label(muted(
            "可直接输入数字或拖动调整。节点数量、延迟阈值和流量上限设为 0 表示不限。",
            p,
        ));
        section(ui, "延迟与传输", p);
        let mut custom = false;
        egui::Grid::new("tuning")
            .num_columns(4)
            .spacing([18., 9.])
            .show(ui, |ui| {
                macro_rules! number {
                    ($label:literal,$field:ident,$range:expr,$unit:literal) => {
                        ui.label($label);
                        custom |= ui
                            .add_sized(
                                [112., 26.],
                                egui::DragValue::new(&mut prefs.$field)
                                    .range($range)
                                    .suffix($unit),
                            )
                            .changed();
                    };
                }
                number!("延迟轮数", latency_rounds, 1..=10, " 轮");
                number!("延迟并发", latency_concurrency, 1..=64, " 个");
                ui.end_row();
                number!("探测超时", latency_timeout_ms, 1000..=15000, " ms");
                number!("跳过高延迟", max_latency_ms, 0..=15000, " ms");
                ui.end_row();
                number!("下载并发", concurrency, 1..=16, " 个");
                number!("每节点连接数", download_streams, 1..=6, " 条");
                ui.end_row();
                number!("每源采样时长", duration_s, 1..=30, " 秒");
                number!("最多测试节点", limit, 0..=50000, " 个");
                ui.end_row();
                number!("单节点下载上限", max_download_mb, 0..=10000, " MiB");
                number!("总流量预算", traffic_cap_mb, 0..=100000, " MiB");
                ui.end_row();
                ui.label("下载预热");
                let mut warm = prefs.download_warmup();
                if ui
                    .add_sized(
                        [112., 26.],
                        egui::DragValue::new(&mut warm)
                            .range(0..=5000)
                            .speed(50)
                            .suffix(" ms"),
                    )
                    .changed()
                {
                    prefs.warmup_ms = Some(warm);
                    custom = true;
                }
                ui.label("速度单位");
                prefs.unit.picker(ui);
                ui.end_row();
                number!("达标早停数量", early_stop_count, 0..=50000, " 个");
                number!("早停最低速度", early_stop_min_mbs, 0.0..=100000.0, " MiB/s");
                ui.end_row();
            });
        if custom {
            prefs.apply_preset(TestPreset::Custom);
        }
        ui.label(muted(
            "下载并发建议设为 1。早停数量为 0 时关闭，早停门槛与导出条件独立。",
            p,
        ));
        sources(ui, prefs, p);
        ui.label(muted(
            "预热单独计时，消耗下载额度。高速节点可能提前达到上限，按实际采样时间计速。",
            p,
        ));
        section(ui, "检测项目", p);
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut prefs.compare_native, "内核延迟对照");
            ui.checkbox(&mut prefs.upload_enabled, "上传测速");
            ui.checkbox(&mut prefs.ip_quality_enabled, "出口 IP 检测");
            ui.checkbox(&mut prefs.unlock_enabled, "服务解锁");
        });
        if prefs.unlock_enabled {
            let services = list_services();
            ui.horizontal(|ui| {
                if ui.small_button("全选服务").clicked() {
                    prefs.services = services.iter().map(|s| s.id.clone()).collect();
                }
                if ui.small_button("清空").clicked() {
                    prefs.services.clear();
                }
                if prefs.services.is_empty() {
                    ui.colored_label(p.bad, "请选择至少一项服务，或关闭服务解锁");
                }
            });
            ui.horizontal_wrapped(|ui| {
                for svc in services {
                    let mut enabled = prefs.services.contains(&svc.id);
                    if ui.checkbox(&mut enabled, svc.name).changed() {
                        if enabled {
                            prefs.services.insert(svc.id);
                        } else {
                            prefs.services.remove(&svc.id);
                        }
                    }
                }
            });
        }
        section(ui, "连接与订阅", p);
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut prefs.shuffle_by_subnet, "打散网段");
            ui.checkbox(&mut prefs.dedup_enabled, "按完整配置去重");
            ui.checkbox(&mut prefs.ipv6_enabled, "启用 IPv6");
            ui.checkbox(&mut prefs.verify_tls, "校验 TLS 证书");
        });
        ui.horizontal(|ui| {
            ui.label("User-Agent");
            ui.add(TextEdit::singleline(&mut prefs.user_agent).desired_width(f32::INFINITY));
        });
    }
}
pub(super) fn section(ui: &mut Ui, title: &str, p: Palette) {
    ui.add_space(5.);
    ui.separator();
    ui.label(RichText::new(title).strong().color(p.accent));
}
