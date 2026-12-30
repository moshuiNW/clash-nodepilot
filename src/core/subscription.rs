// Fetch and normalize Clash/Mihomo configuration from a URL or local file,
// with streaming size enforcement, Base64/URI share-link parsing, local/remote
// proxy-provider support (including filter/exclude-filter/override), and
// optional full-configuration deduplication.
mod provider;
mod uri;

use futures::{stream::FuturesOrdered, StreamExt};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, ACCEPT_ENCODING, USER_AGENT};
use serde::Serialize;
use serde_yaml_ng::{Mapping, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use thiserror::Error;
use tokio::io::AsyncReadExt;
pub use uri::try_parse_uri_subscription;
use url::Url;

pub const DEFAULT_UA: &str = "clash-verge/1.3.8";
const MAX_BYTES: usize = 32 * 1024 * 1024;

const MEASURABLE_TYPES: &[&str] = &[
    "ss",
    "ssr",
    "vmess",
    "vless",
    "trojan",
    "hysteria",
    "hysteria2",
    "tuic",
    "snell",
    "http",
    "socks5",
    "anytls",
    "mieru",
    "ssh",
    "wireguard",
    "wg",
    "shadowquic",
    "sudoku",
    "trusttunnel",
    "masque",
    "openvpn",
    "tailscale",
];

const GROUP_TYPES: &[&str] = &[
    "select",
    "url-test",
    "fallback",
    "load-balance",
    "relay",
    "direct",
    "reject",
    "reject-drop",
    "compatible",
    "pass",
    "rematch",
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
    pub port: u16,
    pub origin: String,
    /// Full normalized proxy mapping preserving all protocol-specific fields.
    pub raw: Mapping,
}

#[derive(Debug, Clone, Serialize)]
#[allow(dead_code)]
pub struct ProxySummary {
    pub name: String,
    #[serde(rename = "type")]
    pub proxy_type: String,
    pub server: String,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct LoadedSubscription {
    pub raw_count: usize,
    pub provider_filtered: usize,
    pub proxies: Vec<ProxyEntry>,
    pub warnings: Vec<String>,
    /// Display label only. Do not copy raw subscription material into logs.
    pub source: String,
    pub bytes: usize,
    pub raw_doc: Value,
}

pub fn look_like_url(s: &str) -> bool {
    let bytes = s.trim().as_bytes();
    bytes
        .get(..7)
        .is_some_and(|x| x.eq_ignore_ascii_case(b"http://"))
        || bytes
            .get(..8)
            .is_some_and(|x| x.eq_ignore_ascii_case(b"https://"))
}

/// A safe display label. Never include the URL path, user info, query or pasted text.
pub fn source_label(source: &str) -> String {
    let s = source.trim();
    if !s.contains(['\n', '\r']) && look_like_url(s) {
        if let Ok(url) = Url::parse(s) {
            if let Some(host) = url.host_str() {
                return format!("远程订阅 · {host}");
            }
        }
        return "远程订阅".into();
    }
    if s.contains(['\n', '\r']) || s.contains("://") || s.starts_with(['[', '{']) {
        return "订阅文本".into();
    }
    if s.contains('.') || s.contains('\\') {
        return "本地文件".into();
    }
    "本地文件或订阅文本".into()
}

async fn read_local_file(path: &Path) -> Result<(String, usize, PathBuf), SubscriptionError> {
    let resolved = tokio::fs::canonicalize(path)
        .await
        .map_err(|_| SubscriptionError::Message("配置文件不存在或无法访问".into()))?;
    let meta = tokio::fs::metadata(&resolved)
        .await
        .map_err(|_| SubscriptionError::Message("读取配置文件信息失败".into()))?;
    if !meta.is_file() {
        return Err(SubscriptionError::Message("请选择文件而非目录".into()));
    }
    if meta.len() > MAX_BYTES as u64 {
        return Err(size_error());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    tokio::fs::File::open(&resolved)
        .await
        .map_err(|e| SubscriptionError::Message(format!("打开文件失败: {e}")))?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| SubscriptionError::Message(format!("读取文件失败: {e}")))?;
    let len = bytes.len();
    if len > MAX_BYTES {
        return Err(size_error());
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok((text, len, resolved))
}

fn size_error() -> SubscriptionError {
    SubscriptionError::Message(format!(
        "订阅内容过大，最多允许 {} MiB",
        MAX_BYTES / (1024 * 1024)
    ))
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
            Ok(mut resp) => {
                if !resp.status().is_success() {
                    last_err = format!("HTTP {}", resp.status());
                } else if resp
                    .content_length()
                    .map(|cl| cl > MAX_BYTES as u64)
                    .unwrap_or(false)
                {
                    last_err = format!(
                        "响应过大: Content-Length 超过 {} MiB 上限",
                        MAX_BYTES / (1024 * 1024)
                    );
                } else {
                    // Stream chunks with strict cumulative size enforcement to prevent OOM.
                    let mut buf = Vec::new();
                    let mut read_err = None;
                    loop {
                        match resp.chunk().await {
                            Ok(Some(chunk)) => {
                                if buf.len().saturating_add(chunk.len()) > MAX_BYTES {
                                    read_err = Some(format!(
                                        "响应体超过 {} MiB 上限，已中止读取",
                                        MAX_BYTES / (1024 * 1024)
                                    ));
                                    break;
                                }
                                buf.extend_from_slice(&chunk);
                            }
                            Ok(None) => break,
                            Err(e) => {
                                read_err = Some(if e.is_timeout() {
                                    format!("请求超时 ({}ms)", timeout_ms)
                                } else {
                                    e.without_url().to_string()
                                });
                                break;
                            }
                        }
                    }
                    if let Some(err) = read_err {
                        last_err = err;
                    } else if buf.is_empty() {
                        last_err = "响应为空".to_string();
                    } else {
                        let len = buf.len();
                        let text = String::from_utf8_lossy(&buf).into_owned();
                        return Ok((text, len));
                    }
                }
            }
            Err(e) => {
                last_err = if e.is_timeout() {
                    format!("请求超时 ({}ms)", timeout_ms)
                } else {
                    e.without_url().to_string()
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
    let doc: Value = serde_yaml_ng::from_str(text).map_err(|e| {
        // YAML diagnostics can echo scalar values from a credential-bearing document.
        let at = e
            .location()
            .map(|loc| format!("（第 {} 行，第 {} 列）", loc.line(), loc.column()))
            .unwrap_or_default();
        SubscriptionError::Message(format!("解析 {label} YAML 失败{at}，请检查格式和缩进"))
    })?;
    if !matches!(doc, Value::Mapping(_) | Value::Sequence(_)) {
        return Err(SubscriptionError::Message(format!(
            "{} 不是有效的 YAML 配置",
            label
        )));
    }
    Ok(doc)
}

fn value_as_str<'a>(map: &'a Mapping, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

fn value_as_port(map: &Mapping) -> u16 {
    match map.get("port") {
        Some(Value::Number(n)) => n.as_u64().and_then(|n| u16::try_from(n).ok()).unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn is_measurable_proxy(map: &Mapping) -> bool {
    let Some(name) = value_as_str(map, "name") else {
        return false;
    };
    if name.trim().is_empty() {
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
    map.contains_key("server")
}

fn push_proxy_entry(
    mut normalized: Mapping,
    origin: &str,
    proxies: &mut Vec<ProxyEntry>,
    seen_names: &mut HashMap<String, usize>,
    warnings: &mut Vec<String>,
) {
    if !is_measurable_proxy(&normalized) {
        return;
    }
    let port = value_as_port(&normalized);
    if normalized.contains_key("port") && port == 0 {
        warnings.push(format!(
            "{origin} 含无效端口，已跳过该节点，端口须为 1–65535"
        ));
        return;
    }
    normalized.remove("id");
    normalized.remove("display-name");
    if port != 0 {
        normalized.insert("port".into(), Value::Number(port.into()));
    }
    let orig_name = value_as_str(&normalized, "name").unwrap_or_default();
    // Keep a per-base cursor: thousands of identical names should require one
    // pass, even when explicitly numbered names were present in the input.
    let mut final_name = orig_name.to_owned();
    if let Some(&next) = seen_names.get(orig_name) {
        let mut n = next;
        loop {
            final_name = format!("{orig_name} #{n}");
            if !seen_names.contains_key(&final_name) {
                break;
            }
            n += 1;
        }
        seen_names.insert(orig_name.to_owned(), n + 1);
        warnings.push(format!("{origin} 含重名节点，已添加后缀 #{n}"));
        normalized.insert("name".into(), Value::String(final_name.clone()));
    }

    let proxy_type = value_as_str(&normalized, "type").unwrap_or("").to_string();
    let server = normalized
        .get("server")
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => serde_yaml_ng::to_string(other)
                .unwrap_or_default()
                .trim()
                .to_string(),
        })
        .unwrap_or_default();

    seen_names.insert(final_name.clone(), 2);
    proxies.push(ProxyEntry {
        name: final_name,
        proxy_type,
        server,
        port,
        origin: origin.to_string(),
        raw: normalized,
    });
}

/// Keep the first occurrence of an identical connection configuration.
/// YAML mappings compare and hash independently of key order, including nested
/// mappings. Only the top-level display name is ignored. Sequence order matters.
pub fn dedup_proxies_by_endpoint(mut proxies: Vec<ProxyEntry>) -> (Vec<ProxyEntry>, usize) {
    let initial = proxies.len();
    let mut seen = HashSet::with_capacity(initial);
    proxies.retain(|p| {
        let mut settings = p.raw.clone();
        settings.remove("name");
        // Older callers may supply only the parsed endpoint. Never collapse
        // incomplete endpoints for which no connection settings are available.
        if settings.is_empty() && (p.proxy_type.is_empty() || p.server.is_empty() || p.port == 0) {
            return true;
        }
        seen.insert((
            p.proxy_type.to_ascii_lowercase(),
            p.server.to_ascii_lowercase(),
            p.port,
            settings,
        ))
    });
    let removed = initial - proxies.len();
    (proxies, removed)
}

pub async fn collect_proxies<F>(
    doc: &Value,
    user_agent: &str,
    include_providers: bool,
    log_cb: F,
) -> (Vec<ProxyEntry>, Vec<String>)
where
    F: FnMut(String),
{
    collect_proxies_with_base(doc, user_agent, include_providers, None, log_cb).await
}

pub async fn collect_proxies_with_base<F>(
    doc: &Value,
    user_agent: &str,
    include_providers: bool,
    base_dir: Option<&Path>,
    log_cb: F,
) -> (Vec<ProxyEntry>, Vec<String>)
where
    F: FnMut(String),
{
    let (proxies, warnings, _, _) =
        collect_counted(doc, user_agent, include_providers, base_dir, log_cb).await;
    (proxies, warnings)
}

async fn collect_counted(
    doc: &Value,
    user_agent: &str,
    include_providers: bool,
    base_dir: Option<&Path>,
    mut log_cb: impl FnMut(String),
) -> (Vec<ProxyEntry>, Vec<String>, usize, usize) {
    let mut raw_count = proxy_list(doc).map_or(0, Vec::len);
    let mut provider_filtered = 0;
    let mut proxies: Vec<ProxyEntry> = Vec::new();
    let mut seen_names = HashMap::new();
    let mut warnings: Vec<String> = Vec::new();

    if let Some(list) = proxy_list(doc) {
        for entry in list.iter().filter_map(Value::as_mapping) {
            push_proxy_entry(
                entry.clone(),
                "config",
                &mut proxies,
                &mut seen_names,
                &mut warnings,
            );
        }
    }
    if include_providers {
        if let Some(providers) = doc.get("proxy-providers").and_then(Value::as_mapping) {
            // Bound concurrency and commit in declaration order, so duplicate
            // suffixes and --limit are independent of provider response times.
            let mut sources = providers.iter().enumerate();
            let mut pending = FuturesOrdered::new();
            loop {
                while pending.len() < 4 {
                    let Some((idx, (key, definition))) = sources.next() else {
                        break;
                    };
                    pending.push_back(provider::load(idx, key, definition, user_agent, base_dir));
                }
                let Some(batch) = pending.next().await else {
                    break;
                };
                raw_count += batch.raw_count;
                provider_filtered += batch.filtered;
                warnings.extend(batch.warnings);
                let before = proxies.len();
                for entry in batch.entries {
                    push_proxy_entry(
                        entry,
                        &batch.origin,
                        &mut proxies,
                        &mut seen_names,
                        &mut warnings,
                    );
                }
                log_cb(format!(
                    "{} 加载 {} 个节点",
                    batch.origin,
                    proxies.len() - before
                ));
            }
        }
    }

    (proxies, warnings, raw_count, provider_filtered)
}

fn proxy_list(doc: &Value) -> Option<&Vec<Value>> {
    doc.as_sequence()
        .or_else(|| doc.get("proxies").and_then(Value::as_sequence))
}

fn parse_document(text: &str, label: &str) -> Result<(Value, usize), SubscriptionError> {
    parse_yaml(text, label)
        .map(|doc| (doc, 0))
        .or_else(|err| uri::parse_counted(text).ok_or(err))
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

    let source = source.trim().trim_start_matches('\u{feff}').trim();
    if source.is_empty() {
        return Err(SubscriptionError::Message(
            "请输入订阅地址、节点文本或本地路径".into(),
        ));
    }
    if source.len() > MAX_BYTES {
        return Err(size_error());
    }
    let multiline = source.contains(['\r', '\n']);
    let path = Path::new(source);
    let ((doc, rejected), bytes, base_dir) = if !multiline && look_like_url(source) {
        let (text, bytes) =
            fetch_subscription_text(source, ua, &[], 3, 20_000, &mut on_attempt).await?;
        (parse_document(&text, "订阅")?, bytes, None)
    } else if !multiline
        && source.len() <= 32_768
        && !source.contains("://")
        && tokio::fs::try_exists(path).await.unwrap_or(false)
    {
        let (text, bytes, resolved) = read_local_file(path).await?;
        (
            parse_document(&text, "本地订阅")?,
            bytes,
            resolved.parent().map(Path::to_path_buf),
        )
    } else if multiline
        || source.starts_with(['[', '{'])
        || source.starts_with("proxies:")
        || source.starts_with("proxy-providers:")
    {
        (parse_document(source, "粘贴内容")?, source.len(), None)
    } else if let Some(doc) = uri::parse_counted(source) {
        log_cb("已自动识别 Base64 或节点链接".into());
        (doc, source.len(), None)
    } else {
        let reason = if source.contains("://") || source.len() > 256 {
            "无法解析节点文本，请检查协议、编码与端口"
        } else {
            "配置文件不存在或无法读取，也未识别出有效节点文本"
        };
        return Err(SubscriptionError::Message(reason.into()));
    };

    let (proxies, warnings, raw_count, provider_filtered) = collect_counted(
        &doc,
        ua,
        include_providers,
        base_dir.as_deref(),
        &mut log_cb,
    )
    .await;

    if proxies.is_empty() {
        let reason = warnings
            .first()
            .map(String::as_str)
            .unwrap_or("请检查订阅是否包含可测速节点。");
        return Err(SubscriptionError::Message(format!(
            "配置中未找到可测速的节点。{reason}"
        )));
    }

    Ok(LoadedSubscription {
        raw_count: raw_count + rejected,
        provider_filtered,
        proxies,
        warnings,
        source: source_label(source),
        bytes,
        raw_doc: doc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
    use base64::Engine;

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
        assert_eq!(proxies[0].port, 443);
        assert_eq!(proxies[1].name, "HK 01 #2");
        assert!(!proxies[0].raw.contains_key(Value::String("id".into())));
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn test_parse_base64_uri_subscription() {
        let ss_userinfo = STANDARD.encode("aes-256-gcm:secret");
        let lines = format!(
            "ss://{}@1.2.3.4:8388#HK-SS\nvless://11111111-2222-3333-4444-555555555555@5.6.7.8:443?security=reality&sni=example.com&pbk=abc&sid=01#JP-Reality\ntrojan://pass123@9.9.9.9:443?sni=trojan.test#SG-Trojan\nhysteria2://hy2pass@8.8.8.8:443?sni=hy2.test&insecure=1#US-Hy2\n",
            ss_userinfo
        );
        let b64 = STANDARD.encode(lines);
        let doc = try_parse_uri_subscription(&b64).expect("should parse base64 uris");
        let list = doc
            .as_mapping()
            .unwrap()
            .get(Value::String("proxies".into()))
            .unwrap()
            .as_sequence()
            .unwrap();
        assert_eq!(list.len(), 4);
    }

    #[tokio::test]
    async fn mixed_uri_import_counts_rejected_links_but_not_comments() {
        let lines = "# note\n\nunsupported://example.invalid\ntrojan://example@127.0.0.1:80#one";
        for input in [lines.to_owned(), STANDARD.encode(lines)] {
            let data = load_proxies(&input, None, false, |_| {}, |_, _| {})
                .await
                .unwrap();
            assert_eq!((data.raw_count, data.proxies.len()), (2, 1));
        }
    }

    #[tokio::test]
    async fn raw_totals_account_for_provider_filters_and_invalid_entries() {
        let source = r#"proxies:
  - {name: valid, type: http, server: localhost, port: 80}
  - {name: invalid, type: http, server: localhost, port: 99999}
proxy-providers:
  sample:
    filter: "^keep"
    payload:
      - {name: keep, type: http, server: localhost, port: 81}
      - {name: exclude, type: http, server: localhost, port: 82}
"#;
        let loaded = load_proxies(source, None, true, |_| {}, |_, _| {})
            .await
            .unwrap();
        assert_eq!(
            (
                loaded.raw_count,
                loaded.provider_filtered,
                loaded.proxies.len()
            ),
            (4, 1, 2)
        );
    }

    #[test]
    fn test_dedup_proxies_by_endpoint() {
        let mk = |name: &str, t: &str, s: &str, p: u16| ProxyEntry {
            name: name.into(),
            proxy_type: t.into(),
            server: s.into(),
            port: p,
            origin: "config".into(),
            raw: Mapping::new(),
        };
        let list = vec![
            mk("A", "vless", "1.1.1.1", 443),
            mk("B", "vless", "1.1.1.1", 443),
            mk("C", "trojan", "1.1.1.1", 443),
        ];
        let (deduped, removed) = dedup_proxies_by_endpoint(list);
        assert_eq!(removed, 1);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].name, "A");
        assert_eq!(deduped[1].name, "C");

        let (incomplete, removed) = dedup_proxies_by_endpoint(vec![
            mk("D", "vless", "x.invalid", 0),
            mk("E", "vless", "x.invalid", 0),
        ]);
        assert_eq!(removed, 0);
        assert_eq!(incomplete.len(), 2);
    }

    #[tokio::test]
    async fn dedup_ignores_only_display_name_and_mapping_order() {
        let yaml = r#"
proxies:
  - {name: A, type: vless, server: x.invalid, port: 443, uuid: first, servername: a.invalid, reality-opts: {public-key: k1, short-id: aa}}
  - {port: 443, name: B, server: x.invalid, type: vless, servername: a.invalid, reality-opts: {short-id: aa, public-key: k1}, uuid: first}
  - {name: C, type: vless, server: x.invalid, port: 443, uuid: other, servername: a.invalid, reality-opts: {public-key: k1, short-id: aa}}
  - {name: D, type: vless, server: x.invalid, port: 443, uuid: first, servername: b.invalid, reality-opts: {public-key: k1, short-id: aa}}
  - {name: E, type: vless, server: x.invalid, port: 443, uuid: first, servername: a.invalid, reality-opts: {public-key: k2, short-id: aa}}
  - {name: F, type: vless, server: x.invalid, port: 443, uuid: first, servername: a.invalid, reality-opts: {public-key: k1, short-id: bb}}
  - {name: G, type: trojan, server: x.invalid, port: 443, password: one, sni: a.invalid}
  - {name: H, type: trojan, server: x.invalid, port: 443, password: two, sni: a.invalid}
  - {name: I, type: trojan, server: x.invalid, port: 443, password: one, sni: b.invalid}
  - {name: J, type: http, server: x.invalid, port: 80, headers: {name: one}, alpn: [h2, http/1.1]}
  - {name: K, type: http, server: x.invalid, port: 80, headers: {name: two}, alpn: [h2, http/1.1]}
  - {name: L, type: http, server: x.invalid, port: 80, headers: {name: one}, alpn: [http/1.1, h2]}
"#;
        let doc = parse_yaml(yaml, "test").unwrap();
        let (nodes, warnings) = collect_proxies(&doc, DEFAULT_UA, false, |_| {}).await;
        assert!(warnings.is_empty());
        let (unique, removed) = dedup_proxies_by_endpoint(nodes);
        assert_eq!(removed, 1);
        assert_eq!(
            unique.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["A", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L"]
        );
        assert_eq!(unique[0].raw["name"], "A");
    }

    #[tokio::test]
    async fn unicode_paths_raw_text_and_port_validation() {
        assert!(!look_like_url("节点订阅.yaml"));
        assert!(!look_like_url("C:\\节点订阅.yaml"));
        assert!(look_like_url("HtTpS://example.invalid"));
        let lines = "ss://aes-128-gcm:demo@[::1]:80#A\ntrojan://demo@127.0.0.1:12345#B";
        for source in [
            lines.to_string(),
            STANDARD.encode(lines),
            URL_SAFE_NO_PAD.encode(lines),
        ] {
            let loaded = load_proxies(&source, None, false, |_| {}, |_, _| {})
                .await
                .unwrap();
            assert_eq!(loaded.proxies.len(), 2);
            assert_eq!(loaded.proxies[0].port, 80);
            assert_eq!(loaded.proxies[0].server, "::1");
            assert!(!loaded.source.contains("demo"));
        }
        let invalid = STANDARD.encode(r#"{"id":"placeholder","add":"localhost","port":65537}"#);
        assert!(try_parse_uri_subscription(&format!("vmess://{invalid}")).is_none());
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("节点 🧪.yaml");
        let yaml = r#"
- {name: B, type: http, server: localhost, port: 65537}
- {name: C, type: http, server: localhost, port: 0}
- {name: D, type: http, server: localhost, port: '80'}
"#;
        tokio::fs::write(&config, yaml).await.unwrap();
        let loaded = load_proxies(config.to_str().unwrap(), None, false, |_| {}, |_, _| {})
            .await
            .unwrap();
        assert_eq!(loaded.warnings.len(), 2);
        assert_eq!(loaded.proxies.len(), 1);
        assert_eq!(loaded.proxies[0].name, "D");
        assert_eq!(loaded.proxies[0].raw["port"].as_u64(), Some(80));
    }

    #[tokio::test]
    async fn provider_filters_do_not_fail_open_and_merge_in_source_order() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("节点.yaml");
        tokio::fs::write(
            dir.path().join("a.yaml"),
            r#"
- {name: HK, type: http, server: 127.0.0.1, port: 1234}
- {name: HK-expired, type: http, server: 127.0.0.1, port: 1235}
- {name: US, type: http, server: 127.0.0.1, port: 1236}
"#,
        )
        .await
        .unwrap();
        tokio::fs::write(
            &config,
            r#"
proxy-providers:
  a:
    type: file
    path: a.yaml
    filter: hk
    exclude-filter: expired
    override: {additional-prefix: P, additional-suffix: Q, udp: true}
  b:
    type: inline
    payload: [{name: PHKQ, type: http, server: 127.0.0.1, port: 1237}]
  c:
    type: inline
    filter: '['
    payload: [{name: invalid, type: http, server: 127.0.0.1, port: 1238}]
"#,
        )
        .await
        .unwrap();
        let loaded = tokio::spawn(async move {
            load_proxies(config.to_str().unwrap(), None, true, |_| {}, |_, _| {}).await
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(loaded.proxies.len(), 2);
        assert_eq!(loaded.proxies[0].name, "PHKQ");
        assert_eq!(loaded.proxies[0].port, 1234);
        assert_eq!(loaded.proxies[0].raw["udp"], true);
        assert_eq!(loaded.proxies[1].name, "PHKQ #2");
        assert_eq!(loaded.proxies[1].port, 1237);
        assert!(loaded
            .warnings
            .iter()
            .any(|msg| msg.contains("filter 正则表达式无效")));
    }

    #[tokio::test]
    async fn diagnostics_never_echo_the_source() {
        let s = "https://name:private@localhost/private?token=private";
        assert_eq!(source_label(s), "远程订阅 · localhost");
        let invalid = "trojan://private@127.0.0.1:99999";
        let error = load_proxies(invalid, None, false, |_| {}, |_, _| {})
            .await
            .unwrap_err();
        assert!(!error.to_string().contains("private"));
    }
}
