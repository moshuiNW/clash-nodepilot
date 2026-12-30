// Streaming & AI unlock detection across 11 services.
use crate::core::tunnel::fetch_text;
use futures::stream::{self, StreamExt};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use tokio_util::sync::CancellationToken;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlockServiceMeta {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlockResult {
    pub id: String,
    pub name: String,
    pub status: String, // "unlocked" | "blocked" | "failed" | "unknown"
    pub region: Option<String>,
    pub detail: String,
}

pub struct UnlockService {
    pub id: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub blocked_regions: Option<HashSet<&'static str>>,
    pub region_from_url: Option<Regex>,
    pub region_from_body: Option<Regex>,
    pub body_blocked: Vec<Regex>,
    pub body_unlocked: Vec<Regex>,
}

fn re(pat: &str) -> Regex {
    Regex::new(pat).expect("valid regex")
}

pub static UNLOCK_SERVICES: LazyLock<Vec<UnlockService>> = LazyLock::new(|| {
    vec![
        UnlockService {
            id: "chatgpt",
            name: "ChatGPT",
            url: "https://chatgpt.com/cdn-cgi/trace",
            blocked_regions: Some(HashSet::from([
                "CN", "HK", "RU", "IR", "KP", "CU", "SY", "VE", "BY",
            ])),
            region_from_url: None,
            region_from_body: None,
            body_blocked: vec![],
            body_unlocked: vec![],
        },
        UnlockService {
            id: "claude",
            name: "Claude",
            url: "https://claude.ai/cdn-cgi/trace",
            blocked_regions: Some(HashSet::from(["CN", "HK", "RU", "IR", "KP", "CU", "SY"])),
            region_from_url: None,
            region_from_body: None,
            body_blocked: vec![],
            body_unlocked: vec![],
        },
        UnlockService {
            id: "gemini",
            name: "Gemini",
            url: "https://gemini.google.com/",
            blocked_regions: Some(HashSet::from(["CN", "HK", "RU", "IR", "KP", "CU", "SY"])),
            region_from_url: None,
            region_from_body: None,
            body_blocked: vec![
                re(r"(?i)isn'?t available in your (country|region)"),
                re(r"(?i)not available in your (country|region)"),
                re(r"(?i)gemini isn'?t currently supported"),
            ],
            body_unlocked: vec![],
        },
        UnlockService {
            id: "youtube",
            name: "YouTube Premium",
            url: "https://www.youtube.com/premium",
            blocked_regions: Some(HashSet::new()),
            region_from_url: None,
            region_from_body: None,
            body_blocked: vec![
                re(r"(?i)not available in your country"),
                re(r"(?i)not available in your region"),
            ],
            body_unlocked: vec![
                re(r"(?i)ad-free|Enjoy YouTube without ads|premium is available"),
                re(r#"(?i)"premium"\s*:\s*true"#),
            ],
        },
        UnlockService {
            id: "netflix",
            name: "Netflix",
            url: "https://www.netflix.com/title/81280792",
            blocked_regions: None,
            region_from_url: Some(re(r"(?i)netflix\.com/([a-z]{2})(?:-[a-z]{2})?/")),
            region_from_body: None,
            body_blocked: vec![
                re(r"(?i)Netflix is not available in your country"),
                re(r"(?i)not available in your region"),
            ],
            body_unlocked: vec![],
        },
        UnlockService {
            id: "disney",
            name: "Disney+",
            url: "https://www.disneyplus.com/",
            blocked_regions: Some(HashSet::from(["CN", "HK", "RU", "IR", "KP", "CU", "SY"])),
            region_from_url: None,
            region_from_body: None,
            body_blocked: vec![
                re(r"(?i)not available in your (country|region)"),
                re(r"(?i)Disney\+ is not available"),
            ],
            body_unlocked: vec![],
        },
        UnlockService {
            id: "spotify",
            name: "Spotify",
            url: "https://www.spotify.com/api/account/v1/region",
            blocked_regions: Some(HashSet::from(["CN", "RU", "IR", "KP", "CU", "SY"])),
            region_from_url: Some(re(r"(?i)spotify\.com/([a-z]{2})(?:-[a-z]{2})?/")),
            region_from_body: None,
            body_blocked: vec![],
            body_unlocked: vec![],
        },
        UnlockService {
            id: "tiktok",
            name: "TikTok",
            url: "https://www.tiktok.com/",
            blocked_regions: Some(HashSet::from(["CN", "HK"])),
            region_from_url: None,
            region_from_body: Some(re(r#"(?i)data-region=["']([^"']+)["']"#)),
            body_blocked: vec![],
            body_unlocked: vec![],
        },
        UnlockService {
            id: "primevideo",
            name: "Prime Video",
            url: "https://www.primevideo.com/",
            blocked_regions: None,
            region_from_url: None,
            region_from_body: None,
            body_blocked: vec![
                re(r"(?i)not available in your (country|region)"),
                re(r"(?i)Prime Video is not available"),
            ],
            body_unlocked: vec![],
        },
        UnlockService {
            id: "openai-api",
            name: "OpenAI API",
            url: "https://api.openai.com/compliance/cookie_requirements",
            blocked_regions: Some(HashSet::from(["CN", "HK", "RU", "IR", "KP", "CU", "SY"])),
            region_from_url: None,
            region_from_body: None,
            body_blocked: vec![],
            body_unlocked: vec![],
        },
        UnlockService {
            id: "bilibili-hk",
            name: "哔哩哔哩港澳台",
            url: "https://api.bilibili.com/pgc/player/web/playurl?ep_id=98603&qn=64&fnval=16",
            blocked_regions: None,
            region_from_url: None,
            region_from_body: None,
            body_blocked: vec![re(r#""code":\s*-10403\b"#), re(r#""code":\s*-404\b"#)],
            body_unlocked: vec![re(r#""code":\s*0\b"#)],
        },
    ]
});

static TRACE_LOC_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|\n)loc=([A-Za-z]{2})"));
static PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^([a-z]{2})[-_]"));

static COUNTRY_NAMES: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    HashMap::from([
        ("singapore", "SG"),
        ("japan", "JP"),
        ("hongkong", "HK"),
        ("hong", "HK"),
        ("korea", "KR"),
        ("southkorea", "KR"),
        ("taiwan", "TW"),
        ("china", "CN"),
        ("unitedstates", "US"),
        ("america", "US"),
        ("unitedkingdom", "GB"),
        ("germany", "DE"),
        ("france", "FR"),
        ("netherlands", "NL"),
        ("canada", "CA"),
        ("australia", "AU"),
        ("india", "IN"),
        ("russia", "RU"),
        ("brazil", "BR"),
        ("turkey", "TR"),
        ("indonesia", "ID"),
        ("malaysia", "MY"),
        ("thailand", "TH"),
        ("vietnam", "VN"),
        ("philippines", "PH"),
        ("italy", "IT"),
        ("spain", "ES"),
        ("sweden", "SE"),
        ("switzerland", "CH"),
        ("poland", "PL"),
        ("ukraine", "UA"),
        ("ireland", "IE"),
        ("newzealand", "NZ"),
        ("mexico", "MX"),
        ("argentina", "AR"),
    ])
});

static KNOWN_REGIONS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    let mut set: HashSet<&'static str> = COUNTRY_NAMES.values().copied().collect();
    set.extend([
        "AE", "SA", "IL", "EG", "ZA", "NG", "KE", "FI", "NO", "DK", "BE", "AT", "CZ", "HU", "RO",
        "BG", "GR", "PT", "IE", "IS", "LU", "SK", "SI", "HR", "RS", "LT", "LV", "EE", "BY", "KZ",
        "UA", "MD", "GE", "AM", "AZ", "UZ", "MN", "NP", "BD", "LK", "PK", "KH", "LA", "MM", "BN",
        "MO", "TW", "HK", "PR", "CL", "CO", "PE", "VE", "EC", "UY", "PY", "BO", "CR", "PA", "GT",
        "DO", "CU", "JM", "TT", "HN", "SV", "NI", "IR", "IQ", "JO", "LB", "KW", "QA", "BH", "OM",
        "YE", "SY", "AF", "TM", "TJ", "KG",
    ]);
    set
});

pub fn list_services() -> Vec<UnlockServiceMeta> {
    UNLOCK_SERVICES
        .iter()
        .map(|s| UnlockServiceMeta {
            id: s.id.to_string(),
            name: s.name.to_string(),
        })
        .collect()
}

pub fn parse_trace_loc(body: &str) -> Option<String> {
    TRACE_LOC_RE
        .captures(body)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_uppercase())
}

pub fn normalize_region(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    let iso = s.to_uppercase();
    if iso.len() == 2 && iso.bytes().all(|b| b.is_ascii_uppercase()) {
        if KNOWN_REGIONS.contains(iso.as_str()) {
            return Some(iso);
        }
    }
    if let Some(caps) = PREFIX_RE.captures(s) {
        if let Some(m) = caps.get(1) {
            return Some(m.as_str().to_uppercase());
        }
    }
    let head = s.split(['-', '_']).next().unwrap_or("").to_lowercase();
    if let Some(code) = COUNTRY_NAMES.get(head.as_str()) {
        return Some((*code).to_string());
    }
    None
}

pub async fn check_service(
    service: &UnlockService,
    port: u16,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> UnlockResult {
    let res = fetch_text(
        service.url,
        port,
        timeout_ms,
        400 * 1024,
        &[("User-Agent", UA), ("Accept-Language", "en-US,en;q=0.9")],
        cancel,
    )
    .await;

    let mk = |status: &str, region: Option<String>, detail: String| UnlockResult {
        id: service.id.to_string(),
        name: service.name.to_string(),
        status: status.to_string(),
        region,
        detail,
    };

    if cancel.is_cancelled() {
        return mk("unknown", None, "已取消".to_string());
    }

    if res.status == 0 || res.error.is_some() {
        return mk(
            "failed",
            None,
            res.error.unwrap_or_else(|| "连接失败".to_string()),
        );
    }

    let body = &res.body;
    let raw_region = parse_trace_loc(body)
        .or_else(|| {
            service
                .region_from_url
                .as_ref()
                .and_then(|r| r.captures(&res.final_url))
                .and_then(|c| c.get(1))
                .map(|m| m.as_str().to_string())
        })
        .or_else(|| {
            service
                .region_from_body
                .as_ref()
                .and_then(|r| r.captures(body))
                .and_then(|c| c.get(1))
                .map(|m| m.as_str().to_string())
        });
    let region = normalize_region(raw_region.as_deref());

    for r in &service.body_blocked {
        if r.is_match(body) {
            return mk("blocked", region, "地区限制页面".to_string());
        }
    }

    let unlocked_hit = service.body_unlocked.iter().any(|r| r.is_match(body));

    if let (Some(blocked_set), Some(ref reg)) = (&service.blocked_regions, &region) {
        let blocked = blocked_set.contains(reg.as_str());
        return mk(
            if blocked { "blocked" } else { "unlocked" },
            region.clone(),
            if blocked {
                format!("出口地区 {} 被封禁", reg)
            } else {
                format!("出口地区 {}", reg)
            },
        );
    }

    if unlocked_hit {
        return mk("unlocked", region, "内容可访问".to_string());
    }

    if res.status >= 200 && res.status < 400 {
        mk("unlocked", region, format!("HTTP {}", res.status))
    } else {
        mk("blocked", region, format!("HTTP {}", res.status))
    }
}

/// Run selected services for one node with bounded per-node concurrency (2)
/// so unlock checks finish ~2x faster without overloading a single node's pool.
pub async fn check_node(
    port: u16,
    service_ids: Option<&[String]>,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> Vec<UnlockResult> {
    let indices: Vec<usize> = match service_ids {
        Some(ids) if !ids.is_empty() => UNLOCK_SERVICES
            .iter()
            .enumerate()
            .filter(|(_, s)| ids.iter().any(|id| id == s.id))
            .map(|(i, _)| i)
            .collect(),
        _ => (0..UNLOCK_SERVICES.len()).collect(),
    };

    let cancel_owned = cancel.clone();
    stream::iter(indices)
        .map(move |idx| {
            let cancel = cancel_owned.clone();
            async move {
                let svc = &UNLOCK_SERVICES[idx];
                if cancel.is_cancelled() {
                    UnlockResult {
                        id: svc.id.to_string(),
                        name: svc.name.to_string(),
                        status: "unknown".to_string(),
                        region: None,
                        detail: "已取消".to_string(),
                    }
                } else {
                    check_service(svc, port, timeout_ms, &cancel).await
                }
            }
        })
        .buffered(2)
        .collect()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_trace_and_normalize_region() {
        assert_eq!(parse_trace_loc("fl=123\nloc=SG\ntls=TLSv1.3"), Some("SG".into()));
        assert_eq!(normalize_region(Some("us-ttp")), Some("US".into()));
        assert_eq!(normalize_region(Some("Singapore-Central")), Some("SG".into()));
        assert_eq!(normalize_region(Some("hk-en")), Some("HK".into()));
        assert_eq!(normalize_region(Some("ZZ")), None);
    }
}
