// Manage a mihomo core process: generate config with random API secret,
// launch with OS process-tree supervision, expose per-node mixed listeners,
// and validate exported configs.
mod native_probe;
pub use native_probe::NativeProbe;

use crate::core::subscription::ProxyEntry;
use crate::platform::{
    apply_no_window, configure_child_process, normalize_path_for_core, ProcessGuard,
};
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use futures::stream::{FuturesUnordered, StreamExt};
use rand::Rng;
use serde::Serialize;
use serde_yaml_ng::{Mapping, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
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

fn generate_session_secret() -> String {
    let mut rng = rand::thread_rng();
    let bytes: [u8; 16] = rng.gen();
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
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

#[derive(Debug, Clone, Default)]
pub struct CoreStartOptions {
    pub ipv6: bool,
}

#[allow(dead_code)]
pub struct StartedCore {
    pub port_map: HashMap<String, u16>,
    pub api_port: u16,
    pub api_secret: String,
    pub mixed_port: u16,
}

pub struct CoreManager {
    pub bin_path: PathBuf,
    work_dir: Option<TempDir>,
    child: Option<Child>,
    guard: Option<ProcessGuard>,
    logs: Arc<Mutex<VecDeque<String>>>,
    pub api_port: Option<u16>,
    pub mixed_port: Option<u16>,
    pub started: bool,
}

impl CoreManager {
    pub fn new(bin_path: impl Into<PathBuf>) -> Self {
        Self {
            bin_path: bin_path.into(),
            work_dir: None,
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
        let formatted = format!("{} {}", stamp, crate::platform::redact(line));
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

    #[allow(dead_code)]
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

    #[allow(dead_code)]
    pub async fn start<F>(&mut self, proxies: &[ProxyEntry], log_cb: F) -> Result<StartedCore>
    where
        F: FnMut(String),
    {
        self.start_with_options(proxies, &CoreStartOptions::default(), log_cb)
            .await
    }

    pub async fn start_with_options<F>(
        &mut self,
        proxies: &[ProxyEntry],
        opts: &CoreStartOptions,
        mut log_cb: F,
    ) -> Result<StartedCore>
    where
        F: FnMut(String),
    {
        anyhow::ensure!(!proxies.is_empty(), "没有可供内核加载的节点");
        for attempt in 0..2 {
            self.stop().await;
            if let Ok(mut logs) = self.logs.lock() {
                logs.clear();
            }
            let result = self.try_start(proxies, opts, &mut log_cb).await;
            let Err(error) = result else { return result };
            self.stop().await;
            let msg = error.to_string().to_lowercase();
            if attempt == 1
                || ![
                    "address already in use",
                    "only one usage",
                    "端口未就绪",
                    "bind:",
                ]
                .iter()
                .any(|part| msg.contains(part))
            {
                return Err(error);
            }
            log_cb("监听端口冲突，正在重新分配端口…".into());
        }
        unreachable!()
    }

    fn collect_log(&self, stream: impl AsyncRead + Unpin + Send + 'static) {
        let logs = Arc::clone(&self.logs);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stream).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let line = line.trim();
                if !line.is_empty() {
                    Self::push_log(&logs, line);
                }
            }
        });
    }

    async fn try_start(
        &mut self,
        proxies: &[ProxyEntry],
        opts: &CoreStartOptions,
        log_cb: &mut impl FnMut(String),
    ) -> Result<StartedCore> {
        let dir = tempfile::Builder::new()
            .prefix("nodepilot-core-")
            .tempdir()?;
        let work_dir = dir.path().to_owned();
        self.work_dir = Some(dir);
        // Hold all listeners across YAML generation to avoid collisions among roles.
        let reservations = (0..proxies.len() + 2)
            .map(|_| TcpListener::bind("127.0.0.1:0"))
            .collect::<std::io::Result<Vec<_>>>()?;
        let mixed_port = reservations[0].local_addr()?.port();
        let api_port = reservations[1].local_addr()?.port();
        let api_secret = generate_session_secret();

        let mut port_map: HashMap<String, u16> = HashMap::with_capacity(proxies.len());
        let mut listeners = Vec::with_capacity(proxies.len());
        let mut clean_proxies = Vec::with_capacity(proxies.len());

        for (i, proxy) in proxies.iter().enumerate() {
            if port_map.contains_key(&proxy.name) {
                continue;
            }
            let port = reservations[i + 2].local_addr()?.port();
            port_map.insert(proxy.name.clone(), port);

            let mut listener = Mapping::new();
            listener.insert(
                Value::String("name".into()),
                Value::String(format!("np-{}", i)),
            );
            listener.insert(Value::String("type".into()), Value::String("mixed".into()));
            listener.insert(Value::String("port".into()), Value::Number(port.into()));
            listener.insert(
                Value::String("listen".into()),
                Value::String("127.0.0.1".into()),
            );
            listener.insert(Value::String("udp".into()), Value::Bool(false));
            listener.insert(
                Value::String("proxy".into()),
                Value::String(proxy.name.clone()),
            );
            listeners.push(Value::Mapping(listener));
            // The native API and the per-node listener must address the same
            // normalized name, including any duplicate suffix assigned at load.
            let mut raw = proxy.raw.clone();
            raw.insert("name".into(), Value::String(proxy.name.clone()));
            clean_proxies.push(Value::Mapping(raw));
        }

        let config = build_runtime_config(
            mixed_port,
            api_port,
            &api_secret,
            opts.ipv6,
            clean_proxies,
            listeners,
        );
        let yaml_text = serde_yaml_ng::to_string(&config)?;
        let config_path = work_dir.join("config.yaml");
        tokio::fs::write(&config_path, yaml_text).await?;

        let work_dir_arg = normalize_path_for_core(&work_dir);
        let mut cmd = Command::new(&self.bin_path);
        cmd.args(["-d", &work_dir_arg])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        configure_child_process(&mut cmd);

        drop(reservations);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动 mihomo 失败: {}", self.bin_path.display()))?;

        let guard = child.id().and_then(ProcessGuard::attach);

        if let Some(stdout) = child.stdout.take() {
            self.collect_log(stdout);
        }
        if let Some(stderr) = child.stderr.take() {
            self.collect_log(stderr);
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
                    let recent: Vec<String> =
                        self.get_logs().into_iter().rev().take(12).rev().collect();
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
            let msg = format!(
                "警告: {} 个监听端口未就绪（可能存在端口竞争或节点配置错误）",
                missing.len()
            );
            Self::push_log(&self.logs, &msg);
            log_cb(msg);
            for name in missing {
                port_map.remove(&name);
            }
        }

        anyhow::ensure!(
            !port_map.is_empty(),
            "所有节点监听端口未就绪，请检查内核是否支持 listeners"
        );
        log_cb(format!(
            "内核已启动: API {} (IPv6={}), 可用节点端口 {}/{}",
            api_port,
            if opts.ipv6 { "开" } else { "关" },
            port_map.len(),
            proxies.len()
        ));

        Ok(StartedCore {
            port_map,
            api_port,
            api_secret,
            mixed_port,
        })
    }

    pub async fn stop(&mut self) {
        self.started = false;
        // Dropping the Job Object (Windows) or Unix ProcessGuard kills the child tree.
        self.guard = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
        self.work_dir.take();
        self.api_port = None;
        self.mixed_port = None;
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
pub async fn validate_config_with_core(
    bin_path: &Path,
    yaml_content: &str,
) -> Result<ValidationResult> {
    let scratch_dir = tempfile::Builder::new()
        .prefix("nodepilot-validate-")
        .tempdir()?;
    let cfg_path = scratch_dir.path().join("config.yaml");
    tokio::fs::write(&cfg_path, yaml_content).await?;
    let scratch_arg = normalize_path_for_core(scratch_dir.path());
    let mut cmd = Command::new(bin_path);
    cmd.args(["-d", &scratch_arg, "-t"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    apply_no_window(&mut cmd);

    let res = tokio::time::timeout(Duration::from_secs(30), cmd.output()).await;

    let output = res
        .map_err(|_| anyhow!("mihomo -t 校验超时"))?
        .with_context(|| format!("无法执行内核校验: {}", bin_path.display()))?;

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let combined = crate::platform::redact(&combined);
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
    api_secret: &str,
    ipv6: bool,
    proxies: Vec<Value>,
    listeners: Vec<Value>,
) -> Value {
    let mut root = Mapping::new();
    root.insert("mixed-port".into(), Value::Number(mixed_port.into()));
    root.insert("allow-lan".into(), Value::Bool(false));
    root.insert("mode".into(), Value::String("rule".into()));
    root.insert("log-level".into(), Value::String("warning".into()));
    root.insert("ipv6".into(), Value::Bool(ipv6));
    root.insert("unified-delay".into(), Value::Bool(true));
    root.insert("tcp-concurrent".into(), Value::Bool(true));
    root.insert(
        "external-controller".into(),
        Value::String(format!("127.0.0.1:{}", api_port)),
    );
    root.insert("secret".into(), Value::String(api_secret.to_string()));
    root.insert("external-ui".into(), Value::String(String::new()));

    let mut profile = Mapping::new();
    profile.insert("store-selected".into(), Value::Bool(false));
    profile.insert("store-fake-ip".into(), Value::Bool(false));
    root.insert("profile".into(), Value::Mapping(profile));

    let mut dns = Mapping::new();
    dns.insert("enable".into(), Value::Bool(true));
    dns.insert("ipv6".into(), Value::Bool(ipv6));
    dns.insert("enhanced-mode".into(), Value::String("fake-ip".into()));
    dns.insert(
        "fake-ip-range".into(),
        Value::String("198.18.0.1/16".into()),
    );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stop_removes_only_its_own_workspace() {
        let mut m = CoreManager::new("unused");
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("config.yaml");
        std::fs::write(&file, "demo").unwrap();
        m.work_dir = Some(tmp);
        m.stop().await;
        assert!(!file.exists());
        m.stop().await;
    }

    #[test]
    fn test_runtime_config_has_secret_and_ipv6() {
        let cfg = build_runtime_config(7890, 9090, "deadbeef", true, vec![], vec![]);
        let map = cfg.as_mapping().unwrap();
        assert_eq!(
            map.get(Value::String("secret".into()))
                .and_then(Value::as_str),
            Some("deadbeef")
        );
        assert_eq!(
            map.get(Value::String("ipv6".into()))
                .and_then(Value::as_bool),
            Some(true)
        );
    }
}
