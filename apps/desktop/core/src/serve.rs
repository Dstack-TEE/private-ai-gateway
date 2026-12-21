//! Serves an axum router the way `axum::serve` does, with the limits it leaves
//! out ("intentionally simple and doesn't support any configuration"): hyper's
//! HTTP/1 header read timeout, which needs a timer that `axum::serve` does not
//! set, and a cap on open connections. The loop follows axum's
//! `serve-with-hyper` example and hyper-util's `server_graceful` example.

use std::{
    future::{pending, Future},
    pin::pin,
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
    listener: L,
    router: Router,
    max_connections: usize,
    signal: impl Future<Output = ()>,
) -> impl Future<Output = ()> + Send + 'static
where
    L: Listener,
    L::Addr: Clone + Sync,
{
    serve_with_drain(
        listener,
        router.clone(),
        router,
        max_connections,
        pending(),
        signal,
    )
    .await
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
    let mut connections = JoinSet::new();
    let graceful = GracefulShutdown::new();
    let mut close_signal = pin!(close_signal);
    let draining = accept_until(
        &mut listener,
        router,
        max_connections,
        &mut connections,
        Some(&graceful),
        async {
            tokio::select! {
                biased;
                () = drain_signal => true,
                () = &mut close_signal => false,
            }
        },
    )
    .await;

    // Only connections accepted before the drain keep the listener alive.
    // A rebind can interrupt this wait and finish it after releasing the port.
    let mut shutdown = Box::pin(graceful.shutdown());
    let finished = draining
        && accept_until(
            &mut listener,
            draining_router,
            max_connections,
            &mut connections,
            None,
            async {
                tokio::select! {
                    biased;
                    () = &mut close_signal => false,
                    () = &mut shutdown => true,
                }
            },
        )
        .await;
    drop(listener);
    async move {
        if !finished {
            shutdown.await;
        }
        drop(connections);
    }
}

async fn accept_until<L, T>(
    listener: &mut L,
    router: Router,
    max_connections: usize,
    connections: &mut JoinSet<()>,
    graceful: Option<&GracefulShutdown>,
    stop: impl Future<Output = T>,
) -> T
where
    L: Listener,
    L::Addr: Clone + Sync,
{
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_READ_TIMEOUT);
    let mut stop = pin!(stop);
    loop {
        let (io, address) = tokio::select! {
            biased;
            result = &mut stop => return result,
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
        let connection = builder.serve_connection(TokioIo::new(io), service);
        // Register before spawning so a concurrent shutdown sees this connection.
        let watcher = graceful.map(GracefulShutdown::watcher);
        connections.spawn(async move {
            let result = match watcher {
                Some(watcher) => watcher.watch(connection).await,
                None => connection.await,
            };
            if let Err(error) = result {
                tracing::trace!("Connection closed: {error}");
            }
        });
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
