// Fetch and normalize Clash/Mihomo configuration from a URL or local file.
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, ACCEPT_ENCODING, USER_AGENT};
use serde::Serialize;
use serde_yaml_ng::{Mapping, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;
use thiserror::Error;

pub const DEFAULT_UA: &str = "clash-verge/1.3.8";
const MAX_BYTES: usize = 32 * 1024 * 1024;

const MEASURABLE_TYPES: &[&str] = &[
    "ss", "ssr", "vmess", "vless", "trojan", "hysteria", "hysteria2", "tuic",
    "snell", "http", "socks5", "anytls", "mieru", "ssh", "wireguard", "wg",
    "shadowquic", "sudoku", "trusttunnel", "masque", "openvpn", "tailscale",
];

const GROUP_TYPES: &[&str] = &[
    "select", "url-test", "fallback", "load-balance", "relay", "direct", "reject",
    "reject-drop", "compatible", "pass", "rematch",
];

#[derive(Debug, Error)]
pub enum SubscriptionError {
    #[error("{0}")]
    Message(String),
}

#[derive(Debug, Clone)]
pub struct ProxyEntry {
    pub name: String,
    pub proxy_type: String,
    pub server: String,
    pub origin: String,
    /// Full normalized proxy mapping preserving all protocol-specific fields.
    pub raw: Mapping,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProxySummary {
    pub name: String,
    #[serde(rename = "type")]
    pub proxy_type: String,
    pub server: String,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct LoadedSubscription {
    pub proxies: Vec<ProxyEntry>,
    pub warnings: Vec<String>,
    pub source: String,
    pub bytes: usize,
    pub raw_doc: Value,
}

pub fn look_like_url(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.len() >= 7
        && (trimmed[..7].eq_ignore_ascii_case("http://")
            || (trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://")))
}

async fn read_local_file(file_path: &str) -> Result<(String, usize, PathBuf), SubscriptionError> {
    let resolved = std::fs::canonicalize(file_path).unwrap_or_else(|_| PathBuf::from(file_path));
    let meta = tokio::fs::metadata(&resolved)
        .await
        .map_err(|_| SubscriptionError::Message(format!("配置文件不存在: {}", resolved.display())))?;
    if !meta.is_file() {
        return Err(SubscriptionError::Message(format!(
            "不是文件: {}",
            resolved.display()
        )));
    }
    let bytes = tokio::fs::read(&resolved)
        .await
        .map_err(|e| SubscriptionError::Message(format!("读取文件失败: {}", e)))?;
    let len = bytes.len();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok((text, len, resolved))
}

pub async fn fetch_subscription_text<F>(
    url: &str,
    user_agent: &str,
    extra_headers: &[(String, String)],
    retries: usize,
    timeout_ms: u64,
    mut on_attempt: F,
) -> Result<(String, usize), SubscriptionError>
where
    F: FnMut(usize, usize),
{
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .map_err(|e| SubscriptionError::Message(format!("初始化 HTTP 客户端失败: {}", e)))?;

    let mut last_err = String::from("未知错误");
    let total = retries.max(1);

    for attempt in 1..=total {
        on_attempt(attempt, total);

        let mut headers = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(user_agent) {
            headers.insert(USER_AGENT, v);
        }
        headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        for (k, v) in extra_headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                headers.insert(hn, hv);
            }
        }

        match client.get(url).headers(headers).send().await {
            Ok(resp) => {
                if !resp.status().is_success() {
                    last_err = format!("HTTP {}", resp.status());
                } else {
                    match resp.bytes().await {
                        Ok(buf) => {
                            if buf.len() > MAX_BYTES {
                                last_err = format!("响应过大: {} bytes", buf.len());
                            } else if buf.is_empty() {
                                last_err = "响应为空".to_string();
                            } else {
                                let len = buf.len();
                                let text = String::from_utf8_lossy(&buf).into_owned();
                                return Ok((text, len));
                            }
                        }
                        Err(e) => {
                            last_err = if e.is_timeout() {
                                format!("请求超时 ({}ms)", timeout_ms)
                            } else {
                                e.to_string()
                            };
                        }
                    }
                }
            }
            Err(e) => {
                last_err = if e.is_timeout() {
                    format!("请求超时 ({}ms)", timeout_ms)
                } else {
                    e.to_string()
                };
            }
        }

        if attempt < total {
            tokio::time::sleep(Duration::from_millis(600 * attempt as u64)).await;
        }
    }

    Err(SubscriptionError::Message(format!(
        "拉取订阅失败: {}",
        last_err
    )))
}

pub fn parse_yaml(text: &str, label: &str) -> Result<Value, SubscriptionError> {
    let doc: Value = serde_yaml_ng::from_str(text)
        .map_err(|e| SubscriptionError::Message(format!("解析 {} YAML 失败: {}", label, e)))?;
    if !matches!(doc, Value::Mapping(_) | Value::Sequence(_)) {
        return Err(SubscriptionError::Message(format!(
            "{} 不是有效的 YAML 配置",
            label
        )));
    }
    Ok(doc)
}

fn value_as_str<'a>(map: &'a Mapping, key: &str) -> Option<&'a str> {
    map.get(Value::String(key.to_string()))
        .and_then(Value::as_str)
}

fn is_measurable_proxy(map: &Mapping) -> bool {
    let Some(name) = value_as_str(map, "name") else {
        return false;
    };
    if name.is_empty() {
        return false;
    }
    let Some(ptype) = value_as_str(map, "type") else {
        return false;
    };
    let lower = ptype.to_lowercase();
    if lower.is_empty() || GROUP_TYPES.contains(&lower.as_str()) {
        return false;
    }
    if MEASURABLE_TYPES.contains(&lower.as_str()) {
        return true;
    }
    map.contains_key(Value::String("server".to_string()))
}

fn normalize_proxy(raw: &Mapping) -> Mapping {
    let mut m = raw.clone();
    m.remove(Value::String("id".to_string()));
    m.remove(Value::String("display-name".to_string()));
    m
}

fn push_proxy_entry(
    entry: &Value,
    origin: &str,
    proxies: &mut Vec<ProxyEntry>,
    seen_names: &mut HashSet<String>,
    warnings: &mut Vec<String>,
) {
    let Some(map) = entry.as_mapping() else {
        return;
    };
    if !is_measurable_proxy(map) {
        return;
    }
    let mut normalized = normalize_proxy(map);
    let orig_name = value_as_str(&normalized, "name").unwrap_or("").to_string();
    let final_name = if seen_names.contains(&orig_name) {
        let mut n = 2usize;
        let mut cand = format!("{} #{}", orig_name, n);
        while seen_names.contains(&cand) {
            n += 1;
            cand = format!("{} #{}", orig_name, n);
        }
        warnings.push(format!("重名节点 \"{}\" 已重命名为 \"{}\"", orig_name, cand));
        normalized.insert(Value::String("name".into()), Value::String(cand.clone()));
        cand
    } else {
        orig_name
    };

    let proxy_type = value_as_str(&normalized, "type")
        .unwrap_or("")
        .to_string();
    let server = normalized
        .get(Value::String("server".into()))
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => serde_yaml_ng::to_string(other)
                .unwrap_or_default()
                .trim()
                .to_string(),
        })
        .unwrap_or_default();

    seen_names.insert(final_name.clone());
    proxies.push(ProxyEntry {
        name: final_name,
        proxy_type,
        server,
        origin: origin.to_string(),
        raw: normalized,
    });
}

pub async fn collect_proxies<F>(
    doc: &Value,
    user_agent: &str,
    include_providers: bool,
    mut log_cb: F,
) -> (Vec<ProxyEntry>, Vec<String>)
where
    F: FnMut(String),
{
    let mut proxies: Vec<ProxyEntry> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut warnings: Vec<String> = Vec::new();

    if let Some(root) = doc.as_mapping() {
        if let Some(Value::Sequence(list)) = root.get(Value::String("proxies".into())) {
            for entry in list {
                push_proxy_entry(entry, "config", &mut proxies, &mut seen_names, &mut warnings);
            }
        }

        if include_providers {
            if let Some(Value::Mapping(providers)) =
                root.get(Value::String("proxy-providers".into()))
            {
                for (k, v) in providers {
                    let provider_name = k.as_str().unwrap_or("provider");
                    let Some(pmap) = v.as_mapping() else {
                        continue;
                    };

                    if let Some(Value::Sequence(payload)) =
                        pmap.get(Value::String("payload".into()))
                    {
                        let before = proxies.len();
                        for entry in payload {
                            push_proxy_entry(entry, &format!("provider:{}", provider_name), &mut proxies, &mut seen_names, &mut warnings);
                        }
                        log_cb(format!(
                            "Provider \"{}\" 内联节点 {} 个",
                            provider_name,
                            proxies.len() - before
                        ));
                        continue;
                    }

                    if let Some(url) = value_as_str(pmap, "url") {
                        if look_like_url(url) {
                            let mut extra_headers = Vec::new();
                            let mut ua = user_agent.to_string();
                            if let Some(Value::Mapping(hmap)) =
                                pmap.get(Value::String("header".into()))
                            {
                                for (hk, hv) in hmap {
                                    if let Some(hname) = hk.as_str() {
                                        let hval = match hv {
                                            Value::String(s) => s.clone(),
                                            Value::Sequence(seq) => seq
                                                .iter()
                                                .filter_map(Value::as_str)
                                                .collect::<Vec<_>>()
                                                .join(", "),
                                            other => serde_yaml_ng::to_string(other)
                                                .unwrap_or_default()
                                                .trim()
                                                .to_string(),
                                        };
                                        if hname.eq_ignore_ascii_case("user-agent") {
                                            ua = hval;
                                        } else {
                                            extra_headers.push((hname.to_string(), hval));
                                        }
                                    }
                                }
                            }

                            match fetch_subscription_text(
                                url,
                                &ua,
                                &extra_headers,
                                3,
                                20_000,
                                |_, _| {},
                            )
                            .await
                            {
                                Ok((text, _)) => {
                                    match parse_yaml(&text, &format!("provider \"{}\"", provider_name))
                                    {
                                        Ok(pdoc) => {
                                            let list_opt = match &pdoc {
                                                Value::Sequence(seq) => Some(seq),
                                                Value::Mapping(m) => m
                                                    .get(Value::String("proxies".into()))
                                                    .and_then(Value::as_sequence),
                                                _ => None,
                                            };
                                            if let Some(list) = list_opt {
                                                let before = proxies.len();
                                                for entry in list {
                                                    push_proxy_entry(entry, &format!("provider:{}", provider_name), &mut proxies, &mut seen_names, &mut warnings);
                                                }
                                                log_cb(format!(
                                                    "Provider \"{}\" 拉取到 {} 个节点",
                                                    provider_name,
                                                    proxies.len() - before
                                                ));
                                            } else {
                                                warnings.push(format!(
                                                    "Provider \"{}\" 中没有 proxies 列表",
                                                    provider_name
                                                ));
                                            }
                                        }
                                        Err(e) => warnings.push(format!(
                                            "Provider \"{}\" 拉取失败: {}",
                                            provider_name, e
                                        )),
                                    }
                                }
                                Err(e) => warnings.push(format!(
                                    "Provider \"{}\" 拉取失败: {}",
                                    provider_name, e
                                )),
                            }
                        }
                    }
                }
            }
        }
    }

    (proxies, warnings)
}

pub async fn load_proxies<FL, FA>(
    source: &str,
    user_agent: Option<&str>,
    include_providers: bool,
    mut log_cb: FL,
    mut on_attempt: FA,
) -> Result<LoadedSubscription, SubscriptionError>
where
    FL: FnMut(String),
    FA: FnMut(usize, usize),
{
    let ua = user_agent
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_UA);

    let is_url = look_like_url(source);
    let (text, bytes, label) = if is_url {
        let (t, b) = fetch_subscription_text(source, ua, &[], 3, 20_000, &mut on_attempt).await?;
        (t, b, "订阅".to_string())
    } else {
        let (t, b, _) = read_local_file(source).await?;
        let fname = Path::new(source)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("config")
            .to_string();
        (t, b, fname)
    };

    let doc = parse_yaml(&text, &label)?;
    let (proxies, warnings) = collect_proxies(&doc, ua, include_providers, &mut log_cb).await;

    if proxies.is_empty() {
        return Err(SubscriptionError::Message(
            "配置中未找到可测速的节点。请确认订阅返回的是 Clash/Mihomo 格式（含 proxies 或 proxy-providers）。".to_string(),
        ));
    }

    Ok(LoadedSubscription {
        proxies,
        warnings,
        source: source.to_string(),
        bytes,
        raw_doc: doc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_collect_proxies_dedup_and_filter() {
        let yaml = r#"
proxies:
  - name: "HK 01"
    type: vless
    server: hk1.example.invalid
    port: 443
    id: should-be-stripped
  - name: "HK 01"
    type: trojan
    server: hk2.example.invalid
    port: 443
  - name: "AutoGroup"
    type: url-test
"#;
        let doc = parse_yaml(yaml, "test").unwrap();
        let (proxies, warnings) = collect_proxies(&doc, DEFAULT_UA, true, |_| {}).await;
        assert_eq!(proxies.len(), 2);
        assert_eq!(proxies[0].name, "HK 01");
        assert_eq!(proxies[1].name, "HK 01 #2");
        assert!(!proxies[0].raw.contains_key(Value::String("id".into())));
        assert_eq!(warnings.len(), 1);
    }
}
