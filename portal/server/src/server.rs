//! The running service: HTTP server, bot and scheduler with one shutdown.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use axum::Router;
use nyqorix_portal_core::config::BotMode;
use nyqorix_portal_core::{scheduler, AppState};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// How often the scheduler runs ([`scheduler::tick`]); the metrics sample
/// inside it is still taken at most once a minute.
pub const SCHEDULER_INTERVAL: Duration = Duration::from_secs(30);

/// After a stop request the parts get this long to finish (in-flight HTTP
/// requests, a Telegram call, a scheduler pass); then the process exits
/// anyway. systemd's own stop timeout is longer (90 s).
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(15);

/// The website (`nyqorix_portal_web::router`) plus, in webhook mode, the
/// bot's `POST /tg/webhook`. The webhook route is merged after the site's
/// middleware, so it has its own checks (secret header) and no `Origin`
/// check; in polling mode the path is not routed at all.
pub fn http_router(app: AppState) -> Router {
    let site = nyqorix_portal_web::router(app.clone());
    match app.config.telegram.mode {
        BotMode::Webhook => site.merge(nyqorix_portal_bot::webhook_router(app)),
        BotMode::Polling => site,
    }
}

/// Asks a [`Running`] service to stop; cheap to clone (e.g. into a signal
/// handler task).
#[derive(Clone, Debug)]
pub struct StopHandle(Arc<watch::Sender<bool>>);

impl StopHandle {
    /// Requests the stop (idempotent).
    pub fn stop(&self) {
        let _ = self.0.send(true);
    }
}

/// A started service. Dropping it does not stop it: call
/// [`Running::shutdown`] (or [`StopHandle::stop`]) and [`Running::wait`].
pub struct Running {
    pub app: AppState,
    /// Address the HTTP server listens on.
    pub addr: SocketAddr,
    stop: Arc<watch::Sender<bool>>,
    http: JoinHandle<std::io::Result<()>>,
    bot: JoinHandle<()>,
    scheduler: JoinHandle<()>,
}

impl std::fmt::Debug for Running {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Running")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

/// Starts the HTTP server on `listener`, the bot and the scheduler.
pub async fn start(app: AppState, listener: TcpListener) -> Result<Running> {
    let addr = listener.local_addr().context("listener address")?;
    let (stop, stop_rx) = watch::channel(false);

    let router = http_router(app.clone());
    let http = {
        let mut rx = stop_rx.clone();
        tokio::spawn(async move {
            axum::serve(
                listener,
                // Rate limits and the X-Forwarded-For rule need the peer
                // address.
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = rx.wait_for(|s| *s).await;
            })
            .await
        })
    };
    let bot = tokio::spawn(nyqorix_portal_bot::run(app.clone(), stop_rx.clone()));
    let scheduler = {
        let app = app.clone();
        let rx = stop_rx.clone();
        tokio::spawn(async move { scheduler::run(&app.portal, SCHEDULER_INTERVAL, rx).await })
    };
    Ok(Running {
        app,
        addr,
        stop: Arc::new(stop),
        http,
        bot,
        scheduler,
    })
}

impl Running {
    /// Asks every part to stop (idempotent).
    pub fn shutdown(&self) {
        let _ = self.stop.send(true);
    }

    /// A handle that stops the service from elsewhere.
    pub fn stop_handle(&self) -> StopHandle {
        StopHandle(self.stop.clone())
    }

    /// Runs until a stop is requested (or the HTTP server fails), then
    /// waits until every part has stopped — at most [`SHUTDOWN_GRACE`] per
    /// part; a part that is still busy then is aborted. Returns the HTTP
    /// server's error, if it failed.
    pub async fn wait(self) -> Result<()> {
        let Running {
            stop,
            mut http,
            mut bot,
            mut scheduler,
            ..
        } = self;
        // Everything runs until a stop request, or until the HTTP server
        // dies (then the others are stopped too).
        let mut stop_rx = stop.subscribe();
        let early = tokio::select! {
            r = &mut http => Some(r),
            _ = stop_rx.wait_for(|s| *s) => None,
        };
        let _ = stop.send(true);
        let http_result = match early {
            Some(r) => r,
            None => match tokio::time::timeout(SHUTDOWN_GRACE, &mut http).await {
                Ok(r) => r,
                Err(_) => {
                    tracing::warn!("HTTP server did not stop in time; aborting it");
                    http.abort();
                    Ok(Ok(()))
                }
            },
        };
        for (name, task) in [("bot", &mut bot), ("scheduler", &mut scheduler)] {
            if tokio::time::timeout(SHUTDOWN_GRACE, &mut *task)
                .await
                .is_err()
            {
                tracing::warn!(part = name, "did not stop in time; aborting it");
                task.abort();
            }
        }
        match http_result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(e).context("HTTP server failed"),
            Err(e) if e.is_cancelled() => Ok(()),
            Err(e) => Err(anyhow::anyhow!("HTTP server task failed: {e}")),
        }
    }
}

/// Resolves on SIGTERM (systemd stop) or SIGINT (Ctrl+C).
pub async fn stop_signal() -> Result<()> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = signal(SignalKind::terminate()).context("SIGTERM handler")?;
    let mut int = signal(SignalKind::interrupt()).context("SIGINT handler")?;
    tokio::select! {
        _ = term.recv() => tracing::info!("SIGTERM: stopping"),
        _ = int.recv() => tracing::info!("SIGINT: stopping"),
    }
    Ok(())
}
