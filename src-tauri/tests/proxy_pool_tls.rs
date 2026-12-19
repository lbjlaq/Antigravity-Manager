use antigravity_tools_lib::proxy::config::{ProxyEntry, ProxyPoolConfig};
use antigravity_tools_lib::proxy::proxy_pool::ProxyPoolManager;
use antigravity_tools_lib::proxy::upstream::client::UpstreamClient;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tokio::time::timeout;
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::TlsAcceptor;

async fn spawn_self_signed_https_proxy() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let _ = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().install_default();
    let certified_key = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        certified_key.key_pair.serialize_der(),
    ));
    let tls_config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![certified_key.cert.der().clone()], private_key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(tls_config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();

    let task = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(socket).await else {
                    return;
                };
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                loop {
                    let Ok(read) = stream.read(&mut buffer).await else {
                        return;
                    };
                    if read == 0 {
                        return;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                    if request.len() > 16 * 1024 {
                        return;
                    }
                }
                assert!(request.starts_with(b"CONNECT "));
                if stream
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                // A second TLS handshake represents the HTTPS origin inside CONNECT.
                let Ok(mut stream) = acceptor.accept(stream).await else {
                    return;
                };
                let mut origin_request = [0; 4096];
                if stream.read(&mut origin_request).await.is_err() {
                    return;
                }
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
            });
        }
    });

    (address, task)
}

#[tokio::test]
async fn tls_proxy_certificate_option_reaches_health_check_and_gateway_client_cache() {
    let (proxy_address, proxy_task) = spawn_self_signed_https_proxy().await;
    let entry = ProxyEntry {
        id: "self-signed-https".to_string(),
        name: "Local HTTPS proxy".to_string(),
        url: format!("https://{proxy_address}"),
        skip_tls_verify: false,
        auth: None,
        enabled: true,
        priority: 1,
        tags: Vec::new(),
        max_accounts: None,
        health_check_url: Some("https://health-check.invalid/probe".to_string()),
        last_check_time: None,
        is_healthy: true,
        latency: None,
    };
    let pool_state = Arc::new(RwLock::new(ProxyPoolConfig {
        enabled: true,
        proxies: vec![entry],
        ..Default::default()
    }));
    let pool = Arc::new(ProxyPoolManager::new(pool_state.clone()));
    let upstream = UpstreamClient::new(None, Some(pool.clone()));

    let (default_tls_client, _) = upstream
        .try_acquire_client_lease(Some("tls-proxy-test"))
        .await
        .unwrap();
    let default_tls_result = timeout(
        Duration::from_secs(5),
        default_tls_client
            .get("https://health-check.invalid/probe")
            .send(),
    )
    .await;
    assert!(default_tls_result.is_ok(), "proxy TLS handshake timed out");
    assert!(
        default_tls_result.unwrap().is_err(),
        "self-signed HTTPS proxy certificates must be rejected by default"
    );
    drop(default_tls_client);

    pool_state.write().await.proxies[0].skip_tls_verify = true;
    timeout(Duration::from_secs(5), pool.health_check())
        .await
        .expect("health check timed out")
        .unwrap();
    assert!(pool_state.read().await.proxies[0].is_healthy);

    let (configured_tls_client, _) = upstream
        .try_acquire_client_lease(Some("tls-proxy-test"))
        .await
        .unwrap();
    let response = timeout(
        Duration::from_secs(5),
        configured_tls_client
            .get("https://health-check.invalid/probe")
            .send(),
    )
    .await
    .expect("gateway request timed out")
    .expect("gateway did not use the proxy TLS verification setting");
    assert_eq!(response.status().as_u16(), 204);

    proxy_task.abort();
}
