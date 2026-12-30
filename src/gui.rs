// Native desktop GUI for clash-nodepilot built with eframe / egui.
// Modern dark/light card layout, crisp Windows system CJK fonts, live speed
// bars, sortable & filterable table, unlock chips, and safe mihomo -t export.
use crate::core::engine::{
    apply_filters, EngineEvent, ExportFilters, NodeResult, SpeedTestConfig, SpeedTestEngine,
    TestSnapshot,
};
use crate::core::exporter::{
    build_export_config, default_export_name, write_export, ExportOptions,
};
use crate::core::finder::{find_core, CoreInfo};
use crate::core::manager::{validate_config_with_core, CoreManager};
use crate::core::stats::fmt_speed;
use crate::core::subscription::{load_proxies, LoadedSubscription, ProxyEntry, DEFAULT_UA};
use crate::core::unlock::list_services;
use crate::platform::{read_clipboard_text, state_file_path};
use anyhow::{anyhow, Result};
use eframe::egui::{
    self, Align, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Frame, Layout,
    Margin, RichText, ScrollArea, Stroke, TextEdit, Vec2,
};
use egui_extras::{Column, TableBuilder};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum TestPreset {
    Turbo,
    Standard,
    Custom,
}

impl Default for TestPreset {
    fn default() -> Self {
        Self::Standard
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct UiPrefs {
    dark_mode: bool,
    source: String,
    user_agent: String,
    preset: TestPreset,
    limit: usize,
    latency_rounds: usize,
    latency_timeout_ms: u64,
    latency_concurrency: usize,
    concurrency: usize,
    duration_s: u64,
    max_latency_ms: u64,
    upload_enabled: bool,
    unlock_enabled: bool,
    max_latency_filter: String,
    min_download_filter: String,
    include_regex: String,
    exclude_regex: String,
    group_name: String,
    rename: bool,
    include_auto_groups: bool,
    keep_original_rules: bool,
    validate_core: bool,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            dark_mode: true,
            source: String::new(),
            user_agent: DEFAULT_UA.to_string(),
            preset: TestPreset::Standard,
            limit: 0,
            latency_rounds: 3,
            latency_timeout_ms: 3500,
            latency_concurrency: 12,
            concurrency: 8,
            duration_s: 4,
            max_latency_ms: 0,
            upload_enabled: false,
            unlock_enabled: false,
            max_latency_filter: "800".to_string(),
            min_download_filter: "0".to_string(),
            include_regex: String::new(),
            exclude_regex: String::new(),
            group_name: "🚀 节点选择".to_string(),
            rename: true,
            include_auto_groups: true,
            keep_original_rules: true,
            validate_core: true,
        }
    }
}

fn load_prefs() -> UiPrefs {
    std::fs::read_to_string(state_file_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_prefs(p: &UiPrefs) {
    let path = state_file_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(p) {
        let _ = std::fs::write(path, json);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Download,
    Latency,
    Jitter,
    Loss,
    Name,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatusFilter {
    All,
    Usable,
    Failed,
}

#[derive(Clone, Copy)]
struct Palette {
    bg: Color32,
    card: Color32,
    card_alt: Color32,
    border: Color32,
    text: Color32,
    muted: Color32,
    accent: Color32,
    accent_soft: Color32,
    ok: Color32,
    ok_bg: Color32,
    warn: Color32,
    bad: Color32,
    bad_bg: Color32,
}

impl Palette {
    fn dark() -> Self {
        Self {
            bg: Color32::from_rgb(13, 17, 23),
            card: Color32::from_rgb(22, 27, 36),
            card_alt: Color32::from_rgb(28, 34, 46),
            border: Color32::from_rgb(45, 55, 72),
            text: Color32::from_rgb(236, 241, 248),
            muted: Color32::from_rgb(142, 156, 179),
            accent: Color32::from_rgb(56, 189, 248),
            accent_soft: Color32::from_rgba_unmultiplied(56, 189, 248, 36),
            ok: Color32::from_rgb(52, 211, 153),
            ok_bg: Color32::from_rgba_unmultiplied(16, 185, 129, 36),
            warn: Color32::from_rgb(251, 191, 36),
            bad: Color32::from_rgb(248, 113, 113),
            bad_bg: Color32::from_rgba_unmultiplied(239, 68, 68, 36),
        }
    }

    fn light() -> Self {
        Self {
            bg: Color32::from_rgb(243, 246, 250),
            card: Color32::from_rgb(255, 255, 255),
            card_alt: Color32::from_rgb(247, 249, 252),
            border: Color32::from_rgb(218, 226, 237),
            text: Color32::from_rgb(23, 31, 46),
            muted: Color32::from_rgb(100, 116, 139),
            accent: Color32::from_rgb(2, 132, 199),
            accent_soft: Color32::from_rgba_unmultiplied(2, 132, 199, 28),
            ok: Color32::from_rgb(5, 150, 105),
            ok_bg: Color32::from_rgba_unmultiplied(5, 150, 105, 28),
            warn: Color32::from_rgb(217, 119, 6),
            bad: Color32::from_rgb(220, 38, 38),
            bad_bg: Color32::from_rgba_unmultiplied(220, 38, 38, 26),
        }
    }
}

enum BgEvent {
    CoreDetected(Option<CoreInfo>),
    Log(String),
    Loaded {
        sub: LoadedSubscription,
        proxies: Vec<ProxyEntry>,
        ready: usize,
    },
    Phase {
        phase: String,
        label: String,
        total: usize,
    },
    Progress(TestSnapshot),
    Finished {
        snap: TestSnapshot,
        elapsed_ms: u64,
    },
    Cancelled {
        snap: TestSnapshot,
        elapsed_ms: u64,
    },
    Failed(String),
    ExportDone {
        ok: bool,
        message: String,
    },
}

struct NodePilotApp {
    rt: tokio::runtime::Runtime,
    tx: mpsc::UnboundedSender<BgEvent>,
    rx: mpsc::UnboundedReceiver<BgEvent>,
    prefs: UiPrefs,
    theme_applied: Option<bool>,

    core_info: Option<CoreInfo>,
    core_checking: bool,
    show_advanced: bool,
    show_logs: bool,

    selected_unlock_services: HashSet<String>,
    search: String,
    status_filter: StatusFilter,
    sort_key: SortKey,
    sort_desc: bool,
    only_export_selected: bool,
    output_filename: String,

    testing: bool,
    stopping: bool,
    exporting: bool,
    phase: String,
    phase_label: String,
    phase_done: usize,
    phase_total: usize,
    started_at: Option<Instant>,
    cancel: Option<CancellationToken>,

    loaded_doc: Option<serde_yaml_ng::Value>,
    proxies: HashMap<String, ProxyEntry>,
    results: Vec<NodeResult>,
    selected: HashSet<String>,
    logs: Vec<String>,

    toast: Option<(String, bool, Instant)>,
}

impl NodePilotApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        rt: tokio::runtime::Runtime,
        explicit_core: Option<String>,
    ) -> Self {
        install_system_cjk_fonts(&cc.egui_ctx);

        let (tx, rx) = mpsc::unbounded_channel();
        let tx_core = tx.clone();
        let ctx_core = cc.egui_ctx.clone();
        rt.spawn(async move {
            let found = find_core(explicit_core.as_deref()).await;
            let info = match (found.path, found.version) {
                (Some(path), Some(version)) => Some(CoreInfo { path, version }),
                _ => None,
            };
            let _ = tx_core.send(BgEvent::CoreDetected(info));
            ctx_core.request_repaint();
        });

        let prefs = load_prefs();
        let selected_unlock_services: HashSet<String> =
            list_services().into_iter().map(|s| s.id).collect();

        Self {
            rt,
            tx,
            rx,
            prefs,
            theme_applied: None,
            core_info: None,
            core_checking: true,
            show_advanced: false,
            show_logs: false,
            selected_unlock_services,
            search: String::new(),
            status_filter: StatusFilter::All,
            sort_key: SortKey::Download,
            sort_desc: true,
            only_export_selected: false,
            output_filename: default_export_name("nodepilot"),
            testing: false,
            stopping: false,
            exporting: false,
            phase: "idle".to_string(),
            phase_label: "等待开始".to_string(),
            phase_done: 0,
            phase_total: 0,
            started_at: None,
            cancel: None,
            loaded_doc: None,
            proxies: HashMap::new(),
            results: Vec::new(),
            selected: HashSet::new(),
            logs: Vec::new(),
            toast: None,
        }
    }

    fn apply_preset(&mut self, preset: TestPreset) {
        self.prefs.preset = preset;
        match preset {
            TestPreset::Turbo => {
                self.prefs.latency_rounds = 1;
                self.prefs.latency_timeout_ms = 2500;
                self.prefs.latency_concurrency = 24;
                self.prefs.concurrency = 12;
                self.prefs.duration_s = 2;
                self.prefs.max_latency_ms = 1500;
                self.prefs.upload_enabled = false;
                self.prefs.unlock_enabled = false;
            }
            TestPreset::Standard => {
                self.prefs.latency_rounds = 3;
                self.prefs.latency_timeout_ms = 3500;
                self.prefs.latency_concurrency = 12;
                self.prefs.concurrency = 8;
                self.prefs.duration_s = 4;
                self.prefs.max_latency_ms = 0;
            }
            TestPreset::Custom => {}
        }
        save_prefs(&self.prefs);
    }

    fn preset_summary(&self) -> String {
        let mode_note = match self.prefs.preset {
            TestPreset::Turbo => "跳过预热/重试 · 跳过>1.5s节点",
            TestPreset::Standard => "预热+重试 · 均衡精度与速度",
            TestPreset::Custom => "自定义参数",
        };
        format!(
            "延迟 {}轮/{}并发 · 下载 {}s/{}并发 · {}",
            self.prefs.latency_rounds,
            self.prefs.latency_concurrency,
            self.prefs.duration_s,
            self.prefs.concurrency,
            mode_note
        )
    }

    fn push_log(&mut self, msg: impl Into<String>) {
        let now = chrono::Local::now().format("%H:%M:%S");
        self.logs.push(format!("[{}] {}", now, msg.into()));
        if self.logs.len() > 500 {
            let drop_n = self.logs.len() - 400;
            self.logs.drain(0..drop_n);
        }
    }

    fn set_toast(&mut self, msg: impl Into<String>, is_err: bool) {
        let s = msg.into();
        self.push_log(&s);
        self.toast = Some((s, is_err, Instant::now()));
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        if self.theme_applied == Some(self.prefs.dark_mode) {
            return;
        }
        self.theme_applied = Some(self.prefs.dark_mode);
        let p = self.palette();
        let mut visuals = if self.prefs.dark_mode {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.panel_fill = p.bg;
        visuals.window_fill = p.card;
        visuals.extreme_bg_color = if self.prefs.dark_mode {
            Color32::from_rgb(15, 20, 28)
        } else {
            Color32::from_rgb(248, 250, 252)
        };
        visuals.faint_bg_color = p.card_alt;
        visuals.widgets.noninteractive.bg_fill = p.card;
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
        visuals.widgets.inactive.bg_fill = p.card_alt;
        visuals.widgets.inactive.weak_bg_fill = p.card_alt;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
        visuals.widgets.inactive.corner_radius = CornerRadius::same(7);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.2_f32, p.accent);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(7);
        visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, p.accent);
        visuals.widgets.active.corner_radius = CornerRadius::same(7);
        visuals.selection.bg_fill = p.accent_soft;
        visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);

        ctx.set_visuals(visuals);

        let mut style = (*ctx.style()).clone();
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(12.0, 6.0);
        style.spacing.text_edit_width = 240.0;
        style.text_styles.insert(
            egui::TextStyle::Body,
            egui::FontId::new(14.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Button,
            egui::FontId::new(13.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Heading,
            egui::FontId::new(18.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Small,
            egui::FontId::new(12.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Monospace,
            egui::FontId::new(13.0, FontFamily::Monospace),
        );
        ctx.set_style(style);
    }

    fn palette(&self) -> Palette {
        if self.prefs.dark_mode {
            Palette::dark()
        } else {
            Palette::light()
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                BgEvent::CoreDetected(info) => {
                    self.core_checking = false;
                    if let Some(ref c) = info {
                        self.push_log(format!("已检测到内核: {}", c.path));
                    } else {
                        self.set_toast("未找到 mihomo 内核，请安装 Clash Verge / Mihomo", true);
                    }
                    self.core_info = info;
                }
                BgEvent::Log(line) => self.push_log(line),
                BgEvent::Loaded {
                    sub,
                    proxies,
                    ready,
                } => {
                    self.loaded_doc = Some(sub.raw_doc);
                    self.proxies = proxies.into_iter().map(|p| (p.name.clone(), p)).collect();
                    self.push_log(format!(
                        "内核就绪：{} 个节点（可测速端口 {} 个）",
                        self.proxies.len(),
                        ready
                    ));
                }
                BgEvent::Phase {
                    phase,
                    label,
                    total,
                } => {
                    if !self.stopping {
                        self.phase = phase;
                        self.phase_label = label;
                        self.phase_total = total;
                        self.phase_done = 0;
                    }
                }
                BgEvent::Progress(snap) => {
                    if !self.stopping {
                        self.results = snap.results;
                        self.phase = snap.phase;
                        self.phase_done = snap.phase_done;
                        self.phase_total = snap.phase_total;
                    }
                }
                BgEvent::Finished { snap, elapsed_ms } => {
                    self.results = snap.results;
                    self.testing = false;
                    self.stopping = false;
                    self.cancel = None;
                    self.phase = "finished".to_string();
                    self.phase_label = "测速完成".to_string();
                    self.phase_done = snap.total;
                    self.phase_total = snap.total;
                    self.output_filename = default_export_name("nodepilot");
                    self.set_toast(
                        format!(
                            "测速完成（{:.1}s）：共 {} 个节点，{} 个可用",
                            elapsed_ms as f64 / 1000.0,
                            snap.total,
                            snap.usable
                        ),
                        false,
                    );
                }
                BgEvent::Cancelled { snap, elapsed_ms } => {
                    self.results = snap.results;
                    self.testing = false;
                    self.stopping = false;
                    self.cancel = None;
                    self.phase = "aborted".to_string();
                    self.phase_label = "已停止".to_string();
                    self.phase_done = snap.done;
                    self.phase_total = snap.total;
                    self.set_toast(
                        format!(
                            "已停止测速（{:.1}s）：已完成 {}/{} 个节点，{} 个可用",
                            elapsed_ms as f64 / 1000.0,
                            snap.done,
                            snap.total,
                            snap.usable
                        ),
                        false,
                    );
                }
                BgEvent::Failed(err) => {
                    self.testing = false;
                    self.stopping = false;
                    self.cancel = None;
                    self.phase = "idle".to_string();
                    self.phase_label = "已停止".to_string();
                    self.set_toast(err, true);
                }
                BgEvent::ExportDone { ok, message } => {
                    self.exporting = false;
                    self.set_toast(message, !ok);
                }
            }
        }
    }

    fn start_test(&mut self, ctx: &egui::Context) {
        if self.testing {
            return;
        }
        let Some(core) = self.core_info.clone() else {
            self.set_toast("未找到 mihomo 内核，无法开始测速", true);
            return;
        };
        let source = self.prefs.source.trim().to_string();
        if source.is_empty() {
            self.set_toast("请先输入或粘贴订阅链接 / 本地 YAML 路径", true);
            return;
        }

        save_prefs(&self.prefs);
        let prefs = self.prefs.clone();
        let unlock_ids: Option<Vec<String>> = if prefs.unlock_enabled {
            let v: Vec<String> = self.selected_unlock_services.iter().cloned().collect();
            if v.is_empty() { None } else { Some(v) }
        } else {
            None
        };

        let cancel = CancellationToken::new();
        self.cancel = Some(cancel.clone());
        self.testing = true;
        self.stopping = false;
        self.started_at = Some(Instant::now());
        self.phase = "loading".to_string();
        self.phase_label = "拉取订阅中…".to_string();
        self.phase_done = 0;
        self.phase_total = 0;
        self.results.clear();
        self.selected.clear();
        self.push_log(format!("开始拉取订阅: {}", source));

        let tx = self.tx.clone();
        let ctx_bg = ctx.clone();

        self.rt.spawn(async move {
            let tx_log = tx.clone();
            let ctx_log = ctx_bg.clone();
            let tx_retry = tx.clone();
            let ctx_retry = ctx_bg.clone();
            let loaded_res = tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = tx.send(BgEvent::Failed("已取消测速".to_string()));
                    ctx_bg.request_repaint();
                    return;
                }
                res = load_proxies(
                    &source,
                    Some(&prefs.user_agent),
                    true,
                    move |m| {
                        let _ = tx_log.send(BgEvent::Log(m));
                        ctx_log.request_repaint();
                    },
                    move |a, t| {
                        if a > 1 {
                            let _ = tx_retry.send(BgEvent::Log(format!("重试拉取订阅 ({}/{})…", a, t)));
                            ctx_retry.request_repaint();
                        }
                    },
                ) => res,
            };

            let loaded = match loaded_res {
                Ok(v) => v,
                Err(e) => {
                    let _ = tx.send(BgEvent::Failed(format!("读取订阅失败: {}", e)));
                    ctx_bg.request_repaint();
                    return;
                }
            };

            if cancel.is_cancelled() {
                let _ = tx.send(BgEvent::Failed("已取消测速".to_string()));
                ctx_bg.request_repaint();
                return;
            }

            let mut proxies = loaded.proxies.clone();
            let total_orig = proxies.len();
            if prefs.limit > 0 && proxies.len() > prefs.limit {
                proxies.truncate(prefs.limit);
                let _ = tx.send(BgEvent::Log(format!(
                    "按限额仅测前 {} 个节点（订阅共 {} 个，节省流量）",
                    prefs.limit, total_orig
                )));
            }

            let _ = tx.send(BgEvent::Phase {
                phase: "starting".to_string(),
                label: format!("启动内核 ({} 个节点)…", proxies.len()),
                total: 0,
            });
            ctx_bg.request_repaint();

            let mut manager = CoreManager::new(&core.path);
            let tx_core = tx.clone();
            let ctx_core = ctx_bg.clone();
            let started_res = tokio::select! {
                _ = cancel.cancelled() => {
                    manager.stop().await;
                    let _ = tx.send(BgEvent::Failed("已取消测速".to_string()));
                    ctx_bg.request_repaint();
                    return;
                }
                res = manager.start(&proxies, move |m| {
                    let _ = tx_core.send(BgEvent::Log(m));
                    ctx_core.request_repaint();
                }) => res,
            };

            let started = match started_res {
                Ok(s) => s,
                Err(e) => {
                    manager.stop().await;
                    let _ = tx.send(BgEvent::Failed(format!("启动 mihomo 内核失败: {}", e)));
                    ctx_bg.request_repaint();
                    return;
                }
            };

            if cancel.is_cancelled() {
                manager.stop().await;
                let _ = tx.send(BgEvent::Failed("已取消测速".to_string()));
                ctx_bg.request_repaint();
                return;
            }

            let ready = started.port_map.len();
            let _ = tx.send(BgEvent::Loaded {
                sub: loaded,
                proxies: proxies.clone(),
                ready,
            });
            ctx_bg.request_repaint();

            let mut cfg = SpeedTestConfig::default();
            cfg.latency_rounds = prefs.latency_rounds.clamp(1, 10);
            cfg.latency_timeout_ms = prefs.latency_timeout_ms.clamp(1000, 15_000);
            cfg.latency_concurrency = prefs.latency_concurrency.clamp(1, 64);
            cfg.download_concurrency = prefs.concurrency.clamp(1, 32);
            cfg.download_duration_ms = prefs.duration_s.clamp(1, 30) * 1000;
            cfg.max_latency_ms = prefs.max_latency_ms;
            cfg.upload_enabled = prefs.upload_enabled;
            cfg.unlock_enabled = prefs.unlock_enabled;
            cfg.unlock_service_ids = unlock_ids;

            match prefs.preset {
                TestPreset::Turbo => {
                    cfg.latency_warmup = false;
                    cfg.latency_retry = false;
                    cfg.max_download_fallbacks = 1;
                    cfg.download_timeout_bonus_ms = 3500;
                }
                TestPreset::Standard => {
                    cfg.latency_warmup = true;
                    cfg.latency_retry = true;
                    cfg.max_download_fallbacks = 2;
                    cfg.download_timeout_bonus_ms = 5000;
                }
                TestPreset::Custom => {
                    cfg.latency_warmup = prefs.latency_rounds >= 2;
                    cfg.latency_retry = prefs.latency_rounds >= 2;
                    cfg.max_download_fallbacks = 2;
                    cfg.download_timeout_bonus_ms = 6000;
                }
            }

            let engine = SpeedTestEngine::new();
            let tx_ev = tx.clone();
            let ctx_ev = ctx_bg.clone();
            let t0 = Instant::now();
            let snap = engine
                .run(proxies, started.port_map, cfg, cancel.clone(), move |ev| {
                    match ev {
                        EngineEvent::Phase(p) => {
                            if let Some(label) = p.label {
                                let _ = tx_ev.send(BgEvent::Phase {
                                    phase: p.phase,
                                    label,
                                    total: p.total.unwrap_or(0),
                                });
                            }
                        }
                        EngineEvent::Progress(s) => {
                            let _ = tx_ev.send(BgEvent::Progress(s));
                        }
                    }
                    ctx_ev.request_repaint();
                })
                .await;

            manager.stop().await;
            let elapsed_ms = t0.elapsed().as_millis() as u64;
            if snap.phase == "aborted" || cancel.is_cancelled() {
                let _ = tx.send(BgEvent::Cancelled { snap, elapsed_ms });
            } else {
                let _ = tx.send(BgEvent::Finished { snap, elapsed_ms });
            }
            ctx_bg.request_repaint();
        });
    }

    fn stop_test(&mut self) {
        if self.stopping {
            return;
        }
        if let Some(c) = &self.cancel {
            self.stopping = true;
            self.phase_label = "正在停止并回收内核…".to_string();
            c.cancel();
            self.set_toast("正在停止测速并回收 mihomo 内核…", false);
        }
    }

    fn current_export_filters(&self) -> ExportFilters {
        ExportFilters {
            max_latency_ms: self.prefs.max_latency_filter.trim().parse().unwrap_or(0),
            min_download_mbs: self.prefs.min_download_filter.trim().parse().unwrap_or(0.0),
            min_upload_mbs: 0.0,
            max_packet_loss: 100.0,
            only_working: true,
            name_regex: self.prefs.include_regex.trim().to_string(),
            exclude_regex: self.prefs.exclude_regex.trim().to_string(),
            require_unlock: Vec::new(),
        }
    }

    fn export_candidates(&self) -> Vec<NodeResult> {
        let mut list = if self.only_export_selected {
            self.results
                .iter()
                .filter(|r| self.selected.contains(&r.name))
                .cloned()
                .collect::<Vec<_>>()
        } else {
            apply_filters(&self.results, &self.current_export_filters())
        };
        list.sort_by(|a, b| {
            b.download_bps
                .unwrap_or(-1.0)
                .total_cmp(&a.download_bps.unwrap_or(-1.0))
        });
        list
    }

    fn run_export(&mut self, ctx: &egui::Context) {
        if self.exporting {
            return;
        }
        let list = self.export_candidates();
        if list.is_empty() {
            self.set_toast("没有符合条件的可用节点，已取消写入（保护已有文件）", true);
            return;
        }

        save_prefs(&self.prefs);
        let out_name = self.output_filename.trim();
        let out_path = if out_name.is_empty() {
            PathBuf::from(default_export_name("nodepilot"))
        } else {
            PathBuf::from(out_name)
        };

        let proxies = self.proxies.clone();
        let orig_doc = self.loaded_doc.clone();
        let prefs = self.prefs.clone();
        let core_path = self.core_info.as_ref().map(|c| PathBuf::from(&c.path));
        let tx = self.tx.clone();
        let ctx_bg = ctx.clone();

        self.exporting = true;
        self.push_log(format!("正在生成导出配置（{} 个节点）…", list.len()));

        self.rt.spawn(async move {
            let group_name = if prefs.group_name.trim().is_empty() {
                "🚀 节点选择"
            } else {
                prefs.group_name.trim()
            };
            let yaml = match build_export_config(
                &list,
                &ExportOptions {
                    proxies: &proxies,
                    group_name,
                    rename: prefs.rename,
                    template: None,
                    include_auto_groups: prefs.include_auto_groups,
                    original_doc: orig_doc.as_ref(),
                    keep_original_rules: prefs.keep_original_rules,
                },
            ) {
                Ok(y) => y,
                Err(e) => {
                    let _ = tx.send(BgEvent::ExportDone {
                        ok: false,
                        message: format!("生成 YAML 失败: {}", e),
                    });
                    ctx_bg.request_repaint();
                    return;
                }
            };

            let mut v_note = "";
            if prefs.validate_core {
                if let Some(bin) = core_path {
                    match validate_config_with_core(&bin, &yaml).await {
                        Ok(res) if res.ok => v_note = " · mihomo -t 校验通过 ✓",
                        Ok(res) => {
                            let _ = tx.send(BgEvent::ExportDone {
                                ok: false,
                                message: format!("mihomo -t 校验未通过，已取消写入：{}", res.output),
                            });
                            ctx_bg.request_repaint();
                            return;
                        }
                        Err(e) => {
                            let _ = tx.send(BgEvent::ExportDone {
                                ok: false,
                                message: format!("mihomo -t 执行失败：{}", e),
                            });
                            ctx_bg.request_repaint();
                            return;
                        }
                    }
                }
            }

            match write_export(&out_path, &yaml, false).await {
                Ok(saved) => {
                    let _ = tx.send(BgEvent::ExportDone {
                        ok: true,
                        message: format!(
                            "已安全导出 {} 个节点 → {}{}",
                            list.len(),
                            saved.display(),
                            v_note
                        ),
                    });
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::ExportDone {
                        ok: false,
                        message: format!("写入失败：{}", e),
                    });
                }
            }
            ctx_bg.request_repaint();
        });
    }

    fn visible_rows(&self) -> Vec<NodeResult> {
        let q = self.search.trim().to_lowercase();
        let mut rows: Vec<NodeResult> = self
            .results
            .iter()
            .filter(|r| {
                let usable = r.status == "done" && r.latency.is_some();
                match self.status_filter {
                    StatusFilter::All => {}
                    StatusFilter::Usable if !usable => return false,
                    StatusFilter::Failed if usable => return false,
                    _ => {}
                }
                if !q.is_empty()
                    && !r.name.to_lowercase().contains(&q)
                    && !r.proxy_type.to_lowercase().contains(&q)
                {
                    return false;
                }
                true
            })
            .cloned()
            .collect();

        rows.sort_by(|a, b| {
            let ord = match self.sort_key {
                SortKey::Download => a
                    .download_bps
                    .unwrap_or(-1.0)
                    .total_cmp(&b.download_bps.unwrap_or(-1.0)),
                SortKey::Latency => a
                    .latency
                    .unwrap_or(u64::MAX)
                    .cmp(&b.latency.unwrap_or(u64::MAX)),
                SortKey::Jitter => a
                    .jitter
                    .unwrap_or(u64::MAX)
                    .cmp(&b.jitter.unwrap_or(u64::MAX)),
                SortKey::Loss => a
                    .packet_loss
                    .unwrap_or(f64::INFINITY)
                    .total_cmp(&b.packet_loss.unwrap_or(f64::INFINITY)),
                SortKey::Name => a.name.cmp(&b.name),
            };
            if self.sort_desc {
                ord.reverse()
            } else {
                ord
            }
            .then_with(|| a.name.cmp(&b.name))
        });
        rows
    }

    fn toggle_sort(&mut self, key: SortKey) {
        if self.sort_key == key {
            self.sort_desc = !self.sort_desc;
        } else {
            self.sort_key = key;
            self.sort_desc = key == SortKey::Download;
        }
    }
}

impl eframe::App for NodePilotApp {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(c) = &self.cancel {
            c.cancel();
        }
        save_prefs(&self.prefs);
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.apply_theme(ctx);
        self.drain_events();
        if self.testing {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }

        let p = self.palette();

        // Top Header Bar
        egui::TopBottomPanel::top("header")
            .frame(
                Frame::new()
                    .fill(p.card)
                    .inner_margin(Margin::symmetric(18, 12))
                    .stroke(Stroke::new(1.0_f32, p.border)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("⚡ clash-nodepilot")
                            .size(19.0)
                            .strong()
                            .color(p.text),
                    );
                    ui.label(
                        RichText::new("Clash / Mihomo 节点测速与筛选")
                            .size(13.0)
                            .color(p.muted),
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let theme_label = if self.prefs.dark_mode {
                            "☀ 浅色"
                        } else {
                            "🌙 深色"
                        };
                        if ui.button(theme_label).clicked() {
                            self.prefs.dark_mode = !self.prefs.dark_mode;
                            save_prefs(&self.prefs);
                        }
                        if ui
                            .selectable_label(self.show_logs, "📋 日志")
                            .clicked()
                        {
                            self.show_logs = !self.show_logs;
                        }

                        // Core status badge
                        let (badge_txt, badge_fg, badge_bg, tip) = if self.core_checking {
                            (
                                "检测内核中…".to_string(),
                                p.muted,
                                p.card_alt,
                                "正在扫描本机 mihomo 内核".to_string(),
                            )
                        } else if let Some(ref c) = self.core_info {
                            let fname = std::path::Path::new(&c.path)
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("mihomo");
                            (
                                format!("● {}", fname),
                                p.ok,
                                p.ok_bg,
                                format!("{}\n{}", c.path, c.version),
                            )
                        } else {
                            (
                                "● 未找到内核".to_string(),
                                p.bad,
                                p.bad_bg,
                                "未检测到 mihomo 内核，请安装 Clash Verge / Mihomo".to_string(),
                            )
                        };
                        Frame::new()
                            .fill(badge_bg)
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(Margin::symmetric(10, 4))
                            .show(ui, |ui| {
                                ui.label(RichText::new(badge_txt).color(badge_fg).strong().size(12.5))
                                    .on_hover_text(tip);
                            });
                    });
                });
            });

        // Bottom Export & Toast Bar
        egui::TopBottomPanel::bottom("export_bar")
            .frame(
                Frame::new()
                    .fill(p.card)
                    .inner_margin(Margin::symmetric(18, 12))
                    .stroke(Stroke::new(1.0_f32, p.border)),
            )
            .show(ctx, |ui| {
                let match_count = self.export_candidates().len();
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("筛选导出").strong().color(p.text));
                    ui.separator();
                    ui.label(RichText::new("最大延迟(ms):").color(p.muted).size(12.5));
                    ui.add(
                        TextEdit::singleline(&mut self.prefs.max_latency_filter)
                            .desired_width(56.0),
                    );
                    ui.label(RichText::new("最小下载(MB/s):").color(p.muted).size(12.5));
                    ui.add(
                        TextEdit::singleline(&mut self.prefs.min_download_filter)
                            .desired_width(48.0),
                    );
                    ui.label(RichText::new("包含:").color(p.muted).size(12.5));
                    ui.add(
                        TextEdit::singleline(&mut self.prefs.include_regex)
                            .desired_width(82.0)
                            .hint_text("香港|HK"),
                    );
                    ui.label(RichText::new("排除:").color(p.muted).size(12.5));
                    ui.add(
                        TextEdit::singleline(&mut self.prefs.exclude_regex)
                            .desired_width(82.0)
                            .hint_text("过期|1x"),
                    );
                    ui.label(RichText::new("文件名:").color(p.muted).size(12.5));
                    ui.add(
                        TextEdit::singleline(&mut self.output_filename).desired_width(240.0),
                    );
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.prefs.rename, "按地区+速度重命名");
                    ui.checkbox(&mut self.prefs.keep_original_rules, "保留原规则");
                    ui.checkbox(&mut self.prefs.validate_core, "导出前 mihomo -t 校验");
                    ui.checkbox(
                        &mut self.only_export_selected,
                        format!("仅导出勾选 ({})", self.selected.len()),
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let export_btn = egui::Button::new(
                            RichText::new(if self.exporting {
                                "校验写入中…"
                            } else {
                                "💾 校验并导出 YAML"
                            })
                            .strong()
                            .color(Color32::WHITE),
                        )
                        .fill(if match_count > 0 && !self.exporting {
                            p.accent
                        } else {
                            p.border
                        })
                        .corner_radius(CornerRadius::same(7));

                        if ui
                            .add_enabled(match_count > 0 && !self.exporting, export_btn)
                            .clicked()
                        {
                            self.run_export(ctx);
                        }

                        ui.label(
                            RichText::new(format!("符合条件：{} 个", match_count))
                                .strong()
                                .color(if match_count > 0 { p.ok } else { p.muted }),
                        );
                    });
                });

                let mut dismiss_toast = false;
                if let Some((ref msg, is_err, _)) = self.toast {
                    ui.add_space(4.0);
                    Frame::new()
                        .fill(if is_err { p.bad_bg } else { p.ok_bg })
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(msg)
                                        .size(12.5)
                                        .color(if is_err { p.bad } else { p.ok }),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("×")
                                                    .size(14.0)
                                                    .color(if is_err { p.bad } else { p.ok }),
                                            )
                                            .frame(false),
                                        )
                                        .on_hover_text("关闭提示")
                                        .clicked()
                                    {
                                        dismiss_toast = true;
                                    }
                                });
                            });
                        });
                }
                if dismiss_toast {
                    self.toast = None;
                }
            });

        // Main Central Area
        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg).inner_margin(Margin::same(16)))
            .show(ctx, |ui| {
                // 1. Source & Controls Card
                card_frame(p).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("订阅 / 配置文件").strong().color(p.text));
                        let avail = (ui.available_width() - 235.0).max(200.0);
                        ui.add(
                            TextEdit::singleline(&mut self.prefs.source)
                                .desired_width(avail)
                                .hint_text("粘贴订阅链接 (https://...) 或本地 YAML 路径"),
                        );

                        if ui.button("📋 粘贴").clicked() {
                            if let Some(txt) = read_clipboard_text() {
                                self.prefs.source = txt;
                                save_prefs(&self.prefs);
                                self.set_toast("已从剪贴板粘贴订阅来源", false);
                            } else {
                                self.set_toast("剪贴板为空或无法读取", true);
                            }
                        }

                        if self.testing {
                            let label = if self.stopping {
                                "⏳ 停止中…"
                            } else {
                                "■ 停止测速"
                            };
                            let stop_btn = egui::Button::new(
                                RichText::new(label).strong().color(Color32::WHITE),
                            )
                            .fill(if self.stopping { p.muted } else { p.bad })
                            .corner_radius(CornerRadius::same(7));
                            if ui.add_enabled(!self.stopping, stop_btn).clicked() {
                                self.stop_test();
                            }
                        } else {
                            let can_start = self.core_info.is_some();
                            let start_btn = egui::Button::new(
                                RichText::new("▶ 开始测速").strong().color(Color32::WHITE),
                            )
                            .fill(if can_start { p.accent } else { p.border })
                            .corner_radius(CornerRadius::same(7));
                            if ui.add_enabled(can_start, start_btn).clicked() {
                                self.start_test(ctx);
                            }
                        }
                    });

                    ui.add_space(8.0);
                    // Preset selector bar
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("测速模式").color(p.muted).size(13.0));
                        let presets = [
                            (
                                TestPreset::Turbo,
                                "⚡ 极速测速",
                                "1轮延迟/24并发 · 2s下载/12并发 · 跳过预热与重试 · 自动跳过>1.5s节点",
                            ),
                            (
                                TestPreset::Standard,
                                "⚖ 标准测速",
                                "3轮延迟/12并发 · 4s下载/8并发 · 均衡精度与速度",
                            ),
                            (
                                TestPreset::Custom,
                                "🎛 自定义测速",
                                "自由调整并发数、延迟轮数、下载时长、限额与检测项",
                            ),
                        ];
                        for (preset, title, tip) in presets {
                            let selected = self.prefs.preset == preset;
                            let btn = egui::Button::new(
                                RichText::new(title)
                                    .size(13.0)
                                    .strong()
                                    .color(if selected { Color32::WHITE } else { p.text }),
                            )
                            .fill(if selected { p.accent } else { p.card_alt })
                            .stroke(Stroke::new(
                                1.0_f32,
                                if selected { p.accent } else { p.border },
                            ))
                            .corner_radius(CornerRadius::same(7));
                            if ui
                                .add_enabled(!self.testing, btn)
                                .on_hover_text(tip)
                                .clicked()
                            {
                                self.apply_preset(preset);
                            }
                        }

                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(self.preset_summary())
                                .color(p.muted)
                                .size(12.0),
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .selectable_label(
                                    self.show_advanced,
                                    if self.show_advanced {
                                        "⚙ 收起高级设置 ▴"
                                    } else {
                                        "⚙ 高级设置 ▾"
                                    },
                                )
                                .clicked()
                            {
                                self.show_advanced = !self.show_advanced;
                            }
                        });
                    });

                    // Show custom parameters directly when Custom preset is active or advanced is open
                    if self.prefs.preset == TestPreset::Custom || self.show_advanced {
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("节点限额(0=全部):").color(p.muted).size(12.5));
                            if ui
                                .add(
                                    egui::DragValue::new(&mut self.prefs.limit)
                                        .range(0..=2000)
                                        .speed(1),
                                )
                                .on_hover_text("限制仅测试前 N 个节点，可显著节省订阅流量")
                                .changed()
                            {
                                self.prefs.preset = TestPreset::Custom;
                            }

                            ui.separator();
                            ui.label(RichText::new("延迟并发:").color(p.muted).size(12.5));
                            for c in [4usize, 8, 12, 16, 24] {
                                if ui
                                    .selectable_label(
                                        self.prefs.latency_concurrency == c,
                                        format!("{}", c),
                                    )
                                    .clicked()
                                {
                                    self.prefs.latency_concurrency = c;
                                    self.prefs.preset = TestPreset::Custom;
                                }
                            }

                            ui.separator();
                            ui.label(RichText::new("下载并发:").color(p.muted).size(12.5));
                            for c in [2usize, 4, 8, 12, 16] {
                                if ui
                                    .selectable_label(self.prefs.concurrency == c, format!("{}", c))
                                    .clicked()
                                {
                                    self.prefs.concurrency = c;
                                    self.prefs.preset = TestPreset::Custom;
                                }
                            }

                            ui.separator();
                            ui.label(RichText::new("下载时长:").color(p.muted).size(12.5));
                            for d in [2u64, 4, 6, 10] {
                                if ui
                                    .selectable_label(self.prefs.duration_s == d, format!("{}s", d))
                                    .clicked()
                                {
                                    self.prefs.duration_s = d;
                                    self.prefs.preset = TestPreset::Custom;
                                }
                            }
                        });

                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("延迟轮数:").color(p.muted).size(12.5));
                            if ui
                                .add(
                                    egui::DragValue::new(&mut self.prefs.latency_rounds)
                                        .range(1..=10),
                                )
                                .changed()
                            {
                                self.prefs.preset = TestPreset::Custom;
                            }

                            ui.label(RichText::new("跳过高延迟(ms, 0=不跳过):").color(p.muted).size(12.5));
                            if ui
                                .add(
                                    egui::DragValue::new(&mut self.prefs.max_latency_ms)
                                        .range(0..=5000)
                                        .speed(100),
                                )
                                .on_hover_text("延迟高于此值的节点将跳过下载测速，大幅加快整体测速")
                                .changed()
                            {
                                self.prefs.preset = TestPreset::Custom;
                            }

                            ui.separator();
                            if ui
                                .checkbox(&mut self.prefs.upload_enabled, "上传测速")
                                .changed()
                            {
                                self.prefs.preset = TestPreset::Custom;
                            }
                            if ui
                                .checkbox(&mut self.prefs.unlock_enabled, "流媒体解锁")
                                .changed()
                            {
                                self.prefs.preset = TestPreset::Custom;
                            }
                        });
                    }

                    if self.show_advanced {
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("User-Agent:").color(p.muted).size(12.5));
                            ui.add(
                                TextEdit::singleline(&mut self.prefs.user_agent)
                                    .desired_width(180.0),
                            );
                            ui.label(RichText::new("主策略组名:").color(p.muted).size(12.5));
                            ui.add(
                                TextEdit::singleline(&mut self.prefs.group_name)
                                    .desired_width(130.0),
                            );
                            ui.checkbox(&mut self.prefs.include_auto_groups, "生成自动选择/故障转移组");
                        });

                        if self.prefs.unlock_enabled {
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new("解锁检测项:").color(p.muted).size(12.5));
                                for svc in list_services() {
                                    let mut checked =
                                        self.selected_unlock_services.contains(&svc.id);
                                    if ui.checkbox(&mut checked, svc.name).changed() {
                                        if checked {
                                            self.selected_unlock_services.insert(svc.id);
                                        } else {
                                            self.selected_unlock_services.remove(&svc.id);
                                        }
                                    }
                                }
                            });
                        }
                    }
                });

                ui.add_space(10.0);

                // 2. KPI Summary Row + Sleek Custom Progress Bar
                let total = self.results.len();
                let usable_list: Vec<&NodeResult> = self
                    .results
                    .iter()
                    .filter(|r| r.status == "done" && r.latency.is_some())
                    .collect();
                let usable = usable_list.len();
                let failed = total.saturating_sub(usable);
                let with_speed: Vec<&NodeResult> = usable_list
                    .iter()
                    .copied()
                    .filter(|r| r.download_bps.unwrap_or(0.0) > 0.0)
                    .collect();
                let best_node = with_speed.iter().copied().max_by(|a, b| {
                    a.download_bps
                        .unwrap_or(0.0)
                        .total_cmp(&b.download_bps.unwrap_or(0.0))
                });
                let avg_bps = if with_speed.is_empty() {
                    None
                } else {
                    Some(
                        with_speed
                            .iter()
                            .map(|r| r.download_bps.unwrap_or(0.0))
                            .sum::<f64>()
                            / with_speed.len() as f64,
                    )
                };
                let usable_sub = if total > 0 {
                    format!("可用率 {:.0}%", (usable as f64 / total as f64) * 100.0)
                } else {
                    "等待测速".into()
                };
                let best_sub = best_node
                    .map(|n| n.name.clone())
                    .unwrap_or_else(|| "—".into());

                ui.columns(4, |cols| {
                    kpi_card(
                        &mut cols[0],
                        p,
                        "节点总数",
                        if total > 0 { format!("{}", total) } else { "—".into() },
                        p.text,
                        p.border,
                        if self.prefs.limit > 0 {
                            Some(format!("限额前 {} 个", self.prefs.limit))
                        } else {
                            Some("全部节点".into())
                        },
                        None,
                    );
                    kpi_card(
                        &mut cols[1],
                        p,
                        "可用节点",
                        if total > 0 { format!("{}", usable) } else { "—".into() },
                        if usable > 0 { p.ok } else { p.muted },
                        if usable > 0 { p.ok } else { p.border },
                        Some(usable_sub),
                        None,
                    );
                    kpi_card(
                        &mut cols[2],
                        p,
                        "最快节点",
                        best_node
                            .and_then(|n| n.download_bps)
                            .map(fmt_speed)
                            .unwrap_or_else(|| "—".into()),
                        p.accent,
                        p.accent,
                        Some(best_sub),
                        best_node.map(|n| n.name.as_str()),
                    );
                    kpi_card(
                        &mut cols[3],
                        p,
                        "平均下载",
                        avg_bps.map(fmt_speed).unwrap_or_else(|| "—".into()),
                        p.text,
                        p.border,
                        if !with_speed.is_empty() {
                            Some(format!("统计 {} 个测速节点", with_speed.len()))
                        } else {
                            Some("—".into())
                        },
                        None,
                    );
                });

                ui.add_space(8.0);
                let ratio = if self.phase == "finished" {
                    1.0
                } else if self.phase_total > 0 {
                    (self.phase_done as f32 / self.phase_total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let elapsed = self
                    .started_at
                    .filter(|_| self.testing)
                    .map(|t| format!("已用 {:.1}s", t.elapsed().as_secs_f64()));
                draw_progress_strip(
                    ui,
                    p,
                    &self.phase,
                    &self.phase_label,
                    self.phase_done,
                    self.phase_total,
                    ratio,
                    elapsed.as_deref(),
                    self.testing,
                    self.stopping,
                );

                ui.add_space(10.0);

                // 3. Results Table Card
                card_frame(p).show(ui, |ui| {
                    // Search & quick filter row
                    ui.horizontal(|ui| {
                        ui.add(
                            TextEdit::singleline(&mut self.search)
                                .desired_width(240.0)
                                .hint_text("🔍 搜索节点名称 / 协议类型…"),
                        );

                        ui.selectable_value(
                            &mut self.status_filter,
                            StatusFilter::All,
                            format!("全部 ({})", total),
                        );
                        ui.selectable_value(
                            &mut self.status_filter,
                            StatusFilter::Usable,
                            format!("仅可用 ({})", usable),
                        );
                        ui.selectable_value(
                            &mut self.status_filter,
                            StatusFilter::Failed,
                            format!("仅失败 ({})", failed),
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("清空勾选").clicked() {
                                self.selected.clear();
                            }
                            if ui.button("全选可用").clicked() {
                                for r in &self.results {
                                    if r.status == "done" && r.latency.is_some() {
                                        self.selected.insert(r.name.clone());
                                    }
                                }
                            }
                        });
                    });

                    ui.add_space(6.0);
                    let rows = self.visible_rows();
                    let max_speed = self
                        .results
                        .iter()
                        .filter_map(|r| r.download_bps)
                        .fold(1.0_f64, f64::max);

                    if rows.is_empty() {
                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width(), ui.available_height().max(160.0)),
                            Layout::centered_and_justified(egui::Direction::TopDown),
                            |ui| {
                                ui.label(
                                    RichText::new(if self.results.is_empty() {
                                        "暂无测速数据 — 在上方粘贴订阅链接并点击「▶ 开始测速」"
                                    } else {
                                        "当前搜索/筛选条件下没有匹配的节点"
                                    })
                                    .color(p.muted)
                                    .size(14.5),
                                );
                            },
                        );
                    } else {
                        let cur_sort_key = self.sort_key;
                        let cur_sort_desc = self.sort_desc;
                        let sort_arrow = move |key: SortKey| -> &'static str {
                            if cur_sort_key == key {
                                if cur_sort_desc { " ↓" } else { " ↑" }
                            } else {
                                ""
                            }
                        };

                        TableBuilder::new(ui)
                            .striped(true)
                            .resizable(true)
                            .cell_layout(Layout::left_to_right(Align::Center))
                            .column(Column::exact(36.0))
                            .column(Column::exact(28.0))
                            .column(Column::remainder().at_least(220.0))
                            .column(Column::exact(76.0))
                            .column(Column::exact(78.0))
                            .column(Column::exact(68.0))
                            .column(Column::exact(62.0))
                            .column(Column::exact(155.0))
                            .column(Column::exact(165.0))
                            .header(28.0, |mut header| {
                                header.col(|ui| {
                                    ui.label(RichText::new("#").color(p.muted).strong());
                                });
                                header.col(|ui| {
                                    ui.label(RichText::new("选").color(p.muted).strong());
                                });
                                header.col(|ui| {
                                    if ui
                                        .button(
                                            RichText::new(format!("节点名称{}", sort_arrow(SortKey::Name)))
                                                .strong(),
                                        )
                                        .clicked()
                                    {
                                        self.toggle_sort(SortKey::Name);
                                    }
                                });
                                header.col(|ui| {
                                    ui.label(RichText::new("类型").color(p.muted).strong());
                                });
                                header.col(|ui| {
                                    if ui
                                        .button(
                                            RichText::new(format!("延迟{}", sort_arrow(SortKey::Latency)))
                                                .strong(),
                                        )
                                        .clicked()
                                    {
                                        self.toggle_sort(SortKey::Latency);
                                    }
                                });
                                header.col(|ui| {
                                    if ui
                                        .button(
                                            RichText::new(format!("抖动{}", sort_arrow(SortKey::Jitter)))
                                                .strong(),
                                        )
                                        .clicked()
                                    {
                                        self.toggle_sort(SortKey::Jitter);
                                    }
                                });
                                header.col(|ui| {
                                    if ui
                                        .button(
                                            RichText::new(format!("丢包{}", sort_arrow(SortKey::Loss)))
                                                .strong(),
                                        )
                                        .clicked()
                                    {
                                        self.toggle_sort(SortKey::Loss);
                                    }
                                });
                                header.col(|ui| {
                                    if ui
                                        .button(
                                            RichText::new(format!("下载速度{}", sort_arrow(SortKey::Download)))
                                                .strong(),
                                        )
                                        .clicked()
                                    {
                                        self.toggle_sort(SortKey::Download);
                                    }
                                });
                                header.col(|ui| {
                                    ui.label(RichText::new("解锁 / 状态").color(p.muted).strong());
                                });
                            })
                            .body(|body| {
                                body.rows(30.0, rows.len(), |mut row| {
                                    let idx = row.index();
                                    let r = &rows[idx];
                                    let usable = r.status == "done" && r.latency.is_some();

                                    row.col(|ui| {
                                        let col = if usable && idx < 3 && self.sort_key == SortKey::Download && self.sort_desc {
                                            p.warn
                                        } else {
                                            p.muted
                                        };
                                        ui.label(RichText::new(format!("{}", idx + 1)).color(col));
                                    });

                                    row.col(|ui| {
                                        let mut is_sel = self.selected.contains(&r.name);
                                        if ui.add_enabled(usable, egui::Checkbox::without_text(&mut is_sel)).changed() {
                                            if is_sel {
                                                self.selected.insert(r.name.clone());
                                            } else {
                                                self.selected.remove(&r.name);
                                            }
                                        }
                                    });

                                    row.col(|ui| {
                                        let color = if usable { p.text } else { p.muted };
                                        ui.add(
                                            egui::Label::new(RichText::new(&r.name).color(color))
                                                .truncate(),
                                        )
                                        .on_hover_text(&r.name);
                                    });

                                    row.col(|ui| {
                                        Frame::new()
                                            .fill(p.accent_soft)
                                            .corner_radius(CornerRadius::same(5))
                                            .inner_margin(Margin::symmetric(6, 2))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(&r.proxy_type)
                                                        .color(p.accent)
                                                        .size(11.5)
                                                        .strong(),
                                                );
                                            });
                                    });

                                    row.col(|ui| {
                                        let (txt, col) = match r.latency {
                                            Some(v) if v <= 200 => (format!("{} ms", v), p.ok),
                                            Some(v) if v <= 500 => (format!("{} ms", v), p.warn),
                                            Some(v) => (format!("{} ms", v), p.bad),
                                            None => ("—".to_string(), p.muted),
                                        };
                                        ui.label(RichText::new(txt).color(col).monospace());
                                    });

                                    row.col(|ui| {
                                        let txt = r
                                            .jitter
                                            .map(|v| format!("{} ms", v))
                                            .unwrap_or_else(|| "—".into());
                                        ui.label(RichText::new(txt).color(p.muted).monospace());
                                    });

                                    row.col(|ui| {
                                        let (txt, col) = match r.packet_loss {
                                            Some(v) if v <= 0.0 => ("0%".to_string(), p.ok),
                                            Some(v) if v < 30.0 => (format!("{:.0}%", v), p.warn),
                                            Some(v) => (format!("{:.0}%", v), p.bad),
                                            None => ("—".to_string(), p.muted),
                                        };
                                        ui.label(RichText::new(txt).color(col).monospace());
                                    });

                                    row.col(|ui| {
                                        let bps = r.download_bps.unwrap_or(0.0);
                                        let mbs = bps / 1_048_576.0;
                                        let col = if bps <= 0.0 {
                                            p.muted
                                        } else if mbs >= 10.0 {
                                            p.ok
                                        } else if mbs >= 3.0 {
                                            p.warn
                                        } else {
                                            p.bad
                                        };
                                        ui.horizontal(|ui| {
                                            if usable && bps > 0.0 {
                                                let bar_w = ((bps / max_speed) as f32 * 52.0).max(4.0);
                                                let (rect, _) = ui.allocate_exact_size(
                                                    Vec2::new(54.0, 8.0),
                                                    egui::Sense::hover(),
                                                );
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(4),
                                                    p.border,
                                                );
                                                let mut fill_rect = rect;
                                                fill_rect.set_width(bar_w);
                                                ui.painter().rect_filled(
                                                    fill_rect,
                                                    CornerRadius::same(4),
                                                    col,
                                                );
                                            }
                                            ui.label(
                                                RichText::new(if bps > 0.0 {
                                                    fmt_speed(bps)
                                                } else {
                                                    "—".into()
                                                })
                                                .color(col)
                                                .strong()
                                                .monospace(),
                                            );
                                        });
                                    });

                                    row.col(|ui| {
                                        if let Some(ref ul) = r.unlock {
                                            ui.horizontal(|ui| {
                                                for u in ul.iter().filter(|x| x.status == "unlocked").take(4) {
                                                    let short = match u.id.as_str() {
                                                        "chatgpt" => "GPT",
                                                        "claude" => "Claude",
                                                        "gemini" => "Gemini",
                                                        "youtube" => "YT",
                                                        "netflix" => "NF",
                                                        "disney" => "D+",
                                                        "spotify" => "Spot",
                                                        "tiktok" => "TT",
                                                        "primevideo" => "Prime",
                                                        "openai-api" => "OAI",
                                                        "bilibili-hk" => "B站",
                                                        o => o,
                                                    };
                                                    Frame::new()
                                                        .fill(p.ok_bg)
                                                        .corner_radius(CornerRadius::same(4))
                                                        .inner_margin(Margin::symmetric(5, 1))
                                                        .show(ui, |ui| {
                                                            ui.label(
                                                                RichText::new(short)
                                                                    .color(p.ok)
                                                                    .size(11.0),
                                                            )
                                                            .on_hover_text(format!(
                                                                "{}: {}",
                                                                u.name, u.detail
                                                            ));
                                                        });
                                                }
                                            });
                                        } else {
                                            let (st_txt, st_col) = match r.status.as_str() {
                                                "pending" => ("等待中", p.muted),
                                                "testing" => ("测延迟…", p.accent),
                                                "latency-done" => ("待测速", p.accent),
                                                "download" => ("测下载…", p.accent),
                                                "upload" => ("测上传…", p.accent),
                                                "done" => ("可用 ✓", p.ok),
                                                "aborted" => ("已取消", p.muted),
                                                _ => (
                                                    r.error.as_deref().unwrap_or("不可用"),
                                                    p.bad,
                                                ),
                                            };
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(st_txt).color(st_col).size(12.5),
                                                )
                                                .truncate(),
                                            );
                                        }
                                    });
                                });
                            });
                    }
                });
            });

        // Floating Log Window
        if self.show_logs {
            let mut open = self.show_logs;
            egui::Window::new("📋 运行日志")
                .open(&mut open)
                .default_size([640.0, 360.0])
                .resizable(true)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("清空日志").clicked() {
                            self.logs.clear();
                        }
                        ui.label(
                            RichText::new(format!("共 {} 条", self.logs.len()))
                                .color(p.muted)
                                .size(12.0),
                        );
                    });
                    ui.separator();
                    ScrollArea::vertical()
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for line in &self.logs {
                                ui.label(RichText::new(line).monospace().size(12.0));
                            }
                        });
                });
            self.show_logs = open;
        }
    }
}

fn card_frame(p: Palette) -> Frame {
    Frame::new()
        .fill(p.card)
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(1.0_f32, p.border))
        .inner_margin(Margin::same(14))
}

#[allow(clippy::too_many_arguments)]
fn kpi_card(
    ui: &mut egui::Ui,
    p: Palette,
    label: &str,
    value: String,
    val_color: Color32,
    stripe_color: Color32,
    subtitle: Option<String>,
    hover: Option<&str>,
) {
    let resp = Frame::new()
        .fill(p.card)
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(1.0_f32, p.border))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Top subtle accent bar
            let (bar_rect, _) = ui.allocate_exact_size(
                Vec2::new(28.0, 3.0),
                egui::Sense::hover(),
            );
            ui.painter()
                .rect_filled(bar_rect, CornerRadius::same(2), stripe_color);
            ui.add_space(4.0);
            ui.label(RichText::new(label).color(p.muted).size(12.0));
            ui.add_space(1.0);
            ui.label(RichText::new(value).color(val_color).size(20.0).strong());
            if let Some(sub) = subtitle {
                ui.add_space(1.0);
                ui.add(
                    egui::Label::new(RichText::new(sub).color(p.muted).size(11.5)).truncate(),
                );
            }
        });
    if let Some(tip) = hover {
        resp.response.on_hover_text(tip);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_progress_strip(
    ui: &mut egui::Ui,
    p: Palette,
    phase: &str,
    label: &str,
    done: usize,
    total: usize,
    ratio: f32,
    elapsed: Option<&str>,
    testing: bool,
    stopping: bool,
) {
    let bar_color = if stopping {
        p.warn
    } else if testing {
        p.accent
    } else if phase == "finished" {
        p.ok
    } else if phase == "aborted" {
        p.warn
    } else {
        p.muted
    };

    let track_color = p.border;
    let pct = (ratio.clamp(0.0, 1.0) * 100.0).round() as u32;

    Frame::new()
        .fill(p.card)
        .corner_radius(CornerRadius::same(9))
        .stroke(Stroke::new(1.0_f32, p.border))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Row 1: status dot + phase label (left), elapsed + count + percentage (right)
            ui.horizontal(|ui| {
                let (dot_rect, _) =
                    ui.allocate_exact_size(Vec2::new(8.0, 8.0), egui::Sense::hover());
                ui.painter()
                    .circle_filled(dot_rect.center(), 4.0, bar_color);
                ui.add_space(2.0);
                ui.label(
                    RichText::new(label)
                        .size(13.0)
                        .strong()
                        .color(if testing || stopping { p.text } else { p.muted }),
                );
                if let Some(el) = elapsed {
                    ui.label(RichText::new(format!("· {}", el)).size(12.0).color(p.muted));
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{}%", pct))
                            .size(12.5)
                            .strong()
                            .monospace()
                            .color(bar_color),
                    );
                    ui.label(
                        RichText::new(format!("({} / {})", done, total))
                            .size(12.0)
                            .monospace()
                            .color(p.muted),
                    );
                });
            });

            ui.add_space(6.0);
            // Row 2: dedicated full-width rounded progress track (zero text overlap)
            let track_w = ui.available_width().max(60.0);
            let track_h = 7.0;
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(track_w, track_h), egui::Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(rect, CornerRadius::same(4), track_color);

            let clamped = ratio.clamp(0.0, 1.0);
            if clamped > 0.0 {
                let mut fill_rect = rect;
                fill_rect.set_width((rect.width() * clamped).max(6.0));
                painter.rect_filled(fill_rect, CornerRadius::same(4), bar_color);
            } else if testing && !stopping {
                // Indeterminate moving shimmer bar while loading subscription / starting core
                let t = ui.input(|i| i.time) as f32;
                let seg_w = (rect.width() * 0.24).max(36.0);
                let span = (rect.width() - seg_w).max(1.0);
                let pos = ((t * 0.85).sin() * 0.5 + 0.5) * span;
                let mut seg = rect;
                seg.min.x = rect.min.x + pos;
                seg.max.x = (seg.min.x + seg_w).min(rect.max.x);
                painter.rect_filled(seg, CornerRadius::same(4), bar_color);
            }
        });
}

/// Load crisp system CJK fonts (Microsoft YaHei on Windows, Noto/WenQuanYi on Linux)
/// so Chinese text renders sharply with zero missing glyphs.
fn install_system_cjk_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let candidates: &[&str] = &[
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/System/Library/Fonts/PingFang.ttc",
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("cjk_primary".to_owned(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "cjk_primary".to_owned());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push("cjk_primary".to_owned());
            break;
        }
    }

    // Also add Segoe UI Symbol / Emoji fallback on Windows for crisp icons (⚡ 📋 💾 ✓)
    for sym in [
        r"C:\Windows\Fonts\seguisym.ttf",
        r"C:\Windows\Fonts\seguiemj.ttf",
    ] {
        if let Ok(bytes) = std::fs::read(sym) {
            let key = format!("win_sym_{}", sym.len());
            fonts
                .font_data
                .insert(key.clone(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .push(key);
        }
    }

    ctx.set_fonts(fonts);
}

pub fn run_gui(rt: tokio::runtime::Runtime, explicit_core: Option<String>) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("clash-nodepilot · 节点测速与筛选")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([920.0, 600.0]),
        ..Default::default()
    };

    eframe::run_native(
        "clash-nodepilot",
        options,
        Box::new(move |cc| Ok(Box::new(NodePilotApp::new(cc, rt, explicit_core)))),
    )
    .map_err(|e| anyhow!("启动图形界面失败: {}", e))
}
