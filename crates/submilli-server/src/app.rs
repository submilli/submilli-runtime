use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::{
    Router,
    extract::{Request, State},
    http::StatusCode,
    middleware,
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{MethodRouter, delete, get, post},
};
use interpreter::runtime::{
    EmbeddingProvider, HttpClient, LlmProvider, ReqwestHttpClient, RuntimeConfig, StoreData,
    install_runtime_host_functions,
};
use interpreter::{PackageDeclaration, ScriptImports};
use submilli_blueprint::Blueprint;
use submilli_build::{ArtifactMetadata, PackageStore, PackageStoreError};
use submilli_shared::embedding::{
    BlueprintEmbeddingProvider, EmbeddingDispatch, HttpEmbeddingDispatch,
    HttpEmbeddingDispatchError,
};
use submilli_shared::llm::{
    BlueprintLlmProvider, HttpModelDispatch, HttpModelDispatchError, ModelDispatch,
};
use submilli_shared::mcp_auth::{McpGrantStore, SecretStoreGrants};
use submilli_shared::secret_store::SecretStore;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use wasmtime::{Engine, Linker, Module};

use crate::ServerConfig;
use crate::auth::{Access, AuthConfig, Guard};
use crate::blueprint::BlueprintStore;
#[cfg(test)]
use crate::blueprint::InMemoryBlueprintStore;
use crate::config::{OAuthProvider, VolumeTable};
use crate::domain::idempotent_request::ResponseRetention;
use crate::graceful_shutdown::GracefulShutdownTracker;
use crate::idempotency::Coordinator;

use crate::mcp::{
    BlueprintServiceCache, McpCatalog, discover_all, discover_selected, new_service_cache,
};
use crate::session_manager::{
    CapabilitySettings, DEFAULT_MAX_ALL_EXECUTIONS_EMBEDDING_TOKENS,
    DEFAULT_MAX_ALL_EXECUTIONS_TOKENS, DEFAULT_MAX_CONCURRENCY, DEFAULT_MAX_EMBEDDING_CONCURRENCY,
    EmbeddingSettings, HttpClientFactory, LlmSettings, SessionKvSettings, SessionManager,
};
use crate::session_store::DurableSessionStore;
use submilli_shared::mcp::discovery::{DiscoveryAuth, DiscoveryError};

#[cfg(test)]
type McpSetup = Arc<dyn Fn() -> std::result::Result<(), DiscoveryError> + Send + Sync>;

use submilli_shared::mcp_token::OAuthTokenManager;

/// How often the background reaper sweeps for expired sessions.
const REAP_INTERVAL: Duration = Duration::from_secs(30);

/// Long-lived engine amortises Cranelift init cost across requests.
#[derive(Clone)]
pub struct AppState {
    inner: Arc<AppStateInner>,
}

type LlmDispatchFactory = Arc<
    dyn Fn(
            Arc<Blueprint>,
            Option<Arc<dyn SecretStore>>,
            Arc<interpreter::runtime::NetworkPolicy>,
        ) -> std::result::Result<HttpModelDispatch, HttpModelDispatchError>
        + Send
        + Sync,
>;

type EmbeddingDispatchFactory = Arc<
    dyn Fn(
            Arc<Blueprint>,
            Option<Arc<dyn SecretStore>>,
            Arc<interpreter::runtime::NetworkPolicy>,
        ) -> std::result::Result<HttpEmbeddingDispatch, HttpEmbeddingDispatchError>
        + Send
        + Sync,
>;

/// A pre-database secret-store directory, and the cipher that sealed it.
struct LegacySecrets {
    directory: PathBuf,
    cipher: Option<Arc<submilli_shared::secret_store::SecretCipher>>,
}

struct AppStateInner {
    boot_lock: AsyncMutex<()>,
    booted: AtomicBool,
    router_ready: AtomicBool,
    graceful_shutdown: Arc<GracefulShutdownTracker>,
    database: Option<Arc<crate::database::ServerDatabase>>,
    audit: crate::audit::AuditLog,
    auth: Arc<AuthConfig>,
    engine: Engine,
    base_linker: Linker<StoreData>,
    runtime: RuntimeConfig,
    blueprints: Arc<dyn BlueprintStore>,
    unit_of_work: Arc<dyn crate::application::unit_of_work::UnitOfWorkFactory>,
    history_objects: Option<Arc<crate::adapters::history::HistoryObjects>>,
    durable_execution: bool,
    /// How long an asked call waits under a Blueprint that sets none.
    approval_timeout: std::time::Duration,
    max_durable_runs: usize,
    recovery_wakeup: Arc<Notify>,
    secret_store: Option<Arc<dyn SecretStore>>,
    secret_cipher: Option<Arc<submilli_shared::secret_store::SecretCipher>>,
    /// A pre-database secret-store directory startup imports.
    legacy_secrets: Option<LegacySecrets>,
    /// Mints/rotates `@mcp/<server>` OAuth access tokens, and holds the grant
    /// store. `Some` only when secrets are available (OAuth grants have nowhere
    /// to live otherwise).
    oauth_tokens: Option<Arc<OAuthTokenManager>>,
    session_manager: Arc<SessionManager>,
    session_store: Arc<dyn DurableSessionStore>,
    /// Mediates `Idempotency-Key` reservations against the ledger it owns.
    idempotency: Arc<Coordinator>,
    /// Per-blueprint MCP services, built lazily and evicted on blueprint change.
    /// Poison means a panic may have interrupted service registration or eviction.
    /// AGENTS.md permits poisoned-lock panics rather than reusing partial state;
    /// the panic that caused poisoning is still subject to the no-panic policy.
    mcp_services: BlueprintServiceCache,
    /// `Host` headers the MCP endpoint accepts (DNS-rebinding guard). `None`
    /// leaves rmcp's loopback-only default in place.
    mcp_allowed_hosts: Option<Vec<String>>,
    /// Configured OAuth client apps, matched by authorization-server host.
    mcp_oauth_providers: Arc<Vec<OAuthProvider>>,
    /// Outbound HTTP for the OAuth handlers (discovery + code exchange).
    oauth_http: Arc<dyn HttpClient>,
    /// The outbound-address policy every client the server builds starts from:
    /// script HTTP, model providers, MCP servers, OAuth exchanges.
    network_policy: Arc<interpreter::stdlib::http::NetworkPolicy>,
    /// Per-blueprint discovered `@mcp/<server>` catalogs (the typed import
    /// surface), built lazily on first execute and evicted on blueprint change.
    /// Poison may leave the catalog map and its generation partly updated.
    /// AGENTS.md permits panicking on poisoned access instead of recovering that
    /// state; it does not permit the panic that caused poisoning.
    mcp_catalogs: Mutex<HashMap<String, Arc<McpCatalog>>>,
    mcp_catalog_generation: AtomicU64,
    package_store: PackageStore,
    /// Where package installs read the GitHub token from; read on each
    /// install so a replaced file takes effect without a restart.
    github_token_file: Option<PathBuf>,
    /// Poison may leave the package map and eviction generation inconsistent.
    /// AGENTS.md permits poisoned-lock panics rather than reusing partial state;
    /// the panic that caused poisoning is still subject to the no-panic policy.
    prepared_packages: Mutex<HashMap<String, Arc<PreparedBlueprintPackages>>>,
    /// Bumped by every eviction. A prepare snapshots it before reading the
    /// store and only caches its result if no eviction happened in between:
    /// the artifacts it read may otherwise be the ones the eviction retired.
    prepared_generation: AtomicU64,
    /// The documentation each blueprint revision lets programs see.
    docs_scopes: crate::docs_scopes::DocsScopeCache,
    /// Signalled by `POST /v1/shutdown`; awaited by `serve` to drain gracefully.
    shutdown: Arc<Notify>,
    /// Bound address, set by `serve` once the listener is up. Reported by status.
    bind_addr: OnceLock<SocketAddr>,
    /// An embedder-supplied override for the outbound model dispatch, shared by
    /// every blueprint's provider. `None` — the default — means
    /// [`AppState::llm_provider_for`] builds the real per-blueprint HTTP one.
    llm_dispatch: Option<Arc<dyn ModelDispatch>>,
    llm_dispatch_factory: LlmDispatchFactory,
    /// The embedding counterpart of `llm_dispatch`.
    embedding_dispatch: Option<Arc<dyn EmbeddingDispatch>>,
    embedding_dispatch_factory: EmbeddingDispatchFactory,
    #[cfg(test)]
    mcp_setup: McpSetup,
}

impl AppState {
    /// Initialize shared SQLite state before constructing the application.
    /// A supplied non-SQLite blueprint store is a startup source, not live storage.
    pub async fn new(config: ServerConfig) -> Result<Self> {
        Self::with_dispatch_factories(
            config,
            Arc::new(HttpModelDispatch::new),
            Arc::new(HttpEmbeddingDispatch::new),
        )
        .await
    }

    #[cfg(test)]
    async fn with_llm_dispatch_factory(
        config: ServerConfig,
        llm_dispatch_factory: LlmDispatchFactory,
    ) -> Result<Self> {
        Self::with_dispatch_factories(
            config,
            llm_dispatch_factory,
            Arc::new(HttpEmbeddingDispatch::new),
        )
        .await
    }

    #[cfg(test)]
    async fn with_embedding_dispatch_factory(
        config: ServerConfig,
        embedding_dispatch_factory: EmbeddingDispatchFactory,
    ) -> Result<Self> {
        Self::with_dispatch_factories(
            config,
            Arc::new(HttpModelDispatch::new),
            embedding_dispatch_factory,
        )
        .await
    }

    async fn with_dispatch_factories(
        mut config: ServerConfig,
        llm_dispatch_factory: LlmDispatchFactory,
        embedding_dispatch_factory: EmbeddingDispatchFactory,
    ) -> Result<Self> {
        config
            .durable_objects
            .validate()
            .map_err(anyhow::Error::msg)?;
        let database = config.resolve_database().await?;
        if config.durable_execution && (database.is_ephemeral() || config.session_cipher.is_none())
        {
            anyhow::bail!(
                "durable_execution requires a persistent database and session encryption key"
            );
        }
        if config.max_durable_runs == Some(0) {
            anyhow::bail!("max_durable_runs must be positive");
        }
        // An embedder's own store keeps its secrets; only the database imports.
        let legacy_secrets_present = match (&config.secret_store_dir, &config.secret_store) {
            (Some(directory), None) => {
                crate::adapters::secret_store::legacy::LegacySecretDirectory::holds_sealed_files(
                    directory,
                )?
            }
            _ => false,
        };
        if database.is_ephemeral()
            && (config.blueprint_dir.is_some()
                || config.session_store_dir.is_some()
                || legacy_secrets_present)
        {
            anyhow::bail!("directory import requires a persistent SQLite database");
        }
        config.session_cipher = config
            .session_cipher
            .or_else(|| database.ephemeral_cipher());
        if let Some(source) = config.blueprints.take() {
            if source
                .database()
                .is_some_and(|owner| Arc::ptr_eq(&owner, &database))
            {
                config.blueprints = Some(source);
            } else {
                let target = crate::blueprint::SqliteBlueprintStore::new(database.clone(), None);
                for name in source.list().await? {
                    let yaml = source
                        .get_yaml(&name)
                        .await?
                        .context("blueprint disappeared during initialization")?;
                    let blueprint = source
                        .get(&name)
                        .await?
                        .context("cannot initialize an unusable blueprint")?;
                    target
                        .upsert_yaml(crate::blueprint::StoredBlueprint::new(blueprint, yaml))
                        .await?;
                }
                config.blueprints = Some(Arc::new(target));
            }
        } else {
            let target = crate::blueprint::SqliteBlueprintStore::new(
                database.clone(),
                config.blueprint_dir.clone(),
            );
            target.migrate().await?;
            config.blueprints = Some(Arc::new(target));
        }
        config.database = Some(database.clone());
        submilli_shared::mcp::schema_registry::initialize_builtin_packs();
        let blueprints = config.blueprints.context(
            "AppState requires a prepared blueprint store; supply ServerConfig.blueprints",
        )?;
        let audit = config
            .audit_log
            .unwrap_or_else(|| crate::audit::AuditLog::new(config.audit, None));
        let runtime = config.runtime;
        let engine = server_engine(&runtime)?;
        // Retained runs can have deadlines even when new runs do not.
        crate::execution_timeout::start_ticker(&engine)?;
        let mut base_linker = Linker::<StoreData>::new(&engine);
        install_runtime_host_functions(&mut base_linker)?;
        // One HTTP client (connection pool) is built per session for isolation —
        // see `SessionManager`. The factory captures the server-wide SSRF policy.
        let policy = Arc::new(config.network_policy);
        let http_client_factory: HttpClientFactory = {
            let policy = Arc::clone(&policy);
            Arc::new(move || {
                Arc::new(ReqwestHttpClient::new(Arc::clone(&policy))) as Arc<dyn HttpClient>
            })
        };
        let mcp_oauth_providers = Arc::new(config.mcp_oauth_providers);
        // Outbound HTTP for the OAuth handlers (discovery + code exchange), same
        // SSRF policy.
        let oauth_http =
            Arc::new(ReqwestHttpClient::new(Arc::clone(&policy))) as Arc<dyn HttpClient>;

        // The only place the volume root and its directories are created: a
        // configured root must already be there, the default one is made now.
        let volume_root = crate::config::VolumeRoot::from_config(config.volume_root);
        volume_root.prepare()?;
        let history_objects = if !database.is_ephemeral()
            && (config.durable_execution
                || crate::adapters::history::HistoryObjects::has_retained_runs(&database).await?)
        {
            let cipher = config.session_cipher.clone().ok_or_else(|| {
                anyhow::anyhow!("retained recorded runs require their encryption key")
            })?;
            Some(
                crate::adapters::history::HistoryObjects::open(
                    database.clone(),
                    volume_root.durable_objects_dir(),
                    cipher,
                    config.durable_objects,
                )
                .await?,
            )
        } else {
            None
        };
        let session_root = volume_root.sessions_dir();
        let session_store_dir = config.session_store_dir;
        let session_store = Arc::new(crate::session_store::SqliteSessionStore::new(
            database.clone(),
            session_store_dir.clone(),
            session_root.clone(),
        ));
        let session_manager = Arc::new(
            SessionManager::new(
                &volume_root,
                Arc::new(crate::volumes::VolumeRegistry::in_root(
                    config.volumes,
                    &volume_root,
                )),
                http_client_factory,
                Arc::clone(&session_store),
                CapabilitySettings {
                    session_kv: SessionKvSettings::new(config.session_kv_limits),
                    llm: LlmSettings::new(
                        config.llm_limits,
                        config
                            .max_llm_tokens
                            .unwrap_or(DEFAULT_MAX_ALL_EXECUTIONS_TOKENS),
                        config
                            .max_llm_concurrency
                            .unwrap_or(DEFAULT_MAX_CONCURRENCY),
                    ),
                    embedding: EmbeddingSettings::new(
                        config.embedding_limits,
                        config
                            .max_embedding_tokens
                            .unwrap_or(DEFAULT_MAX_ALL_EXECUTIONS_EMBEDDING_TOKENS),
                        config
                            .max_embedding_concurrency
                            .unwrap_or(DEFAULT_MAX_EMBEDDING_CONCURRENCY),
                    ),
                },
            )
            .with_history_objects(history_objects.clone())
            .with_cipher(config.session_cipher.clone())
            .with_response_retention(ResponseRetention {
                ttl: config
                    .idempotency_retention
                    .unwrap_or(ResponseRetention::default().ttl),
                keep_last: config
                    .idempotency_keep_last
                    .unwrap_or(ResponseRetention::default().keep_last),
            })
            .with_max_suspended_runs(
                config
                    .max_suspended_runs
                    .unwrap_or(crate::runs::DEFAULT_MAX_SUSPENDED_RUNS),
            )
            .with_max_last_run_size(
                config
                    .max_last_run_size
                    .unwrap_or(crate::session_manager::DEFAULT_MAX_LAST_RUN_BYTES),
            )
            .with_audit(audit.clone()),
        );

        let generation = database.generation()?;
        let unit_of_work: Arc<dyn crate::application::unit_of_work::UnitOfWorkFactory> =
            Arc::new(crate::adapters::unit_of_work::SqliteUnitOfWorkFactory {
                database,
                session_root: session_root.clone(),
                cipher: config.session_cipher.clone(),
            });
        let idempotency = Arc::new(
            Coordinator::new(unit_of_work.clone(), generation)
                .with_last_runs(session_manager.last_runs().clone()),
        );

        // An embedder's store holds both secrets and grants, as the CLI's does,
        // and keeps its own; otherwise both live in the database, sealed with
        // the session cipher, which imports the pre-database directory.
        let (secret_store, mcp_grants, legacy_directory) = match config.secret_store {
            Some(store) => (
                Some(Arc::clone(&store)),
                Some(Arc::new(SecretStoreGrants::new(store)) as Arc<dyn McpGrantStore>),
                None,
            ),
            None if config.session_cipher.is_some() => (
                Some(
                    Arc::new(crate::adapters::secret_store::DatabaseSecretStore::new(
                        unit_of_work.clone(),
                    )) as Arc<dyn SecretStore>,
                ),
                Some(
                    Arc::new(crate::adapters::mcp_grant_store::DatabaseGrantStore::new(
                        unit_of_work.clone(),
                    )) as Arc<dyn McpGrantStore>,
                ),
                config.secret_store_dir,
            ),
            None => (None, None, config.secret_store_dir),
        };
        // Dedicated HTTP client (its own pool) for token-endpoint exchanges,
        // governed by the same SSRF policy as script-issued requests.
        let oauth_tokens = mcp_grants.map(|grants| {
            let http = Arc::new(ReqwestHttpClient::new(Arc::clone(&policy))) as Arc<dyn HttpClient>;
            Arc::new(OAuthTokenManager::new(
                grants,
                secret_store.clone(),
                http,
                Arc::clone(&mcp_oauth_providers),
            ))
        });
        let legacy_secrets = legacy_directory.map(|directory| LegacySecrets {
            directory,
            cipher: config.session_cipher.clone(),
        });

        let state = Self {
            inner: Arc::new(AppStateInner {
                boot_lock: AsyncMutex::new(()),
                booted: AtomicBool::new(false),
                router_ready: AtomicBool::new(false),
                graceful_shutdown: Arc::new(GracefulShutdownTracker::default()),
                database: config.database,
                audit,
                auth: Arc::new(config.auth),
                network_policy: Arc::clone(&policy),
                engine,
                base_linker,
                runtime,
                blueprints,
                unit_of_work,
                history_objects,
                durable_execution: config.durable_execution,
                approval_timeout: config
                    .approval_timeout
                    .unwrap_or(crate::runs::DEFAULT_APPROVAL_TIMEOUT),
                max_durable_runs: config.max_durable_runs.unwrap_or(4),
                recovery_wakeup: Arc::new(Notify::new()),
                secret_store,
                secret_cipher: config.session_cipher.clone(),
                legacy_secrets,
                oauth_tokens,
                session_manager,
                session_store,
                idempotency,
                mcp_services: new_service_cache(),
                mcp_allowed_hosts: config.mcp_allowed_hosts,
                mcp_oauth_providers,
                oauth_http,
                mcp_catalogs: Mutex::new(HashMap::new()),
                mcp_catalog_generation: AtomicU64::new(0),
                package_store: layered_package_store(
                    config.package_store_root,
                    config.package_fallback_root,
                ),
                github_token_file: config.github_token_file,
                prepared_packages: Mutex::new(HashMap::new()),
                prepared_generation: AtomicU64::new(0),
                docs_scopes: crate::docs_scopes::DocsScopeCache::default(),
                shutdown: Arc::new(Notify::new()),
                bind_addr: OnceLock::new(),
                llm_dispatch: config.llm_dispatch,
                llm_dispatch_factory,
                embedding_dispatch: config.embedding_dispatch,
                embedding_dispatch_factory,
                #[cfg(test)]
                mcp_setup: Arc::new(|| Ok(())),
            }),
        };
        Ok(state)
    }

    /// Rehydrate persisted sessions and sweep orphan directories. Await once
    /// before serving so reconnects resolve and stale directories are reclaimed.
    /// The executing Tokio runtime must have its time driver enabled.
    pub async fn boot(&self) -> Result<(), crate::session_manager::BootError> {
        if self.inner.booted.load(Ordering::Acquire) {
            return Ok(());
        }
        let _boot_guard = self.inner.boot_lock.lock().await;
        if self.inner.booted.load(Ordering::Acquire) {
            return Ok(());
        }
        // Before sessions resume: a finalizer or recovered run must not link
        // wasm built by another compiler. A package that cannot be rebuilt is
        // logged and left unavailable; it does not take the others down.
        self.reconcile_installed_packages();
        self.session_manager()
            .set_finalizer_executor(Arc::new(AppFinalizerExecutor(Arc::downgrade(&self.inner))));
        self.inner.session_manager.boot().await?;
        self.import_legacy_secrets().await?;
        self.inner.idempotency.recover().await.map_err(|error| {
            crate::session_manager::BootError::Idempotency(crate::blueprint::StoreError::Io(
                error.to_string(),
            ))
        })?;
        // After recovery, which may forget last runs, and before any run can
        // stage a spill file.
        self.last_runs()
            .sweep()
            .await
            .map_err(crate::session_manager::BootError::LastRuns)?;
        let retained = {
            let mut unit = self.units().begin().await.map_err(|error| {
                crate::session_manager::BootError::Idempotency(crate::blueprint::StoreError::Io(
                    error.to_string(),
                ))
            })?;
            unit.list_runs(crate::application::sessions::recovery::RunQuery {
                recovery: Some(crate::application::sessions::recovery::RecoveryFilter::Retained),
                limit: 1,
                ..Default::default()
            })
            .await
            .map_err(|error| {
                crate::session_manager::BootError::Idempotency(crate::blueprint::StoreError::Io(
                    error.to_string(),
                ))
            })?
        };
        // Lost managed roots must remain missing until recovery has checked them.
        // New sessions still provision their volumes on first use.
        if retained.is_empty() {
            self.inner.session_manager.volume_registry().prepare();
        }
        self.start_reaper();
        self.start_run_recovery();
        self.inner.booted.store(true, Ordering::Release);
        Ok(())
    }

    fn reconcile_installed_packages(&self) {
        let report = self.package_store().reconcile_installed();
        if !report.rebuilt.is_empty() {
            tracing::info!(
                packages = %report.rebuilt.join(", "),
                schema_version = submilli_build::ARTIFACT_SCHEMA_VERSION,
                "recompiled installed packages for the current artifact schema"
            );
            self.evict_all_prepared_packages();
        }
        for failure in &report.failures {
            tracing::error!(
                package = %failure.name,
                schema_version = failure.schema_version,
                error = %failure.detail,
                "installed package is unavailable"
            );
        }
    }

    /// Bring a pre-database secret-store directory into the database, once,
    /// and say while its archive still holds the old values.
    async fn import_legacy_secrets(&self) -> Result<(), crate::session_manager::BootError> {
        let (Some(legacy), Some(database)) = (&self.inner.legacy_secrets, &self.inner.database)
        else {
            return Ok(());
        };
        let directory = crate::adapters::secret_store::legacy::LegacySecretDirectory::new(
            legacy.directory.clone(),
            legacy.cipher.clone(),
            database.path().to_path_buf(),
        );
        let imported = crate::application::secrets::import::ImportSecrets::new(
            self.inner.unit_of_work.as_ref(),
            &directory,
        )
        .execute()
        .await
        .map_err(crate::session_manager::BootError::Secrets)?;
        if imported != Default::default() {
            tracing::info!(
                secrets = imported.secrets,
                grants = imported.grants,
                directory = %legacy.directory.display(),
                "imported the secret-store directory into the database and archived it"
            );
        }
        for skipped in &imported.skipped {
            tracing::warn!(
                entry = %skipped.entry,
                reason = %skipped.reason,
                "a secret-store entry was not imported; it remains in the archive"
            );
        }
        for archive in crate::adapters::secret_store::legacy::LegacySecretDirectory::archives(
            &legacy.directory,
        ) {
            tracing::warn!(
                archive = %archive.display(),
                "an archived secret store still holds the values it had when imported, so \
                 secrets deleted and MCP grants revoked since can be recovered from it with \
                 the secret-store key; remove it once a rollback is no longer needed"
            );
        }
        Ok(())
    }

    async fn ready_for_router(&self) -> Result<(), crate::session_manager::BootError> {
        if self
            .database()
            .is_some_and(|database| !database.is_ephemeral())
        {
            self.boot().await?;
        }
        if self.inner.router_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        let _boot_guard = self.inner.boot_lock.lock().await;
        if self.inner.router_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        if !self.inner.booted.load(Ordering::Acquire) {
            self.inner.session_manager.validate_stores().await?;
            self.import_legacy_secrets().await?;
            self.start_reaper();
        }
        self.inner.router_ready.store(true, Ordering::Release);
        Ok(())
    }

    pub(crate) fn history_objects(&self) -> Option<&Arc<crate::adapters::history::HistoryObjects>> {
        self.inner.history_objects.as_ref()
    }

    pub(crate) fn durable_execution(&self) -> bool {
        self.inner.durable_execution
    }

    /// How long a call an ask rule matches waits for its approver under `blueprint`.
    pub(crate) fn approval_timeout(
        &self,
        blueprint: &submilli_blueprint::Blueprint,
    ) -> std::time::Duration {
        blueprint
            .approval_timeout
            .unwrap_or(self.inner.approval_timeout)
    }
    pub(crate) fn units(&self) -> Arc<dyn crate::application::unit_of_work::UnitOfWorkFactory> {
        self.inner.unit_of_work.clone()
    }
    pub(crate) fn wake_recovery(&self) {
        self.inner.recovery_wakeup.notify_one();
    }

    fn start_run_recovery(&self) {
        let weak = Arc::downgrade(&self.inner);
        let wakeup = self.inner.recovery_wakeup.clone();
        let capacity = self.inner.max_durable_runs;
        let shutdown = self.graceful_shutdown();
        let Some(token) = shutdown.admit() else {
            return;
        };
        tokio::spawn(async move {
            let _token = token;
            crate::recovery::supervise(
                move || weak.upgrade().map(|inner| AppState { inner }),
                wakeup,
                capacity,
                shutdown.draining(),
            )
            .await;
        });
    }

    fn start_reaper(&self) {
        // This private caller always supplies the fixed 30-second constant;
        // configuration and callbacks cannot replace it. Public startup/router
        // entry points require a timer-enabled Tokio runtime.
        self.inner
            .session_manager
            .spawn_reaper(REAP_INTERVAL)
            .expect("fixed 30-second reaper interval fits the timer deadline");
    }

    pub(crate) fn graceful_shutdown(&self) -> Arc<GracefulShutdownTracker> {
        Arc::clone(&self.inner.graceful_shutdown)
    }

    /// Handle `serve` awaits for graceful shutdown; `POST /v1/shutdown` signals it.
    pub fn shutdown_signal(&self) -> Arc<Notify> {
        Arc::clone(&self.inner.shutdown)
    }

    /// Record the bound address once the listener is up (idempotent).
    pub fn set_bind_addr(&self, addr: SocketAddr) {
        let _ = self.inner.bind_addr.set(addr);
    }

    pub(crate) fn bind_addr(&self) -> Option<SocketAddr> {
        self.inner.bind_addr.get().copied()
    }

    pub fn audit(&self) -> &crate::audit::AuditLog {
        &self.inner.audit
    }

    pub fn database(&self) -> Option<Arc<crate::database::ServerDatabase>> {
        self.inner.database.clone()
    }

    pub(crate) fn auth(&self) -> Arc<AuthConfig> {
        Arc::clone(&self.inner.auth)
    }

    pub(crate) fn engine(&self) -> &Engine {
        &self.inner.engine
    }

    pub(crate) fn base_linker(&self) -> &Linker<StoreData> {
        &self.inner.base_linker
    }

    pub(crate) fn runtime(&self) -> &RuntimeConfig {
        &self.inner.runtime
    }

    pub(crate) fn last_runs(&self) -> &Arc<crate::adapters::session::last_run::LastRuns> {
        self.inner.session_manager.last_runs()
    }

    pub(crate) fn blueprints(&self) -> &Arc<dyn BlueprintStore> {
        &self.inner.blueprints
    }

    pub(crate) fn secret_cipher(&self) -> Option<Arc<submilli_shared::secret_store::SecretCipher>> {
        self.inner.secret_cipher.clone()
    }

    pub(crate) fn secret_store(&self) -> Option<&Arc<dyn SecretStore>> {
        self.inner.secret_store.as_ref()
    }

    pub(crate) fn network_policy(&self) -> &Arc<interpreter::stdlib::http::NetworkPolicy> {
        &self.inner.network_policy
    }

    /// The OAuth access-token manager for `@mcp/<server>` calls, present when a
    /// secret store is configured. The MCP transport calls into it to attach a
    /// bearer token and to refresh on a mid-call `401`.
    pub fn oauth_token_manager(&self) -> Option<&Arc<OAuthTokenManager>> {
        self.inner.oauth_tokens.as_ref()
    }

    pub(crate) fn session_manager(&self) -> &Arc<SessionManager> {
        &self.inner.session_manager
    }

    /// The outbound `submilli:llm` provider for one blueprint.
    ///
    /// Built per execute rather than cached: it borrows the blueprint, which is
    /// re-read whenever the blueprint changes, and it resolves credentials from
    /// *that* blueprint's `llm:` rows. Both execution routes funnel through here
    /// so a provider cannot reach one and miss the other.
    ///
    /// An embedder-supplied [`ModelDispatch`] on [`ServerConfig`] overrides the
    /// default; absent one, the real HTTP dispatch is built here against this
    /// blueprint and the configured secret store — the same pair
    /// `StreamableHttpTransport` is built from on both routes. That override is
    /// the seam the tests drive, so it stays; what changed is that its absence
    /// now means "use the real one" rather than "there is no provider".
    ///
    /// Always `Some`, therefore. A deployment with no model configured still
    /// gets a catchable error (R12) — it arrives from the blueprint instead, as
    /// the undeclared-model refusal naming the `llm.models:` block to add, which
    /// is the more actionable of the two.
    ///
    /// `harness_secrets` is this session's trusted bindings, and it is a
    /// parameter rather than state for the same reason it is one on the MCP
    /// transport: `harness:` is a valid source for any `${secrets.X}`, including
    /// an `llm.providers.*.api_key`, and the bindings arrive per session. Omit
    /// them and such a key resolves to nothing — which would surface as a
    /// credential failure on a blueprint that is in fact correct.
    pub(crate) fn llm_provider_for(
        &self,
        blueprint: &Arc<Blueprint>,
        harness_secrets: &Arc<submilli_blueprint::HarnessSecretBindings>,
        network_policy: &Arc<interpreter::runtime::NetworkPolicy>,
    ) -> std::result::Result<Option<Arc<dyn LlmProvider>>, HttpModelDispatchError> {
        let dispatch = match self.inner.llm_dispatch.as_ref() {
            Some(installed) => Arc::clone(installed),
            None => Arc::new(
                (self.inner.llm_dispatch_factory)(
                    Arc::clone(blueprint),
                    self.secret_store().cloned(),
                    Arc::clone(network_policy),
                )?
                .with_harness_secrets(Arc::clone(harness_secrets)),
            ) as Arc<dyn ModelDispatch>,
        };
        Ok(Some(Arc::new(
            BlueprintLlmProvider::new(Arc::clone(blueprint), dispatch)
                .with_max_concurrency(self.inner.session_manager.llm_max_concurrency()),
        )))
    }

    /// The outbound `submilli:embedding` provider for one blueprint, or `None`
    /// when the blueprint declares no embedding aliases (the module is then not
    /// offered, so nothing would reach it). Built per execute for the same
    /// reasons as [`Self::llm_provider_for`], and overridable the same way.
    pub(crate) fn embedding_provider_for(
        &self,
        blueprint: &Arc<Blueprint>,
        harness_secrets: &Arc<submilli_blueprint::HarnessSecretBindings>,
        network_policy: &Arc<interpreter::runtime::NetworkPolicy>,
    ) -> std::result::Result<Option<Arc<dyn EmbeddingProvider>>, HttpEmbeddingDispatchError> {
        if blueprint.embedding.models.is_empty() {
            return Ok(None);
        }
        let dispatch = match self.inner.embedding_dispatch.as_ref() {
            Some(installed) => Arc::clone(installed),
            None => Arc::new(
                (self.inner.embedding_dispatch_factory)(
                    Arc::clone(blueprint),
                    self.secret_store().cloned(),
                    Arc::clone(network_policy),
                )?
                .with_harness_secrets(Arc::clone(harness_secrets)),
            ) as Arc<dyn EmbeddingDispatch>,
        };
        Ok(Some(Arc::new(BlueprintEmbeddingProvider::new(
            blueprint,
            dispatch,
            self.inner.session_manager.embedding_max_concurrency(),
        ))))
    }

    /// The operator-declared volume table, read from the session manager so
    /// the listing endpoint and mount-time resolution share one source.
    pub(crate) fn volumes(&self) -> VolumeTable {
        self.inner.session_manager.volumes()
    }

    pub(crate) fn session_store(&self) -> &Arc<dyn DurableSessionStore> {
        &self.inner.session_store
    }

    pub(crate) fn idempotency(&self) -> &Arc<Coordinator> {
        &self.inner.idempotency
    }

    pub(crate) fn mcp_services(&self) -> &BlueprintServiceCache {
        &self.inner.mcp_services
    }

    pub(crate) fn mcp_allowed_hosts(&self) -> Option<&[String]> {
        self.inner.mcp_allowed_hosts.as_deref()
    }

    pub(crate) fn mcp_oauth_providers(&self) -> &[OAuthProvider] {
        &self.inner.mcp_oauth_providers
    }

    pub(crate) fn oauth_http(&self) -> &Arc<dyn HttpClient> {
        &self.inner.oauth_http
    }

    /// The auth inputs MCP discovery needs, drawn from this server's state.
    fn discovery_auth<'a>(
        &'a self,
        harness_secrets: Option<&'a Arc<submilli_blueprint::HarnessSecretBindings>>,
    ) -> DiscoveryAuth<'a> {
        DiscoveryAuth {
            secret_store: self.secret_store(),
            oauth: self.oauth_token_manager(),
            harness_secrets,
            network_policy: self.network_policy(),
        }
    }

    /// The `@mcp/<server>` catalog for a blueprint, discovered (and cached) on
    /// first use. A blueprint with no `mcp:` block skips discovery entirely.
    pub(crate) async fn mcp_catalog(
        &self,
        blueprint_name: &str,
        blueprint: &Blueprint,
    ) -> std::result::Result<Arc<McpCatalog>, DiscoveryError> {
        // Exercise discovery-error handling without a network dependency in tests.
        #[cfg(test)]
        (self.inner.mcp_setup)()?;
        if blueprint.mcp.is_empty() {
            return Ok(Arc::new(McpCatalog::empty()));
        }
        let generation = self.inner.mcp_catalog_generation.load(Ordering::Acquire);
        let key = mcp_catalog_cache_key(blueprint_name, None);
        if let Some(cached) = self.cached_mcp_catalog(&key) {
            return Ok(cached);
        }
        // Discovery does network I/O, so it runs without the cache lock held; a
        // concurrent first-caller may also discover — the first to insert wins.
        let discovered =
            Arc::new(discover_all(self.discovery_auth(None), blueprint_name, blueprint).await?);
        let mut cache = self
            .inner
            .mcp_catalogs
            .lock()
            .expect("mcp catalog poisoned");
        if self.inner.mcp_catalog_generation.load(Ordering::Acquire) != generation {
            return Ok(discovered);
        }
        Ok(Arc::clone(cache.entry(key).or_insert(discovered)))
    }

    fn cached_mcp_catalog(&self, key: &str) -> Option<Arc<McpCatalog>> {
        self.inner
            .mcp_catalogs
            .lock()
            .expect("mcp catalog poisoned")
            .get(key)
            .map(Arc::clone)
    }

    pub(crate) async fn mcp_catalog_for_imports(
        &self,
        blueprint_name: &str,
        blueprint: &Blueprint,
        servers: &BTreeSet<String>,
        harness_secrets: &Arc<submilli_blueprint::HarnessSecretBindings>,
        network_policy: &Arc<interpreter::runtime::NetworkPolicy>,
    ) -> std::result::Result<Arc<McpCatalog>, DiscoveryError> {
        // Exercise discovery-error handling without a network dependency in tests.
        #[cfg(test)]
        (self.inner.mcp_setup)()?;
        if servers.is_empty() || blueprint.mcp.is_empty() {
            return Ok(Arc::new(McpCatalog::empty()));
        }
        let declared: BTreeSet<String> = servers
            .iter()
            .filter(|server| blueprint.mcp.contains_key(*server))
            .cloned()
            .collect();
        if declared.is_empty() {
            return Ok(Arc::new(McpCatalog::empty()));
        }
        let generation = self.inner.mcp_catalog_generation.load(Ordering::Acquire);
        let key = mcp_catalog_cache_key(blueprint_name, Some(&declared));
        let session_scoped = !harness_secrets.is_empty();
        if !session_scoped && let Some(cached) = self.cached_mcp_catalog(&key) {
            return Ok(cached);
        }
        let discovered = Arc::new(
            discover_selected(
                DiscoveryAuth {
                    network_policy,
                    ..self.discovery_auth(Some(harness_secrets))
                },
                blueprint_name,
                blueprint,
                &declared,
            )
            .await?,
        );
        if session_scoped {
            return Ok(discovered);
        }
        let mut cache = self
            .inner
            .mcp_catalogs
            .lock()
            .expect("mcp catalog poisoned");
        if self.inner.mcp_catalog_generation.load(Ordering::Acquire) != generation {
            return Ok(discovered);
        }
        Ok(Arc::clone(cache.entry(key).or_insert(discovered)))
    }

    pub(crate) fn package_store(&self) -> &PackageStore {
        &self.inner.package_store
    }

    /// The front end scripts and packages compile with: the package store's.
    pub(crate) fn front_end(&self) -> &dyn interpreter::FrontEnd {
        self.inner.package_store.front_end()
    }

    /// The blueprint `name` and the documentation it lets programs see:
    /// built once per revision and set of declared package artifacts, then
    /// shared. A declared package whose artifact does not load is left out.
    pub(crate) async fn docs_scope(
        &self,
        name: &str,
    ) -> Result<
        Option<(
            submilli_blueprint::Blueprint,
            Arc<submilli_shared::docs_scope::DocsScope>,
        )>,
        crate::docs_scopes::DocsScopeError,
    > {
        let Some((blueprint, revision)) = self
            .blueprints()
            .get_with_revision(name)
            .await
            .map_err(crate::docs_scopes::DocsScopeError::Store)?
        else {
            return Ok(None);
        };
        // Loading reads each artifact whole, off the async runtime.
        let store = self.package_store().clone();
        let packages = blueprint.packages.clone();
        let artifacts = tokio::task::spawn_blocking(move || {
            submilli_shared::docs_scope::load_declared(&packages, &store)
        })
        .await
        .map_err(crate::docs_scopes::DocsScopeError::Build)?;
        let scope = self
            .inner
            .docs_scopes
            .get_or_build(&blueprint, revision, artifacts)
            .await
            .map_err(crate::docs_scopes::DocsScopeError::Build)?;
        Ok(Some((blueprint, scope)))
    }

    pub(crate) fn github_token_file(&self) -> Option<&Path> {
        self.inner.github_token_file.as_deref()
    }

    fn cached_prepared_packages(&self, key: &str) -> Option<Arc<PreparedBlueprintPackages>> {
        self.inner
            .prepared_packages
            .lock()
            .expect("prepared package cache poisoned")
            .get(key)
            .map(Arc::clone)
    }

    pub(crate) fn prepared_packages_for_imports(
        &self,
        blueprint_name: &str,
        blueprint: &Blueprint,
        imports: &ScriptImports,
    ) -> std::result::Result<Arc<PreparedBlueprintPackages>, PreparePackagesError> {
        let registry_roots: BTreeSet<String> = imports
            .registry_packages
            .iter()
            .filter(|package| blueprint.packages.contains(*package))
            .cloned()
            .collect();
        let key = format!(
            "{}:git={}:allowed={}",
            prepared_packages_cache_key(blueprint_name, &registry_roots, &imports.stdlib),
            blueprint.git.is_some(),
            join_key_parts(&blueprint.packages)
        );
        if let Some(cached) = self.cached_prepared_packages(&key) {
            return Ok(cached);
        }
        let import_suggestions = submilli_build::import_suggestions::ImportSuggestionSource::new(
            self.package_store().clone(),
            blueprint.packages.clone(),
            blueprint.git.is_some(),
        );
        let generation = self.inner.prepared_generation.load(Ordering::Acquire);
        let mut selected = if registry_roots.is_empty() && imports.stdlib.is_empty() {
            PreparedBlueprintPackages::default()
        } else {
            self.prepare_selected_packages(&registry_roots, &imports.stdlib)?
        };
        if blueprint.git.is_none() {
            selected
                .stdlib_declarations
                .retain(|decl| decl.package_name != "submilli:git");
        }
        selected.import_suggestions = Some(import_suggestions);
        let prepared = Arc::new(selected);
        let mut cache = self
            .inner
            .prepared_packages
            .lock()
            .expect("prepared package cache poisoned");
        if self.inner.prepared_generation.load(Ordering::Acquire) != generation {
            // An eviction (install, uninstall, or a blueprint change) landed
            // while the store was being read; serve this set once and let the
            // next call rebuild from disk.
            return Ok(prepared);
        }
        Ok(Arc::clone(cache.entry(key).or_insert(prepared)))
    }

    fn prepare_selected_packages(
        &self,
        registry_roots: &BTreeSet<String>,
        stdlib_names: &BTreeSet<String>,
    ) -> std::result::Result<PreparedBlueprintPackages, PreparePackagesError> {
        let stdlib_declarations = selected_stdlib_declarations(stdlib_names);
        let mut script_declarations = Vec::with_capacity(registry_roots.len());
        let artifacts = self
            .package_store()
            .load_closure(registry_roots.iter().map(String::as_str))?;
        let mut modules = Vec::with_capacity(artifacts.len());
        for artifact in artifacts {
            let name = artifact.metadata.package_name.clone();
            let module = package_module(&self.inner.engine, &artifact.wasm).map_err(|source| {
                // The artifact came from whichever root holds it, so name that
                // directory rather than the owned root's would-be path.
                let package_dir = self
                    .package_store()
                    .locate(&name)
                    .ok()
                    .flatten()
                    .map(|located| located.dir);
                PreparePackagesError::Module {
                    name: name.clone(),
                    package_dir,
                    source,
                }
            })?;
            if registry_roots.contains(&name) {
                script_declarations.push(artifact.package_declaration.clone());
            }
            modules.push(PreparedPackageModule {
                module,
                declaration: artifact.package_declaration,
                type_info: artifact.type_info,
                metadata: artifact.metadata,
                sources: artifact.sources,
            });
        }
        Ok(PreparedBlueprintPackages {
            import_suggestions: None,
            stdlib_declarations,
            script_declarations,
            modules,
        })
    }

    /// Drop the cached MCP service for a blueprint, taking its live `MCP-Session-Id`
    /// map down with it. Only blueprint *removal* does this — a blueprint update
    /// keeps the service so existing sessions stay connected (the execute path
    /// re-fetches the blueprint per call, so they pick up the new config).
    pub(crate) fn evict_mcp_service(&self, name: &str) {
        self.inner
            .mcp_services
            .lock()
            .expect("mcp service cache poisoned")
            .remove(name);
    }

    /// Drop the discovered `@mcp/<server>` catalog so the next execute rediscovers
    /// it against the current `mcp:` block. Called on blueprint update and removal.
    pub fn evict_mcp_catalog(&self, name: &str) {
        let mut catalogs = self
            .inner
            .mcp_catalogs
            .lock()
            .expect("mcp catalog poisoned");
        self.inner
            .mcp_catalog_generation
            .fetch_add(1, Ordering::AcqRel);
        catalogs.retain(|key, _| !cache_key_belongs_to_blueprint(key, name));
    }

    /// Drop every cached module set. An install can change what any blueprint
    /// resolves — a new transitive dependency, or an owned copy now shadowing a
    /// fallback one — and no cache key records which files a set came from, so
    /// the only sound eviction after an install is a full one.
    pub fn evict_all_prepared_packages(&self) {
        let mut cache = self
            .inner
            .prepared_packages
            .lock()
            .expect("prepared package cache poisoned");
        // Under the lock, so a prepare that checks the generation while
        // holding it sees the bump and the cleared map together.
        self.inner
            .prepared_generation
            .fetch_add(1, Ordering::AcqRel);
        cache.clear();
        // Documentation keys on artifact fingerprints, so this only frees
        // scopes no request will ask for again.
        self.inner.docs_scopes.evict_all();
    }

    /// Drop the prepared package modules cached for blueprint `name`, so the next
    /// run loads them from the package store again, after a blueprint change.
    pub fn evict_prepared_packages(&self, name: &str) {
        let mut cache = self
            .inner
            .prepared_packages
            .lock()
            .expect("prepared package cache poisoned");
        self.inner
            .prepared_generation
            .fetch_add(1, Ordering::AcqRel);
        cache.retain(|key, _| !cache_key_belongs_to_blueprint(key, name));
        // Documentation keys on the blueprint revision, so this only frees
        // scopes no request will ask for again.
        self.inner.docs_scopes.evict_blueprint(name);
    }

    pub(crate) async fn remove_blueprint(
        &self,
        name: &str,
    ) -> Result<bool, crate::application::blueprints::remove::RemoveBlueprintError> {
        let removed = crate::application::blueprints::remove::RemoveBlueprint::new(
            self.inner.unit_of_work.as_ref(),
            &crate::adapters::session::audit_log::SessionAuditLog(Some(self.audit())),
            self,
            self,
            self,
        )
        .execute(name)
        .await?;
        if removed {
            self.session_manager()
                .process_pending_cleanup()
                .await
                .map_err(|error| {
                    crate::application::blueprints::remove::RemoveBlueprintError::Storage(
                        crate::application::error::StoreError::Io(error.to_string()),
                    )
                })?;
        }
        Ok(removed)
    }
}

impl crate::application::blueprints::ports::MCPServer for AppState {
    fn evict(&self, name: &str) {
        self.evict_mcp_service(name);
    }
}

impl crate::application::blueprints::ports::MCPCatalog for AppState {
    fn evict(&self, name: &str) {
        self.evict_mcp_catalog(name);
    }
}

impl crate::application::blueprints::ports::PreparedPackages for AppState {
    fn evict(&self, name: &str) {
        self.evict_prepared_packages(name);
    }
}

fn package_module(engine: &Engine, wasm: &[u8]) -> wasmtime::Result<Module> {
    Module::new(engine, wasm)
}

/// The server runs every guest on the default on-demand allocator, not the
/// pooling allocator. Pooling backs each linear memory and GC heap with a
/// fixed-size slot it can neither grow nor move beyond, so its slot size must be
/// baked into the engine — forcing one global memory ceiling across all tenants
/// and pre-reserving it per slot regardless of load. It also can't honour the
/// growable, movable GC heap our `RuntimeConfig` asks for: a guest heap told it
/// may grow/move walks past its fixed slot during collection and corrupts the
/// host (SUB-555). On-demand allocation is per-store: each run reserves only what
/// it uses and is bounded by its own `TenantLimits`, which lets callers set a
/// different cap per tenant. The instantiation-setup cost pooling would amortise
/// is negligible next to an agent script's multi-second runtime.
fn server_engine(runtime: &RuntimeConfig) -> wasmtime::Result<Engine> {
    Engine::new(&runtime.wasmtime_config())
}

#[derive(Clone, Debug, Default)]
pub struct PreparedBlueprintPackages {
    pub import_suggestions: Option<submilli_build::import_suggestions::ImportSuggestionSource>,
    pub stdlib_declarations: Vec<PackageDeclaration>,
    /// Declarations of the blueprint-listed packages — the script's importable
    /// surface. Closure-only dependencies are linked but not importable.
    pub script_declarations: Vec<PackageDeclaration>,
    /// The full dependency closure in instantiation (topological) order.
    pub modules: Vec<PreparedPackageModule>,
}

#[derive(Clone, Debug)]
pub struct PreparedPackageModule {
    pub module: Module,
    pub declaration: PackageDeclaration,
    pub type_info: interpreter::TypeInfoTable,
    pub metadata: ArtifactMetadata,
    pub sources: Vec<submilli_build::ArtifactSource>,
}

#[derive(Debug)]
pub enum PreparePackagesError {
    Store(PackageStoreError),
    Module {
        name: String,
        /// Where the artifact was read from, when the store could still say.
        package_dir: Option<PathBuf>,
        source: wasmtime::Error,
    },
}

impl fmt::Display for PreparePackagesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PreparePackagesError::Store(err) => err.fmt(f),
            PreparePackagesError::Module {
                name,
                package_dir: Some(package_dir),
                source,
            } => write!(
                f,
                "failed to compile package `{name}` wasm from {}: {source}",
                package_dir.display()
            ),
            PreparePackagesError::Module {
                name,
                package_dir: None,
                source,
            } => write!(f, "failed to compile package `{name}` wasm: {source}"),
        }
    }
}

impl std::error::Error for PreparePackagesError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PreparePackagesError::Store(err) => Some(err),
            PreparePackagesError::Module { .. } => None,
        }
    }
}

impl From<PackageStoreError> for PreparePackagesError {
    fn from(value: PackageStoreError) -> Self {
        Self::Store(value)
    }
}

/// The server's package store: the owned root (defaulted when unset) layered
/// over the optional read-only fallback.
fn layered_package_store(root: Option<PathBuf>, fallback: Option<PathBuf>) -> PackageStore {
    let store = PackageStore::new(root.unwrap_or_else(crate::config::default_package_store_dir));
    match fallback {
        Some(fallback) => store.with_fallback(fallback),
        None => store,
    }
}

/// Build the server router. Requests must run on a Tokio runtime with its time
/// driver enabled; first-request initialization starts the session reaper.
pub fn app(state: AppState) -> Router {
    let boot_state = state.clone();
    let graceful_shutdown = state.graceful_shutdown();
    routes(state.auth(), state.audit().clone())
        .router
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            boot_state,
            ensure_router_ready,
        ))
        .layer(middleware::from_fn_with_state(
            graceful_shutdown,
            crate::graceful_shutdown::run,
        ))
}

async fn ensure_router_ready(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if let Err(error) = state.ready_for_router().await {
        tracing::error!(%error, source = ?std::error::Error::source(&error), "server boot failed");
        return (StatusCode::INTERNAL_SERVER_ERROR, "server startup failed").into_response();
    }
    next.run(request).await
}

/// Every route and the access it requires, in registration order.
pub fn route_table() -> Vec<(&'static str, Access)> {
    routes(
        Arc::new(AuthConfig::Disabled),
        crate::audit::AuditLog::new(
            crate::audit::AuditConfig {
                enabled: false,
                ..Default::default()
            },
            None,
        ),
    )
    .table
}

fn routes(auth: Arc<AuthConfig>, audit: crate::audit::AuditLog) -> Routes {
    use crate::handlers::{
        admin, blueprint, capabilities, execute, last_run, mcp_auth, packages, runs, secret,
        sessions, volumes,
    };

    Routes::new(auth, audit)
        .route("/healthz", Access::Public, get(admin::healthz))
        .route("/v1/status", Access::Admin, get(admin::status))
        .route("/v1/shutdown", Access::Admin, post(admin::shutdown))
        .route("/v1/execute", Access::User, post(execute::handle))
        .route("/v1/sessions", Access::User, post(sessions::create))
        .route(
            "/v1/sessions/{session_id}/finalizers",
            Access::User,
            get(sessions::finalizers),
        )
        .route(
            "/v1/sessions/{session_id}/execute",
            Access::User,
            post(sessions::execute),
        )
        .route(
            "/v1/sessions/{session_id}/rebind",
            Access::User,
            post(sessions::rebind),
        )
        .route(
            "/v1/sessions/{session_id}/last-run",
            Access::User,
            get(last_run::handle),
        )
        .route(
            "/v1/sessions/{session_id}",
            Access::User,
            delete(sessions::disconnect),
        )
        .route(
            "/v1/sessions/{session_id}/packages/search",
            Access::User,
            get(packages::session_search),
        )
        .route(
            "/v1/sessions/{session_id}/packages/docs",
            Access::User,
            get(packages::session_docs),
        )
        .route(
            "/v1/sessions/{session_id}/packages/functions",
            Access::User,
            get(packages::session_functions),
        )
        .route(
            "/v1/runs",
            Access::User,
            get(crate::handlers::durable_runs::list),
        )
        .route(
            "/v1/runs/{run_id}/recover",
            Access::User,
            post(crate::handlers::durable_runs::recover),
        )
        .route("/v1/runs/{run_id}", Access::User, get(runs::get))
        .route("/v1/runs/{run_id}/resume", Access::User, post(runs::resume))
        .route(
            "/v1/approvals",
            Access::Admin,
            get(crate::handlers::approvals::list),
        )
        .route(
            "/v1/approvals/{call_id}",
            Access::Admin,
            get(crate::handlers::approvals::show).post(crate::handlers::approvals::decide),
        )
        .route(
            "/v1/blueprints",
            Access::Admin,
            post(blueprint::add).get(blueprint::list),
        )
        .route(
            "/v1/blueprints/{name}",
            Access::Admin,
            get(blueprint::show)
                .put(blueprint::apply)
                .delete(blueprint::remove),
        )
        // This and the per-blueprint `packages/*` and `builtins*` reads further
        // down are what an agent calls to learn what its blueprint offers, so
        // they need no more than the token that runs code against it.
        .route(
            "/v1/blueprints/{name}/prompt",
            Access::User,
            get(blueprint::prompt),
        )
        .route(
            "/v1/secrets",
            Access::Admin,
            post(secret::put).get(secret::list),
        )
        // Write-only externally: secrets can be stored, listed, and deleted, but
        // never read back over the API. The runtime reads values in-process.
        .route("/v1/secrets/{*key}", Access::Admin, delete(secret::remove))
        .route("/v1/packages", Access::Admin, get(packages::installed))
        .route(
            "/v1/packages/{*name}",
            Access::Admin,
            delete(packages::uninstall),
        )
        .route(
            "/v1/packages/install",
            Access::Admin,
            post(packages::install),
        )
        .route(
            "/v1/blueprints/{name}/packages/search",
            Access::User,
            get(packages::blueprint_search),
        )
        .route(
            "/v1/blueprints/{name}/packages/docs",
            Access::User,
            get(packages::blueprint_docs),
        )
        .route(
            "/v1/blueprints/{name}/packages/functions",
            Access::User,
            get(packages::blueprint_functions),
        )
        .route(
            "/v1/blueprints/{name}/builtins",
            Access::User,
            get(packages::blueprint_builtins),
        )
        .route(
            "/v1/blueprints/{name}/builtins/docs",
            Access::User,
            get(packages::blueprint_builtin_docs),
        )
        .route("/v1/capabilities", Access::Admin, get(capabilities::list))
        // Read-only, and names only: the host directory behind a volume name
        // never crosses this boundary.
        .route("/v1/volumes", Access::Admin, get(volumes::list))
        // Outside `/v1/mcp/{blueprint}/…`, so no blueprint name can shadow them.
        .route("/v1/mcp-grants", Access::Admin, get(mcp_auth::list_grants))
        .route(
            "/v1/mcp-grants/{blueprint}/{server}",
            Access::Admin,
            delete(mcp_auth::delete_grant),
        )
        .route(
            "/v1/mcp/{blueprint}/auth-status",
            Access::Admin,
            get(mcp_auth::auth_status),
        )
        .route(
            "/v1/mcp/{blueprint}/{server}/auth-config",
            Access::Admin,
            get(mcp_auth::auth_config),
        )
        .route(
            "/v1/mcp/{blueprint}/{server}/refresh-token",
            Access::Admin,
            post(mcp_auth::put_refresh_token).delete(mcp_auth::delete_refresh_token),
        )
        .route(
            "/v1/mcp/{blueprint}/{server}/oauth/exchange",
            Access::Admin,
            post(mcp_auth::oauth_exchange),
        )
        .route(
            "/mcp/{blueprint}",
            Access::User,
            post(crate::mcp::mcp_handler)
                .get(crate::mcp::mcp_handler)
                .delete(crate::mcp::mcp_handler),
        )
}

/// The router under construction. Its only way to add a route takes the
/// [`Access`] that route requires, so an endpoint cannot be registered without
/// deciding who may call it.
struct Routes {
    router: Router<AppState>,
    auth: Arc<AuthConfig>,
    audit: crate::audit::AuditLog,
    table: Vec<(&'static str, Access)>,
}

impl Routes {
    fn new(auth: Arc<AuthConfig>, audit: crate::audit::AuditLog) -> Self {
        Self {
            router: Router::new(),
            auth,
            audit,
            table: Vec::new(),
        }
    }

    fn route(
        mut self,
        path: &'static str,
        access: Access,
        handlers: MethodRouter<AppState>,
    ) -> Self {
        let handlers = match access {
            Access::Public => handlers,
            // Layered on the method router rather than each handler, so a
            // request with a method the path does not serve is refused for its
            // missing token before it learns which methods exist.
            // The usage count's client layer sits inside the guard, so only
            // callers it admits are counted, never a probe or a scanner.
            Access::User | Access::Admin => handlers.layer(middleware::from_fn(note_client)).layer(
                middleware::from_fn_with_state(
                    Guard::new(self.auth.clone(), access, self.audit.clone()),
                    crate::auth::require,
                ),
            ),
        };
        self.router = self.router.route(path, handlers);
        self.table.push((path, access));
        self
    }
}

/// Notes which client sent an admitted request, for the daily usage count.
async fn note_client(request: Request, next: Next) -> Response {
    let user_agent = request.headers().get(axum::http::header::USER_AGENT);
    submilli_shared::usage::record_client(user_agent.and_then(|value| value.to_str().ok()));
    next.run(request).await
}

fn selected_stdlib_declarations(names: &BTreeSet<String>) -> Vec<PackageDeclaration> {
    interpreter::runtime::stdlib_package_declarations()
        .into_iter()
        .filter(|defs| names.contains(&defs.package_name))
        .collect()
}

fn mcp_catalog_cache_key(blueprint_name: &str, servers: Option<&BTreeSet<String>>) -> String {
    match servers {
        Some(servers) => format!("mcp:{blueprint_name}:{}", join_key_parts(servers)),
        None => format!("mcp:{blueprint_name}:*"),
    }
}

fn prepared_packages_cache_key(
    blueprint_name: &str,
    registry_roots: &BTreeSet<String>,
    stdlib_names: &BTreeSet<String>,
) -> String {
    format!(
        "pkg:{blueprint_name}:{}:{}",
        join_key_parts(registry_roots),
        join_key_parts(stdlib_names)
    )
}

fn join_key_parts(parts: &BTreeSet<String>) -> String {
    parts.iter().cloned().collect::<Vec<_>>().join("\u{1f}")
}

fn cache_key_belongs_to_blueprint(key: &str, blueprint_name: &str) -> bool {
    key.starts_with(&format!("mcp:{blueprint_name}:"))
        || key.starts_with(&format!("pkg:{blueprint_name}:"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn missing_import_hints_cache_separates_retained_blueprint_grants() {
        let state = AppState::new(crate::config::test_config()).await.unwrap();
        let old = submilli_blueprint::parse("name: hints\npackages: ['@test/revoked']\n").unwrap();
        let current = submilli_blueprint::parse("name: hints\n").unwrap();
        state.evict_prepared_packages("hints");
        // An in-flight request may still hold `old` after the update evicts.
        let retained = state
            .prepared_packages_for_imports("hints", &old, &ScriptImports::default())
            .unwrap();
        let fresh = state
            .prepared_packages_for_imports("hints", &current, &ScriptImports::default())
            .unwrap();
        assert!(!Arc::ptr_eq(&retained, &fresh));
        let cached = state
            .prepared_packages_for_imports("hints", &current, &ScriptImports::default())
            .unwrap();
        assert!(Arc::ptr_eq(&fresh, &cached));
    }

    #[tokio::test]
    async fn oauth_deposit_invalidates_catalog_discovered_before_login() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(
            submilli_shared::secret_store::PlaintextFileSecretStore::open(directory.path().into())
                .unwrap(),
        );
        let blueprint = submilli_blueprint::parse("name: test\nmcp:\n  local:\n    url: http://127.0.0.1:1/mcp\n    auth:\n      type: oauth2\n").unwrap();
        let state = AppState::new(ServerConfig {
            secret_store: Some(store),
            blueprints: Some(Arc::new(
                InMemoryBlueprintStore::seed([blueprint.clone()]).expect("seed blueprints"),
            )),
            ..crate::config::test_config()
        })
        .await
        .unwrap();
        let before = state.mcp_catalog("test", &blueprint).await.unwrap();
        assert!(
            before
                .warnings()
                .any(|warning| warning.message.contains("not authenticated"))
        );
        let credential =
            serde_json::from_value(serde_json::json!({"access_token": "test-token"})).unwrap();
        let _ = crate::handlers::mcp_auth::put_refresh_token(
            axum::extract::State(state.clone()),
            axum::extract::Path(("test".into(), "local".into())),
            axum::Json(credential),
        )
        .await
        .unwrap();
        let after = state.mcp_catalog("test", &blueprint).await.unwrap();
        assert!(
            !Arc::ptr_eq(&before, &after),
            "catalog must be rediscovered after authentication"
        );
        assert!(
            !after
                .warnings()
                .any(|warning| warning.message.contains("not authenticated"))
        );
        let manager = state.oauth_token_manager().unwrap();
        assert_eq!(
            manager.access_token("test", "local").await.unwrap(),
            "test-token"
        );
        let credential =
            serde_json::from_value(serde_json::json!({"access_token": "replacement-token"}))
                .unwrap();
        let _ = crate::handlers::mcp_auth::put_refresh_token(
            axum::extract::State(state.clone()),
            axum::extract::Path(("test".into(), "local".into())),
            axum::Json(credential),
        )
        .await
        .unwrap();
        assert_eq!(
            manager.access_token("test", "local").await.unwrap(),
            "replacement-token"
        );
    }

    use super::*;
    use interpreter::FileId;
    use interpreter::runtime::{
        Vfs, dispatch_main_async, install_runtime_async, install_tenant_limits,
    };

    #[tokio::test]
    async fn a_configured_volume_root_that_is_missing_fails_startup() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("unmounted");
        let Err(err) = AppState::new(ServerConfig {
            volume_root: Some(root.clone()),
            ..crate::config::test_config()
        })
        .await
        else {
            panic!("a missing volume root was accepted");
        };
        assert!(err.to_string().contains("Mount it or create it"), "{err}");
        assert!(!root.exists());
    }

    #[tokio::test]
    async fn failed_boot_does_not_start_the_reaper() {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::new(ServerConfig {
            volume_root: Some(root.path().to_path_buf()),
            ..crate::config::test_config()
        })
        .await
        .expect("app state");
        state
            .database()
            .unwrap()
            .transaction(|connection| {
                Box::pin(async move {
                    sqlx::query("ALTER TABLE sessions RENAME TO hidden_sessions")
                        .execute(connection)
                        .await?;
                    Ok(())
                })
            })
            .await
            .unwrap();

        assert!(matches!(
            state.boot().await,
            Err(crate::session_manager::BootError::Sessions(_))
        ));
        assert_eq!(Arc::strong_count(&state.inner.session_manager), 1);

        state
            .database()
            .unwrap()
            .transaction(|connection| {
                Box::pin(async move {
                    sqlx::query("ALTER TABLE hidden_sessions RENAME TO sessions")
                        .execute(connection)
                        .await?;
                    Ok(())
                })
            })
            .await
            .unwrap();
        state.boot().await.expect("healthy boot");
        assert_eq!(Arc::weak_count(&state.inner.session_manager), 1);
        state.boot().await.expect("repeat boot");
        assert_eq!(Arc::weak_count(&state.inner.session_manager), 1);
    }

    #[tokio::test]
    async fn direct_router_still_starts_the_reaper() {
        use tower::ServiceExt;

        let root = tempfile::tempdir().unwrap();
        let state = AppState::new(ServerConfig {
            volume_root: Some(root.path().to_path_buf()),
            ..crate::config::test_config()
        })
        .await
        .expect("app state");
        assert_eq!(Arc::strong_count(&state.inner.session_manager), 1);

        let router = app(state.clone());
        assert_eq!(Arc::strong_count(&state.inner.session_manager), 1);
        let response = router
            .oneshot(
                axum::http::Request::builder()
                    .uri("/healthz")
                    .body(axum::body::Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(Arc::weak_count(&state.inner.session_manager), 1);
    }

    #[tokio::test]
    async fn direct_router_refuses_requests_until_boot_succeeds() {
        use tower::ServiceExt;

        let root = tempfile::tempdir().unwrap();
        let state = AppState::new(ServerConfig {
            volume_root: Some(root.path().to_path_buf()),
            ..crate::config::test_config()
        })
        .await
        .expect("app state");
        let router = app(state.clone());
        state
            .database()
            .unwrap()
            .transaction(|connection| {
                Box::pin(async move {
                    sqlx::query("ALTER TABLE sessions RENAME TO hidden_sessions")
                        .execute(connection)
                        .await?;
                    Ok(())
                })
            })
            .await
            .unwrap();

        let request = || {
            axum::http::Request::builder()
                .uri("/healthz")
                .body(axum::body::Body::empty())
                .expect("request")
        };
        let response = router.clone().oneshot(request()).await.expect("response");
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(Arc::strong_count(&state.inner.session_manager), 1);

        state
            .database()
            .unwrap()
            .transaction(|connection| {
                Box::pin(async move {
                    sqlx::query("ALTER TABLE hidden_sessions RENAME TO sessions")
                        .execute(connection)
                        .await?;
                    Ok(())
                })
            })
            .await
            .unwrap();
        let response = router.oneshot(request()).await.expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(Arc::weak_count(&state.inner.session_manager), 1);
    }

    /// Compile `src`, run it through the server engine, and return the dispatch
    /// result. A high fuel budget keeps the allocation-heavy guests off the fuel
    /// meter so the GC heap / tenant cap is what bounds them.
    async fn run_on_server_engine(src: &str) -> wasmtime::Result<Option<String>> {
        let compiled =
            interpreter::compile_script(src, "<test>", FileId(0), &[], &[]).expect("compiles");
        let runtime = RuntimeConfig {
            fuel: 50_000_000_000,
            ..RuntimeConfig::default()
        };
        let engine = server_engine(&runtime).expect("server engine");
        let module = Module::new(&engine, &compiled.wasm).expect("module");
        let data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().unwrap());
        let mut store = runtime.store_async(&engine, data).expect("store");
        install_tenant_limits(&mut store);
        let mut linker = Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .unwrap();
        let inst = linker.instantiate_async(&mut store, &module).await.unwrap();
        dispatch_main_async(&mut store, &inst).await
    }

    #[tokio::test]
    async fn ephemeral_startup_refuses_directory_import_without_archiving_sources() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("canary"), "original").unwrap();
        for blueprint in [false, true] {
            let result = AppState::new(ServerConfig {
                blueprint_dir: blueprint.then(|| source.clone()),
                session_store_dir: (!blueprint).then(|| source.clone()),
                ..Default::default()
            })
            .await;
            assert!(
                result
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("persistent SQLite")
            );
            assert_eq!(
                std::fs::read_to_string(source.join("canary")).unwrap(),
                "original"
            );
            assert!(!root.path().join("archive").exists());
        }
    }

    /// Request storage never creates or restores a file-backed ledger.
    #[tokio::test]
    async fn session_store_dir_does_not_create_a_file_ledger() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _state = AppState::new(ServerConfig {
            database_path: Some(dir.path().join("server.db")),
            session_store_dir: Some(dir.path().join("legacy")),
            ..crate::config::test_config()
        })
        .await
        .expect("app state");

        assert!(
            !dir.path().join("idempotency").exists(),
            "requests live in SQLite"
        );
    }

    // A guest that asks for more memory than its `TenantLimits` cap must trap
    // *catchably* — the test reaching this assertion at all proves the host did
    // not panic or abort the way the corrupting pooled heap did.
    #[tokio::test]
    async fn server_guest_over_tenant_cap_traps_cleanly() {
        // ~120 MB single GC array, far past the 50 MB tenant cap.
        let out = run_on_server_engine(
            r#"function main(): number {
                 const s: string = "x".repeat(60000000);
                 return s.length;
               }"#,
        )
        .await;
        assert!(
            out.is_err(),
            "over-cap allocation must trap, not succeed: {out:?}",
        );
    }
}

#[cfg(test)]
mod embedding_setup_tests;

#[cfg(test)]
mod llm_setup_tests;

#[cfg(test)]
mod mcp_setup_tests;

#[cfg(test)]
mod blueprint_mutation_tests;

#[cfg(test)]
mod compiler_rebuild_tests;

struct AppFinalizerExecutor(std::sync::Weak<AppStateInner>);
#[async_trait::async_trait]
impl crate::application::sessions::finalization::FinalizerExecutor for AppFinalizerExecutor {
    async fn execute(
        &self,
        invocation: &crate::domain::finalization::FinalizerInvocation,
    ) -> Result<(), crate::domain::finalization::FinalizerFailure> {
        let inner = self
            .0
            .upgrade()
            .ok_or(crate::domain::finalization::FinalizerFailure::AuthorityUnavailable)?;
        crate::finalizers::execute(&AppState { inner }, invocation).await
    }
}
