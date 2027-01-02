mod route_planner;
pub(crate) mod session;
mod ws;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::StatusCode;
use axum::middleware;
use axum::routing::{get, patch, post};
use kairo_core::track::codec::TrackCodecs;
use kairo_filter::CrossfadeOptions;
use kairo_sources::SourceRegistry;
use route_planner::RoutePlanner;
pub(crate) use session::SessionStore;
use songbird::driver::{Bitrate, Scheduler};
use tokio::net::TcpListener;

use crate::config::{Config, RequestLoggingConfig};
use crate::players::{FilterPolicy, build_scheduler};
use crate::rest::error::error_middleware;
use crate::rest::streams as rest_streams;
use crate::rest::{api_version_header, auth_middleware, players, request_log_middleware, routes};
use crate::streams::MediaStreamService;
use crate::telemetry::metrics::AppMetrics;
use crate::telemetry::stats::CpuSampler;

const MAX_REQUEST_BODY: usize = 2 * 1024 * 1024;
const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) password: Option<String>,
    pub(crate) start: Instant,
    pub(crate) cores: u32,
    pub(crate) cpu: Arc<CpuSampler>,
    pub(crate) voice_policy: Arc<kairo_sources::outbound::VoicePolicy>,
    pub(crate) plugins: Arc<crate::plugins::Plugins>,
    pub(crate) sources: Arc<SourceRegistry>,
    pub(crate) codecs: Arc<TrackCodecs>,
    pub(crate) filter_policy: FilterPolicy,
    pub(crate) default_crossfade: Option<CrossfadeOptions>,
    pub(crate) opus_bitrate: Bitrate,
    pub(crate) player_update_interval: Duration,
    pub(crate) voice_connect_timeout: Duration,
    pub(crate) frame_buffer_duration: Duration,
    pub(crate) stuck_threshold: Duration,
    pub(crate) sessions: Arc<SessionStore>,
    pub(crate) streams: Arc<MediaStreamService>,
    pub(crate) scheduler: Scheduler,
    pub(crate) route_planner: Option<Arc<RoutePlanner>>,
    pub(crate) metrics_endpoint: Option<String>,
    pub(crate) metrics: Arc<AppMetrics>,
    pub(crate) request_log: RequestLoggingConfig,
}

impl AppState {
    pub(crate) async fn from_config(config: &Config) -> anyhow::Result<Self> {
        let _ = rustls_rustcrypto::provider().install_default();
        config.validate()?;
        let sources = SourceRegistry::with_media(
            &config.kairo.sources,
            &config.sources,
            &config.lyrics,
            config.kairo.voice_connect_timeout(),
            &config.kairo.outbound.media,
        )?;
        let route_planner = RoutePlanner::build(config.kairo.ratelimit.as_ref())?.map(Arc::new);

        let metrics_endpoint = if config.metrics.prometheus.enabled {
            let endpoint = config.metrics.prometheus.endpoint.trim();
            if endpoint.is_empty() {
                None
            } else if endpoint.starts_with('/') {
                Some(endpoint.to_owned())
            } else {
                Some(format!("/{endpoint}"))
            }
        } else {
            None
        };

        let cores = std::thread::available_parallelism()
            .map(|n| u32::try_from(n.get()).unwrap_or(u32::MAX))
            .unwrap_or(1);

        let voice_policy = kairo_sources::outbound::VoicePolicy::new(&config.kairo.outbound.voice)
            .map_err(anyhow::Error::msg)?;
        let (plugins, sources, codecs) = crate::plugins::Plugins::start(config, sources).await?;
        let sources = Arc::new(sources);
        let codecs = Arc::new(codecs);
        let metrics = Arc::new(AppMetrics::default());
        let streams = Arc::new(MediaStreamService::new(
            Arc::clone(&sources),
            Arc::clone(&codecs),
            Arc::clone(&metrics),
            tokio::runtime::Handle::try_current().ok(),
        ));

        Ok(Self {
            password: config.kairo.password.clone().filter(|p| !p.is_empty()),
            start: Instant::now(),
            cores,
            cpu: Arc::new(CpuSampler::new()),
            voice_policy: Arc::new(voice_policy),
            plugins: Arc::new(plugins),
            sources,
            codecs,
            filter_policy: FilterPolicy::configured(&config.kairo.filters),
            default_crossfade: config.crossfade.to_engine(),
            opus_bitrate: config.kairo.opus_bitrate(),
            player_update_interval: Duration::from_secs(config.kairo.player_update_interval.max(1)),
            voice_connect_timeout: config.kairo.voice_connect_timeout(),
            frame_buffer_duration: config.kairo.frame_buffer_duration(),
            stuck_threshold: config.kairo.stuck_threshold(),
            sessions: Arc::new(SessionStore::new(config.kairo.session_timeout)),
            scheduler: build_scheduler(),
            route_planner,
            metrics_endpoint,
            metrics,
            streams,
            request_log: config.logging.request.clone(),
        })
    }

    pub(crate) fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }
}

pub(crate) fn router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/version", get(routes::version))
        .route("/v4/info", get(routes::info))
        .route("/v4/stats", get(routes::get_stats))
        .route("/v4/loadtracks", get(routes::loadtracks))
        .route("/v4/loadsearch", get(routes::loadsearch))
        .route("/v4/lyrics", get(routes::load_lyrics))
        .route("/v4/decodetrack", get(routes::decodetrack))
        .route("/v4/decodetracks", post(routes::decodetracks))
        .route("/v4/sessions/{session_id}", patch(routes::update_session))
        .route("/v4/sessions/{session_id}/players", get(players::list_players))
        .route(
            "/v4/sessions/{session_id}/players/{guild_id}",
            get(players::get_player).patch(players::update_player).delete(players::destroy_player),
        )
        .route(
            "/v4/sessions/{session_id}/players/{guild_id}/track/lyrics",
            get(players::get_player_lyrics),
        )
        .route("/v4/routeplanner/status", get(routes::routeplanner_status))
        .route("/v4/routeplanner/free/address", post(routes::routeplanner_free_address))
        .route("/v4/routeplanner/free/all", post(routes::routeplanner_free_all))
        .route("/v4/streams", post(rest_streams::create).get(rest_streams::list))
        .route("/v4/streams/{id}", get(rest_streams::get).delete(rest_streams::delete))
        .layer(middleware::from_fn_with_state(state.clone(), auth_middleware))
        .layer(middleware::from_fn(error_middleware))
        .layer(middleware::from_fn(api_version_header));

    let mut app = Router::new()
        .route("/v4/websocket", get(ws::websocket))
        // Players such as ffmpeg cannot send headers, so the audio URL carries its own token.
        .route("/v4/streams/{id}/audio", get(rest_streams::audio))
        .merge(protected)
        .fallback(|| async { (StatusCode::NOT_FOUND, "Not Found") })
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY))
        .layer(middleware::from_fn_with_state(state.clone(), request_log_middleware));

    if let Some(endpoint) = &state.metrics_endpoint {
        app = app.route(endpoint, get(routes::metrics));
    }
    app.with_state(state)
}

pub async fn serve(
    config: &Config,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let ip: IpAddr = config
        .server
        .address
        .parse()
        .with_context(|| format!("invalid bind address {:?}", config.server.address))?;
    let addr = SocketAddr::new(ip, config.server.port);
    let listener = TcpListener::bind(addr).await.with_context(|| format!("bind {addr}"))?;
    let state = AppState::from_config(config).await?;
    tracing::info!(%addr, http2 = config.server.http2.enabled, "listening");

    let app = router(state.clone());
    let signal_tx = shutdown_tx.clone();
    tokio::spawn(async move {
        wait_for_signal().await;
        let _ = signal_tx.send(true);
    });

    let watchdog_sessions = Arc::clone(&state.sessions);
    let watchdog_scheduler = state.scheduler.clone();
    let watchdog_metrics = Arc::clone(&state.metrics);
    let watchdog_streams = Arc::clone(&state.streams);
    let mut watchdog_stop = shutdown_rx.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut sec_count = 0u64;
        loop {
            tokio::select! {
                res = watchdog_stop.changed() => {
                    if res.is_err() || *watchdog_stop.borrow() {
                        break;
                    }
                }
                _ = tick.tick() => {
                    sec_count = sec_count.wrapping_add(1);
                    watchdog_streams.cleanup_expired();
                    let sched = watchdog_scheduler.metrics();
                    watchdog_metrics.tick_frame_window(
                        sched.frames_passthrough.saturating_add(sched.frames_mixed),
                        sched.frames_nulled,
                    );
                    let check_ping = sec_count.is_multiple_of(5);
                    for player in watchdog_sessions.open_players() {
                        player.check_stuck().await;
                        if check_ping {
                            let (connected, ping) = player.connection_state();
                            if connected && ping >= 0 {
                                watchdog_metrics.observe_voice_ping(ping);
                            }
                        }
                    }
                }
            }
        }
    });

    let shutdown_streams = Arc::clone(&state.streams);
    let server = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async move {
            let _ = shutdown_rx.wait_for(|&v| v).await;
            // Ends the audio responses, so graceful shutdown does not wait for them.
            shutdown_streams.shutdown();
        });

    let server = std::future::IntoFuture::into_future(server);
    tokio::pin!(server);
    let result = tokio::select! {
        res = &mut server => res,
        _ = tokio::time::sleep(Duration::from_secs(60)), if !state.plugins.versions.is_empty() => {
            state.plugins.disarm().await;
            server.await
        }
    };

    let _ = tokio::time::timeout(SHUTDOWN_GRACE, state.sessions.shutdown_all()).await;
    state.plugins.stop().await;
    result.map_err(Into::into)
}

async fn wait_for_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = ctrl_c => {}
                _ = sigterm.recv() => {}
            }
            return;
        }
    }
    let _ = ctrl_c.await;
}
