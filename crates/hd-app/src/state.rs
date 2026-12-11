use crate::perf_log::PerfSpan;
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
pub struct DraggedTreePath(pub PathBuf);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitDiffTargetKind {
    Head,
    RevisionGraph,
    Branch,
    Tag,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitViewKind {
    Changes,
    LogGraph,
    Review,
    Conflicts,
    InteractiveRebase,
    Tools,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitQuickOp {
    Fetch,
    Pull,
    Push,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffTabSource {
    /// Working tree vs a specific revision (`git diff <rev> -- <path>`)
    WorkingVsRev,
    /// Changes introduced by commit `rev` (`git show <rev> -- <path>`)
    Commit,
    /// Staged index vs HEAD (`git diff --cached -- <path>`)
    Staged,
    /// Unstaged working tree vs index (`git diff -- <path>`, with untracked fallback)
    Unstaged,
    /// Stash entry contents (`git stash show -p --include-untracked <rev>`)
    Stash,
}

#[derive(Debug, Clone)]
pub enum WorkbenchEvent {
    OpenFile {
        path: PathBuf,
        line: Option<usize>,
    },
    OpenTerminalAt {
        cwd: Option<PathBuf>,
        title: String,
        env: WorkspaceEnv,
    },
    OpenDiffTab {
        repo_root: PathBuf,
        rel_path: Option<String>,
        is_dir: bool,
        rev: String,
        rev_label: String,
        source: DiffTabSource,
    },
    OpenGitHistoryTab {
        repo_root: PathBuf,
        rel_path: Option<String>,
        is_dir: bool,
        target: Option<GitDiffTargetKind>,
    },
    OpenGitBlameTab {
        repo_root: PathBuf,
        rel_path: String,
        initial_line: Option<usize>,
    },
    OpenLineHistoryTab {
        repo_root: PathBuf,
        rel_path: String,
        start_line: usize,
        end_line: usize,
    },
    OpenGitViewTab {
        view: GitViewKind,
    },
    RunGitQuickOp {
        op: GitQuickOp,
    },
    RunCommandInTerminal {
        command: String,
        new_tab: bool,
    },
    FsChanged(CoalescedFsBatch),
    WorkspaceChanged,
    HighlightWorkspace(uuid::Uuid),
    ActiveEditorChanged,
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
    pub watcher_generation: u64,
    pub deferred_git_invalidation: DeferredInvalidation,
    pub review_session: ReviewSession,
    pub startup_ms: u128,
    pub watcher_batches: u64,
    pub status_message: String,
    pub active_terminals_count: usize,
    pub open_editors_count: usize,
    pub active_editor_path: Option<PathBuf>,
    /// Last clicked directory (Workspace root, subdirectory, or parent directory of a clicked/active file)
    /// used by the `Open in Terminal` shortcut (`Ctrl+Alt+T`).
    pub selected_context_dir: Option<(PathBuf, WorkspaceEnv)>,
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
            let abs = hd_core::strip_win_extended_prefix(
                std::fs::canonicalize(&root).unwrap_or(root),
            );
            if let Some(existing) = registry.find_directory_workspace(&abs, &WorkspaceEnv::Local) {
                registry.active_workspace_id = Some(existing);
            } else {
                let ws = WorkspaceState::new_directory(abs, WorkspaceEnv::Local);
                registry.upsert(ws);
            }
        } else if registry.workspaces.is_empty() && !registry_path.exists() {
            let cwd = hd_core::strip_win_extended_prefix(
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            );
            let ws = WorkspaceState::new_directory(cwd, WorkspaceEnv::Local);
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
            watcher_generation: 0,
            deferred_git_invalidation: DeferredInvalidation::default(),
            review_session: ReviewSession::default(),
            startup_ms: boot_started.elapsed().as_millis(),
            watcher_batches: 0,
            status_message: "Ready".to_string(),
            active_terminals_count: 0,
            open_editors_count: 0,
            active_editor_path: None,
            selected_context_dir: None,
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

    /// Constructs a lightweight `GitRepo` handle WITHOUT spawning `git rev-parse` on the UI thread.
    /// Validation (`is_valid_repo`) must always happen inside `cx.background_executor()`.
    pub fn primary_git_repo(&self) -> Option<GitRepo> {
        let root = self.primary_root()?;
        Some(GitRepo::with_backend(
            root,
            self.config.git.git_binary.clone(),
            Arc::clone(&self.backend),
        ))
    }

    pub fn read_dir_cached_only(&self, dir: &Path) -> Option<Vec<DirEntryInfo>> {
        self.dir_cache.lock().get(&dir.to_path_buf()).cloned()
    }

    pub fn insert_dir_cache(&self, dir: PathBuf, entries: Vec<DirEntryInfo>) {
        let approx_bytes = entries.len() * 128 + 64;
        self.dir_cache.lock().insert(dir, entries, approx_bytes);
    }

    pub fn backend_for_env(&self, env: &WorkspaceEnv) -> anyhow::Result<Arc<dyn WorkspaceBackend>> {
        if env == self.backend.env() {
            Ok(Arc::clone(&self.backend))
        } else {
            Ok(Arc::from(create_backend(env)?))
        }
    }

    /// Saves `workspaces.json` on a background thread so UI clicks never stall on disk I/O / AV.
    pub fn save_registry_async(&self, cx: &mut Context<Self>) {
        let snapshot = self.registry.clone();
        let path = self.registry_path.clone();
        cx.background_executor()
            .spawn(async move {
                let _span = PerfSpan::bg("registry.save", path.display().to_string());
                if let Err(err) = snapshot.save_to(&path) {
                    tracing::warn!("failed to save workspace registry: {err}");
                }
            })
            .detach();
    }

    /// Drops any previous watcher off-thread and starts a new `CoalescedWatcher` asynchronously
    /// so `notify::RecommendedWatcher` setup/teardown NEVER blocks the UI thread.
    pub fn start_watcher_async(&mut self, cx: &mut Context<Self>) {
        self.watcher_generation = self.watcher_generation.wrapping_add(1);
        let epoch = self.watcher_generation;
        if let Some(old) = self.watcher.take() {
            cx.background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("watcher.drop", "previous watcher");
                    drop(old);
                })
                .detach();
        }
        let roots = self.active_roots();
        if roots.is_empty() || !matches!(self.backend.env(), WorkspaceEnv::Local) {
            return;
        }
        let debounce_ms = self.config.performance.watcher_debounce_ms;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("watcher.start", format!("{} root(s)", roots.len()));
                    CoalescedWatcher::start(&roots, debounce_ms)
                })
                .await;
            let _ = this.update(cx, |wb, _| {
                if wb.watcher_generation != epoch {
                    if let Ok(stale) = res {
                        std::thread::spawn(move || drop(stale));
                    }
                    return;
                }
                match res {
                    Ok(w) => wb.watcher = Some(w),
                    Err(err) => {
                        tracing::warn!("file watcher unavailable: {err}");
                    }
                }
            });
        })
        .detach();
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
        let _span = PerfSpan::ui_with("workbench.open_file", path.display().to_string());
        if let Some(ws) = self.registry.workspace_for_path(&path).cloned() {
            self.switch_workspace(ws.id, cx);
            if let Some(parent) = path.parent() {
                self.selected_context_dir = Some((parent.to_path_buf(), ws.env));
            }
        } else if let Some(parent) = path.parent() {
            let env = self
                .active_workspace()
                .map(|w| w.env.clone())
                .unwrap_or(WorkspaceEnv::Local);
            self.selected_context_dir = Some((parent.to_path_buf(), env));
        }
        if let Some(ws) = self.registry.active_mut() {
            ws.record_recent_file(path.clone());
        }
        self.save_registry_async(cx);
        cx.emit(WorkbenchEvent::OpenFile { path, line });
    }

    pub fn set_selected_context_dir(&mut self, dir: Option<(PathBuf, WorkspaceEnv)>) {
        self.selected_context_dir = dir;
    }

    /// Opens a terminal at the last clicked workspace / directory / file's parent directory,
    /// falling back to the focused workspace root & environment.
    pub fn open_terminal_at_selected(&mut self, cx: &mut Context<Self>) {
        if let Some((dir, env)) = self.selected_context_dir.clone() {
            let title = dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
                .unwrap_or_else(|| dir.display().to_string());
            self.open_terminal_for(Some(dir), title, env, cx);
            return;
        }
        if let Some(ws) = self.active_workspace().cloned() {
            let cwd = ws.primary_root().cloned();
            self.open_terminal_for(cwd, ws.name, ws.env, cx);
        } else {
            self.open_terminal_for(None, "Terminal".into(), WorkspaceEnv::Local, cx);
        }
    }

    pub fn switch_workspace(&mut self, id: uuid::Uuid, cx: &mut Context<Self>) {
        if self.registry.active_workspace_id == Some(id) {
            return;
        }
        let _span = PerfSpan::ui("workbench.switch_workspace");
        if let Some(ws) = self.registry.workspaces.iter().find(|w| w.id == id).cloned() {
            self.registry.active_workspace_id = Some(id);
            self.backend = match create_backend(&ws.env) {
                Ok(b) => Arc::from(b),
                Err(_) => Arc::new(LocalBackend::new()),
            };
            self.quick_open_cache.lock().invalidate();
            self.start_watcher_async(cx);
            self.save_registry_async(cx);
            self.status_message = format!("Switched to workspace '{}'", ws.name);
            cx.emit(WorkbenchEvent::WorkspaceChanged);
            cx.notify();
        }
    }

    /// Creates one Directory Workspace per folder chosen via native OS Explorer folder picker.
    /// If a selected folder already exists as a Workspace, silently highlights it without duplicating or warning.
    pub fn create_workspace_from_paths(
        &mut self,
        paths: Vec<PathBuf>,
        group_id: Option<uuid::Uuid>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let mut last_new_id = None;
        let mut last_duplicate_id = None;
        for p in paths {
            let raw = p.to_string_lossy().to_string();
            let (env, root) = if let Some(unc) = hd_core::parse_wsl_unc(&raw) {
                (
                    WorkspaceEnv::Wsl {
                        distro: unc.distro,
                        automount_root: "/mnt".into(),
                    },
                    PathBuf::from(unc.linux_path),
                )
            } else {
                let clean = hd_core::strip_win_extended_prefix(
                    std::fs::canonicalize(&p).unwrap_or(p),
                );
                (WorkspaceEnv::Local, clean)
            };

            if let Some(existing_id) = self.registry.find_directory_workspace(&root, &env) {
                if self.registry.expand_ancestors_of_workspace(existing_id) {
                    self.save_registry_async(cx);
                }
                last_duplicate_id = Some(existing_id);
                continue;
            }

            let mut ws = WorkspaceState::new_directory(root, env);
            ws.group_id = group_id;
            last_new_id = Some(self.registry.upsert(ws));
        }

        if let Some(id) = last_new_id {
            self.registry.active_workspace_id = None;
            self.switch_workspace(id, cx);
        } else if let Some(existing_id) = last_duplicate_id {
            self.switch_workspace(existing_id, cx);
            cx.emit(WorkbenchEvent::HighlightWorkspace(existing_id));
            cx.notify();
        }
    }

    pub fn create_terminal_workspace(
        &mut self,
        name: String,
        env: WorkspaceEnv,
        group_id: Option<uuid::Uuid>,
        cx: &mut Context<Self>,
    ) -> uuid::Uuid {
        let _span = PerfSpan::ui("workbench.create_terminal_workspace");
        let mut ws = WorkspaceState::new_terminal(name, env);
        ws.group_id = group_id;
        let id = self.registry.upsert(ws);
        self.save_registry_async(cx);
        cx.emit(WorkbenchEvent::WorkspaceChanged);
        cx.notify();
        id
    }

    pub fn set_active_editor_path(
        &mut self,
        path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.active_editor_path != path {
            if let Some(ref p) = path {
                if let Some(ws) = self.registry.workspace_for_path(p).cloned() {
                    self.switch_workspace(ws.id, cx);
                    if let Some(parent) = p.parent() {
                        self.selected_context_dir = Some((parent.to_path_buf(), ws.env));
                    }
                }
            }
            self.active_editor_path = path;
            cx.emit(WorkbenchEvent::ActiveEditorChanged);
            cx.notify();
        }
    }

    pub fn workspace_for_path(&self, path: &Path) -> Option<&WorkspaceState> {
        self.registry.workspace_for_path(path)
    }

    /// Resolves the primary Directory Workspace for workspace-scoped operations (Search, Quick Open):
    /// 1) the currently focused Workspace (if it has directories);
    /// 2) otherwise the Workspace owning the currently active Editor file;
    /// 3) otherwise the first Directory Workspace.
    pub fn focused_directory_workspace(&self) -> Option<&WorkspaceState> {
        if let Some(active) = self.active_workspace() {
            if active.has_directories() {
                return Some(active);
            }
        }
        if let Some(ref p) = self.active_editor_path {
            if let Some(ws) = self.registry.workspace_for_path(p) {
                if ws.has_directories() {
                    return Some(ws);
                }
            }
        }
        self.registry
            .workspaces
            .iter()
            .find(|w| w.has_directories())
    }

    pub fn remove_workspace(&mut self, id: uuid::Uuid, cx: &mut Context<Self>) {
        let _span = PerfSpan::ui("workbench.remove_workspace");
        let was_active = self.registry.active_workspace_id == Some(id);
        if self.registry.remove_workspace(id) {
            self.quick_open_cache.lock().invalidate();
            if was_active {
                if let Some(ws) = self.registry.active().cloned() {
                    if let Ok(b) = create_backend(&ws.env) {
                        self.backend = Arc::from(b);
                    }
                    self.start_watcher_async(cx);
                } else {
                    self.backend = Arc::new(LocalBackend::new());
                    self.start_watcher_async(cx);
                }
            }
            self.save_registry_async(cx);
            self.status_message = "Removed Workspace".into();
            cx.emit(WorkbenchEvent::WorkspaceChanged);
            cx.notify();
        }
    }

    pub fn open_terminal_for(
        &mut self,
        cwd: Option<PathBuf>,
        title: String,
        env: WorkspaceEnv,
        cx: &mut Context<Self>,
    ) {
        cx.emit(WorkbenchEvent::OpenTerminalAt { cwd, title, env });
    }

    pub fn open_git_view_tab(
        &mut self,
        workspace_id: uuid::Uuid,
        view: GitViewKind,
        cx: &mut Context<Self>,
    ) {
        self.switch_workspace(workspace_id, cx);
        cx.emit(WorkbenchEvent::OpenGitViewTab { view });
    }

    pub fn run_git_quick_op(
        &mut self,
        workspace_id: uuid::Uuid,
        op: GitQuickOp,
        cx: &mut Context<Self>,
    ) {
        self.switch_workspace(workspace_id, cx);
        cx.emit(WorkbenchEvent::RunGitQuickOp { op });
    }

    pub fn open_diff_tab(
        &mut self,
        repo_root: PathBuf,
        rel_path: Option<String>,
        is_dir: bool,
        rev: String,
        rev_label: String,
        source: DiffTabSource,
        cx: &mut Context<Self>,
    ) {
        cx.emit(WorkbenchEvent::OpenDiffTab {
            repo_root,
            rel_path,
            is_dir,
            rev,
            rev_label,
            source,
        });
    }

    pub fn open_git_blame_tab(
        &mut self,
        workspace_id: Option<uuid::Uuid>,
        repo_root: PathBuf,
        rel_path: String,
        initial_line: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if let Some(ws_id) = workspace_id {
            self.switch_workspace(ws_id, cx);
        }
        cx.emit(WorkbenchEvent::OpenGitBlameTab {
            repo_root,
            rel_path,
            initial_line,
        });
    }

    pub fn open_line_history_tab(
        &mut self,
        repo_root: PathBuf,
        rel_path: String,
        start_line: usize,
        end_line: usize,
        cx: &mut Context<Self>,
    ) {
        cx.emit(WorkbenchEvent::OpenLineHistoryTab {
            repo_root,
            rel_path,
            start_line,
            end_line,
        });
    }

    /// Opens a Git History tab inside Editor for either a File, SubFolder, or Directory Workspace.
    pub fn open_git_history_tab(
        &mut self,
        workspace_id: uuid::Uuid,
        repo_root: PathBuf,
        rel_path: Option<String>,
        is_dir: bool,
        cx: &mut Context<Self>,
    ) {
        self.switch_workspace(workspace_id, cx);
        cx.emit(WorkbenchEvent::OpenGitHistoryTab {
            repo_root,
            rel_path,
            is_dir,
            target: None,
        });
    }

    /// Opens a `Diff with...` tab inside Editor for either a File, SubFolder, or Directory Workspace:
    /// - `Head`: directly opens a Diff Tab comparing Working Tree against `HEAD`
    /// - `RevisionGraph` / `Branch` / `Tag`: opens a Git History / Revision Graph Compare Tab
    pub fn open_git_diff_with_tab(
        &mut self,
        workspace_id: uuid::Uuid,
        repo_root: PathBuf,
        rel_path: Option<String>,
        is_dir: bool,
        target: GitDiffTargetKind,
        cx: &mut Context<Self>,
    ) {
        self.switch_workspace(workspace_id, cx);
        if target == GitDiffTargetKind::Head {
            cx.emit(WorkbenchEvent::OpenDiffTab {
                repo_root,
                rel_path,
                is_dir,
                rev: "HEAD".into(),
                rev_label: "HEAD".into(),
                source: DiffTabSource::WorkingVsRev,
            });
        } else {
            cx.emit(WorkbenchEvent::OpenGitHistoryTab {
                repo_root,
                rel_path,
                is_dir,
                target: Some(target),
            });
        }
    }

    pub fn create_workspace_group(
        &mut self,
        name: String,
        parent_id: Option<uuid::Uuid>,
        cx: &mut Context<Self>,
    ) {
        match self.registry.create_group(name, parent_id) {
            Ok(_) => {
                self.save_registry_async(cx);
                self.status_message = "Created Workspace Group".into();
                cx.notify();
            }
            Err(err) => {
                self.status_message = format!("Group error: {err}");
                cx.notify();
            }
        }
    }

    pub fn delete_workspace_group(&mut self, group_id: uuid::Uuid, cx: &mut Context<Self>) {
        if self.registry.delete_group(group_id) {
            self.save_registry_async(cx);
            self.status_message = "Removed Workspace Group (member workspaces kept)".into();
            cx.notify();
        }
    }

    pub fn toggle_workspace_group(&mut self, group_id: uuid::Uuid, cx: &mut Context<Self>) {
        let _span = PerfSpan::ui("workbench.toggle_group");
        self.registry.toggle_group_collapsed(group_id);
        self.save_registry_async(cx);
        cx.notify();
    }

    pub fn assign_workspace_to_group(
        &mut self,
        workspace_id: uuid::Uuid,
        group_id: Option<uuid::Uuid>,
        cx: &mut Context<Self>,
    ) {
        if self
            .registry
            .assign_workspace_to_group(workspace_id, group_id)
            .is_ok()
        {
            self.save_registry_async(cx);
            cx.notify();
        }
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
