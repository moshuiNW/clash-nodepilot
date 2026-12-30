//! Desktop shell. I/O, presentation and result selection live in separate modules.
use crate::core::{
    engine::{
        CompiledFilters, EngineEvent, ExportFilters, NodeResult, SpeedTestConfig, TestSnapshot,
    },
    exporter::{default_export_name, export_names, write_export, ExportOptions},
    finder::{find_core, verify_core, CoreInfo},
    measurement::{DownloadSource, SpeedUnit},
    server::{start_local_sub_server, LocalSubServer},
    stats::fmt_bytes,
    subscription::{source_label, ProxyEntry, DEFAULT_UA},
    unlock::list_services,
    workflow::{
        prepare_export, retest_node, run_test, validate_request, ImportCounts, RunEvent,
        TestRequest,
    },
};
use crate::platform::{
    detect_system_proxy_warning, read_clipboard_text, state_file_path, write_clipboard_text,
};
use anyhow::{anyhow, Result};
use eframe::egui::{
    self, Align, Button, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily,
    Frame, Layout, Margin, RichText, ScrollArea, Stroke, TextEdit, Ui, Vec2,
};
use egui_extras::{Column, TableBuilder};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

mod actions;
mod dashboard;
#[cfg(debug_assertions)]
mod demo;
mod dialogs;
mod parameters;
mod prefs;
use parameters::Parameters;
mod selection;
mod setup;
mod style;

use actions::{Event, Pick};
use prefs::{TestPreset, UiPrefs};
use selection::{Sort, Stats, Tab, View};
use style::{card, install_system_cjk_fonts, muted, primary, Palette};

#[derive(Default)]
struct SourceData {
    doc: Option<serde_yaml_ng::Value>,
    proxies: HashMap<String, ProxyEntry>,
}

#[derive(Default)]
struct Session {
    imports: ImportCounts,
    retest: Option<usize>,
    prior: Option<Box<NodeResult>>,
    prior_bytes: u64,
    prior_elapsed: Duration,
    source: Arc<SourceData>,
    source_label: String,
    rows: Vec<NodeResult>,
    stats: Stats,
    label: String,
    done: usize,
    total: usize,
    budget: u64,
    bytes: u64,
    elapsed: Duration,
    started: Option<Instant>,
    cancel: Option<CancellationToken>,
    ip_enabled: bool,
    parameters: Option<Parameters>,
    warnings: usize,
}
impl Session {
    fn running(&self) -> bool {
        self.cancel.is_some()
    }
    fn stopping(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
    }
    fn update(&mut self, s: TestSnapshot) {
        if let Some(i) = self.retest {
            if let Some(r) = s
                .results
                .into_iter()
                .next()
                .filter(|r| r.name == self.rows[i].name)
            {
                self.rows[i] = r;
            }
        } else {
            self.rows = s.results;
        }
        self.stats = Stats::new(&self.rows);
        self.done = s.phase_done;
        self.total = s.phase_total;
        self.bytes = self.prior_bytes.saturating_add(s.total_bytes_used);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Settings,
    Parameters,
    Filters,
    Preview,
    Detail(usize),
    Logs,
}

struct Preview {
    items: Arc<Vec<NodeResult>>,
    names: Result<Vec<String>, String>,
}

struct NodePilotApp {
    request_retest: Option<usize>,
    rt: tokio::runtime::Runtime,
    tx: mpsc::UnboundedSender<Event>,
    rx: mpsc::UnboundedReceiver<Event>,
    latest: Arc<Mutex<Option<TestSnapshot>>>,
    prefs: UiPrefs,
    theme_applied: Option<bool>,
    core: Option<CoreInfo>,
    checking: bool,
    setup: bool,
    reveal: bool,
    warning: Option<String>,
    session: Session,
    view: View,
    pane: Option<Pane>,
    notice: Option<(String, bool, Instant)>,
    logs: VecDeque<String>,
    preview: Option<Preview>,
    output: String,
    custom_output: bool,
    exporting: bool,
    closing: bool,
    server: Option<LocalSubServer>,
}

impl NodePilotApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        rt: tokio::runtime::Runtime,
        explicit: Option<String>,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        install_system_cjk_fonts(ctx);
        let prefs = UiPrefs::load();
        let preferred = explicit.or_else(|| {
            (!prefs.custom_core_path.trim().is_empty()).then(|| prefs.custom_core_path.clone())
        });
        let (tx, rx) = mpsc::unbounded_channel();
        let app = Self {
            request_retest: None,
            rt,
            tx,
            rx,
            latest: Default::default(),
            view: View::new(&prefs),
            prefs,
            theme_applied: None,
            core: None,
            checking: true,
            setup: true,
            reveal: false,
            warning: detect_system_proxy_warning(),
            session: Default::default(),
            pane: None,
            notice: None,
            logs: Default::default(),
            preview: None,
            output: default_export_name("nodepilot"),
            custom_output: false,
            exporting: false,
            closing: false,
            server: None,
        };
        app.detect_core(ctx, preferred);
        #[cfg(debug_assertions)]
        let app = {
            let mut demo = app;
            demo.demo();
            demo
        };
        app
    }

    fn header(&mut self, ctx: &Context, p: Palette) {
        egui::TopBottomPanel::top("header")
            .frame(p.panel())
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    style::logo(ui, p);
                    ui.label(RichText::new("NodePilot").strong().size(20.0));
                    ui.add_space(4.0);
                    if self.setup {
                        ui.label(muted("Clash / Mihomo 节点测速", p));
                    } else if let Some(params) = &self.session.parameters {
                        let label = params.summary();
                        let space =
                            ui.available_width() - if self.server.is_some() { 500. } else { 285. };
                        if ui
                            .button(RichText::new("本次参数").color(p.accent))
                            .clicked()
                        {
                            self.pane = Some(Pane::Parameters);
                        }
                        ui.add_sized(
                            [space.max(120.), 24.],
                            egui::Label::new(muted(&label, p)).truncate(),
                        )
                        .on_hover_text(label);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .button(if self.prefs.dark_mode {
                                "浅色"
                            } else {
                                "深色"
                            })
                            .clicked()
                        {
                            self.prefs.dark_mode = !self.prefs.dark_mode;
                        }
                        if ui.button("日志").clicked() {
                            self.pane = Some(Pane::Logs);
                        }
                        let ready = self.core.is_some();
                        let label = if self.checking {
                            "查找内核中…"
                        } else if ready {
                            "内核已就绪"
                        } else {
                            "选择内核"
                        };
                        let tip = self
                            .core
                            .as_ref()
                            .map(|c| format!("{}\n{}\n点击更换内核", c.path, c.version))
                            .unwrap_or_else(|| "手动选择 mihomo 内核文件".into());
                        let color = if ready { p.ok } else { p.warn };
                        if ui
                            .add_enabled(
                                !self.checking && !self.session.running() && !self.exporting,
                                Button::new(RichText::new(label).color(color)).fill(if ready {
                                    p.ok_bg
                                } else {
                                    p.card_alt
                                }),
                            )
                            .on_hover_text(tip)
                            .clicked()
                        {
                            self.pick(ctx, Pick::Core);
                        }
                        if self.server.is_some() {
                            ui.separator();
                            if ui.button("停止订阅").clicked() {
                                if let Some(server) = self.server.take() {
                                    server.stop();
                                }
                                self.notify("已停止本机订阅", false);
                            }
                            if ui.button("复制订阅链接").clicked() {
                                self.copy_server();
                            }
                        }
                    });
                });
            });
    }

    fn show_notice(&mut self, ctx: &Context, p: Palette) {
        let Some((msg, err, since)) = &self.notice else {
            return;
        };
        if !err && since.elapsed() >= Duration::from_secs(5) {
            self.notice = None;
            return;
        }
        if !err {
            ctx.request_repaint_after(Duration::from_secs(5).saturating_sub(since.elapsed()));
        }
        let mut close = false;
        egui::TopBottomPanel::top("notice")
            .frame(
                Frame::new()
                    .inner_margin(Margin::symmetric(18, 5))
                    .fill(if *err { p.bad_bg } else { p.ok_bg }),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let first = msg.lines().next().unwrap_or_default();
                    ui.add_sized(
                        [ui.available_width() - 144., 24.],
                        egui::Label::new(RichText::new(first).color(if *err {
                            p.bad
                        } else {
                            p.ok
                        }))
                        .truncate(),
                    );
                    if ui.small_button("查看日志").clicked() {
                        self.pane = Some(Pane::Logs);
                    }
                    close = ui.small_button("关闭").clicked();
                })
            });
        if close {
            self.notice = None;
        }
    }
}

impl eframe::App for NodePilotApp {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(cancel) = &self.session.cancel {
            cancel.cancel();
        }
        if let Some(server) = self.server.take() {
            server.stop();
        }
        let _ = self.prefs.save();
    }

    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.drain(ctx);
        // Keep the runtime alive until the core is reaped or a pending save finishes.
        if self.session.running() || self.exporting {
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.closing = true;
                #[cfg(debug_assertions)]
                if self.session.started.is_none() && self.session.running() {
                    self.session.cancel = None;
                }
                if let Some(cancel) = &self.session.cancel {
                    cancel.cancel();
                } else {
                    self.notify("正在完成导出，随后关闭窗口", false);
                }
            }
        } else if self.closing {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        self.apply_theme(ctx);
        let p = self.palette();
        if self.session.running() || self.exporting {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        self.header(ctx, p);
        self.show_notice(ctx, p);
        if !self.setup {
            self.view.refresh(&self.session.rows);
            self.footer(ctx, p);
        }
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(p.bg)
                    .inner_margin(Margin::symmetric(22, 15)),
            )
            .show(ctx, |ui| {
                if self.setup {
                    ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.setup_panel(ui, p));
                } else {
                    self.dashboard(ui, p);
                }
            });
        self.dialog(ctx, p);
        if let Some(i) = self.request_retest.take() {
            self.start_retest(ctx, i);
        }
    }
}

pub fn run_gui(rt: tokio::runtime::Runtime, explicit_core: Option<String>) -> Result<()> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("gui/nodepilot.png"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(icon)
            .with_title(concat!(
                "NodePilot v",
                env!("CARGO_PKG_VERSION"),
                " · Clash 节点测速与筛选"
            ))
            .with_inner_size([1180., 760.])
            .with_min_inner_size([920., 600.]),
        ..Default::default()
    };
    eframe::run_native(
        "clash-nodepilot",
        options,
        Box::new(move |cc| Ok(Box::new(NodePilotApp::new(cc, rt, explicit_core)))),
    )
    .map_err(|e| anyhow!("启动图形界面失败 {e}"))
}
