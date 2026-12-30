//! Debug-only fixture for local layout checks. No network tests are launched.
use super::*;
use crate::core::unlock::UnlockResult;
impl NodePilotApp {
    pub(super) fn demo(&mut self) {
        let Ok(mode) = std::env::var("NODEPILOT_DEMO") else {
            return;
        };
        if mode == "2" {
            self.pane = Some(Pane::Settings);
            return;
        }
        if !matches!(
            mode.as_str(),
            "1" | "3" | "4" | "5" | "6" | "7" | "10" | "11"
        ) {
            return;
        }
        self.prefs.apply_preset(TestPreset::Precise);
        self.prefs.ip_quality_enabled = true;
        self.prefs.download_source = DownloadSource::Multi;
        self.prefs.compare_native = true;
        self.prefs.fastest_per_ip = mode == "11";
        self.view.recompile(&self.prefs);
        self.prefs.upload_enabled = true;
        self.prefs.unlock_enabled = true;
        self.prefs.traffic_cap_mb = 500;
        self.prefs.early_stop_count = 6;
        self.prefs.services = ["netflix", "chatgpt", "youtube"]
            .into_iter()
            .map(String::from)
            .collect();
        let request = self.prefs.request(&CoreInfo {
            path: "fixture".into(),
            version: "test".into(),
        });
        let mut source = SourceData::default();
        let mut rows = Vec::new();
        for (i, (name, ms, down)) in [
            ("香港", 31, 19.8),
            ("东京", 57, 15.6),
            ("新加坡", 68, 12.5),
            ("香港", 39, 11.4),
            ("大阪", 71, 9.1),
            ("洛杉矶", 157, 6.0),
            ("东京", 73, 0.0),
            ("香港", 82, 0.0),
            ("首尔", 89, 0.0),
            ("法兰克福", 0, 0.),
        ]
        .into_iter()
        .enumerate()
        {
            let name = format!("{} {:02}", name, i + 1);
            let mut entry = ProxyEntry {
                name: name.clone(),
                server: "127.0.0.1".into(),
                proxy_type: "http".into(),
                port: 41001 + i as u16,
                origin: "演示数据".into(),
                raw: Default::default(),
            };
            for (key, value) in [
                ("type", "http"),
                ("name", name.as_str()),
                ("server", "127.0.0.1"),
            ] {
                entry.raw.insert(key.into(), value.into());
            }
            entry.raw.insert("port".into(), entry.port.into());
            let mut r = NodeResult::pending(&entry, entry.port);
            source.proxies.insert(name, entry);
            if ms > 0 {
                r.latency = Some(ms + 12);
                r.native_latency = Some(ms);
                r.jitter = Some(3);
                r.packet_loss = Some(0.);
            }
            if down > 0. {
                r.download_bps = Some(down * 1048576.);
                r.download_bytes = 32 << 20;
                let rate = down * 1048576.;
                r.curve_bps = [
                    0.37, 0.48, 0.86, 1.05, 0.96, 1.18, 1.09, 0.87, 0.94, 1.03, 1.19, 1.13, 0.86,
                    1.10, 1.08, 1.01, 1.07, 1.04,
                ]
                .iter()
                .enumerate()
                .map(|(j, v)| (v + 0.11 * ((i * 9 + j * 3) as f64).sin()) * rate)
                .collect();
                r.peak_bps = r.curve_bps.iter().copied().reduce(f64::max);
                r.stable_bps = crate::core::stats::median(&r.curve_bps);
                for (k, factor) in [1., 1.11, 0.89].iter().enumerate() {
                    r.source_samples.push(crate::core::engine::SourceSample {
                        url: crate::core::engine::DEFAULT_DOWNLOAD_URLS[k].into(),
                        bps: Some(rate * factor),
                        bytes: if k == 0 { 12 << 20 } else { 10 << 20 },
                        warmup_bytes: 2 << 20,
                        transfer_ms: 1000. * if k == 0 { 10. } else { 8. } / (down * factor),
                        error: None,
                    });
                }
                r.upload_bps = Some(down * 0.3 * 1048576.);
                r.upload_bytes = 10 << 20;
                r.status = "done".into();
                if i == 3 {
                    r.ip_error = Some("主查询 HTTP 429，备用查询请求超时".into());
                } else {
                    r.ip_info = Some(
                        serde_json::from_value(serde_json::json!({
                            "ip":format!("192.0.2.{}",if i==5 {1} else {i+1}),
                            "label":"风险未知",
                            "fallbackReason": if i==1 {Some("HTTP 429")} else {None}
                        }))
                        .unwrap(),
                    );
                }
                r.unlock = Some(
                    list_services()
                        .into_iter()
                        .filter(|s| matches!(s.id.as_str(), "netflix" | "chatgpt" | "youtube"))
                        .enumerate()
                        .map(|(j, svc)| UnlockResult {
                            id: svc.id,
                            name: svc.name,
                            status: if j < i % 4 {
                                "blocked".into()
                            } else {
                                "unlocked".into()
                            },
                            region: None,
                            detail: "本地模拟结果".into(),
                        })
                        .collect(),
                );
            } else if ms > 0 {
                r.status = "skipped".into();
                r.error = Some("已达早停目标，跳过下载".into());
            } else {
                r.status = "error".into();
                r.error = Some("延迟探测超时".into());
            }
            rows.push(r);
        }
        if mode == "6" {
            for row in &mut rows[4..6] {
                row.ip_info = None;
            }
        }
        if mode == "10" {
            for r in &mut rows {
                r.ip_info = None;
                r.ip_error = None;
                r.upload_bps = None;
                r.upload_bytes = 0;
                r.unlock = None;
            }
            let r = &mut rows[2];
            r.status = "download".into();
            r.download_bps = None;
            r.ip_info = None;
            if let Some(item) = r.source_samples.last_mut() {
                item.bps = None;
            }
            for other in &mut rows[3..9] {
                other.download_bytes = 0;
                other.source_samples.clear();
                other.peak_bps = None;
                other.stable_bps = None;
                other.error = None;
                other.status = "pending".into();
                other.ip_info = None;
                other.download_bps = None;
                other.curve_bps.clear();
            }
        }
        self.setup = false;
        self.session = Session {
            parameters: Some(Parameters::capture(self.prefs.preset, &request)),
            imports: ImportCounts {
                original: 12,
                parsed: 12,
                duplicates: 2,
                ..Default::default()
            },
            ip_enabled: true,
            stats: Stats::new(&rows),
            rows,
            source: Arc::new(source),
            source_label: "演示数据 · 未联网测速".into(),
            label: "达标早停".into(),
            elapsed: Duration::from_secs(34),
            budget: 500 << 20,
            bytes: if mode == "10" { 96 << 20 } else { 252 << 20 },
            ..Default::default()
        };
        self.view.refresh(&self.session.rows);
        if mode == "5" {
            self.pane = Some(Pane::Parameters);
        }
        if mode == "6" {
            self.session.cancel = Some(CancellationToken::new());
            self.session.label = "出口 IP 检测".into();
            self.session.done = 4;
            self.session.total = 6;
        }
        if mode == "10" {
            self.session.cancel = Some(CancellationToken::new());
            self.session.label = "下载测速".into();
            self.session.done = 2;
            self.session.total = 9;
        }
        if mode == "11" {
            self.pane = Some(Pane::Filters);
        }
        if mode == "7" {
            self.view.selected.insert(0);
            self.view.only_selected = true;
            self.view.sync_selection(&self.session.rows);
        }
        if mode == "3" {
            self.open_preview();
        }
        if mode == "4" {
            self.pane = Some(Pane::Detail(1));
        }
    }
}
