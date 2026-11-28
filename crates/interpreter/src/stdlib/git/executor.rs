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

#[cfg(test)]
static INJECT_PANIC_PATHS: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);

#[cfg(test)]
pub(super) fn inject_worker_panic_for_path(path: &str) {
    INJECT_PANIC_PATHS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_or_insert_with(std::collections::HashSet::new)
        .insert(path.to_owned());
}

#[derive(Clone)]
pub(super) struct GitBlockingExecutor {
    pub(super) workers: BlockingWorkHandle,
    pub(super) budget: Arc<super::WorkingBudget>,
    pub(super) hold: Arc<Mutex<Option<Weak<RepositoryHold>>>>,
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) cancel_notify: Arc<tokio::sync::Notify>,
    pub(super) fatal_error: Arc<Mutex<Option<BlockingWorkError>>>,
    #[cfg(test)]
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
        #[cfg(test)]
        let path = self.path.clone();
        Box::pin(async move {
            let permit = acquire_worker_permit(&WORKERS, &cancelled, &cancel_notify).await?;
            let result = workers
                .spawn(move || {
                    let _permit = permit;
                    let _budget = budget;
                    let _hold = active_hold;
                    #[cfg(test)]
                    if INJECT_PANIC_PATHS
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .as_mut()
                        .is_some_and(|set| set.remove(&path))
                    {
                        panic!("injected worker failure");
                    }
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
