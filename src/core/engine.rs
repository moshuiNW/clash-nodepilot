// Speed-test engine: orchestrates latency / download / upload / unlock phases
// across per-node ports with bounded concurrency and throttled snapshot updates.
use crate::core::stats::{bytes_to_mbs, median, stdev};
use crate::core::subscription::ProxyEntry;
use crate::core::tunnel::{probe_latency_opts, timed_download, timed_upload};
use crate::core::unlock::{check_node, UnlockResult};
use chrono::Utc;
use futures::stream::{self, StreamExt};
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub const DEFAULT_DOWNLOAD_URLS: &[&str] = &[
    "https://dl.google.com/chrome/mac/universal/stable/GGRO/googlechrome.dmg",
    "https://speed.cloudflare.com/__down?bytes=26214400",
    "https://mirror.nju.edu.cn/ubuntu/ls-lR.gz",
    "https://download.thinkbroadband.com/100MB.zip",
];

pub const DEFAULT_LATENCY_URL: &str = "http://www.gstatic.com/generate_204";
pub const DEFAULT_UPLOAD_URL: &str = "https://speed.cloudflare.com/__up";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpeedTestConfig {
    pub latency_rounds: usize,
    pub latency_timeout_ms: u64,
    pub latency_concurrency: usize,
    pub latency_warmup: bool,
    pub latency_retry: bool,
    pub download_concurrency: usize,
    pub download_duration_ms: u64,
    pub download_timeout_bonus_ms: u64,
    pub max_download_fallbacks: usize,
    pub download_url: String,
    pub download_fallback: bool,
    pub upload_enabled: bool,
    pub upload_duration_ms: u64,
    pub upload_bytes: u64,
    pub upload_url: String,
    pub latency_url: String,
    pub max_latency_ms: u64,
    pub unlock_enabled: bool,
    pub unlock_concurrency: usize,
    pub unlock_service_ids: Option<Vec<String>>,
    pub unlock_timeout_ms: u64,
}

impl Default for SpeedTestConfig {
    fn default() -> Self {
        Self {
            latency_rounds: 3,
            latency_timeout_ms: 3500,
            latency_concurrency: 12,
            latency_warmup: true,
            latency_retry: true,
            download_concurrency: 8,
            download_duration_ms: 4000,
            download_timeout_bonus_ms: 5000,
            max_download_fallbacks: 2,
            download_url: DEFAULT_DOWNLOAD_URLS[0].to_string(),
            download_fallback: true,
            upload_enabled: false,
            upload_duration_ms: 5000,
            upload_bytes: 10 * 1024 * 1024,
            upload_url: DEFAULT_UPLOAD_URL.to_string(),
            latency_url: DEFAULT_LATENCY_URL.to_string(),
            max_latency_ms: 0,
            unlock_enabled: false,
            unlock_concurrency: 4,
            unlock_service_ids: None,
            unlock_timeout_ms: 15_000,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct PartialSpeedTestConfig {
    pub latency_rounds: Option<usize>,
    pub latency_timeout_ms: Option<u64>,
    pub latency_concurrency: Option<usize>,
    pub download_concurrency: Option<usize>,
    pub download_duration_ms: Option<u64>,
    pub download_url: Option<String>,
    pub download_fallback: Option<bool>,
    pub upload_enabled: Option<bool>,
    pub upload_duration_ms: Option<u64>,
    pub upload_bytes: Option<u64>,
    pub upload_url: Option<String>,
    pub latency_url: Option<String>,
    pub max_latency_ms: Option<u64>,
    pub unlock_enabled: Option<bool>,
    pub unlock_concurrency: Option<usize>,
    pub unlock_service_ids: Option<Option<Vec<String>>>,
    pub unlock_timeout_ms: Option<u64>,
}

#[allow(dead_code)]
impl SpeedTestConfig {
    pub fn merge(&mut self, patch: PartialSpeedTestConfig) {
        if let Some(v) = patch.latency_rounds {
            if v > 0 {
                self.latency_rounds = v;
            }
        }
        if let Some(v) = patch.latency_timeout_ms {
            if v > 0 {
                self.latency_timeout_ms = v;
            }
        }
        if let Some(v) = patch.latency_concurrency {
            if v > 0 {
                self.latency_concurrency = v;
            }
        }
        if let Some(v) = patch.download_concurrency {
            if v > 0 {
                self.download_concurrency = v;
            }
        }
        if let Some(v) = patch.download_duration_ms {
            if v > 0 {
                self.download_duration_ms = v;
            }
        }
        if let Some(v) = patch.download_url {
            if !v.trim().is_empty() {
                self.download_url = v.trim().to_string();
            }
        }
        if let Some(v) = patch.download_fallback {
            self.download_fallback = v;
        }
        if let Some(v) = patch.upload_enabled {
            self.upload_enabled = v;
        }
        if let Some(v) = patch.upload_duration_ms {
            if v > 0 {
                self.upload_duration_ms = v;
            }
        }
        if let Some(v) = patch.upload_bytes {
            if v > 0 {
                self.upload_bytes = v;
            }
        }
        if let Some(v) = patch.upload_url {
            if !v.trim().is_empty() {
                self.upload_url = v.trim().to_string();
            }
        }
        if let Some(v) = patch.latency_url {
            if !v.trim().is_empty() {
                self.latency_url = v.trim().to_string();
            }
        }
        if let Some(v) = patch.max_latency_ms {
            self.max_latency_ms = v;
        }
        if let Some(v) = patch.unlock_enabled {
            self.unlock_enabled = v;
        }
        if let Some(v) = patch.unlock_concurrency {
            if v > 0 {
                self.unlock_concurrency = v;
            }
        }
        if let Some(v) = patch.unlock_service_ids {
            self.unlock_service_ids = v;
        }
        if let Some(v) = patch.unlock_timeout_ms {
            if v > 0 {
                self.unlock_timeout_ms = v;
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeResult {
    pub name: String,
    #[serde(rename = "type")]
    pub proxy_type: String,
    pub server: String,
    pub port: u16,
    pub origin: String,
    pub latency: Option<u64>,
    pub jitter: Option<u64>,
    pub packet_loss: Option<f64>,
    pub download_bps: Option<f64>,
    pub download_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    pub upload_bps: Option<f64>,
    pub unlock: Option<Vec<UnlockResult>>,
    pub ip_info: Option<serde_json::Value>,
    pub status: String,
    pub error: Option<String>,
    pub tested_at: Option<i64>,
}

impl NodeResult {
    pub fn pending(proxy: &ProxyEntry, port: u16) -> Self {
        Self {
            name: proxy.name.clone(),
            proxy_type: proxy.proxy_type.clone(),
            server: proxy.server.clone(),
            port,
            origin: proxy.origin.clone(),
            latency: None,
            jitter: None,
            packet_loss: None,
            download_bps: None,
            download_bytes: 0,
            download_url: None,
            upload_bps: None,
            unlock: None,
            ip_info: None,
            status: "pending".to_string(),
            error: None,
            tested_at: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestSnapshot {
    pub results: Vec<NodeResult>,
    pub total: usize,
    pub done: usize,
    pub usable: usize,
    pub phase: String,
    pub phase_done: usize,
    pub phase_total: usize,
    pub running: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhaseEvent {
    pub phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    Progress(TestSnapshot),
    Phase(PhaseEvent),
}

struct EngineInner {
    order: Vec<String>,
    results: HashMap<String, NodeResult>,
    phase: String,
    phase_total: usize,
    running: bool,
    last_emit: Instant,
}

impl EngineInner {
    fn snapshot(&self) -> TestSnapshot {
        let results: Vec<NodeResult> = self
            .order
            .iter()
            .filter_map(|k| self.results.get(k).cloned())
            .collect();
        let is_settled = |s: &str| matches!(s, "done" | "error" | "aborted");
        let is_latency_settled = |s: &str| {
            matches!(
                s,
                "latency-done" | "download" | "upload" | "done" | "error" | "aborted"
            )
        };

        let (phase_total, phase_done) = match self.phase.as_str() {
            "latency" => (
                if self.phase_total > 0 {
                    self.phase_total
                } else {
                    results.len()
                },
                results
                    .iter()
                    .filter(|r| is_latency_settled(&r.status))
                    .count(),
            ),
            "unlock" => (
                if self.phase_total > 0 {
                    self.phase_total
                } else {
                    results.len()
                },
                results
                    .iter()
                    .filter(|r| r.unlock.as_ref().map(|u| !u.is_empty()).unwrap_or(false))
                    .count(),
            ),
            "download" | "upload" => (
                if self.phase_total > 0 {
                    self.phase_total
                } else {
                    results.len()
                },
                results.iter().filter(|r| is_settled(&r.status)).count(),
            ),
            _ => (
                results.len(),
                results.iter().filter(|r| is_settled(&r.status)).count(),
            ),
        };

        let done = results.iter().filter(|r| is_settled(&r.status)).count();
        let usable = results
            .iter()
            .filter(|r| r.status == "done" && r.latency.is_some())
            .count();

        TestSnapshot {
            total: results.len(),
            results,
            done,
            usable,
            phase: self.phase.clone(),
            phase_done,
            phase_total,
            running: self.running,
        }
    }
}

pub struct SpeedTestEngine {
    inner: Arc<Mutex<EngineInner>>,
}

impl SpeedTestEngine {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(EngineInner {
                order: Vec::new(),
                results: HashMap::new(),
                phase: "idle".to_string(),
                phase_total: 0,
                running: false,
                last_emit: Instant::now() - Duration::from_secs(1),
            })),
        }
    }

    pub fn snapshot(&self) -> TestSnapshot {
        self.inner.lock().unwrap().snapshot()
    }

    #[allow(dead_code)]
    pub fn is_running(&self) -> bool {
        self.inner.lock().unwrap().running
    }

    fn emit_throttled<F>(&self, emit: &F, force: bool)
    where
        F: Fn(EngineEvent),
    {
        let snap = {
            let mut g = self.inner.lock().unwrap();
            if !force && g.last_emit.elapsed() < Duration::from_millis(80) {
                return;
            }
            g.last_emit = Instant::now();
            g.snapshot()
        };
        emit(EngineEvent::Progress(snap));
    }

    fn set_phase<F>(&self, phase: &str, label: &str, total: usize, emit: &F)
    where
        F: Fn(EngineEvent),
    {
        {
            let mut g = self.inner.lock().unwrap();
            g.phase = phase.to_string();
            g.phase_total = total;
        }
        emit(EngineEvent::Phase(PhaseEvent {
            phase: phase.to_string(),
            label: Some(label.to_string()),
            total: Some(total),
            elapsed_ms: None,
        }));
    }

    pub async fn run<F>(
        &self,
        proxies: Vec<ProxyEntry>,
        port_map: HashMap<String, u16>,
        config: SpeedTestConfig,
        cancel: CancellationToken,
        emit: F,
    ) -> TestSnapshot
    where
        F: Fn(EngineEvent) + Send + Sync + 'static,
    {
        let emit = Arc::new(emit);
        let testable: Vec<ProxyEntry> = proxies
            .into_iter()
            .filter(|p| port_map.contains_key(&p.name))
            .collect();

        {
            let mut g = self.inner.lock().unwrap();
            g.order = testable.iter().map(|p| p.name.clone()).collect();
            g.results.clear();
            for p in &testable {
                let port = port_map[&p.name];
                g.results.insert(p.name.clone(), NodeResult::pending(p, port));
            }
            g.running = true;
            g.phase = "latency".to_string();
            g.phase_total = testable.len();
        }

        let started = Instant::now();
        self.set_phase("latency", "延迟测试", testable.len(), emit.as_ref());
        self.emit_throttled(emit.as_ref(), true);

        // Phase 1: Latency
        self.phase_latency(&testable, &port_map, &config, &cancel, &emit)
            .await;

        // Phase 2: Download
        if !cancel.is_cancelled() {
            self.phase_download(&testable, &port_map, &config, &cancel, &emit)
                .await;
        }

        // Phase 3: Upload (optional)
        if !cancel.is_cancelled() && config.upload_enabled {
            self.phase_upload(&testable, &port_map, &config, &cancel, &emit)
                .await;
        }

        // Phase 4: Unlock (optional)
        if !cancel.is_cancelled() && config.unlock_enabled {
            self.phase_unlock(&testable, &port_map, &config, &cancel, &emit)
                .await;
        }

        // Finalize: settle every node so nothing stays in a transient state.
        let now_ms = Utc::now().timestamp_millis();
        let aborted = cancel.is_cancelled();
        {
            let mut g = self.inner.lock().unwrap();
            g.running = false;
            for r in g.results.values_mut() {
                if matches!(r.status.as_str(), "done" | "error" | "aborted") {
                    continue;
                }
                if aborted {
                    r.status = "aborted".to_string();
                    if r.error.is_none() {
                        r.error = Some("已取消".to_string());
                    }
                } else if r.latency.is_some() && r.download_bps.is_none() {
                    r.status = "done".to_string();
                    r.download_bps = Some(0.0);
                    if r.error.is_none() {
                        r.error = Some("未测下载（超出延迟阈值）".to_string());
                    }
                } else {
                    r.status = "error".to_string();
                    if r.error.is_none() {
                        r.error = Some("未完成".to_string());
                    }
                }
                if r.tested_at.is_none() {
                    r.tested_at = Some(now_ms);
                }
            }
            g.phase = if aborted { "aborted" } else { "finished" }.to_string();
        }

        let elapsed_ms = started.elapsed().as_millis() as u64;
        emit(EngineEvent::Phase(PhaseEvent {
            phase: if aborted { "aborted" } else { "finished" }.to_string(),
            label: None,
            total: None,
            elapsed_ms: Some(elapsed_ms),
        }));
        self.emit_throttled(emit.as_ref(), true);
        self.snapshot()
    }

    async fn phase_latency<F>(
        &self,
        proxies: &[ProxyEntry],
        port_map: &HashMap<String, u16>,
        config: &SpeedTestConfig,
        cancel: &CancellationToken,
        emit: &Arc<F>,
    ) where
        F: Fn(EngineEvent) + Send + Sync + 'static,
    {
        let conc = config.latency_concurrency.max(1);
        let rounds = config.latency_rounds.max(1);
        let timeout_ms = config.latency_timeout_ms;
        let warmup = config.latency_warmup;
        let retry_on_fail = config.latency_retry;
        let url = config.latency_url.clone();

        stream::iter(proxies.iter().cloned())
            .for_each_concurrent(conc, |proxy| {
                let inner = Arc::clone(&self.inner);
                let cancel = cancel.clone();
                let emit = Arc::clone(emit);
                let url = url.clone();
                let port = port_map[&proxy.name];
                async move {
                    if cancel.is_cancelled() {
                        return;
                    }
                    {
                        let mut g = inner.lock().unwrap();
                        if let Some(r) = g.results.get_mut(&proxy.name) {
                            r.status = "testing".to_string();
                        }
                    }
                    emit_if_due(&inner, emit.as_ref(), false);

                    let probe = probe_latency_opts(
                        port,
                        &url,
                        rounds,
                        timeout_ms,
                        warmup,
                        retry_on_fail,
                        &cancel,
                    )
                    .await;
                    let now_ms = Utc::now().timestamp_millis();

                    {
                        let mut g = inner.lock().unwrap();
                        if let Some(r) = g.results.get_mut(&proxy.name) {
                            if cancel.is_cancelled() {
                                r.status = "aborted".to_string();
                            } else if probe.samples.is_empty() {
                                r.status = "error".to_string();
                                r.error = Some("节点不可用".to_string());
                                r.latency = None;
                                r.jitter = None;
                                r.packet_loss = Some(100.0);
                                r.tested_at = Some(now_ms);
                            } else {
                                r.latency = median(&probe.samples).map(|v| v.round() as u64);
                                r.jitter = Some(stdev(&probe.samples).round() as u64);
                                r.packet_loss = Some(if probe.rounds > 0 {
                                    (probe.failures as f64 / probe.rounds as f64) * 100.0
                                } else {
                                    0.0
                                });
                                r.status = "latency-done".to_string();
                                r.tested_at = Some(now_ms);
                            }
                        }
                    }
                    emit_if_due(&inner, emit.as_ref(), false);
                }
            })
            .await;
    }

    fn candidates_for_bandwidth(&self, proxies: &[ProxyEntry], max_latency_ms: u64) -> Vec<ProxyEntry> {
        let g = self.inner.lock().unwrap();
        let mut cands: Vec<(u64, ProxyEntry)> = proxies
            .iter()
            .filter_map(|p| {
                let r = g.results.get(&p.name)?;
                let lat = r.latency?;
                if max_latency_ms > 0 && lat > max_latency_ms {
                    return None;
                }
                Some((lat, p.clone()))
            })
            .collect();
        cands.sort_by_key(|(lat, _)| *lat);
        cands.into_iter().map(|(_, p)| p).collect()
    }

    async fn phase_download<F>(
        &self,
        proxies: &[ProxyEntry],
        port_map: &HashMap<String, u16>,
        config: &SpeedTestConfig,
        cancel: &CancellationToken,
        emit: &Arc<F>,
    ) where
        F: Fn(EngineEvent) + Send + Sync + 'static,
    {
        let candidates = self.candidates_for_bandwidth(proxies, config.max_latency_ms);
        self.set_phase("download", "下载测速", candidates.len(), emit.as_ref());
        self.emit_throttled(emit.as_ref(), true);

        let mut urls = Vec::new();
        let mut seen = HashSet::new();
        if seen.insert(config.download_url.clone()) {
            urls.push(config.download_url.clone());
        }
        if config.download_fallback && config.max_download_fallbacks > 0 {
            let mut added = 0usize;
            for &u in DEFAULT_DOWNLOAD_URLS {
                if added >= config.max_download_fallbacks {
                    break;
                }
                if seen.insert(u.to_string()) {
                    urls.push(u.to_string());
                    added += 1;
                }
            }
        }
        let urls = Arc::new(urls);
        let conc = config.download_concurrency.max(1);
        let dur_ms = config.download_duration_ms;
        let bonus_ms = config.download_timeout_bonus_ms;
        let fallback = config.download_fallback;

        stream::iter(candidates)
            .for_each_concurrent(conc, |proxy| {
                let inner = Arc::clone(&self.inner);
                let cancel = cancel.clone();
                let emit = Arc::clone(emit);
                let urls = Arc::clone(&urls);
                let port = port_map[&proxy.name];

                async move {
                    if cancel.is_cancelled() {
                        return;
                    }
                    {
                        let mut g = inner.lock().unwrap();
                        if let Some(r) = g.results.get_mut(&proxy.name) {
                            r.status = "download".to_string();
                        }
                    }
                    emit_if_due(&inner, emit.as_ref(), false);

                    let mut last_err = None;
                    for url in urls.iter() {
                        if cancel.is_cancelled() {
                            break;
                        }
                        let res = timed_download(
                            url,
                            port,
                            dur_ms + bonus_ms,
                            None,
                            Some(dur_ms),
                            &[],
                            &cancel,
                        )
                        .await;

                        if cancel.is_cancelled() || res.aborted {
                            let mut g = inner.lock().unwrap();
                            if let Some(r) = g.results.get_mut(&proxy.name) {
                                r.status = "aborted".to_string();
                            }
                            emit_if_due(&inner, emit.as_ref(), false);
                            return;
                        }

                        if res.ok && res.bytes > 0 {
                            let window_ms = if res.transfer_ms > 200.0 {
                                res.transfer_ms
                            } else {
                                res.total_ms.max(1.0)
                            };
                            let bps = res.bytes as f64 / (window_ms / 1000.0);
                            let now_ms = Utc::now().timestamp_millis();
                            {
                                let mut g = inner.lock().unwrap();
                                if let Some(r) = g.results.get_mut(&proxy.name) {
                                    r.download_bytes = res.bytes;
                                    r.download_bps = Some(bps);
                                    r.download_url = Some(url.clone());
                                    r.status = "done".to_string();
                                    r.error = None;
                                    r.tested_at = Some(now_ms);
                                }
                            }
                            emit_if_due(&inner, emit.as_ref(), false);
                            return;
                        }

                        let is_proxy_layer_err = res
                            .error
                            .as_deref()
                            .map(|e| {
                                e.contains("CONNECT rejected")
                                    || e.contains("CONNECT timeout")
                                    || e.contains("CONNECT 读取失败")
                                    || e.contains("CONNECT 写入失败")
                                    || e.contains("CONNECT 连接意外关闭")
                                    || e.contains("代理端口连接失败")
                            })
                            .unwrap_or(false);

                        last_err = res.error;
                        if !fallback || is_proxy_layer_err {
                            let mut g = inner.lock().unwrap();
                            if let Some(r) = g.results.get_mut(&proxy.name) {
                                r.status = "error".to_string();
                                r.error = Some(last_err.unwrap_or_else(|| "下载失败".to_string()));
                                r.tested_at = Some(Utc::now().timestamp_millis());
                            }
                            emit_if_due(&inner, emit.as_ref(), false);
                            return;
                        }
                    }

                    {
                        let mut g = inner.lock().unwrap();
                        if let Some(r) = g.results.get_mut(&proxy.name) {
                            if r.status == "download" {
                                r.status = "done".to_string();
                                r.download_bps = Some(0.0);
                                r.error = Some(last_err.unwrap_or_else(|| "下载测速失败".to_string()));
                                r.tested_at = Some(Utc::now().timestamp_millis());
                            }
                        }
                    }
                    emit_if_due(&inner, emit.as_ref(), false);
                }
            })
            .await;
    }

    async fn phase_upload<F>(
        &self,
        proxies: &[ProxyEntry],
        port_map: &HashMap<String, u16>,
        config: &SpeedTestConfig,
        cancel: &CancellationToken,
        emit: &Arc<F>,
    ) where
        F: Fn(EngineEvent) + Send + Sync + 'static,
    {
        let candidates: Vec<ProxyEntry> = {
            let base = self.candidates_for_bandwidth(proxies, config.max_latency_ms);
            let g = self.inner.lock().unwrap();
            base.into_iter()
                .filter(|p| g.results.get(&p.name).map(|r| r.status == "done").unwrap_or(false))
                .collect()
        };

        self.set_phase("upload", "上传测速", candidates.len(), emit.as_ref());
        self.emit_throttled(emit.as_ref(), true);

        let conc = config.download_concurrency.clamp(1, 3);
        let upload_url = config.upload_url.clone();
        let upload_bytes = config.upload_bytes;
        let timeout_ms = config.upload_duration_ms + 10_000;

        stream::iter(candidates)
            .for_each_concurrent(conc, |proxy| {
                let inner = Arc::clone(&self.inner);
                let cancel = cancel.clone();
                let emit = Arc::clone(emit);
                let upload_url = upload_url.clone();
                let port = port_map[&proxy.name];

                async move {
                    if cancel.is_cancelled() {
                        return;
                    }
                    {
                        let mut g = inner.lock().unwrap();
                        if let Some(r) = g.results.get_mut(&proxy.name) {
                            r.status = "upload".to_string();
                        }
                    }
                    emit_if_due(&inner, emit.as_ref(), false);

                    let res =
                        timed_upload(&upload_url, port, upload_bytes, timeout_ms, &cancel).await;
                    let now_ms = Utc::now().timestamp_millis();
                    {
                        let mut g = inner.lock().unwrap();
                        if let Some(r) = g.results.get_mut(&proxy.name) {
                            if cancel.is_cancelled() || res.aborted {
                                r.status = "aborted".to_string();
                            } else if res.ok && res.bytes > 0 && res.total_ms > 0.0 {
                                r.upload_bps = Some(res.bytes as f64 / (res.total_ms / 1000.0));
                                r.status = "done".to_string();
                            } else {
                                r.upload_bps = Some(0.0);
                                r.status = "done".to_string();
                            }
                            r.tested_at = Some(now_ms);
                        }
                    }
                    emit_if_due(&inner, emit.as_ref(), false);
                }
            })
            .await;
    }

    async fn phase_unlock<F>(
        &self,
        proxies: &[ProxyEntry],
        port_map: &HashMap<String, u16>,
        config: &SpeedTestConfig,
        cancel: &CancellationToken,
        emit: &Arc<F>,
    ) where
        F: Fn(EngineEvent) + Send + Sync + 'static,
    {
        let candidates: Vec<ProxyEntry> = {
            let g = self.inner.lock().unwrap();
            proxies
                .iter()
                .filter(|p| {
                    g.results
                        .get(&p.name)
                        .map(|r| r.latency.is_some())
                        .unwrap_or(false)
                })
                .cloned()
                .collect()
        };

        self.set_phase("unlock", "解锁检测", candidates.len(), emit.as_ref());
        self.emit_throttled(emit.as_ref(), true);

        let conc = config.unlock_concurrency.max(1);
        let timeout_ms = config.unlock_timeout_ms;
        let svc_ids = config.unlock_service_ids.clone();

        stream::iter(candidates)
            .for_each_concurrent(conc, |proxy| {
                let inner = Arc::clone(&self.inner);
                let cancel = cancel.clone();
                let emit = Arc::clone(emit);
                let svc_ids = svc_ids.clone();
                let port = port_map[&proxy.name];

                async move {
                    if cancel.is_cancelled() {
                        return;
                    }
                    let checks =
                        check_node(port, svc_ids.as_deref(), timeout_ms, &cancel).await;
                    {
                        let mut g = inner.lock().unwrap();
                        if let Some(r) = g.results.get_mut(&proxy.name) {
                            r.unlock = Some(checks);
                        }
                    }
                    emit_if_due(&inner, emit.as_ref(), false);
                }
            })
            .await;
    }
}

fn emit_if_due<F: Fn(EngineEvent)>(inner: &Arc<Mutex<EngineInner>>, emit: &F, force: bool) {
    let snap = {
        let mut g = inner.lock().unwrap();
        if !force && g.last_emit.elapsed() < Duration::from_millis(80) {
            return;
        }
        g.last_emit = Instant::now();
        g.snapshot()
    };
    emit(EngineEvent::Progress(snap));
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExportFilters {
    pub max_latency_ms: u64,
    pub min_download_mbs: f64,
    pub min_upload_mbs: f64,
    pub max_packet_loss: f64,
    pub only_working: bool,
    pub name_regex: String,
    pub exclude_regex: String,
    pub require_unlock: Vec<String>,
}

impl Default for ExportFilters {
    fn default() -> Self {
        Self {
            max_latency_ms: 0,
            min_download_mbs: 0.0,
            min_upload_mbs: 0.0,
            max_packet_loss: 100.0,
            only_working: true,
            name_regex: String::new(),
            exclude_regex: String::new(),
            require_unlock: Vec::new(),
        }
    }
}

pub fn apply_filters(results: &[NodeResult], filters: &ExportFilters) -> Vec<NodeResult> {
    let re = if !filters.name_regex.is_empty() {
        RegexBuilder::new(&filters.name_regex)
            .case_insensitive(true)
            .build()
            .ok()
    } else {
        None
    };
    let ex_re = if !filters.exclude_regex.is_empty() {
        RegexBuilder::new(&filters.exclude_regex)
            .case_insensitive(true)
            .build()
            .ok()
    } else {
        None
    };

    results
        .iter()
        .filter(|r| {
            if let Some(ref rx) = re {
                if !rx.is_match(&r.name) {
                    return false;
                }
            }
            if let Some(ref rx) = ex_re {
                if rx.is_match(&r.name) {
                    return false;
                }
            }

            let usable = r.status == "done" && r.latency.is_some();
            if filters.only_working && !usable {
                return false;
            }
            if filters.max_latency_ms > 0 {
                match r.latency {
                    Some(lat) if lat <= filters.max_latency_ms => {}
                    _ => return false,
                }
            }
            if let Some(loss) = r.packet_loss {
                if loss > filters.max_packet_loss {
                    return false;
                }
            }
            if filters.min_download_mbs > 0.0 {
                let mbs = r
                    .download_bps
                    .map(|b| bytes_to_mbs(b, 1000.0))
                    .unwrap_or(0.0);
                if mbs < filters.min_download_mbs {
                    return false;
                }
            }
            if filters.min_upload_mbs > 0.0 {
                let mbs = r
                    .upload_bps
                    .map(|b| bytes_to_mbs(b, 1000.0))
                    .unwrap_or(0.0);
                if mbs < filters.min_upload_mbs {
                    return false;
                }
            }

            if !filters.require_unlock.is_empty() {
                let empty = Vec::new();
                let unlocks = r.unlock.as_ref().unwrap_or(&empty);
                for req_id in &filters.require_unlock {
                    let ok = unlocks
                        .iter()
                        .any(|u| u.id == *req_id && u.status == "unlocked");
                    if !ok {
                        return false;
                    }
                }
            }
            true
        })
        .cloned()
        .collect()
}
