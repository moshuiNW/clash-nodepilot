use super::*;

fn budget(mib: u64) -> String {
    if mib == 0 {
        "不限".into()
    } else {
        format!("{mib} MiB")
    }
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
                    ui.label(muted(self.prefs.preset_summary(), p));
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
                        ui.checkbox(&mut self.prefs.dedup_enabled, "按端点去重");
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
                number!("单次下载时长", duration_s, 1..=30, " 秒");
                number!("最多测试节点", limit, 0..=50000, " 个");
                ui.end_row();
                number!("单节点下载上限", max_download_mb, 0..=10000, " MiB");
                number!("总流量预算", traffic_cap_mb, 0..=100000, " MiB");
                ui.end_row();
                number!("达标早停数量", early_stop_count, 0..=50000, " 个");
                number!("早停最低速度", early_stop_min_mbs, 0.0..=100000.0, " MiB/s");
                ui.end_row();
            });
        if custom {
            prefs.preset = TestPreset::Custom;
        }
        ui.label(muted(
            "下载并发建议设为 1。早停数量为 0 时关闭，早停门槛与导出条件独立。",
            p,
        ));
        section(ui, "检测项目", p);
        ui.horizontal_wrapped(|ui| {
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
            ui.checkbox(&mut prefs.dedup_enabled, "按端点去重");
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
