//! Coalesced maintenance work; shutdown drains the latest rule edit.

use std::sync::{Arc, Condvar, Mutex};

use velt_core::{CoreError, SystemSnapshot, WatchdogRule};

use crate::Maintenance;

type SnapshotWork = (Arc<SystemSnapshot>, Arc<[WatchdogRule]>);

#[derive(Default)]
struct Pending {
    snapshot: Option<SnapshotWork>,
    history: Option<Option<u64>>,
    rules: Option<Arc<[WatchdogRule]>>,
    settings: Option<crate::SettingsWrite>,
    stopping: bool,
}

#[derive(Default)]
pub(crate) struct MaintenanceQueue {
    pending: Mutex<Pending>,
    ready: Condvar,
}

impl MaintenanceQueue {
    pub fn send(&self, command: Maintenance) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.stopping {
            return;
        }
        match command {
            Maintenance::Snapshot(snapshot, rules) => pending.snapshot = Some((snapshot, rules)),
            Maintenance::History(page) => pending.history = Some(page),
            Maintenance::Rules(rules) => {
                if let Some((_, snapshot_rules)) = &mut pending.snapshot {
                    *snapshot_rules = rules.clone();
                }
                pending.rules = Some(rules);
            }
            Maintenance::Settings(write) => pending.settings = Some(write),
            Maintenance::Shutdown => {
                pending.stopping = true;
                pending.snapshot = None;
                pending.history = None;
            }
        }
        self.ready.notify_one();
    }

    pub fn recv(&self) -> Maintenance {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(rules) = pending.rules.take() {
                return Maintenance::Rules(rules);
            }
            if let Some(write) = pending.settings.take() {
                return Maintenance::Settings(write);
            }
            if pending.stopping {
                return Maintenance::Shutdown;
            }
            if let Some(page) = pending.history.take() {
                return Maintenance::History(page);
            }
            if let Some((snapshot, rules)) = pending.snapshot.take() {
                return Maintenance::Snapshot(snapshot, rules);
            }
            pending = self.ready.wait(pending).unwrap_or_else(|e| e.into_inner());
        }
    }
}

pub(crate) fn acknowledge_rules(
    pending: &mut Option<Arc<[WatchdogRule]>>,
    saved: &Arc<[WatchdogRule]>,
    result: &Result<(), CoreError>,
) {
    if result.is_ok()
        && pending
            .as_ref()
            .is_some_and(|rules| Arc::ptr_eq(rules, saved))
    {
        *pending = None;
    }
}

pub(crate) fn flush_rules(
    pending: &mut Option<Arc<[WatchdogRule]>>,
    save: impl FnOnce(&[WatchdogRule]) -> Result<(), CoreError>,
) -> Result<(), CoreError> {
    if let Some(rules) = pending {
        save(rules)?;
        *pending = None;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_and_edits_coalesce_and_shutdown_drains_latest_rules() {
        let queue = MaintenanceQueue::default();
        let snapshot = Arc::new(SystemSnapshot {
            timestamp_ms: 1,
            summary: velt_core::SystemSummary::default(),
            processes: Vec::new(),
            ports: Vec::new(),
        });
        let rules: Arc<[WatchdogRule]> = Arc::from([]);
        for page in 0..1000 {
            queue.send(Maintenance::Snapshot(snapshot.clone(), rules.clone()));
            queue.send(Maintenance::History(Some(page)));
            queue.send(Maintenance::Rules(rules.clone()));
        }
        assert_eq!(Arc::strong_count(&snapshot), 2);
        let edited: Arc<[WatchdogRule]> = Vec::new().into();
        queue.send(Maintenance::Rules(edited.clone()));
        assert!(matches!(queue.recv(), Maintenance::Rules(r) if Arc::ptr_eq(&r, &edited)));
        assert!(matches!(queue.recv(), Maintenance::History(Some(999))));
        assert!(matches!(queue.recv(), Maintenance::Snapshot(_, r) if Arc::ptr_eq(&r, &edited)));
        queue.send(Maintenance::History(Some(1000)));
        queue.send(Maintenance::History(None));
        assert!(matches!(queue.recv(), Maintenance::History(None)));
        queue.send(Maintenance::Rules(rules.clone()));
        queue.send(Maintenance::Shutdown);
        assert!(matches!(queue.recv(), Maintenance::Rules(r) if Arc::ptr_eq(&r, &rules)));
        assert!(matches!(queue.recv(), Maintenance::Shutdown));
    }

    #[test]
    fn failed_and_stale_saves_keep_latest_rules_for_exit_retry() {
        let old: Arc<[WatchdogRule]> = Vec::new().into();
        let latest: Arc<[WatchdogRule]> = Vec::new().into();
        let mut pending = Some(latest.clone());
        acknowledge_rules(&mut pending, &old, &Ok(()));
        assert!(pending.is_some());
        acknowledge_rules(&mut pending, &latest, &Err(CoreError::NotFound));
        assert!(pending.is_some());
        assert!(flush_rules(&mut pending, |_| Err(CoreError::NotFound)).is_err());
        assert!(pending.is_some());
        flush_rules(&mut pending, |_| Ok(())).unwrap();
        assert!(pending.is_none());
    }
}
