//! A tiny HTTPS server for tests: a self-signed certificate that no trust store
//! knows, and a fixed JSON answer. Two things are here that no fixture file can
//! prove: (a) the certificate really is untrusted, and (b) exactly what happens
//! to a request when it is — reject, or proceed.
//!
//! Deliberately not part of the library: nothing in `src/` learns to read a PEM
//! file, so a build has no code path that could accept one from a user.

use std::sync::Arc;

use rcgen::generate_simple_self_signed;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::TlsAcceptor;

/// One request the server saw, already TLS-decrypted.
#[derive(Debug, Clone)]
pub struct Seen {
    pub head: String,
    pub body: String,
}

impl Seen {
    pub fn path(&self) -> &str {
        self.head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("")
    }
}

/// A running HTTPS server. Dropping it stops the accept loop; the listener
/// socket is closed with it.
pub struct TlsServer {
    pub url: String,
    seen: Arc<std::sync::Mutex<Vec<Seen>>>,
    shutdown: Arc<tokio::sync::Notify>,
}

impl TlsServer {
    /// Start the server and answer every request with `body_json`, status 200.
    pub async fn start(body_json: &str) -> Self {
        Self::start_bodies(vec![body_json.to_string()]).await
    }

    /// Start the server with one answer per request, in order; the last answer
    /// repeats. A review needs at least a read round and a submission, and only
    /// the ordered form lets the run finish.
    pub async fn start_bodies(bodies: Vec<String>) -> Self {
        // The certificate covers `127.0.0.1` and `localhost` by name, so a
        // failure later cannot be blamed on a name mismatch: the only reason
        // to refuse it is that it is self-signed.
        let key = generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])
            .expect("generate self-signed certificate");
        let cert = CertificateDer::from(key.cert.der().to_vec());
        let private =
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()));
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert], private)
            .expect("server config");
        let acceptor = TlsAcceptor::from(Arc::new(config));

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let shutdown = Arc::new(tokio::sync::Notify::new());
        let bodies = Arc::new(bodies);
        let seen_task = Arc::clone(&seen);
        let request_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let shutdown_task = Arc::clone(&shutdown);

        tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    accepted = listener.accept() => accepted,
                    () = shutdown_task.notified() => break,
                };
                let Ok((stream, _)) = accepted else {
                    break;
                };
                let acceptor = acceptor.clone();
                let bodies = Arc::clone(&bodies);
                let seen = Arc::clone(&seen_task);
                let count = Arc::clone(&request_count);
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        // A client that refuses our certificate fails the
                        // handshake right here: the record stays empty, which is
                        // how the test tells "rejected" from "accepted".
                        return;
                    };
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    // Read until the headers are complete, then read the body
                    // by content length.
                    let head_end = loop {
                        match tls.read(&mut buf).await {
                            Ok(0) => return,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                if let Some(pos) = find(&raw, b"\r\n\r\n") {
                                    break pos + 4;
                                }
                            }
                            Err(_) => return,
                        }
                    };
                    let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
                    let length = content_length(&head);
                    let mut body_bytes = raw[head_end..].to_vec();
                    while body_bytes.len() < length {
                        match tls.read(&mut buf).await {
                            Ok(0) => break,
                            Ok(n) => body_bytes.extend_from_slice(&buf[..n]),
                            Err(_) => break,
                        }
                    }
                    seen.lock().unwrap().push(Seen {
                        head,
                        body: String::from_utf8_lossy(&body_bytes).to_string(),
                    });
                    let index = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let body = bodies[index.min(bodies.len() - 1)].clone();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = tls.write_all(response.as_bytes()).await;
                    let _ = tls.flush().await;
                    let _ = tls.shutdown().await;
                });
            }
        });

        Self {
            url: format!("https://{addr}/v1/chat/completions"),
            seen,
            shutdown,
        }
    }

    /// Every request that got past the TLS handshake. Empty means the client
    /// refused the certificate before sending anything.
    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for TlsServer {
    fn drop(&mut self) {
        self.shutdown.notify_waiters();
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn content_length(head: &str) -> usize {
    head.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse().ok())
        .unwrap_or(0)
}
