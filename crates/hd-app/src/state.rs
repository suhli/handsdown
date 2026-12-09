use gpui_kit::{Context, EventEmitter};
use hd_core::{
    AppConfig, BoundedLruCache, CacheStats, DirEntryInfo, LocalBackend, TerminalProfile,
    WorkspaceBackend, WorkspaceEnv, WorkspaceRegistry, WorkspaceState, create_backend,
};
use hd_fs::{CoalescedFsBatch, CoalescedWatcher, DeferredInvalidation};
use hd_git::{GitRepo, ReviewSession};
use hd_search::QuickOpenCache;
use hd_terminal::discover_local_profiles;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub enum WorkbenchEvent {
    OpenFile {
        path: PathBuf,
        line: Option<usize>,
    },
    SendPathToTerminal(PathBuf),
    RunCommandInTerminal {
        command: String,
        new_tab: bool,
    },
    FsChanged(CoalescedFsBatch),
    WorkspaceChanged,
    GitRefreshRequested,
    ConfigChanged,
}

#[derive(Debug, Clone, Default)]
pub struct DiagnosticsSnapshot {
    pub startup_ms: u128,
    pub dir_cache: CacheStats,
    pub quick_open_entries: usize,
    pub watcher_batches: u64,
    pub active_terminals: usize,
    pub open_editors: usize,
}

pub struct WorkbenchModel {
    pub config: AppConfig,
    pub config_path: PathBuf,
    pub registry: WorkspaceRegistry,
    pub registry_path: PathBuf,
    pub backend: Arc<dyn WorkspaceBackend>,
    pub terminal_profiles: Vec<TerminalProfile>,
    pub dir_cache: Mutex<BoundedLruCache<PathBuf, Vec<DirEntryInfo>>>,
    pub quick_open_cache: Mutex<QuickOpenCache>,
    pub watcher: Option<CoalescedWatcher>,
    pub deferred_git_invalidation: DeferredInvalidation,
    pub review_session: ReviewSession,
    pub startup_ms: u128,
    pub watcher_batches: u64,
    pub status_message: String,
    pub active_terminals_count: usize,
    pub open_editors_count: usize,
}

impl EventEmitter<WorkbenchEvent> for WorkbenchModel {}

impl WorkbenchModel {
    pub fn new(initial_root: Option<PathBuf>, boot_started: Instant) -> Self {
        let config_path = AppConfig::default_config_path();
        let config = AppConfig::load_or_default(&config_path).unwrap_or_default();
        let registry_path = WorkspaceRegistry::default_path();
        let mut registry = WorkspaceRegistry::load_or_default(&registry_path).unwrap_or_default();

        // Determine initial workspace without blocking on Git/WSL/filesystem scans
        if let Some(root) = initial_root {
            let abs = std::fs::canonicalize(&root).unwrap_or(root);
            if let Some(existing) = registry
                .workspaces
                .iter()
                .find(|w| w.roots.first() == Some(&abs))
                .map(|w| w.id)
            {
                registry.active_workspace_id = Some(existing);
            } else {
                let name = abs
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Workspace")
                    .to_string();
                let ws = WorkspaceState::new_local(name, vec![abs]);
                registry.upsert(ws);
            }
        } else if registry.active().is_none() {
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let name = cwd
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("HandsDown")
                .to_string();
            let ws = WorkspaceState::new_local(name, vec![cwd]);
            registry.upsert(ws);
        }

        let env = registry
            .active()
            .map(|w| w.env.clone())
            .unwrap_or(WorkspaceEnv::Local);
        let backend: Arc<dyn WorkspaceBackend> = match create_backend(&env) {
            Ok(b) => Arc::from(b),
            Err(_) => Arc::new(LocalBackend::new()),
        };

        let local_profiles = hd_terminal::merge_profiles(
            discover_local_profiles(),
            &config.terminal.custom_profiles,
        );

        let max_dirs = config.performance.max_cached_dirs;
        let max_qo = config.performance.max_quick_open_files;

        Self {
            config,
            config_path,
            registry,
            registry_path,
            backend,
            terminal_profiles: local_profiles,
            dir_cache: Mutex::new(BoundedLruCache::new(max_dirs, 8 * 1024 * 1024)),
            quick_open_cache: Mutex::new(QuickOpenCache::new(max_qo, Duration::from_secs(60))),
            watcher: None,
            deferred_git_invalidation: DeferredInvalidation::default(),
            review_session: ReviewSession::default(),
            startup_ms: boot_started.elapsed().as_millis(),
            watcher_batches: 0,
            status_message: "Ready".to_string(),
            active_terminals_count: 0,
            open_editors_count: 0,
        }
    }

    pub fn active_workspace(&self) -> Option<&WorkspaceState> {
        self.registry.active()
    }

    pub fn active_roots(&self) -> Vec<PathBuf> {
        self.active_workspace()
            .map(|w| w.roots.clone())
            .unwrap_or_default()
    }

    pub fn primary_root(&self) -> Option<PathBuf> {
        self.active_workspace().and_then(|w| w.primary_root().cloned())
    }

    pub fn primary_git_repo(&self) -> Option<GitRepo> {
        let root = self.primary_root()?;
        let repo = GitRepo::with_backend(
            root,
            self.config.git.git_binary.clone(),
            Arc::clone(&self.backend),
        );
        if repo.is_valid_repo() {
            Some(repo)
        } else {
            None
        }
    }

    /// Reads a directory lazily with bounded LRU caching (depth = 1).
    pub fn read_dir_cached(&self, dir: &Path) -> anyhow::Result<Vec<DirEntryInfo>> {
        if let Some(hit) = self.dir_cache.lock().get(&dir.to_path_buf()).cloned() {
            return Ok(hit);
        }
        let entries = self.backend.read_dir(dir)?;
        let approx_bytes = entries.len() * 128 + 64;
        self.dir_cache
            .lock()
            .insert(dir.to_path_buf(), entries.clone(), approx_bytes);
        Ok(entries)
    }

    pub fn start_watcher(&mut self) {
        let roots = self.active_roots();
        if roots.is_empty() || !matches!(self.backend.env(), WorkspaceEnv::Local) {
            self.watcher = None;
            return;
        }
        match CoalescedWatcher::start(&roots, self.config.performance.watcher_debounce_ms) {
            Ok(w) => self.watcher = Some(w),
            Err(err) => {
                tracing::warn!("file watcher unavailable: {err}");
                self.watcher = None;
            }
        }
    }

    pub fn poll_watcher(&mut self, cx: &mut Context<Self>) {
        let batches = match self.watcher.as_ref() {
            Some(w) => w.drain_batches(),
            None => return,
        };
        if batches.is_empty() {
            return;
        }
        for batch in batches {
            self.watcher_batches += 1;
            {
                let mut cache = self.dir_cache.lock();
                if batch.overflowed {
                    cache.clear();
                } else {
                    for dir in &batch.affected_dirs {
                        cache.invalidate(dir);
                    }
                }
            }
            self.quick_open_cache.lock().invalidate();
            self.deferred_git_invalidation.record(batch.clone());
            cx.emit(WorkbenchEvent::FsChanged(batch));
        }
        cx.notify();
    }

    pub fn merge_discovered_wsl_profiles(
        &mut self,
        wsl_profiles: Vec<TerminalProfile>,
        cx: &mut Context<Self>,
    ) {
        for p in wsl_profiles {
            if !self.terminal_profiles.iter().any(|e| e.id == p.id) {
                self.terminal_profiles.push(p);
            }
        }
        cx.notify();
    }

    pub fn open_file(&mut self, path: PathBuf, line: Option<usize>, cx: &mut Context<Self>) {
        if let Some(ws) = self.registry.active_mut() {
            ws.record_recent_file(path.clone());
        }
        let _ = self.registry.save_to(&self.registry_path);
        cx.emit(WorkbenchEvent::OpenFile { path, line });
    }

    pub fn switch_workspace(&mut self, id: uuid::Uuid, cx: &mut Context<Self>) {
        if self.registry.active_workspace_id == Some(id) {
            return;
        }
        if let Some(ws) = self.registry.workspaces.iter().find(|w| w.id == id).cloned() {
            self.registry.active_workspace_id = Some(id);
            self.backend = match create_backend(&ws.env) {
                Ok(b) => Arc::from(b),
                Err(_) => Arc::new(LocalBackend::new()),
            };
            self.dir_cache.lock().clear();
            self.quick_open_cache.lock().invalidate();
            self.start_watcher();
            let _ = self.registry.save_to(&self.registry_path);
            self.status_message = format!("Switched to workspace '{}'", ws.name);
            cx.emit(WorkbenchEvent::WorkspaceChanged);
            cx.notify();
        }
    }

    pub fn add_and_switch_workspace(&mut self, ws: WorkspaceState, cx: &mut Context<Self>) {
        let id = self.registry.upsert(ws);
        self.registry.active_workspace_id = None;
        self.switch_workspace(id, cx);
    }

    pub fn save_config(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.config.save_to(&self.config_path) {
            self.status_message = format!("Failed to save config: {err}");
        } else {
            self.status_message = format!("Saved {}", self.config_path.display());
        }
        cx.emit(WorkbenchEvent::ConfigChanged);
        cx.notify();
    }

    pub fn set_status(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.status_message = msg.into();
        cx.notify();
    }

    pub fn diagnostics(&self) -> DiagnosticsSnapshot {
        DiagnosticsSnapshot {
            startup_ms: self.startup_ms,
            dir_cache: self.dir_cache.lock().stats(),
            quick_open_entries: self.quick_open_cache.lock().entry_count(),
            watcher_batches: self.watcher_batches,
            active_terminals: self.active_terminals_count,
            open_editors: self.open_editors_count,
        }
    }
}
