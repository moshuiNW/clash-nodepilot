// Manage a mihomo core process: generate config, launch with OS job-object
// supervision, expose per-node mixed listeners, and validate exported configs.
use crate::core::subscription::ProxyEntry;
use crate::platform::{apply_no_window, ProcessGuard};
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use futures::stream::{FuturesUnordered, StreamExt};
use serde::Serialize;
use serde_yaml_ng::{Mapping, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};

const MAX_LOG_LINES: usize = 400;

pub fn get_free_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

/// Reserve N distinct ephemeral ports by holding listeners open until all are allocated.
pub fn get_free_ports(count: usize) -> Result<Vec<u16>> {
    let mut listeners = Vec::with_capacity(count);
    let mut ports = Vec::with_capacity(count);
    for _ in 0..count {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        ports.push(listener.local_addr()?.port());
        listeners.push(listener);
    }
    drop(listeners);
    Ok(ports)
}

async fn is_port_open(port: u16, timeout_ms: u64) -> bool {
    tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false)
}

#[derive(Debug, Clone, Serialize)]
pub struct ValidationResult {
    pub ok: bool,
    pub output: String,
}

#[allow(dead_code)]
pub struct StartedCore {
    pub port_map: HashMap<String, u16>,
    pub api_port: u16,
    pub mixed_port: u16,
    pub log_path: PathBuf,
}

pub struct CoreManager {
    pub bin_path: PathBuf,
    pub work_dir: PathBuf,
    child: Option<Child>,
    guard: Option<ProcessGuard>,
    logs: Arc<Mutex<VecDeque<String>>>,
    pub api_port: Option<u16>,
    pub mixed_port: Option<u16>,
    pub started: bool,
}

impl CoreManager {
    pub fn new(bin_path: impl Into<PathBuf>) -> Self {
        let base_dir = std::env::temp_dir().join("nodepilot");
        let work_dir = base_dir.join("core");
        Self {
            bin_path: bin_path.into(),
            work_dir,
            child: None,
            guard: None,
            logs: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_LINES))),
            api_port: None,
            mixed_port: None,
            started: false,
        }
    }

    pub fn push_log(logs: &Arc<Mutex<VecDeque<String>>>, line: &str) {
        let stamp = Utc::now().format("%H:%M:%S");
        let formatted = format!("{} {}", stamp, line);
        if let Ok(mut guard) = logs.lock() {
            guard.push_back(formatted);
            while guard.len() > MAX_LOG_LINES {
                guard.pop_front();
            }
        }
    }

    pub fn get_logs(&self) -> Vec<String> {
        self.logs
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn is_running(&mut self) -> bool {
        if let Some(child) = self.child.as_mut() {
            if let Ok(Some(_)) = child.try_wait() {
                self.started = false;
                self.child = None;
                self.guard = None;
            }
        }
        self.started
    }

    pub async fn start<F>(&mut self, proxies: &[ProxyEntry], mut log_cb: F) -> Result<StartedCore>
    where
        F: FnMut(String),
    {
        if self.started {
            self.stop().await;
        }

        tokio::fs::create_dir_all(&self.work_dir).await?;

        let mixed_port = get_free_port()?;
        let api_port = get_free_port()?;
        let listener_ports = get_free_ports(proxies.len())?;

        let mut port_map: HashMap<String, u16> = HashMap::with_capacity(proxies.len());
        let mut listeners = Vec::with_capacity(proxies.len());
        let mut clean_proxies = Vec::with_capacity(proxies.len());

        for (i, proxy) in proxies.iter().enumerate() {
            let port = listener_ports[i];
            port_map.insert(proxy.name.clone(), port);

            let mut listener = Mapping::new();
            listener.insert(Value::String("name".into()), Value::String(format!("np-{}", i)));
            listener.insert(Value::String("type".into()), Value::String("mixed".into()));
            listener.insert(Value::String("port".into()), Value::Number(port.into()));
            listener.insert(Value::String("listen".into()), Value::String("127.0.0.1".into()));
            listener.insert(Value::String("udp".into()), Value::Bool(false));
            listener.insert(
                Value::String("proxy".into()),
                Value::String(proxy.name.clone()),
            );
            listeners.push(Value::Mapping(listener));
            clean_proxies.push(Value::Mapping(proxy.raw.clone()));
        }

        let config = build_runtime_config(mixed_port, api_port, clean_proxies, listeners);
        let yaml_text = serde_yaml_ng::to_string(&config)?;
        let config_path = self.work_dir.join("config.yaml");
        tokio::fs::write(&config_path, yaml_text).await?;

        let log_path = self.work_dir.join("core.log");
        let _ = tokio::fs::remove_file(&log_path).await;

        let mut cmd = Command::new(&self.bin_path);
        cmd.args(["-d", &self.work_dir.to_string_lossy()])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        apply_no_window(&mut cmd);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动 mihomo 失败: {}", self.bin_path.display()))?;

        let guard = child.id().and_then(ProcessGuard::attach);

        let log_file = Arc::new(Mutex::new(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
                .ok(),
        ));

        if let Some(stdout) = child.stdout.take() {
            let logs = Arc::clone(&self.logs);
            let lf = Arc::clone(&log_file);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    if let Ok(mut f) = lf.lock() {
                        if let Some(file) = f.as_mut() {
                            let _ = writeln!(file, "{}", line);
                        }
                    }
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        Self::push_log(&logs, trimmed);
                    }
                }
            });
        }

        if let Some(stderr) = child.stderr.take() {
            let logs = Arc::clone(&self.logs);
            let lf = Arc::clone(&log_file);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    if let Ok(mut f) = lf.lock() {
                        if let Some(file) = f.as_mut() {
                            let _ = writeln!(file, "{}", line);
                        }
                    }
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        Self::push_log(&logs, trimmed);
                    }
                }
            });
        }

        self.child = Some(child);
        self.guard = guard;
        self.api_port = Some(api_port);
        self.mixed_port = Some(mixed_port);
        self.started = true;

        // Wait for API port to accept connections.
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut ready = false;
        while Instant::now() < deadline {
            if is_port_open(api_port, 300).await {
                ready = true;
                break;
            }
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    self.started = false;
                    let recent: Vec<String> = self.get_logs().into_iter().rev().take(12).rev().collect();
                    return Err(anyhow!(
                        "mihomo 启动即退出 (code={:?})。日志:\n{}",
                        status.code(),
                        recent.join("\n")
                    ));
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }

        if !ready {
            let recent: Vec<String> = self.get_logs().into_iter().rev().take(12).rev().collect();
            self.stop().await;
            return Err(anyhow!(
                "mihomo API 端口未就绪 ({})。日志:\n{}",
                api_port,
                recent.join("\n")
            ));
        }

        // Parallel port readiness check (far faster than sequential polling).
        let mut bound: HashSet<String> = HashSet::with_capacity(port_map.len());
        let bind_deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < bind_deadline && bound.len() < port_map.len() {
            let mut probes = FuturesUnordered::new();
            for (name, &port) in &port_map {
                if !bound.contains(name) {
                    let n = name.clone();
                    probes.push(async move { (n, is_port_open(port, 350).await) });
                }
            }
            while let Some((name, ok)) = probes.next().await {
                if ok {
                    bound.insert(name);
                }
            }
            if bound.len() < port_map.len() {
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
        }

        let missing: Vec<String> = port_map
            .keys()
            .filter(|n| !bound.contains(*n))
            .cloned()
            .collect();
        if !missing.is_empty() {
            Self::push_log(&self.logs, &format!("警告: {} 个监听端口未就绪", missing.len()));
            for name in missing {
                port_map.remove(&name);
            }
        }

        log_cb(format!(
            "内核已启动: API {}, 可用节点端口 {}/{}",
            api_port,
            port_map.len(),
            proxies.len()
        ));

        Ok(StartedCore {
            port_map,
            api_port,
            mixed_port,
            log_path,
        })
    }

    pub async fn stop(&mut self) {
        self.started = false;
        // Dropping the Job Object on Windows immediately kills the child tree.
        self.guard = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
    }
}

impl Drop for CoreManager {
    fn drop(&mut self) {
        self.guard = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
    }
}

/// Validate a YAML configuration using the real mihomo binary (`mihomo -d <dir> -t`).
pub async fn validate_config_with_core(bin_path: &Path, yaml_content: &str) -> Result<ValidationResult> {
    let uniq = format!(
        "nodepilot-validate-{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );
    let scratch_dir = std::env::temp_dir().join(uniq);
    tokio::fs::create_dir_all(&scratch_dir).await?;
    let cfg_path = scratch_dir.join("config.yaml");
    tokio::fs::write(&cfg_path, yaml_content).await?;

    let mut cmd = Command::new(bin_path);
    cmd.args(["-d", &scratch_dir.to_string_lossy(), "-t"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window(&mut cmd);

    let res = tokio::time::timeout(Duration::from_secs(30), cmd.output()).await;
    let _ = tokio::fs::remove_dir_all(&scratch_dir).await;

    let output = res
        .map_err(|_| anyhow!("mihomo -t 校验超时"))?
        .with_context(|| format!("无法执行内核校验: {}", bin_path.display()))?;

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let significant: Vec<&str> = combined
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.contains("level=info"))
        .take(12)
        .collect();

    Ok(ValidationResult {
        ok: output.status.success(),
        output: if significant.is_empty() {
            if output.status.success() {
                "configuration test is successful".to_string()
            } else {
                combined.trim().to_string()
            }
        } else {
            significant.join("\n")
        },
    })
}

fn build_runtime_config(
    mixed_port: u16,
    api_port: u16,
    proxies: Vec<Value>,
    listeners: Vec<Value>,
) -> Value {
    let mut root = Mapping::new();
    root.insert("mixed-port".into(), Value::Number(mixed_port.into()));
    root.insert("allow-lan".into(), Value::Bool(false));
    root.insert("mode".into(), Value::String("rule".into()));
    root.insert("log-level".into(), Value::String("warning".into()));
    root.insert("ipv6".into(), Value::Bool(false));
    root.insert("unified-delay".into(), Value::Bool(true));
    root.insert("tcp-concurrent".into(), Value::Bool(true));
    root.insert(
        "external-controller".into(),
        Value::String(format!("127.0.0.1:{}", api_port)),
    );
    root.insert("external-ui".into(), Value::String(String::new()));

    let mut profile = Mapping::new();
    profile.insert("store-selected".into(), Value::Bool(false));
    profile.insert("store-fake-ip".into(), Value::Bool(false));
    root.insert("profile".into(), Value::Mapping(profile));

    let mut dns = Mapping::new();
    dns.insert("enable".into(), Value::Bool(true));
    dns.insert("ipv6".into(), Value::Bool(false));
    dns.insert("enhanced-mode".into(), Value::String("fake-ip".into()));
    dns.insert("fake-ip-range".into(), Value::String("198.18.0.1/16".into()));
    dns.insert(
        "default-nameserver".into(),
        Value::Sequence(vec![
            Value::String("223.5.5.5".into()),
            Value::String("119.29.29.29".into()),
        ]),
    );
    dns.insert(
        "nameserver".into(),
        Value::Sequence(vec![
            Value::String("https://doh.pub/dns-query".into()),
            Value::String("https://dns.alidns.com/dns-query".into()),
        ]),
    );
    dns.insert("use-hosts".into(), Value::Bool(false));
    root.insert("dns".into(), Value::Mapping(dns));

    root.insert("proxies".into(), Value::Sequence(proxies));
    root.insert("listeners".into(), Value::Sequence(listeners));
    root.insert(
        "rules".into(),
        Value::Sequence(vec![Value::String("MATCH,DIRECT".into())]),
    );

    Value::Mapping(root)
}
