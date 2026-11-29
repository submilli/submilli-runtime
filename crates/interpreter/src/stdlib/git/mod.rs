//! Capability-controlled Git operations. No subprocesses or guest-visible credentials.
use crate::runtime::effects;
use crate::runtime::host::permission_denied;
pub(crate) mod class;
pub mod declaration;
mod diff;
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
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use wasmtime::{Caller, Result, bail};

static WORKERS: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();

pub const MODULE_NAME: &str = "submilli:git";
pub use declaration::package_declaration;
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
    runtime: tokio::runtime::Handle,
    cancelled: Arc<AtomicBool>,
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
        // Git's decisions are made on a worker thread, after the program's stack is gone;
        // they attach to the call `GitCall::execute` opened, or open their own in direct
        // worker tests.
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

    /// One of the workers Git shares across the process, waited for until
    /// cancelled.
    fn worker_permit(&self) -> Result<tokio::sync::OwnedSemaphorePermit> {
        let workers = WORKERS
            .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(4)))
            .clone();
        // Polled from the worker's own thread, which is not the runtime's.
        loop {
            match workers.clone().try_acquire_owned() {
                Ok(permit) => return Ok(permit),
                Err(tokio::sync::TryAcquireError::Closed) => {
                    return Err(crate::runtime::host::fatal_host_error(
                        "git: workers closed",
                    ));
                }
                Err(tokio::sync::TryAcquireError::NoPermits) => {}
            }
            self.check_cancelled()?;
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn check_cancelled(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            bail!("git: operation cancelled");
        }
        Ok(())
    }
}
struct CancelOnDrop(Arc<AtomicBool>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn open(vfs: &Vfs, job: &Job, (): ()) -> Result<()> {
    job.authorize("git.open")?;
    let (_permit, _snapshot) = worker::open_repository(vfs, job)?;
    Ok(())
}

fn status(vfs: &Vfs, job: &Job, (): ()) -> Result<Value> {
    job.authorize("git.read")?;
    let (_permit, snapshot) = worker::open_repository(vfs, job)?;
    operations::status(&snapshot)
}

fn branches(vfs: &Vfs, job: &Job, (): ()) -> Result<Value> {
    job.authorize("git.read")?;
    let (_permit, snapshot) = worker::open_repository(vfs, job)?;
    operations::branches(&snapshot)
}

fn remotes(vfs: &Vfs, job: &Job, (): ()) -> Result<Value> {
    job.authorize("git.read")?;
    let (_permit, snapshot) = worker::open_repository(vfs, job)?;
    operations::remotes(&snapshot)
}

fn log(vfs: &Vfs, job: &Job, arguments: Value) -> Result<Value> {
    job.authorize("git.read")?;
    worker::validate_branch_options(&arguments)?;
    let (_permit, snapshot) = worker::open_repository(vfs, job)?;
    operations::log(&snapshot, &arguments)
}

fn diff(vfs: &Vfs, job: &Job, arguments: Value) -> Result<Value> {
    job.authorize("git.read")?;
    worker::validate_branch_options(&arguments)?;
    let (_permit, snapshot) = worker::open_repository(vfs, job)?;
    diff::read(&snapshot, &arguments)
}

fn show(vfs: &Vfs, job: &Job, arguments: ShowArguments) -> Result<effects::OutcomeBytes> {
    job.authorize("git.read")?;
    let (_permit, snapshot) = worker::open_repository(vfs, job)?;
    operations::show(&snapshot, &arguments.revision, &arguments.path).map(effects::OutcomeBytes)
}

fn ls(vfs: &Vfs, job: &Job, arguments: ListArguments) -> Result<Value> {
    job.authorize("git.read")?;
    let (_permit, snapshot) = worker::open_repository(vfs, job)?;
    operations::ls(&snapshot, &arguments.revision, &arguments.path)
}

fn init(vfs: &Vfs, job: &Job, arguments: Value) -> Result<()> {
    let branch = worker::requested_branch(&arguments, "main")?;
    job.check("git.init", serde_json::json!({"path":job.path}))?;
    let (_permit, snapshot) = worker::create_repository(vfs, job, branch)?;
    job.check_cancelled()?;
    job.algorithm_fuel.before_effect();
    snapshot.publish()?;
    Ok(())
}

fn clone_repository(vfs: &Vfs, job: &Job, arguments: CloneArguments) -> Result<()> {
    let branch = worker::requested_branch(&arguments.options, "")?;
    let depth = fetch_depth("clone", &arguments.options)?;
    let single_branch = clone_single_branch(&arguments.options, branch, depth)?;
    let url = transport::canonical_url(&arguments.url)?;
    job.check(
        "git.clone",
        serde_json::json!({"path":job.path,"remote":url,"remoteName":"origin","branch":branch}),
    )?;
    let (_permit, mut snapshot) = worker::create_clone_repository(vfs, job, branch)?;
    worker::clone_repository(
        &mut snapshot,
        job,
        &arguments.url,
        branch,
        depth,
        single_branch,
    )?;
    job.check_cancelled()?;
    job.algorithm_fuel.before_effect();
    snapshot.publish()?;
    Ok(())
}

/// Parses `singleBranch` from `Repository.clone`'s options.
/// Defaults to `true` when `branch` is specified or the clone is shallow
/// (matching native `git clone --depth`), and `false` for full clones without
/// an explicit branch.
fn clone_single_branch(options: &Value, branch: &str, depth: FetchDepth) -> Result<bool> {
    let map = match options {
        Value::Null => return Ok(!branch.is_empty() || !matches!(depth, FetchDepth::Full)),
        Value::Object(map) => map,
        _ => bail!("git.clone: options must be an object"),
    };
    match map.get("singleBranch") {
        None | Some(Value::Null) => Ok(!branch.is_empty() || !matches!(depth, FetchDepth::Full)),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => bail!("git.clone: options.singleBranch must be a boolean"),
    }
}

fn add(vfs: &Vfs, job: &Job, arguments: Vec<String>) -> Result<()> {
    job.authorize("git.write")?;
    let (_permit, snapshot) = worker::open_repository_for_write(vfs, job)?;
    operations::add(&snapshot, &arguments)?;
    job.check_cancelled()?;
    job.algorithm_fuel.before_effect();
    snapshot.publish()?;
    Ok(())
}

fn commit(vfs: &Vfs, job: &Job, arguments: CommitArguments) -> Result<String> {
    let (_permit, snapshot) = worker::open_repository_for_write(vfs, job)?;
    job.check(
        "git.commit",
        serde_json::json!({"path":job.path,"branch":operations::current_branch(&snapshot)?}),
    )?;
    let id = operations::commit(
        &snapshot,
        &arguments.message,
        arguments.allow_empty,
        &job.config,
    )?;
    job.check_cancelled()?;
    job.algorithm_fuel.before_effect();
    snapshot.publish()?;
    Ok(id)
}

/// Reads `allowEmpty` from `Repository.commit`'s options; missing, undefined or null is false.
fn allow_empty(options: &Value) -> Result<bool> {
    match options.get("allowEmpty") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(allow)) => Ok(*allow),
        Some(_) => bail!("git.commit: options.allowEmpty must be a boolean"),
    }
}

fn create_branch(vfs: &Vfs, job: &Job, arguments: BranchArguments) -> Result<()> {
    job.authorize("git.write")?;
    let (_permit, snapshot) = worker::open_repository_for_write(vfs, job)?;
    operations::create_branch(&snapshot, &arguments.name, &arguments.start)?;
    job.check_cancelled()?;
    job.algorithm_fuel.before_effect();
    snapshot.publish()?;
    Ok(())
}

fn switch_branch(vfs: &Vfs, job: &Job, arguments: String) -> Result<()> {
    job.authorize("git.write")?;
    let (_permit, snapshot) = worker::open_repository_for_write(vfs, job)?;
    operations::checkout(&snapshot, &arguments)?;
    job.check_cancelled()?;
    job.algorithm_fuel.before_effect();
    snapshot.publish()?;
    Ok(())
}

fn add_remote(vfs: &Vfs, job: &Job, arguments: RemoteArguments) -> Result<()> {
    job.authorize("git.write")?;
    let (_permit, mut snapshot) = worker::open_repository_for_write(vfs, job)?;
    operations::add_remote(&mut snapshot, &arguments.name, &arguments.url)?;
    job.check_cancelled()?;
    job.algorithm_fuel.before_effect();
    snapshot.publish()?;
    Ok(())
}

fn set_remote_url(vfs: &Vfs, job: &Job, arguments: RemoteArguments) -> Result<()> {
    job.authorize("git.write")?;
    let (_permit, mut snapshot) = worker::open_repository_for_write(vfs, job)?;
    operations::set_remote_url(&mut snapshot, &arguments.name, &arguments.url)?;
    job.check_cancelled()?;
    job.algorithm_fuel.before_effect();
    snapshot.publish()?;
    Ok(())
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

fn fetch(vfs: &Vfs, job: &Job, arguments: FetchArguments) -> Result<Value> {
    let (_permit, snapshot) = worker::open_repository_for_write(vfs, job)?;
    let branches = transport::fetch(
        &snapshot,
        job,
        &arguments.remote,
        &arguments.branch,
        arguments.depth,
    )?;
    job.check_cancelled()?;
    job.algorithm_fuel.before_effect();
    snapshot.publish()?;
    Ok(serde_json::json!({"branches":branches.branches}))
}

fn pull(vfs: &Vfs, job: &Job, arguments: FetchArguments) -> Result<Value> {
    let (_permit, snapshot) = worker::open_repository_for_write(vfs, job)?;
    let result = transport::pull(
        &snapshot,
        job,
        &arguments.remote,
        &arguments.branch,
        arguments.depth,
    )?;
    job.check_cancelled()?;
    job.algorithm_fuel.before_effect();
    snapshot.publish()?;
    Ok(result)
}

fn push(vfs: &Vfs, job: &Job, arguments: PushArguments) -> Result<Value> {
    let (_permit, snapshot) = worker::open_repository_for_write(vfs, job)?;
    let result = transport::push(&snapshot, job, &arguments.remote, &arguments.branch)?;
    job.check_cancelled()?;
    job.algorithm_fuel.before_effect();
    snapshot.publish()?;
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
        "options": pick_fields(&args.options, &["branch", "depth", "shallow", "singleBranch"]),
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

    async fn execute<A, T, M, F>(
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
        F: FnOnce(&Vfs, &Job, A) -> Result<T> + Send + 'static,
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
                let cancel_guard = CancelOnDrop(cancelled.clone());
                // The worker stops itself once its work passes what the run has left.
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
                    runtime: tokio::runtime::Handle::try_current().map_err(|_| {
                        crate::runtime::host::fatal_host_error(
                            "git worker requires a Tokio runtime",
                        )
                    })?,
                    cancelled,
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
                let outcome = caller
                    .data_mut()
                    .blocking_work
                    .spawn(move || {
                        job.check_cancelled()?;
                        let _budget = budget;
                        operation(&vfs, &job, args)
                    })
                    .await
                    .map_err(blocking_worker_failure)
                    .and_then(|result| result);
                // The work is done, and may be published, whether or not it succeeded:
                // it is settled, not refused.
                meter.settle(&mut *caller)?;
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
