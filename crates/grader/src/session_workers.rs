//! Bounded CPU workers for sessions, with cancellation and joined teardown.
//!
//! A stream of session futures overlaps I/O but polls their CPU work in one
//! parent task. Blocking workers each drive a session while the shared Tokio
//! runtime remains available for its RPC servers and timers.

use std::future::Future;

use tokio::{
    runtime::Handle,
    sync::watch,
    task::{JoinError, JoinSet},
};

pub(crate) struct SessionWorkers<T: Send + 'static> {
    workers: JoinSet<Option<T>>,
    cancel: watch::Sender<bool>,
    limit: usize,
}

impl<T: Send + 'static> SessionWorkers<T> {
    pub(crate) fn new(limit: usize) -> Self {
        assert!((1..=super::grade::MAX_COMPONENT_JOBS).contains(&limit));
        let (cancel, _) = watch::channel(false);
        Self {
            workers: JoinSet::new(),
            cancel,
            limit,
        }
    }

    pub(crate) fn spawn<F, Make>(&mut self, make: Make)
    where
        F: Future<Output = T> + 'static,
        Make: FnOnce() -> F + Send + 'static,
    {
        assert!(self.workers.len() < self.limit);
        assert!(!*self.cancel.borrow());
        let mut cancel = self.cancel.subscribe();
        let runtime = Handle::current();
        self.workers.spawn_blocking(move || {
            runtime.block_on(async move {
                tokio::select! {
                    biased;
                    // Dropping the pool also cancels a worker that has not started.
                    _ = cancel.wait_for(|cancelled| *cancelled) => None,
                    result = make() => Some(result),
                }
            })
        });
    }

    pub(crate) async fn next(&mut self) -> Option<Result<T, JoinError>> {
        assert!(!*self.cancel.borrow());
        self.workers.join_next().await.map(|joined| {
            joined.map(|value| value.expect("a session can only be cancelled during pool teardown"))
        })
    }

    pub(crate) async fn shutdown(&mut self) {
        self.cancel.send_replace(true);
        let remaining = self.workers.len();
        assert!(remaining <= self.limit);
        // Await cancellation so users, worlds and ports are released before
        // another grading phase starts. A panic remains a programming error.
        for _ in 0..remaining {
            if let Some(Err(error)) = self.workers.join_next().await {
                if error.is_panic() {
                    std::panic::resume_unwind(error.into_panic());
                }
                // A runtime cancellation during shutdown needs no result.
                assert!(error.is_cancelled());
            }
        }
        assert!(self.workers.is_empty());
    }
}

impl<T: Send + 'static> Drop for SessionWorkers<T> {
    fn drop(&mut self) {
        // The enclosing grade can itself be cancelled. Owned worker inputs
        // remain valid until each session observes cancellation and drops.
        self.cancel.send_replace(true);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use tokio::{
        sync::{Barrier, oneshot},
        time::{Duration, timeout},
    };

    use super::*;

    // A deadlocked worker must fail the test rather than hang the CI runner.
    const TEST_WALL: Duration = Duration::from_secs(10);

    #[tokio::test]
    async fn sessions_are_driven_on_distinct_worker_threads() {
        let mut workers = SessionWorkers::new(2);
        let barrier = Arc::new(Barrier::new(2));
        for _ in 0..2 {
            let barrier = barrier.clone();
            workers.spawn(move || async move {
                let before = std::thread::current().id();
                barrier.wait().await;
                assert_eq!(before, std::thread::current().id());
                before
            });
        }
        let first = timeout(TEST_WALL, workers.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let second = timeout(TEST_WALL, workers.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_ne!(first, second);
        assert!(workers.next().await.is_none());
        workers.shutdown().await;
    }

    struct Released(Arc<AtomicUsize>);
    impl Drop for Released {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn shutdown_waits_for_session_cleanup() {
        let mut workers = SessionWorkers::new(1);
        let released = Arc::new(AtomicUsize::new(0));
        let owned = released.clone();
        let (started, ready) = oneshot::channel();
        workers.spawn(move || async move {
            let _release = Released(owned);
            started.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        timeout(TEST_WALL, ready).await.unwrap().unwrap();
        assert_eq!(released.load(Ordering::SeqCst), 0);
        timeout(TEST_WALL, workers.shutdown()).await.unwrap();
        assert_eq!(released.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn dropping_the_pool_cancels_owned_work() {
        let mut workers = SessionWorkers::new(1);
        let (started, ready) = oneshot::channel();
        let (released, finished) = oneshot::channel();
        struct SignalOnDrop(Option<oneshot::Sender<()>>);
        impl Drop for SignalOnDrop {
            fn drop(&mut self) {
                // The observer may already have timed out if this test fails.
                let _ = self.0.take().expect("one release signal").send(());
            }
        }
        workers.spawn(move || async move {
            let _release = SignalOnDrop(Some(released));
            started.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        timeout(TEST_WALL, ready).await.unwrap().unwrap();
        drop(workers);
        timeout(TEST_WALL, finished).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_worker_panic_is_not_silently_discarded() {
        let mut workers = SessionWorkers::<()>::new(1);
        workers.spawn(|| async { panic!("synthetic worker failure") });
        let error = timeout(TEST_WALL, workers.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(error.is_panic());
        workers.shutdown().await;
    }
}
