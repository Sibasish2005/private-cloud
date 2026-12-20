use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use hyper::body::Incoming;
use hyper::Request;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;
use tracing::{info, warn};

use crate::auth::{AppState, PeerConnInfo};
use crate::config::ConfigError;

const IDLE_READ_TIMEOUT: Duration = Duration::from_secs(30);

pub struct BoundTlsServer {
    pub local_addrs: Vec<SocketAddr>,
    listeners: Vec<TcpListener>,
    tls_acceptor: TlsAcceptor,
    router: Router,
}

impl BoundTlsServer {
    pub async fn bind(state: Arc<AppState>, router: Router) -> Result<Self, ConfigError> {
        state.config.validate()?;
        let tls_config = state.config.load_tls_config()?;
        let tls_acceptor = TlsAcceptor::from(tls_config);

        let mut listeners = Vec::with_capacity(state.config.bind_addrs.len());
        let mut local_addrs = Vec::with_capacity(state.config.bind_addrs.len());
        for addr in &state.config.bind_addrs {
            let listener = TcpListener::bind(*addr)
                .await
                .map_err(|_| ConfigError::Io("bind TLS socket"))?;
            let bound_addr = listener
                .local_addr()
                .map_err(|_| ConfigError::Io("read bound socket address"))?;
            listeners.push(listener);
            local_addrs.push(bound_addr);
        }

        info!(event = "tls_bound", listener_count = local_addrs.len());

        Ok(Self {
            local_addrs,
            listeners,
            tls_acceptor,
            router,
        })
    }

    pub async fn serve(self, mut shutdown_rx: watch::Receiver<bool>) {
        let mut join_handles = Vec::with_capacity(self.listeners.len());

        for listener in self.listeners {
            let acceptor = self.tls_acceptor.clone();
            let router = self.router.clone();
            let mut rx = shutdown_rx.clone();

            let handle = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        changed = rx.changed() => {
                            if changed.is_ok() && *rx.borrow() {
                                break;
                            }
                            if changed.is_err() {
                                break;
                            }
                        }
                        accepted = listener.accept() => {
                            let (tcp_stream, peer_addr) = match accepted {
                                Ok(pair) => pair,
                                Err(_) => {
                                    warn!(event = "tcp_accept_error");
                                    continue;
                                }
                            };
                            let acceptor = acceptor.clone();
                            let router = router.clone();
                            tokio::spawn(async move {
                                handle_tls_connection(tcp_stream, peer_addr, acceptor, router).await;
                            });
                        }
                    }
                }
            });
            join_handles.push(handle);
        }

        let _ = shutdown_rx.changed().await;
        for h in join_handles {
            let _ = h.await;
        }
    }
}

async fn handle_tls_connection(
    tcp_stream: tokio::net::TcpStream,
    peer_addr: SocketAddr,
    tls_acceptor: TlsAcceptor,
    router: Router,
) {
    let _ = tcp_stream.set_nodelay(true);
    let Ok(tls_result) = tokio::time::timeout(IDLE_READ_TIMEOUT, tls_acceptor.accept(tcp_stream)).await else {
        return;
    };
    let Ok(tls_stream) = tls_result else {
        return;
    };

    let io = TokioIo::new(tls_stream);
    let service = tower::service_fn(move |mut req: Request<Incoming>| {
        req.extensions_mut().insert(PeerConnInfo(peer_addr));
        let router = router.clone();
        async move {
            let req = req.map(axum::body::Body::new);
            router.oneshot(req).await
        }
    });

    let mut builder = AutoBuilder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(IDLE_READ_TIMEOUT);
    builder
        .http2()
        .timer(TokioTimer::new())
        .keep_alive_interval(Some(Duration::from_secs(15)))
        .keep_alive_timeout(IDLE_READ_TIMEOUT);

    let _ = builder
        .serve_connection(io, TowerToHyperService::new(service))
        .await;
}
