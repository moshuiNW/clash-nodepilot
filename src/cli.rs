// Shared CLI subcommand definitions and execution logic used by both
// `clash-nodepilot` (GUI + CLI) and `clash-nodepilot-cli` (console-only Windows/Unix binary).
use crate::core::{
    engine::{
        CompiledFilters, EngineEvent, ExportFilters, NodeResult, SpeedTestConfig, SpeedTestEngine,
    },
    exporter::{default_export_name, write_export, ExportOptions},
    finder::find_core,
    manager::validate_config_with_core,
    measurement::{DownloadSource, SpeedUnit},
    server::start_local_sub_server,
    stats::{fastest_indices, fmt_bytes},
    unlock::list_services,
    workflow::{execute, prepare_export, RunEvent, TestRequest},
};
use crate::platform::{detect_system_proxy_warning, redact};
use anyhow::{anyhow, ensure, Context, Result};
use clap::{Args, Parser, Subcommand};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Parser)]
#[command(
    name = "clash-nodepilot",
    version,
    about = "Clash / Mihomo 节点测速、流媒体解锁与 IP 纯净度筛选工具（跨平台 Rust 版）"
)]
pub struct Cli {
    /// 指定 mihomo / clash-meta 内核路径
    #[arg(long, env = "NODEPILOT_CORE")]
    pub core: Option<String>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Subcommand)]
pub enum Commands {
    /// 无头 CLI 模式：拉取订阅 -> 测速 -> 筛选 -> mihomo -t 校验 -> 导出 YAML
    Test(Box<TestArgs>),
    /// 使用 mihomo -t 直接校验指定 YAML 配置文件
    Validate {
        /// 待校验的 YAML 文件路径
        file: PathBuf,
    },
}

#[derive(Args)]
pub struct TestArgs {
    /// 订阅链接 (http/https)、Base64/URI 节点列表或本地 YAML 路径
    #[arg(short, long)]
    pub source: String,

    /// 导出 YAML 路径（不填则在当前目录生成 nodepilot_时间戳.yaml）
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// 拉取订阅使用的 User-Agent
    #[arg(long, default_value = "clash-verge/1.3.8")]
    pub ua: String,

    /// 下载源，multi 取三个来源中有效速度的中位数
    #[arg(long, value_enum, default_value = "auto")]
    pub download_source: DownloadSource,

    /// 每源下载预热毫秒数，计入预算（0 至 5000）
    #[arg(long,default_value_t=500,value_parser=clap::value_parser!(u64).range(0..=5000))]
    pub warmup_ms: u64,

    /// 额外显示 Mihomo 原生延迟，筛选仍使用 HTTP 探测结果
    #[arg(long)]
    pub compare_native: bool,

    /// 文本表格的速度单位，JSON 始终为字节每秒
    #[arg(long, value_enum, default_value = "mib")]
    pub unit: SpeedUnit,

    /// 导出时每个已知出口 IP 只保留最快的候选节点，需启用 --ip-quality
    #[arg(long)]
    pub fastest_per_ip: bool,

    /// 启动前按完整连接配置去重，忽略显示名
    #[arg(long)]
    pub dedup: bool,

    /// 只测试前 N 个节点 (0 = 全部，建议先限量测试避免消耗过多流量)
    #[arg(long, default_value_t = 0)]
    pub limit: usize,

    /// 延迟测试并发数
    #[arg(long, default_value_t = 12)]
    pub latency_conc: usize,

    /// 下载测速节点并发数（默认 1，避免多节点互相抢占本地带宽）
    #[arg(long, default_value_t = 1)]
    pub download_conc: usize,

    /// 单节点并行 HTTP 下载连接数（1-6，默认 2，用于跑满高延迟长肥管道）
    #[arg(long, default_value_t = 2)]
    pub download_streams: usize,

    /// 单节点下载测速时长（秒，最少 2 秒）
    #[arg(long, default_value_t = 4)]
    pub duration: u64,

    /// 单节点最大下载流量上限（MiB，0 = 不限，默认 50）
    #[arg(long, default_value_t = 50)]
    pub max_download_mb: u64,

    /// 下载与上传共用的测速正文预算（MiB，0 = 不限，不含探测及协议开销）
    #[arg(long, default_value_t = 0)]
    pub traffic_cap_mb: u64,

    /// 达标早停：找到 N 个达标节点后不再启动新下载（0 = 关闭）
    #[arg(long, default_value_t = 0)]
    pub early_stop: usize,

    /// 达标早停的最低速度阈值（MiB/s，默认 5.0）
    #[arg(long, default_value_t = 5.0)]
    pub early_stop_speed: f64,

    /// 禁用 CIDR /24 网段打散排序
    #[arg(long)]
    pub no_shuffle: bool,

    /// 启用上传测速
    #[arg(long)]
    pub upload: bool,

    /// 启用流媒体与 AI 解锁检测
    #[arg(long)]
    pub unlock: bool,

    /// 仅检测指定解锁服务（逗号分隔，如 chatgpt,claude,netflix,gemini）
    #[arg(long)]
    pub unlock_services: Option<String>,

    /// 查询出口 IP 与风险信息（ipapi.is，查询失败时可回退至 ipify）
    #[arg(long)]
    pub ip_quality: bool,

    /// 启用内核 IPv6 支持
    #[arg(long)]
    pub ipv6: bool,

    /// 跳过测速通道的 TLS 证书校验（不推荐，仅用于自签/调试环境）
    #[arg(long)]
    pub insecure_tls: bool,

    /// 筛选：最大延迟 (ms, 0 = 不限)
    #[arg(long, default_value_t = 0)]
    pub max_latency: u64,

    /// 筛选：最小下载速度 (MiB/s, 0 = 不限)
    #[arg(long, default_value_t = 0.0)]
    pub min_download: f64,

    /// 筛选：最大 HTTP 探测失败率 (%, 默认 100)
    #[arg(long, default_value_t = 100.0)]
    pub max_loss: f64,

    /// 筛选：节点名必须匹配的正则
    #[arg(long, default_value = "")]
    pub include: String,

    /// 筛选：节点名排除的正则
    #[arg(long, default_value = "")]
    pub exclude: String,

    /// 筛选：必须完整解锁的服务（逗号分隔）
    #[arg(long)]
    pub require_unlock: Option<String>,

    /// 筛选：排除机房/代理/VPN 和未取得检测数据的出口（需配合 --ip-quality）
    #[arg(long)]
    pub exclude_datacenter: bool,

    /// 导出时也允许失败和跳过的节点（默认仅下载成功）
    #[arg(long)]
    pub include_dead: bool,

    /// 额外允许因早停、预算或延迟阈值跳过下载的节点
    #[arg(long, conflicts_with = "include_dead")]
    pub include_skipped: bool,

    /// 将完整测速结果以 JSON 写入 stdout，进度和日志写入 stderr
    #[arg(long)]
    pub json: bool,

    /// 按地区+速度重命名节点
    #[arg(long)]
    pub rename: bool,

    /// 自定义重命名模板（如 "{{.Flag}} {{.CountryCode}} {{.Index}} | {{.Speed}} | {{.Unlock}}"）
    #[arg(long)]
    pub rename_template: Option<String>,

    /// 主策略组名称
    #[arg(long, default_value = "🚀 节点选择")]
    pub group_name: String,

    /// 不生成自动选择/故障转移组
    #[arg(long)]
    pub no_auto_groups: bool,

    /// 不保留原配置规则
    #[arg(long)]
    pub no_keep_rules: bool,

    /// 仅导出 proxies 段（适合作为 Clash/Mihomo 的 proxy-providers 节点集）
    #[arg(long)]
    pub proxies_only: bool,

    /// 跳过导出前的 mihomo -t 内核校验
    #[arg(long)]
    pub no_validate: bool,

    /// 导出后启动临时本机 HTTP 订阅服务（仅监听 127.0.0.1），按 Ctrl+C 退出
    #[arg(long)]
    pub serve: bool,
}

pub async fn run_cli_validate(explicit_core: Option<&str>, file: PathBuf) -> Result<()> {
    let found = find_core(explicit_core).await;
    let bin = found
        .path
        .ok_or_else(|| anyhow!("未找到可用的 mihomo 核心，请通过 --core 指定路径"))?;
    let content = tokio::fs::read_to_string(&file).await?;
    let res = validate_config_with_core(&PathBuf::from(&bin), &content).await?;
    if res.ok {
        println!("PASS: 配置通过 mihomo -t 校验 ({})", file.display());
        Ok(())
    } else {
        eprintln!("FAIL: mihomo -t 校验失败:\n{}", res.output);
        std::process::exit(1);
    }
}

fn service_ids(list: Option<&str>) -> Result<Option<Vec<String>>> {
    let Some(s) = list else { return Ok(None) };
    let mut ids = Vec::new();
    let services = list_services();
    for raw in s.split(',') {
        let id = raw.trim().to_ascii_lowercase();
        ensure!(
            !id.is_empty() && services.iter().any(|entry| entry.id == id),
            "无效的服务 ID「{}」，可选值为 {}",
            id,
            services
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Ok(Some(ids))
}

fn mib(value: u64) -> Result<u64> {
    value.checked_mul(1 << 20).context("流量设置超出范围")
}

impl TestArgs {
    fn settings(&self) -> Result<(SpeedTestConfig, CompiledFilters)> {
        ensure!(
            !self.fastest_per_ip || self.ip_quality,
            "--fastest-per-ip 需同时启用 --ip-quality"
        );
        ensure!(
            !self.exclude_datacenter || self.ip_quality,
            "--exclude-datacenter 需同时启用 --ip-quality"
        );
        ensure!(
            self.unlock || (self.require_unlock.is_none() && self.unlock_services.is_none()),
            "使用 --require-unlock 或 --unlock-services 时需同时启用 --unlock"
        );
        ensure!(
            self.early_stop_speed.is_finite() && self.early_stop_speed >= 0.,
            "--early-stop-speed 必须为非负有限数"
        );
        ensure!(
            (1..=64).contains(&self.latency_conc),
            "--latency-conc 应在 1 至 64 之间"
        );
        ensure!(
            (1..=16).contains(&self.download_conc),
            "--download-conc 应在 1 至 16 之间"
        );
        ensure!(
            (1..=6).contains(&self.download_streams),
            "--download-streams 应在 1 至 6 之间"
        );
        ensure!(
            self.proxies_only || !self.group_name.trim().is_empty(),
            "主策略组名称不能为空"
        );
        let services = service_ids(self.unlock_services.as_deref())?;
        let required = service_ids(self.require_unlock.as_deref())?.unwrap_or_default();
        for id in &required {
            ensure!(
                services.as_ref().is_none_or(|ids| ids.contains(id)),
                "--unlock-services 未包含必需服务 {id}"
            );
            ensure!(!matches!(id.as_str(),"claude"|"gemini"|"openai-api"|"primevideo"|"disney"|"spotify"),
              "{id} 仅能确认接口或页面可达，不能用于 --require-unlock。请用 --unlock-services 查看探测结果");
        }
        let filters = CompiledFilters::new(&ExportFilters {
            max_latency_ms: self.max_latency,
            min_download_mbs: self.min_download,
            max_packet_loss: self.max_loss,
            only_working: !self.include_dead && !self.include_skipped,
            name_regex: self.include.clone(),
            exclude_regex: self.exclude.clone(),
            require_unlock: required,
            exclude_datacenter: self.exclude_datacenter,
            ..Default::default()
        })
        .map_err(anyhow::Error::msg)?;
        let mut config = SpeedTestConfig {
            compare_native: self.compare_native,
            download_warmup_ms: self.warmup_ms,
            latency_concurrency: self.latency_conc,
            download_concurrency: self.download_conc,
            download_streams: self.download_streams,
            download_duration_ms: self
                .duration
                .max(2)
                .checked_mul(1000)
                .context("测速时长超出范围")?,
            download_max_bytes: mib(self.max_download_mb)?,
            total_traffic_cap_bytes: mib(self.traffic_cap_mb)?,
            early_stop_count: self.early_stop,
            early_stop_min_mbs: self.early_stop_speed,
            shuffle_by_subnet: !self.no_shuffle,
            upload_enabled: self.upload,
            unlock_enabled: self.unlock,
            unlock_service_ids: services,
            ip_quality_enabled: self.ip_quality,
            verify_tls: !self.insecure_tls,
            ..Default::default()
        };
        self.download_source.apply(&mut config);
        Ok((config, filters))
    }
}

fn column(s: &str, width: usize) -> String {
    let mut text = String::new();
    let mut used = 0;
    for ch in s.chars().filter(|c| !c.is_control()) {
        let n = ch.width().unwrap_or(0);
        if used + n > width {
            break;
        }
        text.push(ch);
        used += n;
    }
    text.push_str(&" ".repeat(width.saturating_sub(text.width())));
    text
}

fn print_results(rows: &[NodeResult], unit: SpeedUnit) {
    println!(
        "{}  {}  {}  {}  {}  {}  状态 / 出口 / 服务",
        column("节点名称", 30),
        column("协议", 10),
        column("延迟", 8),
        column("失败率", 8),
        column("下载", 14),
        column("上传", 14)
    );
    for r in rows {
        let speed = |x: Option<f64>| {
            x.filter(|v| *v > 0.0)
                .map(|v| unit.speed(v))
                .unwrap_or_else(|| "—".into())
        };
        let mut notes = vec![match r.status.as_str() {
            "done" => "下载成功",
            "skipped" => "仅延迟",
            "aborted" => "已取消",
            _ => "失败",
        }
        .to_owned()];
        if let Some(ms) = r.native_latency {
            notes.push(format!("内核 {ms}ms"));
        }
        if let Some(msg) = &r.native_error {
            notes.push(format!("内核延迟未取得 · {msg}"));
        }
        if r.peak_bps.is_some() {
            notes.push(format!(
                "峰值 {} / 稳定 {}",
                speed(r.peak_bps),
                speed(r.stable_bps)
            ));
        }
        if let Some(error) = &r.error {
            notes.push(redact(error));
        }
        if let Some(ip) = &r.ip_info {
            notes.push(format!("{} · {}", ip.ip, ip.label));
        } else if let Some(reason) = &r.ip_error {
            notes.push(format!("出口 IP 未取得 · {reason}"));
        }
        if let Some(list) = &r.unlock {
            notes.extend(list.iter().map(|u| format!("{}={}", u.id, u.status)));
        }
        println!(
            "{}  {}  {}  {}  {}  {}  {}",
            column(&r.name, 30),
            column(&r.proxy_type, 10),
            column(
                &r.latency.map_or_else(|| "—".into(), |x| format!("{x}ms")),
                8
            ),
            column(
                &r.packet_loss
                    .map_or_else(|| "—".into(), |x| format!("{x:.0}%")),
                8
            ),
            column(&speed(r.download_bps), 14),
            column(&speed(r.upload_bps), 14),
            notes.join(" · ")
        );
    }
}

fn report_event(ev: EngineEvent) {
    match ev {
        EngineEvent::Phase(p) => {
            if let Some(label) = p.label {
                eprintln!("\n{label} · {} 个节点", p.total.unwrap_or_default());
            } else if p.phase == "finished" {
                eprintln!(
                    "\n测速完成，耗时 {:.1}s",
                    p.elapsed_ms.unwrap_or_default() as f64 / 1000.
                );
            }
        }
        EngineEvent::Progress(s) => eprint!(
            "\r  [{}] {}/{} · 下载成功 {} · 测速正文 {}     ",
            s.phase,
            s.phase_done,
            s.phase_total,
            s.usable,
            fmt_bytes(s.total_bytes_used)
        ),
    }
}

pub async fn run_cli_test(explicit_core: Option<&str>, args: TestArgs) -> Result<()> {
    let (config, filters) = args.settings()?;
    let cancel = CancellationToken::new();
    let signal = cancel.clone();
    let watcher = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal.cancel();
            eprintln!("\n已收到停止请求");
        }
    });
    let result = run_requested_test(explicit_core, args, config, filters, cancel).await;
    watcher.abort();
    result
}

async fn run_requested_test(
    explicit_core: Option<&str>,
    args: TestArgs,
    config: SpeedTestConfig,
    filters: CompiledFilters,
    cancel: CancellationToken,
) -> Result<()> {
    if let Some(warn) = detect_system_proxy_warning() {
        eprintln!("提示：{warn}");
    }
    let core = tokio::select! {
        _=cancel.cancelled()=>return Err(anyhow!("已取消")),
        found=find_core(explicit_core)=>PathBuf::from(found.path.context("未找到可用的 mihomo 内核，请通过 --core 或 NODEPILOT_CORE 指定")?),
    };
    eprintln!("内核：{}", core.display());
    let request = TestRequest {
        core: core.clone(),
        source: args.source,
        ua: args.ua,
        dedup: args.dedup,
        limit: args.limit,
        ipv6: args.ipv6,
        config,
    };
    let loaded = Arc::new(Mutex::new(None));
    let source = loaded.clone();
    let mut snap = execute(
        request,
        cancel.clone(),
        move |ev| match ev {
            RunEvent::Log(m) => eprintln!("  {m}"),
            RunEvent::Starting(n) => eprintln!("启动内核 · {n} 个节点"),
            RunEvent::Loaded {
                doc,
                proxies,
                counts,
                ..
            } => {
                eprintln!(
                    "解析 {} · 重复 {} · 限量跳过 {} · 未就绪 {}",
                    counts.parsed, counts.duplicates, counts.limited, counts.unavailable
                );
                *source.lock().unwrap() = Some((doc, proxies, counts));
            }
            RunEvent::Engine(e) => report_event(e),
        },
        SpeedTestEngine::new().summary_only(),
    )
    .await?;
    eprintln!();
    ensure!(
        snap.phase != "aborted" && !cancel.is_cancelled(),
        "已取消测速，未写入文件"
    );
    if snap.early_stopped {
        eprintln!("达到早停目标，后续下载已跳过");
    }
    if snap.traffic_capped {
        eprintln!("已达到测速正文预算 {}", fmt_bytes(snap.total_bytes_used));
    }
    snap.results.sort_by(|a, b| {
        b.download_bps
            .unwrap_or(-1.)
            .total_cmp(&a.download_bps.unwrap_or(-1.))
    });
    let (doc, proxies, imports) = loaded.lock().unwrap().take().context("未加载原始订阅")?;
    if args.json {
        #[derive(serde::Serialize)]
        struct Report<'a> {
            #[serde(flatten)]
            snapshot: &'a crate::core::engine::TestSnapshot,
            imports: crate::core::workflow::ImportCounts,
        }
        println!(
            "{}",
            serde_json::to_string(&Report {
                snapshot: &snap,
                imports
            })?
        );
    } else {
        print_results(&snap.results, args.unit);
    }
    let mut filtered: Vec<_> = snap
        .results
        .into_iter()
        .filter(|r| {
            filters.matches(r)
                && (args.include_dead
                    || r.is_usable()
                    || (args.include_skipped && r.status == "skipped" && r.latency.is_some()))
        })
        .collect();
    if args.fastest_per_ip {
        let keep = fastest_indices(&filtered, &(0..filtered.len()).collect::<Vec<_>>());
        eprintln!("同出口 IP 移除 {} 个候选节点", filtered.len() - keep.len());
        let mut retained = keep.into_iter().peekable();
        filtered = filtered
            .into_iter()
            .enumerate()
            .filter_map(|(i, r)| retained.next_if_eq(&i).map(|_| r))
            .collect();
    }
    let options = ExportOptions {
        proxies: &proxies,
        group_name: args.group_name.trim(),
        rename: args.rename || args.rename_template.is_some(),
        template: args.rename_template.as_deref(),
        include_auto_groups: !args.no_auto_groups,
        original_doc: Some(&doc),
        keep_original_rules: !args.no_keep_rules,
        proxies_only: args.proxies_only,
    };
    // Drop a pending validation or temporary write before publishing anything on cancellation.
    let out_path = args
        .output
        .unwrap_or_else(|| PathBuf::from(default_export_name("nodepilot")));
    let (saved, yaml) = tokio::select! {
        biased;
        _=cancel.cancelled()=>return Err(anyhow!("已取消导出")),
        result=async{
            let yaml=prepare_export(&filtered,&options,(!args.no_validate).then_some(core.as_path())).await?;
            ensure!(!cancel.is_cancelled(),"已取消导出");
            let saved=write_export(&out_path,&yaml,false).await?;
            Ok::<_,anyhow::Error>((saved,yaml))
        }=>result?,
    };
    eprintln!(
        "已导出 {} 个节点 → {}（{}，测速正文 {}）",
        filtered.len(),
        saved.display(),
        if args.no_validate {
            "仅结构检查"
        } else {
            "内核校验通过"
        },
        fmt_bytes(snap.total_bytes_used)
    );
    if args.serve && !cancel.is_cancelled() {
        let srv = start_local_sub_server(yaml).await?;
        eprintln!("临时本机订阅 {}  ·  按 Ctrl+C 停止", srv.url);
        cancel.cancelled().await;
        srv.stop();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn options(extra: &[&str]) -> TestArgs {
        let args = Cli::parse_from(
            ["nodepilot", "test", "-s", "example.yaml"]
                .into_iter()
                .chain(extra.iter().copied()),
        );
        let Some(Commands::Test(opts)) = args.command else {
            panic!()
        };
        *opts
    }
    #[test]
    fn invalid_options_fail_before_network_or_export() {
        for args in [
            &["--include", "["][..],
            &["--min-download", "NaN"],
            &["--max-loss", "110"],
            &["--require-unlock", "netflix"],
            &["--unlock", "--require-unlock", "spotify"],
            &["--exclude-datacenter"],
            &["--fastest-per-ip"],
            &["--unlock", "--unlock-services", "invalid"],
            &[
                "--unlock",
                "--unlock-services",
                "netflix",
                "--require-unlock",
                "youtube",
            ],
            &["--traffic-cap-mb", "18446744073709551615"],
        ] {
            assert!(options(args).settings().is_err(), "{args:?}");
        }
        assert!(options(&["--unlock", "--require-unlock", "Netflix"])
            .settings()
            .is_ok());
    }
    #[test]
    fn unicode_table_is_aligned() {
        assert_eq!(column("香港 01", 5), "香港 ");
        assert_eq!(column("🇯🇵 Tokyo", 20).width(), 20);
    }
}
