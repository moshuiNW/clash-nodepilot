//! Shared task lifecycle for the native app and the command-line frontend.
use super::{
    engine::{EngineEvent, NodeResult, SpeedTestConfig, SpeedTestEngine, TestSnapshot},
    exporter::{build_export_config, check_export_document, ExportOptions},
    manager::{validate_config_with_core, CoreManager, CoreStartOptions, NativeProbe},
    subscription::{dedup_proxies_by_endpoint, load_proxies, source_label, ProxyEntry},
    unlock::{list_services, read_probe_config, with_probe_config},
};
use crate::platform::redact;
use anyhow::{anyhow, ensure, Result};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};
use tokio_util::sync::CancellationToken;

pub struct TestRequest {
    pub core: PathBuf,
    pub source: String,
    pub ua: String,
    pub dedup: bool,
    pub limit: usize,
    pub ipv6: bool,
    pub config: SpeedTestConfig,
}
#[derive(Clone, Copy, Default, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCounts {
    pub original: usize,
    pub provider_filtered: usize,
    pub parsed: usize,
    pub duplicates: usize,
    pub limited: usize,
    pub unavailable: usize,
}

pub enum RunEvent {
    Log(String),
    Starting(usize),
    Loaded {
        doc: serde_yaml_ng::Value,
        proxies: HashMap<String, ProxyEntry>,
        ready: usize,
        counts: ImportCounts,
    },
    Engine(EngineEvent),
}

pub fn validate_request(req: &TestRequest) -> Result<()> {
    ensure!(
        !req.source.trim().is_empty(),
        "请输入订阅内容、链接或本地路径"
    );
    ensure!(!req.core.as_os_str().is_empty(), "请先指定 mihomo 内核");
    let c = &req.config;
    ensure!(
        (1..=6).contains(&c.download_streams),
        "每节点连接数应在 1 至 6 之间"
    );
    ensure!(
        c.latency_concurrency > 0 && c.download_concurrency > 0,
        "并发数必须大于 0"
    );
    ensure!(
        c.early_stop_min_mbs.is_finite() && c.early_stop_min_mbs >= 0.,
        "早停最低速度必须为非负数"
    );
    if let Some(ids) = &c.unlock_service_ids {
        ensure!(c.unlock_enabled, "选择服务前请先启用解锁检测");
        ensure!(!ids.is_empty(), "请至少选择一个解锁检测服务");
        let services = list_services();
        for id in ids {
            ensure!(
                services.iter().any(|s| s.id == *id),
                "没有此解锁服务 ID：{id}"
            );
        }
    }
    Ok(())
}

pub async fn run_test(
    req: TestRequest,
    cancel: CancellationToken,
    emit: impl Fn(RunEvent) + Send + Sync + 'static,
) -> Result<TestSnapshot> {
    execute(req, cancel, emit, SpeedTestEngine::new()).await
}

pub(crate) async fn execute(
    req: TestRequest,
    cancel: CancellationToken,
    emit: impl Fn(RunEvent) + Send + Sync + 'static,
    engine: SpeedTestEngine,
) -> Result<TestSnapshot> {
    validate_request(&req)?;
    let log = |message: String| emit(RunEvent::Log(redact(&message)));
    let source = req.source.trim();
    log(format!("读取{}", source_label(source)));
    let loaded = tokio::select! {
        biased;
        _=cancel.cancelled()=>return Err(anyhow!("已取消测速")),
        res=load_proxies(source,Some(&req.ua),true,log,|a,t|{
            if a>1 { log(format!("重试拉取订阅（{a}/{t}）")); }
        })=>res.map_err(|e|anyhow!("{}",redact(&e.to_string())))?,
    };
    let mut proxies = loaded.proxies;
    let mut counts = ImportCounts {
        original: loaded.raw_count,
        provider_filtered: loaded.provider_filtered,
        parsed: proxies.len(),
        ..Default::default()
    };
    log(format!(
        "原始条目 {} · Provider 过滤 {} · 无效或不可测 {} · 解析到 {} 个节点",
        counts.original,
        counts.provider_filtered,
        counts
            .original
            .saturating_sub(counts.provider_filtered + counts.parsed),
        counts.parsed
    ));
    for warning in loaded.warnings {
        log(format!("警告：{warning}"));
    }
    if req.dedup {
        let (unique, removed) = dedup_proxies_by_endpoint(proxies);
        proxies = unique;
        counts.duplicates = removed;
        if removed > 0 {
            log(format!("去重移除 {removed} 个节点"));
        }
    }
    if req.limit > 0 && proxies.len() > req.limit {
        counts.limited = proxies.len() - req.limit;
        proxies.truncate(req.limit);
        log(format!("按限额仅测前 {} 个节点", req.limit));
    }
    emit(RunEvent::Starting(proxies.len()));
    run_loaded(
        RunInput {
            core: req.core,
            ipv6: req.ipv6,
            config: req.config,
            proxies,
            original: Some((loaded.raw_doc, counts)),
        },
        cancel,
        emit,
        engine,
    )
    .await
}

struct RunInput {
    core: PathBuf,
    ipv6: bool,
    config: SpeedTestConfig,
    proxies: Vec<ProxyEntry>,
    original: Option<(serde_yaml_ng::Value, ImportCounts)>,
}

/// Reuse the in-memory proxy rather than refetching or re-parsing the subscription.
pub async fn retest_node(
    core: PathBuf,
    ipv6: bool,
    mut config: SpeedTestConfig,
    proxy: ProxyEntry,
    cancel: CancellationToken,
    emit: impl Fn(RunEvent) + Send + Sync + 'static,
) -> Result<TestSnapshot> {
    config.early_stop_count = 0;
    run_loaded(
        RunInput {
            core,
            ipv6,
            config,
            proxies: vec![proxy],
            original: None,
        },
        cancel,
        emit,
        SpeedTestEngine::new(),
    )
    .await
}

async fn run_loaded(
    input: RunInput,
    cancel: CancellationToken,
    emit: impl Fn(RunEvent) + Send + Sync + 'static,
    engine: SpeedTestEngine,
) -> Result<TestSnapshot> {
    let RunInput {
        core,
        ipv6,
        config,
        mut proxies,
        original,
    } = input;
    let log = |message: String| emit(RunEvent::Log(redact(&message)));
    let probe_cfg = if config.unlock_enabled || config.ip_quality_enabled {
        Some(read_probe_config().await?)
    } else {
        None
    };
    let mut manager = CoreManager::new(core);
    let options = CoreStartOptions { ipv6 };
    let start = tokio::select! {
        biased;
        _=cancel.cancelled()=>Err(anyhow!("已取消测速")),
        r=manager.start_with_options(&proxies,&options,log)=>r,
    };
    let started = match start {
        Ok(core) => core,
        Err(error) => {
            manager.stop().await;
            return Err(anyhow!("{}", redact(&error.to_string())));
        }
    };
    let ready = started.port_map.len();
    let engine = if config.compare_native {
        match NativeProbe::new(&started) {
            Ok(api) => engine.with_native(api),
            Err(_) => {
                log("警告：无法初始化内核延迟对照，将继续 HTTP 测试".into());
                engine
            }
        }
    } else {
        engine
    };
    if let Some((doc, mut counts)) = original {
        counts.unavailable = proxies.len().saturating_sub(ready);
        if counts.unavailable > 0 {
            log(format!(
                "警告：{} 个节点的内核端口未就绪",
                counts.unavailable
            ));
        }
        // The engine only needs identity, endpoint and origin after the kernel starts.
        let mut originals = HashMap::with_capacity(proxies.len());
        for p in &mut proxies {
            let raw = std::mem::take(&mut p.raw);
            originals.insert(p.name.clone(), ProxyEntry { raw, ..p.clone() });
        }
        emit(RunEvent::Loaded {
            doc,
            counts,
            proxies: originals,
            ready,
        });
    }
    let run = engine.run(proxies, started.port_map, config, cancel, move |ev| {
        emit(RunEvent::Engine(ev))
    });
    let snapshot = if let Some(cfg) = probe_cfg {
        with_probe_config(cfg, run).await
    } else {
        run.await
    };
    manager.stop().await;
    Ok(snapshot)
}

/// Use the same generated document and validation gate for local serving and saving.
pub async fn prepare_export(
    results: &[NodeResult],
    opts: &ExportOptions<'_>,
    validate_with: Option<&Path>,
) -> Result<String> {
    ensure!(!results.is_empty(), "没有符合条件的节点，已取消导出");
    let yaml = build_export_config(results, opts)?;
    // The subscription server publishes this string directly, without a file write.
    check_export_document(&yaml, false)?;
    if let Some(bin) = validate_with {
        let val = validate_config_with_core(bin, &yaml).await?;
        ensure!(val.ok, "mihomo -t 校验未通过，已取消导出\n{}", val.output);
    }
    Ok(yaml)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> TestRequest {
        TestRequest {
            core: "unused".into(),
            source: "missing.yaml".into(),
            ua: String::new(),
            dedup: false,
            limit: 0,
            ipv6: false,
            config: SpeedTestConfig::default(),
        }
    }

    #[tokio::test]
    async fn cancellation_precedes_reading_input_or_starting_core() {
        let stop = CancellationToken::new();
        stop.cancel();
        let err = run_test(request(), stop, |event| {
            assert!(matches!(event, RunEvent::Log(_)));
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("取消"));
    }

    #[test]
    fn explicit_empty_or_unknown_service_selection_is_never_all() {
        let mut r = request();
        r.config.unlock_enabled = true;
        for ids in [vec![], vec!["missing".to_owned()]] {
            r.config.unlock_service_ids = Some(ids);
            assert!(validate_request(&r).is_err());
        }
        r.config.unlock_service_ids = None;
        assert!(validate_request(&r).is_ok());
    }

    #[tokio::test]
    async fn reject_invalid_provider_before_serving_even_without_core_validation() {
        let proxy = ProxyEntry {
            name: "demo".into(),
            proxy_type: "http".into(),
            server: "127.0.0.1".into(),
            port: 80,
            origin: "test".into(),
            raw: Default::default(),
        };
        let row = NodeResult::pending(&proxy, proxy.port);
        let proxies = HashMap::from([(proxy.name.clone(), proxy)]);
        let opts = ExportOptions {
            proxies: &proxies,
            group_name: "demo",
            rename: false,
            template: None,
            include_auto_groups: false,
            original_doc: None,
            keep_original_rules: false,
            proxies_only: true,
        };
        assert!(prepare_export(&[row], &opts, None).await.is_err());
    }
}
