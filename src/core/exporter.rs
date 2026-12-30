// Build an exportable Clash/Mihomo config from test results, rewrite dangling
// rule targets safely, and write atomically without ever clobbering good files.
use crate::core::engine::NodeResult;
use crate::core::stats::{bytes_to_mbs, sanitize_filename};
use crate::core::subscription::ProxyEntry;
use anyhow::{anyhow, Result};
use chrono::Local;
use regex::Regex;
use serde_yaml_ng::{Mapping, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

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
pub fn retarget_rule(rule: &str, known_targets: &HashSet<String>, fallback_group: &str) -> String {
    let mut parts = split_rule(rule);
    if parts.len() < 2 {
        return rule.to_string();
    }
    let rule_type = parts[0].trim().to_uppercase();
    let policy_idx = if matches!(rule_type.as_str(), "MATCH" | "FINAL") {
        1
    } else {
        2
    };
    if parts.len() <= policy_idx {
        return rule.to_string();
    }
    let policy = parts[policy_idx].trim();
    if policy.is_empty() || known_targets.contains(policy) {
        return rule.to_string();
    }
    parts[policy_idx] = fallback_group.to_string();
    parts.join(",")
}

static NAME_HINTS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let defs: &[(&str, &str)] = &[
        (r"(?i)香港|HK|Hong ?Kong", "HK"),
        (r"(?i)台湾|台灣|TW|Taiwan", "TW"),
        (r"(?i)日本|JP|Japan|东京|東京|大阪", "JP"),
        (r"(?i)新加坡|SG|Singapore|狮城", "SG"),
        (r"(?i)韩国|韓國|KR|Korea|首尔", "KR"),
        (r"(?i)美国|US|United ?States|洛杉矶|圣何塞|西雅图", "US"),
        (r"(?i)英国|UK|GB|Britain|London", "GB"),
        (r"(?i)德国|DE|Germany|法兰克福", "DE"),
        (r"(?i)法国|FR|France", "FR"),
        (r"(?i)印度尼西亚|印尼|ID|Indonesia", "ID"),
        (r"(?i)马来西亚|MY|Malaysia", "MY"),
        (r"(?i)越南|VN|Vietnam", "VN"),
        (r"(?i)泰国|TH|Thailand", "TH"),
        (r"(?i)菲律宾|PH|Philippines", "PH"),
        (r"(?i)印度|IN|India", "IN"),
        (r"(?i)俄罗斯|RU|Russia", "RU"),
        (r"(?i)加拿大|CA|Canada", "CA"),
        (r"(?i)澳大利亚|澳洲|AU|Australia", "AU"),
        (r"(?i)荷兰|NL|Netherlands", "NL"),
        (r"(?i)土耳其|TR|Turkey", "TR"),
        (r"(?i)阿根廷|AR|Argentina", "AR"),
        (r"(?i)巴西|BR|Brazil", "BR"),
        (r"(?i)瑞士|CH|Switzerland", "CH"),
        (r"(?i)瑞典|SE|Sweden", "SE"),
        (r"(?i)爱尔兰|IE|Ireland", "IE"),
        (r"(?i)意大利|IT|Italy", "IT"),
        (r"(?i)西班牙|ES|Spain", "ES"),
        (r"(?i)波兰|PL|Poland", "PL"),
        (r"(?i)乌克兰|UA|Ukraine", "UA"),
        (r"(?i)阿联酋|迪拜|AE|Emirates", "AE"),
    ];
    defs.iter()
        .map(|(pat, code)| (Regex::new(pat).expect("valid hint regex"), *code))
        .collect()
});

pub fn infer_country_code(name: &str) -> Option<&'static str> {
    for (re, code) in NAME_HINTS.iter() {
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
}

fn format_renamed_node(
    r: &NodeResult,
    counters: &mut HashMap<String, usize>,
    template: Option<&str>,
) -> String {
    let code = infer_country_code(&r.name);
    let flag = flag_from_country_code(code);
    let key = code.unwrap_or("XX").to_string();
    let n = counters.entry(key).and_modify(|v| *v += 1).or_insert(1);
    let index = format!("{:03}", *n);

    let speed_mbs = r
        .download_bps
        .map(|b| bytes_to_mbs(b, 1000.0))
        .unwrap_or(0.0);
    let speed_text = if speed_mbs >= 1.0 {
        format!("{:.2}MB/s", speed_mbs)
    } else {
        format!("{:.0}KB/s", speed_mbs * 1024.0)
    };

    if let Some(tpl) = template {
        let lat_text = r
            .latency
            .map(|l| l.to_string())
            .unwrap_or_else(|| "N/A".to_string());
        let mut out = tpl.to_string();
        for (keys, val) in [
            (&["{{.Flag}}", "{Flag}", "{{Flag}}"][..], flag.as_str()),
            (
                &["{{.CountryCode}}", "{CountryCode}", "{{CountryCode}}"][..],
                code.unwrap_or(""),
            ),
            (&["{{.Index}}", "{Index}", "{{Index}}"][..], index.as_str()),
            (&["{{.Speed}}", "{Speed}", "{{Speed}}"][..], speed_text.as_str()),
            (
                &["{{.LatencyMs}}", "{LatencyMs}", "{{LatencyMs}}"][..],
                lat_text.as_str(),
            ),
            (&["{{.Name}}", "{Name}", "{{Name}}"][..], r.name.as_str()),
        ] {
            for k in keys {
                out = out.replace(k, val);
            }
        }
        out.trim().to_string()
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

pub fn build_export_config(results: &[NodeResult], opts: &ExportOptions<'_>) -> Result<String> {
    let mut counters: HashMap<String, usize> = HashMap::new();
    let mut out_proxies: Vec<Value> = Vec::new();
    let mut names: Vec<String> = Vec::new();

    for r in results {
        let Some(orig) = opts.proxies.get(&r.name) else {
            continue;
        };
        let mut entry = orig.raw.clone();
        let final_name = if opts.rename {
            format_renamed_node(r, &mut counters, opts.template)
        } else {
            r.name.clone()
        };
        entry.insert(Value::String("name".into()), Value::String(final_name.clone()));
        out_proxies.push(Value::Mapping(entry));
        names.push(final_name);
    }

    let mut groups: Vec<Value> = Vec::new();
    let mut group_names: Vec<String> = Vec::new();

    if !names.is_empty() {
        let proxy_vals: Vec<Value> = names.iter().cloned().map(Value::String).collect();

        let mut main_grp = Mapping::new();
        main_grp.insert("name".into(), Value::String(opts.group_name.to_string()));
        main_grp.insert("type".into(), Value::String("select".into()));
        main_grp.insert("proxies".into(), Value::Sequence(proxy_vals.clone()));
        groups.push(Value::Mapping(main_grp));
        group_names.push(opts.group_name.to_string());

        if opts.include_auto_groups && names.len() > 1 {
            let mut auto_grp = Mapping::new();
            auto_grp.insert("name".into(), Value::String("♻️ 自动选择".into()));
            auto_grp.insert("type".into(), Value::String("url-test".into()));
            auto_grp.insert("proxies".into(), Value::Sequence(proxy_vals.clone()));
            auto_grp.insert(
                "url".into(),
                Value::String("http://www.gstatic.com/generate_204".into()),
            );
            auto_grp.insert("interval".into(), Value::Number(300u64.into()));
            groups.push(Value::Mapping(auto_grp));
            group_names.push("♻️ 自动选择".to_string());

            let mut fb_grp = Mapping::new();
            fb_grp.insert("name".into(), Value::String("🔄 故障转移".into()));
            fb_grp.insert("type".into(), Value::String("fallback".into()));
            fb_grp.insert("proxies".into(), Value::Sequence(proxy_vals));
            fb_grp.insert(
                "url".into(),
                Value::String("http://www.gstatic.com/generate_204".into()),
            );
            fb_grp.insert("interval".into(), Value::Number(300u64.into()));
            groups.push(Value::Mapping(fb_grp));
            group_names.push("🔄 故障转移".to_string());
        }
    }

    let mut config = Mapping::new();
    config.insert("mixed-port".into(), Value::Number(7890u64.into()));
    config.insert("allow-lan".into(), Value::Bool(false));
    config.insert("mode".into(), Value::String("rule".into()));
    config.insert("log-level".into(), Value::String("info".into()));
    config.insert("unified-delay".into(), Value::Bool(true));
    config.insert("tcp-concurrent".into(), Value::Bool(true));
    config.insert("proxies".into(), Value::Sequence(out_proxies.clone()));
    config.insert("proxy-groups".into(), Value::Sequence(groups));

    if let Some(Value::Mapping(orig_map)) = opts.original_doc {
        for key in ["dns", "tun", "sniffer", "profile", "experimental"] {
            if let Some(val) = orig_map.get(Value::String(key.to_string())) {
                config.insert(Value::String(key.to_string()), val.clone());
            }
        }
    }

    let orig_rules = opts
        .original_doc
        .and_then(Value::as_mapping)
        .and_then(|m| m.get(Value::String("rules".into())))
        .and_then(Value::as_sequence);

    let rules: Vec<Value> = if opts.keep_original_rules {
        if let Some(raw_rules) = orig_rules {
            let mut known: HashSet<String> = HashSet::new();
            known.extend(group_names);
            known.extend(names);
            for builtin in ["DIRECT", "REJECT", "REJECT-DROP", "PASS", "COMPATIBLE"] {
                known.insert(builtin.to_string());
            }

            let mut out: Vec<Value> = raw_rules
                .iter()
                .map(|r| match r.as_str() {
                    Some(s) => Value::String(retarget_rule(s, &known, opts.group_name)),
                    None => r.clone(),
                })
                .collect();

            let has_match = out.iter().any(|v| {
                v.as_str()
                    .map(|s| s.trim().to_ascii_uppercase().starts_with("MATCH,"))
                    .unwrap_or(false)
            });
            if !has_match {
                out.push(Value::String(format!("MATCH,{}", opts.group_name)));
            }
            out
        } else {
            vec![Value::String(format!("MATCH,{}", opts.group_name))]
        }
    } else {
        vec![Value::String(format!("MATCH,{}", opts.group_name))]
    };

    config.insert("rules".into(), Value::Sequence(rules));

    let header = format!(
        "# 由 clash-nodepilot (Rust) 生成\n# 生成时间: {}\n# 节点数: {}\n\n",
        Local::now().format("%Y-%m-%d %H:%M:%S"),
        out_proxies.len()
    );
    let body = serde_yaml_ng::to_string(&Value::Mapping(config))?;
    Ok(format!("{}{}", header, body))
}

static PROXIES_LINE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*proxies:").expect("valid regex"));

/// Atomic write with safety checks so a failed or empty export never clobbers a good file.
pub async fn write_export(file_path: &Path, content: &str, allow_empty: bool) -> Result<PathBuf> {
    if content.trim().is_empty() {
        return Err(anyhow!("导出内容为空，已取消写入以保护已有文件"));
    }
    if !allow_empty && !PROXIES_LINE_RE.is_match(content) {
        return Err(anyhow!("导出内容缺少 proxies 段，已取消写入"));
    }

    let resolved = if file_path.is_absolute() {
        file_path.to_path_buf()
    } else {
        std::env::current_dir()?.join(file_path)
    };
    if let Some(parent) = resolved.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let stamp = Local::now().timestamp_nanos_opt().unwrap_or(0);
    let tmp = PathBuf::from(format!("{}.{}.tmp", resolved.display(), stamp));
    tokio::fs::write(&tmp, content.as_bytes()).await?;
    tokio::fs::rename(&tmp, &resolved).await?;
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
    fn test_retarget_rules_all_14_cases() {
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
            ("DOMAIN-KEYWORD,google,REJECT", "DOMAIN-KEYWORD,google,REJECT"),
            ("PROCESS-NAME,chrome.exe,DIRECT", "PROCESS-NAME,chrome.exe,DIRECT"),
            ("RULE-SET,reject,REJECT", "RULE-SET,reject,REJECT"),
        ];

        for (input, expected) in cases {
            assert_eq!(retarget_rule(input, &known, "🚀 节点选择"), expected);
        }

        let s = split_rule("AND,((DOMAIN,a.com),(NETWORK,tcp)),PROXY");
        assert_eq!(
            s,
            vec!["AND", "((DOMAIN,a.com),(NETWORK,tcp))", "PROXY"]
        );
    }

    #[tokio::test]
    async fn test_write_export_protects_existing_file() {
        let dir = std::env::temp_dir().join(format!("nodepilot-safety-{}", std::process::id()));
        let _ = tokio::fs::create_dir_all(&dir).await;
        let sentinel_path = dir.join("result.yaml");
        let sentinel = "# SENTINEL\nproxies:\n  - name: keepme\n    type: ss\n";
        tokio::fs::write(&sentinel_path, sentinel).await.unwrap();

        assert!(write_export(&sentinel_path, "", false).await.is_err());
        assert!(write_export(&sentinel_path, "mode: rule\n", false).await.is_err());
        let survived = tokio::fs::read_to_string(&sentinel_path).await.unwrap();
        assert_eq!(survived, sentinel);
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
