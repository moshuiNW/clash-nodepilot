// Speed-test engine: orchestrates latency / download / upload / unlock / IP-purity phases
// across per-node ports with bounded concurrency, subnet interleaving, traffic/early-stop fuses,
// and throttled snapshot updates.
use crate::core::stats::{bytes_to_mbs, median, sample_stdev};
use crate::core::subscription::ProxyEntry;
use crate::core::tunnel::{
    probe_latency_opts, timed_download_multi, timed_upload_with_opts, TunnelErrorKind,
};
use crate::core::unlock::{check_node, query_exit_ip, IpQualityInfo, UnlockResult};
use chrono::Utc;
use futures::stream::{self, StreamExt};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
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
    /// Number of nodes tested concurrently during download phase.
    /// Defaults to 1 so nodes never contend for the user's local downlink bandwidth.
    pub download_concurrency: usize,
    /// Number of parallel HTTP streams opened per node during download phase (1..=6)
    /// to saturate high-BDP / long-fat-network links.
    pub download_streams: usize,
    pub download_duration_ms: u64,
    pub download_timeout_bonus_ms: u64,
    /// Per-node download byte cap (0 = unlimited). Defaults to 50 MiB to prevent burning quota.
    pub download_max_bytes: u64,
    /// Global traffic fuse across download + upload phases (0 = unlimited).
    pub total_traffic_cap_bytes: u64,
    /// Early-stop download phase once N nodes reach `early_stop_min_mbs` (0 = disabled).
    pub early_stop_count: usize,
    /// Threshold (MB/s) used by `early_stop_count`.
    pub early_stop_min_mbs: f64,
    pub max_download_fallbacks: usize,
    pub download_url: String,
    pub download_fallback: bool,
    pub upload_enabled: bool,
    pub upload_concurrency: usize,
    pub upload_duration_ms: u64,
    pub upload_bytes: u64,
    pub upload_url: String,
    pub latency_url: String,
    pub max_latency_ms: u64,
    pub unlock_enabled: bool,
    pub unlock_concurrency: usize,
    pub unlock_service_ids: Option<Vec<String>>,
    pub unlock_timeout_ms: u64,
    /// Optional lightweight IP purity check (`ipapi.is` + Google captcha check).
    pub ip_quality_enabled: bool,
    /// Interleave nodes by `/24` IPv4 subnet or host prefix to avoid hammering one PoP.
    pub shuffle_by_subnet: bool,
    /// Verify TLS certificates on proxied HTTPS connections (defaults to `true`).
    pub verify_tls: bool,
}

impl Default for SpeedTestConfig {
    fn default() -> Self {
        Self {
            latency_rounds: 3,
            latency_timeout_ms: 3500,
            latency_concurrency: 12,
            latency_warmup: true,
            latency_retry: true,
            download_concurrency: 1,
            download_streams: 2,
            download_duration_ms: 4000,
            download_timeout_bonus_ms: 5000,
            download_max_bytes: 50 * 1024 * 1024,
            total_traffic_cap_bytes: 0,
            early_stop_count: 0,
            early_stop_min_mbs: 5.0,
            max_download_fallbacks: 2,
            download_url: DEFAULT_DOWNLOAD_URLS[0].to_string(),
            download_fallback: true,
            upload_enabled: false,
            upload_concurrency: 1,
            upload_duration_ms: 5000,
            upload_bytes: 10 * 1024 * 1024,
            upload_url: DEFAULT_UPLOAD_URL.to_string(),
            latency_url: DEFAULT_LATENCY_URL.to_string(),
            max_latency_ms: 0,
            unlock_enabled: false,
            unlock_concurrency: 4,
            unlock_service_ids: None,
            unlock_timeout_ms: 15_000,
            ip_quality_enabled: false,
            shuffle_by_subnet: true,
            verify_tls: true,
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
    #[serde(default)]
    pub upload_bytes: u64,
    pub unlock: Option<Vec<UnlockResult>>,
    pub ip_info: Option<IpQualityInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_error: Option<String>,
    pub status: String,
    pub error: Option<String>,
    pub tested_at: Option<i64>,
}

impl NodeResult {
    /// A latency check alone does not constitute a successful transfer.
    pub fn is_usable(&self) -> bool {
        matches!(self.status.as_str(), "done" | "upload")
            && self.latency.is_some()
            && self
                .download_bps
                .is_some_and(|bps| bps.is_finite() && bps > 0.0)
    }

    pub fn is_failed(&self) -> bool {
        self.status == "error"
    }

    fn fail(&mut self, reason: impl Into<String>) {
        self.status = "error".into();
        self.error = Some(reason.into());
    }

    fn abort(&mut self) {
        self.status = "aborted".into();
        self.error = Some("已取消".into());
    }

    fn skip(&mut self, why: &str) {
        self.status = "skipped".into();
        self.error = Some(format!("未测下载 · {why}"));
    }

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
            upload_bytes: 0,
            unlock: None,
            ip_info: None,
            ip_error: None,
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
    pub total_bytes_used: u64,
    pub early_stopped: bool,
    pub traffic_capped: bool,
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

/// A reservation is held across all fallback URLs for a node and shared by
/// its HTTP streams. Unused bytes are returned on every exit path.
struct TrafficBudget {
    limit: u64,
    available: Mutex<u64>,
    used: AtomicU64,
    changed: tokio::sync::Notify,
}

struct Allowance<'a> {
    budget: &'a TrafficBudget,
    remaining: u64,
}

impl TrafficBudget {
    fn new(limit: u64) -> Self {
        Self {
            limit,
            available: Mutex::new(limit),
            used: AtomicU64::new(0),
            changed: tokio::sync::Notify::new(),
        }
    }

    fn spent(&self) -> bool {
        self.limit != 0 && self.used.load(Ordering::Acquire) >= self.limit
    }

    async fn reserve(&self, request: u64, cancel: &CancellationToken) -> Option<Allowance<'_>> {
        if request == 0 {
            return None;
        }
        loop {
            if cancel.is_cancelled() {
                return None;
            }
            if self.limit == 0 {
                return Some(Allowance {
                    budget: self,
                    remaining: request,
                });
            }
            // Subscribe first so finishing a peer cannot strand this waiter.
            let changed = self.changed.notified();
            {
                let mut available = self.available.lock().unwrap();
                if *available > 0 {
                    let remaining = request.min(*available);
                    *available -= remaining;
                    return Some(Allowance {
                        budget: self,
                        remaining,
                    });
                }
            }
            if self.spent() {
                return None;
            }
            tokio::select! {
                _ = cancel.cancelled()=>return None,
                _ = changed => {}
            }
        }
    }
}

impl Allowance<'_> {
    fn charge(&mut self, bytes: u64) {
        debug_assert!(bytes <= self.remaining);
        self.remaining = self.remaining.saturating_sub(bytes);
        self.budget.used.fetch_add(bytes, Ordering::Release);
    }
}
impl Drop for Allowance<'_> {
    fn drop(&mut self) {
        if self.budget.limit != 0 {
            *self.budget.available.lock().unwrap() += self.remaining;
            self.budget.changed.notify_waiters();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Latency,
    Download,
    Upload,
    Unlock,
    IpQuality,
    Finished,
    Aborted,
}

impl Phase {
    fn id(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Latency => "latency",
            Self::Download => "download",
            Self::Upload => "upload",
            Self::Unlock => "unlock",
            Self::IpQuality => "ip-quality",
            Self::Finished => "finished",
            Self::Aborted => "aborted",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Idle => "等待开始",
            Self::Latency => "延迟测试",
            Self::Download => "下载测速",
            Self::Upload => "上传测速",
            Self::Unlock => "解锁检测",
            Self::IpQuality => "IP 检测",
            Self::Finished => "测速完成",
            Self::Aborted => "已取消",
        }
    }
}

struct EngineInner {
    rows: Vec<Arc<NodeResult>>,
    phase: Phase,
    phase_done: usize,
    phase_total: usize,
    last_emit: Instant,
    budget: Arc<TrafficBudget>,
    early_stopped: bool,
    fast_found: usize,
}

impl EngineInner {
    fn new(rows: Vec<Arc<NodeResult>>, budget: Arc<TrafficBudget>) -> Self {
        Self {
            rows,
            phase: Phase::Idle,
            phase_done: 0,
            phase_total: 0,
            last_emit: Instant::now(),
            budget,
            early_stopped: false,
            fast_found: 0,
        }
    }
    fn running(&self) -> bool {
        !matches!(self.phase, Phase::Idle | Phase::Finished | Phase::Aborted)
    }

    // Hold the mutex only for counters and cheap references. Full row materialization
    // (including service details) and event callbacks happen after unlock.
    fn capture(&self, summary_only: bool) -> CapturedProgress {
        let mut done = 0;
        let mut usable = 0;
        for row in &self.rows {
            if row.is_usable() {
                usable += 1;
                done += 1;
            } else if row.is_failed() {
                done += 1;
            }
        }
        let snapshot = TestSnapshot {
            total: self.rows.len(),
            results: Vec::new(),
            done,
            usable,
            phase: self.phase.id().into(),
            phase_done: self.phase_done,
            phase_total: self.phase_total,
            running: self.running(),
            total_bytes_used: self.budget.used.load(Ordering::Acquire),
            early_stopped: self.early_stopped,
            traffic_capped: self.budget.spent(),
        };
        CapturedProgress {
            snapshot,
            rows: if summary_only {
                Vec::new()
            } else {
                self.rows.clone()
            },
        }
    }
}

struct CapturedProgress {
    snapshot: TestSnapshot,
    rows: Vec<Arc<NodeResult>>,
}

impl CapturedProgress {
    fn into_snapshot(mut self) -> TestSnapshot {
        self.snapshot.results = self.rows.into_iter().map(Arc::unwrap_or_clone).collect();
        self.snapshot
    }
}

/// Extract a coarse network bucket key for subnet interleaving:
/// - IPv4 -> `/24` prefix (`a.b.c`)
/// - IPv6 -> `/48` prefix (first 3 hextets)
/// - Domain -> last two labels (`example.com`)
fn subnet_bucket_key(server: &str) -> String {
    let s = server.trim().trim_matches(|c| c == '[' || c == ']');
    if let Ok(ip) = s.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                format!("v4:{}.{}.{}", o[0], o[1], o[2])
            }
            IpAddr::V6(v6) => {
                let seg = v6.segments();
                format!("v6:{:x}:{:x}:{:x}", seg[0], seg[1], seg[2])
            }
        };
    }
    let lower = s.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('.').filter(|p| !p.is_empty()).collect();
    if parts.len() >= 2 {
        format!("dom:{}.{}", parts[parts.len() - 2], parts[parts.len() - 1])
    } else {
        format!("host:{}", lower)
    }
}

/// Round-robin interleave proxies across `/24` subnet / domain buckets while preserving
/// the relative order inside each bucket (e.g. lowest latency first within each PoP).
pub fn interleave_by_subnet(proxies: Vec<ProxyEntry>) -> Vec<ProxyEntry> {
    interleave(proxies, |p| subnet_bucket_key(&p.server))
}

fn interleave<T>(items: Vec<T>, key: impl Fn(&T) -> String) -> Vec<T> {
    if items.len() <= 2 {
        return items;
    }
    let mut buckets: HashMap<String, VecDeque<T>> = HashMap::new();
    let mut active = VecDeque::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let k = key(&item);
        let queue = buckets.entry(k.clone()).or_default();
        if queue.is_empty() {
            active.push_back(k);
        }
        queue.push_back(item);
    }
    while let Some(k) = active.pop_front() {
        if let Some(queue) = buckets.get_mut(&k) {
            if let Some(item) = queue.pop_front() {
                out.push(item)
            }
            if !queue.is_empty() {
                active.push_back(k);
            }
        }
    }
    out
}

pub struct SpeedTestEngine {
    // Keep overlapping calls from replacing the row indices of a running session.
    run_lock: tokio::sync::Mutex<()>,
    inner: Mutex<EngineInner>,
    summary_only: bool,
}

impl Default for SpeedTestEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeedTestEngine {
    pub fn new() -> Self {
        Self {
            run_lock: tokio::sync::Mutex::new(()),
            inner: Mutex::new(EngineInner::new(
                Vec::new(),
                Arc::new(TrafficBudget::new(0)),
            )),
            summary_only: false,
        }
    }

    /// Omit node details from progress events, keeping run() and snapshot() complete.
    pub fn summary_only(mut self) -> Self {
        self.summary_only = true;
        self
    }

    pub fn snapshot(&self) -> TestSnapshot {
        let progress = self.inner.lock().unwrap().capture(false);
        progress.into_snapshot()
    }

    pub fn is_running(&self) -> bool {
        self.inner.lock().unwrap().running()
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
        let _run = self.run_lock.lock().await;
        let started = Instant::now();
        // Keep ephemeral loopback listeners out of exported endpoint metadata.
        let (rows, ports): (Vec<_>, Vec<_>) = proxies
            .into_iter()
            .filter_map(|proxy| {
                let listener = *port_map.get(&proxy.name)?;
                Some((Arc::new(NodeResult::pending(&proxy, proxy.port)), listener))
            })
            .unzip();
        let budget = Arc::new(TrafficBudget::new(config.total_traffic_cap_bytes));
        *self.inner.lock().unwrap() = EngineInner::new(rows, Arc::clone(&budget));
        let session = Session {
            engine: self,
            config: &config,
            cancel: &cancel,
            emit: &emit,
            budget: &budget,
            ports: &ports,
        };
        let order = session.order((0..ports.len()).collect());
        session.phase(Phase::Latency, order.len());
        stream::iter(order)
            .for_each_concurrent(config.latency_concurrency.clamp(1, 64), |i| {
                session.latency(i)
            })
            .await;
        if !cancel.is_cancelled() {
            let candidates = session.bandwidth_candidates(false);
            let urls = download_urls(&config);
            session.phase(Phase::Download, candidates.len());
            stream::iter(candidates)
                .for_each_concurrent(config.download_concurrency.clamp(1, 16), |i| {
                    session.download(i, &urls)
                })
                .await;
        }
        if !cancel.is_cancelled() && config.upload_enabled {
            let candidates = session.bandwidth_candidates(true);
            session.phase(Phase::Upload, candidates.len());
            stream::iter(candidates)
                .for_each_concurrent(config.upload_concurrency.clamp(1, 3), |i| session.upload(i))
                .await;
        }

        for (phase, enabled, max_concurrency) in [
            (Phase::Unlock, config.unlock_enabled, 16),
            (Phase::IpQuality, config.ip_quality_enabled, 6),
        ] {
            if !enabled || cancel.is_cancelled() {
                continue;
            }
            // Only spend extra probe traffic on nodes that can actually be exported.
            let candidates = session.bandwidth_candidates(true);
            session.phase(phase, candidates.len());
            stream::iter(candidates)
                .for_each_concurrent(config.unlock_concurrency.clamp(1, max_concurrency), |i| {
                    session.inspect(i, phase)
                })
                .await;
        }

        session.finish(started.elapsed());
        self.snapshot()
    }
}

fn download_urls(config: &SpeedTestConfig) -> Vec<&str> {
    let mut urls = vec![config.download_url.as_str()];
    if config.download_fallback {
        for &url in DEFAULT_DOWNLOAD_URLS {
            if urls.len() > config.max_download_fallbacks {
                break;
            }
            if !urls.contains(&url) {
                urls.push(url);
            }
        }
    }
    urls
}

/// All futures in one run borrow the same session. Each candidate settles
/// exactly once in its own phase, independently of its other test outcomes.
struct Session<'a, F> {
    engine: &'a SpeedTestEngine,
    config: &'a SpeedTestConfig,
    cancel: &'a CancellationToken,
    emit: &'a F,
    budget: &'a TrafficBudget,
    ports: &'a [u16],
}

impl<F: Fn(EngineEvent)> Session<'_, F> {
    fn phase(&self, phase: Phase, total: usize) {
        {
            let mut g = self.engine.inner.lock().unwrap();
            g.phase = phase;
            g.phase_total = total;
            g.phase_done = 0;
        }
        (self.emit)(EngineEvent::Phase(PhaseEvent {
            phase: phase.id().into(),
            label: Some(phase.label().into()),
            total: Some(total),
            elapsed_ms: None,
        }));
        self.progress(true);
    }

    fn progress(&self, force: bool) {
        let progress = {
            let mut g = self.engine.inner.lock().unwrap();
            if !force && g.last_emit.elapsed() < Duration::from_millis(100) {
                return;
            }
            g.last_emit = Instant::now();
            g.capture(self.engine.summary_only)
        };
        (self.emit)(EngineEvent::Progress(progress.into_snapshot()));
    }

    fn begin(&self, i: usize, status: &str) {
        {
            let mut g = self.engine.inner.lock().unwrap();
            Arc::make_mut(&mut g.rows[i]).status = status.into();
        }
        self.progress(false);
    }

    fn settle(&self, i: usize, update: impl FnOnce(&mut NodeResult)) {
        let complete = {
            let mut g = self.engine.inner.lock().unwrap();
            let row = Arc::make_mut(&mut g.rows[i]);
            update(row);
            row.tested_at = Some(Utc::now().timestamp_millis());
            g.phase_done += 1;
            g.phase_done == g.phase_total
        };
        self.progress(complete);
    }

    fn finish(&self, elapsed: Duration) {
        let aborted = self.cancel.is_cancelled();
        let phase = if aborted {
            Phase::Aborted
        } else {
            Phase::Finished
        };
        {
            let mut g = self.engine.inner.lock().unwrap();
            for row in &mut g.rows {
                if !matches!(
                    row.status.as_str(),
                    "done" | "error" | "aborted" | "skipped"
                ) {
                    let row = Arc::make_mut(row);
                    if aborted {
                        row.abort();
                    } else {
                        row.fail("未完成");
                    }
                }
            }
            g.phase = phase;
            g.phase_total = g.rows.len();
            g.phase_done = g.rows.iter().filter(|row| row.status != "aborted").count();
        }
        (self.emit)(EngineEvent::Phase(PhaseEvent {
            phase: phase.id().into(),
            label: None,
            total: None,
            elapsed_ms: Some(elapsed.as_millis() as u64),
        }));
        self.progress(true);
    }

    fn order(&self, indices: Vec<usize>) -> Vec<usize> {
        if !self.config.shuffle_by_subnet {
            return indices;
        }
        let rows = self.engine.inner.lock().unwrap().rows.clone();
        interleave(indices, |&i| subnet_bucket_key(&rows[i].server))
    }

    fn bandwidth_candidates(&self, measured: bool) -> Vec<usize> {
        let mut candidates = {
            let g = self.engine.inner.lock().unwrap();
            g.rows
                .iter()
                .enumerate()
                .filter(|(_, r)| {
                    if measured {
                        r.is_usable()
                    } else {
                        r.status == "latency-done"
                    }
                })
                .filter_map(|(i, r)| Some((r.latency?, i)))
                .collect::<Vec<_>>()
        };
        candidates.sort_unstable();
        self.order(candidates.into_iter().map(|(_, i)| i).collect())
    }

    async fn latency(&self, i: usize) {
        if self.cancel.is_cancelled() {
            return;
        }
        self.begin(i, "testing");
        let cfg = self.config;
        let p = probe_latency_opts(
            self.ports[i],
            &cfg.latency_url,
            cfg.latency_rounds.max(1),
            cfg.latency_timeout_ms,
            cfg.latency_warmup,
            cfg.latency_retry,
            cfg.verify_tls,
            self.cancel,
        )
        .await;
        self.settle(i, |r| {
            if self.cancel.is_cancelled() {
                r.abort();
                return;
            }
            if p.samples.is_empty() {
                r.fail("延迟探测失败");
                r.packet_loss = Some(100.0);
                return;
            }
            r.latency = median(&p.samples).map(|v| v.round() as u64);
            r.jitter = (p.samples.len() >= 2).then(|| sample_stdev(&p.samples).round() as u64);
            r.packet_loss = Some(100.0 * p.failures as f64 / p.rounds.max(1) as f64);
            if cfg.max_latency_ms > 0 && r.latency.is_some_and(|v| v > cfg.max_latency_ms) {
                r.skip("延迟超过下载阈值");
            } else {
                r.status = "latency-done".into();
            }
        });
    }

    async fn download(&self, i: usize, urls: &[&str]) {
        let cfg = self.config;
        if self.cancel.is_cancelled() {
            return;
        }
        let request = if cfg.download_max_bytes == 0 {
            u64::MAX
        } else {
            cfg.download_max_bytes
        };
        if self.engine.inner.lock().unwrap().early_stopped {
            self.settle(i, |r| r.skip("已触发达标早停"));
            return;
        }
        let quota = self.budget.reserve(request, self.cancel).await;
        if self.cancel.is_cancelled() {
            return;
        }
        // A peer may have reached the early-stop target while this task waited.
        if self.engine.inner.lock().unwrap().early_stopped {
            self.settle(i, |r| r.skip("已触发达标早停"));
            return;
        }
        let Some(mut quota) = quota else {
            self.settle(i, |r| r.skip("已达总流量上限"));
            return;
        };
        self.begin(i, "download");
        let mut consumed = 0;
        let mut last_error = None;
        for &url in urls {
            if quota.remaining == 0 || self.cancel.is_cancelled() {
                break;
            }
            let max_bytes = (quota.remaining != u64::MAX).then_some(quota.remaining);
            let res = timed_download_multi(
                url,
                self.ports[i],
                cfg.download_streams,
                cfg.download_duration_ms
                    .saturating_add(cfg.download_timeout_bonus_ms),
                max_bytes,
                Some(cfg.download_duration_ms),
                cfg.verify_tls,
                self.cancel,
            )
            .await;
            quota.charge(res.bytes);
            consumed += res.bytes;
            if self.cancel.is_cancelled() || res.aborted {
                break;
            }
            if res.ok && res.sample_bytes > 0 {
                let bps = rate(res.sample_bytes, res.transfer_ms, res.total_ms);
                if cfg.early_stop_count > 0
                    && bytes_to_mbs(bps, 1000.0) >= cfg.early_stop_min_mbs.max(0.0)
                {
                    let mut g = self.engine.inner.lock().unwrap();
                    g.fast_found += 1;
                    g.early_stopped = g.fast_found >= cfg.early_stop_count;
                }
                self.settle(i, |r| {
                    r.download_bps = Some(bps);
                    r.download_url = Some(url.to_string());
                    r.download_bytes = consumed;
                    r.status = "done".into();
                });
                return;
            }
            last_error = res.error;
            if res.error_kind == TunnelErrorKind::ProxyLayer {
                break;
            }
        }
        self.settle(i, |r| {
            r.download_bytes = consumed;
            if self.cancel.is_cancelled() {
                r.abort();
            } else {
                r.fail(last_error.unwrap_or_else(|| "下载未取得有效样本".into()));
            }
        });
    }

    async fn upload(&self, i: usize) {
        let cfg = self.config;
        if self.cancel.is_cancelled() {
            return;
        }
        let Some(mut quota) = self.budget.reserve(cfg.upload_bytes, self.cancel).await else {
            if !self.cancel.is_cancelled() {
                self.settle(i, |r| r.error = Some("上传已跳过，未分配流量额度".into()));
            }
            return;
        };
        self.begin(i, "upload");
        let max_ms = cfg.upload_duration_ms.max(1000);
        let res = timed_upload_with_opts(
            &cfg.upload_url,
            self.ports[i],
            quota.remaining,
            Some(max_ms),
            max_ms.saturating_add(8000),
            cfg.verify_tls,
            self.cancel,
        )
        .await;
        quota.charge(res.bytes);
        self.settle(i, |r| {
            // A failed optional upload must not invalidate a valid download.
            r.status = "done".into();
            r.upload_bytes = res.bytes;
            if self.cancel.is_cancelled() || res.aborted {
                r.error = Some("上传已取消".into());
            } else if res.ok && res.bytes > 0 {
                r.upload_bps = Some(rate(res.bytes, res.transfer_ms, res.total_ms));
            } else {
                r.error = Some(format!(
                    "上传失败 · {}",
                    res.error.as_deref().unwrap_or("无有效样本")
                ));
            }
        });
    }

    async fn inspect(&self, i: usize, phase: Phase) {
        if self.cancel.is_cancelled() {
            return;
        }
        let cfg = self.config;
        if phase == Phase::Unlock {
            let checks = check_node(
                self.ports[i],
                cfg.unlock_service_ids.as_deref(),
                cfg.unlock_timeout_ms,
                cfg.verify_tls,
                self.cancel,
            )
            .await;
            self.settle(i, |r| r.unlock = Some(checks));
        } else {
            let info = query_exit_ip(
                self.ports[i],
                cfg.unlock_timeout_ms.min(12000),
                cfg.verify_tls,
                self.cancel,
            )
            .await;
            self.settle(i, |r| match info {
                Ok(ip) => r.ip_info = Some(ip),
                Err(reason) => r.ip_error = Some(reason),
            });
        }
    }
}

fn rate(bytes: u64, transfer_ms: f64, total_ms: f64) -> f64 {
    let window = if transfer_ms > 200.0 {
        transfer_ms
    } else {
        total_ms.max(1.0)
    };
    bytes as f64 * 1000.0 / window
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
    pub exclude_datacenter: bool,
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
            exclude_datacenter: false,
        }
    }
}

/// Build once per change and use the identical predicate for preview and export.
#[derive(Debug, Clone)]
pub struct CompiledFilters {
    filters: ExportFilters,
    include: Option<Regex>,
    exclude: Option<Regex>,
}

fn compile_pattern(pattern: &str) -> Result<Option<Regex>, String> {
    if pattern.is_empty() {
        return Ok(None);
    }
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .map(Some)
        .map_err(|e| e.to_string())
}

pub fn validate_filter_regex(pattern: &str) -> Result<(), String> {
    compile_pattern(pattern).map(|_| ())
}

impl CompiledFilters {
    pub fn new(filters: &ExportFilters) -> Result<Self, String> {
        if [filters.min_download_mbs, filters.min_upload_mbs]
            .iter()
            .any(|v| !v.is_finite() || *v < 0.0)
        {
            return Err("速度阈值必须是非负有限数".into());
        }
        if !(0.0..=100.0).contains(&filters.max_packet_loss) {
            return Err("探测失败率应在 0 到 100 之间".into());
        }
        Ok(Self {
            filters: filters.clone(),
            include: compile_pattern(&filters.name_regex)
                .map_err(|e| format!("包含表达式无效 · {e}"))?,
            exclude: compile_pattern(&filters.exclude_regex)
                .map_err(|e| format!("排除表达式无效 · {e}"))?,
        })
    }

    pub fn matches(&self, r: &NodeResult) -> bool {
        self.exclusion(r).is_none()
    }

    pub fn exclusion(&self, r: &NodeResult) -> Option<&'static str> {
        let f = &self.filters;
        if f.only_working && !r.is_usable() {
            return Some("未取得有效下载样本");
        }
        if f.max_latency_ms > 0 && !r.latency.is_some_and(|ms| ms <= f.max_latency_ms) {
            return Some("延迟超出导出上限");
        }
        if r.packet_loss.unwrap_or(100.0) > f.max_packet_loss {
            return Some("探测失败率超出上限");
        }
        if bytes_to_mbs(r.download_bps.unwrap_or_default(), 1000.0) < f.min_download_mbs
            || bytes_to_mbs(r.upload_bps.unwrap_or_default(), 1000.0) < f.min_upload_mbs
        {
            return Some("速度低于导出下限");
        }
        if self
            .include
            .as_ref()
            .is_some_and(|rx| !rx.is_match(&r.name))
            || self.exclude.as_ref().is_some_and(|rx| rx.is_match(&r.name))
        {
            return Some("名称与导出条件不符");
        }
        if f.exclude_datacenter
            && !r
                .ip_info
                .as_ref()
                .is_some_and(IpQualityInfo::passes_datacenter_filter)
        {
            return Some("出口为机房、代理、VPN 或缺少分类信息");
        }
        let checks = r.unlock.as_deref().unwrap_or_default();
        (!f.require_unlock
            .iter()
            .all(|id| checks.iter().any(|u| u.id == *id && u.status == "unlocked")))
        .then_some("未通过指定服务检测")
    }
}

/// Convenience wrapper. Invalid conditions must never widen the export set.
pub fn apply_filters(results: &[NodeResult], filters: &ExportFilters) -> Vec<NodeResult> {
    let Ok(compiled) = CompiledFilters::new(filters) else {
        return Vec::new();
    };
    results
        .iter()
        .filter(|r| compiled.matches(r))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_yaml_ng::Mapping;

    fn mk_proxy(name: &str, server: &str) -> ProxyEntry {
        ProxyEntry {
            name: name.to_string(),
            proxy_type: "ss".to_string(),
            server: server.to_string(),
            port: 443,
            origin: "inline".to_string(),
            raw: Mapping::new(),
        }
    }

    #[test]
    fn test_interleave_by_subnet_spreads_same_cidr24() {
        let input = vec![
            mk_proxy("hk-1", "1.2.3.10"),
            mk_proxy("hk-2", "1.2.3.11"),
            mk_proxy("hk-3", "1.2.3.12"),
            mk_proxy("jp-1", "4.5.6.20"),
            mk_proxy("jp-2", "4.5.6.21"),
            mk_proxy("us-1", "7.8.9.30"),
        ];
        let out = interleave_by_subnet(input);
        let names: Vec<&str> = out.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["hk-1", "jp-1", "us-1", "hk-2", "jp-2", "hk-3"]);
    }

    #[test]
    fn test_validate_filter_regex() {
        assert!(validate_filter_regex("").is_ok());
        assert!(validate_filter_regex("HK|JP").is_ok());
        assert!(validate_filter_regex("[unclosed").is_err());
    }

    #[tokio::test]
    async fn budget_reclaims_unused_bytes_and_waits_for_reservations() {
        let cancel = CancellationToken::new();
        let budget = TrafficBudget::new(120);
        let mut first = budget.reserve(100, &cancel).await.unwrap();
        let mut second = budget.reserve(100, &cancel).await.unwrap();
        assert_eq!(second.remaining, 20);
        first.charge(30);
        first.charge(40);
        second.charge(20);
        let waiting = budget.reserve(200, &cancel);
        tokio::pin!(waiting);
        assert!(futures::poll!(&mut waiting).is_pending());
        drop(first);
        let mut returned = waiting.await.unwrap();
        assert_eq!(returned.remaining, 30);
        returned.charge(30);
        assert!(budget.spent());
        assert!(budget.reserve(1, &cancel).await.is_none());
        assert_eq!(budget.used.load(Ordering::Acquire), 120);
    }

    #[tokio::test]
    async fn cancelling_quota_waiters_does_not_spend_budget() {
        let cancel = CancellationToken::new();
        let budget = TrafficBudget::new(16);
        let _held = budget.reserve(16, &cancel).await.unwrap();
        let waiting = budget.reserve(8, &cancel);
        tokio::pin!(waiting);
        assert!(futures::poll!(&mut waiting).is_pending());
        cancel.cancel();
        assert!(waiting.await.is_none());
        assert_eq!(budget.used.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn summary_events_keep_final_rows_and_cancelled_count_is_zero() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let engine = SpeedTestEngine::new().summary_only();
        let snap = engine
            .run(
                vec![mk_proxy("Demo", "localhost")],
                HashMap::from([("Demo".into(), 1234)]),
                SpeedTestConfig::default(),
                cancel,
                |event| {
                    if let EngineEvent::Progress(progress) = event {
                        assert_eq!(progress.total, 1);
                        assert!(progress.results.is_empty());
                    }
                },
            )
            .await;
        assert_eq!(snap.results.len(), 1);
        assert_eq!(snap.results[0].port, 443);
        assert_eq!(snap.results[0].status, "aborted");
        assert_eq!(snap.done, 0);
        assert_eq!(snap.usable, 0);
        assert_eq!(snap.phase_done, 0);
        assert_eq!(snap.phase, "aborted");
    }

    #[test]
    fn only_successful_samples_are_eligible_by_default() {
        let mut r = NodeResult::pending(&mk_proxy("HK", "localhost"), 20000);
        r.latency = Some(20);
        let f = CompiledFilters::new(&ExportFilters::default()).unwrap();
        r.skip("提前停止");
        assert!(!f.matches(&r));
        assert!(!r.is_failed());
        r.status = "done".into();
        assert!(!f.matches(&r));
        r.download_bps = Some(2_000_000.0);
        assert!(f.matches(&r));
        let invalid = ExportFilters {
            name_regex: "[".into(),
            ..Default::default()
        };
        assert!(CompiledFilters::new(&invalid).is_err());
        assert!(apply_filters(std::slice::from_ref(&r), &invalid).is_empty());
        let unknown = ExportFilters {
            exclude_datacenter: true,
            ..Default::default()
        };
        assert!(apply_filters(&[r], &unknown).is_empty());
    }
}
