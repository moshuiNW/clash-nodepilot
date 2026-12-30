//! Parser for individual share links and Base64 encoded subscription lists.
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use serde_yaml_ng::{Mapping, Value};
use std::collections::HashMap;
use url::Url;

fn decode_base64_flex(input: &str) -> Option<String> {
    let clean: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if clean.len() < 8 {
        return None;
    }
    for engine in [&STANDARD, &STANDARD_NO_PAD, &URL_SAFE, &URL_SAFE_NO_PAD] {
        if let Ok(bytes) = engine.decode(&clean) {
            if let Ok(s) = String::from_utf8(bytes) {
                return Some(s);
            }
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query_map(url: &Url) -> HashMap<String, String> {
    url.query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn host_without_brackets(url: &Url) -> Option<String> {
    let host = url.host_str()?.trim_matches(['[', ']']);
    (!host.is_empty()).then(|| host.to_string())
}

fn parse_single_uri(line: &str) -> Option<Mapping> {
    let s = line.trim();
    if s.is_empty() || s.starts_with('#') {
        return None;
    }
    if let Some(rest) = s.strip_prefix("vmess://") {
        let json_str = decode_base64_flex(rest)?;
        let v: serde_json::Value = serde_json::from_str(&json_str).ok()?;
        let obj = v.as_object()?;
        let server = obj.get("add")?.as_str()?.trim().to_string();
        let port = u16::try_from(obj.get("port").and_then(|p| {
            p.as_u64()
                .or_else(|| p.as_str().and_then(|s| s.parse().ok()))
        })?)
        .ok()
        .filter(|&p| p > 0)?;
        let uuid = obj.get("id")?.as_str()?.trim().to_string();
        if server.is_empty() || uuid.is_empty() {
            return None;
        }
        let name = obj
            .get("ps")
            .and_then(|x| x.as_str())
            .filter(|x| !x.trim().is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("vmess-{}:{}", server, port));
        let aid = obj
            .get("aid")
            .and_then(|p| {
                p.as_u64()
                    .or_else(|| p.as_str().and_then(|s| s.parse().ok()))
            })
            .unwrap_or(0);
        let cipher = obj
            .get("scy")
            .and_then(|x| x.as_str())
            .filter(|x| !x.is_empty())
            .unwrap_or("auto");
        let tls = obj
            .get("tls")
            .and_then(|x| x.as_str())
            .map(|t| t.eq_ignore_ascii_case("tls"))
            .unwrap_or(false);
        let net = obj.get("net").and_then(|x| x.as_str()).unwrap_or("tcp");

        let mut m = Mapping::new();
        m.insert("name".into(), Value::String(name));
        m.insert("type".into(), Value::String("vmess".into()));
        m.insert("server".into(), Value::String(server));
        m.insert("port".into(), Value::Number(port.into()));
        m.insert("uuid".into(), Value::String(uuid));
        m.insert("alterId".into(), Value::Number(aid.into()));
        m.insert("cipher".into(), Value::String(cipher.into()));
        m.insert("udp".into(), Value::Bool(true));
        if tls {
            m.insert("tls".into(), Value::Bool(true));
            if let Some(sni) = obj
                .get("sni")
                .and_then(|x| x.as_str())
                .filter(|x| !x.is_empty())
            {
                m.insert("servername".into(), Value::String(sni.to_string()));
            }
        }
        if net == "ws" {
            m.insert("network".into(), Value::String("ws".into()));
            let mut ws = Mapping::new();
            if let Some(path) = obj
                .get("path")
                .and_then(|x| x.as_str())
                .filter(|x| !x.is_empty())
            {
                ws.insert("path".into(), Value::String(path.to_string()));
            }
            if let Some(host) = obj
                .get("host")
                .and_then(|x| x.as_str())
                .filter(|x| !x.is_empty())
            {
                let mut hdr = Mapping::new();
                hdr.insert("Host".into(), Value::String(host.to_string()));
                ws.insert("headers".into(), Value::Mapping(hdr));
            }
            m.insert("ws-opts".into(), Value::Mapping(ws));
        } else if net == "grpc" {
            m.insert("network".into(), Value::String("grpc".into()));
            if let Some(path) = obj
                .get("path")
                .and_then(|x| x.as_str())
                .filter(|x| !x.is_empty())
            {
                let mut grpc = Mapping::new();
                grpc.insert("grpc-service-name".into(), Value::String(path.to_string()));
                m.insert("grpc-opts".into(), Value::Mapping(grpc));
            }
        }
        return Some(m);
    }

    if let Some(rest) = s.strip_prefix("ss://") {
        let (main_part, frag) = match rest.split_once('#') {
            Some((a, b)) => (a, Some(percent_decode(b))),
            None => (rest, None),
        };
        let main_no_query = main_part.split('?').next().unwrap_or(main_part);
        let (userinfo, hostport) = if let Some((u, h)) = main_no_query.rsplit_once('@') {
            let decoded_u = decode_base64_flex(u).unwrap_or_else(|| percent_decode(u));
            (decoded_u, h.to_string())
        } else {
            let decoded = decode_base64_flex(main_no_query)?;
            let (u, h) = decoded.rsplit_once('@')?;
            (u.to_string(), h.to_string())
        };
        let (cipher, password) = userinfo.split_once(':')?;
        if cipher.is_empty() || password.is_empty() {
            return None;
        }
        // HTTP URL normalization would drop an explicit port 80.
        let parsed = Url::parse(&format!("ss://{hostport}")).ok()?;
        let server = host_without_brackets(&parsed)?;
        let port = parsed.port().filter(|&p| p > 0)?;
        let name = frag
            .filter(|x| !x.trim().is_empty())
            .unwrap_or_else(|| format!("ss-{}:{}", server, port));
        let mut m = Mapping::new();
        m.insert("name".into(), Value::String(name));
        m.insert("type".into(), Value::String("ss".into()));
        m.insert("server".into(), Value::String(server));
        m.insert("port".into(), Value::Number(port.into()));
        m.insert("cipher".into(), Value::String(cipher.to_string()));
        m.insert("password".into(), Value::String(password.to_string()));
        m.insert("udp".into(), Value::Bool(true));
        return Some(m);
    }

    let url = Url::parse(s).ok()?;
    let scheme = url.scheme().to_ascii_lowercase();
    let server = host_without_brackets(&url)?;
    let port = url.port().unwrap_or(443);
    if port == 0 {
        return None;
    }
    let q = parse_query_map(&url);
    let name = url
        .fragment()
        .map(percent_decode)
        .filter(|x| !x.trim().is_empty())
        .unwrap_or_else(|| format!("{}-{}:{}", scheme, server, port));

    match scheme.as_str() {
        "vless" => {
            let uuid = percent_decode(url.username());
            if uuid.is_empty() {
                return None;
            }
            let mut m = Mapping::new();
            m.insert("name".into(), Value::String(name));
            m.insert("type".into(), Value::String("vless".into()));
            m.insert("server".into(), Value::String(server));
            m.insert("port".into(), Value::Number(port.into()));
            m.insert("uuid".into(), Value::String(uuid));
            m.insert("udp".into(), Value::Bool(true));
            let sec = q.get("security").map(String::as_str).unwrap_or("");
            if sec == "tls" || sec == "reality" {
                m.insert("tls".into(), Value::Bool(true));
            }
            if let Some(sni) = q.get("sni").filter(|x| !x.is_empty()) {
                m.insert("servername".into(), Value::String(sni.clone()));
            }
            if let Some(fp) = q.get("fp").filter(|x| !x.is_empty()) {
                m.insert("client-fingerprint".into(), Value::String(fp.clone()));
            }
            if let Some(flow) = q.get("flow").filter(|x| !x.is_empty()) {
                m.insert("flow".into(), Value::String(flow.clone()));
            }
            if sec == "reality" {
                let mut ro = Mapping::new();
                if let Some(pbk) = q.get("pbk").filter(|x| !x.is_empty()) {
                    ro.insert("public-key".into(), Value::String(pbk.clone()));
                }
                if let Some(sid) = q.get("sid").filter(|x| !x.is_empty()) {
                    ro.insert("short-id".into(), Value::String(sid.clone()));
                }
                if !ro.is_empty() {
                    m.insert("reality-opts".into(), Value::Mapping(ro));
                }
            }
            let net = q.get("type").map(String::as_str).unwrap_or("tcp");
            if net == "ws" {
                m.insert("network".into(), Value::String("ws".into()));
                let mut ws = Mapping::new();
                if let Some(path) = q.get("path") {
                    ws.insert("path".into(), Value::String(path.clone()));
                }
                if let Some(host) = q.get("host").filter(|x| !x.is_empty()) {
                    let mut hdr = Mapping::new();
                    hdr.insert("Host".into(), Value::String(host.clone()));
                    ws.insert("headers".into(), Value::Mapping(hdr));
                }
                m.insert("ws-opts".into(), Value::Mapping(ws));
            } else if net == "grpc" {
                m.insert("network".into(), Value::String("grpc".into()));
                if let Some(sn) = q.get("serviceName").filter(|x| !x.is_empty()) {
                    let mut grpc = Mapping::new();
                    grpc.insert("grpc-service-name".into(), Value::String(sn.clone()));
                    m.insert("grpc-opts".into(), Value::Mapping(grpc));
                }
            }
            Some(m)
        }
        "trojan" => {
            let password = percent_decode(url.username());
            if password.is_empty() {
                return None;
            }
            let mut m = Mapping::new();
            m.insert("name".into(), Value::String(name));
            m.insert("type".into(), Value::String("trojan".into()));
            m.insert("server".into(), Value::String(server));
            m.insert("port".into(), Value::Number(port.into()));
            m.insert("password".into(), Value::String(password));
            m.insert("udp".into(), Value::Bool(true));
            if let Some(sni) = q
                .get("sni")
                .or_else(|| q.get("peer"))
                .filter(|x| !x.is_empty())
            {
                m.insert("sni".into(), Value::String(sni.clone()));
            }
            if q.get("allowInsecure")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(false)
            {
                m.insert("skip-cert-verify".into(), Value::Bool(true));
            }
            Some(m)
        }
        "hysteria2" | "hy2" => {
            let password = percent_decode(url.username());
            if password.is_empty() {
                return None;
            }
            let mut m = Mapping::new();
            m.insert("name".into(), Value::String(name));
            m.insert("type".into(), Value::String("hysteria2".into()));
            m.insert("server".into(), Value::String(server));
            m.insert("port".into(), Value::Number(port.into()));
            m.insert("password".into(), Value::String(password));
            if let Some(sni) = q.get("sni").filter(|x| !x.is_empty()) {
                m.insert("sni".into(), Value::String(sni.clone()));
            }
            if q.get("insecure")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(false)
            {
                m.insert("skip-cert-verify".into(), Value::Bool(true));
            }
            if let Some(obfs) = q.get("obfs").filter(|x| !x.is_empty()) {
                m.insert("obfs".into(), Value::String(obfs.clone()));
                if let Some(op) = q.get("obfs-password").filter(|x| !x.is_empty()) {
                    m.insert("obfs-password".into(), Value::String(op.clone()));
                }
            }
            Some(m)
        }
        "tuic" => {
            let uuid = percent_decode(url.username());
            let password = url.password().map(percent_decode).unwrap_or_default();
            if uuid.is_empty() {
                return None;
            }
            let mut m = Mapping::new();
            m.insert("name".into(), Value::String(name));
            m.insert("type".into(), Value::String("tuic".into()));
            m.insert("server".into(), Value::String(server));
            m.insert("port".into(), Value::Number(port.into()));
            m.insert("uuid".into(), Value::String(uuid));
            m.insert("password".into(), Value::String(password));
            if let Some(sni) = q.get("sni").filter(|x| !x.is_empty()) {
                m.insert("sni".into(), Value::String(sni.clone()));
            }
            if let Some(cc) = q.get("congestion_control").filter(|x| !x.is_empty()) {
                m.insert("congestion-controller".into(), Value::String(cc.clone()));
            }
            if let Some(alpn) = q.get("alpn").filter(|x| !x.is_empty()) {
                let seq: Vec<Value> = alpn
                    .split(',')
                    .map(|a| Value::String(a.trim().to_string()))
                    .collect();
                m.insert("alpn".into(), Value::Sequence(seq));
            }
            Some(m)
        }
        _ => None,
    }
}

/// Try parsing a Base64-encoded or plain-text URI share-link list into a Clash YAML Value.
pub fn try_parse_uri_subscription(text: &str) -> Option<Value> {
    parse_counted(text).map(|(doc, _)| doc)
}

/// Include unrecognized links in import statistics, without retaining their contents.
pub(super) fn parse_counted(text: &str) -> Option<(Value, usize)> {
    let trimmed = text.trim().trim_start_matches('\u{feff}');
    if trimmed.is_empty() {
        return None;
    }
    let owned;
    let decoded = if trimmed.contains("://") {
        trimmed
    } else {
        owned = decode_base64_flex(trimmed)?;
        owned.as_str()
    };
    if !decoded.contains("://") {
        return None;
    }
    let mut seq = Vec::new();
    let mut rejected = 0;
    for line in decoded
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        if let Some(m) = parse_single_uri(line) {
            seq.push(Value::Mapping(m));
        } else {
            rejected += 1;
        }
    }
    if seq.is_empty() {
        return None;
    }
    let mut root = Mapping::new();
    root.insert("proxies".into(), Value::Sequence(seq));
    Some((Value::Mapping(root), rejected))
}
