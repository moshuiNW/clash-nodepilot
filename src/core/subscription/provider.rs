use super::{
    fetch_subscription_text, look_like_url, parse_document, proxy_list, read_local_file,
    value_as_str,
};
use regex::{Regex, RegexBuilder};
use serde_yaml_ng::{Mapping, Value};
use std::path::Path;

/// One provider finishes independently. Only the caller assigns final node names.
pub(super) struct Batch {
    pub origin: String,
    pub entries: Vec<Mapping>,
    pub raw_count: usize,
    pub filtered: usize,
    pub warnings: Vec<String>,
}

pub(super) async fn load(
    index: usize,
    key: &Value,
    definition: &Value,
    user_agent: &str,
    base_dir: Option<&Path>,
) -> Batch {
    let name = key.as_str().filter(|n| {
        !n.is_empty() && !n.contains("://") && !n.chars().any(char::is_control) && n.len() < 128
    });
    let origin = name
        .map(|n| format!("provider:{n}"))
        .unwrap_or_else(|| format!("Provider #{}", index + 1));
    let mut batch = Batch {
        origin,
        entries: Vec::new(),
        raw_count: 0,
        filtered: 0,
        warnings: Vec::new(),
    };
    if let Err(reason) = batch.read(definition, user_agent, base_dir).await {
        batch
            .warnings
            .push(format!("{} 已跳过，{reason}", batch.origin));
    }
    batch
}

impl Batch {
    async fn read(
        &mut self,
        definition: &Value,
        ua: &str,
        base_dir: Option<&Path>,
    ) -> Result<(), String> {
        let config = definition.as_mapping().ok_or("配置格式无效")?;
        // An invalid inclusion/exclusion expression must never widen the selection.
        let include = filter(config, "filter")?;
        let exclude = filter(config, "exclude-filter")?;
        let overrides = config.get("override").and_then(Value::as_mapping);
        let doc;
        let entries = if let Some(payload) = config.get("payload") {
            payload.as_sequence().ok_or("payload 必须为数组")?
        } else {
            let text = self.fetch(config, ua, base_dir).await?;
            let (parsed, rejected) =
                parse_document(&text, "Provider").map_err(|e| e.to_string())?;
            self.raw_count += rejected;
            doc = parsed;
            proxy_list(&doc).ok_or("未找到 proxies 数组")?
        };
        self.raw_count += entries.len();
        for value in entries {
            let Some(node) = value.as_mapping() else {
                continue;
            };
            let Some(name) = value_as_str(node, "name") else {
                continue;
            };
            if include.as_ref().is_some_and(|re| !re.is_match(name))
                || exclude.as_ref().is_some_and(|re| re.is_match(name))
            {
                self.filtered += 1;
                continue;
            }
            let mut entry = node.clone();
            if let Some(opts) = overrides {
                let prefix = value_as_str(opts, "additional-prefix").unwrap_or_default();
                let suffix = value_as_str(opts, "additional-suffix").unwrap_or_default();
                if !prefix.is_empty() || !suffix.is_empty() {
                    entry.insert(
                        "name".into(),
                        Value::String(format!("{prefix}{name}{suffix}")),
                    );
                }
                for key in ["udp", "skip-cert-verify", "tfo", "mptcp", "ip-version"] {
                    if let Some(v) = opts.get(key) {
                        entry.insert(key.into(), v.clone());
                    }
                }
            }
            self.entries.push(entry);
        }
        Ok(())
    }

    async fn fetch(
        &mut self,
        config: &Mapping,
        default_ua: &str,
        base_dir: Option<&Path>,
    ) -> Result<String, String> {
        if let Some(url) = value_as_str(config, "url") {
            if !look_like_url(url) {
                return Err("订阅地址须为 HTTP 或 HTTPS".into());
            }
            let (ua, headers) = request_headers(config, default_ua);
            match fetch_subscription_text(url.trim(), &ua, &headers, 3, 20_000, |_, _| {}).await {
                Ok((body, _)) => return Ok(body),
                Err(e) if config.contains_key("path") && base_dir.is_some() => self
                    .warnings
                    .push(format!("{} 拉取失败，尝试读取本地缓存。{e}", self.origin)),
                Err(e) => return Err(e.to_string()),
            }
        }
        // Only a local root file provides a directory for resolving local providers.
        let rel = value_as_str(config, "path").ok_or("缺少 payload、url 或 path")?;
        let base = base_dir.ok_or("本地 path 仅在从文件加载订阅时生效")?;
        let path = base.join(rel);
        read_local_file(&path)
            .await
            .map(|(body, _, _)| body)
            .map_err(|e| e.to_string())
    }
}

fn filter(map: &Mapping, key: &str) -> Result<Option<Regex>, String> {
    let Some(expr) = map.get(key) else {
        return Ok(None);
    };
    let pattern = expr
        .as_str()
        .ok_or_else(|| format!("{key} 须为正则表达式字符串"))?;
    if pattern.is_empty() {
        return Ok(None);
    }
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .map(Some)
        .map_err(|_| format!("{key} 正则表达式无效"))
}

fn request_headers(config: &Mapping, default_ua: &str) -> (String, Vec<(String, String)>) {
    let mut ua = default_ua.to_owned();
    let mut headers = Vec::new();
    if let Some(map) = config.get("header").and_then(Value::as_mapping) {
        for (key, value) in map {
            let Some(name) = key.as_str() else { continue };
            let text = match value {
                Value::String(s) => s.clone(),
                Value::Sequence(items) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
                other => serde_yaml_ng::to_string(other)
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
            };
            if name.eq_ignore_ascii_case("user-agent") {
                ua = text;
            } else {
                headers.push((name.into(), text));
            }
        }
    }
    (ua, headers)
}
