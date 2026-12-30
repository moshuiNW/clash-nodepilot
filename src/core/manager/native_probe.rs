//! Read Mihomo's own delay measurement for a node of this test run.
use super::StartedCore;
use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{
    client::conn::http1,
    header::{HeaderValue, AUTHORIZATION, CONNECTION, HOST},
    Request, StatusCode,
};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use std::{
    collections::HashSet,
    net::{Ipv4Addr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};
use tokio::net::TcpStream;
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};
use url::form_urlencoded;

#[derive(Clone)]
pub struct NativeProbe {
    address: SocketAddrV4,
    authorization: HeaderValue,
    names: Arc<HashSet<String>>,
}

#[derive(Deserialize)]
struct Measurement {
    delay: u64,
}

impl NativeProbe {
    pub fn new(core: &StartedCore) -> anyhow::Result<Self> {
        anyhow::ensure!(
            core.api_port != 0 && !core.api_secret.is_empty(),
            "内核控制接口未就绪"
        );
        let mut authorization = HeaderValue::from_str(&format!("Bearer {}", core.api_secret))
            .map_err(|_| anyhow::anyhow!("内核控制接口认证信息无效"))?;
        authorization.set_sensitive(true);
        Ok(Self {
            address: SocketAddrV4::new(Ipv4Addr::LOCALHOST, core.api_port),
            authorization,
            names: Arc::new(core.port_map.keys().cloned().collect()),
        })
    }

    pub async fn delay(
        &self,
        name: &str,
        url: &str,
        timeout_ms: u64,
        cancel: &CancellationToken,
    ) -> Result<u64, String> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err("已取消".into()),
            result = tokio::time::timeout(Duration::from_millis(timeout_ms), self.measure(name,url,timeout_ms)) =>
                result.unwrap_or(Err("内核延迟测试超时")).map_err(str::to_owned),
        }
    }

    async fn measure(&self, name: &str, url: &str, timeout_ms: u64) -> Result<u64, &'static str> {
        if !self.names.contains(name) || name.is_empty() {
            return Err("当前内核没有此节点");
        }
        if timeout_ms == 0 {
            return Err("内核延迟测试超时");
        }
        if !url::Url::parse(url)
            .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
        {
            return Err("延迟测试地址无效");
        }

        // Escape one UTF-8 path segment and encode the target separately.
        // A literal '+' must not be confused with a space in the node name.
        let segment = form_urlencoded::byte_serialize(name.as_bytes())
            .collect::<String>()
            .replace('+', "%20");
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("url", url)
            .append_pair("timeout", &timeout_ms.to_string())
            .finish();
        let request = Request::get(format!("/proxies/{segment}/delay?{query}"))
            .header(HOST, self.address.to_string())
            .header(AUTHORIZATION, self.authorization.clone())
            .header(CONNECTION, "close")
            .body(Empty::<Bytes>::new())
            .map_err(|_| "无法构建内核延迟请求")?;

        // Direct loopback socket, one request only: no HTTP_PROXY, no redirects.
        // Connection teardown is scoped to this future, including timeout/cancel.
        let stream = TcpStream::connect(self.address)
            .await
            .map_err(|_| "无法连接本机内核")?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| "内核控制接口连接失败")?;
        let _driver = AbortOnDropHandle::new(tokio::spawn(connection));
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| "内核延迟请求失败")?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err("内核控制接口认证失败"),
            StatusCode::NOT_FOUND => return Err("内核找不到此节点或不支持延迟检测"),
            StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => {
                return Err("内核延迟测试超时")
            }
            _ => return Err("内核延迟测试失败"),
        }
        let body = Limited::new(response.into_body(), 4096)
            .collect()
            .await
            .map_err(|_| "内核返回的延迟数据无效")?
            .to_bytes();
        let measurement: Measurement =
            serde_json::from_slice(&body).map_err(|_| "内核返回的延迟数据无效")?;
        if measurement.delay == 0 {
            return Err("内核未返回有效延迟");
        }
        Ok(measurement.delay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    const NAME: &str = "港 /+?#%2F";
    const URL: &str = "https://example.invalid/path?first=a+b&next=%2F";

    async fn fixture() -> (NativeProbe, TcpListener) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let probe = NativeProbe::new(&StartedCore {
            port_map: [(NAME.to_owned(), 42)].into(),
            api_port: listener.local_addr().unwrap().port(),
            api_secret: "test-only".into(),
            mixed_port: 0,
        })
        .unwrap();
        (probe, listener)
    }

    async fn receive(listener: &TcpListener) -> (String, TcpStream) {
        tokio::time::timeout(Duration::from_secs(3), async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let first = line.trim_end().to_owned();
            let mut authenticated = false;
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                if line.trim().is_empty() {
                    break;
                }
                if let Some((header, value)) = line.split_once(':') {
                    if header.eq_ignore_ascii_case("authorization") {
                        authenticated = value.trim() == "Bearer test-only";
                    }
                }
            }
            assert!(authenticated);
            (first, reader.into_inner())
        })
        .await
        .expect("local test server did not receive the request")
    }

    async fn respond(listener: &TcpListener, status: &str, body: &str) -> String {
        let (first, mut stream) = receive(listener).await;
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        first
    }

    #[tokio::test]
    async fn preserves_node_path_and_target_query() {
        let (probe, listener) = fixture().await;
        assert!(probe.authorization.is_sensitive());
        let cancel = CancellationToken::new();
        let (result, request) = tokio::join!(
            probe.delay(NAME, URL, 3000, &cancel),
            respond(&listener, "200 OK", r#"{"delay":37}"#),
        );
        assert_eq!(result.unwrap(), 37);
        let target = request
            .strip_prefix("GET ")
            .unwrap()
            .strip_suffix(" HTTP/1.1")
            .unwrap();
        let (path, query) = target.split_once('?').unwrap();
        assert_eq!(path, "/proxies/%E6%B8%AF%20%2F%2B%3F%23%252F/delay");
        let params = form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect::<Vec<_>>();
        assert_eq!(
            params,
            [
                ("url".into(), URL.into()),
                ("timeout".into(), "3000".into())
            ]
        );
    }

    #[tokio::test]
    async fn rejects_redirects_bad_data_and_zero_delay() {
        let (probe, listener) = fixture().await;
        let cancel = CancellationToken::new();
        let oversized = format!(r#"{{"delay":1,"ignored":"{}"}}"#, "x".repeat(4096));
        for (status, body, expected) in [
            (
                "302 Found\r\nLocation: /other",
                r#"{"delay":37}"#,
                "内核延迟测试失败",
            ),
            ("200 OK", "bad data", "内核返回的延迟数据无效"),
            ("200 OK", &oversized, "内核返回的延迟数据无效"),
            ("200 OK", r#"{"delay":0}"#, "内核未返回有效延迟"),
        ] {
            let (result, _) = tokio::join!(
                probe.delay(NAME, URL, 3000, &cancel),
                respond(&listener, status, body),
            );
            assert_eq!(result.unwrap_err(), expected);
        }
    }

    #[tokio::test]
    async fn cancels_in_flight_and_times_out_without_a_reply() {
        let (probe, listener) = fixture().await;
        let cancel = CancellationToken::new();
        let (result, _socket) = tokio::join!(probe.delay(NAME, URL, 3000, &cancel), async {
            let (_, socket) = receive(&listener).await;
            cancel.cancel();
            socket
        });
        assert_eq!(result.unwrap_err(), "已取消");
        assert_eq!(
            probe.delay(NAME, URL, 3000, &cancel).await.unwrap_err(),
            "已取消"
        );
        let fresh = CancellationToken::new();
        assert_eq!(
            probe.delay("other", URL, 3000, &fresh).await.unwrap_err(),
            "当前内核没有此节点"
        );
        assert_eq!(
            probe.delay(NAME, URL, 50, &fresh).await.unwrap_err(),
            "内核延迟测试超时"
        );
    }

    // This fixture terminates CONNECT locally and synthesizes the origin's 204.
    // Neither the test proxy nor the target listener forwards any traffic.
    async fn local_proxy(listener: &TcpListener, target: std::net::SocketAddr, seen: &mut usize) {
        async fn read_request(reader: &mut BufReader<TcpStream>) -> String {
            let mut request = String::new();
            assert!(reader.read_line(&mut request).await.unwrap() > 0);
            let mut header = String::new();
            loop {
                header.clear();
                assert!(reader.read_line(&mut header).await.unwrap() > 0);
                if header.trim().is_empty() {
                    return request;
                }
            }
        }

        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let request = read_request(&mut reader).await;
            assert!(request.starts_with(&format!("CONNECT {target} ")));
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let request = read_request(&mut reader).await;
            assert!(
                request.starts_with("HEAD /generate_204 ")
                    || request.starts_with("GET /generate_204 ")
            );
            // A zero-millisecond measurement is treated as failure.
            tokio::time::sleep(Duration::from_millis(25)).await;
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            *seen += 1;
        }
    }

    #[tokio::test]
    #[ignore = "requires NODEPILOT_MIHOMO_BIN pointing to a local Mihomo executable"]
    async fn mihomo_native_delay_loopback() {
        use crate::core::{manager::CoreManager, subscription::ProxyEntry};

        let binary = std::env::var_os("NODEPILOT_MIHOMO_BIN").expect("set NODEPILOT_MIHOMO_BIN");
        let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = proxy.local_addr().unwrap().port();
        // Reserve a separate loopback endpoint so a bypass cannot reach another service.
        let origin = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let target = origin.local_addr().unwrap();
        let url = format!("http://{target}/generate_204");
        let node = ProxyEntry {
            name: NAME.to_owned(),
            proxy_type: "http".into(),
            server: "127.0.0.1".into(),
            port,
            origin: "fixture".into(),
            // Simulate normalization or a duplicate suffix after parsing.
            raw: serde_yaml_ng::from_str(&format!(
                "name: original\ntype: http\nserver: 127.0.0.1\nport: {port}"
            ))
            .unwrap(),
        };
        let mut manager = CoreManager::new(binary);
        let core = manager.start(&[node], |_| {}).await.unwrap();
        let probe = NativeProbe::new(&core).unwrap();
        let cancel = CancellationToken::new();
        let mut seen = 0;
        let result = tokio::select! {
            result = probe.delay(NAME, &url, 5000, &cancel) => result,
            _ = local_proxy(&proxy, target, &mut seen) => unreachable!(),
        };
        manager.stop().await;
        assert!(result.unwrap() > 0);
        assert!(seen > 0);
    }
}
