// Lightweight ephemeral local HTTP subscription server (127.0.0.1:<port>)
// so users can one-click import exported YAML into Clash Verge Rev / Clash Party / FlClash.
use anyhow::Result;
use bytes::Bytes;
use http_body_util::Full;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rand::Rng;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

pub struct LocalSubServer {
    pub url: String,
    pub cancel: CancellationToken,
}

impl LocalSubServer {
    pub fn stop(&self) {
        self.cancel.cancel();
    }
}

fn random_token() -> String {
    let mut rng = rand::thread_rng();
    let bytes: [u8; 16] = rng.gen();
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Bind an ephemeral localhost HTTP server serving `yaml_content` at `/sub/<token>.yaml`.
pub async fn start_local_sub_server(yaml_content: String) -> Result<LocalSubServer> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let token = random_token();
    let expected_path = format!("/sub/{}.yaml", token);
    let url = format!("http://127.0.0.1:{}{}", port, expected_path);

    let cancel = CancellationToken::new();
    let cancel_bg = cancel.clone();
    let payload = Bytes::from(yaml_content);
    let path_arc = Arc::new(expected_path);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = cancel_bg.cancelled() => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else {
                        continue;
                    };
                    let payload = payload.clone();
                    let path_arc = Arc::clone(&path_arc);
                    let stop=cancel_bg.clone();
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                            let payload = payload.clone();
                            let path_arc = Arc::clone(&path_arc);
                            async move {
                                if req.method() == Method::GET && req.uri().path() == path_arc.as_str() {
                                    let resp = Response::builder()
                                        .status(StatusCode::OK)
                                        .header("Content-Type", "text/yaml; charset=utf-8")
                                        .header("Content-Disposition", "attachment; filename=\"nodepilot.yaml\"")
                                        .header("Cache-Control", "no-store")
                                        .body(Full::new(payload))
                                        .unwrap();
                                    Ok::<_, std::convert::Infallible>(resp)
                                } else {
                                    let resp = Response::builder()
                                        .status(StatusCode::NOT_FOUND)
                                        .body(Full::new(Bytes::from_static(b"Not Found")))
                                        .unwrap();
                                    Ok::<_, std::convert::Infallible>(resp)
                                }
                            }
                        });
                        tokio::select!{
                            biased;
                            _=stop.cancelled()=>{},
                            _=http1::Builder::new().serve_connection(io,svc)=>{},
                        }
                    });
                }
            }
        }
    });

    Ok(LocalSubServer { url, cancel })
}

impl Drop for LocalSubServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    #[tokio::test]
    async fn stop_closes_active_connection() {
        let s = start_local_sub_server("proxies: []".into()).await.unwrap();
        let url = url::Url::parse(&s.url).unwrap();
        let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", url.port().unwrap()))
            .await
            .unwrap();
        let request = format!("GET {} HTTP/1.1\r\nHost: localhost\r\n\r\n", url.path());
        sock.write_all(request.as_bytes()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            let mut reply = Vec::new();
            while !reply.ends_with(b"proxies: []") {
                assert!(sock.read_buf(&mut reply).await.unwrap() > 0);
            }
            assert!(reply.starts_with(b"HTTP/1.1 200"));
            s.stop();
            assert_eq!(sock.read_buf(&mut reply).await.unwrap(), 0);
        })
        .await
        .unwrap();
    }
}
