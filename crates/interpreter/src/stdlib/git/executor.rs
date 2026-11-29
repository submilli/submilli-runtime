//! Injectable `gix::BlockingExecutor` backed by execution-owned [`BlockingWork`].
//!
//! `gix` decides when work requires blocking offload (pack indexing, object
//! collection, negotiation, reference writes) versus running natively on the
//! async executor (HTTP I/O). This adapter acquires Git's concurrency permit
//! asynchronously, retains the operation's memory budget and active repository
//! hold across abandoned workers, and records `BlockingWorkError` for fatal
//! host error handling.
use super::storage::RepositoryHold;
use crate::runtime::blocking::{BlockingWorkError, BlockingWorkHandle};
use std::sync::{Arc, Mutex, Weak, atomic::AtomicBool};

static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

pub(super) const CANCELLED_MSG: &str = "git: operation cancelled";

#[cfg(any(test, feature = "test-support"))]
type WorkerHook = Box<dyn FnOnce() + Send + 'static>;

#[cfg(any(test, feature = "test-support"))]
static WORKER_HOOK_TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[cfg(any(test, feature = "test-support"))]
static WORKER_HOOKS: Mutex<Option<std::collections::HashMap<String, (u64, WorkerHook)>>> =
    Mutex::new(None);

/// Removes an unconsumed worker hook registered by [`inject_worker_hook_for_path`]
/// when dropped, so early test panics never leak hooks into subsequent tests.
#[cfg(feature = "test-support")]
#[doc(hidden)]
#[must_use]
pub struct WorkerHookGuard {
    path: String,
    token: u64,
}

#[cfg(feature = "test-support")]
impl Drop for WorkerHookGuard {
    fn drop(&mut self) {
        let removed = {
            let mut guard = WORKER_HOOKS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.as_mut().and_then(|map| {
                map.get(&self.path)
                    .is_some_and(|(token, _)| *token == self.token)
                    .then(|| map.remove(&self.path))
                    .flatten()
            })
        };
        drop(removed);
    }
}

/// Registers a one-shot, process-global hook keyed by normalized repository `path`
/// that executes inside the next `GitBlockingExecutor` blocking worker task for that
/// path before the task's work closure runs. Concurrent tests must use distinct paths.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn inject_worker_hook_for_path(
    path: &str,
    hook: impl FnOnce() + Send + 'static,
) -> WorkerHookGuard {
    let token = register_worker_hook(path, Box::new(hook));
    WorkerHookGuard {
        path: path.to_owned(),
        token,
    }
}

#[cfg(test)]
pub(super) fn inject_worker_panic_for_path(path: &str) {
    register_worker_hook(path, Box::new(|| panic!("injected worker failure")));
}

#[cfg(any(test, feature = "test-support"))]
fn register_worker_hook(path: &str, hook: WorkerHook) -> u64 {
    use std::collections::hash_map::Entry;
    let token = WORKER_HOOK_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let rejected = {
        let mut guard = WORKER_HOOKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let map = guard.get_or_insert_with(std::collections::HashMap::new);
        match map.entry(path.to_owned()) {
            Entry::Vacant(slot) => {
                slot.insert((token, hook));
                None
            }
            Entry::Occupied(_) => Some(hook),
        }
    };
    // Drop any rejected hook outside the lock before panicking on collision.
    let had_collision = rejected.is_some();
    drop(rejected);
    assert!(
        !had_collision,
        "duplicate git worker hook registered for path {path:?}; concurrent tests must use distinct paths"
    );
    token
}

#[derive(Clone)]
pub(super) struct GitBlockingExecutor {
    pub(super) workers: BlockingWorkHandle,
    pub(super) budget: Arc<super::WorkingBudget>,
    pub(super) hold: Arc<Mutex<Option<Weak<RepositoryHold>>>>,
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) cancel_notify: Arc<tokio::sync::Notify>,
    pub(super) fatal_error: Arc<Mutex<Option<BlockingWorkError>>>,
    #[cfg(any(test, feature = "test-support"))]
    pub(super) path: String,
}

impl gix::BlockingExecutor for GitBlockingExecutor {
    fn spawn_blocking(
        &self,
        work: Box<dyn FnOnce() + Send + 'static>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = std::result::Result<(), gix::BlockingExecutorError>>
                + Send
                + 'static,
        >,
    > {
        let workers = self.workers.clone();
        let budget = Arc::clone(&self.budget);
        // Upgrade the active repository hold into a strong Arc moved into the
        // worker thread: normal Snapshot drop releases the lock immediately
        // (no strong cycle), while external cancellation mid-worker retains
        // the lock, stage, and uncommitted `.git` until the thread exits.
        let active_hold = self
            .hold
            .lock()
            .expect("git repository hold slot lock poisoned")
            .as_ref()
            .and_then(Weak::upgrade);
        let cancelled = Arc::clone(&self.cancelled);
        let cancel_notify = Arc::clone(&self.cancel_notify);
        let fatal_error = Arc::clone(&self.fatal_error);
        #[cfg(any(test, feature = "test-support"))]
        let path = self.path.clone();
        Box::pin(async move {
            let permit = acquire_worker_permit(&WORKERS, &cancelled, &cancel_notify).await?;
            let result = workers
                .spawn(move || {
                    let _permit = permit;
                    let _budget = budget;
                    let _hold = active_hold;
                    #[cfg(any(test, feature = "test-support"))]
                    run_worker_hook(&path);
                    work();
                })
                .await;
            match result {
                Ok(()) => Ok(()),
                Err(error) => {
                    // Poison may leave fatal error attribution partly updated. AGENTS.md
                    // permits poisoned-lock panics rather than recovering this state.
                    let mut slot = fatal_error
                        .lock()
                        .expect("git blocking executor error lock poisoned");
                    if slot.is_none() {
                        *slot = Some(error);
                    }
                    Err(gix::BlockingExecutorError::new(error.to_string()))
                }
            }
        })
    }
}

/// Runs and removes any one-shot worker hook registered for `path`, dropping
/// the registry lock before invoking the hook.
#[cfg(any(test, feature = "test-support"))]
fn run_worker_hook(path: &str) {
    let hook = WORKER_HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_mut()
        .and_then(|map| map.remove(path))
        .map(|(_, hook)| hook);
    if let Some(hook) = hook {
        hook();
    }
}

/// Acquires one of Git's shared blocking worker permits asynchronously,
/// waking immediately on cancellation without polling.
async fn acquire_worker_permit(
    workers: &'static tokio::sync::Semaphore,
    cancelled: &AtomicBool,
    cancel_notify: &tokio::sync::Notify,
) -> std::result::Result<tokio::sync::SemaphorePermit<'static>, gix::BlockingExecutorError> {
    super::await_cancellable(cancelled, cancel_notify, workers.acquire())
        .await
        .ok_or_else(|| gix::BlockingExecutorError::new(CANCELLED_MSG))?
        .map_err(|_| gix::BlockingExecutorError::new("git: workers closed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    #[tokio::test]
    async fn permit_wait_wakes_immediately_on_cancel() {
        static SINGLE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let _held = SINGLE.acquire().await.unwrap();

        let cancelled = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(tokio::sync::Notify::new());

        // Waiting wakes immediately on cancel_notify.
        let c = Arc::clone(&cancelled);
        let n = Arc::clone(&notify);
        let waiter = tokio::spawn(async move { acquire_worker_permit(&SINGLE, &c, &n).await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(!waiter.is_finished());
        cancelled.store(true, Ordering::Release);
        notify.notify_waiters();
        let err = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(err.message(), CANCELLED_MSG);
    }

    #[tokio::test]
    async fn dropped_spawn_retains_working_budget_until_blocking_work_drains() {
        let mut workers = crate::runtime::blocking::BlockingWork::default();
        let limits = crate::runtime::limits::TenantLimits::new(64 * 1024 * 1024);
        let budget = Arc::new(super::super::WorkingBudget::reserve(&limits, "fetch").unwrap());
        let executor = GitBlockingExecutor {
            workers: workers.handle(),
            budget: Arc::clone(&budget),
            hold: Arc::new(Mutex::new(None)),
            cancelled: Arc::new(AtomicBool::new(false)),
            cancel_notify: Arc::new(tokio::sync::Notify::new()),
            fatal_error: Arc::new(Mutex::new(None)),
            path: "/budget-test".into(),
        };
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let mut fut = gix::BlockingExecutor::spawn_blocking(
            &executor,
            Box::new(move || {
                started.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            }),
        );
        tokio::select! {
            res = &mut fut => panic!("worker ended early: {res:?}"),
            res = ready => res.unwrap(),
        }
        drop(fut);
        drop(executor);
        drop(budget);
        assert!(
            limits.host_attached_bytes() > 0,
            "abandoned blocking worker must retain WorkingBudget"
        );
        release.send(()).unwrap();
        workers.finish().await.unwrap();
        assert_eq!(limits.host_attached_bytes(), 0);
    }
}
