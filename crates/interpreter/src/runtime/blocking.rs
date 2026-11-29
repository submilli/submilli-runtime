//! Blocking work whose cleanup belongs to an execution, not its request.

use std::fmt;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

// Match Tokio’s default blocking admission bound. Repository-lock waiters
// must not consume Git’s smaller active-operation limit before taking the lock.
static WORKER_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(512);

/// A failure of the worker boundary, rather than an operation's returned error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockingWorkError {
    WorkerPanicked,
    WorkerCancelled,
    ResultChannelClosed,
    RuntimeUnavailable,
    AllocationFailed,
    ThreadSpawnFailed,
}

impl fmt::Display for BlockingWorkError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::WorkerPanicked => "blocking worker panicked",
            Self::WorkerCancelled => "blocking worker was cancelled before returning",
            Self::ResultChannelClosed => "blocking worker result channel closed before returning",
            Self::RuntimeUnavailable => "blocking worker requires a Tokio runtime",
            Self::AllocationFailed => "could not reserve blocking worker ownership records",
            Self::ThreadSpawnFailed => "could not create blocking worker thread",
        })
    }
}

impl std::error::Error for BlockingWorkError {}

/// All failures observed while draining abandoned workers.
#[derive(Debug)]
pub struct BlockingWorkDrainError {
    errors: Vec<BlockingWorkError>,
}

impl BlockingWorkDrainError {
    pub fn errors(&self) -> &[BlockingWorkError] {
        &self.errors
    }
}

impl fmt::Display for BlockingWorkDrainError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, error) in self.errors.iter().enumerate() {
            if index > 0 {
                out.write_str("; ")?;
            }
            error.fmt(out)?;
        }
        Ok(())
    }
}

impl std::error::Error for BlockingWorkDrainError {}

#[derive(Default)]
struct BlockingWorkState {
    next_id: u64,
    pending: Vec<(u64, Worker)>,
    drain_failures: Vec<BlockingWorkError>,
    draining: bool,
}

impl BlockingWorkState {
    fn reserve_worker(&mut self) -> Result<(), BlockingWorkError> {
        let outstanding = self
            .pending
            .len()
            .checked_add(1)
            .ok_or(BlockingWorkError::AllocationFailed)?;
        self.pending
            .try_reserve(1)
            .map_err(|_| BlockingWorkError::AllocationFailed)?;
        self.drain_failures
            .try_reserve(outstanding)
            .map_err(|_| BlockingWorkError::AllocationFailed)?;
        Ok(())
    }

    fn alloc_id(&mut self) -> Result<u64, BlockingWorkError> {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(BlockingWorkError::AllocationFailed)?;
        Ok(id)
    }
}

/// Embedders must finish draining before releasing execution resources.
/// Dropping a waiter leaves its actual blocking worker registered here.
#[derive(Default)]
pub struct BlockingWork {
    state: Arc<Mutex<BlockingWorkState>>,
}

/// Cloneable handle that registers blocking workers with the owning [`BlockingWork`].
#[derive(Clone)]
pub struct BlockingWorkHandle {
    state: Arc<Mutex<BlockingWorkState>>,
}

struct DrainGuard<'a> {
    state: &'a Arc<Mutex<BlockingWorkState>>,
}

impl Drop for DrainGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.draining = false;
        }
    }
}

impl BlockingWork {
    /// Returns a cloneable handle that schedules work owned by this tracker.
    pub fn handle(&self) -> BlockingWorkHandle {
        BlockingWorkHandle {
            state: Arc::clone(&self.state),
        }
    }

    /// Run a synchronous closure on an owned native thread and await its result.
    /// At most 512 such threads are admitted across executions, independently
    /// of the Tokio runtime’s blocking-pool configuration.
    /// Cancellation leaves the join registered until another finish call drains it.
    pub async fn spawn<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, BlockingWorkError> {
        self.handle().spawn(work).await
    }

    #[cfg(test)]
    async fn spawn_with_slots<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> T + Send + 'static,
        slots: &'static tokio::sync::Semaphore,
    ) -> Result<T, BlockingWorkError> {
        self.handle().spawn_with_slots(work, slots).await
    }

    /// Drain all owned work, even when one worker fails. Cancelling this future
    /// retains unfinished joins and failures already observed for a later call.
    pub async fn finish(&mut self) -> Result<(), BlockingWorkDrainError> {
        {
            // Poison may leave worker ownership records partly updated. AGENTS.md
            // permits poisoned-lock panics rather than recovering this state.
            let mut guard = self
                .state
                .lock()
                .expect("blocking work state lock poisoned");
            guard.draining = true;
        }
        let _drain_guard = DrainGuard { state: &self.state };
        loop {
            let next_id = {
                let guard = self
                    .state
                    .lock()
                    .expect("blocking work state lock poisoned");
                guard.pending.last().map(|(id, _)| *id)
            };
            let Some(id) = next_id else {
                break;
            };
            let Some(worker) = wait_and_remove_worker(&self.state, id).await else {
                // Another live `BlockingWorkHandle::spawn` waiter already removed and joined it.
                continue;
            };
            if let Err(error) = worker.join() {
                let mut guard = self
                    .state
                    .lock()
                    .expect("blocking work state lock poisoned");
                // spawn reserved space for every outstanding worker's failure.
                guard.drain_failures.push(error);
            }
        }
        let mut guard = self
            .state
            .lock()
            .expect("blocking work state lock poisoned");
        if guard.drain_failures.is_empty() {
            return Ok(());
        }
        Err(BlockingWorkDrainError {
            errors: std::mem::take(&mut guard.drain_failures),
        })
    }
}

impl BlockingWorkHandle {
    /// Run a synchronous closure on an owned native thread and await its result.
    /// At most 512 such threads are admitted across executions, independently
    /// of the Tokio runtime’s blocking-pool configuration.
    /// Cancellation leaves the join registered until the owning [`BlockingWork::finish`] drains it.
    pub async fn spawn<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, BlockingWorkError> {
        self.spawn_with_slots(work, &WORKER_SLOTS).await
    }

    async fn spawn_with_slots<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        slots: &'static tokio::sync::Semaphore,
    ) -> Result<T, BlockingWorkError> {
        tokio::runtime::Handle::try_current().map_err(|_| BlockingWorkError::RuntimeUnavailable)?;
        let permit = slots
            .acquire()
            .await
            .map_err(|_| BlockingWorkError::WorkerCancelled)?;
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let id = {
            // Poison may leave worker ownership records partly updated. AGENTS.md
            // permits poisoned-lock panics rather than recovering this state.
            let mut guard = self
                .state
                .lock()
                .expect("blocking work state lock poisoned");
            if guard.draining {
                return Err(BlockingWorkError::WorkerCancelled);
            }
            guard.reserve_worker()?;
            let id = guard.alloc_id()?;
            let worker = Worker::start(
                move || {
                    // Undelivered results are destroyed before the worker completes.
                    let _ = sender.send(work());
                },
                Some(permit),
            )?;
            guard.pending.push((id, worker));
            id
        };
        let worker = wait_and_remove_worker(&self.state, id)
            .await
            .ok_or(BlockingWorkError::WorkerCancelled)?;
        worker.join()?;
        receive_result(receiver).await
    }
}

async fn wait_and_remove_worker(state: &Arc<Mutex<BlockingWorkState>>, id: u64) -> Option<Worker> {
    let signal = {
        let guard = state.lock().expect("blocking work state lock poisoned");
        guard
            .pending
            .iter()
            .find(|(entry_id, _)| *entry_id == id)
            .map(|(_, worker)| Arc::clone(&worker.signal))?
    };
    while !signal.done.load(Ordering::Acquire) {
        let notified = signal.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if signal.done.load(Ordering::Acquire) {
            break;
        }
        notified.await;
    }
    // Completion wakes the owner during thread teardown. Never synchronously
    // join a thread whose remaining teardown could still block the executor.
    loop {
        {
            let mut guard = state.lock().expect("blocking work state lock poisoned");
            let pos = guard
                .pending
                .iter()
                .position(|(entry_id, _)| *entry_id == id)?;
            if guard.pending[pos].1.thread.is_finished() {
                return Some(guard.pending.swap_remove(pos).1);
            }
        }
        tokio::task::yield_now().await;
    }
}

struct CompletionSignal {
    done: AtomicBool,
    notify: tokio::sync::Notify,
}

struct Worker {
    thread: std::thread::JoinHandle<Result<(), BlockingWorkError>>,
    signal: Arc<CompletionSignal>,
}

impl Worker {
    fn start(
        work: impl FnOnce() + Send + 'static,
        permit: Option<tokio::sync::SemaphorePermit<'static>>,
    ) -> Result<Self, BlockingWorkError> {
        Self::start_with(std::thread::Builder::new(), work, permit)
    }

    fn start_with(
        builder: std::thread::Builder,
        work: impl FnOnce() + Send + 'static,
        permit: Option<tokio::sync::SemaphorePermit<'static>>,
    ) -> Result<Self, BlockingWorkError> {
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| BlockingWorkError::RuntimeUnavailable)?;
        let signal = Arc::new(CompletionSignal {
            done: AtomicBool::new(false),
            notify: tokio::sync::Notify::new(),
        });
        let completion = Completion(Arc::clone(&signal));
        let thread = builder
            .spawn(move || {
                let _permit = permit;
                let _completion = completion;
                let _runtime = runtime.enter();
                // This is the worker panic boundary, equivalent to the pool’s
                // boundary. Payload cleanup stays on this owned thread.
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
                    Ok(()) => Ok(()),
                    Err(payload) => {
                        dispose_panic_payload(payload);
                        Err(BlockingWorkError::WorkerPanicked)
                    }
                }
            })
            .map_err(|_| BlockingWorkError::ThreadSpawnFailed)?;
        Ok(Self { thread, signal })
    }

    fn join(self) -> Result<(), BlockingWorkError> {
        match self.thread.join() {
            Ok(result) => result,
            Err(payload) => {
                dispose_panic_payload(payload);
                Err(BlockingWorkError::WorkerPanicked)
            }
        }
    }
}

struct Completion(Arc<CompletionSignal>);

impl Drop for Completion {
    fn drop(&mut self) {
        self.0.done.store(true, Ordering::Release);
        self.0.notify.notify_waiters();
    }
}

fn dispose_panic_payload(mut payload: Box<dyn std::any::Any + Send>) {
    // Payload destructors are arbitrary embedder code. Dispose each payload
    // outside an active unwind; a destructor's replacement panic is disposed
    // iteratively, preserving ownership without recursive drop or leaking it.
    loop {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload))) {
            Ok(()) => return,
            Err(replacement) => payload = replacement,
        }
    }
}

async fn receive_result<T>(
    receiver: tokio::sync::oneshot::Receiver<T>,
) -> Result<T, BlockingWorkError> {
    receiver
        .await
        .map_err(|_| BlockingWorkError::ResultChannelClosed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn worker_panics_return_errors_and_allow_follow_up() {
        let mut workers = BlockingWork::default();
        assert_eq!(
            workers.spawn(|| panic!("injected worker panic")).await,
            Err(BlockingWorkError::WorkerPanicked)
        );
        assert_eq!(
            workers.spawn(|| std::panic::panic_any(42_u32)).await,
            Err(BlockingWorkError::WorkerPanicked)
        );
        assert!(workers.finish().await.is_ok());
        assert_eq!(workers.spawn(|| 42).await, Ok(42));
        assert_eq!(
            workers.spawn(|| Err::<(), _>("operation failed")).await,
            Ok(Err("operation failed"))
        );
    }

    #[test]
    fn spawning_without_runtime_returns_error() {
        let mut workers = BlockingWork::default();
        let mut future = Box::pin(workers.spawn(|| 42));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(matches!(
            std::future::Future::poll(future.as_mut(), &mut context),
            std::task::Poll::Ready(Err(BlockingWorkError::RuntimeUnavailable))
        ));
        drop(future);
        assert!(workers.state.lock().unwrap().pending.is_empty());
    }

    #[tokio::test]
    async fn closed_result_channel_returns_error() {
        let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
        drop(sender);
        assert_eq!(
            receive_result(receiver).await,
            Err(BlockingWorkError::ResultChannelClosed)
        );
    }

    #[tokio::test]
    async fn thread_admission_failure_returns_error_and_allows_follow_up() {
        let result = Worker::start_with(
            std::thread::Builder::new().stack_size(usize::MAX),
            || {},
            None,
        );
        assert!(matches!(result, Err(BlockingWorkError::ThreadSpawnFailed)));
        let mut workers = BlockingWork::default();
        assert_eq!(workers.spawn(|| 42).await, Ok(42));
        workers.finish().await.unwrap();
    }

    #[tokio::test]
    async fn panicking_payload_destructors_are_disposed_without_interrupting_drain() {
        struct Payload(std::sync::Arc<std::sync::atomic::AtomicUsize>, u8);
        impl Drop for Payload {
            fn drop(&mut self) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if self.1 > 0 {
                    std::panic::panic_any(Payload(self.0.clone(), self.1 - 1));
                }
            }
        }
        let drops = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mark = drops.clone();
        let mut workers = BlockingWork::default();
        assert_eq!(
            workers
                .spawn(move || std::panic::panic_any(Payload(mark, 3)))
                .await,
            Err(BlockingWorkError::WorkerPanicked)
        );
        assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 4);
        assert_eq!(workers.spawn(|| 42).await, Ok(42));
        workers.finish().await.unwrap();
    }

    #[tokio::test]
    async fn native_workers_preserve_runtime_context() {
        let mut workers = BlockingWork::default();
        assert_eq!(
            workers
                .spawn(|| { tokio::runtime::Handle::current().block_on(async { 42 }) })
                .await,
            Ok(42)
        );
    }

    #[tokio::test]
    async fn admission_waits_for_abandoned_worker_cleanup_and_can_be_cancelled() {
        static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let mut first = BlockingWork::default();
        let mut second = BlockingWork::default();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let mut waiter = Box::pin(first.spawn_with_slots(
            move || {
                started.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            },
            &SLOTS,
        ));
        tokio::select! {
            result = &mut waiter => panic!("worker ended early: {result:?}"),
            result = ready => result.unwrap(),
        }
        drop(waiter);
        let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mark = called.clone();
        assert!(
            tokio::time::timeout(
                Duration::from_millis(20),
                second.spawn_with_slots(
                    move || mark.store(true, std::sync::atomic::Ordering::SeqCst),
                    &SLOTS
                )
            )
            .await
            .is_err()
        );
        assert!(second.state.lock().unwrap().pending.is_empty());
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
        release.send(()).unwrap();
        first.finish().await.unwrap();
        assert_eq!(second.spawn_with_slots(|| 42, &SLOTS).await, Ok(42));
    }

    #[tokio::test]
    async fn completed_abandoned_worker_releases_admission_before_join() {
        static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let mut workers = BlockingWork::default();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let mut waiter = Box::pin(workers.spawn_with_slots(
            move || {
                started.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
                panic!("abandoned failure");
            },
            &SLOTS,
        ));
        tokio::select! {
            result = &mut waiter => panic!("worker ended early: {result:?}"),
            result = ready => result.unwrap(),
        }
        drop(waiter);
        release.send(()).unwrap();
        assert_eq!(
            tokio::time::timeout(
                Duration::from_secs(5),
                workers.spawn_with_slots(|| 42, &SLOTS)
            )
            .await
            .unwrap(),
            Ok(42)
        );
        assert_eq!(workers.state.lock().unwrap().pending.len(), 1);
        assert_eq!(
            workers.finish().await.unwrap_err().errors(),
            &[BlockingWorkError::WorkerPanicked]
        );
    }

    #[tokio::test]
    async fn payload_cleanup_stays_owned_and_does_not_block_executor() {
        struct Payload {
            started: Option<tokio::sync::oneshot::Sender<()>>,
            gate: std::sync::mpsc::Receiver<()>,
        }
        impl Drop for Payload {
            fn drop(&mut self) {
                self.started.take().unwrap().send(()).unwrap();
                self.gate.recv_timeout(Duration::from_secs(5)).unwrap();
                panic!("payload destructor failure");
            }
        }
        let mut workers = BlockingWork::default();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let mut waiter = Box::pin(workers.spawn(move || {
            std::panic::panic_any(Payload {
                started: Some(started),
                gate,
            });
        }));
        tokio::select! {
            result = &mut waiter => panic!("worker ended early: {result:?}"),
            result = ready => result.unwrap(),
        }
        drop(waiter);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), workers.finish())
                .await
                .is_err()
        );
        assert_eq!(workers.state.lock().unwrap().pending.len(), 1);
        release.send(()).unwrap();
        let failures = workers.finish().await.unwrap_err();
        assert_eq!(failures.errors(), &[BlockingWorkError::WorkerPanicked]);
        assert_eq!(workers.spawn(|| 42).await, Ok(42));
    }

    #[tokio::test]
    async fn cancelled_waiter_retains_actual_worker_and_result_cleanup() {
        struct Output(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Output {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let mut workers = BlockingWork::default();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mark = dropped.clone();
        let mut waiter = Box::pin(workers.spawn(move || {
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            Output(mark)
        }));
        tokio::select! {
            result = &mut waiter => panic!("worker returned early: {}", result.is_ok()),
            result = ready => result.unwrap(),
        }
        drop(waiter);
        assert_eq!(workers.spawn(|| 42).await, Ok(42));
        assert_eq!(workers.state.lock().unwrap().pending.len(), 1);
        let mut finish = Box::pin(workers.finish());
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut finish)
                .await
                .is_err()
        );
        assert!(!dropped.load(std::sync::atomic::Ordering::SeqCst));
        release.send(()).unwrap();
        finish.await.unwrap();
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn cancelled_drain_retains_handles_and_every_observed_failure() {
        let mut workers = BlockingWork::default();
        let (release, gate) = std::sync::mpsc::channel();
        {
            let mut state = workers.state.lock().unwrap();
            state.reserve_worker().unwrap();
            let id = state.alloc_id().unwrap();
            state.pending.push((
                id,
                Worker::start(
                    move || {
                        gate.recv_timeout(Duration::from_secs(5)).unwrap();
                        panic!("late failure");
                    },
                    None,
                )
                .unwrap(),
            ));
        }
        for _ in 0..2 {
            let task = Worker::start(|| panic!("early failure"), None).unwrap();
            while !task.thread.is_finished() {
                tokio::task::yield_now().await;
            }
            let mut state = workers.state.lock().unwrap();
            state.reserve_worker().unwrap();
            let id = state.alloc_id().unwrap();
            state.pending.push((id, task));
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(20), workers.finish())
                .await
                .is_err()
        );
        {
            let state = workers.state.lock().unwrap();
            assert_eq!(state.pending.len(), 1);
            assert_eq!(
                state.drain_failures,
                vec![BlockingWorkError::WorkerPanicked; 2]
            );
        }
        release.send(()).unwrap();
        let errors = workers.finish().await.unwrap_err();
        assert_eq!(errors.errors(), &[BlockingWorkError::WorkerPanicked; 3]);
        assert!(workers.state.lock().unwrap().pending.is_empty());
        assert!(workers.finish().await.is_ok());
    }

    #[tokio::test]
    async fn handle_supports_concurrent_out_of_order_workers() {
        let mut workers = BlockingWork::default();
        let handle = workers.handle();
        let (release_first, gate_first) = std::sync::mpsc::channel();
        let (first_started, first_ready) = tokio::sync::oneshot::channel();
        let first_handle = handle.clone();
        let first = tokio::spawn(async move {
            first_handle
                .spawn(move || {
                    first_started.send(()).unwrap();
                    gate_first.recv_timeout(Duration::from_secs(5)).unwrap();
                    1_u32
                })
                .await
        });
        first_ready.await.unwrap();
        let second = handle.spawn(|| 2_u32).await;
        assert_eq!(second, Ok(2));
        release_first.send(()).unwrap();
        assert_eq!(first.await.unwrap(), Ok(1));
        assert!(workers.state.lock().unwrap().pending.is_empty());
        workers.finish().await.unwrap();
    }

    #[tokio::test]
    async fn cancelled_handle_spawn_is_drained_by_finish_and_concurrent_finish_is_safe() {
        let mut workers = BlockingWork::default();
        let handle = workers.handle();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let mut waiter = Box::pin(handle.spawn(move || {
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            7_u32
        }));
        tokio::select! {
            res = &mut waiter => panic!("worker ended early: {res:?}"),
            res = ready => res.unwrap(),
        }
        // Start finish() while a live handle.spawn() waiter is still awaiting the same worker.
        let mut finish = Box::pin(workers.finish());
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut finish)
                .await
                .is_err()
        );
        // New spawns via handle are rejected while draining.
        assert_eq!(
            handle.spawn(|| 1).await,
            Err(BlockingWorkError::WorkerCancelled)
        );
        release.send(()).unwrap();
        let (spawn_res, finish_res) = tokio::join!(waiter, finish);
        // Whichever removed the worker first succeeds cleanly; finish never reports a false error.
        assert!(finish_res.is_ok(), "{finish_res:?}");
        assert!(matches!(
            spawn_res,
            Ok(7) | Err(BlockingWorkError::WorkerCancelled)
        ));
        // After finish completes, handle can spawn again cleanly.
        assert_eq!(handle.spawn(|| 9).await, Ok(9));
        workers.finish().await.unwrap();
    }
}
