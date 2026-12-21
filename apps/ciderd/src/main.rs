//! `ciderd` — the single-binary entry point.

mod acquire;
mod apikey;
mod art_backfill;
mod boot_overlay;
mod cleanup;
mod config;
mod credential_probe;
mod download_client_health;
mod episode_sync;
mod file_reconcile;
mod fingerprint;
mod hardlink_probe;
mod indexer_health;
mod library_loops;
mod library_publisher;
mod library_scan;
mod library_scan_pipeline;
mod movies;
mod music;
mod orphan_sweep;
mod pepper;
mod queue_poll;
mod reconcile;
mod reload;
mod requests;
mod search_budget;
mod soulseek_reconnect;
mod tv;

use std::net::{IpAddr, SocketAddr};
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use jiff::Timestamp;

use cider_api::config_routes::library_scan::ReviewDecisionLock;
use cider_api::movie_routes::handlers::MOVIES_DISABLED;
use cider_api::music_routes::handlers::MUSIC_DISABLED;
use cider_api::series_routes::handlers::SERIES_DISABLED;
use cider_api::{ApiKeyVerifier, EventHub, RouterDeps, TrustConfig};
use cider_common::config::CookieSecureMode;
use cider_common::settings_validation::EgressPolicy;
use cider_common::{config::load_toml, signal::shutdown_signal, tracing as cider_tracing};
use cider_metadata::tmdb::TmdbProvider;
use cider_storage::Storage;

use crate::acquire::SearchWakes;
use crate::apikey::ApiKeyCommand;
use crate::config::CiderdConfig;
use crate::fingerprint::Request as FingerprintRequest;
use crate::movies::MovieCollaborators;
use crate::tv::TvCollaborators;

const SERVICE_NAME: &str = "ciderd";
const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_CONFIG_PATH: &str = "./ciderd.toml";
const WARNING_NO_WEB_EMBEDDED: &str = "release build without an embedded SPA — UI requests will 404. \
     Rebuild with `cargo build --release --features web-embedded`.";

/// Command-line interface.
#[derive(Debug, Parser)]
#[command(
    name = SERVICE_NAME,
    version = CRATE_VERSION,
    about = "cider — single-binary *arr-stack replacement",
)]
struct Cli {
    /// Path to the TOML config file. Defaults to `./ciderd.toml`.
    #[arg(short, long, default_value = DEFAULT_CONFIG_PATH)]
    config: PathBuf,

    /// Override the bind host (precedence over config file value).
    #[arg(long)]
    host: Option<String>,

    /// Override the bind port (precedence over config file value).
    #[arg(long)]
    port: Option<u16>,

    /// Data directory holding `cider.db` and its sibling secret files
    /// (`instance_key` and the auto-generated api-key pepper). When set,
    /// `storage.path` becomes `<data-dir>/cider.db`, taking precedence over a
    /// TOML `[storage] path` — the zero-TOML way to pin the storage location.
    /// Relative and absolute paths are both honoured as given.
    #[arg(long = "data-dir", value_name = "DIR")]
    data_dir: Option<PathBuf>,

    /// Trusted reverse-proxy prefix (CIDR or bare IP). Repeatable. A non-empty
    /// set REPLACES the `[server] trusted_proxies` TOML list wholesale; with no
    /// flag the TOML list is left untouched. An unparseable value is a hard
    /// startup error.
    #[arg(long = "trusted-proxy", value_name = "CIDR")]
    trusted_proxy: Vec<String>,

    /// Override `[server] cookie_secure` (`auto` | `always` | `never`). When
    /// present it wins over the TOML value.
    #[arg(long = "cookie-secure", value_name = "MODE")]
    cookie_secure: Option<CookieSecureMode>,

    /// Optional subcommand. With none, `ciderd` starts the server (the deploy
    /// path) — the host/port overrides apply only to that default-serve mode.
    #[command(subcommand)]
    command: Option<Command>,
}

/// Top-level subcommands. Absent ⇒ serve.
#[derive(Debug, Subcommand)]
enum Command {
    /// Provision and inspect API keys (offline; talks straight to the DB).
    #[command(subcommand_value_name = "ACTION")]
    Apikey(ApiKeyCommand),
    /// Fingerprint one audio file for the server, in a child process of its own.
    #[command(name = cider_import::settle::fingerprint::SUBCOMMAND, hide = true)]
    Fingerprint(FingerprintRequest),
    /// Print what the boot re-judge of recorded album files would do, planned
    /// on a private copy of the database; safe beside a running cider, and
    /// nothing in the data directory or the library is changed.
    RejudgePlan,
}

fn main() -> Result<()> {
    let mut cli = Cli::parse();
    match cli.command.take() {
        Some(Command::Fingerprint(request)) => request.run(),
        Some(Command::Apikey(command)) => run(&cli, Some(command)),
        Some(Command::RejudgePlan) => print_rejudge_plan(&cli),
        None => run(&cli, None),
    }
}

// Starts no loop, client or media server: it reads, asks MusicBrainz and prints.
fn print_rejudge_plan(cli: &Cli) -> Result<()> {
    cider_tracing::init(SERVICE_NAME, cider_tracing::CIDERD_FILTER_DIRECTIVES);
    let (cfg, _trust) = cli.load_config()?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?
        .block_on(music::print_rejudge_plan(cfg))
}

// The fingerprint child never comes here: it starts no tracing and loads no
// config, as its standard output carries only its answer.
fn run(cli: &Cli, apikey: Option<ApiKeyCommand>) -> Result<()> {
    cider_tracing::init(SERVICE_NAME, cider_tracing::CIDERD_FILTER_DIRECTIVES);
    let (cfg, trust) = cli.load_config()?;
    // One bound for the whole shutdown, counted from the signal or restart
    // request: open connections drain first, then the tokio blocking pool (an
    // in-flight import copy) gets what is left before it is abandoned. Dropping
    // a `#[tokio::main]` runtime would join that pool unboundedly; an explicit
    // builder keeps the wait a chosen bound under systemd's TimeoutStopSec.
    // Anything abandoned past the bound is reclaimed by the startup orphan sweep.
    let shutdown_timeout = cfg.server.shutdown_timeout();
    // The config path is threaded into `serve` (not the `apikey` subcommand) so
    // the stale-legacy-config WARN fires only on the daemon path.
    let config_path = cli.config.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    let result = runtime.block_on(async move {
        match apikey {
            Some(command) => command
                .run(&cfg)
                .await
                .map(|()| Stop {
                    exit: Exit::Stopped,
                    deadline: Instant::now() + shutdown_timeout,
                })
                .map_err(anyhow::Error::new),
            None => serve(cfg, trust, config_path).await,
        }
    });
    let stop = result?;
    runtime.shutdown_timeout(stop.deadline.saturating_duration_since(Instant::now()));
    match stop.exit {
        Exit::Stopped => Ok(()),
        Exit::Restart => Err(restart_in_place()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exit {
    Stopped,
    Restart,
}

// `deadline` ends the whole shutdown: the connection drain, then the blocking pool.
#[derive(Debug, Clone, Copy)]
struct Stop {
    exit: Exit,
    deadline: Instant,
}

// `exec` returns only on failure, such as the executable replaced or deleted
// while cider ran; the process then exits non-zero.
fn restart_in_place() -> anyhow::Error {
    tracing::info!("restarting to apply saved settings");
    let failure = match std::env::current_exe() {
        Ok(executable) => {
            let mut args = std::env::args_os();
            let mut command = std::process::Command::new(executable);
            if let Some(arg0) = args.next() {
                command.arg0(arg0);
            }
            command.args(args).exec()
        }
        Err(err) => err,
    };
    tracing::error!(
        error = %failure,
        "cider could not restart itself; start it again to apply the saved settings",
    );
    anyhow::Error::new(failure).context("restart in place")
}

// The signal task outlives the select, so a signal during the drain after a
// restart request still marks the exit as a stop: the operator asked to stop.
async fn shutdown_or_restart(restart: cider_api::RestartTrigger, stopped: Arc<AtomicBool>) {
    let signal = tokio::spawn(async move {
        shutdown_signal().await;
        stopped.store(true, Ordering::Release);
    });
    tokio::select! {
        _ = signal => {}
        () = restart.requested() => {}
    }
}

// allow-reason: the composition root linearly wires every collaborator (storage, verifier, event bus, movie/tv/request ports, background loops) before serving; the length is inherent to the wire-up and splitting it would only scatter one initialization sequence.
#[allow(clippy::too_many_lines)]
async fn serve(mut cfg: CiderdConfig, trust: TrustConfig, config_path: PathBuf) -> Result<Stop> {
    warn_if_release_without_spa();
    warn_on_stale_legacy_config(&config_path);
    tracing::info!(
        service = SERVICE_NAME,
        version = CRATE_VERSION,
        host = %cfg.server.host,
        port = cfg.server.port,
        storage = %cfg.storage.path.display(),
        "ciderd starting",
    );

    let storage = Storage::open(&cfg.storage.path)
        .await
        .with_context(|| format!("open db at {}", cfg.storage.path.display()))?;

    // Startup guard: after migrations, assert every api key is owned by an
    // admin. A non-admin-owned key is a torn post-migration state — abort loudly
    // rather than serve, the same class as a failed migration.
    if let Err(err) = cider_storage::migrate::preflight_api_keys_admin_only(storage.pool()).await {
        tracing::error!(error = %err, "FATAL: startup preflight failed — api keys must be admin-only");
        return Err(
            anyhow::Error::new(err).context("startup preflight: api keys must be admin-only")
        );
    }
    reconcile::expire_blocklist(&storage, Timestamp::now()).await;

    // Boot-sourcing overlay: the runtime paths read the
    // settings rows live (loops per tick; a metadata, Plex or Jellyfin save
    // restarts cider), and the collaborators and ApiState inputs built here take
    // the same rows, copied into the effective config after migrations and
    // before any collaborator / ApiState wiring.
    boot_overlay::apply(&mut cfg, &storage)
        .await
        .context("overlay DB-backed settings onto boot config")?;

    // The egress policy is one live cell for the whole process, seeded
    // from the webhooks row's `allow_private` and cloned — never
    // re-derived — into the adapter cache, the router's write boundary and both
    // health loops. `PUT /api/webhooks-settings` stores into
    // it, so every one of those legs reads the new opt-in on its next read and
    // none of them can disagree with another.
    let egress = EgressPolicy::new(cfg.webhooks.allow_private);

    // API-key HMAC pepper: auto-generated as a 0600 sibling of cider.db
    // on first boot and read verbatim thereafter. An absent pepper with keys
    // already stored fails closed here rather than regenerating.
    let keys_exist = storage
        .api_keys()
        .any_exist()
        .await
        .context("check for existing api keys")?;
    let (pepper, pepper_source) =
        pepper::resolve_with_source(&cfg, keys_exist).context("resolve api-key pepper")?;
    let verifier = ApiKeyVerifier::try_from(pepper).context("build the api-key verifier")?;
    // Read-only secret posture for `GET /api/security-status`: a
    // successful resolve means a pepper is present; capture the source here (once,
    // at boot) so the endpoint never re-resolves and mislabels it `loaded`.
    let security_status = cider_api::SecurityStatus {
        api_key_pepper_present: true,
        api_key_pepper_source: pepper::source_label(pepper_source).to_owned(),
    };
    let events = EventHub::new();
    let restart = cider_api::RestartTrigger::new();
    // The `library.update` publish port: the composition-root adapter over
    // the `/ws` hub, injected into the request service so a request-approved
    // title refreshes open library views. The hub is a broadcast sender (cheap
    // clone) — the router keeps its own copy.
    let library_publisher: Arc<dyn cider_events::LibraryPublisher> =
        Arc::new(library_publisher::HubLibraryPublisher::new(events.clone()));

    // Webhook delivery bus, built from the enabled stored subscribers.
    // The dispatcher task is held for the process lifetime; dropping the
    // last bus handle winds it down on shutdown. It takes the live egress cell,
    // so every later rebuild reads the opt-in in force rather than this boot
    // value.
    let (event_bus, _dispatcher) = movies::build_event_bus(&storage, cfg.webhooks.workers, &egress)
        .await
        .context("build webhook event bus")?;

    // App-scoped adapter cache: constructed once here and cloned into
    // every seam that builds a `SearchService` (the router, the
    // library collaborators, and the queue-poll loop) so live indexer /
    // download-client adapters are reused across calls instead of rebuilt per
    // operation.
    //
    // It also carries the egress policy into every one of those seams, so
    // the runtime dial of a stored download-client URL is guarded by the same
    // opt-in the API write boundary enforces, and the webhook bus, so an indexer
    // health flip any of them records is published.
    let adapter_cache = cider_search::AdapterCache::new(egress.clone(), Arc::clone(&event_bus));

    // The one Plex client: every bundle below and the watched-media
    // cleanup are handed it, so the process never holds a second one.
    let plex = movies::build_plex(&cfg.plex, egress.clone())
        .map_err(|err| anyhow::anyhow!(err).context("build plex client"))?
        .map(Arc::new);
    // The one Jellyfin client, built only from the settings row the boot overlay
    // read and handed to every bundle below.
    let jellyfin = movies::build_jellyfin(&cfg.jellyfin, egress.clone())
        .map_err(|err| anyhow::anyhow!(err).context("build jellyfin client"))?
        .map(Arc::new);

    // The one TMDB provider: the movie and TV bundles share it, its caches and
    // its rate limit. `None` when TMDB has no key.
    let tmdb = movies::build_tmdb(&cfg.metadata.tmdb)
        .map_err(|err| anyhow::anyhow!(err).context("build TMDB provider"))?
        .map(Arc::new);

    // Music-library collaborators (MusicBrainz + the bus + optional Plex). `None`
    // when Settings → Media servers sets no MusicBrainz contact:
    // the music surface then stays unwired and its routes / tools fail closed,
    // mirroring the movie / tv legs.
    let music_collaborators = match music::build_collaborators(
        storage.clone(),
        &cfg,
        Arc::clone(&event_bus),
        adapter_cache.clone(),
        plex.clone(),
        jellyfin.clone(),
    ) {
        Ok(Some(collaborators)) => Some(Arc::new(collaborators)),
        Ok(None) => {
            tracing::warn!("{MUSIC_DISABLED}");
            None
        }
        Err(err) => return Err(anyhow::anyhow!(err).context("build music collaborators")),
    };
    // The one lock every adoption, album rescan, album the boot pass over
    // unrecorded files judges, movie or TV import landing and music import
    // replacement takes its turn on.
    let adoptions = music_collaborators
        .as_ref()
        .map_or_else(cider_import::AdoptionLock::default, |music| {
            music.adoptions()
        });
    let refile_turns = adoptions.clone();
    let split_turns = adoptions.clone();

    // Movie-library collaborators (TMDB + Plex + the bus). `None` when TMDB has
    // no key: the movie surface stays unwired and its routes / tools fail closed.
    let collaborators = tmdb
        .clone()
        .map(|tmdb| {
            MovieCollaborators::build(
                storage.clone(),
                tmdb,
                Arc::clone(&event_bus),
                adapter_cache.clone(),
                plex.clone(),
                jellyfin.clone(),
                adoptions.clone(),
            )
        })
        .map_or_else(
            || {
                tracing::warn!("{MOVIES_DISABLED}");
                None
            },
            |collaborators| {
                tracing::info!("movie library configured");
                Some(Arc::new(collaborators))
            },
        );
    // The REST `cider_api::ArtistLibrary` port; the unsize coercion happens at
    // the typed binding (no `as` cast). `None` when no music-metadata provider is
    // configured, leaving the surface failing closed.
    let artist_library: Option<Arc<dyn cider_api::ArtistLibrary>> =
        music_collaborators.clone().map(|c| {
            let library: Arc<dyn cider_api::ArtistLibrary> = c;
            library
        });

    let movie_library: Option<Arc<dyn cider_api::MovieLibrary>> = collaborators.clone().map(|c| {
        let library: Arc<dyn cider_api::MovieLibrary> = c;
        library
    });

    // TV-library collaborators. One `Arc<TvCollaborators>` backs the `/api/series` port and both
    // background loops; `None` when no series-metadata provider is configured.
    let tv_collaborators = build_tv_collaborators(
        &storage,
        tmdb.as_ref(),
        &event_bus,
        &adapter_cache,
        plex.as_ref(),
        jellyfin.as_ref(),
        &adoptions,
    );
    // The REST `cider_api::SeriesLibrary` port; the unsize coercion happens at
    // the typed binding (no `as` cast). `None` when no series-metadata provider
    // is configured, leaving the surface failing closed.
    let series_library: Option<Arc<dyn cider_api::SeriesLibrary>> =
        tv_collaborators.clone().map(|c| {
            let library: Arc<dyn cider_api::SeriesLibrary> = c;
            library
        });

    let loop_publisher = Arc::clone(&library_publisher);

    // The credential probes the metadata, Plex and Jellyfin settings routes run
    // before they store a row; a save that passes restarts cider.
    let probe: Arc<dyn cider_api::CredentialProbe> = Arc::new(credential_probe::Prober::new(
        cfg.clone(),
        adapter_cache.clone(),
    ));

    // Request-orchestration collaborators: the composite port the
    // `/api/request/*` create + `/api/admin/requests*` decision routes build a
    // `RequestService` from. Wired over the same movie / TV bundles (so it shares
    // their metadata providers + library-add path) and the shared storage. A
    // missing bundle leaves that target kind failing closed.
    let request_collaborators = Arc::new(requests::RequestCollaborators::new(
        storage.clone(),
        Arc::clone(&event_bus),
        collaborators.clone(),
        tv_collaborators.clone(),
        library_publisher,
    ));
    let removal_reconcile = Arc::clone(&request_collaborators);
    // The unsize coercion happens at the typed binding (no `as` cast).
    let request_api: Arc<dyn cider_api::RequestOps> = request_collaborators;
    let request_ops: Option<Arc<dyn cider_api::RequestOps>> = Some(request_api);

    // Browse-discovery port for the public `/api/request/browse/*` surface. Built
    // over the movie / TV bundles' metadata providers; the unsize coercion happens
    // at the typed binding (no `as` cast). A missing bundle answers that media
    // type's browse with a 503.
    let browse_provider: Option<Arc<dyn cider_api::BrowseProvider>> = {
        let bundle = Arc::new(requests::BrowseCollaborators::new(
            collaborators.as_ref().map(|movies| movies.tmdb()),
            tv_collaborators.as_ref().map(|tv| tv.series()),
        ));
        let provider: Arc<dyn cider_api::BrowseProvider> = bundle;
        Some(provider)
    };

    // The watched-media cleanup engine, shared by the run-now REST route
    // and the daily loop over the one Plex client (unconfigured Plex is a 503 on
    // run-now, an idle loop otherwise).
    let cleanup_port: Arc<dyn cider_api::CleanupPort> = Arc::new(cleanup::CleanupEngine::new(
        storage.clone(),
        Arc::clone(&event_bus),
        Arc::clone(&loop_publisher),
        plex.clone(),
    ));

    // Artwork proxy: cache under the data dir (the DB file's parent). The
    // managed cider-http client (never raw reqwest) is built lazily on the first
    // cache miss inside the cache.
    let artwork = cider_api::ArtworkCache::new(cfg.data_dir());

    // Trusted-proxy / cookie-scheme trust surface, built and validated in
    // `load_config` and threaded in.
    warn_on_insecure_cookie_exposure(&cfg, &trust);

    // First-run library-scan pipeline: built before the router so
    // its confident-adopt collaborators back BOTH the review-adopt executor the
    // router wires and the background scan engine spawned below (one pipeline, two
    // trait objects).
    let scan_review_decisions = ReviewDecisionLock::default();
    // Fingerprints decode in a child copy of this binary, never here.
    let ciderd = std::env::current_exe()
        .inspect_err(|err| {
            tracing::warn!(
                error = %err,
                "ciderd's own path did not read, so the library scan and the re-judge of recorded files compare no audio by fingerprint",
            );
        })
        .ok();
    let fingerprints = ciderd
        .clone()
        .map(cider_import::settle::fingerprint::Program::new);
    let rejudge_fingerprints = ciderd.map(cider_import::settle::fingerprint::Program::new);
    let scan_pipeline = Arc::new(library_scan_pipeline::CiderScanPipeline::new(
        storage.clone(),
        Arc::clone(&event_bus),
        Arc::clone(&loop_publisher),
        library_scan_pipeline::ScanCollaborators {
            movie: collaborators.clone(),
            tv: tv_collaborators.clone(),
            music: music_collaborators.clone(),
            fingerprints,
        },
        adoptions,
        scan_review_decisions.clone(),
    ));
    let scan_executor: Arc<dyn cider_api::ScanReviewExecutor> = scan_pipeline.clone();

    let (router, bootstrap_token) = cider_api::build_router(RouterDeps {
        storage: storage.clone(),
        verifier,
        service_name: SERVICE_NAME,
        version: CRATE_VERSION,
        events: events.clone(),
        adapter_cache: adapter_cache.clone(),
        movies: movie_library,
        cleanup: cleanup_port,
        scan_review_executor: scan_executor,
        scan_review_decisions,
        series: series_library,
        artists: artist_library,
        event_bus: Arc::clone(&event_bus),
        egress: egress.clone(),
        trust,
        artwork,
        request_ops,
        browse: browse_provider,
        probe,
        security_status,
        restart: restart.clone(),
    });

    // Surface the one-time bootstrap token in the startup log so an
    // operator can retrieve it on a clean deploy, but only while the first-run
    // gate is open: once a credentialed admin exists the token is inert and
    // logging it would leak a useless secret into the journal. Emitted from the
    // ciderd target so the production default filter (ciderd=info) shows it.
    let admin_exists = storage
        .users()
        .credentialed_admin_exists()
        .await
        .context("check first-run bootstrap gate")?;
    if !admin_exists {
        tracing::info!(
            bootstrap_token = %bootstrap_token,
            "first-run admin bootstrap token: POST /api/bootstrap with this token to create \
             the initial admin (no longer logged once an admin exists)",
        );
    }

    // The hard-link check runs at boot and again after every download-client or
    // root-folder write, for the life of the process. Advisory only, so it is
    // spawned rather than awaited.
    tokio::spawn(hardlink_probe::run(
        storage.clone(),
        adapter_cache.clone(),
        events.clone(),
    ));
    let scan_hub = events.clone();
    tokio::spawn(queue_poll::run(
        storage.clone(),
        adapter_cache.clone(),
        events,
    ));
    // Failed-download reconciliation loop: qBittorrent never signals a bad grab,
    // so an errored/stalled/vanished download would otherwise leave its grab stuck
    // `grabbed` forever, blocking re-search of its target (the no-double-grab gate
    // keys off an open grab). This loop retires those grabs — status → `failed`,
    // release blocklisted, per-child `Failed` history (none for a Soulseek peer's
    // fault), and the dead torrent + its partial files removed from the client.
    // It re-reads the `reconcile_settings` row each tick, so the cadence,
    // policy, and enabled flag all apply without a restart — always spawned, idle while the row is disabled, like the
    // cleanup loop. The write boundary rejects a zero interval.
    let search_wakes = SearchWakes::default();
    tokio::spawn(reconcile::run(
        storage.clone(),
        adapter_cache.clone(),
        search_wakes.clone(),
    ));
    // Orphan `.tmp` sweep: reclaims staged temp files an
    // interrupted or SIGKILLed import stranded under a library root. The loop's
    // first tick is the startup sweep; it then re-reads the sweep cadence and the
    // `.tmp` min-age from the `reconcile_settings` row each tick, so a
    // change applies without a restart. The per-root delete is guarded and
    // fail-closed inside `cleanup_orphan_tmps`, so an unmounted root (the music
    // root is a separate filesystem here) is skipped, never mistaken for a
    // directory full of orphans.
    tokio::spawn(orphan_sweep::run(storage.clone()));
    // Library file-row reconciliation: retire `*_files` rows whose file was
    // deleted out-of-band so the media goes file-less and re-acquirable again. Its
    // own slow, guarded sweep loop, independent of the grab reconciler above.
    tokio::spawn(file_reconcile::run_file_reconcile_loop(storage.clone()));
    tokio::spawn(requests::run_removal_reconcile_loop(removal_reconcile));
    // Background indexer health re-probe, so a dead indexer is found without a
    // manual `/test`.
    tokio::spawn(indexer_health::run_health_reprobe_loop(
        storage.clone(),
        adapter_cache.clone(),
    ));
    // Download-client egress verdicts: the same block-and-mark leg, minus
    // the probe. It never dials — the reconcile loop retires open grabs against
    // the live queue, so a second background dialer's transient failures would
    // feed that destructive path — it only records WHY a blocked client is
    // refused, behind the health pill Settings already renders.
    tokio::spawn(download_client_health::run_egress_verdict_loop(
        storage.clone(),
        egress,
    ));
    // An slskd hung half way through a disconnect is asked to reconnect,
    // never restarted.
    tokio::spawn(soulseek_reconnect::run(
        storage.clone(),
        adapter_cache.clone(),
    ));
    // The watched-media cleanup loop is DB-driven, not a fixed-interval
    // job: it re-reads the `cleanup_settings` row every poll so a policy or
    // cadence change applies without a restart, and stays idle until enabled.
    tokio::spawn(cleanup::run_cleanup_loop(
        storage.clone(),
        Arc::clone(&event_bus),
        Arc::clone(&loop_publisher),
        plex.clone(),
    ));
    // First-run library scan: the walk → parse → match → adopt
    // engine, spawned like the other DB-driven background loops and idle until an
    // operator starts a scan. Wired even when some providers are unconfigured —
    // those media types route their units to review as no-match rather than
    // silently skipping, so a misconfiguration stays visible. Built before the
    // acquisition-loop blocks below consume the collaborator bundles.
    {
        let scan_seam: Arc<dyn library_scan::ScanPipeline> = scan_pipeline.clone();
        let scan_engine = Arc::new(library_scan::LibraryScanEngine::new(
            storage.clone(),
            scan_hub,
            scan_seam,
        ));
        tokio::spawn(library_scan::run_library_scan_loop(scan_engine));
        tokio::spawn(library_scan_pipeline::run_review_rejudge(
            Arc::clone(&scan_pipeline),
            plex,
        ));
    }
    // The boot re-file moves each grabbed episode file onto the episode its
    // release's title names; shutdown waits for it up to the drain deadline,
    // so a stop rarely falls between the record of its moves and their renames.
    let refile = tv_collaborators.as_ref().map(|tv| {
        let storage = storage.clone();
        let notifiers = tv.notifiers().to_vec();
        tokio::spawn(async move {
            cider_import::tv::refile::run(&storage, &notifiers, &refile_turns, Timestamp::now())
                .await;
        })
    });
    // Awaited at shutdown, as the re-file is, so a stop rarely falls between
    // the record of its moves and their unlinks.
    let (splitting, split_done) = tokio::sync::oneshot::channel::<()>();
    let split = music_collaborators.as_ref().map(|music| {
        let storage = storage.clone();
        let notifiers = music.notifiers().to_vec();
        tokio::spawn(async move {
            // Dropped however the split ends, which starts the recording below.
            let _splitting = splitting;
            cider_import::music::folder_split::run(
                &storage,
                &notifiers,
                &split_turns,
                Timestamp::now(),
            )
            .await;
        })
    });
    // The split first, so a file is judged in the folder it ends in; the
    // re-judge of recorded files next, so a file lying unrecorded may take a
    // track it emptied. Awaited at shutdown like the split, and told of the
    // stop, after which it starts nothing.
    let boot_stopping = Arc::new(AtomicBool::new(false));
    let recording = music_collaborators.as_ref().map(|music| {
        let music = Arc::clone(music);
        let library = Arc::clone(&loop_publisher);
        let stopping = Arc::clone(&boot_stopping);
        tokio::spawn(async move {
            split_done.await.ok();
            music
                .rejudge_recorded_files(
                    library.as_ref(),
                    rejudge_fingerprints.as_ref(),
                    &stopping,
                    Timestamp::now(),
                )
                .await;
            music
                .record_unrecorded_files(library.as_ref(), Timestamp::now())
                .await;
        })
    });
    // Each acquisition loop below re-reads its cadence (and per-tick window) from
    // the `webhooks_settings` row every cycle, so an
    // import-poll / RSS-sync / re-search / episode-sync change applies without a
    // restart.
    //
    // A leg with no bundle here gets its loops when a metadata save restarts
    // cider.
    if let Some(collaborators) = &collaborators {
        library_loops::start_movie(collaborators, &loop_publisher, &search_wakes);
    }
    if let Some(tv_collaborators) = &tv_collaborators {
        library_loops::start_tv(tv_collaborators, &loop_publisher, &search_wakes);
    }
    if let Some(music_collaborators) = &music_collaborators {
        library_loops::start_music(music_collaborators, &loop_publisher, &search_wakes);
    }
    let listener = tokio::net::TcpListener::bind(cfg.server.bind_address())
        .await
        .with_context(|| format!("bind {}", cfg.server.bind_address()))?;
    tracing::info!(addr = %cfg.server.bind_address(), "listening");
    let stop = serve_until_stopped(
        listener,
        router,
        restart,
        cfg.server.shutdown_timeout(),
        &boot_stopping,
    )
    .await?;

    if let Some(refile) = refile {
        finish_boot_pass(refile, "episode re-file", stop.deadline).await;
    }
    if let Some(split) = split {
        finish_boot_pass(split, "album folder split", stop.deadline).await;
    }
    if let Some(recording) = recording {
        finish_boot_pass(
            recording,
            "re-judge of recorded and recording of unrecorded album files",
            stop.deadline,
        )
        .await;
    }
    storage.close().await;
    tracing::info!("ciderd stopped");
    Ok(stop)
}

async fn serve_until_stopped(
    listener: tokio::net::TcpListener,
    router: axum::Router,
    restart: cider_api::RestartTrigger,
    bound: Duration,
    boot_passes_stopping: &AtomicBool,
) -> Result<Stop> {
    let stopped = Arc::new(AtomicBool::new(false));
    let drain = Arc::new(tokio::sync::Notify::new());
    let shutdown = {
        let drain = Arc::clone(&drain);
        async move { drain.notified().await }
    };
    let mut server = tokio::spawn(
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown)
        .into_future(),
    );
    shutdown_or_restart(restart, Arc::clone(&stopped)).await;
    boot_passes_stopping.store(true, Ordering::Release);
    let deadline = Instant::now() + bound;
    drain.notify_one();
    match tokio::time::timeout_at(deadline.into(), &mut server).await {
        Ok(joined) => joined
            .context("join the server task")?
            .context("axum serve")?,
        Err(elapsed) => {
            server.abort();
            tracing::warn!(
                bound_secs = bound.as_secs(),
                %elapsed,
                "connections still open at the shutdown deadline were cut",
            );
        }
    }
    let exit = if stopped.load(Ordering::Acquire) {
        Exit::Stopped
    } else {
        Exit::Restart
    };
    Ok(Stop { exit, deadline })
}

async fn finish_boot_pass(pass: tokio::task::JoinHandle<()>, label: &str, deadline: Instant) {
    if !pass.is_finished() {
        tracing::info!(pass = label, "waiting for a boot pass to finish");
    }
    match tokio::time::timeout_at(deadline.into(), pass).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => tracing::error!(pass = label, error = %err, "a boot pass task failed"),
        Err(_elapsed) => {
            tracing::warn!(
                pass = label,
                "a boot pass was still running at the shutdown deadline"
            );
        }
    }
}

fn build_tv_collaborators(
    storage: &Storage,
    tmdb: Option<&Arc<TmdbProvider>>,
    event_bus: &Arc<cider_events::EventBus>,
    adapter_cache: &cider_search::AdapterCache,
    plex: Option<&Arc<cider_mediaserver::PlexClient>>,
    jellyfin: Option<&Arc<cider_mediaserver::JellyfinClient>>,
    adoptions: &cider_import::AdoptionLock,
) -> Option<Arc<TvCollaborators>> {
    tmdb.map(|tmdb| {
        TvCollaborators::build(
            storage.clone(),
            Arc::<TmdbProvider>::clone(tmdb),
            Arc::clone(event_bus),
            adapter_cache.clone(),
            plex.cloned(),
            jellyfin.cloned(),
            adoptions.clone(),
        )
    })
    .map_or_else(
        || {
            tracing::warn!("{SERIES_DISABLED}");
            None
        },
        |tv_collaborators| {
            tracing::info!("tv library + import + rss sync configured");
            Some(Arc::new(tv_collaborators))
        },
    )
}

// Detection reflects whether the SPA is *actually* embedded, not which feature flag enabled it.
fn warn_if_release_without_spa() {
    if !cfg!(debug_assertions) && !cider_api::spa_embedded() {
        tracing::warn!("{}", WARNING_NO_WEB_EMBEDDED);
    }
}

// Reads the file itself, not `serve`'s parsed `CiderdConfig`, whose
// `#[serde(default)]` scalars cannot tell a present key from a defaulted one.
// An absent file warns nothing, and neither does one whose legacy blocks do not
// parse as `LegacyDomains` (a mistyped value in an ignored block): no warning
// below is worth failing a boot over.
fn warn_on_stale_legacy_config(config_path: &std::path::Path) {
    if !config_path.exists() {
        return;
    }
    let Ok(probe) = load_toml::<config::LegacyDomains>(config_path) else {
        return;
    };
    let stale = config::stale_legacy_domains(&probe);
    if !stale.is_empty() {
        let domains = stale.join(", ");
        tracing::warn!(
            stale_domains = %domains,
            config = %config_path.display(),
            "legacy ciderd.toml still carries settings for DB-backed config domains ({domains}); \
             these sections are PARSED BUT IGNORED — their live values come from the settings rows \
             (edited in the Settings UI). Enter the values there once, then remove the stale \
             sections from the TOML.",
        );
    }
    if config::legacy_cutover_present(&probe) {
        tracing::warn!(
            config = %config_path.display(),
            "legacy ciderd.toml still carries a [cutover] block, which nothing reads, so this \
             section is PARSED BUT IGNORED — remove it from the TOML.",
        );
    }
    if config::legacy_calendar_present(&probe) {
        tracing::warn!(
            config = %config_path.display(),
            "legacy ciderd.toml still carries a [calendar] block; calendar-feed links take no \
             default expiry, so this section is PARSED BUT IGNORED — remove it from the TOML.",
        );
    }
    if config::legacy_auth_key_present(&probe) {
        tracing::warn!(
            config = %config_path.display(),
            "legacy ciderd.toml still sets [auth] api_key_hmac_key; api keys are signed only by \
             the api_key_pepper file in the data dir, so this key is PARSED BUT IGNORED — remove \
             it from the TOML.",
        );
    }
    if config::legacy_tvdb_present(&probe) {
        tracing::warn!(
            config = %config_path.display(),
            "legacy ciderd.toml still carries a [metadata.tvdb] block; TVDB is no longer a \
             metadata provider, so this section and any API key in it are PARSED BUT IGNORED — \
             remove it from the TOML.",
        );
    }
}

// `cookie_secure = auto` with an empty `trusted_proxies` is the exposed shape regardless of bind: the bind type only tailors the operator remedy.
#[derive(Debug, PartialEq, Eq)]
enum CookieExposure {
    // Bound loopback-only: forwarded scheme/client headers are ignored until the proxy peer is trusted.
    Loopback,
    NonLoopback,
}

// Returns `None` when `cookie_secure` is pinned or a trusted proxy is configured, since forwarded scheme then drives the `Secure` decision.
fn classify_cookie_exposure(cfg: &CiderdConfig, trust: &TrustConfig) -> Option<CookieExposure> {
    if trust.cookie_secure() != CookieSecureMode::Auto || !trust.trusted_proxies().is_empty() {
        return None;
    }
    let host = cfg.server.host.as_str();
    let loopback_only =
        host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    Some(if loopback_only {
        CookieExposure::Loopback
    } else {
        CookieExposure::NonLoopback
    })
}

// With `cookie_secure = auto` and no trusted proxies, cookies land without the `Secure` attribute and the login throttle degrades.
fn warn_on_insecure_cookie_exposure(cfg: &CiderdConfig, trust: &TrustConfig) {
    match classify_cookie_exposure(cfg, trust) {
        Some(CookieExposure::Loopback) => tracing::warn!(
            host = %cfg.server.host,
            "serving on a loopback address with cookie_secure=auto and no trusted_proxies: if a \
             reverse proxy fronts this bind, its forwarded scheme/client headers are now IGNORED \
             until the proxy's peer address is added to trusted_proxies (or --trusted-proxy) — auth \
             cookies will be set WITHOUT the Secure attribute and login throttling degrades to \
             per-proxy.",
        ),
        Some(CookieExposure::NonLoopback) => tracing::warn!(
            host = %cfg.server.host,
            "serving on a non-loopback address with cookie_secure=auto and no trusted_proxies: auth \
             cookies will be set WITHOUT the Secure attribute, and per-client login throttling \
             degrades to per-peer (every client behind one hop shares a single throttle bucket). For \
             an https deployment, front ciderd with a reverse proxy that sets X-Forwarded-Proto and \
             add that proxy's address to trusted_proxies.",
        ),
        None => {}
    }
}

impl Cli {
    fn load_config(&self) -> Result<(CiderdConfig, TrustConfig)> {
        let mut cfg: CiderdConfig = if self.config.exists() {
            load_toml(&self.config)
                .with_context(|| format!("load config {}", self.config.display()))?
        } else {
            tracing::info!(
                path = %self.config.display(),
                "no config file; falling back to defaults + flags",
            );
            CiderdConfig::default()
        };
        if let Some(host) = self.host.as_deref() {
            host.clone_into(&mut cfg.server.host);
        }
        if let Some(port) = self.port {
            cfg.server.port = port;
        }
        // `--data-dir` sets `storage.path` to `<data-dir>/cider.db`, winning over
        // a TOML `[storage] path`. This runs
        // before `Storage::open` and `pepper::resolve`, both of which anchor
        // `instance_key` and the pepper to `storage.path.parent()` — so the DB and
        // both secret files always colocate under the resolved data dir.
        if let Some(dir) = self.data_dir.as_deref() {
            cfg.storage.path = dir.join(cider_storage::DB_FILE_NAME);
        }
        // A non-empty `--trusted-proxy` list replaces the TOML list wholesale; an
        // empty CLI list leaves the TOML value untouched (zero-TOML parity: the
        // whole trust surface is configurable from the command line alone).
        if !self.trusted_proxy.is_empty() {
            cfg.server.trusted_proxies.clone_from(&self.trusted_proxy);
        }
        if let Some(mode) = self.cookie_secure {
            cfg.server.cookie_secure = mode;
        }
        // Build the trust surface once, eagerly: a bad `trusted_proxies` value is
        // a visible startup error here rather than a silently-dropped prefix at
        // request time, and the validated config threads into `serve` unre-parsed.
        let trust = TrustConfig::new(cfg.server.trusted_proxies.clone(), cfg.server.cookie_secure)
            .map_err(anyhow::Error::new)
            .context("invalid [server] trusted_proxies entry")?;
        Ok((cfg, trust))
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{Cli, CookieExposure, classify_cookie_exposure};
    use crate::config::CiderdConfig;
    use cider_api::TrustConfig;
    use cider_common::config::CookieSecureMode;
    use cider_common::tracing as cider_tracing;
    use clap::Parser;
    use clap::error::ErrorKind;
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::Command;
    use tempfile::NamedTempFile;

    fn parse_cli(args: &[&str]) -> Cli {
        // clap requires the binary name as argv[0].
        let mut owned: Vec<String> = vec![SERVICE_NAME.to_owned()];
        for a in args {
            owned.push((*a).to_owned());
        }
        Cli::try_parse_from(owned).expect("parse cli")
    }

    const SERVICE_NAME: &str = "ciderd";

    const LOG_FILTER_CHILD_ENV: &str = "CIDERD_TEST_LOG_FILTER_CHILD";
    const LOG_FILTER_CHILD_TEST: &str = "test::production_log_filter_child";

    // The production subscriber, and the `log` bridge it installs, are
    // process-global, so they run in a child copy of this test binary that
    // executes only `production_log_filter_child`, never beside the parallel
    // suite. Records go through the real `log` -> tracing-log path lofty uses.
    #[test]
    fn production_log_filter_drops_lofty_warnings_but_no_other_crates() {
        let output = Command::new(std::env::current_exe().expect("test binary path"))
            .args([LOG_FILTER_CHILD_TEST, "--exact", "--ignored", "--nocapture"])
            .env(LOG_FILTER_CHILD_ENV, "1")
            .env_remove("RUST_LOG")
            .output()
            .expect("run the log-filter child test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "the log-filter child test must pass; stdout:\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stderr),
        );
        assert!(
            stdout.contains("MARK_lofty_error_bridged"),
            "a lofty ERROR sent through the `log` bridge must reach the production log; \
             stdout:\n{stdout}",
        );
        assert!(
            !stdout.contains("MARK_lofty_warn_bridged"),
            "a lofty WARN sent through the `log` bridge must not reach the production log; \
             stdout:\n{stdout}",
        );
        assert!(
            stdout.contains("MARK_other_crate_warn_bridged"),
            "another crate's WARN sent through the `log` bridge must reach the production \
             log; stdout:\n{stdout}",
        );
    }

    #[test]
    fn production_log_filter_shows_file_delete_records_but_no_other_api_info() {
        let output = Command::new(std::env::current_exe().expect("test binary path"))
            .args([LOG_FILTER_CHILD_TEST, "--exact", "--ignored", "--nocapture"])
            .env(LOG_FILTER_CHILD_ENV, "1")
            .env_remove("RUST_LOG")
            .output()
            .expect("run the log-filter child test");
        let stdout = String::from_utf8_lossy(&output.stdout);

        assert_eq!(
            (true, true, false),
            (
                output.status.success(),
                stdout.contains("MARK_file_delete_info"),
                stdout.contains("MARK_cider_api_info"),
            ),
            "an INFO line from cider_api::file_delete must reach the production log and \
             one from elsewhere in cider_api must not; stdout:\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stderr),
        );
    }

    #[test]
    #[ignore = "runs only as the child process of the production_log_filter_* tests"]
    fn production_log_filter_child() {
        if std::env::var_os(LOG_FILTER_CHILD_ENV).is_some() {
            assert!(
                cider_tracing::init(SERVICE_NAME, cider_tracing::CIDERD_FILTER_DIRECTIVES),
                "the child process installs its first and only subscriber",
            );
            log::warn!(target: "lofty::id3::v2::read", "MARK_lofty_warn_bridged");
            log::error!(target: "lofty::id3::v2::read", "MARK_lofty_error_bridged");
            log::warn!(target: "rustls::common_state", "MARK_other_crate_warn_bridged");
            tracing::info!(target: "cider_api::file_delete", "MARK_file_delete_info");
            tracing::info!(target: "cider_api::router", "MARK_cider_api_info");
        }
    }

    #[test]
    fn missing_config_falls_back_to_defaults() {
        let cli = parse_cli(&["--config", "/nonexistent/path/cfg.toml"]);
        let (cfg, _trust) = cli.load_config().expect("load");
        assert_eq!("127.0.0.1", cfg.server.host);
        assert_eq!(8080, cfg.server.port);
    }

    #[test]
    fn cli_host_and_port_override_config_file() {
        let mut file = NamedTempFile::new().expect("temp");
        writeln!(
            file,
            "host = \"10.0.0.1\"\nport = 1111\n\n[storage]\npath = \"/tmp/db.sqlite\"",
        )
        .expect("write");
        let path = file.path().to_str().expect("utf8 path").to_owned();
        let cli = parse_cli(&["--config", &path, "--host", "0.0.0.0", "--port", "9090"]);
        let (cfg, _trust) = cli.load_config().expect("load");
        assert_eq!("0.0.0.0", cfg.server.host);
        assert_eq!(9090, cfg.server.port);
        assert_eq!(PathBuf::from("/tmp/db.sqlite"), cfg.storage.path);
    }

    #[test]
    fn apikey_create_refuses_a_read_only_flag() {
        let refused = Cli::try_parse_from([
            SERVICE_NAME,
            "apikey",
            "create",
            "--name",
            "ci",
            "--read-only",
        ])
        .map(|_cli| ())
        .map_err(|error| error.kind());

        assert_eq!(
            Err(ErrorKind::UnknownArgument),
            refused,
            "`apikey create` takes no `--read-only`: every key it mints is an admin key",
        );
    }

    #[test]
    fn malformed_config_returns_error() {
        let mut file = NamedTempFile::new().expect("temp");
        writeln!(file, "this is not [valid toml = oops").expect("write");
        let path = file.path().to_str().expect("utf8 path").to_owned();
        let cli = parse_cli(&["--config", &path]);
        let result = cli.load_config();
        assert!(result.is_err(), "malformed config must be a hard error");
    }

    #[test]
    fn data_dir_sets_storage_path_and_anchors_secrets() {
        let cli = parse_cli(&[
            "--config",
            "/nonexistent/path/cfg.toml",
            "--data-dir",
            "/var/lib/cider",
        ]);
        let (cfg, _trust) = cli.load_config().expect("load");
        assert_eq!(PathBuf::from("/var/lib/cider/cider.db"), cfg.storage.path);
        // instance_key, the api-key pepper, and the artwork cache all anchor to
        // storage.path.parent(); with --data-dir that parent is the flag value,
        // so the DB and both secret files colocate under it.
        assert_eq!(
            Some(std::path::Path::new("/var/lib/cider")),
            cfg.storage.path.parent(),
        );
    }

    #[test]
    fn data_dir_configures_storage_with_no_config_file() {
        let cli = parse_cli(&[
            "--config",
            "/nonexistent/path/cfg.toml",
            "--data-dir",
            "/srv/cider-data",
        ]);
        let (cfg, _trust) = cli.load_config().expect("load");
        assert_eq!(PathBuf::from("/srv/cider-data/cider.db"), cfg.storage.path);
    }

    #[test]
    fn data_dir_flag_overrides_toml_storage_path() {
        let mut file = NamedTempFile::new().expect("temp");
        writeln!(file, "[storage]\npath = \"/tmp/toml-configured.db\"").expect("write");
        let path = file.path().to_str().expect("utf8 path").to_owned();
        let cli = parse_cli(&["--config", &path, "--data-dir", "/var/lib/cider"]);
        let (cfg, _trust) = cli.load_config().expect("load");
        assert_eq!(
            PathBuf::from("/var/lib/cider/cider.db"),
            cfg.storage.path,
            "the flag wins over an explicit TOML [storage] path (flag > TOML > default)",
        );
    }

    #[test]
    fn no_data_dir_flag_preserves_toml_storage_path() {
        let mut file = NamedTempFile::new().expect("temp");
        writeln!(file, "[storage]\npath = \"/tmp/toml-configured.db\"").expect("write");
        let path = file.path().to_str().expect("utf8 path").to_owned();
        let cli = parse_cli(&["--config", &path]);
        let (cfg, _trust) = cli.load_config().expect("load");
        assert_eq!(PathBuf::from("/tmp/toml-configured.db"), cfg.storage.path);
    }

    #[test]
    fn relative_data_dir_is_preserved_as_given() {
        let cli = parse_cli(&[
            "--config",
            "/nonexistent/path/cfg.toml",
            "--data-dir",
            "data",
        ]);
        let (cfg, _trust) = cli.load_config().expect("load");
        assert_eq!(PathBuf::from("data/cider.db"), cfg.storage.path);
        assert_eq!(
            Some(std::path::Path::new("data")),
            cfg.storage.path.parent(),
        );
    }

    #[test]
    fn cli_trusted_proxies_replace_the_config_file_list() {
        let mut file = NamedTempFile::new().expect("temp");
        writeln!(
            file,
            "trusted_proxies = [\"10.0.0.0/8\"]\n\n[storage]\npath = \"/tmp/db.sqlite\"",
        )
        .expect("write");
        let path = file.path().to_str().expect("utf8 path").to_owned();
        let cli = parse_cli(&[
            "--config",
            &path,
            "--trusted-proxy",
            "192.168.0.0/16",
            "--trusted-proxy",
            "172.16.0.0/12",
        ]);
        let (cfg, _trust) = cli.load_config().expect("load");
        assert_eq!(
            vec!["192.168.0.0/16".to_owned(), "172.16.0.0/12".to_owned()],
            cfg.server.trusted_proxies,
            "a non-empty CLI list replaces the TOML list wholesale",
        );
    }

    #[test]
    fn no_cli_trusted_proxy_flags_preserve_the_config_file_list() {
        let mut file = NamedTempFile::new().expect("temp");
        writeln!(
            file,
            "trusted_proxies = [\"10.0.0.0/8\"]\n\n[storage]\npath = \"/tmp/db.sqlite\"",
        )
        .expect("write");
        let path = file.path().to_str().expect("utf8 path").to_owned();
        let cli = parse_cli(&["--config", &path]);
        let (cfg, _trust) = cli.load_config().expect("load");
        assert_eq!(
            vec!["10.0.0.0/8".to_owned()],
            cfg.server.trusted_proxies,
            "an empty CLI list leaves the TOML list untouched",
        );
    }

    #[test]
    fn an_invalid_cli_trusted_proxy_is_a_hard_error() {
        let cli = parse_cli(&[
            "--config",
            "/nonexistent/path/cfg.toml",
            "--trusted-proxy",
            "not-a-cidr",
        ]);
        let result = cli.load_config();
        assert!(
            result.is_err(),
            "an unparseable trusted-proxy value must be a visible startup error, not a silent skip",
        );
    }

    #[test]
    fn cli_cookie_secure_overrides_the_default() {
        let cli = parse_cli(&[
            "--config",
            "/nonexistent/path/cfg.toml",
            "--cookie-secure",
            "always",
        ]);
        let (cfg, _trust) = cli.load_config().expect("load");
        assert_eq!(CookieSecureMode::Always, cfg.server.cookie_secure);
    }

    fn config_with_host(host: &str) -> CiderdConfig {
        let mut cfg = CiderdConfig::default();
        cfg.server.host = host.to_owned();
        cfg
    }

    #[test]
    fn cookie_exposure_flags_loopback_bind_as_reverse_proxy_footgun() {
        let cfg = config_with_host("127.0.0.1");
        assert_eq!(
            Some(CookieExposure::Loopback),
            classify_cookie_exposure(&cfg, &TrustConfig::default()),
            "auto + no trusted proxies on a loopback bind still warns (colocated proxy case)",
        );
    }

    #[test]
    fn cookie_exposure_flags_non_loopback_bind() {
        let cfg = config_with_host("0.0.0.0");
        assert_eq!(
            Some(CookieExposure::NonLoopback),
            classify_cookie_exposure(&cfg, &TrustConfig::default()),
            "auto + no trusted proxies on a routable bind warns with the direct-exposure wording",
        );
    }

    #[test]
    fn cookie_exposure_silent_when_scheme_is_pinned() {
        let cfg = config_with_host("0.0.0.0");
        let trust = TrustConfig::new(Vec::new(), CookieSecureMode::Always).expect("valid trust");
        assert_eq!(
            None,
            classify_cookie_exposure(&cfg, &trust),
            "a pinned cookie_secure leaves the Secure decision explicit — nothing to warn about",
        );
    }
}

#[cfg(test)]
mod boot_clients_test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::sync::Arc;

    use cider_common::config::SecretString;
    use cider_common::settings_validation::EgressPolicy;
    use cider_events::{BusConfig, EventBus};
    use cider_mediaserver::LibraryNotifier;
    use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
    use cider_search::AdapterCache;
    use cider_storage::test_util::{TestStorage, storage};

    use crate::config::{CiderdConfig, JellyfinBlock, PlexBlock};
    use crate::movies::{self, MovieCollaborators};
    use crate::tv::TvCollaborators;

    // The composition root builds one Plex and one Jellyfin client and hands
    // them to every bundle, so each bundle refreshes through those very
    // clients, Plex first, never a second pair built beside them.
    #[tokio::test]
    async fn every_bundle_serves_the_one_boot_plex_and_jellyfin_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let events = Arc::new(bus);
        let mut config = CiderdConfig::default();
        config.metadata.tmdb.api_key = Some(SecretString::new("key".to_owned()));
        config.metadata.music.user_agent = Some("cider/0.1.0 (you@example.com)".to_owned());
        let plex = movies::build_plex(
            &PlexBlock {
                url: Some("http://127.0.0.1:1".to_owned()),
                token: Some(SecretString::new("plex-token".to_owned())),
                ..PlexBlock::default()
            },
            EgressPolicy::new(true),
        )
        .expect("the Plex block builds")
        .map(Arc::new);
        let jellyfin = movies::build_jellyfin(
            &JellyfinBlock {
                url: Some("http://127.0.0.1:1".to_owned()),
                api_key: Some(SecretString::new("jellyfin-key".to_owned())),
            },
            EgressPolicy::new(true),
        )
        .expect("the Jellyfin block builds")
        .map(Arc::new);

        let movie = MovieCollaborators::build(
            storage.clone(),
            crate::movies::build_tmdb(&config.metadata.tmdb)
                .expect("the TMDB block builds")
                .map(Arc::new)
                .expect("a TMDB key builds the provider"),
            Arc::clone(&events),
            AdapterCache::default(),
            plex.clone(),
            jellyfin.clone(),
            cider_import::AdoptionLock::default(),
        );
        let tv = TvCollaborators::build(
            storage.clone(),
            crate::movies::build_tmdb(&config.metadata.tmdb)
                .expect("the TMDB block builds")
                .map(
                    |tmdb| -> Arc<dyn cider_metadata::SeriesMetadataProviderCore> {
                        Arc::new(tmdb)
                    },
                )
                .expect("a TMDB key builds the provider"),
            Arc::clone(&events),
            AdapterCache::default(),
            plex.clone(),
            jellyfin.clone(),
            cider_import::AdoptionLock::default(),
        );
        let music = crate::music::build_collaborators(
            storage.clone(),
            &config,
            Arc::clone(&events),
            AdapterCache::default(),
            plex.clone(),
            jellyfin.clone(),
        )
        .expect("build the music bundle")
        .expect("a User-Agent-configured config wires the music bundle");

        let plex: Arc<dyn LibraryNotifier> = plex.expect("a Plex client");
        let jellyfin: Arc<dyn LibraryNotifier> = jellyfin.expect("a Jellyfin client");
        for (leg, served) in [
            ("movie", movie.notifiers()),
            ("tv", tv.notifiers()),
            ("music", music.notifiers()),
        ] {
            assert!(
                matches!(
                    served,
                    [first, second] if Arc::ptr_eq(first, &plex) && Arc::ptr_eq(second, &jellyfin)
                ),
                "the {leg} bundle serves the boot Plex client, then the boot Jellyfin client",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn the_movie_and_tv_bundles_share_one_tmdb_provider() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        let events = Arc::new(bus);
        let tmdb = Arc::new(
            TmdbProvider::create(TmdbConfig::new("key".to_owned()).expect("config"))
                .expect("provider"),
        );

        let movie = MovieCollaborators::build(
            storage.clone(),
            Arc::clone(&tmdb),
            Arc::clone(&events),
            AdapterCache::default(),
            None,
            None,
            cider_import::AdoptionLock::default(),
        );
        let tv = super::build_tv_collaborators(
            &storage,
            Some(&tmdb),
            &events,
            &AdapterCache::default(),
            None,
            None,
            &cider_import::AdoptionLock::default(),
        )
        .expect("a TMDB provider wires the TV bundle");

        assert_eq!(
            (true, Arc::as_ptr(&tmdb).cast::<()>()),
            (
                Arc::ptr_eq(&movie.tmdb(), &tmdb),
                Arc::as_ptr(&tv.series()).cast::<()>(),
            ),
            "both bundles hold the one provider",
        );
        storage.close().await;
    }
}
