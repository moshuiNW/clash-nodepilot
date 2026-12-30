// Build an exportable Clash/Mihomo config from test results, rewrite dangling
// rule targets safely, preserve rule-providers/sub-rules, and write atomically.
use crate::core::engine::NodeResult;
use crate::core::stats::{bytes_to_mbs, sanitize_filename};
use crate::core::subscription::ProxyEntry;
use anyhow::{anyhow, ensure, Result};
use chrono::Local;
use regex::Regex;
use serde_yaml_ng::{Mapping, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use tokio::io::AsyncWriteExt;

/// Flag emoji from a two-letter ISO country code.
pub fn flag_from_country_code(code: Option<&str>) -> String {
    let Some(c) = code else {
        return String::new();
    };
    let bytes = c.as_bytes();
    if bytes.len() != 2 || !bytes.iter().all(|b| b.is_ascii_alphabetic()) {
        return String::new();
    }
    let a = 0x1F1E6u32 + (bytes[0].to_ascii_uppercase() - b'A') as u32;
    let b = 0x1F1E6u32 + (bytes[1].to_ascii_uppercase() - b'A') as u32;
    match (char::from_u32(a), char::from_u32(b)) {
        (Some(c1), Some(c2)) => format!("{}{}", c1, c2),
        _ => String::new(),
    }
}

/// Split a Clash rule on top-level commas, preserving commas inside parentheses
/// (e.g. `AND,((DOMAIN,a.com),(NETWORK,tcp)),PROXY`).
pub fn split_rule(rule: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut cur = String::new();
    for ch in rule.chars() {
        match ch {
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    parts.push(cur);
    parts
}

/// Point a rule at a policy that exists in the exported config.
/// Preserves `SUB-RULE` target names (column 2 in `SUB-RULE,(cond),sub-rule-name` is a sub-rule
/// table reference, not a proxy group).
pub fn retarget_rule(rule: &str, known_targets: &HashSet<String>, fallback_group: &str) -> String {
    retarget_with_names(rule, known_targets, fallback_group, &HashMap::new())
}

fn retarget_with_names(
    rule: &str,
    known_targets: &HashSet<String>,
    fallback_group: &str,
    renamed: &HashMap<&str, &str>,
) -> String {
    let mut parts = split_rule(rule);
    if parts.len() < 2 {
        return rule.to_string();
    }
    let rule_type = parts[0].trim().to_ascii_uppercase();
    if rule_type == "SUB-RULE" {
        return rule.to_string();
    }
    let policy_idx = if matches!(rule_type.as_str(), "MATCH" | "FINAL") {
        1
    } else {
        2
    };
    if parts.len() <= policy_idx {
        return rule.to_string();
    }
    let policy = parts[policy_idx].trim();
    if policy.is_empty() || BUILTINS.contains(&policy) {
        return rule.to_string();
    }
    let target = if let Some(target) = renamed.get(policy) {
        // Commas separate rule fields and cannot be used in policy references.
        if target.contains(',') {
            fallback_group
        } else {
            target
        }
    } else if known_targets.contains(policy) {
        return rule.to_string();
    } else {
        fallback_group
    };
    parts[policy_idx] = target.to_string();
    parts.join(",")
}

/// Pass 1: full Chinese/English country & city names (unambiguous, checked before 2-letter codes).
static FULL_NAME_HINTS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let defs: &[(&str, &str)] = &[
        (r"(?i)香港|Hong ?Kong", "HK"),
        (r"(?i)台湾|台灣|Taiwan|台北|臺北", "TW"),
        (r"(?i)日本|Japan|东京|東京|大阪|埼玉|名古屋", "JP"),
        (r"(?i)新加坡|Singapore|狮城|獅城", "SG"),
        (r"(?i)韩国|韓國|Korea|首尔|首爾|春川", "KR"),
        (
            r"(?i)美国|美國|United ?States|America|洛杉矶|圣何塞|西雅图|硅谷|纽约|芝加哥|达拉斯|凤凰城|迈阿密",
            "US",
        ),
        (r"(?i)英国|英國|United ?Kingdom|Britain|London|伦敦", "GB"),
        (r"(?i)德国|德國|Germany|法兰克福|法蘭克福|Frankfurt", "DE"),
        (r"(?i)法国|法國|France|巴黎|Paris", "FR"),
        (r"(?i)印度尼西亚|印尼|Indonesia|雅加达", "ID"),
        (r"(?i)马来西亚|馬來西亞|马来|Malaysia|吉隆坡", "MY"),
        (r"(?i)越南|Vietnam|胡志明|河内", "VN"),
        (r"(?i)泰国|泰國|Thailand|曼谷", "TH"),
        (r"(?i)菲律宾|菲律賓|Philippines|马尼拉", "PH"),
        (r"(?i)印度|India|孟买|班加罗尔", "IN"),
        (r"(?i)俄罗斯|俄羅斯|Russia|莫斯科|圣彼得堡", "RU"),
        (r"(?i)加拿大|Canada|多伦多|温哥华|蒙特利尔", "CA"),
        (r"(?i)澳大利亚|澳洲|Australia|悉尼|墨尔本", "AU"),
        (r"(?i)荷兰|荷蘭|Netherlands|阿姆斯特丹", "NL"),
        (r"(?i)土耳其|Turkey|Türkiye|伊斯坦布尔", "TR"),
        (r"(?i)阿根廷|Argentina|布宜诺斯艾利斯", "AR"),
        (r"(?i)巴西|Brazil|圣保罗", "BR"),
        (r"(?i)瑞士|Switzerland|苏黎世", "CH"),
        (r"(?i)瑞典|Sweden|斯德哥尔摩", "SE"),
        (r"(?i)爱尔兰|愛爾蘭|Ireland|都柏林", "IE"),
        (r"(?i)意大利|義大利|Italy|米兰|罗马", "IT"),
        (r"(?i)西班牙|Spain|马德里", "ES"),
        (r"(?i)波兰|波蘭|Poland|华沙", "PL"),
        (r"(?i)乌克兰|烏克蘭|Ukraine|基辅", "UA"),
        (r"(?i)阿联酋|迪拜|Emirates|Dubai", "AE"),
        (r"(?i)芬兰|芬蘭|Finland|赫尔辛基", "FI"),
        (r"(?i)挪威|Norway|奥斯陆", "NO"),
        (r"(?i)丹麦|丹麥|Denmark|哥本哈根", "DK"),
        (r"(?i)新西兰|紐西蘭|New ?Zealand|奥克兰", "NZ"),
        (r"(?i)墨西哥|Mexico", "MX"),
        (r"(?i)南非|South ?Africa|约翰内斯堡", "ZA"),
        (r"(?i)以色列|Israel|特拉维夫", "IL"),
        (r"(?i)智利|Chile|圣地亚哥", "CL"),
        (r"(?i)奥地利|奧地利|Austria|维也纳", "AT"),
        (r"(?i)比利时|比利時|Belgium|布鲁塞尔", "BE"),
        (r"(?i)捷克|Czech|布拉格", "CZ"),
        (r"(?i)葡萄牙|Portugal|里斯本", "PT"),
        (r"(?i)澳门|澳門|Macao|Macau", "MO"),
        (r"(?i)中国|中國|China", "CN"),
    ];
    defs.iter()
        .map(|(pat, code)| (Regex::new(pat).expect("valid full hint regex"), *code))
        .collect()
});

/// Pass 2: 2-letter ISO codes strictly bounded by non-ASCII-letter characters so substrings inside
/// English words (`Singapore` != `IN`, `node` != `DE`, `provider` != `ID`, `plus` != `US`,
/// `test` != `ES`) can never false-match.
static CODE_HINTS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let codes: &[(&str, &str)] = &[
        ("HK", "HK"),
        ("TW", "TW"),
        ("JP", "JP"),
        ("SG", "SG"),
        ("KR", "KR"),
        ("US", "US"),
        ("UK", "GB"),
        ("GB", "GB"),
        ("DE", "DE"),
        ("FR", "FR"),
        ("ID", "ID"),
        ("MY", "MY"),
        ("VN", "VN"),
        ("TH", "TH"),
        ("PH", "PH"),
        ("IN", "IN"),
        ("RU", "RU"),
        ("CA", "CA"),
        ("AU", "AU"),
        ("NL", "NL"),
        ("TR", "TR"),
        ("AR", "AR"),
        ("BR", "BR"),
        ("CH", "CH"),
        ("SE", "SE"),
        ("IE", "IE"),
        ("IT", "IT"),
        ("ES", "ES"),
        ("PL", "PL"),
        ("UA", "UA"),
        ("AE", "AE"),
        ("FI", "FI"),
        ("NO", "NO"),
        ("DK", "DK"),
        ("NZ", "NZ"),
        ("MX", "MX"),
        ("ZA", "ZA"),
        ("IL", "IL"),
        ("CL", "CL"),
        ("AT", "AT"),
        ("BE", "BE"),
        ("CZ", "CZ"),
        ("PT", "PT"),
        ("MO", "MO"),
        ("CN", "CN"),
    ];
    codes
        .iter()
        .map(|(token, code)| {
            let pat = format!(r"(?i)(?:^|[^A-Za-z]){}(?:$|[^A-Za-z])", token);
            (Regex::new(&pat).expect("valid code hint regex"), *code)
        })
        .collect()
});

pub fn infer_country_code(name: &str) -> Option<&'static str> {
    for (re, code) in FULL_NAME_HINTS.iter() {
        if re.is_match(name) {
            return Some(*code);
        }
    }
    for (re, code) in CODE_HINTS.iter() {
        if re.is_match(name) {
            return Some(*code);
        }
    }
    None
}

pub struct ExportOptions<'a> {
    pub proxies: &'a HashMap<String, ProxyEntry>,
    pub group_name: &'a str,
    pub rename: bool,
    pub template: Option<&'a str>,
    pub include_auto_groups: bool,
    pub original_doc: Option<&'a Value>,
    pub keep_original_rules: bool,
    /// When `true`, emit only `proxies:` (ideal for Clash/Mihomo `proxy-providers`).
    pub proxies_only: bool,
}

fn short_unlock_summary(r: &NodeResult) -> String {
    let Some(ref list) = r.unlock else {
        return String::new();
    };
    let mut tags: Vec<&'static str> = Vec::new();
    for item in list {
        if item.status != "unlocked" {
            continue;
        }
        let tag = match item.id.as_str() {
            "netflix" => "NF",
            "chatgpt" => "GPT",
            "claude" => "CLD",
            "gemini" => "GM",
            "openai-api" => "OAI",
            "youtube" => "YT",
            "disney" => "DP",
            "spotify" => "SP",
            "tiktok" => "TT",
            "primevideo" => "PV",
            "bilibili-hk" => "Bili",
            _ => continue,
        };
        tags.push(tag);
    }
    tags.join("+")
}

static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{\{\.?([A-Za-z]+)\}\}|\{([A-Za-z]+)\}").expect("valid template expression")
});

fn speed_label(bps: Option<f64>) -> String {
    let Some(sample) = bps.filter(|v| v.is_finite() && *v > 0.0) else {
        return "N/A".into();
    };
    let mib = bytes_to_mbs(sample, 1000.0);
    if mib >= 1.0 {
        format!("{mib:.2}MiB/s")
    } else {
        format!("{:.0}KiB/s", mib * 1024.0)
    }
}

fn format_renamed_node(
    r: &NodeResult,
    counters: &mut HashMap<String, usize>,
    template: Option<&str>,
) -> String {
    let ip_country = r
        .ip_info
        .as_ref()
        .and_then(|i| i.country.as_deref())
        .filter(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_alphabetic()));
    let code_owned: Option<String> = infer_country_code(&r.name)
        .map(String::from)
        .or_else(|| ip_country.map(|c| c.to_ascii_uppercase()));
    let code = code_owned.as_deref();

    let flag = flag_from_country_code(code);
    let key = code.unwrap_or("XX").to_string();
    let n = counters.entry(key).and_modify(|v| *v += 1).or_insert(1);
    let index = format!("{:03}", *n);

    let speed_text = speed_label(r.download_bps);

    if let Some(tpl) = template.filter(|t| !t.trim().is_empty()) {
        let lat_text = r
            .latency
            .map(|l| l.to_string())
            .unwrap_or_else(|| "N/A".to_string());
        let unlock_text = short_unlock_summary(r);
        let exit_ip = r.ip_info.as_ref().map(|i| i.ip.as_str()).unwrap_or("");
        let ip_type = r.ip_info.as_ref().map(|i| i.label.as_str()).unwrap_or("");

        let up_text = speed_label(r.upload_bps);
        // Single pass: never re-evaluate a placeholder in a node's original name.
        PLACEHOLDER
            .replace_all(tpl, |captures: &regex::Captures<'_>| {
                let key = captures
                    .get(1)
                    .or_else(|| captures.get(2))
                    .unwrap()
                    .as_str();
                match key {
                    "Flag" => flag.as_str(),
                    "CountryCode" => code.unwrap_or(""),
                    "Index" => index.as_str(),
                    "Speed" => speed_text.as_str(),
                    "UploadSpeed" => up_text.as_str(),
                    "LatencyMs" => lat_text.as_str(),
                    "Unlock" => unlock_text.as_str(),
                    "ExitIP" => exit_ip,
                    "IpType" => ip_type,
                    "Name" => r.name.as_str(),
                    _ => &captures[0],
                }
                .to_string()
            })
            .trim()
            .to_string()
    } else {
        let label = match code {
            Some(c) => format!("{} {}", flag, c),
            None if !flag.is_empty() => flag,
            None => "🌐".to_string(),
        };
        format!("{} {} | ⬇️ {}", label, index, speed_text)
            .trim()
            .to_string()
    }
}

const BUILTINS: &[&str] = &[
    "DIRECT",
    "REJECT",
    "REJECT-DROP",
    "PASS",
    "COMPATIBLE",
    "GLOBAL",
];
const AUTO: &str = "♻️ 自动选择";
const FALLBACK: &str = "🔄 故障转移";

/// The preview and the serialized file must use the same collision resolution.
pub fn export_names(results: &[NodeResult], opts: &ExportOptions<'_>) -> Result<Vec<String>> {
    ensure!(!results.is_empty(), "没有可导出的节点");
    let mut used: HashSet<String> = BUILTINS.iter().map(|&s| s.to_owned()).collect();
    if !opts.proxies_only {
        let group = opts.group_name.trim();
        ensure!(
            !group.is_empty() && !group.contains(',') && !group.chars().any(char::is_control),
            "主策略组名称不能为空或包含逗号及控制字符"
        );
        ensure!(
            used.insert(group.to_string()),
            "主策略组名称不能使用内置策略名"
        );
        if opts.include_auto_groups && results.len() > 1 {
            ensure!(
                used.insert(AUTO.into()) && used.insert(FALLBACK.into()),
                "主策略组名称与自动选择或故障转移组重名"
            );
        }
    }
    let mut counters = HashMap::new();
    let mut suffixes = HashMap::<String, usize>::new();
    let mut names = Vec::with_capacity(results.len());
    for (index, r) in results.iter().enumerate() {
        ensure!(
            opts.proxies.contains_key(&r.name),
            "第 {} 个结果找不到对应的原始节点，请重新测速",
            index + 1
        );
        let label = if opts.rename {
            format_renamed_node(r, &mut counters, opts.template)
        } else {
            r.name.clone()
        };
        let base = label.trim();
        ensure!(
            !base.is_empty() && !base.chars().any(char::is_control),
            "第 {} 个节点生成的名称为空或包含控制字符，请检查重命名模板",
            index + 1
        );
        let mut name = base.to_string();
        if !used.insert(name.clone()) {
            let next = suffixes.entry(name).or_insert(2);
            loop {
                name = format!("{base} #{next}");
                *next += 1;
                if used.insert(name.clone()) {
                    break;
                }
            }
        }
        names.push(name);
    }
    Ok(names)
}

pub fn build_export_config(results: &[NodeResult], opts: &ExportOptions<'_>) -> Result<String> {
    let names = export_names(results, opts)?;
    let renamed: HashMap<_, _> = results
        .iter()
        .zip(&names)
        .map(|(r, name)| (r.name.as_str(), name.as_str()))
        .collect();
    ensure!(
        renamed.len() == results.len(),
        "结果列表包含重复节点，请重新测速"
    );
    let mut out_proxies = Vec::with_capacity(results.len());
    for (r, name) in results.iter().zip(&names) {
        let mut entry = opts.proxies[&r.name].raw.clone();
        entry.insert("name".into(), Value::String(name.clone()));
        if let Some(dialer) = entry.get_mut("dialer-proxy") {
            if let Some(target) = dialer.as_str().and_then(|s| renamed.get(s)) {
                *dialer = Value::String((*target).to_owned());
            }
        }
        out_proxies.push(Value::Mapping(entry));
    }
    let header = format!(
        "# 由 clash-nodepilot (Rust) 生成\n# 生成时间: {}\n# 节点数: {}\n\n",
        Local::now().format("%Y-%m-%d %H:%M:%S"),
        out_proxies.len()
    );

    if opts.proxies_only {
        let mut config = Mapping::new();
        config.insert("proxies".into(), Value::Sequence(out_proxies));
        let body = serde_yaml_ng::to_string(&Value::Mapping(config))?;
        return Ok(format!("{}{}", header, body));
    }

    let group = opts.group_name.trim();
    let auto = opts.include_auto_groups && names.len() > 1;
    let mut known: HashSet<String> = names.iter().cloned().collect();
    known.insert(group.into());
    let mut groups = Vec::new();
    let node_names: Vec<_> = names.iter().cloned().map(Value::String).collect();
    let mut choices = node_names.clone();
    if auto {
        choices.extend([Value::String(AUTO.into()), Value::String(FALLBACK.into())]);
    }
    let mut main = Mapping::new();
    main.insert("name".into(), group.into());
    main.insert("type".into(), "select".into());
    main.insert("proxies".into(), Value::Sequence(choices));
    groups.push(Value::Mapping(main));
    if auto {
        for (name, kind) in [(AUTO, "url-test"), (FALLBACK, "fallback")] {
            known.insert(name.into());
            let mut subgroup = Mapping::new();
            subgroup.insert("name".into(), name.into());
            subgroup.insert("type".into(), kind.into());
            subgroup.insert("proxies".into(), Value::Sequence(node_names.clone()));
            subgroup.insert("url".into(), "http://www.gstatic.com/generate_204".into());
            subgroup.insert("interval".into(), 300u64.into());
            groups.push(Value::Mapping(subgroup));
        }
    }

    let mut config = Mapping::new();
    config.insert("mixed-port".into(), Value::Number(7890u64.into()));
    config.insert("allow-lan".into(), Value::Bool(false));
    config.insert("mode".into(), Value::String("rule".into()));
    config.insert("log-level".into(), Value::String("info".into()));
    config.insert("unified-delay".into(), Value::Bool(true));
    config.insert("tcp-concurrent".into(), Value::Bool(true));
    config.insert("proxies".into(), Value::Sequence(out_proxies));
    config.insert("proxy-groups".into(), Value::Sequence(groups));

    let mut rules = Vec::new();
    if let Some(Value::Mapping(original)) = opts.original_doc {
        for key in ["dns", "tun", "sniffer", "profile", "experimental"] {
            if let Some(value) = original.get(key) {
                config.insert(key.into(), value.clone());
            }
        }
        if opts.keep_original_rules {
            if let Some(providers) = original.get("rule-providers") {
                config.insert("rule-providers".into(), providers.clone());
            }
            let rewrite = |values: &Value| -> Result<Vec<Value>> {
                let list = values
                    .as_sequence()
                    .ok_or_else(|| anyhow!("原规则应为数组，请检查 rules 和 sub-rules"))?;
                list.iter()
                    .map(|v| {
                        let rule = v.as_str().ok_or_else(|| anyhow!("原规则应为字符串"))?;
                        Ok(Value::String(retarget_with_names(
                            rule, &known, group, &renamed,
                        )))
                    })
                    .collect()
            };
            if let Some(subs) = original.get("sub-rules") {
                let tables = subs
                    .as_mapping()
                    .ok_or_else(|| anyhow!("原配置 sub-rules 应为映射"))?;
                let mut rewritten = Mapping::new();
                for (key, values) in tables {
                    rewritten.insert(key.clone(), Value::Sequence(rewrite(values)?));
                }
                config.insert("sub-rules".into(), Value::Mapping(rewritten));
            }
            if let Some(top) = original.get("rules") {
                rules = rewrite(top)?;
            }
        }
    }
    if !rules.iter().any(|v| {
        v.as_str()
            .and_then(|s| s.split_once(','))
            .is_some_and(|(name, _)| {
                let kind = name.trim();
                kind.eq_ignore_ascii_case("MATCH") || kind.eq_ignore_ascii_case("FINAL")
            })
    }) {
        rules.push(Value::String(format!("MATCH,{group}")));
    }

    config.insert("rules".into(), Value::Sequence(rules));

    let body = serde_yaml_ng::to_string(&Value::Mapping(config))?;
    Ok(format!("{}{}", header, body))
}

pub(crate) fn check_export_document(content: &str, allow_empty: bool) -> Result<()> {
    let root: Value =
        serde_yaml_ng::from_str(content).map_err(|_| anyhow!("导出 YAML 格式无效，已取消写入"))?;
    let list = root
        .get("proxies")
        .and_then(Value::as_sequence)
        .ok_or_else(|| anyhow!("顶层 proxies 必须是节点数组，已取消写入"))?;
    ensure!(
        allow_empty || !list.is_empty(),
        "节点列表为空，已取消写入以保护已有文件"
    );
    let mut seen = HashSet::new();
    for (index, node) in list.iter().enumerate() {
        let name = node
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let kind = node
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        ensure!(
            !name.is_empty() && !kind.is_empty() && seen.insert(name),
            "第 {} 个节点缺少名称、协议或与其他节点重名，已取消写入",
            index + 1
        );
    }
    Ok(())
}

/// Atomic write with safety checks so a failed or empty export never clobbers a good file,
/// and cleans up the `.tmp` file if `rename` fails.
pub async fn write_export(file_path: &Path, content: &str, allow_empty: bool) -> Result<PathBuf> {
    if content.trim().is_empty() {
        return Err(anyhow!("导出内容为空，已取消写入以保护已有文件"));
    }
    check_export_document(content, allow_empty)?;

    let resolved = if file_path.is_absolute() {
        file_path.to_path_buf()
    } else {
        std::env::current_dir()?.join(file_path)
    };
    let parent = resolved
        .parent()
        .ok_or_else(|| anyhow!("导出路径必须指向文件"))?
        .to_path_buf();
    tokio::fs::create_dir_all(&parent).await?;
    // The temp path removes its file on error or cancellation. Keep it on the
    // destination volume to support an atomic replacement on every platform.
    let (file, tmp) = tokio::task::spawn_blocking(move || {
        tempfile::Builder::new()
            .prefix(".nodepilot-")
            .suffix(".tmp")
            .tempfile_in(parent)
    })
    .await??
    .into_parts();
    let mut file = tokio::fs::File::from_std(file);
    file.write_all(content.as_bytes()).await?;
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    tmp.persist(&resolved)?;
    Ok(resolved)
}

pub fn default_export_name(prefix: &str) -> String {
    let stamp = Local::now().format("%Y%m%d_%H%M%S");
    sanitize_filename(&format!("{}_{}.yaml", prefix, stamp))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_infer_country_code_word_boundaries() {
        // Must NOT false-match 2-letter substrings inside English words
        assert_eq!(infer_country_code("Singapore-01"), Some("SG"));
        assert_eq!(infer_country_code("Finland-01"), Some("FI"));
        assert_eq!(infer_country_code("China-Relay"), Some("CN"));
        assert_eq!(infer_country_code("main-node-01"), None);
        assert_eq!(infer_country_code("provider-valid-plus"), None);
        assert_eq!(infer_country_code("best-test-status"), None);

        // Must match bounded 2-letter codes and full names
        assert_eq!(infer_country_code("HK-01"), Some("HK"));
        assert_eq!(infer_country_code("[US] 洛杉矶 02"), Some("US"));
        assert_eq!(infer_country_code("IN_Mumbai_01"), Some("IN"));
        assert_eq!(infer_country_code("DE-Frankfurt"), Some("DE"));
        assert_eq!(infer_country_code("ES-01"), Some("ES"));
    }

    #[test]
    fn test_retarget_rules_all_cases_including_sub_rule() {
        let known: HashSet<String> = [
            "🚀 节点选择",
            "♻️ 自动选择",
            "🔄 故障转移",
            "DIRECT",
            "REJECT",
            "REJECT-DROP",
            "PASS",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let cases = [
            (
                "DOMAIN-SUFFIX,services.googleapis.cn,闪电猫",
                "DOMAIN-SUFFIX,services.googleapis.cn,🚀 节点选择",
            ),
            (
                "IP-CIDR,91.108.4.0/22,闪电猫,no-resolve",
                "IP-CIDR,91.108.4.0/22,🚀 节点选择,no-resolve",
            ),
            (
                "IP-CIDR,10.0.0.0/8,DIRECT,no-resolve",
                "IP-CIDR,10.0.0.0/8,DIRECT,no-resolve",
            ),
            ("GEOIP,CN,DIRECT", "GEOIP,CN,DIRECT"),
            ("MATCH,闪电猫", "MATCH,🚀 节点选择"),
            ("FINAL,闪电猫", "FINAL,🚀 节点选择"),
            ("MATCH,🚀 节点选择", "MATCH,🚀 节点选择"),
            (
                "DOMAIN,ocsp.apple.com,♻️ 自动选择",
                "DOMAIN,ocsp.apple.com,♻️ 自动选择",
            ),
            (
                "AND,((DOMAIN,a.com),(NETWORK,tcp)),闪电猫",
                "AND,((DOMAIN,a.com),(NETWORK,tcp)),🚀 节点选择",
            ),
            (
                "OR,((DOMAIN,a.com),(DOMAIN,b.com)),DIRECT,no-resolve",
                "OR,((DOMAIN,a.com),(DOMAIN,b.com)),DIRECT,no-resolve",
            ),
            (
                "NOT,((DOMAIN,a.com)),闪电猫",
                "NOT,((DOMAIN,a.com)),🚀 节点选择",
            ),
            (
                "DOMAIN-KEYWORD,google,REJECT",
                "DOMAIN-KEYWORD,google,REJECT",
            ),
            (
                "PROCESS-NAME,chrome.exe,DIRECT",
                "PROCESS-NAME,chrome.exe,DIRECT",
            ),
            ("RULE-SET,reject,REJECT", "RULE-SET,reject,REJECT"),
            (
                "SUB-RULE,(NETWORK,tcp),my-sub-rule",
                "SUB-RULE,(NETWORK,tcp),my-sub-rule",
            ),
        ];

        for (input, expected) in cases {
            assert_eq!(retarget_rule(input, &known, "🚀 节点选择"), expected);
        }
    }

    #[test]
    fn test_build_export_preserves_rule_providers_and_final() {
        let orig_yaml = r#"
proxies:
  - name: HK-01
    type: ss
    server: 1.1.1.1
    port: 443
rule-providers:
  reject:
    type: http
    behavior: domain
    url: https://example.com/reject.yaml
    path: ./ruleset/reject.yaml
rules:
  - RULE-SET,reject,REJECT
  - FINAL,OldGroup
"#;
        let orig_doc: Value = serde_yaml_ng::from_str(orig_yaml).unwrap();
        let mut raw = Mapping::new();
        raw.insert("name".into(), "HK-01".into());
        raw.insert("type".into(), "ss".into());
        raw.insert("server".into(), "1.1.1.1".into());
        raw.insert("port".into(), 443u64.into());
        let entry = ProxyEntry {
            name: "HK-01".into(),
            proxy_type: "ss".into(),
            server: "1.1.1.1".into(),
            port: 443,
            origin: "inline".into(),
            raw,
        };
        let mut proxies = HashMap::new();
        proxies.insert("HK-01".to_string(), entry.clone());
        let mut nr = NodeResult::pending(&entry, 10000);
        nr.status = "done".into();
        nr.latency = Some(42);
        nr.download_bps = Some(10_000_000.0);

        let out = build_export_config(
            &[nr.clone()],
            &ExportOptions {
                proxies: &proxies,
                group_name: "🚀 节点选择",
                rename: false,
                template: None,
                include_auto_groups: false,
                original_doc: Some(&orig_doc),
                keep_original_rules: true,
                proxies_only: false,
            },
        )
        .unwrap();

        assert!(out.contains("rule-providers:"));
        assert!(out.contains("FINAL,🚀 节点选择"));
        // Should NOT append a duplicate MATCH rule when FINAL already exists
        assert!(!out.contains("MATCH,🚀 节点选择"));

        let out_only = build_export_config(
            &[nr],
            &ExportOptions {
                proxies: &proxies,
                group_name: "🚀 节点选择",
                rename: false,
                template: None,
                include_auto_groups: false,
                original_doc: Some(&orig_doc),
                keep_original_rules: true,
                proxies_only: true,
            },
        )
        .unwrap();
        assert!(out_only.contains("proxies:"));
        assert!(!out_only.contains("proxy-groups:"));
        assert!(!out_only.contains("rules:"));
    }

    #[tokio::test]
    async fn test_write_export_protects_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let sentinel_path = dir.path().join("result.yaml");
        let sentinel = "# SENTINEL\nproxies:\n  - name: keepme\n    type: ss\n";
        tokio::fs::write(&sentinel_path, sentinel).await.unwrap();

        assert!(write_export(&sentinel_path, "", false).await.is_err());
        assert!(write_export(&sentinel_path, "mode: rule\n", false)
            .await
            .is_err());
        let survived = tokio::fs::read_to_string(&sentinel_path).await.unwrap();
        assert_eq!(survived, sentinel);
        for bad in [
            "proxies: []",
            "proxies: null",
            "proxies: {}",
            "group:\n  proxies: [item]",
            "proxies: [item]",
            "proxies: [{name: A, type: ss}, {name: A, type: ss}]",
            "proxies: [{name: A}]",
            "proxies: [{type: ss}]",
        ] {
            assert!(write_export(&sentinel_path, bad, false).await.is_err());
            assert_eq!(
                tokio::fs::read_to_string(&sentinel_path).await.unwrap(),
                sentinel
            );
        }
        let updated = "proxies: [{name: new, type: http}]";
        write_export(&sentinel_path, updated, false).await.unwrap();
        assert_eq!(
            tokio::fs::read_to_string(&sentinel_path).await.unwrap(),
            updated
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn export_rewrites_nested_targets_and_keeps_preview_consistent() {
        let doc: Value = serde_yaml_ng::from_str(
            r#"
proxies:
  - {name: HK-01, type: http, server: 127.0.0.1, port: 51000}
  - {name: HK-02, type: http, server: 127.0.0.1, port: 51001}
sub-rules:
  video:
    - MATCH,Old
    - DOMAIN,test.invalid,HK-02
rules:
  - SUB-RULE,(NETWORK,tcp),video
  - MATCH,Old
"#,
        )
        .unwrap();
        let (entries, _) =
            crate::core::subscription::collect_proxies(&doc, "", false, |_| {}).await;
        let rows = entries
            .iter()
            .map(|p| NodeResult::pending(p, p.port))
            .collect::<Vec<_>>();
        let proxies: HashMap<_, _> = entries.into_iter().map(|p| (p.name.clone(), p)).collect();
        let mut opts = ExportOptions {
            proxies: &proxies,
            group_name: "New",
            rename: true,
            template: Some("{{.CountryCode}}"),
            include_auto_groups: true,
            original_doc: Some(&doc),
            keep_original_rules: true,
            proxies_only: false,
        };
        let names = export_names(&rows, &opts).unwrap();
        assert_eq!(names, ["HK", "HK #2"]);
        let out: Value =
            serde_yaml_ng::from_str(&build_export_config(&rows, &opts).unwrap()).unwrap();
        for (i, name) in names.iter().enumerate() {
            assert_eq!(out["proxies"][i]["name"].as_str(), Some(name.as_str()));
        }
        assert_eq!(out["rules"][0], "SUB-RULE,(NETWORK,tcp),video");
        assert_eq!(out["rules"][1], "MATCH,New");
        assert_eq!(out["sub-rules"]["video"][0], "MATCH,New");
        assert_eq!(out["sub-rules"]["video"][1], "DOMAIN,test.invalid,HK #2");
        assert_eq!(out["proxy-groups"][0]["proxies"][2], AUTO);
        opts.template = Some("{{Name}} / {{.Name}} / {Name} / {Speed} / {UploadSpeed}");
        assert_eq!(
            export_names(&rows, &opts).unwrap()[0],
            "HK-01 / HK-01 / HK-01 / N/A / N/A"
        );
        opts.template = Some("DIRECT");
        assert_eq!(
            export_names(&rows, &opts).unwrap(),
            ["DIRECT #2", "DIRECT #3"]
        );
        opts.template = Some("New");
        assert_eq!(export_names(&rows, &opts).unwrap(), ["New #2", "New #3"]);
        opts.template = Some("{ExitIP}");
        assert!(export_names(&rows, &opts).is_err());
        opts.template = None;
        opts.group_name = AUTO;
        assert!(export_names(&rows, &opts).is_err());
        opts.group_name = "New";
        assert!(build_export_config(&[], &opts).is_err());
        let mut bad = rows.clone();
        bad[1].name = "unknown".into();
        assert!(build_export_config(&bad, &opts).is_err());
        assert_eq!(speed_label(Some(1024.0)), "1KiB/s");
        assert_eq!(speed_label(Some(1048576.0)), "1.00MiB/s");
    }
}
