#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]

mod core;
mod gui;
mod platform;

use crate::core::engine::{
    apply_filters, EngineEvent, ExportFilters, SpeedTestConfig, SpeedTestEngine,
};
use crate::core::exporter::{
    build_export_config, default_export_name, write_export, ExportOptions,
};
use crate::core::finder::find_core;
use crate::core::manager::{validate_config_with_core, CoreManager};
use crate::core::stats::fmt_speed;
use crate::core::subscription::load_proxies;
use anyhow::{anyhow, Result};
use clap::{Args, Parser, Subcommand};
use std::collections::HashMap;
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(
    name = "clash-nodepilot",
    version,
    about = "Clash / Mihomo 节点测速与筛选工具（原生图形界面单文件 Rust 版）"
)]
struct Cli {
    /// 指定 mihomo / clash-meta 内核路径
    #[arg(long, env = "NODEPILOT_CORE")]
    core: Option<String>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// 无头 CLI 模式：拉取订阅 -> 测速 -> 筛选 -> mihomo -t 校验 -> 导出 YAML
    Test(TestArgs),
    /// 使用 mihomo -t 直接校验指定 YAML 配置文件
    Validate {
        /// 待校验的 YAML 文件路径
        file: PathBuf,
    },
}

#[derive(Args)]
struct TestArgs {
    /// 订阅链接 (http/https) 或本地 YAML 路径
    #[arg(short, long)]
    source: String,

    /// 导出 YAML 路径（不填则在当前目录生成 nodepilot_时间戳.yaml）
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// 拉取订阅使用的 User-Agent
    #[arg(long, default_value = "clash-verge/1.3.8")]
    ua: String,

    /// 只测试前 N 个节点 (0 = 全部，建议先限量测试避免消耗过多流量)
    #[arg(long, default_value_t = 0)]
    limit: usize,

    /// 延迟测试并发数
    #[arg(long, default_value_t = 12)]
    latency_conc: usize,

    /// 下载测速并发数
    #[arg(long, default_value_t = 8)]
    download_conc: usize,

    /// 单节点下载测速时长（秒）
    #[arg(long, default_value_t = 4)]
    duration: u64,

    /// 启用上传测速
    #[arg(long)]
    upload: bool,

    /// 启用流媒体解锁检测
    #[arg(long)]
    unlock: bool,

    /// 仅检测指定解锁服务（逗号分隔，如 chatgpt,netflix,gemini）
    #[arg(long)]
    unlock_services: Option<String>,

    /// 筛选：最大延迟 (ms, 0 = 不限)
    #[arg(long, default_value_t = 0)]
    max_latency: u64,

    /// 筛选：最小下载速度 (MB/s, 0 = 不限)
    #[arg(long, default_value_t = 0.0)]
    min_download: f64,

    /// 筛选：最大丢包率 (%, 默认 100)
    #[arg(long, default_value_t = 100.0)]
    max_loss: f64,

    /// 筛选：节点名必须匹配的正则
    #[arg(long, default_value = "")]
    include: String,

    /// 筛选：节点名排除的正则
    #[arg(long, default_value = "")]
    exclude: String,

    /// 筛选：必须解锁的服务（逗号分隔）
    #[arg(long)]
    require_unlock: Option<String>,

    /// 导出时包含不可用节点（默认仅导出可用节点）
    #[arg(long)]
    include_dead: bool,

    /// 按地区+速度重命名节点
    #[arg(long)]
    rename: bool,

    /// 主策略组名称
    #[arg(long, default_value = "🚀 节点选择")]
    group_name: String,

    /// 不生成自动选择/故障转移组
    #[arg(long)]
    no_auto_groups: bool,

    /// 不保留原配置规则
    #[arg(long)]
    no_keep_rules: bool,

    /// 跳过导出前的 mihomo -t 内核校验
    #[arg(long)]
    no_validate: bool,
}

fn main() -> Result<()> {
    platform::attach_parent_console_if_cli();
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cli = Cli::parse();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    match cli.command {
        Some(Commands::Test(args)) => rt.block_on(run_cli_test(cli.core.as_deref(), args)),
        Some(Commands::Validate { file }) => {
            rt.block_on(run_cli_validate(cli.core.as_deref(), file))
        }
        None => gui::run_gui(rt, cli.core),
    }
}

async fn run_cli_validate(explicit_core: Option<&str>, file: PathBuf) -> Result<()> {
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

async fn run_cli_test(explicit_core: Option<&str>, args: TestArgs) -> Result<()> {
    let found = find_core(explicit_core).await;
    let core_bin = found
        .path
        .ok_or_else(|| anyhow!("未找到可用的 mihomo 核心，请通过 --core 或 NODEPILOT_CORE 指定"))?;
    println!("内核: {}", core_bin);

    println!("正在读取订阅: {}", args.source);
    let loaded = load_proxies(
        &args.source,
        Some(&args.ua),
        true,
        |m| println!("  {}", m),
        |a, t| {
            if a > 1 {
                println!("  重试拉取 ({}/{})...", a, t);
            }
        },
    )
    .await?;

    let mut proxies = loaded.proxies;
    let total_avail = proxies.len();
    if args.limit > 0 && proxies.len() > args.limit {
        proxies.truncate(args.limit);
        println!(
            "按 --limit 截取前 {} 个节点（共 {} 个）",
            args.limit, total_avail
        );
    } else {
        println!("共解析到 {} 个节点", proxies.len());
    }
    for w in &loaded.warnings {
        println!("  警告: {}", w);
    }

    let mut manager = CoreManager::new(&core_bin);
    let started = manager.start(&proxies, |m| println!("  {}", m)).await?;

    let mut cfg = SpeedTestConfig::default();
    cfg.latency_concurrency = args.latency_conc.max(1);
    cfg.download_concurrency = args.download_conc.max(1);
    cfg.download_duration_ms = args.duration.max(2) * 1000;
    cfg.upload_enabled = args.upload;
    cfg.unlock_enabled = args.unlock;
    if let Some(ref list) = args.unlock_services {
        let ids: Vec<String> = list
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        if !ids.is_empty() {
            cfg.unlock_service_ids = Some(ids);
        }
    }

    let cancel = CancellationToken::new();
    let cancel_sig = cancel.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        eprintln!("\n收到 Ctrl+C，正在停止测速...");
        cancel_sig.cancel();
    });

    let engine = SpeedTestEngine::new();
    let snap = engine
        .run(proxies.clone(), started.port_map, cfg, cancel, |ev| match ev {
            EngineEvent::Phase(p) => {
                if let Some(label) = p.label {
                    println!("\n==> {} ({})", label, p.total.unwrap_or(0));
                } else if p.phase == "finished" {
                    println!(
                        "\n==> 测速完成，耗时 {:.1}s",
                        p.elapsed_ms.unwrap_or(0) as f64 / 1000.0
                    );
                }
            }
            EngineEvent::Progress(s) => {
                eprint!(
                    "\r  进度 [{}]: {}/{} (可用 {})   ",
                    s.phase, s.phase_done, s.phase_total, s.usable
                );
            }
        })
        .await;
    eprintln!();

    manager.stop().await;

    let mut sorted = snap.results.clone();
    sorted.sort_by(|a, b| {
        b.download_bps
            .unwrap_or(-1.0)
            .total_cmp(&a.download_bps.unwrap_or(-1.0))
    });

    println!(
        "\n{:<34} {:<10} {:>8} {:>8} {:>12}",
        "节点名称", "类型", "延迟", "丢包", "下载速度"
    );
    for r in &sorted {
        let lat = r
            .latency
            .map(|v| format!("{}ms", v))
            .unwrap_or_else(|| "—".to_string());
        let loss = r
            .packet_loss
            .map(|v| format!("{:.0}%", v))
            .unwrap_or_else(|| "—".to_string());
        let spd = r
            .download_bps
            .filter(|v| *v > 0.0)
            .map(fmt_speed)
            .unwrap_or_else(|| "—".to_string());
        println!(
            "{:<34} {:<10} {:>8} {:>8} {:>12}",
            r.name.chars().take(32).collect::<String>(),
            r.proxy_type,
            lat,
            loss,
            spd
        );
    }

    let filters = ExportFilters {
        max_latency_ms: args.max_latency,
        min_download_mbs: args.min_download,
        min_upload_mbs: 0.0,
        max_packet_loss: args.max_loss,
        only_working: !args.include_dead,
        name_regex: args.include,
        exclude_regex: args.exclude,
        require_unlock: args
            .require_unlock
            .map(|s| {
                s.split(',')
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default(),
    };

    let filtered = apply_filters(&sorted, &filters);
    if filtered.is_empty() {
        return Err(anyhow!("没有符合筛选条件的节点，已取消写入（保护已有文件）"));
    }

    let proxy_map: HashMap<String, _> = proxies
        .into_iter()
        .map(|p| (p.name.clone(), p))
        .collect();
    let yaml_content = build_export_config(
        &filtered,
        &ExportOptions {
            proxies: &proxy_map,
            group_name: &args.group_name,
            rename: args.rename,
            template: None,
            include_auto_groups: !args.no_auto_groups,
            original_doc: Some(&loaded.raw_doc),
            keep_original_rules: !args.no_keep_rules,
        },
    )?;

    if !args.no_validate {
        let val = validate_config_with_core(&PathBuf::from(&core_bin), &yaml_content).await?;
        if !val.ok {
            return Err(anyhow!(
                "mihomo -t 校验未通过，已取消写入:\n{}",
                val.output
            ));
        }
        println!("mihomo -t 校验通过 ✓");
    }

    let out_path = args
        .output
        .unwrap_or_else(|| PathBuf::from(default_export_name("nodepilot")));
    let saved = write_export(&out_path, &yaml_content, false).await?;
    println!("已安全导出 {} 个节点 -> {}", filtered.len(), saved.display());
    Ok(())
}
