#![allow(deprecated)]
// Zero-OpenSSL HTTP CONNECT tunneling client on top of tokio + rustls + hyper.
// Each request targets one mihomo listener port bound to exactly one proxy node.
use bytes::Bytes;
use futures::stream;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use hyper::body::Frame;
use hyper::client::conn::http1;
use hyper::{Method, Request, Uri};
use hyper_util::rt::TokioIo;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};
use url::Url;

mod sampler;
pub(crate) use sampler::sampled_download_multi;
use sampler::Meter;

const MAX_HEADER_BUF: usize = 256 * 1024;
const DEFAULT_UA: &str = concat!("clash-nodepilot/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunnelErrorKind {
    None,
    ProxyLayer,
    Tls,
    Timeout,
    Http,
    Aborted,
    Other,
}

#[derive(Debug, Clone)]
struct TunnelErr {
    kind: TunnelErrorKind,
    message: String,
}

impl TunnelErr {
    fn new(kind: TunnelErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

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
) -> Result<TunnelStream, TunnelErr> {
    let connect_fut = async move {
        let mut sock = TcpStream::connect(("127.0.0.1", proxy_port))
            .await
            .map_err(|e| {
                TunnelErr::new(
                    TunnelErrorKind::ProxyLayer,
                    format!("代理端口连接失败: {}", e),
                )
            })?;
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
        sock.write_all(req.as_bytes()).await.map_err(|e| {
            TunnelErr::new(
                TunnelErrorKind::ProxyLayer,
                format!("CONNECT 写入失败: {}", e),
            )
        })?;

        let mut head = Vec::with_capacity(512);
        let mut tmp = [0u8; 1024];
        let header_end = loop {
            let n = sock.read(&mut tmp).await.map_err(|e| {
                TunnelErr::new(
                    TunnelErrorKind::ProxyLayer,
                    format!("CONNECT 读取失败: {}", e),
                )
            })?;
            if n == 0 {
                return Err(TunnelErr::new(
                    TunnelErrorKind::ProxyLayer,
                    "CONNECT 连接意外关闭",
                ));
            }
            head.extend_from_slice(&tmp[..n]);
            if let Some(idx) = find_header_end(&head) {
                break idx;
            }
            if head.len() > 65_536 {
                return Err(TunnelErr::new(
                    TunnelErrorKind::ProxyLayer,
                    "CONNECT header too large",
                ));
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
            return Err(TunnelErr::new(
                TunnelErrorKind::ProxyLayer,
                format!("CONNECT rejected ({})", code),
            ));
        }

        let leftover = head[header_end + 4..].to_vec();
        let prefixed = PrefixedStream::new(sock, leftover);

        if !is_https {
            return Ok(TunnelStream::Plain(prefixed));
        }

        let server_name = ServerName::try_from(target_host.to_string()).map_err(|_| {
            TunnelErr::new(
                TunnelErrorKind::Tls,
                format!("无效 TLS 主机名: {}", target_host),
            )
        })?;
        let tls = tls_connector(verify_tls)
            .connect(server_name, prefixed)
            .await
            .map_err(|e| TunnelErr::new(TunnelErrorKind::Tls, format!("TLS 握手失败: {}", e)))?;
        Ok(TunnelStream::Tls(Box::new(tls)))
    };

    tokio::time::timeout(connect_timeout, connect_fut)
        .await
        .map_err(|_| TunnelErr::new(TunnelErrorKind::ProxyLayer, "CONNECT timeout"))?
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

/// Merge default headers with caller-supplied headers case-insensitively so
/// caller headers cleanly override defaults without sending duplicates.
fn merge_headers<'a>(
    defaults: &[(&'a str, &'a str)],
    overrides: &[(&'a str, &'a str)],
) -> Vec<(&'a str, &'a str)> {
    let mut out: Vec<(&'a str, &'a str)> = Vec::with_capacity(defaults.len() + overrides.len());
    for &(dk, dv) in defaults {
        if !overrides.iter().any(|(ok, _)| ok.eq_ignore_ascii_case(dk)) {
            out.push((dk, dv));
        }
    }
    for &(ok, ov) in overrides {
        out.push((ok, ov));
    }
    out
}

#[derive(Debug, Clone)]
pub struct DownloadResult {
    pub ok: bool,
    pub status: u16,
    pub bytes: u64,
    /// Bytes from successful streams only, used as the throughput numerator.
    pub sample_bytes: u64,
    pub ttfb_ms: Option<f64>,
    pub total_ms: f64,
    pub transfer_ms: f64,
    pub error: Option<String>,
    pub error_kind: TunnelErrorKind,
    pub aborted: bool,
}

impl DownloadResult {
    fn empty() -> Self {
        Self {
            ok: false,
            status: 0,
            bytes: 0,
            sample_bytes: 0,
            ttfb_ms: None,
            total_ms: 0.0,
            transfer_ms: 0.0,
            error: None,
            error_kind: TunnelErrorKind::None,
            aborted: false,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn timed_download(
    url_str: &str,
    port: u16,
    timeout_ms: u64,
    max_bytes: Option<u64>,
    max_ms: Option<u64>,
    headers: &[(&str, &str)],
    cancel: &CancellationToken,
) -> DownloadResult {
    timed_download_with_opts(
        url_str, port, timeout_ms, max_bytes, max_ms, headers, true, cancel,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn timed_download_with_opts(
    url_str: &str,
    port: u16,
    timeout_ms: u64,
    max_bytes: Option<u64>,
    max_ms: Option<u64>,
    headers: &[(&str, &str)],
    verify_tls: bool,
    cancel: &CancellationToken,
) -> DownloadResult {
    download_stream(
        url_str, port, timeout_ms, max_bytes, max_ms, headers, verify_tls, cancel, None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn download_stream(
    url_str: &str,
    port: u16,
    timeout_ms: u64,
    max_bytes: Option<u64>,
    max_ms: Option<u64>,
    headers: &[(&str, &str)],
    verify_tls: bool,
    cancel: &CancellationToken,
    meter: Option<(&Meter, usize)>,
) -> DownloadResult {
    if max_bytes == Some(0) {
        return DownloadResult::empty();
    }
    let started = Instant::now();
    // Single shared deadline across all redirect hops so total time never balloons to 6 * timeout_ms.
    let Some(overall_deadline) = started.checked_add(Duration::from_millis(timeout_ms)) else {
        let mut r = DownloadResult::empty();
        r.error = Some("下载超时时间超出范围".into());
        r.error_kind = TunnelErrorKind::Other;
        return r;
    };
    let mut current_url = url_str.to_string();

    for hop in 0..=5 {
        if cancel.is_cancelled() {
            let mut r = DownloadResult::empty();
            r.aborted = true;
            r.error_kind = TunnelErrorKind::Aborted;
            r.total_ms = started.elapsed().as_secs_f64() * 1000.0;
            return r;
        }
        let Some(remaining) = overall_deadline.checked_duration_since(Instant::now()) else {
            let mut r = DownloadResult::empty();
            r.error = Some("timeout".to_string());
            r.error_kind = TunnelErrorKind::Timeout;
            r.total_ms = started.elapsed().as_secs_f64() * 1000.0;
            return r;
        };

        // This counter outlives the per-hop future, including on timeout/cancellation.
        let mut received = 0;
        let fut = timed_download_once(
            &current_url,
            port,
            remaining,
            max_bytes,
            max_ms,
            headers,
            verify_tls,
            cancel,
            started,
            &mut received,
            meter,
        );

        let outcome = tokio::select! {
            _ = cancel.cancelled() => None,
            res = tokio::time::timeout(remaining, fut) => res.ok(),
        };
        let Some(outcome) = outcome else {
            let mut r = DownloadResult::empty();
            r.bytes = received;
            r.aborted = cancel.is_cancelled();
            r.error_kind = if r.aborted {
                TunnelErrorKind::Aborted
            } else {
                TunnelErrorKind::Timeout
            };
            r.error = Some(
                if r.aborted {
                    "已取消"
                } else {
                    "下载超时"
                }
                .into(),
            );
            r.total_ms = started.elapsed().as_secs_f64() * 1000.0;
            return r;
        };

        match outcome {
            DownloadStep::Done(r) => return r,
            DownloadStep::Redirect(next) => {
                if hop == 5 {
                    let mut r = DownloadResult::empty();
                    r.error = Some("too many redirects".to_string());
                    r.error_kind = TunnelErrorKind::Http;
                    r.total_ms = started.elapsed().as_secs_f64() * 1000.0;
                    return r;
                }
                current_url = next;
            }
        }
    }
    DownloadResult::empty()
}

/// Run `streams` concurrent HTTP download streams against the same node port
/// to saturate high-latency long-fat-network (LFN) pipes cleanly.
#[allow(clippy::too_many_arguments)]
pub async fn timed_download_multi(
    url_str: &str,
    port: u16,
    streams: usize,
    timeout_ms: u64,
    max_bytes_total: Option<u64>,
    max_ms: Option<u64>,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> DownloadResult {
    sampled_download_multi(
        url_str,
        port,
        streams,
        timeout_ms,
        max_bytes_total,
        max_ms,
        verify_tls,
        cancel,
        0,
        |_| {},
    )
    .await
    .outcome
}

/// Split one reservation exactly, reducing the connection count for tiny budgets.
fn stream_limits(streams: usize, bytes: Option<u64>) -> Vec<Option<u64>> {
    let mut n = streams.clamp(1, 6) as u64;
    let Some(bytes) = bytes else {
        return vec![None; n as usize];
    };
    n = n.min((bytes / (1024 * 1024)).max(1));
    (0..n)
        .map(|i| Some(bytes / n + u64::from(i < bytes % n)))
        .collect()
}

enum DownloadStep {
    Done(DownloadResult),
    Redirect(String),
}

#[allow(clippy::too_many_arguments)]
async fn timed_download_once(
    url_str: &str,
    port: u16,
    remaining_budget: Duration,
    max_bytes: Option<u64>,
    max_ms: Option<u64>,
    headers: &[(&str, &str)],
    verify_tls: bool,
    cancel: &CancellationToken,
    started: Instant,
    received: &mut u64,
    meter: Option<(&Meter, usize)>,
) -> DownloadStep {
    let mut result = DownloadResult::empty();
    let Ok(url) = Url::parse(url_str) else {
        result.error = Some("bad url".to_string());
        result.error_kind = TunnelErrorKind::Other;
        return DownloadStep::Done(result);
    };
    let is_https = url.scheme().eq_ignore_ascii_case("https");
    let Some(host) = url.host_str() else {
        result.error = Some("missing host".to_string());
        result.error_kind = TunnelErrorKind::Other;
        return DownloadStep::Done(result);
    };
    let target_port = url
        .port_or_known_default()
        .unwrap_or(if is_https { 443 } else { 80 });

    let stream = match connect_tunnel(
        port,
        host,
        target_port,
        is_https,
        verify_tls,
        remaining_budget.min(Duration::from_secs(10)),
    )
    .await
    {
        Ok(s) => s,
        Err(e) => {
            result.error = Some(e.message);
            result.error_kind = e.kind;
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
            result.error_kind = TunnelErrorKind::Http;
            result.total_ms = started.elapsed().as_secs_f64() * 1000.0;
            return DownloadStep::Done(result);
        }
    };

    let conn_task = AbortOnDropHandle::new(tokio::spawn(conn));

    let pq = path_and_query_for(&url);
    let Ok(uri) = pq.parse::<Uri>() else {
        conn_task.abort();
        result.error = Some("bad uri".to_string());
        result.error_kind = TunnelErrorKind::Other;
        return DownloadStep::Done(result);
    };

    let host_hdr = host_header_for(&url);
    let defaults = [
        ("Host", host_hdr.as_str()),
        ("User-Agent", DEFAULT_UA),
        ("Connection", "close"),
    ];
    let merged = merge_headers(&defaults, headers);

    let mut req_builder = Request::builder().method(Method::GET).uri(uri);
    for (k, v) in merged {
        req_builder = req_builder.header(k, v);
    }

    // Ask compliant servers to stop at the allocation. A server may ignore
    // Range, so enforce the allowance locally as well.
    if let Some(limit) = max_bytes {
        if limit > 0
            && !headers
                .iter()
                .any(|(key, _)| key.eq_ignore_ascii_case("range"))
        {
            req_builder = req_builder.header("Range", format!("bytes=0-{}", limit - 1));
        }
    }

    let req = match req_builder.body(Empty::<Bytes>::new()) {
        Ok(r) => r,
        Err(e) => {
            conn_task.abort();
            result.error = Some(e.to_string());
            result.error_kind = TunnelErrorKind::Other;
            return DownloadStep::Done(result);
        }
    };

    let resp = match sender.send_request(req).await {
        Ok(r) => r,
        Err(e) => {
            conn_task.abort();
            result.error = Some(e.to_string());
            result.error_kind = TunnelErrorKind::Http;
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
    let header_ms = started.elapsed().as_secs_f64() * 1000.0;
    result.ttfb_ms = Some(header_ms);
    let first_byte_at = Instant::now();

    if !(200..300).contains(&status) {
        conn_task.abort();
        result.error = Some(format!("HTTP {}", status));
        result.error_kind = TunnelErrorKind::Http;
        result.total_ms = started.elapsed().as_secs_f64() * 1000.0;
        return DownloadStep::Done(result);
    }

    let mut body = resp.into_body();
    let elapsed_limit = Duration::from_millis(max_ms.unwrap_or(u64::MAX)).min(remaining_budget);
    let window = match meter {
        Some((shared, _)) if max_ms.is_some() => shared.window(elapsed_limit),
        _ => tokio::time::sleep(elapsed_limit),
    };
    tokio::pin!(window);
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                result.aborted = true;
                result.error_kind = TunnelErrorKind::Aborted;
                break;
            }
            _ = &mut window, if max_ms.is_some() => {
                if result.bytes == 0 {
                    result.error = Some("下载窗口内未收到数据".into());
                    result.error_kind = TunnelErrorKind::Timeout;
                }
                break;
            }
            frame = body.frame() => frame,
        };
        match next {
            Some(Ok(frame)) => {
                if let Some(chunk) = frame.data_ref() {
                    // This is the accepted HTTP payload, not a wire-level meter.
                    let remaining = max_bytes.unwrap_or(u64::MAX) - result.bytes;
                    let accepted = remaining.min(chunk.len() as u64);
                    if let Some((meter, stream)) = meter {
                        meter.record(stream, accepted);
                    }
                    result.bytes += accepted;
                    *received = result.bytes;
                    if Some(result.bytes) == max_bytes {
                        break;
                    }
                }
            }
            Some(Err(e)) => {
                result.error = Some(e.to_string());
                result.error_kind = TunnelErrorKind::Http;
                break;
            }
            None => break,
        }
    }

    conn_task.abort();
    result.total_ms = started.elapsed().as_secs_f64() * 1000.0;
    result.transfer_ms = first_byte_at.elapsed().as_secs_f64() * 1000.0;
    result.ok = !result.aborted && result.error.is_none();
    if result.ok {
        result.sample_bytes = result.bytes;
    }
    DownloadStep::Done(result)
}

#[derive(Debug, Clone)]
pub struct LatencyProbeResult {
    pub samples: Vec<f64>,
    pub failures: usize,
    pub rounds: usize,
}

#[allow(dead_code)]
pub async fn probe_latency(
    port: u16,
    url: &str,
    rounds: usize,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> LatencyProbeResult {
    probe_latency_opts(port, url, rounds, timeout_ms, true, true, true, cancel).await
}

/// Configurable latency probe with optional warmup, retry, and fast-fail on dead nodes.
/// Warmup failures are strictly discarded and never count toward `consecutive_failures`.
#[allow(clippy::too_many_arguments)]
pub async fn probe_latency_opts(
    port: u16,
    url: &str,
    rounds: usize,
    timeout_ms: u64,
    warmup: bool,
    retry_on_fail: bool,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> LatencyProbeResult {
    let gap = Duration::from_millis(if retry_on_fail { 50 } else { 20 });
    let mut samples = Vec::with_capacity(rounds);
    let mut failures = 0usize;
    let mut consecutive_failures = 0usize;
    let mut executed_rounds = 0usize;

    let range_hdr = [("Range", "bytes=0-1023")];
    let is_good = |res: &DownloadResult| {
        !res.aborted && res.ttfb_ms.is_some() && (200..300).contains(&res.status)
    };

    // Optional warmup (completely discarded — does not affect consecutive_failures)
    if warmup && !cancel.is_cancelled() {
        let w = timed_download_with_opts(
            url,
            port,
            timeout_ms.min(3000),
            Some(2048),
            Some(timeout_ms.min(3000)),
            &range_hdr,
            verify_tls,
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
        let mut r = timed_download_with_opts(
            url,
            port,
            timeout_ms,
            Some(2048),
            Some(timeout_ms),
            &range_hdr,
            verify_tls,
            cancel,
        )
        .await;

        if retry_on_fail && !r.aborted && !is_good(&r) && consecutive_failures < 2 {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(gap * 2) => {}
            }
            let retry = timed_download_with_opts(
                url,
                port,
                timeout_ms.min(3000),
                Some(2048),
                Some(timeout_ms.min(3000)),
                &range_hdr,
                verify_tls,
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
            if (200..300).contains(&r.status) {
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

    let final_rounds = executed_rounds.max(if samples.is_empty() && failures > 0 {
        1
    } else {
        0
    });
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
    pub transfer_ms: f64,
    pub error: Option<String>,
    pub error_kind: TunnelErrorKind,
    pub aborted: bool,
}

#[allow(dead_code)]
pub async fn timed_upload(
    url_str: &str,
    port: u16,
    total_bytes: u64,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> UploadResult {
    timed_upload_with_opts(url_str, port, total_bytes, None, timeout_ms, true, cancel).await
}

/// Count request body bytes handed to HTTP. A successful server response is
/// required for a speed sample; an interrupted transfer still costs budget.
#[allow(clippy::too_many_arguments)]
pub async fn timed_upload_with_opts(
    url_str: &str,
    port: u16,
    total_bytes: u64,
    max_ms: Option<u64>,
    timeout_ms: u64,
    verify_tls: bool,
    cancel: &CancellationToken,
) -> UploadResult {
    let started = Instant::now();
    let sent_counter = Arc::new(AtomicU64::new(0));
    let transfer_start_slot: Arc<OnceLock<Instant>> = Arc::new(OnceLock::new());

    let mut result = UploadResult {
        ok: false,
        status: 0,
        bytes: 0,
        total_ms: 0.0,
        transfer_ms: 0.0,
        error: None,
        error_kind: TunnelErrorKind::None,
        aborted: false,
    };

    let sent_bg = Arc::clone(&sent_counter);
    let tstart_bg = Arc::clone(&transfer_start_slot);
    let max_dur = max_ms.map(Duration::from_millis);
    let cancel_stream = cancel.clone();

    let fut = async move {
        let url =
            Url::parse(url_str).map_err(|_| TunnelErr::new(TunnelErrorKind::Other, "bad url"))?;
        let is_https = url.scheme().eq_ignore_ascii_case("https");
        let host = url
            .host_str()
            .ok_or_else(|| TunnelErr::new(TunnelErrorKind::Other, "missing host"))?;
        let target_port = url
            .port_or_known_default()
            .unwrap_or(if is_https { 443 } else { 80 });

        let stream = connect_tunnel(
            port,
            host,
            target_port,
            is_https,
            verify_tls,
            Duration::from_millis(timeout_ms.min(10_000)),
        )
        .await?;

        let (mut sender, conn) = http1::Builder::new()
            .max_buf_size(MAX_HEADER_BUF)
            .handshake(TokioIo::new(stream))
            .await
            .map_err(|e| TunnelErr::new(TunnelErrorKind::Http, format!("HTTP handshake: {}", e)))?;

        let conn_task = AbortOnDropHandle::new(tokio::spawn(conn));

        let chunk_size = 64 * 1024usize;
        let chunk = Bytes::from(vec![b'a'; chunk_size]);
        let upload_started = Instant::now();
        let _ = tstart_bg.set(upload_started);

        // Use chunked transfer encoding (no fixed Content-Length) when `max_ms` is set
        // so early-stopping cleanly terminates the HTTP/1.1 request body and lets the server respond.
        let body_stream = stream::unfold(
            (
                total_bytes,
                chunk,
                sent_bg,
                max_dur,
                upload_started,
                cancel_stream,
            ),
            |(rem, buf, counter, limit_d, t0, c)| async move {
                if rem == 0 || c.is_cancelled() {
                    return None;
                }
                if let Some(d) = limit_d {
                    if t0.elapsed() >= d {
                        return None;
                    }
                }
                let n = rem.min(buf.len() as u64) as usize;
                let slice = buf.slice(0..n);
                counter.fetch_add(n as u64, Ordering::Relaxed);
                Some((
                    Ok::<Frame<Bytes>, std::io::Error>(Frame::data(slice)),
                    (rem - n as u64, buf, counter, limit_d, t0, c),
                ))
            },
        );

        let pq = path_and_query_for(&url);
        let uri: Uri = pq
            .parse()
            .map_err(|_| TunnelErr::new(TunnelErrorKind::Other, "bad uri"))?;

        let mut req_builder = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header("Host", host_header_for(&url))
            .header("User-Agent", DEFAULT_UA)
            .header("Content-Type", "application/octet-stream")
            .header("Connection", "close");
        if max_dur.is_none() {
            req_builder = req_builder.header("Content-Length", total_bytes.to_string());
        }

        let req = req_builder
            .body(StreamBody::new(body_stream))
            .map_err(|e| TunnelErr::new(TunnelErrorKind::Other, e.to_string()))?;

        let resp = sender
            .send_request(req)
            .await
            .map_err(|e| TunnelErr::new(TunnelErrorKind::Http, e.to_string()))?;
        let status = resp.status().as_u16();
        drop(resp);
        conn_task.abort();
        Ok::<u16, TunnelErr>(status)
    };

    tokio::select! {
        _ = cancel.cancelled() => {
            result.aborted = true;
            result.error_kind = TunnelErrorKind::Aborted;
        }
        res = tokio::time::timeout(Duration::from_millis(timeout_ms), fut) => {
            match res {
                Ok(Ok(status)) => {
                    result.status = status;
                    result.ok = (200..300).contains(&status);
                    if !result.ok {
                        result.error = Some(format!("HTTP {}", status));
                        result.error_kind = TunnelErrorKind::Http;
                    }
                }
                Ok(Err(e)) => {
                    result.error = Some(e.message);
                    result.error_kind = e.kind;
                }
                Err(_) => {
                    result.error = Some("上传超时".to_string());
                    result.error_kind = TunnelErrorKind::Timeout;
                }
            }
        }
    }

    result.bytes = sent_counter.load(Ordering::Relaxed);
    result.ok &= result.bytes > 0;
    result.total_ms = started.elapsed().as_secs_f64() * 1000.0;
    result.transfer_ms = transfer_start_slot
        .get()
        .map(|t| t.elapsed().as_secs_f64() * 1000.0)
        .unwrap_or(result.total_ms);
    result
}

#[derive(Debug, Clone)]
pub struct FetchTextResult {
    pub ok: bool,
    pub status: u16,
    pub body: String,
    pub headers: HashMap<String, Vec<String>>,
    pub final_url: String,
    pub error: Option<String>,
    pub error_kind: TunnelErrorKind,
    pub elapsed_ms: f64,
    pub truncated: bool,
}

impl FetchTextResult {
    #[allow(dead_code)]
    pub fn first_header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .and_then(|v| v.first())
            .map(String::as_str)
    }
}

/// Fetch a bounded text response through a per-node listener (GET, TLS verified by default).
pub async fn fetch_text(
    url_str: &str,
    port: u16,
    timeout_ms: u64,
    max_bytes: usize,
    extra_headers: &[(&str, &str)],
    cancel: &CancellationToken,
) -> FetchTextResult {
    fetch_request_with_opts(
        Method::GET,
        url_str,
        port,
        timeout_ms,
        max_bytes,
        extra_headers,
        None,
        true,
        cancel,
    )
    .await
}

/// General HTTP/1.1 request helper (GET/POST/HEAD) through a per-node listener with
/// case-insensitive header deduplication, multi-value response headers, and TLS verification.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_request_with_opts(
    method: Method,
    url_str: &str,
    port: u16,
    timeout_ms: u64,
    max_bytes: usize,
    extra_headers: &[(&str, &str)],
    body_bytes: Option<Vec<u8>>,
    verify_tls: bool,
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
        error_kind: TunnelErrorKind::None,
        elapsed_ms: 0.0,
        truncated: false,
    };

    if cancel.is_cancelled() {
        result.error = Some("aborted".to_string());
        result.error_kind = TunnelErrorKind::Aborted;
        return result;
    }

    let fut = async {
        let mut current = url_str.to_string();
        let mut cur_method = method;
        let mut cur_body = body_bytes;

        for hop in 0..=5 {
            let url = Url::parse(&current)
                .map_err(|_| TunnelErr::new(TunnelErrorKind::Other, "bad url"))?;
            let is_https = url.scheme().eq_ignore_ascii_case("https");
            let host = url
                .host_str()
                .ok_or_else(|| TunnelErr::new(TunnelErrorKind::Other, "missing host"))?;
            let target_port =
                url.port_or_known_default()
                    .unwrap_or(if is_https { 443 } else { 80 });

            let stream = connect_tunnel(
                port,
                host,
                target_port,
                is_https,
                verify_tls,
                Duration::from_millis(timeout_ms.min(10_000)),
            )
            .await?;

            let (mut sender, conn) = http1::Builder::new()
                .max_buf_size(MAX_HEADER_BUF)
                .handshake(TokioIo::new(stream))
                .await
                .map_err(|e| {
                    TunnelErr::new(TunnelErrorKind::Http, format!("HTTP handshake: {}", e))
                })?;

            let conn_task = AbortOnDropHandle::new(tokio::spawn(conn));

            let pq = path_and_query_for(&url);
            let uri: Uri = pq
                .parse()
                .map_err(|_| TunnelErr::new(TunnelErrorKind::Other, "bad uri"))?;

            let host_hdr = host_header_for(&url);
            let defaults = [
                ("Host", host_hdr.as_str()),
                (
                    "User-Agent",
                    concat!(
                        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) clash-nodepilot/",
                        env!("CARGO_PKG_VERSION")
                    ),
                ),
                ("Accept-Language", "en-US,en;q=0.9"),
                ("Accept-Encoding", "identity"),
                ("Connection", "close"),
            ];
            let merged = merge_headers(&defaults, extra_headers);

            let mut req_builder = Request::builder().method(cur_method.clone()).uri(uri);
            for (k, v) in merged {
                req_builder = req_builder.header(k, v);
            }
            let payload = cur_body.clone().unwrap_or_default();
            if !payload.is_empty() {
                req_builder = req_builder.header("Content-Length", payload.len().to_string());
            }

            let req = req_builder
                .body(Full::new(Bytes::from(payload)))
                .map_err(|e| TunnelErr::new(TunnelErrorKind::Other, e.to_string()))?;

            let resp = sender
                .send_request(req)
                .await
                .map_err(|e| TunnelErr::new(TunnelErrorKind::Http, e.to_string()))?;
            let status = resp.status().as_u16();

            if matches!(status, 301 | 302 | 303 | 307 | 308) && hop < 5 {
                if let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) {
                    if let Ok(next) = url.join(loc) {
                        conn_task.abort();
                        current = next.to_string();
                        if matches!(status, 301..=303) {
                            cur_method = Method::GET;
                            cur_body = None;
                        }
                        continue;
                    }
                }
            }

            let mut hdrs: HashMap<String, Vec<String>> = HashMap::new();
            for (k, v) in resp.headers() {
                if let Ok(vs) = v.to_str() {
                    hdrs.entry(k.as_str().to_lowercase())
                        .or_default()
                        .push(vs.to_string());
                }
            }

            let mut buf = Vec::new();
            let mut truncated = false;
            let mut body = resp.into_body();
            while let Some(frame_res) = body.frame().await {
                if cancel.is_cancelled() {
                    conn_task.abort();
                    return Err(TunnelErr::new(TunnelErrorKind::Aborted, "aborted"));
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
                            return Err(TunnelErr::new(TunnelErrorKind::Http, e.to_string()));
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
        Err(TunnelErr::new(TunnelErrorKind::Http, "too many redirects"))
    };

    tokio::select! {
        _ = cancel.cancelled() => {
            result.error = Some("aborted".to_string());
            result.error_kind = TunnelErrorKind::Aborted;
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
                Ok(Err(e)) => {
                    result.error = Some(e.message);
                    result.error_kind = e.kind;
                }
                Err(_) => {
                    result.error = Some("timeout".to_string());
                    result.error_kind = TunnelErrorKind::Timeout;
                }
            }
        }
    }

    result.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    // Scripted local CONNECT exchanges. No DNS lookup or external traffic.
    async fn fixture(
        responses: Vec<(&'static [u8], usize)>,
    ) -> (u16, tokio::task::JoinHandle<String>) {
        fixture_with_pause(responses, None).await
    }

    async fn fixture_with_pause(
        responses: Vec<(&'static [u8], usize)>,
        pause: Option<CancellationToken>,
    ) -> (u16, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncBufReadExt, BufReader};
        async fn headers(stream: &mut BufReader<TcpStream>) -> String {
            let mut text = String::new();
            while !text.ends_with("\r\n\r\n") {
                assert_ne!(stream.read_line(&mut text).await.unwrap(), 0);
            }
            text
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let mut requests = String::new();
            for (response, read_body) in responses {
                let mut stream = BufReader::new(listener.accept().await.unwrap().0);
                assert!(headers(&mut stream).await.starts_with("CONNECT "));
                stream
                    .get_mut()
                    .write_all(b"HTTP/1.1 200 OK\r\n\r\n")
                    .await
                    .unwrap();
                let request = headers(&mut stream).await;
                stream.read_exact(&mut vec![0u8; read_body]).await.unwrap();
                stream.get_mut().write_all(response).await.unwrap();
                if let Some(token) = &pause {
                    token.cancelled().await;
                }
                requests.push_str(&request.to_lowercase());
            }
            requests
        });
        (port, task)
    }

    #[tokio::test]
    async fn range_limit_survives_a_server_ignoring_range() {
        let (port, task) = fixture(vec![(
            b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nabcdef",
            0,
        )])
        .await;
        let result = timed_download_multi(
            "http://local.invalid/",
            port,
            6,
            2500,
            Some(3),
            None,
            true,
            &CancellationToken::new(),
        )
        .await;
        assert!(result.ok);
        assert_eq!(result.sample_bytes, 3);
        assert_eq!(result.bytes, 3);
        assert!(task.await.unwrap().contains("range: bytes=0-2"));
    }

    #[tokio::test]
    async fn interrupted_response_costs_bytes_but_is_not_a_speed_sample() {
        let (port, task) = fixture(vec![(
            b"HTTP/1.1 200 OK\r\nContent-Length: 30\r\n\r\nabc",
            0,
        )])
        .await;
        let result = timed_download_multi(
            "http://local.invalid/",
            port,
            1,
            2500,
            Some(50),
            None,
            true,
            &CancellationToken::new(),
        )
        .await;
        task.await.unwrap();
        assert!(!result.ok);
        assert_eq!(result.sample_bytes, 0);
        assert_eq!(result.bytes, 3);
    }

    #[tokio::test]
    async fn cancellation_during_warmup_keeps_traffic_and_discards_the_sample() {
        let cancel = CancellationToken::new();
        let (port, task) = fixture_with_pause(
            vec![(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\nabc", 0)],
            Some(cancel.clone()),
        )
        .await;
        let source = sampled_download_multi(
            "http://local.invalid/",
            port,
            1,
            3000,
            Some(20),
            Some(2500),
            true,
            &cancel,
            1500,
            |update| {
                if update.bytes > 0 {
                    assert_eq!(update.warmup_bytes, 3);
                    assert!(update.curve_bps.is_empty());
                    cancel.cancel();
                }
            },
        )
        .await;
        assert!(source.outcome.aborted);
        assert_eq!(source.outcome.bytes, 3);
        assert_eq!(source.warmup_bytes, 3);
        assert!(source.curve_bps.is_empty());
        assert!(source.bps.is_none());
        task.await.unwrap();
    }

    #[tokio::test]
    async fn rejected_upload_reports_consumed_body() {
        let (port, task) = fixture(vec![(
            b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n",
            1517,
        )])
        .await;
        let result = timed_upload(
            "http://local.invalid/",
            port,
            1517,
            2500,
            &CancellationToken::new(),
        )
        .await;
        assert!(task.await.unwrap().contains("content-length: 1517"));
        assert!(!result.ok);
        assert_eq!(result.status, 503);
        assert_eq!(result.bytes, 1517);
    }

    async fn run_one(port: u16) -> crate::core::engine::TestSnapshot {
        run_fixture(port, crate::core::engine::SpeedTestEngine::new(), false).await
    }

    async fn run_fixture(
        port: u16,
        engine: crate::core::engine::SpeedTestEngine,
        compare_native: bool,
    ) -> crate::core::engine::TestSnapshot {
        use crate::core::engine::SpeedTestConfig;
        use crate::core::subscription::ProxyEntry;
        let node = ProxyEntry {
            name: "sample".into(),
            proxy_type: "http".into(),
            server: "127.0.0.1".into(),
            port,
            origin: "fixture".into(),
            raw: Default::default(),
        };
        let config = SpeedTestConfig {
            latency_rounds: 1,
            compare_native,
            latency_warmup: false,
            latency_retry: false,
            latency_url: "http://latency.invalid/".into(),
            download_url: "http://download.invalid/".into(),
            upload_url: "http://upload.invalid/".into(),
            upload_enabled: true,
            upload_bytes: 1024,
            download_fallback: false,
            download_max_bytes: 64,
            total_traffic_cap_bytes: 7,
            ..Default::default()
        };
        engine
            .run(
                vec![node],
                HashMap::from([("sample".into(), port)]),
                config,
                CancellationToken::new(),
                |_| {},
            )
            .await
    }

    #[tokio::test]
    async fn native_delay_is_diagnostic_even_when_http_probe_failed() {
        use crate::core::engine::SpeedTestEngine;
        use crate::core::manager::{NativeProbe, StartedCore};
        use tokio::io::{AsyncBufReadExt, BufReader};
        let (port, task) = fixture(vec![(
            b"HTTP/1.1 502 Error\r\nContent-Length: 0\r\n\r\n",
            0,
        )])
        .await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = NativeProbe::new(&StartedCore {
            port_map: HashMap::from([("sample".into(), port)]),
            api_port: listener.local_addr().unwrap().port(),
            api_secret: "fixture".into(),
            mixed_port: 0,
        })
        .unwrap();
        let server = tokio::spawn(async move {
            let mut stream = BufReader::new(listener.accept().await.unwrap().0);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(stream.read_line(&mut headers).await.unwrap(), 0);
            }
            assert!(headers.starts_with("GET /proxies/sample/delay?"));
            stream
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n{\"delay\":17}")
                .await
                .unwrap();
        });
        let snap = run_fixture(port, SpeedTestEngine::new().with_native(api), true).await;
        assert_eq!(snap.results[0].native_latency, Some(17));
        assert!(snap.results[0].native_error.is_none());
        assert!(snap.results[0].latency.is_none());
        assert_eq!(snap.usable, 0);
        task.await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn missing_native_controller_does_not_invalidate_http_results() {
        let (port, task) = fixture(vec![
            (b"HTTP/1.1 204 No Content\r\n\r\n", 0),
            (b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\n1234567", 0),
        ])
        .await;
        let snap = run_fixture(port, crate::core::engine::SpeedTestEngine::new(), true).await;
        task.await.unwrap();
        assert!(snap.results[0].native_error.is_some());
        assert!(snap.results[0].latency.is_some());
        assert_eq!(snap.usable, 1);
    }

    #[tokio::test]
    async fn latency_success_and_truncated_download_do_not_export() {
        use crate::core::engine::{apply_filters, ExportFilters};
        let (port, task) = fixture(vec![
            (b"HTTP/1.1 204 No Content\r\n\r\n", 0),
            (b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nabc", 0),
        ])
        .await;
        let snap = run_one(port).await;
        assert!(task.await.unwrap().contains("range: bytes=0-6"));
        assert_eq!(snap.total_bytes_used, 3);
        assert!(!snap.traffic_capped);
        assert_eq!(snap.usable, 0);
        assert!(snap.results[0].latency.is_some());
        assert!(snap.results[0].is_failed());
        assert!(snap.results[0].download_bps.is_none());
        assert!(apply_filters(&snap.results, &ExportFilters::default()).is_empty());
    }

    #[tokio::test]
    async fn upload_receives_only_unspent_download_budget() {
        let (port, task) = fixture(vec![
            (b"HTTP/1.1 204 No Content\r\n\r\n", 0),
            (b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nbody", 0),
            // Chunked framing wraps the three remaining payload bytes.
            (b"HTTP/1.1 204 No Content\r\n\r\n", 13),
        ])
        .await;
        let snap = run_one(port).await;
        assert!(task.await.unwrap().contains("transfer-encoding: chunked"));
        assert_eq!(snap.total_bytes_used, 7);
        assert!(snap.traffic_capped);
        assert_eq!(snap.usable, 1);
        assert_eq!(snap.results[0].download_bytes, 4);
        assert_eq!(snap.results[0].upload_bytes, 3);
        assert!(snap.results[0].upload_bps.is_some());
    }

    #[test]
    fn stream_allocation_is_exact() {
        for bytes in [1, 9, 1024, 1_048_576, 7_000_001, u64::MAX] {
            for requested in 1..=7 {
                let limits = stream_limits(requested, Some(bytes));
                assert!(limits.len() <= requested.min(6));
                assert_eq!(limits.into_iter().flatten().sum::<u64>(), bytes);
            }
        }
        assert_eq!(stream_limits(6, Some(3)), vec![Some(3)]);
        assert_eq!(stream_limits(3, None), vec![None; 3]);
    }

    #[test]
    fn test_merge_headers_deduplicates_case_insensitively() {
        let defaults = [
            ("User-Agent", "default-ua"),
            ("Accept-Language", "en-US"),
            ("Connection", "close"),
        ];
        let overrides = [("user-agent", "Chrome/130"), ("X-Custom", "1")];
        let merged = merge_headers(&defaults, &overrides);
        assert_eq!(
            merged
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
                .count(),
            1
        );
        assert!(merged.contains(&("user-agent", "Chrome/130")));
        assert!(merged.contains(&("Connection", "close")));
        assert!(merged.contains(&("X-Custom", "1")));
    }
}
