use anyhow::Result;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct CoalescedFsBatch {
    pub modified_paths: Vec<PathBuf>,
    pub affected_dirs: Vec<PathBuf>,
    pub git_state_changed: bool,
    pub overflowed: bool,
}

impl CoalescedFsBatch {
    pub fn is_empty(&self) -> bool {
        self.modified_paths.is_empty() && !self.git_state_changed && !self.overflowed
    }
}

/// Coalescing filesystem watcher that collapses bursts of external Agent edits into
/// bounded deduplicated batches without triggering full workspace scans.
pub struct CoalescedWatcher {
    _watcher: RecommendedWatcher,
    rx: Receiver<CoalescedFsBatch>,
    paused: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
}

const MAX_BATCH_PATHS: usize = 512;

impl CoalescedWatcher {
    pub fn start(roots: &[PathBuf], debounce_ms: u64) -> Result<Self> {
        let (raw_tx, raw_rx) = mpsc::channel::<notify::Result<Event>>();
        let (batch_tx, batch_rx) = mpsc::channel::<CoalescedFsBatch>();

        let mut watcher = notify::recommended_watcher(move |res| {
            let _ = raw_tx.send(res);
        })?;

        for root in roots {
            if root.exists() {
                watcher.watch(root, RecursiveMode::Recursive)?;
            }
        }

        let paused = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let paused_bg = Arc::clone(&paused);
        let shutdown_bg = Arc::clone(&shutdown);
        let debounce = Duration::from_millis(debounce_ms.max(30));

        thread::Builder::new()
            .name("hd-fs-watcher".into())
            .spawn(move || {
                let mut pending_paths: HashSet<PathBuf> = HashSet::new();
                let mut pending_dirs: HashSet<PathBuf> = HashSet::new();
                let mut git_dirty = false;
                let mut overflowed = false;
                let mut first_event_at: Option<Instant> = None;

                while !shutdown_bg.load(Ordering::Relaxed) {
                    let wait = match first_event_at {
                        Some(ts) => debounce.saturating_sub(ts.elapsed()),
                        None => Duration::from_millis(120),
                    };
                    match raw_rx.recv_timeout(wait) {
                        Ok(Ok(event)) => {
                            if should_ignore_event_kind(&event.kind) {
                                continue;
                            }
                            for path in event.paths {
                                if is_git_internal_path(&path) {
                                    // Ignore ephemeral `.git/*.lock` files so read/status probes never loop
                                    if !is_git_ephemeral_lock(&path) {
                                        git_dirty = true;
                                    }
                                    continue;
                                }
                                if is_noisy_build_path(&path) {
                                    continue;
                                }
                                if pending_paths.len() < MAX_BATCH_PATHS {
                                    if let Some(parent) = path.parent() {
                                        pending_dirs.insert(parent.to_path_buf());
                                    }
                                    pending_paths.insert(path);
                                } else {
                                    overflowed = true;
                                }
                            }
                            if first_event_at.is_none()
                                && (!pending_paths.is_empty() || git_dirty || overflowed)
                            {
                                first_event_at = Some(Instant::now());
                            }
                        }
                        Ok(Err(_)) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }

                    if let Some(ts) = first_event_at {
                        if ts.elapsed() >= debounce && !paused_bg.load(Ordering::Relaxed) {
                            let batch = CoalescedFsBatch {
                                modified_paths: pending_paths.drain().collect(),
                                affected_dirs: pending_dirs.drain().collect(),
                                git_state_changed: git_dirty,
                                overflowed,
                            };
                            git_dirty = false;
                            overflowed = false;
                            first_event_at = None;
                            if !batch.is_empty() && batch_tx.send(batch).is_err() {
                                break;
                            }
                        }
                    }
                }
            })?;

        Ok(Self {
            _watcher: watcher,
            rx: batch_rx,
            paused,
            shutdown,
        })
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub fn drain_batches(&self) -> Vec<CoalescedFsBatch> {
        let mut out = Vec::new();
        while let Ok(batch) = self.rx.try_recv() {
            out.push(batch);
        }
        out
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Option<CoalescedFsBatch> {
        self.rx.recv_timeout(timeout).ok()
    }
}

impl Drop for CoalescedWatcher {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

/// Thread-safe accumulator for pending Git/UI invalidation while a panel is hidden.
#[derive(Debug, Default)]
pub struct DeferredInvalidation {
    inner: Mutex<CoalescedFsBatch>,
}

impl DeferredInvalidation {
    pub fn record(&self, batch: CoalescedFsBatch) {
        let mut guard = self.inner.lock();
        guard.git_state_changed |= batch.git_state_changed;
        guard.overflowed |= batch.overflowed;
        for p in batch.modified_paths {
            if guard.modified_paths.len() < MAX_BATCH_PATHS && !guard.modified_paths.contains(&p) {
                guard.modified_paths.push(p);
            }
        }
        for d in batch.affected_dirs {
            if guard.affected_dirs.len() < MAX_BATCH_PATHS && !guard.affected_dirs.contains(&d) {
                guard.affected_dirs.push(d);
            }
        }
    }

    pub fn take(&self) -> CoalescedFsBatch {
        std::mem::take(&mut *self.inner.lock())
    }
}

fn should_ignore_event_kind(kind: &EventKind) -> bool {
    matches!(kind, EventKind::Access(_))
}

fn is_git_internal_path(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
}

fn is_git_ephemeral_lock(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("lock"))
}

fn is_noisy_build_path(path: &Path) -> bool {
    path.components().any(|c| {
        let s = c.as_os_str();
        s == "target" || s == "node_modules" || s == ".handsdown-local"
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn coalesces_burst_edits_into_deduplicated_batch() {
        let tmp = tempfile::tempdir().unwrap();
        let watcher = CoalescedWatcher::start(&[tmp.path().to_path_buf()], 80).unwrap();

        let target = tmp.path().join("burst.txt");
        for i in 0..10 {
            fs::write(&target, format!("write {i}")).unwrap();
        }

        let batch = watcher
            .recv_timeout(Duration::from_secs(3))
            .expect("expected coalesced fs event");
        assert!(
            batch
                .modified_paths
                .iter()
                .any(|p| p.file_name().and_then(|n| n.to_str()) == Some("burst.txt"))
        );
    }
}
