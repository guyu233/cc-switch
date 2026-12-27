//! 本地 MITM 代理：只解密 `*.cursor.sh`，把请求改写到本地后端；
//! 其它域名与 CONNECT 一律原样隧道转发，不触碰证书。

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hudsucker::certificate_authority::RcgenAuthority;
use hudsucker::hyper::header::HeaderValue;
use hudsucker::hyper::{Request, Uri};
use hudsucker::rustls::crypto::aws_lc_rs;
use hudsucker::{Body, HttpContext, HttpHandler, Proxy, RequestOrResponse};
use rcgen::{Issuer, KeyPair};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::is_intercept_host;
use super::server::{CLIENT_PROTOCOL_HEADER, UPSTREAM_HEADER};
use crate::error::AppError;

pub struct RunningProxy {
    pub url: String,
    pub port: u16,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
    alive: Arc<AtomicBool>,
}

impl RunningProxy {
    pub fn is_running(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = tokio::time::timeout(Duration::from_secs(5), self.task).await;
    }
}

/// 启动代理。`preferred_port` 被占用时退回系统分配的空闲端口。
pub async fn start(
    backend: SocketAddr,
    issuer: Issuer<'static, KeyPair>,
    preferred_port: u16,
) -> Result<RunningProxy, AppError> {
    let listener = bind_listener(preferred_port).await?;
    let address = listener
        .local_addr()
        .map_err(|error| AppError::Config(format!("Cursor proxy local address: {error}")))?;
    let (stop, done) = oneshot::channel();
    let authority = RcgenAuthority::new(issuer, 1_000, aws_lc_rs::default_provider());
    let proxy = Proxy::builder()
        .with_listener(listener)
        .with_ca(authority)
        .with_rustls_connector(aws_lc_rs::default_provider())
        .with_http_handler(CursorRelay { backend })
        .with_graceful_shutdown(async move {
            let _ = done.await;
        })
        .build()
        .map_err(|error| AppError::Config(format!("build Cursor proxy: {error}")))?;
    let alive = Arc::new(AtomicBool::new(true));
    let flag = alive.clone();
    let task = tokio::spawn(async move {
        if let Err(error) = proxy.start().await {
            log::error!("Cursor gateway proxy stopped unexpectedly: {error}");
        }
        flag.store(false, Ordering::Release);
    });
    Ok(RunningProxy {
        url: format!("http://{address}"),
        port: address.port(),
        stop,
        task,
        alive,
    })
}

async fn bind_listener(preferred_port: u16) -> Result<TcpListener, AppError> {
    let preferred = SocketAddr::from(([127, 0, 0, 1], preferred_port));
    match TcpListener::bind(preferred).await {
        Ok(listener) => Ok(listener),
        Err(error) if preferred_port != 0 => {
            log::warn!(
                "Cursor proxy port {preferred_port} unavailable ({error}); falling back to an ephemeral port"
            );
            TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|error| AppError::Config(format!("bind Cursor proxy: {error}")))
        }
        Err(error) => Err(AppError::Config(format!("bind Cursor proxy: {error}"))),
    }
}

#[derive(Clone)]
struct CursorRelay {
    backend: SocketAddr,
}

impl HttpHandler for CursorRelay {
    async fn handle_request(
        &mut self,
        _ctx: &HttpContext,
        mut request: Request<Body>,
    ) -> RequestOrResponse {
        // CONNECT 只决定要不要做 MITM；URI 被改写后 hudsucker 会把隧道指向本地后端，必须原样放行。
        if request.method() == hudsucker::hyper::Method::CONNECT {
            return request.into();
        }
        let original = request.uri().clone();
        let host = original.host().unwrap_or_default();
        if is_intercept_host(host) {
            if let Ok(value) = original.to_string().parse::<HeaderValue>() {
                request.headers_mut().insert(UPSTREAM_HEADER, value);
            }
            // 客户端 ↔ 代理这条连接实际协商到的协议（hyper 解码出的版本）。
            let client_protocol = match request.version() {
                hudsucker::hyper::Version::HTTP_2 => "h2",
                hudsucker::hyper::Version::HTTP_11 => "http/1.1",
                _ => "unknown",
            };
            if let Ok(value) = HeaderValue::from_str(client_protocol) {
                request.headers_mut().insert(CLIENT_PROTOCOL_HEADER, value);
            }
            let path = original
                .path_and_query()
                .map(|value| value.as_str())
                .unwrap_or("/");
            if let Ok(uri) = format!("http://{}{}", self.backend, path).parse::<Uri>() {
                *request.uri_mut() = uri;
            }
        }
        request.into()
    }

    async fn should_intercept_connect(
        &mut self,
        _ctx: &HttpContext,
        request: &Request<Body>,
    ) -> bool {
        request
            .uri()
            .authority()
            .is_some_and(|authority| is_intercept_host(authority.host()))
    }

    async fn should_intercept_tls(
        &mut self,
        _ctx: &HttpContext,
        hello: hudsucker::rustls::server::ClientHello<'_>,
    ) -> bool {
        hello.server_name().is_some_and(is_intercept_host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor_gateway::ca::{CaPaths, LocalCa};
    use crate::cursor_gateway::config::ConfigStore;
    use crate::cursor_gateway::server::{router, AppState};

    /// 启动本地后端 + MITM 代理，客户端只信任网关自己的根证书并显式走代理：
    /// `*.cursor.sh` 的 HTTPS 请求应被解密并抵达本地后端，其它 HTTP 请求原样透传。
    #[tokio::test]
    async fn proxy_decrypts_cursor_hosts_and_passes_through_others() {
        let dir = tempfile::tempdir().unwrap();
        let state =
            Arc::new(AppState::new(ConfigStore::new(dir.path().join("config.json"))).unwrap());
        let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend_addr = backend_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(backend_listener, router(state)).await;
        });

        let ca = LocalCa::load_or_create(&CaPaths::new(dir.path().join("root-ca.json"))).unwrap();
        let ca_der = rustls::pki_types::CertificateDer::from(ca.cert_der().to_vec());
        let proxy = start(backend_addr, ca.into_issuer(), 0).await.unwrap();
        assert!(proxy.is_running());

        // 用显式只信任网关 CA 的 rustls 客户端，经 HTTP CONNECT 访问
        // https://api2.cursor.sh：应完成 MITM 握手并把请求送到本地后端。
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let proxy_port = proxy
            .url
            .rsplit(':')
            .next()
            .unwrap()
            .parse::<u16>()
            .unwrap();
        let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", proxy_port))
            .await
            .unwrap();
        tcp.write_all(b"CONNECT api2.cursor.sh:443 HTTP/1.1\r\nHost: api2.cursor.sh:443\r\n\r\n")
            .await
            .unwrap();
        let mut connect_reply = Vec::new();
        loop {
            let mut chunk = [0u8; 512];
            let read = tcp.read(&mut chunk).await.unwrap();
            assert!(read > 0, "proxy closed connection before CONNECT reply");
            connect_reply.extend_from_slice(&chunk[..read]);
            if connect_reply.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let reply = String::from_utf8_lossy(&connect_reply).to_string();
        assert!(
            reply.starts_with("HTTP/1.1 200"),
            "CONNECT reply: {reply:?}"
        );

        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca_der).unwrap();
        let tls_config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(tls_config));
        let server_name =
            rustls::pki_types::ServerName::try_from("api2.cursor.sh".to_string()).unwrap();
        let mut tls = connector
            .connect(server_name, tcp)
            .await
            .expect("TLS handshake through proxy");
        tls.write_all(
            b"POST /aiserver.v1.NetworkService/IsConnected HTTP/1.1\r\nHost: api2.cursor.sh\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        let mut http_reply = Vec::new();
        tls.read_to_end(&mut http_reply).await.unwrap();
        let http_text = String::from_utf8_lossy(&http_reply).to_string();
        assert!(
            http_text.starts_with("HTTP/1.1 200"),
            "intercepted reply: {http_text:?}"
        );
        // IsConnectedResponse 为空消息：响应体应为空字节。
        let body = http_text.split("\r\n\r\n").nth(1).unwrap_or_default();
        assert!(body.is_empty(), "unexpected body: {body:?}");

        // 非 Cursor 域名：直接透传到目标，不签发证书、不改写。
        let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_addr = echo_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let app =
                axum::Router::new().route("/hello", axum::routing::get(|| async { "echo-ok" }));
            let _ = axum::serve(echo_listener, app).await;
        });
        let plain_client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(&proxy.url).unwrap())
            .build()
            .unwrap();
        let echoed = plain_client
            .get(format!("http://{echo_addr}/hello"))
            .send()
            .await
            .unwrap();
        assert_eq!(echoed.status(), 200);
        assert_eq!(echoed.text().await.unwrap(), "echo-ok");

        proxy.stop().await;
    }
}
