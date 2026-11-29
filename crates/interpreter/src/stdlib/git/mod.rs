//! Capability-controlled Git operations. No subprocesses or guest-visible credentials.
use crate::runtime::effects;
use crate::runtime::host::permission_denied;
pub(crate) mod class;
pub mod declaration;
mod diff;
mod executor;
mod history;
mod index_limits;
mod install;
mod location;
mod lock;
pub(crate) mod log_cache;
mod metadata_scan;
mod meter;
mod object;
mod operations;
mod pack_index_check;
mod pack_limits;
mod stage;
mod storage;
mod transport;
mod work;
mod worker;

use crate::runtime::Vfs;
use crate::runtime::call_log::{Payload, Side, mask_url, record_payload};
use crate::runtime::decision::{CallOrigin, CallSite, CallTicket, EntryPath};
use crate::runtime::fuel;
use crate::runtime::{HttpClient, MetricsSink, SecretProvider, SecurityCheck, StoreData};
use crate::stdlib::shared::running_package;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use wasmtime::{Caller, Result, bail};

pub const MODULE_NAME: &str = "submilli:git";
pub use declaration::package_declaration;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use executor::{WorkerHookGuard, inject_worker_hook_for_path};
pub use install::install;
pub(crate) use transport::canonical_url;

#[derive(Clone, Debug)]
pub struct GitConfig {
    pub name: String,
    pub email: String,
    pub username: Option<String>,
}

#[derive(Clone)]
struct Job {
    op: String,
    path: String,
    caller: String,
    config: GitConfig,
    security: Arc<dyn SecurityCheck>,
    metrics: Arc<dyn MetricsSink>,
    secrets: Arc<dyn SecretProvider>,
    http: Arc<dyn HttpClient>,
    cancelled: Arc<AtomicBool>,
    cancel_notify: Arc<tokio::sync::Notify>,
    /// Blocking pool injected into `gix` and used for synchronous VFS/stage work.
    executor: gix::BlockingPool,
    /// Weak reference to the active repository hold shared with `GitBlockingExecutor`
    /// so blocking workers upgrade it while live without forming an `Arc` cycle.
    hold: Arc<Mutex<Option<std::sync::Weak<storage::RepositoryHold>>>>,
    max_bytes: u64,
    transferred: Arc<AtomicU64>,
    /// The worker's own file and object work, charged when it returns.
    meter: Arc<meter::Meter>,
    algorithm_fuel: Arc<work::AlgorithmWork>,
    denial: Arc<Mutex<Option<(String, String)>>>,
    history_cache: Option<Arc<log_cache::Cache>>,
    /// The `git.<op>` call record opened on the host side, when one is active.
    call_ticket: Option<CallTicket>,
}
impl Job {
    fn remote_capability(&self) -> &'static str {
        if self.op == "clone" {
            "git.clone"
        } else {
            "git.fetch"
        }
    }

    /// Check `capability` for this caller and the already-normalized repository path.
    /// Call it before any repository metadata is read, so a denial is the same for a
    /// missing path and an existing repository.
    fn authorize(&self, capability: &str) -> Result<()> {
        self.check(capability, serde_json::json!({"path": self.path}))
    }

    fn check(&self, capability: &str, context: Value) -> Result<()> {
        self.check_cancelled()?;
        // Git's decisions run outside the Wasm call stack; they attach to the
        // call `GitCall::execute` opened, or open their own in direct tests.
        let site = CallSite::new(
            self.security
                .recorder()
                .map(|recorder| match self.call_ticket {
                    Some(ticket) => recorder.decision_in_call(ticket, &self.caller, capability),
                    None => recorder.begin_call(&self.caller, capability, CallOrigin::default()),
                }),
            EntryPath::Git,
        );
        crate::stdlib::shared::check_and_audit(
            self.security.as_ref(),
            self.metrics.as_ref(),
            &self.caller,
            capability,
            &context,
            "/",
            site,
        )
        .map_err(|reason| {
            // Poison may leave the denied capability and reason partly updated.
            // AGENTS.md permits poisoned-lock panics rather than recovering this
            // attribution; it does not permit the panic that caused poisoning.
            let mut denial = self.denial.lock().expect("git worker denial lock poisoned");
            *denial = Some((capability.to_owned(), reason.clone()));
            permission_denied(&self.caller, capability, reason)
        })
    }

    fn blocking_executor(&self) -> Option<Arc<dyn gix::BlockingExecutor>> {
        self.executor.executor().cloned()
    }

    fn attach_hold(&self, hold: std::sync::Weak<storage::RepositoryHold>) {
        // Poison may leave hold ownership partly updated; AGENTS.md permits
        // poisoned-lock panics rather than recovering this ownership state.
        *self
            .hold
            .lock()
            .expect("git repository hold slot lock poisoned") = Some(hold);
    }

    fn map_blocking_error(&self, error: gix::Error) -> wasmtime::Error {
        if self.cancelled.load(Ordering::Acquire) {
            return wasmtime::Error::msg(executor::CANCELLED_MSG);
        }
        crate::runtime::host::fatal_host_error(error.to_string())
    }

    /// Offloads synchronous repository/VFS work onto the repository's blocking pool.
    async fn run_blocking<T, F>(&self, work: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T> + Send + 'static,
    {
        self.executor
            .run(work)
            .await
            .map_err(|error| self.map_blocking_error(error))?
    }

    /// Offloads synchronous I/O work onto the repository's blocking pool.
    async fn run_blocking_io<T, F>(&self, work: F) -> std::io::Result<T>
    where
        T: Send + 'static,
        F: FnOnce() -> std::io::Result<T> + Send + 'static,
    {
        match self.executor.run(work).await {
            Ok(result) => result,
            Err(error) => Err(std::io::Error::other(error)),
        }
    }

    fn check_cancelled(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            bail!("git: operation cancelled");
        }
        Ok(())
    }
}

/// Awaits `future` without lost wakeups, returning `None` immediately when
/// `cancelled` is set (signalled via `cancel_notify`).
pub(super) async fn await_cancellable<T>(
    cancelled: &AtomicBool,
    cancel_notify: &tokio::sync::Notify,
    future: impl std::future::Future<Output = T>,
) -> Option<T> {
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    let notified = cancel_notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    tokio::pin!(future);
    tokio::select! {
        biased;
        _ = &mut notified => None,
        output = &mut future => (!cancelled.load(Ordering::Acquire)).then_some(output),
    }
}

struct CancelOnDrop {
    cancelled: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
}

impl CancelOnDrop {
    fn new(cancelled: Arc<AtomicBool>, notify: Arc<tokio::sync::Notify>) -> Self {
        Self { cancelled, notify }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.cancel();
    }
}

async fn open(vfs: Vfs, job: Job, (): ()) -> Result<()> {
    job.authorize("git.open")?;
    let _snapshot = worker::open_repository(&vfs, &job).await?;
    Ok(())
}

async fn status(vfs: Vfs, job: Job, (): ()) -> Result<Value> {
    job.authorize("git.read")?;
    let snapshot = worker::open_repository(&vfs, &job).await?;
    job.run_blocking(move || operations::status(&snapshot))
        .await
}

async fn branches(vfs: Vfs, job: Job, (): ()) -> Result<Value> {
    job.authorize("git.read")?;
    let snapshot = worker::open_repository(&vfs, &job).await?;
    job.run_blocking(move || operations::branches(&snapshot))
        .await
}

async fn remotes(vfs: Vfs, job: Job, (): ()) -> Result<Value> {
    job.authorize("git.read")?;
    let snapshot = worker::open_repository(&vfs, &job).await?;
    job.run_blocking(move || operations::remotes(&snapshot))
        .await
}

async fn log(vfs: Vfs, job: Job, arguments: Value) -> Result<Value> {
    job.authorize("git.read")?;
    worker::validate_branch_options(&arguments)?;
    let snapshot = worker::open_repository(&vfs, &job).await?;
    job.run_blocking(move || operations::log(&snapshot, &arguments))
        .await
}

async fn diff(vfs: Vfs, job: Job, arguments: Value) -> Result<Value> {
    job.authorize("git.read")?;
    worker::validate_branch_options(&arguments)?;
    let snapshot = worker::open_repository(&vfs, &job).await?;
    job.run_blocking(move || diff::read(&snapshot, &arguments))
        .await
}

async fn show(vfs: Vfs, job: Job, arguments: ShowArguments) -> Result<effects::OutcomeBytes> {
    job.authorize("git.read")?;
    let snapshot = worker::open_repository(&vfs, &job).await?;
    job.run_blocking(move || {
        operations::show(&snapshot, &arguments.revision, &arguments.path).map(effects::OutcomeBytes)
    })
    .await
}

async fn ls(vfs: Vfs, job: Job, arguments: ListArguments) -> Result<Value> {
    job.authorize("git.read")?;
    let snapshot = worker::open_repository(&vfs, &job).await?;
    job.run_blocking(move || operations::ls(&snapshot, &arguments.revision, &arguments.path))
        .await
}

async fn publish_snapshot(job: &Job, snapshot: storage::Snapshot) -> Result<()> {
    let job_check = job.clone();
    job.run_blocking(move || {
        job_check.check_cancelled()?;
        job_check.algorithm_fuel.before_effect();
        snapshot.publish()
    })
    .await
}

async fn init(vfs: Vfs, job: Job, arguments: Value) -> Result<()> {
    let branch = worker::requested_branch(&arguments, "main")?.to_owned();
    job.check("git.init", serde_json::json!({"path":job.path}))?;
    let snapshot = worker::create_repository(&vfs, &job, &branch).await?;
    publish_snapshot(&job, snapshot).await
}

async fn clone_repository(vfs: Vfs, job: Job, arguments: CloneArguments) -> Result<()> {
    let branch = worker::requested_branch(&arguments.options, "")?.to_owned();
    let depth = fetch_depth("clone", &arguments.options)?;
    let url = transport::canonical_url(&arguments.url)?;
    job.check(
        "git.clone",
        serde_json::json!({"path":job.path,"remote":url,"remoteName":"origin","branch":branch}),
    )?;
    let snapshot = worker::create_clone_repository(&vfs, &job, &branch).await?;
    let snapshot =
        worker::clone_repository(snapshot, &job, &arguments.url, &branch, depth).await?;
    publish_snapshot(&job, snapshot).await
}

async fn add(vfs: Vfs, job: Job, arguments: Vec<String>) -> Result<()> {
    job.authorize("git.write")?;
    let snapshot = worker::open_repository_for_write(&vfs, &job).await?;
    let job_check = job.clone();
    job.run_blocking(move || {
        operations::add(&snapshot, &arguments)?;
        job_check.check_cancelled()?;
        job_check.algorithm_fuel.before_effect();
        snapshot.publish()
    })
    .await
}

async fn commit(vfs: Vfs, job: Job, arguments: CommitArguments) -> Result<String> {
    let snapshot = worker::open_repository_for_write(&vfs, &job).await?;
    let (snapshot, branch) = job
        .run_blocking(move || {
            let branch = operations::current_branch(&snapshot)?;
            Ok((snapshot, branch))
        })
        .await?;
    job.check(
        "git.commit",
        serde_json::json!({"path":job.path,"branch":branch}),
    )?;
    let job_check = job.clone();
    job.run_blocking(move || {
        let id = operations::commit(
            &snapshot,
            &arguments.message,
            arguments.allow_empty,
            &job_check.config,
        )?;
        job_check.check_cancelled()?;
        job_check.algorithm_fuel.before_effect();
        snapshot.publish()?;
        Ok(id)
    })
    .await
}

/// Reads `allowEmpty` from `Repository.commit`'s options; missing, undefined or null is false.
fn allow_empty(options: &Value) -> Result<bool> {
    match options.get("allowEmpty") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(allow)) => Ok(*allow),
        Some(_) => bail!("git.commit: options.allowEmpty must be a boolean"),
    }
}

async fn create_branch(vfs: Vfs, job: Job, arguments: BranchArguments) -> Result<()> {
    job.authorize("git.write")?;
    let snapshot = worker::open_repository_for_write(&vfs, &job).await?;
    let job_check = job.clone();
    job.run_blocking(move || {
        operations::create_branch(&snapshot, &arguments.name, &arguments.start)?;
        job_check.check_cancelled()?;
        job_check.algorithm_fuel.before_effect();
        snapshot.publish()
    })
    .await
}

async fn switch_branch(vfs: Vfs, job: Job, arguments: String) -> Result<()> {
    job.authorize("git.write")?;
    let snapshot = worker::open_repository_for_write(&vfs, &job).await?;
    let job_check = job.clone();
    job.run_blocking(move || {
        operations::checkout(&snapshot, &arguments)?;
        job_check.check_cancelled()?;
        job_check.algorithm_fuel.before_effect();
        snapshot.publish()
    })
    .await
}

async fn add_remote(vfs: Vfs, job: Job, arguments: RemoteArguments) -> Result<()> {
    job.authorize("git.write")?;
    let mut snapshot = worker::open_repository_for_write(&vfs, &job).await?;
    let job_check = job.clone();
    job.run_blocking(move || {
        operations::add_remote(&mut snapshot, &arguments.name, &arguments.url)?;
        job_check.check_cancelled()?;
        job_check.algorithm_fuel.before_effect();
        snapshot.publish()
    })
    .await
}

async fn set_remote_url(vfs: Vfs, job: Job, arguments: RemoteArguments) -> Result<()> {
    job.authorize("git.write")?;
    let mut snapshot = worker::open_repository_for_write(&vfs, &job).await?;
    let job_check = job.clone();
    job.run_blocking(move || {
        operations::set_remote_url(&mut snapshot, &arguments.name, &arguments.url)?;
        job_check.check_cancelled()?;
        job_check.algorithm_fuel.before_effect();
        snapshot.publish()
    })
    .await
}

/// Default commit depth for shallow `clone` and initial `fetch`.
const DEFAULT_SHALLOW_DEPTH: std::num::NonZeroU32 =
    std::num::NonZeroU32::new(50).expect("50 is non-zero");

/// Maximum accepted explicit shallow depth. Kept below `i32::MAX` because Git
/// treats `i32::MAX` (`INFINITE_DEPTH`) as unshallowing.
const MAX_SHALLOW_DEPTH: u32 = i32::MAX as u32 - 1;

/// Shallow-history setting for `clone`, `fetch`, and `pull`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
enum FetchDepth {
    /// Neither `depth` nor `shallow` was specified: `clone` and fetches into an
    /// empty repository use [`DEFAULT_SHALLOW_DEPTH`]; fetches into an existing
    /// repository preserve its current shallow or full history.
    #[default]
    Default,
    /// Explicitly keep at most this many commits from each fetched remote tip.
    Shallow(std::num::NonZeroU32),
    /// Fetch full history (and unshallow an already-shallow repository).
    Full,
}

impl FetchDepth {
    fn is_default(&self) -> bool {
        matches!(self, Self::Default)
    }
}

/// Parses `shallow` and `depth` from `clone`, `fetch`, or `pull` options.
fn fetch_depth(op: &str, options: &Value) -> Result<FetchDepth> {
    let map = match options {
        Value::Null => return Ok(FetchDepth::Default),
        Value::Object(map) => map,
        _ => bail!("git.{op}: options must be an object"),
    };
    let shallow = match map.get("shallow") {
        None => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => bail!("git.{op}: options.shallow must be a boolean"),
    };
    let depth = match map.get("depth") {
        None => None,
        Some(value) => {
            let parsed = value
                .as_u64()
                .or_else(|| {
                    value
                        .as_f64()
                        .filter(|f| {
                            f.is_finite()
                                && f.fract() == 0.0
                                && *f >= 1.0
                                && *f <= f64::from(MAX_SHALLOW_DEPTH)
                        })
                        .map(|f| f as u64)
                })
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n <= MAX_SHALLOW_DEPTH)
                .and_then(std::num::NonZeroU32::new)
                .ok_or_else(|| {
                    wasmtime::Error::msg(format!(
                        "git.{op}: options.depth must be an integer between 1 and {MAX_SHALLOW_DEPTH} (pass {{ shallow: false }} for full history)"
                    ))
                })?;
            Some(parsed)
        }
    };
    match (shallow, depth) {
        (Some(false), Some(_)) => {
            bail!("git.{op}: options.depth cannot be combined with shallow: false")
        }
        (Some(false), None) => Ok(FetchDepth::Full),
        (None | Some(true), Some(depth)) => Ok(FetchDepth::Shallow(depth)),
        (Some(true), None) => Ok(FetchDepth::Shallow(DEFAULT_SHALLOW_DEPTH)),
        (None, None) => Ok(FetchDepth::Default),
    }
}

async fn fetch(vfs: Vfs, job: Job, arguments: FetchArguments) -> Result<Value> {
    let snapshot = worker::open_repository_for_write(&vfs, &job).await?;
    let (snapshot, branches) = transport::fetch(
        snapshot,
        &job,
        &arguments.remote,
        &arguments.branch,
        arguments.depth,
    )
    .await?;
    publish_snapshot(&job, snapshot).await?;
    Ok(serde_json::json!({"branches":branches.branches}))
}

async fn pull(vfs: Vfs, job: Job, arguments: FetchArguments) -> Result<Value> {
    let snapshot = worker::open_repository_for_write(&vfs, &job).await?;
    let (snapshot, result) = transport::pull(
        snapshot,
        &job,
        &arguments.remote,
        &arguments.branch,
        arguments.depth,
    )
    .await?;
    publish_snapshot(&job, snapshot).await?;
    Ok(result)
}

async fn push(vfs: Vfs, job: Job, arguments: PushArguments) -> Result<Value> {
    let snapshot = worker::open_repository_for_write(&vfs, &job).await?;
    let (snapshot, result) =
        transport::push(snapshot, &job, &arguments.remote, &arguments.branch).await?;
    publish_snapshot(&job, snapshot).await?;
    Ok(result)
}

#[derive(Serialize)]
struct ShowArguments {
    revision: String,
    path: String,
}
#[derive(Serialize)]
struct ListArguments {
    revision: String,
    path: String,
}
#[derive(Serialize)]
struct CloneArguments {
    url: String,
    options: Value,
}
#[derive(Serialize)]
struct CommitArguments {
    message: String,
    allow_empty: bool,
}
#[derive(Serialize)]
struct BranchArguments {
    name: String,
    start: String,
}
#[derive(Serialize)]
struct RemoteArguments {
    name: String,
    url: String,
}
#[derive(Serialize)]
struct FetchArguments {
    remote: String,
    branch: String,
    #[serde(skip_serializing_if = "FetchDepth::is_default")]
    depth: FetchDepth,
}
#[derive(Serialize)]
struct PushArguments {
    remote: String,
    branch: String,
}

#[derive(Serialize)]
struct GitRequest<A> {
    operation: &'static str,
    path: String,
    arguments: A,
}

fn path_meta(path: &str, (): &()) -> Value {
    serde_json::json!({ "path": path })
}

fn init_meta(path: &str, options: &Value) -> Value {
    serde_json::json!({ "path": path, "options": pick_fields(options, &["branch"]) })
}

fn log_meta(path: &str, options: &Value) -> Value {
    serde_json::json!({
        "path": path,
        "options": pick_fields(options, &["limit", "offset", "path", "ref"]),
    })
}

fn diff_meta(path: &str, options: &Value) -> Value {
    serde_json::json!({
        "path": path,
        "options": pick_fields(options, &["mode", "from", "to"]),
    })
}

fn show_meta(path: &str, args: &ShowArguments) -> Value {
    serde_json::json!({ "path": path, "ref": args.revision, "file": args.path })
}

fn ls_meta(path: &str, args: &ListArguments) -> Value {
    serde_json::json!({ "path": path, "ref": args.revision, "dir": args.path })
}

fn clone_meta(path: &str, args: &CloneArguments) -> Value {
    serde_json::json!({
        "path": path,
        "url": mask_url(&args.url),
        "options": pick_fields(&args.options, &["branch", "depth", "shallow"]),
    })
}

fn add_meta(path: &str, paths: &Vec<String>) -> Value {
    serde_json::json!({ "path": path, "paths": paths })
}

fn commit_meta(path: &str, args: &CommitArguments) -> Value {
    serde_json::json!({
        "path": path,
        "message": args.message,
        "allowEmpty": args.allow_empty,
    })
}

fn branch_meta(path: &str, args: &BranchArguments) -> Value {
    serde_json::json!({ "path": path, "name": args.name, "start": args.start })
}

fn switch_branch_meta(path: &str, name: &String) -> Value {
    serde_json::json!({ "path": path, "name": name })
}

fn remote_meta(path: &str, args: &RemoteArguments) -> Value {
    serde_json::json!({
        "path": path,
        "name": args.name,
        "url": mask_url(&args.url),
    })
}

fn fetch_meta(path: &str, args: &FetchArguments) -> Value {
    match args.depth {
        FetchDepth::Default => serde_json::json!({
            "path": path,
            "remote": args.remote,
            "branch": args.branch,
        }),
        FetchDepth::Shallow(commits) => serde_json::json!({
            "path": path,
            "remote": args.remote,
            "branch": args.branch,
            "depth": commits.get(),
        }),
        FetchDepth::Full => serde_json::json!({
            "path": path,
            "remote": args.remote,
            "branch": args.branch,
            "shallow": false,
        }),
    }
}

fn push_meta(path: &str, args: &PushArguments) -> Value {
    serde_json::json!({ "path": path, "remote": args.remote, "branch": args.branch })
}

fn pick_fields(options: &Value, keys: &[&str]) -> Value {
    let Some(source) = options.as_object() else {
        return serde_json::json!({});
    };
    let mut picked = serde_json::Map::new();
    for &key in keys {
        if let Some(value) = source.get(key).filter(|value| !value.is_null()) {
            picked.insert(key.to_owned(), value.clone());
        }
    }
    Value::Object(picked)
}

/// A single call's native-memory reservation. The blocking worker retains the
/// reservation if the awaiting guest is cancelled.
pub(super) struct GitCall {
    operation: &'static str,
    config: GitConfig,
    budget: Arc<WorkingBudget>,
    max_bytes: u64,
    ticket: Option<CallTicket>,
}
impl GitCall {
    fn new(caller: &Caller<'_, StoreData>, operation: &'static str) -> Result<Self> {
        let config = caller.data().git.clone().ok_or_else(|| {
            wasmtime::Error::msg("submilli:git is disabled; configure the blueprint git block")
        })?;
        let budget = Arc::new(WorkingBudget::reserve(
            &caller.data().tenant_limits,
            operation,
        )?);
        let max_bytes = budget.max_bytes(operation);
        Ok(Self {
            operation,
            config,
            budget,
            max_bytes,
            ticket: None,
        })
    }

    fn record_response(&self, caller: &Caller<'_, StoreData>, body: &[u8]) {
        record_payload(caller, self.ticket, Side::Response, || {
            Payload::meta(Value::Null).with_body(body)
        });
    }

    pub(super) fn record_path_response(&self, caller: &Caller<'_, StoreData>, path: &str) {
        record_payload(caller, self.ticket, Side::Response, || {
            Payload::meta(Value::Null).with_owned_body(
                serde_json::to_vec(&serde_json::json!({ "path": path })).unwrap_or_default(),
            )
        });
    }

    async fn execute<A, T, M, F, Fut>(
        &mut self,
        caller: &mut Caller<'_, StoreData>,
        path: String,
        arguments: A,
        request_meta: M,
        operation: F,
    ) -> Result<T>
    where
        A: Serialize + Send + 'static,
        T: Serialize + DeserializeOwned + Send + 'static,
        M: FnOnce(&str, &A) -> Value,
        F: FnOnce(Vfs, Job, A) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send,
    {
        let op = self.operation;
        let principal = running_package(&*caller)
            .map_err(|_| crate::runtime::host::fatal_host_error("git: cannot identify caller"))?;
        let mut origin_captured = false;
        let call_ticket = caller.data().security_check.recorder().map(|recorder| {
            let origin = if recorder.wants_operation_line() {
                origin_captured = true;
                crate::stdlib::shared::capture_origin(&*caller, recorder)
            } else {
                CallOrigin::default()
            };
            recorder.begin_operation(&principal, &format!("git.{op}"), origin)
        });
        self.ticket = call_ticket;
        record_payload(&*caller, call_ticket, Side::Request, || {
            Payload::meta(request_meta(&path, &arguments))
        });
        let config = self.config.clone();
        let max_bytes = self.max_bytes;
        let worker_budget = Arc::clone(&self.budget);
        let request = GitRequest {
            operation: op,
            path,
            arguments,
        };
        effects::execute(caller, "git", request, move |caller, _, request| {
            Box::pin(async move {
                // When the call cap stopped `wants_operation_line` up front, a live worker
                // run may still keep `DecisionRecord`s that want the caller's line; a
                // durable replay never reaches this closure and pays no backtrace.
                let call_ticket = match call_ticket {
                    Some(mut ticket) if !origin_captured => {
                        if let Some(recorder) = caller.data().security_check.recorder()
                            && recorder.wants_line()
                        {
                            ticket.line =
                                crate::stdlib::shared::capture_origin(&*caller, recorder).line;
                        }
                        Some(ticket)
                    }
                    other => other,
                };
                let path = request.path;
                let args = request.arguments;
                let budget = worker_budget;
                let cancelled = Arc::new(AtomicBool::new(false));
                let cancel_notify = Arc::new(tokio::sync::Notify::new());
                let cancel_guard = CancelOnDrop::new(cancelled.clone(), cancel_notify.clone());
                let blocking_error = Arc::new(Mutex::new(None));
                let hold = Arc::new(Mutex::new(None));
                let executor = gix::BlockingPool::new(Arc::new(executor::GitBlockingExecutor {
                    workers: caller.data().blocking_work.handle(),
                    budget: Arc::clone(&budget),
                    hold: Arc::clone(&hold),
                    cancelled: cancelled.clone(),
                    cancel_notify: cancel_notify.clone(),
                    fatal_error: blocking_error.clone(),
                    #[cfg(any(test, feature = "test-support"))]
                    path: path.clone(),
                }));
                // The operation stops itself once its work passes what the run has left.
                let meter = Arc::new(meter::Meter::new(
                    fuel::remaining_fuel(&mut *caller)?,
                    Some(cancelled.clone()),
                ));
                let job = Job {
                    op: op.to_owned(),
                    path: path.clone(),
                    caller: principal,
                    config,
                    security: caller.data().security_check.clone(),
                    metrics: caller.data().metrics.clone(),
                    secrets: caller.data().secret_provider.clone(),
                    http: caller.data().http_client.clone(),
                    cancelled,
                    cancel_notify,
                    executor,
                    hold,
                    max_bytes,
                    transferred: Arc::new(AtomicU64::new(0)),
                    meter: Arc::clone(&meter),
                    algorithm_fuel: Arc::new(work::AlgorithmWork::with_meter(Arc::clone(&meter))),
                    denial: Arc::new(Mutex::new(None)),
                    history_cache: caller.data().git_history.clone(),
                    call_ticket,
                };
                let vfs = caller.data().vfs.clone();
                let denial = job.denial.clone();
                let principal = job.caller.clone();
                let outcome = async move {
                    job.check_cancelled()?;
                    let _budget = budget;
                    operation(vfs, job, args).await
                }
                .await;
                // The work is done, and may be published, whether or not it succeeded:
                // it is settled, not refused.
                meter.settle(&mut *caller)?;
                if let Some(blocking) = blocking_error
                    .lock()
                    .expect("git blocking executor error lock poisoned")
                    .take()
                {
                    if let Err(error) = outcome
                        && error.is::<stage::NeedsHostRecovery>()
                    {
                        return Err(crate::runtime::host::fatal_host_error(error));
                    }
                    return Err(blocking_worker_failure(blocking));
                }
                if let Err(error) = &outcome
                    && meter.is_exhausted()
                    && !crate::runtime::host::ends_the_run(error)
                    && !error.is::<stage::NeedsHostRecovery>()
                {
                    // Stopped for fuel before publishing: the run ends as a Wasm loop
                    // out of fuel would, and the program cannot catch it. A host failure,
                    // or a publication that needs recovery, says more and goes first.
                    return Err(wasmtime::Trap::OutOfFuel.into());
                }

                let outcome = match outcome {
                    Err(error)
                        if crate::runtime::host::ends_the_run(&error)
                            || error.is::<stage::NeedsHostRecovery>() =>
                    {
                        if error.is::<stage::NeedsHostRecovery>() {
                            return Err(crate::runtime::host::fatal_host_error(error));
                        }
                        return Err(error);
                    }
                    other => other,
                };
                // Poison may leave denial attribution partly updated by the worker. AGENTS.md
                // permits this poisoned-lock panic instead of recovery, including after worker
                // cleanup; it does not permit the panic that caused poisoning.
                let denial = denial.lock().expect("git: denial lock poisoned").take();
                drop(cancel_guard);
                if let Some((capability, reason)) = denial {
                    return Err(permission_denied(&principal, &capability, reason));
                }
                outcome
            })
        })
        .await
    }
}
fn blocking_worker_failure(error: crate::runtime::blocking::BlockingWorkError) -> wasmtime::Error {
    crate::runtime::host::fatal_host_error("git blocking worker failed").context(error)
}

/// The least Git works with: what opening a repository and a fetch's index
/// buffers take, measured at under 1 MB, with room to spare.
const MIN_WORKING_BYTES: u64 = 4 * 1024 * 1024;

/// Working memory reserved for one Git operation against the same cap as
/// Wasm, while the program waits for it.
///
/// gix runs natively, outside the metered heap, so the operation reserves
/// three quarters of what the run has free, and bounds what it holds by
/// counting: trees, the index, worktree paths, a blob, a diff, a fetched
/// pack's delta chains. Each count is held to the reservation divided by
/// what the operation was measured to need per byte counted, beyond its
/// fixed working set (`tests/git_memory.rs`).
struct WorkingBudget {
    bytes: u64,
    counter: Arc<std::sync::atomic::AtomicU64>,
}
impl WorkingBudget {
    fn reserve(limits: &crate::runtime::limits::TenantLimits, op: &str) -> Result<Self> {
        let available = limits
            .max_total_bytes
            .saturating_sub(limits.observed_bytes())
            .saturating_sub(limits.host_attached_bytes());
        let bytes = available / 4 * 3;
        if bytes < MIN_WORKING_BYTES {
            const MB: u64 = 1024 * 1024;
            bail!(
                "git.{op} needs at least {} MB of working memory; {} MB is free under \
                 max_execution_memory ({} MB). Raise max_execution_memory",
                MIN_WORKING_BYTES * 4 / 3 / MB,
                available / MB,
                limits.max_total_bytes / MB
            );
        }
        limits.charge_host_bytes(bytes)?;
        Ok(Self {
            bytes,
            counter: limits.host_attached_counter(),
        })
    }

    /// What `op` may count while it works: the reservation divided by what
    /// it was measured to hold per byte counted. A diff holds its patch two
    /// or three times over as it is built and encoded; a push holds the
    /// generated pack, the buffered HTTP request body, and the client's copy
    /// simultaneously; everything else holds at most about three times what it
    /// counts.
    fn max_bytes(&self, op: &str) -> u64 {
        let ratio = if matches!(op, "diff" | "push") { 8 } else { 4 };
        (self.bytes.saturating_sub(MIN_WORKING_BYTES / 4) / ratio).min(storage::MAX_WORKING_BYTES)
    }
}
impl Drop for WorkingBudget {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod integration_tests;
