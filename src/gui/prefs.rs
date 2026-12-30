use super::*;
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum TestPreset {
    Turbo,
    #[default]
    Standard,
    Precise,
    Custom,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct UiPrefs {
    pub(super) dark_mode: bool,
    pub(super) custom_core_path: String,
    pub(super) source: String,
    pub(super) remember_source: bool,
    pub(super) services: HashSet<String>,
    pub(super) user_agent: String,
    pub(super) unit: SpeedUnit,
    pub(super) fastest_per_ip: bool,
    pub(super) download_source: DownloadSource,
    pub(super) compare_native: bool,
    pub(super) warmup_ms: Option<u64>,
    pub(super) preset: TestPreset,
    pub(super) limit: usize,
    pub(super) latency_rounds: usize,
    pub(super) latency_timeout_ms: u64,
    pub(super) latency_concurrency: usize,
    pub(super) concurrency: usize,
    pub(super) download_streams: usize,
    pub(super) duration_s: u64,
    pub(super) max_download_mb: u64,
    pub(super) traffic_cap_mb: u64,
    pub(super) early_stop_count: usize,
    pub(super) early_stop_min_mbs: f64,
    pub(super) max_latency_ms: u64,
    pub(super) shuffle_by_subnet: bool,
    pub(super) dedup_enabled: bool,
    pub(super) upload_enabled: bool,
    pub(super) unlock_enabled: bool,
    pub(super) ip_quality_enabled: bool,
    pub(super) ipv6_enabled: bool,
    pub(super) verify_tls: bool,
    #[serde(default)]
    pub(super) migrated_latency_default: bool,
    pub(super) max_latency_filter: String,
    pub(super) include_skipped: bool,
    pub(super) min_download_filter: String,
    pub(super) include_regex: String,
    pub(super) exclude_regex: String,
    pub(super) exclude_datacenter: bool,
    pub(super) group_name: String,
    pub(super) rename: bool,
    pub(super) rename_template: String,
    pub(super) include_auto_groups: bool,
    pub(super) keep_original_rules: bool,
    pub(super) proxies_only: bool,
    pub(super) validate_core: bool,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            dark_mode: true,
            custom_core_path: String::new(),
            source: String::new(),
            remember_source: false,
            services: list_services().into_iter().map(|s| s.id).collect(),
            user_agent: DEFAULT_UA.to_string(),
            unit: SpeedUnit::default(),
            fastest_per_ip: false,
            download_source: DownloadSource::Auto,
            compare_native: false,
            warmup_ms: None,
            preset: TestPreset::Standard,
            limit: 0,
            latency_rounds: 3,
            latency_timeout_ms: 3500,
            latency_concurrency: 12,
            concurrency: 1,
            download_streams: 2,
            duration_s: 4,
            max_download_mb: 50,
            traffic_cap_mb: 0,
            early_stop_count: 0,
            early_stop_min_mbs: 5.0,
            max_latency_ms: 0,
            shuffle_by_subnet: true,
            dedup_enabled: false,
            upload_enabled: false,
            unlock_enabled: false,
            ip_quality_enabled: false,
            ipv6_enabled: false,
            verify_tls: true,
            migrated_latency_default: true,
            max_latency_filter: String::new(),
            include_skipped: false,
            min_download_filter: "0".to_string(),
            include_regex: String::new(),
            exclude_regex: String::new(),
            exclude_datacenter: false,
            group_name: "🚀 节点选择".to_string(),
            rename: true,
            rename_template: String::new(),
            include_auto_groups: true,
            keep_original_rules: true,
            proxies_only: false,
            validate_core: true,
        }
    }
}

impl UiPrefs {
    pub(super) fn apply_preset(&mut self, preset: TestPreset) {
        let previous = self.download_warmup();
        self.preset = preset;
        self.warmup_ms = (preset == TestPreset::Custom).then_some(previous);
        match preset {
            TestPreset::Turbo => {
                self.latency_rounds = 1;
                self.latency_timeout_ms = 2500;
                self.latency_concurrency = 24;
                self.concurrency = 2;
                self.download_streams = 2;
                self.duration_s = 2;
                self.max_latency_ms = 1500;
            }
            TestPreset::Standard => {
                self.latency_rounds = 3;
                self.latency_timeout_ms = 3500;
                self.latency_concurrency = 12;
                self.concurrency = 1;
                self.download_streams = 2;
                self.duration_s = 4;
                self.max_latency_ms = 0;
            }
            TestPreset::Precise => {
                self.latency_rounds = 5;
                self.latency_timeout_ms = 5000;
                self.latency_concurrency = 6;
                self.concurrency = 1;
                self.download_streams = 4;
                self.duration_s = 8;
                self.max_latency_ms = 0;
            }
            TestPreset::Custom => {}
        }
    }

    pub(super) fn download_warmup(&self) -> u64 {
        self.warmup_ms
            .unwrap_or(match self.preset {
                TestPreset::Turbo => 0,
                TestPreset::Precise => 1000,
                _ => 500,
            })
            .min(5000)
    }
    pub(super) fn preset_summary(&self) -> String {
        let warmup = if self.warmup() {
            "延迟预热与重试"
        } else {
            "单轮快速探测"
        };
        let limit = if self.max_latency_ms == 0 {
            String::new()
        } else {
            format!(" · >{}ms 跳过下载", self.max_latency_ms)
        };
        format!(
            "延迟 {}轮/{}并发 · 下载 {}s/{}并发×{}流 · {warmup}{limit}",
            self.latency_rounds,
            self.latency_concurrency,
            self.duration_s,
            self.concurrency,
            self.download_streams,
        )
    }

    fn warmup(&self) -> bool {
        self.preset != TestPreset::Turbo && self.latency_rounds >= 2
    }

    pub(super) fn load() -> Self {
        let mut prefs: Self = std::fs::read_to_string(state_file_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        prefs.migrate();
        prefs
    }

    fn migrate(&mut self) {
        if !self.migrated_latency_default && self.max_latency_filter.trim() == "800" {
            self.max_latency_filter.clear();
        }
        self.migrated_latency_default = true;
        self.services
            .retain(|id| list_services().iter().any(|s| s.id == *id));
    }

    fn persisted(&self) -> Self {
        let mut clean = self.clone();
        if !clean.remember_source {
            clean.source.clear();
        }
        clean
    }

    pub(super) fn save(&self) -> Result<()> {
        let path = state_file_path();
        let parent = path
            .parent()
            .ok_or_else(|| anyhow!("未找到设置文件的上级目录"))?;
        std::fs::create_dir_all(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(tmp.as_file_mut(), &self.persisted())?;
        tmp.as_file().sync_all()?;
        tmp.persist(path)?;
        Ok(())
    }

    pub(super) fn compile(&self) -> Result<CompiledFilters, String> {
        let latency = self.max_latency_filter.trim();
        let down = self.min_download_filter.trim();
        let max_latency_ms = if latency.is_empty() {
            0
        } else {
            latency.parse().map_err(|_| "最大延迟应为非负整数")?
        };
        let min_download_mbs: f64 = if down.is_empty() {
            0.0
        } else {
            down.parse().map_err(|_| "最低下载速度应为非负数")?
        };
        if !min_download_mbs.is_finite() || min_download_mbs < 0.0 {
            return Err("最低下载速度应为有限的非负数".into());
        }
        CompiledFilters::new(&ExportFilters {
            max_latency_ms,
            min_download_mbs,
            only_working: !self.include_skipped,
            name_regex: self.include_regex.trim().into(),
            exclude_regex: self.exclude_regex.trim().into(),
            exclude_datacenter: self.exclude_datacenter,
            ..Default::default()
        })
    }

    pub(super) fn request(&self, core: &CoreInfo) -> TestRequest {
        let warmup = self.warmup();
        let mut config = SpeedTestConfig {
            download_warmup_ms: self.download_warmup(),
            compare_native: self.compare_native,
            latency_rounds: self.latency_rounds,
            latency_timeout_ms: self.latency_timeout_ms,
            latency_concurrency: self.latency_concurrency,
            download_concurrency: self.concurrency,
            download_streams: self.download_streams,
            download_duration_ms: self.duration_s.saturating_mul(1000),
            download_max_bytes: self.max_download_mb.saturating_mul(1 << 20),
            total_traffic_cap_bytes: self.traffic_cap_mb.saturating_mul(1 << 20),
            early_stop_count: self.early_stop_count,
            early_stop_min_mbs: self.early_stop_min_mbs,
            max_latency_ms: self.max_latency_ms,
            shuffle_by_subnet: self.shuffle_by_subnet,
            upload_enabled: self.upload_enabled,
            unlock_enabled: self.unlock_enabled,
            unlock_service_ids: self
                .unlock_enabled
                .then(|| self.services.iter().cloned().collect()),
            ip_quality_enabled: self.ip_quality_enabled,
            verify_tls: self.verify_tls,
            latency_warmup: warmup,
            latency_retry: warmup,
            max_download_fallbacks: if self.preset == TestPreset::Turbo {
                1
            } else {
                2
            },
            download_timeout_bonus_ms: match self.preset {
                TestPreset::Standard => 5000,
                TestPreset::Turbo => 3500,
                TestPreset::Custom | TestPreset::Precise => 6000,
            },
            ..Default::default()
        };
        self.download_source.apply(&mut config);
        TestRequest {
            core: core.path.clone().into(),
            source: self.source.trim().into(),
            ua: self.user_agent.clone(),
            dedup: self.dedup_enabled,
            limit: self.limit,
            ipv6: self.ipv6_enabled,
            config,
        }
    }

    pub(super) fn export_options<'a>(&'a self, source: &'a SourceData) -> ExportOptions<'a> {
        let name = self.group_name.trim();
        let tpl = self.rename_template.trim();
        ExportOptions {
            proxies: &source.proxies,
            group_name: if name.is_empty() {
                "🚀 节点选择"
            } else {
                name
            },
            rename: self.rename,
            template: (!tpl.is_empty()).then_some(tpl),
            include_auto_groups: self.include_auto_groups,
            original_doc: source.doc.as_ref(),
            keep_original_rules: self.keep_original_rules,
            proxies_only: self.proxies_only,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn precise_preserves_caps_and_custom_preserves_warmup() {
        let mut p = UiPrefs {
            max_download_mb: 17,
            traffic_cap_mb: 42,
            compare_native: true,
            download_source: DownloadSource::Multi,
            ..Default::default()
        };
        p.apply_preset(TestPreset::Precise);
        let req = p.request(&CoreInfo {
            path: "test".into(),
            version: "demo".into(),
        });
        assert_eq!(req.config.download_duration_ms, 8000);
        assert_eq!(req.config.download_streams, 4);
        assert_eq!(req.config.download_concurrency, 1);
        assert_eq!(req.config.download_max_bytes, 17 << 20);
        assert_eq!(req.config.total_traffic_cap_bytes, 42 << 20);
        assert!(req.config.multi_source && req.config.compare_native);
        p.apply_preset(TestPreset::Custom);
        assert_eq!(p.download_warmup(), 1000);
        p.apply_preset(TestPreset::Turbo);
        assert_eq!(p.download_warmup(), 0);
    }

    #[test]
    fn presets_preserve_optional_checks_and_report_actual_limits() {
        let mut prefs = UiPrefs {
            upload_enabled: true,
            unlock_enabled: true,
            ip_quality_enabled: true,
            ..Default::default()
        };
        prefs.apply_preset(TestPreset::Turbo);
        assert!(prefs.upload_enabled && prefs.unlock_enabled && prefs.ip_quality_enabled);
        prefs.max_latency_ms = 1234;
        assert!(prefs.preset_summary().contains("1234ms"));
    }
    #[test]
    fn legacy_source_is_not_persisted_by_default() {
        let prefs: UiPrefs = serde_json::from_str(r#"{"source":"demo","limit":17}"#).unwrap();
        assert!(prefs.persisted().source.is_empty());
        assert_eq!(prefs.limit, 17);
        assert!(!prefs.services.is_empty());
    }
    #[test]
    fn old_implicit_latency_limit_is_removed_once() {
        let mut p: UiPrefs = serde_json::from_str(r#"{"max_latency_filter":"800"}"#).unwrap();
        p.migrate();
        assert!(p.max_latency_filter.is_empty());
        p.max_latency_filter = "800".into();
        let mut restored: UiPrefs =
            serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        restored.migrate();
        assert_eq!(restored.max_latency_filter, "800");
        let mut other: UiPrefs = serde_json::from_str(r#"{"max_latency_filter":"500"}"#).unwrap();
        other.migrate();
        assert_eq!(other.max_latency_filter, "500");
    }

    #[test]
    fn filter_errors_cannot_silently_expand_export() {
        for text in ["-1", "NaN", "inf", "abc"] {
            assert!(UiPrefs {
                min_download_filter: text.into(),
                ..Default::default()
            }
            .compile()
            .is_err());
        }
        assert!(UiPrefs {
            include_regex: "[".into(),
            ..Default::default()
        }
        .compile()
        .is_err());
    }
}
