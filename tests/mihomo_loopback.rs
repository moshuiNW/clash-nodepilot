//! Optional acceptance check. No live subscription or remote endpoints are needed.
use clash_nodepilot::core::{
    engine::SpeedTestConfig, subscription::ProxyEntry, workflow::retest_node,
};
use std::{net::Ipv4Addr, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use tokio_util::sync::CancellationToken;

async fn headers(socket: &mut BufReader<TcpStream>) -> String {
    let mut buf = String::new();
    while !buf.ends_with("\r\n\r\n") {
        assert_ne!(socket.read_line(&mut buf).await.unwrap(), 0);
    }
    buf
}

#[tokio::test]
#[ignore = "requires NODEPILOT_MIHOMO_BIN pointing to a local Mihomo executable"]
async fn mihomo_retest_measures_a_paced_local_transfer() {
    let core = std::env::var_os("NODEPILOT_MIHOMO_BIN").expect("set NODEPILOT_MIHOMO_BIN");
    let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = proxy.local_addr().unwrap().port();
    let origin = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let target = origin.local_addr().unwrap();
    let cfg = SpeedTestConfig {
        latency_url: format!("http://{target}/delay"),
        latency_warmup: false,
        latency_rounds: 1,
        latency_retry: false,
        compare_native: true,
        download_url: format!("http://{target}/data"),
        download_fallback: false,
        download_streams: 1,
        download_warmup_ms: 300,
        download_duration_ms: 1500,
        download_max_bytes: 3 << 20,
        total_traffic_cap_bytes: 3 << 20,
        ..Default::default()
    };
    let row = ProxyEntry {
        name: "回环 / 校准".into(),
        proxy_type: "http".into(),
        server: "127.0.0.1".into(),
        port,
        origin: "test".into(),
        raw: serde_yaml_ng::from_str(&format!(
            "name: test\ntype: http\nserver: 127.0.0.1\nport: {port}"
        ))
        .unwrap(),
    };
    // Emulate exactly 1 MiB/s (16 KiB every 15.625 ms). Each of the two
    // latency probes and the transfer must traverse this local node.
    let local = tokio::spawn(async move {
        for _ in 0..3 {
            let mut s = BufReader::new(proxy.accept().await.unwrap().0);
            assert!(headers(&mut s)
                .await
                .starts_with(&format!("CONNECT {target} ")));
            s.get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\n\r\n")
                .await
                .unwrap();
            let req = headers(&mut s).await;
            if req.contains(" /delay ") {
                tokio::time::sleep(Duration::from_millis(20)).await;
                s.get_mut()
                    .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
            } else {
                assert!(req.starts_with("GET /data "));
                s.get_mut()
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3145728\r\n\r\n")
                    .await
                    .unwrap();
                let mut ticks = tokio::time::interval(Duration::from_micros(15625));
                for _ in 0..192 {
                    ticks.tick().await;
                    if s.get_mut().write_all(&[0; 16384]).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    let snap = tokio::time::timeout(
        Duration::from_secs(15),
        retest_node(
            core.into(),
            false,
            cfg,
            row,
            CancellationToken::new(),
            |_| {},
        ),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), local)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snap.usable, 1);
    let r = &snap.results[0];
    assert_eq!(r.name, "回环 / 校准");
    assert!(r.native_latency.is_some() && r.latency.is_some());
    let mib = r.download_bps.unwrap() / 1048576.;
    println!(
        "expected 1 MiB/s, measured {mib:.3} MiB/s, {} samples, {} bytes incl. {} warmup",
        r.curve_bps.len(),
        r.download_bytes,
        r.source_samples[0].warmup_bytes
    );
    assert!((0.90..=1.10).contains(&mib));
    assert!(r.curve_bps.len() >= 5);
    assert!(r.source_samples[0].warmup_bytes > 0);
    assert_eq!(r.download_bytes, snap.total_bytes_used);
    assert!(snap.total_bytes_used <= 3 << 20);
}
