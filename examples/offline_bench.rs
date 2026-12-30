//! Repeatable offline workload for subscription parsing, result filtering and YAML export.
//! Run with cargo run --locked --release --example offline_bench.
use anyhow::Result;
use clash_nodepilot::core::{
    engine::{CompiledFilters, ExportFilters, NodeResult},
    exporter::{build_export_config, ExportOptions},
    subscription::load_proxies,
};
use std::{collections::HashMap, fmt::Write, hint::black_box, time::Instant};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    println!("nodes   parse_ms    filter_ms   export_ms   output_bytes");
    for count in [10, 100, 1_000, 5_000] {
        let mut yaml = String::from("proxies:\n");
        for i in 0..count {
            writeln!(
                yaml,
                "  - {{name: HK-{i}, type: http, server: 127.0.0.1, port: {}}}",
                10_000 + i
            )?;
        }
        let start = Instant::now();
        let loaded = load_proxies(&yaml, None, false, |_| {}, |_, _| {}).await?;
        let parse = start.elapsed();
        let mut rows = Vec::new();
        let mut proxies = HashMap::new();
        for proxy in loaded.proxies {
            let mut row = NodeResult::pending(&proxy, proxy.port);
            row.latency = Some(50);
            row.download_bps = Some(1_048_576.);
            row.status = "done".into();
            rows.push(row);
            proxies.insert(proxy.name.clone(), proxy);
        }
        let filters = CompiledFilters::new(&ExportFilters {
            name_regex: "^HK-[0-9]+$".into(),
            ..Default::default()
        })
        .map_err(anyhow::Error::msg)?;
        let start = Instant::now();
        for _ in 0..100 {
            let matched = black_box(&rows)
                .iter()
                .filter(|r| filters.matches(r))
                .count();
            assert_eq!(matched, count);
        }
        let filter = start.elapsed() / 100;
        let options = ExportOptions {
            proxies: &proxies,
            group_name: "节点选择",
            rename: true,
            template: Some("{{.CountryCode}}"),
            include_auto_groups: true,
            original_doc: Some(&loaded.raw_doc),
            keep_original_rules: true,
            proxies_only: false,
        };
        let start = Instant::now();
        let output = build_export_config(&rows, &options)?;
        let export = start.elapsed();
        if count > 10 {
            println!(
                "{count:>5}  {:>9.3}    {:>9.3}   {:>9.3}   {:>12}",
                parse.as_secs_f64() * 1000.,
                filter.as_secs_f64() * 1000.,
                export.as_secs_f64() * 1000.,
                output.len()
            );
        }
    }
    Ok(())
}
