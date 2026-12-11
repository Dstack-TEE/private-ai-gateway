//! Serves an axum router the way `axum::serve` does, with the limits it leaves
//! out ("intentionally simple and doesn't support any configuration"): hyper's
//! HTTP/1 header read timeout, which needs a timer that `axum::serve` does not
//! set, and a cap on open connections. The loop follows axum's
//! `serve-with-hyper` example and hyper-util's `server_graceful` example.

use std::{
    future::Future,
    pin::{pin, Pin},
    time::Duration,
};

use axum::{extract::ConnectInfo, serve::Listener, Router};
use hyper::{body::Incoming, server::conn::http1, Request};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    server::graceful::GracefulShutdown,
};
use tokio::task::JoinSet;
use tower_service::Service;

/// A client must send a request's headers within this time, hyper's default.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Serves `router` on `listener` until `signal` completes, holding at most
/// `max_connections` connections open; the next connection is accepted once
/// one closes. Every request carries [`ConnectInfo`] with the peer address.
///
/// Once `signal` completes this closes the listener, so its address can be
/// bound again, and returns the drain: idle connections close at once, and
/// the drain completes when the open requests have been answered. A request
/// that stopped its own listener must not wait for the drain.
/// Dropping the drain aborts any connections that are still open.
pub async fn serve<L>(
    mut listener: L,
    router: Router,
    max_connections: usize,
    signal: impl Future<Output = ()>,
) -> impl Future<Output = ()> + Send + 'static
where
    L: Listener,
    L::Addr: Clone + Sync,
{
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_READ_TIMEOUT);
    let mut connections = JoinSet::new();
    let graceful = GracefulShutdown::new();
    let mut signal = pin!(signal);
    loop {
        let (io, address) = tokio::select! {
            biased;
            () = &mut signal => break,
            Some(_) = connections.join_next() => continue,
            accepted = listener.accept(), if connections.len() < max_connections => accepted,
        };
        let router = router.clone();
        let service = hyper::service::service_fn(move |mut request: Request<Incoming>| {
            request
                .extensions_mut()
                .insert(ConnectInfo(address.clone()));
            router.clone().call(request)
        });
        let connection = graceful.watch(builder.serve_connection(TokioIo::new(io), service));
        connections.spawn(async move {
            if let Err(error) = connection.await {
                tracing::trace!("Connection closed: {error}");
            }
        });
    }
    drop(listener);
    async move {
        graceful.shutdown().await;
        drop(connections);
    }
}

/// Serves a listener that enters a draining mode when `drain_signal` completes.
/// Existing connections continue on `router`, while new connections use
/// `draining_router` until all connections have closed. `close_signal` stops
/// accepting immediately and returns the connection drain, which callers may
/// detach when they need to rebind the port before responses finish.
pub async fn serve_with_drain<L>(
    mut listener: L,
    router: Router,
    draining_router: Router,
    max_connections: usize,
    drain_signal: impl Future<Output = ()>,
    close_signal: impl Future<Output = ()>,
) -> impl Future<Output = ()> + Send + 'static
where
    L: Listener,
    L::Addr: Clone + Sync,
{
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_READ_TIMEOUT);
    let mut connections = JoinSet::new();
    let mut graceful = Some(GracefulShutdown::new());
    let mut drain_signal = pin!(drain_signal);
    let mut close_signal = pin!(close_signal);
    let mut draining = false;
    let mut graceful_shutdown = None;
    let mut graceful_finished = false;
    loop {
        let (io, address) = if draining {
            let shutdown = graceful_shutdown
                .as_mut()
                .expect("draining starts graceful shutdown");
            tokio::select! {
                biased;
                () = &mut close_signal => break,
                _ = shutdown => {
                    graceful_finished = true;
                    break;
                }
                Some(_) = connections.join_next() => continue,
                accepted = listener.accept(), if connections.len() < max_connections => accepted,
            }
        } else {
            tokio::select! {
                biased;
                () = &mut drain_signal => {
                    draining = true;
                    graceful_shutdown = Some(tokio::spawn(
                        graceful
                            .take()
                            .expect("graceful shutdown is only started once")
                            .shutdown(),
                    ));
                    continue;
                }
                () = &mut close_signal => break,
                Some(_) = connections.join_next() => continue,
                accepted = listener.accept(), if connections.len() < max_connections => accepted,
            }
        };
        let router = if draining {
            draining_router.clone()
        } else {
            router.clone()
        };
        let service = hyper::service::service_fn(move |mut request: Request<Incoming>| {
            request
                .extensions_mut()
                .insert(ConnectInfo(address.clone()));
            router.clone().call(request)
        });
        let connection = builder.serve_connection(TokioIo::new(io), service);
        let connection: Pin<Box<dyn Future<Output = Result<(), hyper::Error>> + Send>> = if draining
        {
            Box::pin(connection)
        } else {
            Box::pin(
                graceful
                    .as_ref()
                    .expect("graceful shutdown is not started")
                    .watch(connection),
            )
        };
        connections.spawn(async move {
            if let Err(error) = connection.await {
                tracing::trace!("Connection closed: {error}");
            }
        });
    }
    drop(listener);
    async move {
        if let Some(shutdown) = graceful_shutdown {
            if !graceful_finished {
                let _ = shutdown.await;
            }
        } else {
            graceful
                .expect("graceful shutdown is not started")
                .shutdown()
                .await;
        }
        drop(connections);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test(start_paused = true)]
    async fn a_client_that_never_finishes_its_headers_is_disconnected() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, Router::new(), 1, std::future::pending()));
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        client.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
        let started = tokio::time::Instant::now();
        let mut answer = Vec::new();
        client.read_to_end(&mut answer).await.unwrap();
        assert!(started.elapsed() >= HEADER_READ_TIMEOUT);
    }

    #[tokio::test]
    async fn a_completed_graceful_shutdown_handle_is_not_polled_again() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let drain = tokio_util::sync::CancellationToken::new();
        let close = tokio_util::sync::CancellationToken::new();
        let task = tokio::spawn(serve_with_drain(
            listener,
            Router::new(),
            Router::new(),
            1,
            drain.clone().cancelled_owned(),
            close.cancelled_owned(),
        ));
        drain.cancel();
        let returned_drain = task.await.unwrap();
        returned_drain.await;
    }
}
