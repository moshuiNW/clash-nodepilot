//! Exit address and optional risk data have different availability.
use super::{active_config, ProbeConfig, UA};
use crate::core::tunnel::{fetch_request_with_opts, FetchTextResult, TunnelErrorKind};
use hyper::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::IpAddr;
use tokio_util::sync::CancellationToken;

pub(super) const DEFAULT_IP_URL: &str = "https://api.ipapi.is/";
const FALLBACK: &str = "https://api64.ipify.org?format=json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpQualityInfo {
    pub ip: String,
    pub country: Option<String>,
    pub asn_org: Option<String>,
    pub is_datacenter: Option<bool>,
    pub is_proxy: Option<bool>,
    pub is_vpn: Option<bool>,
    pub is_abuser: Option<bool>,
    pub is_native: Option<bool>,
    pub google_captcha: Option<bool>,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
}

impl IpQualityInfo {
    pub fn passes_datacenter_filter(&self) -> bool {
        [self.is_datacenter, self.is_proxy, self.is_vpn]
            .iter()
            .all(|v| *v == Some(false))
    }
}

fn fallback_url(cfg: &ProbeConfig) -> Option<&str> {
    cfg.ip_fallback_url
        .as_deref()
        .or_else(|| (cfg.ip_quality_url == DEFAULT_IP_URL).then_some(FALLBACK))
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != cfg.ip_quality_url.trim())
}

fn captcha(status: u16, body: &str) -> Option<bool> {
    let lower = body.to_ascii_lowercase();
    match status {
        204 => Some(false),
        200 | 403 | 429
            if ["recaptcha", "unusual traffic", "/sorry/"]
                .iter()
                .any(|v| lower.contains(v)) =>
        {
            Some(true)
        }
        _ => None,
    }
}

fn parse(body: &str) -> Option<IpQualityInfo> {
    let body = body.trim().trim_start_matches('\u{feff}').trim();
    let json: Value = serde_json::from_str(body).unwrap_or_default();
    let ip = json
        .get("ip")
        .and_then(Value::as_str)
        .or_else(|| json.as_str())
        .unwrap_or(body)
        .trim()
        .parse::<IpAddr>()
        .ok()?
        .to_string();
    let country = json
        .pointer("/location/country_code")
        .or_else(|| json.get("country_code"))
        .and_then(Value::as_str)
        .filter(|s| s.len() == 2 && s.bytes().all(|v| v.is_ascii_alphabetic()))
        .map(str::to_ascii_uppercase);
    let asn_country = json.pointer("/asn/country").and_then(Value::as_str);
    let asn_org = json
        .pointer("/asn/org")
        .and_then(Value::as_str)
        .map(String::from);
    let flag = |key: &str| json.get(key).and_then(Value::as_bool);
    let is_datacenter = flag("is_datacenter");
    let is_proxy = flag("is_proxy");
    let is_vpn = flag("is_vpn");
    let is_abuser = flag("is_abuser");
    let mut tags = Vec::new();
    let mut known = 0;
    for (value, tag) in [
        (is_abuser, "高风险"),
        (is_datacenter, "机房"),
        (is_proxy, "代理"),
        (is_vpn, "VPN"),
    ] {
        if let Some(set) = value {
            known += 1;
            if set {
                tags.push(tag);
            }
        }
    }
    if known == 0 {
        tags.push("风险未知");
    } else if known < 4 {
        tags.push("风险信息不完整");
    } else if tags.is_empty() {
        tags.push("未标记风险");
    }
    if let (Some(a), Some(b)) = (&country, asn_country) {
        if !a.eq_ignore_ascii_case(b) {
            tags.push("ASN 地区不同");
        }
    }
    Some(IpQualityInfo {
        ip,
        country,
        asn_org,
        is_datacenter,
        is_proxy,
        is_vpn,
        is_abuser,
        is_native: None,
        google_captcha: None,
        label: tags.join("·"),
        fallback_reason: None,
    })
}

fn decode(res: &FetchTextResult) -> Result<IpQualityInfo, String> {
    if res.status == 0 {
        return Err(match res.error_kind {
            TunnelErrorKind::Timeout => "请求超时",
            TunnelErrorKind::Aborted => "已取消",
            TunnelErrorKind::ProxyLayer => "节点连接失败",
            TunnelErrorKind::Tls => "TLS 连接失败",
            _ => "请求失败",
        }
        .to_owned());
    }
    if res.status != 200 {
        return Err(format!("HTTP {}", res.status));
    }
    if res.truncated {
        return Err("响应过大".into());
    }
    parse(&res.body).ok_or_else(|| "响应不含有效 IP".into())
}

async fn lookup(
    cfg: &ProbeConfig,
    port: u16,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> Result<IpQualityInfo, String> {
    let headers = [
        ("User-Agent", UA),
        ("Accept", "application/json, text/plain"),
        ("Accept-Encoding", "identity"),
    ];
    let request = |url, limit| {
        fetch_request_with_opts(
            Method::GET,
            url,
            port,
            limit,
            64 * 1024,
            &headers,
            None,
            verify_tls,
            cancel,
        )
    };
    let backup = fallback_url(cfg);
    let primary_limit = if backup.is_some() {
        timeout_ms - timeout_ms / 3
    } else {
        timeout_ms
    };
    let primary = request(&cfg.ip_quality_url, primary_limit).await;
    let reason = match decode(&primary) {
        Ok(info) => return Ok(info),
        Err(e) => e,
    };
    if cancel.is_cancelled() {
        return Err("已取消".into());
    }
    let Some(url) = backup else {
        return Err(reason);
    };
    let remaining = timeout_ms.saturating_sub(primary.elapsed_ms.ceil() as u64);
    if remaining == 0 {
        return Err(reason);
    }
    let response = request(url, remaining).await;
    if cancel.is_cancelled() {
        return Err("已取消".into());
    }
    let mut ip = decode(&response).map_err(|err| format!("主查询 {reason}，备用查询 {err}"))?;
    ip.fallback_reason = Some(reason);
    Ok(ip)
}

pub(crate) async fn query_exit_ip(
    port: u16,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> Result<IpQualityInfo, String> {
    let cfg = active_config();
    let (result, google) = tokio::join!(
        lookup(&cfg, port, timeout_ms, verify_tls, cancel),
        fetch_request_with_opts(
            Method::GET,
            "https://www.google.com/generate_204",
            port,
            timeout_ms.min(6000),
            4096,
            &[("User-Agent", UA)],
            None,
            verify_tls,
            cancel
        )
    );
    let mut ip = result?;
    ip.google_captcha = captcha(google.status, &google.body);
    if ip.google_captcha == Some(true) {
        ip.label.push_str("·需验证");
    }
    Ok(ip)
}

pub async fn check_ip_quality(
    port: u16,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> Option<IpQualityInfo> {
    query_exit_ip(port, timeout_ms, verify_tls, cancel)
        .await
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_survives_missing_metadata_without_claiming_clean_exit() {
        let ip = parse(r#"{"ip":"192.0.2.5","location":{"country_code":"sg"},"is_proxy":false}"#)
            .unwrap();
        assert_eq!(ip.country.as_deref(), Some("SG"));
        assert_eq!(ip.is_vpn, None);
        assert!(!ip.passes_datacenter_filter());
        assert!(!ip.label.contains("未标记风险"));
        assert_eq!(parse(" 2001:db8::1\n").unwrap().ip, "2001:db8::1");
        assert!(parse(r#"{"ip":"invalid"}"#).is_none());
        assert!(parse("<html>192.0.2.5</html>").is_none());
        assert_eq!(captcha(429, "unusual traffic"), Some(true));
        assert_eq!(captcha(503, ""), None);
        assert_eq!(captcha(204, ""), Some(false));
    }

    #[test]
    fn risk_filter_requires_explicit_classification() {
        let data = r#"{"ip":"192.0.2.5","is_datacenter":false,"is_proxy":false,"is_vpn":false,"is_abuser":false,"location":{"country_code":"SG"},"asn":{"country":"SG"}}"#;
        let mut ip = parse(data).unwrap();
        assert_eq!(ip.is_native, None);
        assert_eq!(ip.label, "未标记风险");
        assert!(ip.passes_datacenter_filter());
        ip.is_datacenter = Some(true);
        assert!(!ip.passes_datacenter_filter());
    }

    #[test]
    fn custom_probes_do_not_contact_a_default_backup() {
        let mut cfg = ProbeConfig::default();
        assert_eq!(fallback_url(&cfg), Some(FALLBACK));
        cfg.ip_quality_url = "http://local.invalid".into();
        assert!(fallback_url(&cfg).is_none());
        cfg.ip_fallback_url = Some(String::new());
        assert!(fallback_url(&cfg).is_none());
    }

    #[tokio::test]
    async fn same_listener_retries_rate_limited_lookup() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            for (host, status, body) in [
                ("first.invalid", "429 Limited", ""),
                ("second.invalid", "200 OK", r#"{"ip":"192.0.2.8"}"#),
            ] {
                let mut connection = BufReader::new(listener.accept().await.unwrap().0);
                for index in 0..2 {
                    let mut buf = String::new();
                    while !buf.ends_with("\r\n\r\n") {
                        assert_ne!(connection.read_line(&mut buf).await.unwrap(), 0);
                    }
                    if index == 0 {
                        assert!(buf.starts_with(&format!("CONNECT {host}:80 ")));
                        connection
                            .get_mut()
                            .write_all(b"HTTP/1.1 200 OK\r\n\r\n")
                            .await
                            .unwrap();
                    } else {
                        let response = format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        );
                        connection
                            .get_mut()
                            .write_all(response.as_bytes())
                            .await
                            .unwrap();
                    }
                }
            }
        });
        let cfg = ProbeConfig {
            ip_quality_url: "http://first.invalid/".into(),
            ip_fallback_url: Some("http://second.invalid/".into()),
            ..Default::default()
        };
        let info = lookup(&cfg, port, 4000, true, &CancellationToken::new())
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(info.ip, "192.0.2.8");
        assert_eq!(info.fallback_reason.as_deref(), Some("HTTP 429"));
        assert!(!info.passes_datacenter_filter());
    }
}
