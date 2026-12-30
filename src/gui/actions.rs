//! Bridge worker events into egui. Frequent snapshots share one slot, terminal events are reliable.
use super::*;
use futures::FutureExt;
use std::panic::AssertUnwindSafe;

#[derive(Clone, Copy)]
pub(super) enum Pick {
    Core,
    Source,
    Output,
}
pub(super) enum Output {
    File(PathBuf),
    Server(LocalSubServer),
}
pub(super) enum Event {
    Core(Option<CoreInfo>),
    Picked(Pick, Option<PathBuf>),
    Run(Box<RunEvent>),
    Complete(Result<TestSnapshot, String>),
    Export(Result<Output, String>),
    Panic,
}

struct Single {
    core: PathBuf,
    ipv6: bool,
    config: SpeedTestConfig,
    proxy: ProxyEntry,
}
enum Job {
    Full(Box<TestRequest>),
    Single(Box<Single>),
}

impl Session {
    fn finish_retest(
        &mut self,
        outcome: Result<TestSnapshot, String>,
        cancelled: bool,
    ) -> (String, bool) {
        let Some(i) = self.retest else {
            return ("无复测任务".into(), true);
        };
        self.elapsed += self.prior_elapsed;
        let message = match outcome {
            Ok(s) => {
                let interrupted = cancelled || s.phase == "aborted";
                let success = !interrupted
                    && s.results
                        .first()
                        .is_some_and(|r| r.name == self.rows[i].name && r.is_usable());
                let reason = s
                    .results
                    .first()
                    .and_then(|r| r.error.clone())
                    .unwrap_or_else(|| "无有效下载样本".into());
                self.update(s);
                if success {
                    self.prior = None;
                    ("复测完成，已更新此节点".into(), false)
                } else if interrupted {
                    ("复测已停止，保留原结果".into(), false)
                } else {
                    (format!("复测未更新，保留原结果 · {reason}"), true)
                }
            }
            Err(_) if cancelled => ("复测已停止，保留原结果".into(), false),
            Err(e) => (format!("复测失败，保留原结果 · {e}"), true),
        };
        if let Some(previous) = self.prior.take() {
            self.rows[i] = *previous;
        }
        self.stats = Stats::new(&self.rows);
        self.retest = None;
        self.label = if message.1 {
            "复测失败"
        } else if cancelled {
            "复测已停止"
        } else {
            "复测完成"
        }
        .into();
        message
    }
}

impl NodePilotApp {
    pub(super) fn log(&mut self, message: impl Into<String>) {
        if self.logs.len() >= 500 {
            self.logs.pop_front();
        }
        self.logs.push_back(format!(
            "[{}] {}",
            chrono::Local::now().format("%H:%M:%S"),
            message.into()
        ));
    }
    pub(super) fn notify(&mut self, msg: impl Into<String>, err: bool) {
        let msg = crate::platform::redact(&msg.into());
        self.log(&msg);
        self.notice = Some((msg, err, Instant::now()));
    }

    fn spawn(
        &self,
        ctx: &Context,
        task: impl std::future::Future<Output = Event> + Send + 'static,
    ) {
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.rt.spawn(async move {
            let event = AssertUnwindSafe(task)
                .catch_unwind()
                .await
                .unwrap_or(Event::Panic);
            let _ = tx.send(event);
            ctx.request_repaint();
        });
    }

    pub(super) fn detect_core(&self, ctx: &Context, preferred: Option<String>) {
        self.spawn(ctx, async move {
            let found = find_core(preferred.as_deref()).await;
            Event::Core(
                found
                    .path
                    .zip(found.version)
                    .map(|(path, version)| CoreInfo { path, version }),
            )
        });
    }

    pub(super) fn pick(&mut self, ctx: &Context, kind: Pick) {
        let name = PathBuf::from(self.output.trim());
        if matches!(kind, Pick::Core) {
            self.checking = true;
        }
        self.spawn(ctx, async move {
            let dialog = rfd::AsyncFileDialog::new();
            let picked = match kind {
                Pick::Core => {
                    #[cfg(windows)]
                    let dialog = dialog.add_filter("可执行文件", &["exe"]);
                    dialog.set_title("选择 Mihomo 内核").pick_file().await
                }
                Pick::Source => {
                    dialog
                        .set_title("选择节点列表或 Clash 配置")
                        .add_filter("订阅文件", &["yaml", "yml", "txt", "conf"])
                        .pick_file()
                        .await
                }
                Pick::Output => {
                    let mut d = dialog
                        .set_title("另存为 YAML")
                        .add_filter("YAML", &["yaml", "yml"]);
                    if let Some(file) = name.file_name() {
                        d = d.set_file_name(file.to_string_lossy());
                    }
                    if let Some(path) = name.parent().filter(|p| p.is_dir()) {
                        d = d.set_directory(path);
                    }
                    d.save_file().await
                }
            };
            Event::Picked(kind, picked.map(|f| f.path().to_owned()))
        });
    }

    fn picked(&mut self, ctx: &Context, kind: Pick, path: Option<PathBuf>) {
        match kind {
            Pick::Core => {
                if let Some(path) = path {
                    self.spawn(ctx, async move {
                        Event::Core(verify_core(&path.to_string_lossy()).await)
                    });
                } else {
                    self.checking = false;
                }
            }
            Pick::Output => {
                if let Some(path) = path {
                    self.custom_output = true;
                    self.output = path.to_string_lossy().into_owned();
                }
            }
            Pick::Source => {
                if let Some(path) = path {
                    self.prefs.source = path.to_string_lossy().into_owned();
                    self.reveal = false;
                }
            }
        }
    }

    pub(super) fn start_test(&mut self, ctx: &Context) {
        if self.session.running() || self.exporting {
            return;
        }
        let Some(core) = &self.core else { return };
        let request = self.prefs.request(core);
        if self.prefs.unlock_enabled && self.prefs.services.is_empty() {
            self.notify("请在测速设置中选择至少一项服务，或关闭解锁检测", true);
            return;
        }
        if let Err(err) = validate_request(&request) {
            self.notify(err.to_string(), true);
            return;
        }
        if let Some(old) = self.server.take() {
            old.stop();
            self.log("新任务已停止上次的本机订阅");
        }
        let cancel = CancellationToken::new();
        let parameters = Parameters::capture(self.prefs.preset, &request);
        self.log(format!("本次参数 · {}", parameters.summary()));
        self.session = Session {
            parameters: Some(parameters),
            source_label: source_label(&request.source),
            label: "读取订阅中".into(),
            cancel: Some(cancel.clone()),
            started: Some(Instant::now()),
            budget: request.config.total_traffic_cap_bytes,
            ip_enabled: request.config.ip_quality_enabled,
            ..Default::default()
        };
        self.notice = None;
        self.reveal = false;
        self.setup = false;
        self.preview = None;
        if !self.custom_output {
            self.output = default_export_name("nodepilot");
        }
        self.view = View::new(&self.prefs);
        self.log(format!("开始测速 · {}", self.session.source_label));
        if self.prefs.save().is_err() {
            self.notify("无法写入偏好设置，本次测速继续", true);
        }
        self.submit(ctx, cancel, Job::Full(Box::new(request)));
    }

    pub(super) fn start_retest(&mut self, ctx: &Context, i: usize) {
        if self.session.running() || self.exporting || self.closing || self.checking {
            return;
        }
        let Some(core) = self.core.as_ref() else {
            self.notify("请先选择内核", true);
            return;
        };
        let Some((row, params)) = self
            .session
            .rows
            .get(i)
            .zip(self.session.parameters.as_ref())
        else {
            return;
        };
        let Some(proxy) = self.session.source.proxies.get(&row.name).cloned() else {
            self.notify("原始节点配置不可用，请重新导入", true);
            return;
        };
        let mut config = params.config.clone();
        if self.session.budget > 0 {
            config.total_traffic_cap_bytes = self.session.budget.saturating_sub(self.session.bytes);
            if config.total_traffic_cap_bytes == 0 {
                self.notify("总流量预算已用完，请新建任务后再测速", true);
                return;
            }
        }
        let job = Job::Single(Box::new(Single {
            core: core.path.clone().into(),
            ipv6: params.ipv6,
            config,
            proxy,
        }));
        let cancel = CancellationToken::new();
        self.session.retest = Some(i);
        self.session.prior = Some(Box::new(row.clone()));
        self.session.prior_bytes = self.session.bytes;
        self.session.prior_elapsed = self.session.elapsed;
        self.session.started = Some(Instant::now());
        self.session.cancel = Some(cancel.clone());
        self.session.label = "准备复测".into();
        self.session.done = 0;
        self.session.total = 1;
        self.notice = None;
        self.pane = None;
        self.preview = None;
        self.log(format!("复测第 {} 个节点，沿用本次参数和剩余预算", i + 1));
        self.submit(ctx, cancel, job);
    }

    fn submit(&self, ctx: &Context, cancel: CancellationToken, job: Job) {
        let tx = self.tx.clone();
        let latest = Arc::clone(&self.latest);
        let ctx_worker = ctx.clone();
        self.spawn(ctx, async move {
            let emit = move |event| {
                match event {
                    RunEvent::Engine(EngineEvent::Progress(snap)) => {
                        if let Ok(mut slot) = latest.lock() {
                            *slot = Some(snap);
                        }
                    }
                    other => {
                        let _ = tx.send(Event::Run(Box::new(other)));
                    }
                }
                ctx_worker.request_repaint();
            };
            let out = match job {
                Job::Full(req) => run_test(*req, cancel, emit).await,
                Job::Single(one) => {
                    retest_node(one.core, one.ipv6, one.config, one.proxy, cancel, emit).await
                }
            };
            Event::Complete(out.map_err(|e| e.to_string()))
        });
    }

    pub(super) fn open_preview(&mut self) {
        if self.session.running() || self.exporting || self.view.filtered.is_empty() {
            return;
        }
        let items: Vec<_> = self
            .view
            .filtered
            .iter()
            .map(|&i| self.session.rows[i].clone())
            .collect();
        let names = export_names(&items, &self.prefs.export_options(&self.session.source))
            .map_err(|e| e.to_string());
        self.preview = Some(Preview {
            items: Arc::new(items),
            names,
        });
        self.pane = Some(Pane::Preview);
    }

    pub(super) fn export(&mut self, ctx: &Context, serve: bool) {
        let Some(preview) = &self.preview else { return };
        if self.exporting || preview.names.is_err() || self.session.running() {
            return;
        }
        let core = self.core.as_ref().map(|c| PathBuf::from(&c.path));
        if self.prefs.validate_core && core.is_none() {
            self.notify("请选择内核后再校验", true);
            return;
        }
        let validate = self.prefs.validate_core.then_some(core).flatten();
        let source = Arc::clone(&self.session.source);
        let items = Arc::clone(&preview.items);
        let path = PathBuf::from(self.output.trim());
        let mut prefs = self.prefs.clone();
        prefs.source.clear();
        self.exporting = true;
        self.pane = None;
        self.preview = None;
        self.spawn(ctx, async move {
            let result = async {
                let yaml =
                    prepare_export(&items, &prefs.export_options(&source), validate.as_deref())
                        .await?;
                if serve {
                    Ok(Output::Server(start_local_sub_server(yaml).await?))
                } else {
                    Ok(Output::File(write_export(&path, &yaml, false).await?))
                }
            }
            .await;
            Event::Export(result.map_err(|e: anyhow::Error| e.to_string()))
        });
    }

    pub(super) fn copy_server(&mut self) {
        if let Some(server) = &self.server {
            if write_clipboard_text(&server.url) {
                self.notify("已复制本机订阅链接，停止服务后链接失效", false);
            } else {
                self.notify("无法写入剪贴板，请检查剪贴板权限后重试", true);
            }
        }
    }

    fn worker_event(&mut self, event: RunEvent) {
        match event {
            RunEvent::Log(line) => {
                if line.contains("警告") {
                    self.session.warnings += 1;
                }
                self.log(line);
            }
            RunEvent::Starting(count) => self.session.label = format!("启动内核 · {count} 个节点"),
            RunEvent::Loaded {
                doc,
                proxies,
                ready,
                counts,
            } => {
                self.session.imports = counts;
                self.log(format!("可测速端口 {ready} / {}", proxies.len()));
                self.session.source = Arc::new(SourceData {
                    doc: Some(doc),
                    proxies,
                });
            }
            RunEvent::Engine(EngineEvent::Phase(p)) => {
                if let Some(label) = p.label {
                    self.session.label = if self.session.retest.is_some() {
                        format!("复测 · {label}")
                    } else {
                        label
                    };
                    self.session.done = 0;
                    self.session.total = p.total.unwrap_or_default();
                }
            }
            RunEvent::Engine(EngineEvent::Progress(_)) => {}
        }
    }

    fn completed(&mut self, outcome: Result<TestSnapshot, String>) {
        let cancelled = self.session.stopping();
        self.session.cancel = None;
        self.session.elapsed = self
            .session
            .started
            .take()
            .map(|t| t.elapsed())
            .unwrap_or_default();
        if self.session.retest.is_some() {
            let (msg, err) = self.session.finish_retest(outcome, cancelled);
            self.view.dirty = true;
            if self.view.tab == Tab::Pending {
                self.view.tab = Tab::All;
            }
            self.notify(msg, err);
            return;
        }
        match outcome {
            Ok(s) => {
                let label = if s.phase == "aborted" || cancelled {
                    "已停止"
                } else if s.traffic_capped {
                    "已达流量上限"
                } else if s.early_stopped {
                    "达标早停"
                } else {
                    "已完成"
                };
                self.log(format!(
                    "{} · 下载成功 {} / {} · 测速流量 {}",
                    label,
                    s.usable,
                    s.total,
                    fmt_bytes(s.total_bytes_used)
                ));
                self.session.label = label.to_owned();
                if self.session.ip_enabled {
                    let found = s.results.iter().filter(|r| r.ip_info.is_some()).count();
                    let fallback = s
                        .results
                        .iter()
                        .filter(|r| {
                            r.ip_info
                                .as_ref()
                                .is_some_and(|ip| ip.fallback_reason.is_some())
                        })
                        .count();
                    self.log(format!(
                        "出口 IP · 已取得 {found} / {}，其中备用查询 {fallback}",
                        s.usable
                    ));
                    if let Some(reason) = s.results.iter().find_map(|r| r.ip_error.as_ref()) {
                        self.log(format!("出口 IP 查询未完成 · {reason}"));
                    }
                }
                self.session.update(s);
                if self.view.tab == Tab::Pending {
                    self.view.tab = Tab::All;
                }
                self.view.dirty = true;
                if self.session.warnings > 0 {
                    self.notify(
                        format!("有 {} 条订阅或内核警告，详见日志", self.session.warnings),
                        true,
                    );
                }
            }
            Err(msg) => {
                self.setup = true;
                if cancelled {
                    self.notify("已取消测速", false);
                } else {
                    self.notify(msg, true);
                }
            }
        }
    }

    pub(super) fn drain(&mut self, ctx: &Context) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Core(info) => {
                    self.checking = false;
                    if let Some(info) = info {
                        self.log("内核已就绪");
                        self.prefs.custom_core_path = info.path.clone();
                        self.core = Some(info);
                    } else {
                        self.notify("未识别到有效内核，请手动选择 Mihomo 可执行文件", true);
                    }
                }
                Event::Picked(kind, path) => self.picked(ctx, kind, path),
                Event::Run(e) => self.worker_event(*e),
                Event::Complete(outcome) => self.completed(outcome),
                Event::Export(result) => {
                    self.exporting = false;
                    match result {
                        Ok(Output::File(path)) => {
                            self.notify(format!("已导出 YAML · {}", path.display()), false)
                        }
                        Ok(Output::Server(server)) => {
                            if let Some(old) = self.server.replace(server) {
                                old.stop();
                            }
                            self.copy_server();
                        }
                        Err(msg) => self.notify(format!("导出失败 · {msg}"), true),
                    }
                }
                Event::Panic => {
                    self.checking = false;
                    self.exporting = false;
                    if let Some(c) = self.session.cancel.take() {
                        c.cancel();
                        if self.session.retest.is_some() {
                            self.session.elapsed = self
                                .session
                                .started
                                .take()
                                .map(|t| t.elapsed())
                                .unwrap_or_default();
                            self.session.finish_retest(Err("后台异常".into()), false);
                            self.view.dirty = true;
                        } else {
                            self.setup = true;
                        }
                    }
                    self.notify("后台任务异常结束，请重试或查看 crash.log", true);
                }
            }
        }
        let snap = self.latest.lock().ok().and_then(|mut g| g.take());
        if let Some(s) = snap.filter(|_| self.session.running()) {
            self.session.update(s);
            self.view.dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(name: &str, speed: f64) -> NodeResult {
        let p = ProxyEntry {
            name: name.into(),
            server: "127.0.0.1".into(),
            port: 80,
            proxy_type: "http".into(),
            origin: "test".into(),
            raw: Default::default(),
        };
        let mut row = NodeResult::pending(&p, 80);
        row.download_bps = Some(speed);
        row.latency = Some(42);
        row.status = "done".into();
        row
    }
    fn snapshot(speed: f64) -> TestSnapshot {
        let mut snap = crate::core::engine::SpeedTestEngine::new().snapshot();
        snap.results = vec![row("second", speed)];
        snap.total_bytes_used = 70;
        snap
    }

    #[test]
    fn retest_replaces_only_target_and_accounts_once() {
        for (new, stop, expected) in [(30., true, 20.), (0., false, 20.), (11., false, 11.)] {
            let mut session = Session {
                rows: vec![row("first", 10.), row("second", 20.)],
                retest: Some(1),
                prior: Some(Box::new(row("second", 20.))),
                prior_bytes: 100,
                ..Default::default()
            };
            session.update(snapshot(24.));
            session.finish_retest(Ok(snapshot(new)), stop);
            assert_eq!(session.rows.len(), 2);
            assert_eq!(session.rows[0].download_bps, Some(10.));
            assert_eq!(session.rows[1].download_bps, Some(expected));
            assert_eq!(session.bytes, 170);
            assert!(session.retest.is_none() && session.prior.is_none());
        }
    }
}
