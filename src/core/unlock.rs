// Streaming & AI unlock detection (11 services) + optional lightweight IP purity check.
// Features:
// - Typed status taxonomy (unlocked / originals_only / web_only / app_only / challenge / blocked / timeout / failed / unknown)
// - Netflix dual-title detection (Breaking Bad + LEGO Ninjago) + requestCountry extraction
// - ChatGPT Web vs iOS/App matrix + Cloudflare challenge separation
// - Distinguish API reachability from confirmed service access.
// - Gemini multi-signal "Send-to-CN" cross-check (policies.google.com + youtube.com/premium + gemini)
// - Strict Bilibili JSON code check (no false positive on HTTP 200 error codes)
// - Externalizable TOML probe configuration (`unlock_probes.toml` or `NODEPILOT_UNLOCK_PROBES`)
use crate::core::tunnel::{fetch_request_with_opts, TunnelErrorKind};
use crate::platform::unlock_probes_path;
use futures::stream::{self, StreamExt};
use hyper::Method;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use tokio_util::sync::CancellationToken;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlockServiceMeta {
    pub id: String,
    pub name: String,
}

/// Typed unlock status values serialized as lowercase snake_case strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnlockStatus {
    Unlocked,
    Reachable,
    OriginalsOnly,
    WebOnly,
    AppOnly,
    Challenge,
    Blocked,
    Timeout,
    Failed,
    Unknown,
}

impl UnlockStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unlocked => "unlocked",
            Self::Reachable => "reachable",
            Self::OriginalsOnly => "originals_only",
            Self::WebOnly => "web_only",
            Self::AppOnly => "app_only",
            Self::Challenge => "challenge",
            Self::Blocked => "blocked",
            Self::Timeout => "timeout",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    pub fn is_usable(&self) -> bool {
        matches!(
            self,
            Self::Unlocked | Self::OriginalsOnly | Self::WebOnly | Self::AppOnly
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlockResult {
    pub id: String,
    pub name: String,
    pub status: String, // "reachable" | "unlocked" | "originals_only" | "web_only" | "app_only" | "challenge" | "blocked" | "timeout" | "failed" | "unknown"
    pub region: Option<String>,
    pub detail: String,
}

impl UnlockResult {
    pub fn is_unlocked_like(&self) -> bool {
        matches!(
            self.status.as_str(),
            "unlocked" | "originals_only" | "web_only" | "app_only"
        )
    }
}

/// Externalizable volatile probe URLs / title IDs loaded from `unlock_probes.toml`
/// (with compiled defaults so expired titles or rotated endpoints never require a rebuild).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeConfig {
    pub netflix_title_a: String,
    pub netflix_title_b: String,
    pub chatgpt_trace_url: String,
    pub openai_compliance_url: String,
    pub chatgpt_ios_url: String,
    pub claude_trace_url: String,
    pub claude_api_url: String,
    pub gemini_url: String,
    pub google_terms_url: String,
    pub youtube_premium_url: String,
    pub disney_url: String,
    pub spotify_url: String,
    pub tiktok_url: String,
    pub primevideo_url: String,
    pub bilibili_hk_url: String,
    pub ip_quality_url: String,
    /// Unset uses the public fallback only with the built-in primary. Empty disables fallback.
    pub ip_fallback_url: Option<String>,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            ip_fallback_url: None,
            netflix_title_a: "https://www.netflix.com/title/70143836".to_string(),
            netflix_title_b: "https://www.netflix.com/title/81280792".to_string(),
            chatgpt_trace_url: "https://chatgpt.com/cdn-cgi/trace".to_string(),
            openai_compliance_url: "https://api.openai.com/compliance/cookie_requirements"
                .to_string(),
            chatgpt_ios_url: "https://ios.chat.openai.com/".to_string(),
            claude_trace_url: "https://claude.ai/cdn-cgi/trace".to_string(),
            claude_api_url: "https://api.anthropic.com/v1/messages".to_string(),
            gemini_url: "https://gemini.google.com/app".to_string(),
            google_terms_url: "https://policies.google.com/terms".to_string(),
            youtube_premium_url: "https://www.youtube.com/premium".to_string(),
            disney_url: "https://www.disneyplus.com/".to_string(),
            spotify_url: "https://open.spotify.com/".to_string(),
            tiktok_url: "https://www.tiktok.com/".to_string(),
            primevideo_url: "https://www.primevideo.com/".to_string(),
            bilibili_hk_url:
                "https://api.bilibili.com/pgc/player/web/playurl?ep_id=98603&qn=64&fnval=16"
                    .to_string(),
            ip_quality_url: DEFAULT_IP_URL.to_string(),
        }
    }
}

// Bind one immutable probe set per run, including concurrent probes on the same task.
tokio::task_local! {static ACTIVE_CONFIG: std::sync::Arc<ProbeConfig>;}
pub(crate) async fn with_probe_config<F: std::future::Future>(
    cfg: ProbeConfig,
    run: F,
) -> F::Output {
    ACTIVE_CONFIG.scope(std::sync::Arc::new(cfg), run).await
}
pub(crate) async fn read_probe_config() -> anyhow::Result<ProbeConfig> {
    let path = unlock_probes_path();
    match tokio::fs::read_to_string(path).await {
        Ok(text) => toml::from_str(&text).map_err(|e| {
            anyhow::anyhow!(
                "unlock_probes.toml 格式错误，字节位置 {}。请检查配置后重试",
                e.span().map_or(0, |s| s.start)
            )
        }),
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && std::env::var_os("NODEPILOT_UNLOCK_PROBES").is_none() =>
        {
            Ok(ProbeConfig::default())
        }
        Err(e) => Err(anyhow::anyhow!("无法读取 unlock_probes.toml：{e}")),
    }
}

pub fn load_probe_config() -> ProbeConfig {
    std::fs::read_to_string(unlock_probes_path())
        .ok()
        .and_then(|v| toml::from_str(&v).ok())
        .unwrap_or_default()
}

fn active_config() -> std::sync::Arc<ProbeConfig> {
    ACTIVE_CONFIG
        .try_with(std::sync::Arc::clone)
        .unwrap_or_else(|_| std::sync::Arc::new(load_probe_config()))
}

const SERVICE_LIST: &[(&str, &str)] = &[
    ("chatgpt", "ChatGPT"),
    ("claude", "Claude"),
    ("gemini", "Gemini"),
    ("youtube", "YouTube Premium"),
    ("netflix", "Netflix"),
    ("disney", "Disney+"),
    ("spotify", "Spotify"),
    ("tiktok", "TikTok"),
    ("primevideo", "Prime Video"),
    ("openai-api", "OpenAI API"),
    ("bilibili-hk", "哔哩哔哩港澳台"),
];

fn re(pat: &str) -> Regex {
    Regex::new(pat).expect("valid regex")
}

static TRACE_LOC_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|\n)loc=([A-Za-z]{2})"));
static PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^([a-z]{2})[-_]"));
static NF_REQ_COUNTRY_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r#""requestCountry"\s*:\s*\{\s*"id"\s*:\s*"([A-Za-z]{2})""#));
static NF_URL_REGION_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)netflix\.com/([a-z]{2})(?:-[a-z]{2})?/"));
static PRIME_TERRITORY_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r#""currentTerritory"\s*:\s*"([A-Za-z]{2})""#));
static TIKTOK_REGION_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?i)data-region=["']([^"']+)["']"#));
static YT_COUNTRY_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r#""countryCode"\s*:\s*"([A-Za-z]{2})""#));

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
    SERVICE_LIST
        .iter()
        .map(|(id, name)| UnlockServiceMeta {
            id: (*id).to_string(),
            name: (*name).to_string(),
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
    if iso.len() == 2
        && iso.bytes().all(|b| b.is_ascii_uppercase())
        && KNOWN_REGIONS.contains(iso.as_str())
    {
        return Some(iso);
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

fn is_cf_challenge(status: u16, body: &str) -> bool {
    if status == 429 {
        return true;
    }
    if matches!(status, 200 | 403 | 503) {
        let lower = body.to_ascii_lowercase();
        if lower.contains("cf-chl-")
            || lower.contains("just a moment")
            || lower.contains("challenge-platform")
            || lower.contains("turnstile")
            || lower.contains("attention required! | cloudflare")
        {
            return true;
        }
    }
    false
}

fn mk(
    id: &str,
    name: &str,
    status: UnlockStatus,
    region: Option<String>,
    detail: impl Into<String>,
) -> UnlockResult {
    UnlockResult {
        id: id.to_string(),
        name: name.to_string(),
        status: status.as_str().to_string(),
        region,
        detail: detail.into(),
    }
}

fn err_status(kind: TunnelErrorKind) -> UnlockStatus {
    match kind {
        TunnelErrorKind::Timeout => UnlockStatus::Timeout,
        TunnelErrorKind::Aborted => UnlockStatus::Unknown,
        _ => UnlockStatus::Failed,
    }
}

async fn check_netflix(
    cfg: &ProbeConfig,
    port: u16,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> UnlockResult {
    let hdrs = [("User-Agent", UA), ("Accept-Language", "en-US,en;q=0.9")];
    let r1 = fetch_request_with_opts(
        Method::GET,
        &cfg.netflix_title_a,
        port,
        timeout_ms,
        300 * 1024,
        &hdrs,
        None,
        verify_tls,
        cancel,
    )
    .await;
    if cancel.is_cancelled() {
        return mk("netflix", "Netflix", UnlockStatus::Unknown, None, "已取消");
    }
    if r1.status == 0 || r1.error.is_some() {
        return mk(
            "netflix",
            "Netflix",
            err_status(r1.error_kind),
            None,
            r1.error.unwrap_or_else(|| "连接失败".to_string()),
        );
    }

    let extract_nf_region = |url: &str, body: &str| {
        NF_REQ_COUNTRY_RE
            .captures(body)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string())
            .or_else(|| {
                NF_URL_REGION_RE
                    .captures(url)
                    .and_then(|c| c.get(1))
                    .map(|m| m.as_str().to_string())
            })
            .and_then(|r| normalize_region(Some(&r)))
    };

    let mut region = extract_nf_region(&r1.final_url, &r1.body);
    let lower1 = r1.body.to_ascii_lowercase();
    if lower1.contains("netflix is not available in your country")
        || lower1.contains("not available in your region")
    {
        return mk(
            "netflix",
            "Netflix",
            UnlockStatus::Blocked,
            region,
            "地区不支持",
        );
    }
    if is_cf_challenge(r1.status, &r1.body) {
        return mk(
            "netflix",
            "Netflix",
            UnlockStatus::Challenge,
            region,
            "需要验证",
        );
    }
    if r1.status == 200 && r1.final_url.contains("/title/") && lower1.contains("netflix") {
        return mk(
            "netflix",
            "Netflix",
            UnlockStatus::Unlocked,
            region.clone(),
            format!(
                "完整解锁{}",
                region
                    .as_deref()
                    .map(|r| format!(" ({})", r))
                    .unwrap_or_default()
            ),
        );
    }
    if r1.status == 403 {
        return mk(
            "netflix",
            "Netflix",
            UnlockStatus::Blocked,
            region,
            "HTTP 403 (IP 封禁)",
        );
    }

    // Second licensed title probe to prevent false OriginalsOnly when title A isn't licensed in region.
    let r2 = fetch_request_with_opts(
        Method::GET,
        &cfg.netflix_title_b,
        port,
        timeout_ms,
        300 * 1024,
        &hdrs,
        None,
        verify_tls,
        cancel,
    )
    .await;
    if region.is_none() {
        region = extract_nf_region(&r2.final_url, &r2.body);
    }
    if is_cf_challenge(r2.status, &r2.body) {
        return mk(
            "netflix",
            "Netflix",
            UnlockStatus::Challenge,
            region,
            "需要验证",
        );
    }
    if r2.status == 0 {
        return mk(
            "netflix",
            "Netflix",
            err_status(r2.error_kind),
            region,
            "第二个片源请求失败",
        );
    }
    if r2.status == 200
        && r2.final_url.contains("/title/")
        && r2.body.to_ascii_lowercase().contains("netflix")
    {
        return mk(
            "netflix",
            "Netflix",
            UnlockStatus::Unlocked,
            region.clone(),
            format!(
                "完整解锁{}",
                region
                    .as_deref()
                    .map(|r| format!(" ({})", r))
                    .unwrap_or_default()
            ),
        );
    }
    mk(
        "netflix",
        "Netflix",
        UnlockStatus::Unknown,
        region,
        format!("无法确认片源，HTTP {}/{}", r1.status, r2.status),
    )
}

async fn check_chatgpt(
    cfg: &ProbeConfig,
    port: u16,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> UnlockResult {
    let hdrs = [("User-Agent", UA), ("Accept-Language", "en-US,en;q=0.9")];
    let (trace, compliance, ios) = tokio::join!(
        fetch_request_with_opts(
            Method::GET,
            &cfg.chatgpt_trace_url,
            port,
            timeout_ms,
            16 * 1024,
            &hdrs,
            None,
            verify_tls,
            cancel
        ),
        fetch_request_with_opts(
            Method::GET,
            &cfg.openai_compliance_url,
            port,
            timeout_ms,
            64 * 1024,
            &hdrs,
            None,
            verify_tls,
            cancel
        ),
        fetch_request_with_opts(
            Method::GET,
            &cfg.chatgpt_ios_url,
            port,
            timeout_ms,
            64 * 1024,
            &hdrs,
            None,
            verify_tls,
            cancel
        )
    );

    if cancel.is_cancelled() {
        return mk("chatgpt", "ChatGPT", UnlockStatus::Unknown, None, "已取消");
    }
    let region = normalize_region(parse_trace_loc(&trace.body).as_deref());

    if compliance.status == 0 && ios.status == 0 {
        return mk(
            "chatgpt",
            "ChatGPT",
            err_status(compliance.error_kind),
            region,
            compliance.error.unwrap_or_else(|| "连接失败".to_string()),
        );
    }

    if is_cf_challenge(compliance.status, &compliance.body)
        && is_cf_challenge(ios.status, &ios.body)
    {
        return mk(
            "chatgpt",
            "ChatGPT",
            UnlockStatus::Challenge,
            region,
            "Cloudflare 风控/验证",
        );
    }

    let web_blocked = compliance
        .body
        .to_ascii_lowercase()
        .contains("unsupported_country")
        || compliance.status == 403;
    let ios_lower = ios.body.to_ascii_lowercase();
    let ios_blocked = ios_lower.contains("unsupported_country")
        || ios_lower.contains("vpn")
        || ios_lower.contains("request is not allowed")
        || ios.status == 403;

    let web_ok = (200..300).contains(&compliance.status)
        && !web_blocked
        && !is_cf_challenge(compliance.status, &compliance.body)
        && serde_json::from_str::<serde_json::Value>(&compliance.body).is_ok_and(|v| v.is_object());
    let app_ok =
        (200..300).contains(&ios.status) && !ios_blocked && !is_cf_challenge(ios.status, &ios.body);
    match (web_ok, app_ok) {
        (true, true) => mk(
            "chatgpt",
            "ChatGPT",
            UnlockStatus::Unlocked,
            region.clone(),
            format!(
                "完整解锁 (Web+App){}",
                region
                    .as_deref()
                    .map(|r| format!(" {}", r))
                    .unwrap_or_default()
            ),
        ),
        (true, false) => mk(
            "chatgpt",
            "ChatGPT",
            UnlockStatus::WebOnly,
            region,
            "Web 通过，App 未确认",
        ),
        (false, true) => mk(
            "chatgpt",
            "ChatGPT",
            UnlockStatus::AppOnly,
            region,
            "App 通过，Web 未确认",
        ),
        (false, false) if web_blocked && ios_blocked => mk(
            "chatgpt",
            "ChatGPT",
            UnlockStatus::Blocked,
            region,
            "两端均受限",
        ),
        _ => mk(
            "chatgpt",
            "ChatGPT",
            UnlockStatus::Unknown,
            region,
            format!("Web HTTP {}，App HTTP {}", compliance.status, ios.status),
        ),
    }
}

async fn check_claude(
    cfg: &ProbeConfig,
    port: u16,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> UnlockResult {
    let hdrs = [("User-Agent", UA), ("Accept-Language", "en-US,en;q=0.9")];
    let api_hdrs = [
        ("User-Agent", UA),
        ("anthropic-version", "2023-06-01"),
        ("Content-Type", "application/json"),
    ];
    let (trace, api) = tokio::join!(
        fetch_request_with_opts(
            Method::GET,
            &cfg.claude_trace_url,
            port,
            timeout_ms,
            16 * 1024,
            &hdrs,
            None,
            verify_tls,
            cancel
        ),
        fetch_request_with_opts(
            Method::POST,
            &cfg.claude_api_url,
            port,
            timeout_ms,
            32 * 1024,
            &api_hdrs,
            Some(b"{}".to_vec()),
            verify_tls,
            cancel
        )
    );

    if cancel.is_cancelled() {
        return mk("claude", "Claude", UnlockStatus::Unknown, None, "已取消");
    }
    let region = normalize_region(parse_trace_loc(&trace.body).as_deref());
    if api.status == 0 {
        return mk(
            "claude",
            "Claude",
            err_status(api.error_kind),
            region,
            api.error.unwrap_or_else(|| "连接失败".to_string()),
        );
    }
    if matches!(api.status, 401 | 400 | 405 | 200..=299) {
        return mk(
            "claude",
            "Claude",
            UnlockStatus::Reachable,
            region,
            format!("API 可达，未验证服务权限（HTTP {}）", api.status),
        );
    }
    if is_cf_challenge(api.status, &api.body) {
        return mk(
            "claude",
            "Claude",
            UnlockStatus::Challenge,
            region,
            "Cloudflare 风控/限流",
        );
    }
    mk(
        "claude",
        "Claude",
        if matches!(api.status, 403 | 451) {
            UnlockStatus::Blocked
        } else {
            UnlockStatus::Failed
        },
        region,
        format!("HTTP {}", api.status),
    )
}

async fn check_gemini(
    cfg: &ProbeConfig,
    port: u16,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> UnlockResult {
    let hdrs = [("User-Agent", UA), ("Accept-Language", "en-US,en;q=0.9")];
    let (gem, terms) = tokio::join!(
        fetch_request_with_opts(
            Method::GET,
            &cfg.gemini_url,
            port,
            timeout_ms,
            256 * 1024,
            &hdrs,
            None,
            verify_tls,
            cancel
        ),
        fetch_request_with_opts(
            Method::GET,
            &cfg.google_terms_url,
            port,
            timeout_ms,
            64 * 1024,
            &hdrs,
            None,
            verify_tls,
            cancel
        )
    );

    if cancel.is_cancelled() {
        return mk("gemini", "Gemini", UnlockStatus::Unknown, None, "已取消");
    }
    if gem.status == 0 {
        return mk(
            "gemini",
            "Gemini",
            err_status(gem.error_kind),
            None,
            gem.error.unwrap_or_else(|| "连接失败".to_string()),
        );
    }

    // Detect hidden "Send-to-CN" (送中) via policies.google.com/terms redirect or google.cn.
    if terms.final_url.contains("google.cn")
        || terms.final_url.contains("hl=zh-CN&gl=CN")
        || gem.final_url.contains("google.cn")
    {
        return mk(
            "gemini",
            "Gemini",
            UnlockStatus::Blocked,
            Some("CN".into()),
            "Google 判定为 CN (送中)",
        );
    }

    let lower = gem.body.to_ascii_lowercase();
    if lower.contains("isn't available in your country")
        || lower.contains("isn't available in your region")
        || lower.contains("not available in your country")
        || lower.contains("not available in your region")
        || lower.contains("gemini isn't currently supported")
        || gem.final_url.contains("/faq")
    {
        return mk(
            "gemini",
            "Gemini",
            UnlockStatus::Blocked,
            None,
            "地区不支持",
        );
    }

    if (200..300).contains(&gem.status) && !is_cf_challenge(gem.status, &gem.body) {
        mk(
            "gemini",
            "Gemini",
            UnlockStatus::Reachable,
            None,
            "应用页面可达，未验证会话",
        )
    } else if is_cf_challenge(gem.status, &gem.body) {
        mk(
            "gemini",
            "Gemini",
            UnlockStatus::Challenge,
            None,
            format!("风控/限流 (HTTP {})", gem.status),
        )
    } else {
        mk(
            "gemini",
            "Gemini",
            UnlockStatus::Blocked,
            None,
            format!("HTTP {}", gem.status),
        )
    }
}

async fn check_youtube(
    cfg: &ProbeConfig,
    port: u16,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> UnlockResult {
    let hdrs = [
        ("User-Agent", UA),
        ("Accept-Language", "en-US,en;q=0.9"),
        ("Cookie", "CONSENT=YES+cb.20210328-17-p0.en+FX+667"),
    ];
    let res = fetch_request_with_opts(
        Method::GET,
        &cfg.youtube_premium_url,
        port,
        timeout_ms,
        350 * 1024,
        &hdrs,
        None,
        verify_tls,
        cancel,
    )
    .await;
    if cancel.is_cancelled() {
        return mk(
            "youtube",
            "YouTube Premium",
            UnlockStatus::Unknown,
            None,
            "已取消",
        );
    }
    if res.status == 0 {
        return mk(
            "youtube",
            "YouTube Premium",
            err_status(res.error_kind),
            None,
            res.error.unwrap_or_else(|| "连接失败".to_string()),
        );
    }
    if res.final_url.contains("google.cn") {
        return mk(
            "youtube",
            "YouTube Premium",
            UnlockStatus::Blocked,
            Some("CN".into()),
            "重定向至 google.cn (送中)",
        );
    }
    let region = YT_COUNTRY_RE
        .captures(&res.body)
        .and_then(|c| c.get(1))
        .and_then(|m| normalize_region(Some(m.as_str())));

    let lower = res.body.to_ascii_lowercase();
    if lower.contains("premium is not available in your country")
        || lower.contains("not available in your country")
        || lower.contains("not available in your region")
    {
        return mk(
            "youtube",
            "YouTube Premium",
            UnlockStatus::Blocked,
            region,
            "地区不支持",
        );
    }
    if is_cf_challenge(res.status, &res.body) {
        return mk(
            "youtube",
            "YouTube Premium",
            UnlockStatus::Challenge,
            region,
            "需要验证",
        );
    }
    if (200..300).contains(&res.status) && (region.is_none() || !lower.contains("youtube premium"))
    {
        return mk(
            "youtube",
            "YouTube Premium",
            UnlockStatus::Reachable,
            region,
            "页面可达，缺少 Premium 地区信息",
        );
    }
    if (200..300).contains(&res.status) {
        mk(
            "youtube",
            "YouTube Premium",
            UnlockStatus::Unlocked,
            region.clone(),
            format!(
                "可用{}",
                region
                    .as_deref()
                    .map(|r| format!(" ({})", r))
                    .unwrap_or_default()
            ),
        )
    } else {
        mk(
            "youtube",
            "YouTube Premium",
            UnlockStatus::Blocked,
            region,
            format!("HTTP {}", res.status),
        )
    }
}

async fn check_bilibili_hk(
    cfg: &ProbeConfig,
    port: u16,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> UnlockResult {
    let hdrs = [("User-Agent", UA), ("Accept-Language", "zh-HK,zh;q=0.9")];
    let res = fetch_request_with_opts(
        Method::GET,
        &cfg.bilibili_hk_url,
        port,
        timeout_ms,
        64 * 1024,
        &hdrs,
        None,
        verify_tls,
        cancel,
    )
    .await;
    if cancel.is_cancelled() {
        return mk(
            "bilibili-hk",
            "哔哩哔哩港澳台",
            UnlockStatus::Unknown,
            None,
            "已取消",
        );
    }
    if res.status == 0 {
        return mk(
            "bilibili-hk",
            "哔哩哔哩港澳台",
            err_status(res.error_kind),
            None,
            res.error.unwrap_or_else(|| "连接失败".to_string()),
        );
    }
    // Strict JSON business code check — never fall back to HTTP 200 == unlocked.
    let code = serde_json::from_str::<serde_json::Value>(&res.body)
        .ok()
        .filter(|_| res.status == 200)
        .and_then(|json| json.get("code")?.as_i64());
    match code {
        Some(0) => mk(
            "bilibili-hk",
            "哔哩哔哩港澳台",
            UnlockStatus::Unlocked,
            None,
            "港澳台番剧可播放",
        ),
        Some(-10403) | Some(-404) => mk(
            "bilibili-hk",
            "哔哩哔哩港澳台",
            UnlockStatus::Blocked,
            None,
            format!("版权地区限制 (code={})", code.unwrap()),
        ),
        Some(-412) => mk(
            "bilibili-hk",
            "哔哩哔哩港澳台",
            UnlockStatus::Challenge,
            None,
            "请求被风控拦截 (code=-412)",
        ),
        Some(other) => mk(
            "bilibili-hk",
            "哔哩哔哩港澳台",
            UnlockStatus::Failed,
            None,
            format!("接口异常 (code={})", other),
        ),
        None => mk(
            "bilibili-hk",
            "哔哩哔哩港澳台",
            UnlockStatus::Failed,
            None,
            format!("非预期响应 (HTTP {})", res.status),
        ),
    }
}

async fn check_openai_api(
    cfg: &ProbeConfig,
    port: u16,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> UnlockResult {
    let hdrs = [("User-Agent", UA), ("Accept-Language", "en-US,en;q=0.9")];
    let res = fetch_request_with_opts(
        Method::GET,
        &cfg.openai_compliance_url,
        port,
        timeout_ms,
        64 * 1024,
        &hdrs,
        None,
        verify_tls,
        cancel,
    )
    .await;
    if cancel.is_cancelled() {
        return mk(
            "openai-api",
            "OpenAI API",
            UnlockStatus::Unknown,
            None,
            "已取消",
        );
    }
    if res.status == 0 {
        return mk(
            "openai-api",
            "OpenAI API",
            err_status(res.error_kind),
            None,
            res.error.unwrap_or_else(|| "连接失败".to_string()),
        );
    }
    let lower = res.body.to_ascii_lowercase();
    if lower.contains("unsupported_country") {
        return mk(
            "openai-api",
            "OpenAI API",
            UnlockStatus::Blocked,
            None,
            "unsupported_country",
        );
    }
    if is_cf_challenge(res.status, &res.body) {
        return mk(
            "openai-api",
            "OpenAI API",
            UnlockStatus::Challenge,
            None,
            "Cloudflare 风控",
        );
    }
    if res.status >= 200 && res.status < 400 {
        mk(
            "openai-api",
            "OpenAI API",
            UnlockStatus::Reachable,
            None,
            "接口可达，未验证 API 权限",
        )
    } else {
        mk(
            "openai-api",
            "OpenAI API",
            UnlockStatus::Blocked,
            None,
            format!("HTTP {}", res.status),
        )
    }
}

async fn check_simple_streaming(
    id: &str,
    name: &str,
    url: &str,
    port: u16,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> UnlockResult {
    let hdrs = [("User-Agent", UA), ("Accept-Language", "en-US,en;q=0.9")];
    let res = fetch_request_with_opts(
        Method::GET,
        url,
        port,
        timeout_ms,
        350 * 1024,
        &hdrs,
        None,
        verify_tls,
        cancel,
    )
    .await;
    if cancel.is_cancelled() {
        return mk(id, name, UnlockStatus::Unknown, None, "已取消");
    }
    if res.status == 0 {
        return mk(
            id,
            name,
            err_status(res.error_kind),
            None,
            res.error.unwrap_or_else(|| "连接失败".to_string()),
        );
    }
    if is_cf_challenge(res.status, &res.body) {
        return mk(id, name, UnlockStatus::Challenge, None, "风控验证拦截");
    }

    let region = match id {
        "tiktok" => TIKTOK_REGION_RE
            .captures(&res.body)
            .and_then(|c| c.get(1))
            .and_then(|m| normalize_region(Some(m.as_str()))),
        "primevideo" => PRIME_TERRITORY_RE
            .captures(&res.body)
            .and_then(|c| c.get(1))
            .and_then(|m| normalize_region(Some(m.as_str()))),
        _ => None,
    };

    let lower = res.body.to_ascii_lowercase();
    if lower.contains("not available in your country")
        || lower.contains("not available in your region")
        || lower.contains("disney+ is not available")
        || lower.contains("prime video is not available")
        || res.final_url.contains("unavailable")
    {
        return mk(id, name, UnlockStatus::Blocked, region, "地区限制页面");
    }

    if id == "tiktok" && (200..300).contains(&res.status) {
        if let Some(ref r) = region {
            if matches!(r.as_str(), "CN" | "HK") {
                return mk(
                    id,
                    name,
                    UnlockStatus::Blocked,
                    region.clone(),
                    format!("地区 {} 不可用", r),
                );
            }
            return mk(
                id,
                name,
                UnlockStatus::Unlocked,
                region.clone(),
                format!("出口地区 {}", r),
            );
        }
    }

    if (200..300).contains(&res.status) {
        mk(
            id,
            name,
            UnlockStatus::Reachable,
            region.clone(),
            format!(
                "页面可达，未验证播放{}",
                region
                    .as_deref()
                    .map(|r| format!(" ({})", r))
                    .unwrap_or_default()
            ),
        )
    } else {
        mk(
            id,
            name,
            UnlockStatus::Blocked,
            region,
            format!("HTTP {}", res.status),
        )
    }
}

pub async fn check_service_by_id(
    id: &str,
    cfg: &ProbeConfig,
    port: u16,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> UnlockResult {
    match id {
        "netflix" => check_netflix(cfg, port, timeout_ms, verify_tls, cancel).await,
        "chatgpt" => check_chatgpt(cfg, port, timeout_ms, verify_tls, cancel).await,
        "claude" => check_claude(cfg, port, timeout_ms, verify_tls, cancel).await,
        "gemini" => check_gemini(cfg, port, timeout_ms, verify_tls, cancel).await,
        "youtube" => check_youtube(cfg, port, timeout_ms, verify_tls, cancel).await,
        "spotify" => {
            check_simple_streaming(
                "spotify",
                "Spotify",
                &cfg.spotify_url,
                port,
                timeout_ms,
                verify_tls,
                cancel,
            )
            .await
        }
        "bilibili-hk" => check_bilibili_hk(cfg, port, timeout_ms, verify_tls, cancel).await,
        "openai-api" => check_openai_api(cfg, port, timeout_ms, verify_tls, cancel).await,
        "disney" => {
            check_simple_streaming(
                "disney",
                "Disney+",
                &cfg.disney_url,
                port,
                timeout_ms,
                verify_tls,
                cancel,
            )
            .await
        }
        "tiktok" => {
            check_simple_streaming(
                "tiktok",
                "TikTok",
                &cfg.tiktok_url,
                port,
                timeout_ms,
                verify_tls,
                cancel,
            )
            .await
        }
        "primevideo" => {
            check_simple_streaming(
                "primevideo",
                "Prime Video",
                &cfg.primevideo_url,
                port,
                timeout_ms,
                verify_tls,
                cancel,
            )
            .await
        }
        other => mk(other, other, UnlockStatus::Unknown, None, "未知服务"),
    }
}

/// Run selected services for one node with bounded per-node concurrency (2).
pub async fn check_node(
    port: u16,
    service_ids: Option<&[String]>,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> Vec<UnlockResult> {
    let cfg = active_config();
    let ids: Vec<String> = match service_ids {
        Some(list) => SERVICE_LIST
            .iter()
            .filter(|(id, _)| list.iter().any(|x| x == id))
            .map(|(id, _)| (*id).to_string())
            .collect(),
        _ => SERVICE_LIST
            .iter()
            .map(|(id, _)| (*id).to_string())
            .collect(),
    };

    let cancel_owned = cancel.clone();
    stream::iter(ids)
        .map(move |id| {
            let cancel = cancel_owned.clone();
            let cfg = std::sync::Arc::clone(&cfg);
            async move {
                if cancel.is_cancelled() {
                    mk(&id, &id, UnlockStatus::Unknown, None, "已取消")
                } else {
                    check_service_by_id(&id, &cfg, port, timeout_ms, verify_tls, &cancel).await
                }
            }
        })
        .buffered(2)
        .collect()
        .await
}

mod ip;
pub(crate) use ip::query_exit_ip;
use ip::DEFAULT_IP_URL;
pub use ip::{check_ip_quality, IpQualityInfo};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_trace_and_normalize_region() {
        assert_eq!(
            parse_trace_loc("fl=123\nloc=SG\ntls=TLSv1.3"),
            Some("SG".into())
        );
        assert_eq!(normalize_region(Some("us-ttp")), Some("US".into()));
        assert_eq!(
            normalize_region(Some("Singapore-Central")),
            Some("SG".into())
        );
        assert_eq!(normalize_region(Some("hk-en")), Some("HK".into()));
        assert_eq!(normalize_region(Some("ZZ")), None);
    }

    #[test]
    fn test_cf_challenge_detection() {
        assert!(is_cf_challenge(429, "Too Many Requests"));
        assert!(is_cf_challenge(403, "<title>Just a moment...</title>"));
        assert!(!is_cf_challenge(403, "unsupported_country"));
        assert!(!is_cf_challenge(200, "ok"));
    }

    #[test]
    fn test_probe_config_default_toml_roundtrip() {
        let cfg = ProbeConfig::default();
        let s = toml::to_string(&cfg).unwrap();
        let parsed: ProbeConfig = toml::from_str(&s).unwrap();
        assert_eq!(parsed.netflix_title_a, cfg.netflix_title_a);
        assert_eq!(parsed.claude_api_url, cfg.claude_api_url);
    }
}
