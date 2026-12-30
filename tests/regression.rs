// Offline regression cases for NodePilot 2.4.0. All network I/O goes to a loopback fixture.
// The tests assert intended behavior and are expected to fail on the original release.
use clash_nodepilot::core::{
    engine::{
        apply_filters, EngineEvent, ExportFilters, SpeedTestConfig, SpeedTestEngine, TestSnapshot,
    },
    exporter::write_export,
    subscription::{load_proxies, look_like_url, try_parse_uri_subscription, ProxyEntry},
};
use std::{
    collections::HashMap,
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_util::sync::CancellationToken;
const MIB: u64 = 1 << 20;
const URI: &str = "trojan://demo@127.0.0.1:12345#Demo";
const BASE64: &str = "dHJvamFuOi8vZGVtb0AxMjcuMC4wLjE6MTIzNDUjRGVtbw==";
#[test]
fn chinese_path() {
    assert!(!look_like_url("节点订阅.yaml"));
}
#[tokio::test]
async fn raw_uri() {
    load_proxies(URI, None, false, |_| {}, |_, _| {})
        .await
        .unwrap();
}
#[tokio::test]
async fn raw_base64() {
    load_proxies(BASE64, None, false, |_| {}, |_, _| {})
        .await
        .unwrap();
}
#[test]
fn ss_port_80() {
    assert!(try_parse_uri_subscription("ss://aes-128-gcm:demo@127.0.0.1:80#demo").is_some());
}
#[tokio::test]
async fn reject_empty_export() {
    let path = std::env::temp_dir().join(format!(
        "review-{}-{}.yaml",
        std::process::id(),
        rand::random::<u64>()
    ));
    let before = "proxies: [{name: old}]";
    std::fs::write(&path, before).unwrap();
    let outcome = write_export(&path, "proxies: []", false).await;
    let after = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(
        outcome.is_err() && after == before,
        "empty list accepted, file now {after:?}"
    );
}
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Normal,
    Reject,
    Cancel,
}
async fn headers(reader: &mut BufReader<tokio::net::TcpStream>) -> std::io::Result<String> {
    let mut s = String::new();
    while !s.ends_with("\r\n\r\n") {
        if reader.read_line(&mut s).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(s)
}
async fn fixture(mode: Mode, cancel: CancellationToken) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let c = cancel.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stream);
                let head = headers(&mut reader).await?;
                let latency = head.starts_with("CONNECT latency.invalid:");
                if !latency && mode == Mode::Reject {
                    eprintln!("fixture returned 502");
                    return reader
                        .get_mut()
                        .write_all(b"HTTP/1.1 502 Error\r\nContent-Length: 0\r\n\r\n")
                        .await;
                }
                reader
                    .get_mut()
                    .write_all(b"HTTP/1.1 200 OK\r\n\r\n")
                    .await?;
                headers(&mut reader).await?;
                if latency {
                    return reader
                        .get_mut()
                        .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                        .await;
                }
                if mode == Mode::Cancel {
                    eprintln!("fixture cancelled download");
                    c.cancel();
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    return Ok(());
                }
                let body = vec![0; MIB as usize];
                reader
                    .get_mut()
                    .write_all(
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len())
                            .as_bytes(),
                    )
                    .await?;
                reader.get_mut().write_all(&body).await
            });
        }
    });
    port
}
fn config() -> SpeedTestConfig {
    SpeedTestConfig {
        latency_url: "http://latency.invalid/".into(),
        download_url: "http://download.invalid/".into(),
        upload_url: "http://upload.invalid/".into(),
        latency_rounds: 1,
        latency_warmup: false,
        latency_retry: false,
        download_streams: 1,
        download_fallback: false,
        download_duration_ms: 500,
        download_timeout_bonus_ms: 500,
        ..Default::default()
    }
}
async fn run(
    n: usize,
    mode: Mode,
    cfg: SpeedTestConfig,
) -> (TestSnapshot, Vec<(String, usize, usize)>) {
    let c = CancellationToken::new();
    let port = fixture(mode, c.clone()).await;
    let mut ports = HashMap::new();
    let mut proxies = vec![];
    for i in 0..n {
        let name = format!("Demo{i}");
        ports.insert(name.clone(), port);
        proxies.push(ProxyEntry {
            name,
            proxy_type: "http".into(),
            server: "127.0.0.1".into(),
            port,
            origin: "fixture".into(),
            raw: Default::default(),
        });
    }
    let events = Arc::new(Mutex::new(vec![]));
    let event_log = events.clone();
    let snap = SpeedTestEngine::new()
        .run(proxies, ports, cfg, c, move |e| {
            if let EngineEvent::Progress(s) = e {
                event_log
                    .lock()
                    .unwrap()
                    .push((s.phase, s.phase_done, s.phase_total));
            }
        })
        .await;
    let trace = events.lock().unwrap().clone();
    (snap, trace)
}
// An independent watchdog is needed because a synchronous lock can block the runtime.
fn check_liveness(mode: Mode) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut cfg = config();
        cfg.download_fallback = true;
        let (s, _) = rt.block_on(run(1, mode, cfg));
        let _ = tx.send(s.phase);
    });
    let phase = rx
        .recv_timeout(Duration::from_secs(3))
        .expect("engine did not settle within 3s");
    assert_eq!(
        phase,
        if mode == Mode::Cancel {
            "aborted"
        } else {
            "finished"
        }
    );
}
#[test]
fn rejected_download_settles() {
    check_liveness(Mode::Reject)
}
#[test]
fn cancelled_download_settles() {
    check_liveness(Mode::Cancel)
}
#[tokio::test]
async fn single_stream_control() {
    let (s, _) = run(1, Mode::Normal, config()).await;
    assert_eq!(s.total_bytes_used, MIB);
    assert_eq!(s.usable, 1);
}
#[tokio::test]
async fn six_stream_limit() {
    let mut cfg = config();
    cfg.download_streams = 6;
    cfg.download_max_bytes = MIB;
    cfg.total_traffic_cap_bytes = MIB;
    let (s, _) = run(1, Mode::Normal, cfg).await;
    assert_eq!(s.total_bytes_used, MIB);
}
#[tokio::test]
async fn two_node_limit() {
    let mut cfg = config();
    cfg.download_concurrency = 2;
    cfg.total_traffic_cap_bytes = MIB;
    let (s, _) = run(2, Mode::Normal, cfg).await;
    assert_eq!(s.total_bytes_used, MIB);
}
#[tokio::test]
async fn early_stop_export() {
    let mut cfg = config();
    cfg.early_stop_count = 1;
    cfg.early_stop_min_mbs = 0.;
    let (s, _) = run(3, Mode::Normal, cfg).await;
    assert!(s.early_stopped);
    assert_eq!(s.total_bytes_used, MIB);
    eprintln!(
        "usable={}, samples={:?}",
        s.usable,
        s.results
            .iter()
            .map(|r| (&r.status, r.download_bytes, &r.error))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        apply_filters(&s.results, &ExportFilters::default()).len(),
        1
    );
}
#[tokio::test]
async fn upload_starts_at_zero() {
    let mut cfg = config();
    cfg.upload_enabled = true;
    cfg.upload_bytes = 1024;
    let (_, trace) = run(2, Mode::Normal, cfg).await;
    eprintln!("{trace:?}");
    assert_eq!(trace.iter().find(|x| x.0 == "upload").unwrap().1, 0);
}
