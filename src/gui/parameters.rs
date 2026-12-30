//! The running task owns a read-only snapshot. Never copy subscription text here.
use super::*;

pub(super) struct Parameters {
    preset: &'static str,
    pub(super) config: SpeedTestConfig,
    limit: usize,
    dedup: bool,
    pub(super) ipv6: bool,
}

impl Parameters {
    pub(super) fn capture(mode: TestPreset, req: &TestRequest) -> Self {
        Self {
            preset: match mode {
                TestPreset::Standard => "标准",
                TestPreset::Precise => "精准",
                TestPreset::Turbo => "极速",
                TestPreset::Custom => "自定义",
            },
            config: req.config.clone(),
            limit: req.limit,
            dedup: req.dedup,
            ipv6: req.ipv6,
        }
    }

    pub(super) fn summary(&self) -> String {
        let c = &self.config;
        format!(
            "{}  ·  延迟 {} 轮  ·  下载 {} 秒 × {} 流  ·  {} 节点并发  ·  {}",
            self.preset,
            c.latency_rounds,
            c.download_duration_ms as f64 / 1000.,
            c.download_streams,
            c.download_concurrency,
            DownloadSource::from_config(c).label()
        )
    }

    pub(super) fn details(&self, ui: &mut Ui, p: Palette) {
        let c = &self.config;
        let toggle = |on| if on { "开启" } else { "关闭" };
        let cap = |n| {
            if n == 0 {
                "不限".into()
            } else {
                fmt_bytes(n)
            }
        };
        ui.colored_label(p.accent, self.summary());
        ui.label(muted(
            "记录本次启动时生效的参数，调整下一次任务不会改变此处。",
            p,
        ));
        ui.separator();
        egui::Grid::new("run_parameters")
            .num_columns(2)
            .spacing([
                22.,
                if ui.ctx().screen_rect().height() < 680. {
                    5.
                } else {
                    9.
                },
            ])
            .show(ui, |ui| {
                let mut pair = |key: &str, value: String| {
                    ui.label(muted(key, p));
                    ui.label(value);
                    ui.end_row();
                };
                pair(
                    "节点范围",
                    if self.limit == 0 {
                        "全部节点".into()
                    } else {
                        format!("前 {} 个", self.limit)
                    },
                );
                pair(
                    "延迟探测",
                    format!(
                        "{} 轮，{} 并发，超时 {} ms",
                        c.latency_rounds, c.latency_concurrency, c.latency_timeout_ms
                    ),
                );
                pair(
                    "预热与重试",
                    format!(
                        "预热{}，重试{}",
                        toggle(c.latency_warmup),
                        toggle(c.latency_retry)
                    ),
                );
                pair(
                    "跳过高延迟",
                    if c.max_latency_ms == 0 {
                        "关闭".into()
                    } else {
                        format!("超过 {} ms 时跳过下载", c.max_latency_ms)
                    },
                );
                pair(
                    "下载测试",
                    format!(
                        "{} 秒，{} 节点并发，每节点 {} 条连接",
                        c.download_duration_ms as f64 / 1000.,
                        c.download_concurrency,
                        c.download_streams
                    ),
                );
                pair(
                    "测速源",
                    if c.multi_source {
                        "多源综合 · Google、Cloudflare、南京大学".into()
                    } else {
                        DownloadSource::from_config(c).label().into()
                    },
                );
                pair(
                    "下载预热",
                    format!("{} ms，计入流量预算", c.download_warmup_ms),
                );
                pair("内核延迟对照", toggle(c.compare_native).into());
                pair(
                    "流量预算",
                    format!(
                        "单节点下载 {}，总预算 {}",
                        cap(c.download_max_bytes),
                        cap(c.total_traffic_cap_bytes)
                    ),
                );
                pair(
                    "达标早停",
                    if c.early_stop_count == 0 {
                        "关闭".into()
                    } else {
                        format!(
                            "{} 个节点达到 {} MiB/s",
                            c.early_stop_count, c.early_stop_min_mbs
                        )
                    },
                );
                pair(
                    "上传测速",
                    if c.upload_enabled {
                        format!(
                            "{} 秒，每节点最多 {}",
                            c.upload_duration_ms as f64 / 1000.,
                            cap(c.upload_bytes)
                        )
                    } else {
                        "关闭".into()
                    },
                );
                pair("出口 IP", toggle(c.ip_quality_enabled).into());
                pair(
                    "服务检测",
                    if c.unlock_enabled {
                        format!(
                            "开启，共 {} 项",
                            c.unlock_service_ids
                                .as_ref()
                                .map_or_else(|| list_services().len(), Vec::len)
                        )
                    } else {
                        "关闭".into()
                    },
                );
                pair(
                    "节点处理",
                    format!(
                        "按完整配置去重{}，打散网段{}",
                        toggle(self.dedup),
                        toggle(c.shuffle_by_subnet)
                    ),
                );
                pair(
                    "连接选项",
                    format!(
                        "IPv6 {}，TLS 证书校验{}",
                        toggle(self.ipv6),
                        toggle(c.verify_tls)
                    ),
                );
            });
        if c.unlock_enabled {
            let names = list_services()
                .into_iter()
                .filter(|svc| {
                    c.unlock_service_ids
                        .as_ref()
                        .is_none_or(|ids| ids.contains(&svc.id))
                })
                .map(|s| s.name)
                .collect::<Vec<_>>();
            ui.separator();
            ui.label(names.join("、"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn displayed_parameters_are_from_the_started_request() {
        let mut prefs = UiPrefs::default();
        prefs.apply_preset(TestPreset::Turbo);
        let req = prefs.request(&CoreInfo {
            path: "test".into(),
            version: "demo".into(),
        });
        let params = Parameters::capture(prefs.preset, &req);
        prefs.apply_preset(TestPreset::Standard);
        assert!(params.summary().contains("极速"));
        assert!(params.summary().contains("2 秒 × 2 流"));
        assert_eq!(params.config.download_concurrency, 2);
        assert_eq!(params.config.max_latency_ms, 1500);
    }
}
