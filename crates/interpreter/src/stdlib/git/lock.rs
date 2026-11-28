//! One Git operation at a time per repository. Repositories are read and
//! changed in place, and runs sharing a named volume can reach one repository
//! at once. Only one server process works on a repository, so a lock within
//! the process is enough; two processes changing one repository could undo
//! each other's changes.
use crate::runtime::fs::FileIdentity;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use wasmtime::Result;

static SLOTS: Mutex<Option<HashMap<FileIdentity, Weak<Semaphore>>>> = Mutex::new(None);

/// Holds a repository, identified by its directory, until dropped.
pub(super) struct RepositoryLock {
    _permit: OwnedSemaphorePermit,
}

impl RepositoryLock {
    fn slot_for(repository: FileIdentity) -> Arc<Semaphore> {
        let mut slots = SLOTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slots = slots.get_or_insert_with(HashMap::new);
        slots.retain(|_, slot| slot.strong_count() > 0);
        if let Some(slot) = slots.get(&repository).and_then(Weak::upgrade) {
            slot
        } else {
            let slot = Arc::new(Semaphore::new(1));
            slots.insert(repository, Arc::downgrade(&slot));
            slot
        }
    }

    /// Asynchronously waits for the repository to be free without occupying a
    /// blocking thread, giving up immediately once `cancelled` is set.
    pub(super) async fn acquire(
        repository: FileIdentity,
        cancelled: &AtomicBool,
        cancel_notify: &tokio::sync::Notify,
    ) -> Result<Self> {
        let slot = Self::slot_for(repository);
        let permit = super::await_cancellable(cancelled, cancel_notify, slot.acquire_owned())
            .await
            .ok_or_else(|| wasmtime::Error::msg(super::executor::CANCELLED_MSG))?
            .map_err(|_| crate::runtime::host::fatal_host_error("git: repository lock closed"))?;
        Ok(Self { _permit: permit })
    }

    /// Synchronous acquisition for unit tests that do not run under Tokio.
    #[cfg(test)]
    pub(super) fn acquire_sync(repository: FileIdentity, cancelled: &AtomicBool) -> Result<Self> {
        let slot = Self::slot_for(repository);
        loop {
            if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                wasmtime::bail!("git: operation cancelled");
            }
            if let Ok(permit) = Arc::clone(&slot).try_acquire_owned() {
                return Ok(Self { _permit: permit });
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    #[tokio::test]
    async fn serialises_one_repository_and_gives_up_when_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let root =
            cap_std::fs::Dir::open_ambient_dir(dir.path(), cap_std::ambient_authority()).unwrap();
        let identity = FileIdentity::of(&root.dir_metadata().unwrap()).unwrap();
        let notify = Arc::new(tokio::sync::Notify::new());
        let first = RepositoryLock::acquire(identity, &AtomicBool::new(false), &notify)
            .await
            .unwrap();
        let error = RepositoryLock::acquire(identity, &AtomicBool::new(true), &notify)
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("cancelled"));

        let waiter_notify = Arc::clone(&notify);
        let waiter = tokio::spawn(async move {
            RepositoryLock::acquire(identity, &AtomicBool::new(false), &waiter_notify)
                .await
                .map(drop)
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());
        drop(first);
        waiter.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn waiting_lock_wakes_immediately_on_cancel_notify() {
        let dir = tempfile::tempdir().unwrap();
        let root =
            cap_std::fs::Dir::open_ambient_dir(dir.path(), cap_std::ambient_authority()).unwrap();
        let identity = FileIdentity::of(&root.dir_metadata().unwrap()).unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(tokio::sync::Notify::new());
        let _first = RepositoryLock::acquire(identity, &cancelled, &notify)
            .await
            .unwrap();

        let waiter_cancelled = Arc::clone(&cancelled);
        let waiter_notify = Arc::clone(&notify);
        let waiter = tokio::spawn(async move {
            RepositoryLock::acquire(identity, &waiter_cancelled, &waiter_notify).await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(!waiter.is_finished());
        cancelled.store(true, Ordering::Release);
        notify.notify_waiters();
        let error = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap()
            .err()
            .unwrap();
        assert!(error.to_string().contains("cancelled"));
    }
}
