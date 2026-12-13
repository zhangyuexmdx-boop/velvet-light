use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

/// One running query and one replaceable pending query; never joins on the UI thread.
pub struct QueryWorker<Q, R> {
    wake: mpsc::SyncSender<()>,
    pending: Arc<Mutex<Option<(u64, Q)>>>,
    ready: Arc<Mutex<Option<(u64, R)>>>,
    generation: Arc<AtomicU64>,
}

impl<Q: Send + 'static, R: Send + 'static> QueryWorker<Q, R> {
    pub fn start(
        mut query: impl FnMut(Q) -> R + Send + 'static,
        notify: impl Fn() + Send + 'static,
    ) -> std::io::Result<Self> {
        let (wake, rx) = mpsc::sync_channel(1);
        let pending = Arc::new(Mutex::new(None::<(u64, Q)>));
        let ready = Arc::new(Mutex::new(None));
        let generation = Arc::new(AtomicU64::new(0));
        let input = pending.clone();
        let output = ready.clone();
        let epoch = generation.clone();
        std::thread::Builder::new()
            .name("velt-query".into())
            .spawn(Box::new(move || {
                while rx.recv().is_ok() {
                    let request = input.lock().ok().and_then(|mut slot| slot.take());
                    let Some((id, request)) = request else {
                        continue;
                    };
                    let result = query(request);
                    if epoch.load(Ordering::Acquire) == id {
                        let old = output
                            .lock()
                            .ok()
                            .and_then(|mut slot| slot.replace((id, result)));
                        drop(old);
                        notify();
                    }
                }
            }) as Box<dyn FnOnce() + Send>)?;
        Ok(Self {
            wake,
            pending,
            ready,
            generation,
        })
    }

    pub fn request(&self, request: Q) {
        let id = self
            .generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        if let Ok(mut slot) = self.pending.lock() {
            *slot = Some((id, request));
        }
        let _ = self.wake.try_send(());
    }

    pub fn take(&self) -> Option<R> {
        let (id, result) = self.ready.lock().ok()?.take()?;
        (id == self.generation.load(Ordering::Acquire)).then_some(result)
    }

    pub fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut slot) = self.pending.lock() {
            *slot = None;
        }
        if let Ok(mut slot) = self.ready.lock() {
            *slot = None;
        }
    }
}

impl<Q, R> Drop for QueryWorker<Q, R> {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::Release);
        if let Ok(mut slot) = self.pending.lock() {
            *slot = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn superseded_queries_never_publish_and_pending_work_is_coalesced()
    -> Result<(), Box<dyn std::error::Error>> {
        let (started, running) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let (notify, ready) = mpsc::channel();
        let worker = QueryWorker::start(
            move |value| {
                if value == 1 {
                    let _ = started.send(());
                    let _ = gate.recv();
                }
                value
            },
            move || {
                let _ = notify.send(());
            },
        )?;
        worker.request(1);
        running.recv_timeout(Duration::from_secs(2))?;
        worker.request(2);
        worker.request(3);
        release.send(())?;
        ready.recv_timeout(Duration::from_secs(2))?;
        assert_eq!(worker.take(), Some(3));
        assert!(ready.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn cancelling_discards_completed_work_and_drop_does_not_wait()
    -> Result<(), Box<dyn std::error::Error>> {
        let (notify, ready) = mpsc::channel();
        let worker = QueryWorker::start(
            |value: u32| value,
            move || {
                let _ = notify.send(());
            },
        )?;
        worker.request(7);
        ready.recv_timeout(Duration::from_secs(2))?;
        worker.cancel();
        assert_eq!(worker.take(), None);
        let (started, running) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let worker = QueryWorker::start(
            move |()| {
                let _ = started.send(());
                let _ = gate.recv();
            },
            || {},
        )?;
        worker.request(());
        running.recv_timeout(Duration::from_secs(2))?;
        drop(worker);
        release.send(())?;
        Ok(())
    }
}
