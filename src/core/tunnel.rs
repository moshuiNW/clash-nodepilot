#![allow(deprecated)]
// Zero-OpenSSL HTTP CONNECT tunneling client on top of tokio + rustls + hyper.
// Each request targets one mihomo listener port bound to exactly one proxy node.
use bytes::Bytes;
use futures::stream;
use http_body_util::{BodyExt, Empty, StreamBody};
use hyper::body::Frame;
use hyper::client::conn::http1;
use hyper::{Method, Request, Uri};
use hyper_util::rt::TokioIo;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_util::sync::CancellationToken;
use url::Url;

const MAX_HEADER_BUF: usize = 256 * 1024;
const DEFAULT_UA: &str = "clash-nodepilot/2.0";

/// Stream wrapper that yields leftover bytes read past the HTTP CONNECT header
/// before delegating to the underlying TcpStream.
struct PrefixedStream {
    prefix: Vec<u8>,
    offset: usize,
    inner: TcpStream,
}

impl PrefixedStream {
    fn new(inner: TcpStream, prefix: Vec<u8>) -> Self {
        Self {
            prefix,
            offset: 0,
            inner,
        }
    }
}

impl AsyncRead for PrefixedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.offset < self.prefix.len() {
            let remaining = &self.prefix[self.offset..];
            let n = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..n]);
            self.offset += n;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PrefixedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

enum TunnelStream {
    Plain(PrefixedStream),
    Tls(Box<tokio_rustls::client::TlsStream<PrefixedStream>>),
}

impl AsyncRead for TunnelStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match &mut *self {
            TunnelStream::Plain(s) => Pin::new(s).poll_read(cx, buf),
            TunnelStream::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for TunnelStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match &mut *self {
            TunnelStream::Plain(s) => Pin::new(s).poll_write(cx, buf),
            TunnelStream::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            TunnelStream::Plain(s) => Pin::new(s).poll_flush(cx),
            TunnelStream::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            TunnelStream::Plain(s) => Pin::new(s).poll_shutdown(cx),
            TunnelStream::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

#[derive(Debug)]
struct NoCertVerifier;

impl ServerCertVerifier for NoCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn tls_connector(verify_tls: bool) -> TlsConnector {
    static INSECURE: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    static SECURE: OnceLock<Arc<ClientConfig>> = OnceLock::new();

    let cfg = if verify_tls {
        SECURE
            .get_or_init(|| {
                let mut roots = RootCertStore::empty();
                roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                let mut c = ClientConfig::builder_with_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .with_safe_default_protocol_versions()
                .expect("tls versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
                c.alpn_protocols = vec![b"http/1.1".to_vec()];
                Arc::new(c)
            })
            .clone()
    } else {
        INSECURE
            .get_or_init(|| {
                let mut c = ClientConfig::builder_with_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .with_safe_default_protocol_versions()
                .expect("tls versions")
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoCertVerifier))
                .with_no_client_auth();
                c.alpn_protocols = vec![b"http/1.1".to_vec()];
                Arc::new(c)
            })
            .clone()
    };

    TlsConnector::from(cfg)
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn connect_tunnel(
    proxy_port: u16,
    target_host: &str,
    target_port: u16,
    is_https: bool,
    verify_tls: bool,
    connect_timeout: Duration,
) -> Result<TunnelStream, String> {
    let connect_fut = async move {
        let mut sock = TcpStream::connect(("127.0.0.1", proxy_port))
            .await
            .map_err(|e| format!("代理端口连接失败: {}", e))?;
        let _ = sock.set_nodelay(true);

        let authority = if target_host.contains(':') && !target_host.starts_with('[') {
            format!("[{}]:{}", target_host, target_port)
        } else {
            format!("{}:{}", target_host, target_port)
        };
        let req = format!(
            "CONNECT {} HTTP/1.1\r\nHost: {}\r\nProxy-Connection: keep-alive\r\n\r\n",
            authority, authority
        );
        sock.write_all(req.as_bytes())
            .await
            .map_err(|e| format!("CONNECT 写入失败: {}", e))?;

        let mut head = Vec::with_capacity(512);
        let mut tmp = [0u8; 1024];
        let header_end = loop {
            let n = sock
                .read(&mut tmp)
                .await
                .map_err(|e| format!("CONNECT 读取失败: {}", e))?;
            if n == 0 {
                return Err("CONNECT 连接意外关闭".to_string());
            }
            head.extend_from_slice(&tmp[..n]);
            if let Some(idx) = find_header_end(&head) {
                break idx;
            }
            if head.len() > 65_536 {
                return Err("CONNECT header too large".to_string());
            }
        };

        let first_line_end = head[..header_end]
            .windows(2)
            .position(|w| w == b"\r\n")
            .unwrap_or(header_end);
        let status_line = String::from_utf8_lossy(&head[..first_line_end]);
        let code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if code != 200 {
            return Err(format!("CONNECT rejected ({})", code));
        }

        let leftover = head[header_end + 4..].to_vec();
        let prefixed = PrefixedStream::new(sock, leftover);

        if !is_https {
            return Ok(TunnelStream::Plain(prefixed));
        }

        let server_name = ServerName::try_from(target_host.to_string())
            .map_err(|_| format!("无效 TLS 主机名: {}", target_host))?;
        let tls = tls_connector(verify_tls)
            .connect(server_name, prefixed)
            .await
            .map_err(|e| format!("TLS 握手失败: {}", e))?;
        Ok(TunnelStream::Tls(Box::new(tls)))
    };

    tokio::time::timeout(connect_timeout, connect_fut)
        .await
        .map_err(|_| "CONNECT timeout".to_string())?
}

fn host_header_for(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    match url.port() {
        Some(p) => format!("{}:{}", host, p),
        None => host.to_string(),
    }
}

fn path_and_query_for(url: &Url) -> String {
    let mut pq = url.path().to_string();
    if pq.is_empty() {
        pq.push('/');
    }
    if let Some(q) = url.query() {
        pq.push('?');
        pq.push_str(q);
    }
    pq
}

#[derive(Debug, Clone)]
pub struct DownloadResult {
    pub ok: bool,
    pub status: u16,
    pub bytes: u64,
    pub ttfb_ms: Option<f64>,
    pub total_ms: f64,
    pub transfer_ms: f64,
    pub error: Option<String>,
    pub aborted: bool,
}

impl DownloadResult {
    fn empty() -> Self {
        Self {
            ok: false,
            status: 0,
            bytes: 0,
            ttfb_ms: None,
            total_ms: 0.0,
            transfer_ms: 0.0,
            error: None,
            aborted: false,
        }
    }
}

pub async fn timed_download(
    url_str: &str,
    port: u16,
    timeout_ms: u64,
    max_bytes: Option<u64>,
    max_ms: Option<u64>,
    headers: &[(&str, &str)],
    cancel: &CancellationToken,
) -> DownloadResult {
    let mut current_url = url_str.to_string();
    for hop in 0..=5 {
        if cancel.is_cancelled() {
            let mut r = DownloadResult::empty();
            r.aborted = true;
            return r;
        }
        let started = Instant::now();
        let fut = timed_download_once(
            &current_url,
            port,
            timeout_ms,
            max_bytes,
            max_ms,
            headers,
            cancel,
            started,
        );
        let outcome = tokio::select! {
            _ = cancel.cancelled() => {
                let mut r = DownloadResult::empty();
                r.aborted = true;
                r.total_ms = started.elapsed().as_secs_f64() * 1000.0;
                return r;
            }
            res = tokio::time::timeout(Duration::from_millis(timeout_ms), fut) => {
                match res {
                    Ok(v) => v,
                    Err(_) => {
                        let mut r = DownloadResult::empty();
                        r.error = Some("timeout".to_string());
                        r.total_ms = started.elapsed().as_secs_f64() * 1000.0;
                        return r;
                    }
                }
            }
        };

        match outcome {
            DownloadStep::Done(r) => return r,
            DownloadStep::Redirect(next) => {
                if hop == 5 {
                    let mut r = DownloadResult::empty();
                    r.error = Some("too many redirects".to_string());
                    return r;
                }
                current_url = next;
            }
        }
    }
    DownloadResult::empty()
}

enum DownloadStep {
    Done(DownloadResult),
    Redirect(String),
}

#[allow(clippy::too_many_arguments)]
async fn timed_download_once(
    url_str: &str,
    port: u16,
    timeout_ms: u64,
    max_bytes: Option<u64>,
    max_ms: Option<u64>,
    headers: &[(&str, &str)],
    cancel: &CancellationToken,
    started: Instant,
) -> DownloadStep {
    let mut result = DownloadResult::empty();
    let Ok(url) = Url::parse(url_str) else {
        result.error = Some("bad url".to_string());
        return DownloadStep::Done(result);
    };
    let is_https = url.scheme().eq_ignore_ascii_case("https");
    let Some(host) = url.host_str() else {
        result.error = Some("missing host".to_string());
        return DownloadStep::Done(result);
    };
    let target_port = url.port_or_known_default().unwrap_or(if is_https { 443 } else { 80 });

    let stream = match connect_tunnel(
        port,
        host,
        target_port,
        is_https,
        false,
        Duration::from_millis(timeout_ms.min(10_000)),
    )
    .await
    {
        Ok(s) => s,
        Err(e) => {
            result.error = Some(e);
            result.total_ms = started.elapsed().as_secs_f64() * 1000.0;
            return DownloadStep::Done(result);
        }
    };

    let (mut sender, conn) = match http1::Builder::new()
        .max_buf_size(MAX_HEADER_BUF)
        .handshake(TokioIo::new(stream))
        .await
    {
        Ok(v) => v,
        Err(e) => {
            result.error = Some(format!("HTTP handshake: {}", e));
            result.total_ms = started.elapsed().as_secs_f64() * 1000.0;
            return DownloadStep::Done(result);
        }
    };

    let conn_task = tokio::spawn(async move {
        let _ = conn.await;
    });

    let pq = path_and_query_for(&url);
    let Ok(uri) = pq.parse::<Uri>() else {
        conn_task.abort();
        result.error = Some("bad uri".to_string());
        return DownloadStep::Done(result);
    };

    let mut req_builder = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .header("Host", host_header_for(&url))
        .header("User-Agent", DEFAULT_UA)
        .header("Connection", "close");

    for (k, v) in headers {
        req_builder = req_builder.header(*k, *v);
    }

    let req = match req_builder.body(Empty::<Bytes>::new()) {
        Ok(r) => r,
        Err(e) => {
            conn_task.abort();
            result.error = Some(e.to_string());
            return DownloadStep::Done(result);
        }
    };

    let resp = match sender.send_request(req).await {
        Ok(r) => r,
        Err(e) => {
            conn_task.abort();
            result.error = Some(e.to_string());
            result.total_ms = started.elapsed().as_secs_f64() * 1000.0;
            return DownloadStep::Done(result);
        }
    };

    let status = resp.status().as_u16();
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        if let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) {
            if let Ok(next) = url.join(loc) {
                conn_task.abort();
                return DownloadStep::Redirect(next.to_string());
            }
        }
    }

    result.status = status;
    // TTFB recorded as soon as headers arrive (handles 204 bodyless responses accurately).
    let header_ms = started.elapsed().as_secs_f64() * 1000.0;
    result.ttfb_ms = Some(header_ms);
    let first_byte_at = Instant::now();

    if status >= 400 {
        conn_task.abort();
        result.error = Some(format!("HTTP {}", status));
        result.total_ms = started.elapsed().as_secs_f64() * 1000.0;
        return DownloadStep::Done(result);
    }

    let mut body = resp.into_body();
    let max_dur = max_ms.map(Duration::from_millis);

    while let Some(frame_res) = body.frame().await {
        if cancel.is_cancelled() {
            result.aborted = true;
            break;
        }
        match frame_res {
            Ok(frame) => {
                if let Some(chunk) = frame.data_ref() {
                    result.bytes += chunk.len() as u64;
                    result.transfer_ms = first_byte_at.elapsed().as_secs_f64() * 1000.0;

                    if let Some(limit_b) = max_bytes {
                        if result.bytes >= limit_b {
                            result.ok = true;
                            break;
                        }
                    }
                    if let Some(limit_d) = max_dur {
                        if first_byte_at.elapsed() >= limit_d {
                            result.ok = true;
                            break;
                        }
                    }
                }
            }
            Err(e) => {
                if result.bytes == 0 {
                    result.error = Some(e.to_string());
                } else {
                    result.ok = true;
                }
                break;
            }
        }
    }

    conn_task.abort();
    result.total_ms = started.elapsed().as_secs_f64() * 1000.0;
    if !result.aborted && result.error.is_none() && status > 0 && status < 400 {
        result.ok = true;
    }
    DownloadStep::Done(result)
}

#[derive(Debug, Clone)]
pub struct LatencyProbeResult {
    pub samples: Vec<f64>,
    pub failures: usize,
    pub rounds: usize,
}

/// Latency probe: 1 discarded warmup request + `rounds` measured requests with
/// 1 automatic retry per round to avoid misreporting transient blips as packet loss.
#[allow(dead_code)]
pub async fn probe_latency(
    port: u16,
    url: &str,
    rounds: usize,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> LatencyProbeResult {
    probe_latency_opts(port, url, rounds, timeout_ms, true, true, cancel).await
}

/// Configurable latency probe with optional warmup, retry, and fast-fail on dead nodes.
pub async fn probe_latency_opts(
    port: u16,
    url: &str,
    rounds: usize,
    timeout_ms: u64,
    warmup: bool,
    retry_on_fail: bool,
    cancel: &CancellationToken,
) -> LatencyProbeResult {
    let gap = Duration::from_millis(if retry_on_fail { 50 } else { 20 });
    let mut samples = Vec::with_capacity(rounds);
    let mut failures = 0usize;
    let mut consecutive_failures = 0usize;
    let mut executed_rounds = 0usize;

    let range_hdr = [("Range", "bytes=0-1023")];
    let is_good = |res: &DownloadResult| {
        !res.aborted && res.ttfb_ms.is_some() && res.status > 0 && res.status < 400
    };

    // Optional warmup (discarded)
    if warmup && !cancel.is_cancelled() {
        let w = timed_download(
            url,
            port,
            timeout_ms.min(3000),
            Some(2048),
            Some(timeout_ms.min(3000)),
            &range_hdr,
            cancel,
        )
        .await;
        if w.aborted || cancel.is_cancelled() {
            return LatencyProbeResult {
                samples,
                failures: 0,
                rounds: 0,
            };
        }
        if !is_good(&w) {
            consecutive_failures += 1;
        }
        tokio::select! {
            _ = cancel.cancelled() => return LatencyProbeResult { samples, failures: 0, rounds: 0 },
            _ = tokio::time::sleep(gap) => {}
        }
    }

    for i in 0..rounds {
        if cancel.is_cancelled() {
            break;
        }
        executed_rounds += 1;
        let mut r = timed_download(
            url,
            port,
            timeout_ms,
            Some(2048),
            Some(timeout_ms),
            &range_hdr,
            cancel,
        )
        .await;

        if retry_on_fail && !r.aborted && !is_good(&r) && consecutive_failures < 2 {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(gap * 2) => {}
            }
            let retry = timed_download(
                url,
                port,
                timeout_ms.min(3000),
                Some(2048),
                Some(timeout_ms.min(3000)),
                &range_hdr,
                cancel,
            )
            .await;
            if is_good(&retry) {
                r = retry;
            }
        }

        if r.aborted {
            break;
        }
        if let Some(ttfb) = r.ttfb_ms {
            if r.status > 0 && r.status < 400 {
                samples.push(ttfb.round().max(1.0));
                consecutive_failures = 0;
            } else {
                failures += 1;
                consecutive_failures += 1;
            }
        } else {
            failures += 1;
            consecutive_failures += 1;
        }

        // Fail fast on dead nodes so worker slots are freed immediately.
        if samples.is_empty() && consecutive_failures >= 2 {
            break;
        }

        if i + 1 < rounds {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(gap) => {}
            }
        }
    }

    let final_rounds = executed_rounds.max(if samples.is_empty() && failures > 0 { 1 } else { 0 });
    LatencyProbeResult {
        samples,
        failures,
        rounds: final_rounds,
    }
}

#[derive(Debug, Clone)]
pub struct UploadResult {
    pub ok: bool,
    pub status: u16,
    pub bytes: u64,
    pub total_ms: f64,
    pub error: Option<String>,
    pub aborted: bool,
}

pub async fn timed_upload(
    url_str: &str,
    port: u16,
    total_bytes: u64,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> UploadResult {
    let started = Instant::now();
    let mut result = UploadResult {
        ok: false,
        status: 0,
        bytes: 0,
        total_ms: 0.0,
        error: None,
        aborted: false,
    };

    let fut = async {
        let url = Url::parse(url_str).map_err(|_| "bad url".to_string())?;
        let is_https = url.scheme().eq_ignore_ascii_case("https");
        let host = url.host_str().ok_or_else(|| "missing host".to_string())?;
        let target_port = url
            .port_or_known_default()
            .unwrap_or(if is_https { 443 } else { 80 });

        let stream = connect_tunnel(
            port,
            host,
            target_port,
            is_https,
            false,
            Duration::from_millis(timeout_ms.min(10_000)),
        )
        .await?;

        let (mut sender, conn) = http1::Builder::new()
            .max_buf_size(MAX_HEADER_BUF)
            .handshake(TokioIo::new(stream))
            .await
            .map_err(|e| format!("HTTP handshake: {}", e))?;

        let conn_task = tokio::spawn(async move {
            let _ = conn.await;
        });

        let chunk_size = 64 * 1024usize;
        let chunk = Bytes::from(vec![b'a'; chunk_size]);
        let body_stream = stream::unfold((total_bytes, chunk), |(rem, buf)| async move {
            if rem == 0 {
                return None;
            }
            let n = (rem as usize).min(buf.len());
            let slice = buf.slice(0..n);
            Some((Ok::<Frame<Bytes>, std::io::Error>(Frame::data(slice)), (rem - n as u64, buf)))
        });

        let pq = path_and_query_for(&url);
        let uri: Uri = pq.parse().map_err(|_| "bad uri".to_string())?;
        let req = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header("Host", host_header_for(&url))
            .header("User-Agent", DEFAULT_UA)
            .header("Content-Type", "application/octet-stream")
            .header("Content-Length", total_bytes.to_string())
            .header("Connection", "close")
            .body(StreamBody::new(body_stream))
            .map_err(|e| e.to_string())?;

        let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let _ = resp.into_body().collect().await;
        conn_task.abort();
        Ok::<u16, String>(status)
    };

    tokio::select! {
        _ = cancel.cancelled() => {
            result.aborted = true;
        }
        res = tokio::time::timeout(Duration::from_millis(timeout_ms), fut) => {
            match res {
                Ok(Ok(status)) => {
                    result.status = status;
                    result.bytes = total_bytes;
                    result.ok = status > 0 && status < 400;
                }
                Ok(Err(e)) => result.error = Some(e),
                Err(_) => result.error = Some("timeout".to_string()),
            }
        }
    }

    result.total_ms = started.elapsed().as_secs_f64() * 1000.0;
    result
}

#[derive(Debug, Clone)]
pub struct FetchTextResult {
    pub ok: bool,
    pub status: u16,
    pub body: String,
    pub headers: HashMap<String, String>,
    pub final_url: String,
    pub error: Option<String>,
    pub elapsed_ms: f64,
    pub truncated: bool,
}

/// Fetch a bounded text response through a per-node listener (used by unlock checks).
/// Supports large response headers (up to 256KB) and manual redirect following.
pub async fn fetch_text(
    url_str: &str,
    port: u16,
    timeout_ms: u64,
    max_bytes: usize,
    extra_headers: &[(&str, &str)],
    cancel: &CancellationToken,
) -> FetchTextResult {
    let started = Instant::now();
    let mut result = FetchTextResult {
        ok: false,
        status: 0,
        body: String::new(),
        headers: HashMap::new(),
        final_url: url_str.to_string(),
        error: None,
        elapsed_ms: 0.0,
        truncated: false,
    };

    if cancel.is_cancelled() {
        result.error = Some("aborted".to_string());
        return result;
    }

    let fut = async {
        let mut current = url_str.to_string();
        for hop in 0..=5 {
            let url = Url::parse(&current).map_err(|_| "bad url".to_string())?;
            let is_https = url.scheme().eq_ignore_ascii_case("https");
            let host = url.host_str().ok_or_else(|| "missing host".to_string())?;
            let target_port = url
                .port_or_known_default()
                .unwrap_or(if is_https { 443 } else { 80 });

            let stream = connect_tunnel(
                port,
                host,
                target_port,
                is_https,
                false,
                Duration::from_millis(timeout_ms.min(10_000)),
            )
            .await?;

            let (mut sender, conn) = http1::Builder::new()
                .max_buf_size(MAX_HEADER_BUF)
                .handshake(TokioIo::new(stream))
                .await
                .map_err(|e| format!("HTTP handshake: {}", e))?;

            let conn_task = tokio::spawn(async move {
                let _ = conn.await;
            });

            let pq = path_and_query_for(&url);
            let uri: Uri = pq.parse().map_err(|_| "bad uri".to_string())?;
            let mut req_builder = Request::builder()
                .method(Method::GET)
                .uri(uri)
                .header("Host", host_header_for(&url))
                .header(
                    "User-Agent",
                    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) clash-nodepilot/2.0",
                )
                .header("Accept-Language", "en-US,en;q=0.9")
                .header("Accept-Encoding", "identity")
                .header("Connection", "close");

            for (k, v) in extra_headers {
                req_builder = req_builder.header(*k, *v);
            }

            let req = req_builder
                .body(Empty::<Bytes>::new())
                .map_err(|e| e.to_string())?;

            let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();

            if matches!(status, 301 | 302 | 303 | 307 | 308) && hop < 5 {
                if let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) {
                    if let Ok(next) = url.join(loc) {
                        conn_task.abort();
                        current = next.to_string();
                        continue;
                    }
                }
            }

            let mut hdrs = HashMap::new();
            for (k, v) in resp.headers() {
                if let Ok(vs) = v.to_str() {
                    hdrs.insert(k.as_str().to_lowercase(), vs.to_string());
                }
            }

            let mut buf = Vec::new();
            let mut truncated = false;
            let mut body = resp.into_body();
            while let Some(frame_res) = body.frame().await {
                if cancel.is_cancelled() {
                    conn_task.abort();
                    return Err("aborted".to_string());
                }
                match frame_res {
                    Ok(frame) => {
                        if let Some(chunk) = frame.data_ref() {
                            if buf.len() < max_bytes {
                                let take = (max_bytes - buf.len()).min(chunk.len());
                                buf.extend_from_slice(&chunk[..take]);
                                if take < chunk.len() {
                                    truncated = true;
                                    break;
                                }
                            } else {
                                truncated = true;
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        if buf.is_empty() {
                            conn_task.abort();
                            return Err(e.to_string());
                        }
                        break;
                    }
                }
            }
            conn_task.abort();
            return Ok((
                status,
                hdrs,
                String::from_utf8_lossy(&buf).into_owned(),
                current,
                truncated,
            ));
        }
        Err("too many redirects".to_string())
    };

    tokio::select! {
        _ = cancel.cancelled() => {
            result.error = Some("aborted".to_string());
        }
        res = tokio::time::timeout(Duration::from_millis(timeout_ms), fut) => {
            match res {
                Ok(Ok((status, headers, body, final_url, truncated))) => {
                    result.status = status;
                    result.headers = headers;
                    result.body = body;
                    result.final_url = final_url;
                    result.truncated = truncated;
                    result.ok = status > 0 && status < 400;
                }
                Ok(Err(e)) => result.error = Some(e),
                Err(_) => result.error = Some("timeout".to_string()),
            }
        }
    }

    result.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    result
}
