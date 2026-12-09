use crate::perf_log::PerfSpan;
use crate::state::{GitDiffTargetKind, WorkbenchEvent, WorkbenchModel};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::DiffViewMode;
use hd_git::{
    AlignedRowKind, BlameLine, BranchInfo, Changelist, CommitDetails, ConflictBlock,
    ConflictChoice, DiffLineKind, FileDiff, GitRepo, GraphLayoutState, GraphRow, LogFilter,
    RebasePlanItem, ReflogEntry, RepoStatus, ResetMode, ReviewFileSummary, ReviewSession,
    ShelfEntry, StashEntry, SubmoduleInfo, WorktreeInfo, align_hunk_side_by_side,
    build_rebase_todo, collapse_unchanged_rows, list_shelves, parse_conflict_blocks,
    resolve_conflict_content, save_shelf,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitSubTab {
    Changes,
    LogGraph,
    Compare,
    Review,
    Conflicts,
    InteractiveRebase,
    Tools,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComparePickerMode {
    RevisionGraph,
    Branches,
    Tags,
    FileHistory,
}

#[derive(Debug, Clone)]
struct CompareState {
    file_path: String,
    picker_mode: ComparePickerMode,
    file_only_graph: bool,
    graph_state: GraphLayoutState,
    graph_rows: Vec<GraphRow>,
    loading_graph: bool,
    selected_rev: Option<String>,
    selected_label: Option<String>,
    diff: Option<FileDiff>,
    loading_diff: bool,
}

#[derive(Debug, Clone)]
enum PendingDestructive {
    RevertFile(String),
    ResetHard(String),
    ForceDeleteBranch(String),
}

pub struct GitPanel {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    sub_tab: GitSubTab,
    diff_mode: DiffViewMode,
    status: RepoStatus,
    selected_file: Option<(String, bool)>, // (path, staged)
    active_diff: Option<FileDiff>,
    /// Selected line indices per hunk for line-level Stage / Unstage in Unified mode.
    selected_hunk_lines: HashMap<usize, HashSet<usize>>,
    /// Single-file history & blame overlay for the currently inspected file.
    file_blame: Option<(String, Vec<BlameLine>)>,
    file_history: Option<(String, Vec<GraphRow>)>,
    /// Changelists (IntelliJ IDEA style logical grouping of working changes).
    changelists: Vec<Changelist>,
    active_changelist: usize,
    new_cl_input: Entity<InputState>,
    commit_msg_input: Entity<InputState>,
    amend: bool,
    log_filter_input: Entity<InputState>,
    new_branch_input: Entity<InputState>,
    review_comment_input: Entity<InputState>,
    branches: Vec<BranchInfo>,
    tags: Vec<String>,
    graph_state: GraphLayoutState,
    graph_rows: Vec<GraphRow>,
    selected_commit: Option<CommitDetails>,
    selected_commit_file: Option<String>,
    commit_file_diff: Option<FileDiff>,
    loading_commit_file_diff: bool,
    compare: Option<CompareState>,
    review_files: Vec<ReviewFileSummary>,
    stashes: Vec<StashEntry>,
    shelves: Vec<ShelfEntry>,
    worktrees: Vec<WorktreeInfo>,
    submodules: Vec<SubmoduleInfo>,
    reflog_entries: Vec<ReflogEntry>,
    /// Interactive Rebase planner state
    rebase_plan: Vec<RebasePlanItem>,
    /// 3-pane Merge Conflict Resolver state
    conflict_file: Option<String>,
    conflict_raw: String,
    conflict_blocks: Vec<ConflictBlock>,
    conflict_choices: Vec<Option<ConflictChoice>>,
    pending_confirm: Option<PendingDestructive>,
    banner: Option<String>,
    generation: u64,
    loading_graph: bool,
    dirty_log: bool,
    dirty_review: bool,
    dirty_tools: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PanelEvent> for GitPanel {}

impl Focusable for GitPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for GitPanel {
    fn panel_name(&self) -> &'static str {
        "handsdown.git"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for GitPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Git & Review"
    }
}

impl GitPanel {
    pub fn new(
        workbench: Entity<WorkbenchModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let diff_mode = workbench.read(cx).config.git.default_diff_mode;
        let commit_msg_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Commit message..."));
        let log_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter commits by message..."));
        let new_branch_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("New branch name..."));
        let new_cl_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("New changelist name..."));
        let review_comment_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Review feedback for external Agent (on selected file)...")
        });

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&workbench, |this, _, ev, cx| match ev {
            WorkbenchEvent::WorkspaceChanged => {
                this.on_workspace_changed(cx);
            }
            WorkbenchEvent::GitRefreshRequested => {
                this.refresh_all(cx);
            }
            WorkbenchEvent::FsChanged(batch) => {
                if batch.git_state_changed || !batch.modified_paths.is_empty() {
                    this.refresh_status_only(cx);
                }
            }
            _ => {}
        }));

        subs.push(cx.subscribe_in(&log_filter_input, window, |this, _, ev, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.reload_log_from_start(cx);
            }
        }));

        Self {
            workbench,
            focus_handle,
            sub_tab: GitSubTab::Changes,
            diff_mode,
            status: RepoStatus::default(),
            selected_file: None,
            active_diff: None,
            selected_hunk_lines: HashMap::new(),
            file_blame: None,
            file_history: None,
            changelists: vec![Changelist {
                id: Uuid::new_v4(),
                name: "Default".into(),
                is_default: true,
                paths: Vec::new(),
            }],
            active_changelist: 0,
            new_cl_input,
            commit_msg_input,
            amend: false,
            log_filter_input,
            new_branch_input,
            review_comment_input,
            branches: Vec::new(),
            tags: Vec::new(),
            graph_state: GraphLayoutState::new(),
            graph_rows: Vec::new(),
            selected_commit: None,
            selected_commit_file: None,
            commit_file_diff: None,
            loading_commit_file_diff: false,
            compare: None,
            review_files: Vec::new(),
            stashes: Vec::new(),
            shelves: Vec::new(),
            worktrees: Vec::new(),
            submodules: Vec::new(),
            reflog_entries: Vec::new(),
            rebase_plan: Vec::new(),
            conflict_file: None,
            conflict_raw: String::new(),
            conflict_blocks: Vec::new(),
            conflict_choices: Vec::new(),
            pending_confirm: None,
            banner: None,
            generation: 0,
            loading_graph: false,
            dirty_log: true,
            dirty_review: true,
            dirty_tools: true,
            _subscriptions: subs,
        }
    }

    pub fn branch_badge(&self) -> String {
        let mut s = self.status.branch.clone().unwrap_or_else(|| {
            if self.status.detached {
                "HEAD (detached)".into()
            } else {
                "No Git".into()
            }
        });
        if self.status.ahead > 0 || self.status.behind > 0 {
            s.push_str(&format!(" ↑{} ↓{}", self.status.ahead, self.status.behind));
        }
        s
    }

    fn repo(&self, cx: &App) -> Option<GitRepo> {
        self.workbench.read(cx).primary_git_repo()
    }

    fn shelves_dir() -> PathBuf {
        hd_core::AppConfig::data_dir().join("shelves")
    }

    /// Called on WorkspaceChanged: resets stale repo views in O(1) without running heavy
    /// git log / stash / worktree / review commands until those tabs are actually viewed.
    fn on_workspace_changed(&mut self, cx: &mut Context<Self>) {
        let _span = PerfSpan::ui("git.on_workspace_changed");
        self.generation = self.generation.wrapping_add(1);
        self.status = RepoStatus::default();
        self.selected_file = None;
        self.active_diff = None;
        self.selected_hunk_lines.clear();
        self.file_blame = None;
        self.file_history = None;
        self.branches.clear();
        self.tags.clear();
        self.graph_state = GraphLayoutState::new();
        self.graph_rows.clear();
        self.selected_commit = None;
        self.selected_commit_file = None;
        self.commit_file_diff = None;
        self.loading_commit_file_diff = false;
        self.compare = None;
        self.review_files.clear();
        self.stashes.clear();
        self.worktrees.clear();
        self.submodules.clear();
        self.reflog_entries.clear();
        self.rebase_plan.clear();
        self.loading_graph = false;
        self.dirty_log = true;
        self.dirty_review = true;
        self.dirty_tools = true;
        // Only run lightweight async status (branch badge) immediately; other tabs load lazily
        self.refresh_status_only(cx);
        cx.notify();
    }

    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        let _span = PerfSpan::ui("git.refresh_all");
        self.dirty_log = true;
        self.dirty_review = true;
        self.dirty_tools = true;
        self.refresh_status_only(cx);
        match self.sub_tab {
            GitSubTab::LogGraph => self.reload_log_from_start(cx),
            GitSubTab::Review => self.refresh_review(cx),
            GitSubTab::Tools => self.refresh_tools(cx),
            _ => {}
        }
    }

    fn run_git_action<F>(&mut self, op: &'static str, work: F, cx: &mut Context<Self>)
    where
        F: FnOnce(GitRepo) -> anyhow::Result<String> + Send + 'static,
    {
        let Some(repo) = self.repo(cx) else { return };
        let epoch = self.generation;
        self.banner = Some(format!("Running {op}…"));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg(op, repo.root().display().to_string());
                    if !repo.is_valid_repo() {
                        anyhow::bail!("Not a Git repository");
                    }
                    work(repo)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                match res {
                    Ok(msg) => {
                        this.banner = Some(msg);
                        this.refresh_all(cx);
                    }
                    Err(err) => {
                        this.banner = Some(format!("{err}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn refresh_status_only(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else {
            self.status = RepoStatus::default();
            self.active_diff = None;
            self.branches.clear();
            self.tags.clear();
            cx.notify();
            return;
        };
        let epoch = self.generation;
        let selected = self.selected_file.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("git.status", repo.root().display().to_string());
                    if !repo.is_valid_repo() {
                        return Ok::<_, anyhow::Error>(None);
                    }
                    let st = repo.status()?;
                    let diff = if let Some((ref p, staged)) = selected {
                        repo.diff_working_tree(Some(p), staged)
                            .ok()
                            .and_then(|mut v| v.pop())
                    } else {
                        None
                    };
                    let branches = repo.list_branches().unwrap_or_default();
                    let tags = repo.list_tags().unwrap_or_default();
                    Ok(Some((st, diff, branches, tags)))
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                match res {
                    Ok(Some((st, diff, branches, tags))) => {
                        this.status = st;
                        this.active_diff = diff;
                        this.selected_hunk_lines.clear();
                        this.branches = branches;
                        this.tags = tags;
                    }
                    Ok(None) => {
                        this.status = RepoStatus::default();
                        this.active_diff = None;
                        this.branches.clear();
                        this.tags.clear();
                    }
                    Err(err) => {
                        this.banner = Some(format!("Git status error: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn reload_log_from_start(&mut self, cx: &mut Context<Self>) {
        self.graph_state = GraphLayoutState::new();
        self.graph_rows.clear();
        self.dirty_log = false;
        self.load_more_log(cx);
    }

    pub fn load_more_log(&mut self, cx: &mut Context<Self>) {
        if self.loading_graph {
            return;
        }
        let Some(repo) = self.repo(cx) else { return };
        let epoch = self.generation;
        let skip = self.graph_rows.len();
        let page_size = self.workbench.read(cx).config.git.log_page_size;
        let query = self.log_filter_input.read(cx).value().trim().to_string();
        let filter = LogFilter {
            message_query: if query.is_empty() { None } else { Some(query) },
            ..Default::default()
        };
        let mut gstate = self.graph_state.clone();
        self.loading_graph = true;
        self.dirty_log = false;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg(
                        "git.log_page",
                        format!("skip={skip} page={page_size}"),
                    );
                    if !repo.is_valid_repo() {
                        return Ok::<_, anyhow::Error>((Vec::new(), gstate));
                    }
                    let rows = repo.fetch_log_page(&filter, skip, page_size, &mut gstate)?;
                    Ok((rows, gstate))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                this.loading_graph = false;
                match res {
                    Ok((rows, next_state)) => {
                        this.graph_rows.extend(rows);
                        this.graph_state = next_state;
                    }
                    Err(err) => {
                        this.banner = Some(format!("Git log error: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_commit_details(&mut self, oid: String, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let epoch = self.generation;
        self.selected_commit_file = None;
        self.commit_file_diff = None;
        self.loading_commit_file_diff = false;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("git.commit_details", oid.clone());
                    repo.commit_details(&oid)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                match res {
                    Ok(details) => {
                        this.selected_commit = Some(details);
                    }
                    Err(err) => {
                        this.banner = Some(format!("Commit details error: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_commit_file_diff(&mut self, oid: String, file_path: String, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let epoch = self.generation;
        self.selected_commit_file = Some(file_path.clone());
        self.loading_commit_file_diff = true;
        self.commit_file_diff = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let oid_bg = oid.clone();
            let path_bg = file_path.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("git.commit_file_diff", format!("{oid_bg}:{path_bg}"));
                    repo.diff_commit_file(&oid_bg, &path_bg)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                this.loading_commit_file_diff = false;
                match res {
                    Ok(diff) => this.commit_file_diff = Some(diff),
                    Err(err) => this.banner = Some(format!("Commit diff error: {err}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the Compare / File History view for a file triggered from the Workspace file tree.
    pub fn open_file_history_compare(&mut self, rel_path: String, cx: &mut Context<Self>) {
        self.sub_tab = GitSubTab::Compare;
        self.compare = Some(CompareState {
            file_path: rel_path,
            picker_mode: ComparePickerMode::FileHistory,
            file_only_graph: true,
            graph_state: GraphLayoutState::new(),
            graph_rows: Vec::new(),
            loading_graph: false,
            selected_rev: None,
            selected_label: None,
            diff: None,
            loading_diff: false,
        });
        self.refresh_status_only(cx);
        self.reload_compare_graph(cx);
        cx.notify();
    }

    /// Opens the `Diff with...` picker (HEAD / Revision Graph / Branch / Tag) for a file.
    pub fn open_diff_with_picker(
        &mut self,
        rel_path: String,
        target: GitDiffTargetKind,
        cx: &mut Context<Self>,
    ) {
        self.sub_tab = GitSubTab::Compare;
        let picker_mode = match target {
            GitDiffTargetKind::Head | GitDiffTargetKind::RevisionGraph => {
                ComparePickerMode::RevisionGraph
            }
            GitDiffTargetKind::Branch => ComparePickerMode::Branches,
            GitDiffTargetKind::Tag => ComparePickerMode::Tags,
        };
        self.compare = Some(CompareState {
            file_path: rel_path.clone(),
            picker_mode,
            file_only_graph: false,
            graph_state: GraphLayoutState::new(),
            graph_rows: Vec::new(),
            loading_graph: false,
            selected_rev: None,
            selected_label: None,
            diff: None,
            loading_diff: false,
        });
        self.refresh_status_only(cx);
        if matches!(target, GitDiffTargetKind::Head) {
            self.run_compare_against_rev("HEAD".into(), "HEAD".into(), false, cx);
            self.reload_compare_graph(cx);
        } else if matches!(target, GitDiffTargetKind::RevisionGraph) {
            self.reload_compare_graph(cx);
        }
        cx.notify();
    }

    fn reload_compare_graph(&mut self, cx: &mut Context<Self>) {
        if let Some(cmp) = self.compare.as_mut() {
            cmp.graph_state = GraphLayoutState::new();
            cmp.graph_rows.clear();
            cmp.loading_graph = false;
        }
        self.load_more_compare_graph(cx);
    }

    fn load_more_compare_graph(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let Some(cmp) = self.compare.as_mut() else {
            return;
        };
        if cmp.loading_graph {
            return;
        }
        let epoch = self.generation;
        let skip = cmp.graph_rows.len();
        let page_size = self.workbench.read(cx).config.git.log_page_size;
        let path_filter = if cmp.picker_mode == ComparePickerMode::FileHistory || cmp.file_only_graph
        {
            Some(cmp.file_path.clone())
        } else {
            None
        };
        let mut gstate = cmp.graph_state.clone();
        cmp.loading_graph = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg(
                        "git.compare_graph_page",
                        format!("skip={skip} file={:?}", path_filter),
                    );
                    if !repo.is_valid_repo() {
                        return Ok::<_, anyhow::Error>((Vec::new(), gstate));
                    }
                    let filter = LogFilter {
                        path: path_filter,
                        ..Default::default()
                    };
                    let rows = repo.fetch_log_page(&filter, skip, page_size, &mut gstate)?;
                    Ok((rows, gstate))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                if let Some(cmp) = this.compare.as_mut() {
                    cmp.loading_graph = false;
                    match res {
                        Ok((rows, next_state)) => {
                            let auto_select = cmp.graph_rows.is_empty()
                                && cmp.picker_mode == ComparePickerMode::FileHistory
                                && !rows.is_empty();
                            let first_commit = if auto_select {
                                Some((
                                    rows[0].commit.oid.clone(),
                                    format!(
                                        "{} ({})",
                                        rows[0].commit.short_oid, rows[0].commit.subject
                                    ),
                                ))
                            } else {
                                None
                            };
                            cmp.graph_rows.extend(rows);
                            cmp.graph_state = next_state;
                            if let Some((oid, lbl)) = first_commit {
                                this.run_compare_against_rev(oid, lbl, true, cx);
                            }
                        }
                        Err(err) => {
                            this.banner = Some(format!("Compare graph error: {err}"));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Computes diff for the active Compare file:
    /// - `commit_own_diff == false`: compares Working Tree file vs `rev` (`git diff <rev> -- <path>`)
    /// - `commit_own_diff == true`: shows changes introduced by commit `rev` (`git show <rev> -- <path>`)
    fn run_compare_against_rev(
        &mut self,
        rev: String,
        label: String,
        commit_own_diff: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repo(cx) else { return };
        let Some(cmp) = self.compare.as_mut() else {
            return;
        };
        let file_path = cmp.file_path.clone();
        let epoch = self.generation;
        cmp.selected_rev = Some(rev.clone());
        cmp.selected_label = Some(label);
        cmp.loading_diff = true;
        cmp.diff = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("git.compare_diff", format!("{rev}:{file_path}"));
                    if commit_own_diff {
                        repo.diff_commit_file(&rev, &file_path)
                    } else {
                        repo.diff_working_file_against_rev(&rev, &file_path)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                if let Some(cmp) = this.compare.as_mut() {
                    cmp.loading_diff = false;
                    match res {
                        Ok(diff) => cmp.diff = Some(diff),
                        Err(err) => this.banner = Some(format!("Compare diff failed: {err}")),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_file_diff(&mut self, path: String, staged: bool, cx: &mut Context<Self>) {
        self.selected_file = Some((path.clone(), staged));
        self.selected_hunk_lines.clear();
        self.file_blame = None;
        self.file_history = None;
        let Some(repo) = self.repo(cx) else { return };
        let epoch = self.generation;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("git.diff_file", path.clone());
                    let mut diffs = repo.diff_working_tree(Some(&path), staged)?;
                    if let Some(d) = diffs.pop() {
                        Ok::<_, anyhow::Error>(d)
                    } else {
                        let full = repo.root().join(&path);
                        let text = repo
                            .backend()
                            .read_file(&full)
                            .ok()
                            .and_then(|b| String::from_utf8(b).ok())
                            .unwrap_or_default();
                        Ok(hd_git::compute_text_diff(&path, "", &text))
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                match res {
                    Ok(diff) => this.active_diff = Some(diff),
                    Err(err) => this.banner = Some(format!("Diff error: {err}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_blame_for_selected(&mut self, cx: &mut Context<Self>) {
        let Some((path, _)) = self.selected_file.clone() else {
            return;
        };
        let Some(repo) = self.repo(cx) else { return };
        let epoch = self.generation;
        cx.spawn(async move |this, cx| {
            let p_bg = path.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("git.blame", p_bg.clone());
                    repo.blame_file(&p_bg)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                match res {
                    Ok(lines) => {
                        this.file_blame = Some((path, lines));
                        this.file_history = None;
                    }
                    Err(err) => {
                        this.banner = Some(format!("Blame failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_history_for_selected(&mut self, cx: &mut Context<Self>) {
        let Some((path, _)) = self.selected_file.clone() else {
            return;
        };
        let Some(repo) = self.repo(cx) else { return };
        let epoch = self.generation;
        cx.spawn(async move |this, cx| {
            let p_bg = path.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("git.file_history", p_bg.clone());
                    let filter = LogFilter {
                        path: Some(p_bg),
                        ..Default::default()
                    };
                    let mut gs = GraphLayoutState::new();
                    repo.fetch_log_page(&filter, 0, 50, &mut gs)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                match res {
                    Ok(rows) => {
                        this.file_history = Some((path, rows));
                        this.file_blame = None;
                    }
                    Err(err) => {
                        this.banner = Some(format!("File history failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn perform_commit(&mut self, push_after: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let epoch = self.generation;
        let msg = self.commit_msg_input.read(cx).value().to_string();
        let amend = self.amend;
        self.banner = Some(if push_after {
            "Committing & pushing…".into()
        } else {
            "Committing…".into()
        });
        cx.notify();
        let commit_input = self.commit_msg_input.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("git.commit", if push_after { "push" } else { "local" });
                    repo.commit(&msg, amend, push_after)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != epoch {
                    return;
                }
                match res {
                    Ok(res) => {
                        this.banner = Some(format!(
                            "Committed {} {}",
                            res.oid.unwrap_or_default(),
                            if res.pushed { "and pushed" } else { "" }
                        ));
                        commit_input.update(cx, |inp, cx| {
                            inp.set_value("", window, cx);
                        });
                        this.amend = false;
                        this.refresh_all(cx);
                    }
                    Err(err) => {
                        this.banner = Some(format!("{err}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn execute_confirmed_destructive(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_confirm.take() else {
            return;
        };
        self.run_git_action(
            "git.destructive",
            move |repo| match pending {
                PendingDestructive::RevertFile(p) => repo
                    .revert_worktree_files(&[p.as_str()])
                    .map(|_| format!("Reverted {p}")),
                PendingDestructive::ResetHard(oid) => repo
                    .reset(&oid, ResetMode::Hard)
                    .map(|_| format!("Reset --hard to {oid}")),
                PendingDestructive::ForceDeleteBranch(br) => repo
                    .delete_branch(&br, true)
                    .map(|_| format!("Force-deleted branch {br}")),
            },
            cx,
        );
    }

    pub fn create_review_baseline(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let epoch = self.generation;
        self.banner = Some("Capturing Review Baseline…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("git.capture_baseline", repo.root().display().to_string());
                    ReviewSession::capture_baseline(&repo, "Agent Review Baseline")
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                match res {
                    Ok(baseline) => {
                        this.workbench.update(cx, |wb, _| {
                            wb.review_session.set_baseline(baseline);
                        });
                        this.banner = Some(
                            "Created Review Baseline (HEAD + working tree captured safely)".into(),
                        );
                        this.sub_tab = GitSubTab::Review;
                        this.refresh_review(cx);
                    }
                    Err(err) => {
                        this.banner = Some(format!("Baseline error: {err}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn refresh_review(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let epoch = self.generation;
        self.dirty_review = false;
        let mut session_copy = self.workbench.read(cx).review_session.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("git.review", repo.root().display().to_string());
                    if !repo.is_valid_repo() {
                        return Ok::<_, anyhow::Error>((Vec::new(), session_copy));
                    }
                    let files = session_copy.compute_review_files(&repo)?;
                    Ok((files, session_copy))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                match res {
                    Ok((files, updated_session)) => {
                        this.workbench.update(cx, |wb, _| {
                            wb.review_session = updated_session;
                        });
                        this.review_files = files;
                    }
                    Err(err) => this.banner = Some(format!("Review error: {err}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_tools(&mut self, cx: &mut Context<Self>) {
        let repo = self.repo(cx);
        let epoch = self.generation;
        self.dirty_tools = false;
        let shelves_dir = Self::shelves_dir();
        cx.spawn(async move |this, cx| {
            let data = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("git.tools", "stashes/worktrees/submodules/reflog/shelves");
                    let (stashes, worktrees, submodules, reflog) = if let Some(repo) = repo {
                        if repo.is_valid_repo() {
                            (
                                repo.list_stashes().unwrap_or_default(),
                                repo.list_worktrees().unwrap_or_default(),
                                repo.list_submodules().unwrap_or_default(),
                                repo.reflog(30).unwrap_or_default(),
                            )
                        } else {
                            (Vec::new(), Vec::new(), Vec::new(), Vec::new())
                        }
                    } else {
                        (Vec::new(), Vec::new(), Vec::new(), Vec::new())
                    };
                    let shelves = list_shelves(&shelves_dir).unwrap_or_default();
                    (stashes, worktrees, submodules, reflog, shelves)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                this.stashes = data.0;
                this.worktrees = data.1;
                this.submodules = data.2;
                this.reflog_entries = data.3;
                this.shelves = data.4;
                cx.notify();
            });
        })
        .detach();
    }

    fn load_rebase_plan(&mut self, count: usize, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let epoch = self.generation;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("git.rebase_plan", format!("count={count}"));
                    repo.load_rebase_candidates(count)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                match res {
                    Ok(items) => {
                        this.rebase_plan = items;
                        this.banner = Some(format!(
                            "Loaded {} commits for Interactive Rebase planning",
                            this.rebase_plan.len()
                        ));
                    }
                    Err(err) => {
                        this.banner = Some(format!("Load rebase commits failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_conflict_file(&mut self, rel_path: String, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let full = repo.root().join(&rel_path);
        match repo.backend().read_file(&full) {
            Ok(bytes) => {
                let raw = String::from_utf8_lossy(&bytes).into_owned();
                let blocks = parse_conflict_blocks(&raw);
                self.conflict_choices = vec![None; blocks.len()];
                self.conflict_blocks = blocks;
                self.conflict_raw = raw;
                self.conflict_file = Some(rel_path);
            }
            Err(err) => {
                self.banner = Some(format!("Failed to read conflicted file: {err}"));
            }
        }
        cx.notify();
    }

    fn save_resolved_conflict(&mut self, stage_after: bool, cx: &mut Context<Self>) {
        let Some(rel_path) = self.conflict_file.clone() else {
            return;
        };
        let Some(repo) = self.repo(cx) else { return };
        let resolved = resolve_conflict_content(&self.conflict_raw, &self.conflict_choices);
        let full = repo.root().join(&rel_path);
        if let Err(err) = repo.backend().write_file(&full, resolved.as_bytes()) {
            self.banner = Some(format!("Failed to save resolved file: {err}"));
            cx.notify();
            return;
        }
        if stage_after {
            let _ = repo.stage_files(&[rel_path.as_str()]);
        }
        self.banner = Some(format!(
            "Saved resolved conflict for {rel_path}{}",
            if stage_after { " & staged" } else { "" }
        ));
        self.open_conflict_file(rel_path, cx);
        self.refresh_status_only(cx);
    }

    fn shelve_current_changes(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let raw_patch = repo.run_checked(&["diff"]).unwrap_or_default();
        if raw_patch.trim().is_empty() {
            self.banner = Some("No unstaged tracked changes to shelve".into());
            cx.notify();
            return;
        }
        let files: Vec<String> = self
            .status
            .unstaged_files()
            .into_iter()
            .map(|f| f.path.clone())
            .collect();
        let entry = ShelfEntry {
            id: Uuid::new_v4(),
            name: format!("Shelf ({} files)", files.len()),
            created_at: chrono::Utc::now(),
            files,
            unified_patch: raw_patch,
        };
        if let Err(err) = save_shelf(&Self::shelves_dir(), &entry) {
            self.banner = Some(format!("Shelf save failed: {err}"));
        } else {
            self.banner = Some(format!(
                "Saved shelf '{}' (separate from Git Stash)",
                entry.name
            ));
            self.refresh_tools(cx);
        }
    }

    fn render_diff_viewer(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let mono_font = self
            .workbench
            .read(cx)
            .config
            .appearance
            .mono_font_family
            .clone();

        // If Blame or File History is open for the selected file, render it cleanly right here
        if let Some((ref path, ref blame_lines)) = self.file_blame {
            return v_flex()
                .flex_1()
                .size_full()
                .child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .justify_between()
                        .bg(theme.secondary)
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Git Blame: {path} ({} lines)", blame_lines.len())),
                        )
                        .child(
                            Button::new("blame-close")
                                .xsmall()
                                .ghost()
                                .label("Back to Diff")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.file_blame = None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .id("git-blame-scroll")
                        .flex_1()
                        .overflow_y_scroll()
                        .p_2()
                        .font_family(mono_font)
                        .text_xs()
                        .children(blame_lines.iter().take(400).map(|bl| {
                            h_flex()
                                .gap_2()
                                .py(px(1.0))
                                .child(
                                    div()
                                        .w(px(38.0))
                                        .text_color(theme.muted_foreground)
                                        .child(format!("{:>4}", bl.line_number)),
                                )
                                .child(div().w(px(64.0)).text_color(theme.info).child(bl.oid.clone()))
                                .child(
                                    div()
                                        .w(px(120.0))
                                        .truncate()
                                        .text_color(theme.muted_foreground)
                                        .child(bl.author.clone()),
                                )
                                .child(div().flex_1().truncate().child(bl.summary.clone()))
                        })),
                )
                .into_any_element();
        }

        if let Some((ref path, ref hist_rows)) = self.file_history {
            return v_flex()
                .flex_1()
                .size_full()
                .child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .justify_between()
                        .bg(theme.secondary)
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("File History: {path} ({} commits)", hist_rows.len())),
                        )
                        .child(
                            Button::new("fhist-close")
                                .xsmall()
                                .ghost()
                                .label("Back to Diff")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.file_history = None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .id("git-fhist-scroll")
                        .flex_1()
                        .overflow_y_scroll()
                        .p_2()
                        .text_xs()
                        .children(hist_rows.iter().map(|r| {
                            h_flex()
                                .gap_2()
                                .py(px(3.0))
                                .border_b_1()
                                .border_color(theme.border.opacity(0.4))
                                .child(
                                    div()
                                        .w(px(64.0))
                                        .text_color(theme.info)
                                        .child(r.commit.short_oid.clone()),
                                )
                                .child(div().flex_1().truncate().child(r.commit.subject.clone()))
                                .child(
                                    div()
                                        .text_color(theme.muted_foreground)
                                        .child(r.commit.author_name.clone()),
                                )
                        })),
                )
                .into_any_element();
        }

        let Some(diff) = self.active_diff.as_ref() else {
            return div()
                .flex_1()
                .p_4()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Select a changed file to inspect Diff (Side-by-Side / Unified with line-level staging), Blame, or File History.")
                .into_any_element();
        };

        if diff.is_binary {
            return div()
                .flex_1()
                .p_4()
                .text_xs()
                .text_color(theme.warning)
                .child(format!("Binary file modified: {}", diff.new_path))
                .into_any_element();
        }

        let staged = self.selected_file.as_ref().map(|(_, s)| *s).unwrap_or(false);
        let old_path = diff.old_path.clone();
        let new_path = diff.new_path.clone();

        v_flex()
            .flex_1()
            .size_full()
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .justify_between()
                    .items_center()
                    .bg(theme.secondary)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!(
                                "{} ({})",
                                diff.new_path,
                                if staged { "Staged" } else { "Working Tree" }
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("diff-blame")
                                    .xsmall()
                                    .ghost()
                                    .label("Blame")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.load_blame_for_selected(cx);
                                    })),
                            )
                            .child(
                                Button::new("diff-fhist")
                                    .xsmall()
                                    .ghost()
                                    .label("History")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.load_history_for_selected(cx);
                                    })),
                            )
                            .child(
                                Button::new("diff-mode-sbs")
                                    .xsmall()
                                    .label(if self.diff_mode == DiffViewMode::SideBySide {
                                        "[Side-by-Side]"
                                    } else {
                                        "Side-by-Side"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.diff_mode = DiffViewMode::SideBySide;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("diff-mode-uni")
                                    .xsmall()
                                    .label(if self.diff_mode == DiffViewMode::Unified {
                                        "[Unified / Lines]"
                                    } else {
                                        "Unified / Lines"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.diff_mode = DiffViewMode::Unified;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .id("git-diff-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .font_family(mono_font)
                    .text_xs()
                    .children(diff.hunks.iter().enumerate().map(|(hi, hunk)| {
                        let patch_for_action = hunk.to_patch(&old_path, &new_path, None, staged);
                        let patch_for_revert = hunk.to_patch(&old_path, &new_path, None, false);
                        let sel_set = self.selected_hunk_lines.get(&hi);
                        let sel_count = sel_set.map(|s| s.len()).unwrap_or(0);
                        let selected_vec: Vec<usize> = sel_set
                            .map(|s| {
                                let mut v: Vec<_> = s.iter().copied().collect();
                                v.sort_unstable();
                                v
                            })
                            .unwrap_or_default();
                        let line_patch = if !selected_vec.is_empty() {
                            Some(hunk.to_patch(&old_path, &new_path, Some(&selected_vec), staged))
                        } else {
                            None
                        };

                        v_flex()
                            .mb_2()
                            .child(
                                h_flex()
                                    .px_2()
                                    .py(px(2.0))
                                    .justify_between()
                                    .items_center()
                                    .bg(theme.muted)
                                    .child(
                                        div()
                                            .text_color(theme.info)
                                            .child(hunk.header.clone()),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .when_some(line_patch, |h, lp| {
                                                h.child(
                                                    Button::new(("line-stage", hi))
                                                        .xsmall()
                                                        .primary()
                                                        .label(if staged {
                                                            format!("Unstage {sel_count} Line(s)")
                                                        } else {
                                                            format!("Stage {sel_count} Line(s)")
                                                        })
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                if let Some(repo) = this.repo(cx) {
                                                                    let res = if staged {
                                                                        repo.unstage_patch(&lp)
                                                                    } else {
                                                                        repo.stage_patch(&lp)
                                                                    };
                                                                    if let Err(err) = res {
                                                                        this.banner =
                                                                            Some(format!("{err}"));
                                                                    }
                                                                    this.refresh_status_only(cx);
                                                                }
                                                            },
                                                        )),
                                                )
                                            })
                                            .child(
                                                Button::new(("hunk-stage", hi))
                                                    .xsmall()
                                                    .outline()
                                                    .label(if staged {
                                                        "Unstage Hunk"
                                                    } else {
                                                        "Stage Hunk"
                                                    })
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(repo) = this.repo(cx) {
                                                            let res = if staged {
                                                                repo.unstage_patch(&patch_for_action)
                                                            } else {
                                                                repo.stage_patch(&patch_for_action)
                                                            };
                                                            if let Err(err) = res {
                                                                this.banner = Some(format!("{err}"));
                                                            }
                                                            this.refresh_status_only(cx);
                                                        }
                                                    })),
                                            )
                                            .when(!staged, |h| {
                                                h.child(
                                                    Button::new(("hunk-revert", hi))
                                                        .xsmall()
                                                        .danger()
                                                        .label("Revert Hunk")
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                if let Some(repo) = this.repo(cx) {
                                                                    if let Err(err) = repo
                                                                        .revert_worktree_patch(
                                                                            &patch_for_revert,
                                                                        )
                                                                    {
                                                                        this.banner =
                                                                            Some(format!("{err}"));
                                                                    }
                                                                    this.refresh_status_only(cx);
                                                                }
                                                            },
                                                        )),
                                                )
                                            }),
                                    ),
                            )
                            .child(match self.diff_mode {
                                DiffViewMode::Unified => v_flex()
                                    .children(hunk.lines.iter().enumerate().map(|(li, line)| {
                                        let selectable = line.kind != DiffLineKind::Context;
                                        let checked = self
                                            .selected_hunk_lines
                                            .get(&hi)
                                            .is_some_and(|s| s.contains(&li));
                                        let (prefix, bg) = match line.kind {
                                            DiffLineKind::Added => {
                                                ("+", theme.success.opacity(0.16))
                                            }
                                            DiffLineKind::Removed => {
                                                ("-", theme.danger.opacity(0.16))
                                            }
                                            DiffLineKind::Context => {
                                                (" ", gpui_kit::transparent_black())
                                            }
                                        };
                                        h_flex()
                                            .id(("uni-ln", hi * 10000 + li))
                                            .px_2()
                                            .bg(if checked {
                                                theme.primary.opacity(0.22)
                                            } else {
                                                bg
                                            })
                                            .gap_2()
                                            .when(selectable, |r| {
                                                r.cursor_pointer().on_click(cx.listener(
                                                    move |this, _, _, cx| {
                                                        let set = this
                                                            .selected_hunk_lines
                                                            .entry(hi)
                                                            .or_default();
                                                        if !set.remove(&li) {
                                                            set.insert(li);
                                                        }
                                                        cx.notify();
                                                    },
                                                ))
                                            })
                                            .child(
                                                div().w(px(22.0)).text_color(theme.info).child(
                                                    if !selectable {
                                                        "   "
                                                    } else if checked {
                                                        "[x]"
                                                    } else {
                                                        "[ ]"
                                                    },
                                                ),
                                            )
                                            .child(
                                                div()
                                                    .w(px(34.0))
                                                    .text_color(theme.muted_foreground)
                                                    .child(
                                                        line.old_line
                                                            .map(|n| n.to_string())
                                                            .unwrap_or_default(),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .w(px(34.0))
                                                    .text_color(theme.muted_foreground)
                                                    .child(
                                                        line.new_line
                                                            .map(|n| n.to_string())
                                                            .unwrap_or_default(),
                                                    ),
                                            )
                                            .child(div().child(format!("{prefix}{}", line.content)))
                                    }))
                                    .into_any_element(),
                                DiffViewMode::SideBySide => {
                                    let aligned = collapse_unchanged_rows(
                                        align_hunk_side_by_side(hunk),
                                        3,
                                    );
                                    v_flex()
                                        .children(aligned.into_iter().map(|row| {
                                            if let AlignedRowKind::Collapsed { hidden_lines } =
                                                row.kind
                                            {
                                                return div()
                                                    .px_2()
                                                    .py(px(2.0))
                                                    .bg(theme.secondary)
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!(
                                                        "... {hidden_lines} unchanged lines collapsed ..."
                                                    ))
                                                    .into_any_element();
                                            }
                                            let left_bg = match row.kind {
                                                AlignedRowKind::Removed
                                                | AlignedRowKind::Modified => {
                                                    theme.danger.opacity(0.14)
                                                }
                                                _ => gpui_kit::transparent_black(),
                                            };
                                            let right_bg = match row.kind {
                                                AlignedRowKind::Added
                                                | AlignedRowKind::Modified => {
                                                    theme.success.opacity(0.14)
                                                }
                                                _ => gpui_kit::transparent_black(),
                                            };

                                            h_flex()
                                                .w_full()
                                                .child(
                                                    h_flex()
                                                        .flex_1()
                                                        .overflow_hidden()
                                                        .px_1()
                                                        .gap_1()
                                                        .bg(left_bg)
                                                        .border_r_1()
                                                        .border_color(theme.border)
                                                        .child(
                                                            div()
                                                                .w(px(34.0))
                                                                .text_color(theme.muted_foreground)
                                                                .child(
                                                                    row.left_line_no
                                                                        .map(|n| n.to_string())
                                                                        .unwrap_or_default(),
                                                                ),
                                                        )
                                                        .children(row.left_spans.into_iter().map(
                                                            |sp| {
                                                                div()
                                                                    .when(sp.emphasized, |d| {
                                                                        d.bg(theme
                                                                            .danger
                                                                            .opacity(0.32))
                                                                    })
                                                                    .child(sp.text)
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    h_flex()
                                                        .flex_1()
                                                        .overflow_hidden()
                                                        .px_1()
                                                        .gap_1()
                                                        .bg(right_bg)
                                                        .child(
                                                            div()
                                                                .w(px(34.0))
                                                                .text_color(theme.muted_foreground)
                                                                .child(
                                                                    row.right_line_no
                                                                        .map(|n| n.to_string())
                                                                        .unwrap_or_default(),
                                                                ),
                                                        )
                                                        .children(row.right_spans.into_iter().map(
                                                            |sp| {
                                                                div()
                                                                    .when(sp.emphasized, |d| {
                                                                        d.bg(theme
                                                                            .success
                                                                            .opacity(0.32))
                                                                    })
                                                                    .child(sp.text)
                                                            },
                                                        )),
                                                )
                                                .into_any_element()
                                        }))
                                        .into_any_element()
                                }
                            })
                    })),
            )
            .into_any_element()
    }

    fn render_changes_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let staged: Vec<_> = self.status.staged_files().into_iter().cloned().collect();
        let unstaged: Vec<_> = self.status.unstaged_files().into_iter().cloned().collect();
        let confirm_destructive = self.workbench.read(cx).config.git.confirm_destructive;

        // Filter unstaged files by active non-default changelist if one is selected
        let active_cl = self.changelists.get(self.active_changelist).cloned();
        let filtered_unstaged: Vec<_> = match active_cl.as_ref() {
            Some(cl) if !cl.is_default => unstaged
                .into_iter()
                .filter(|f| cl.paths.contains(&f.path))
                .collect(),
            _ => unstaged,
        };

        h_flex()
            .flex_1()
            .size_full()
            .child(
                v_flex()
                    .w(px(330.0))
                    .h_full()
                    .border_r_1()
                    .border_color(theme.border)
                    .child(
                        // Changelist bar
                        v_flex()
                            .p_2()
                            .gap_1()
                            .border_b_1()
                            .border_color(theme.border)
                            .bg(theme.sidebar)
                            .child(
                                h_flex()
                                    .gap_1()
                                    .flex_wrap()
                                    .children(self.changelists.iter().enumerate().map(|(ci, cl)| {
                                        let active = ci == self.active_changelist;
                                        Button::new(("cl-btn", ci))
                                            .xsmall()
                                            .label(if active {
                                                format!("[{}]", cl.name)
                                            } else {
                                                cl.name.clone()
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.active_changelist = ci;
                                                cx.notify();
                                            }))
                                    })),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(div().flex_1().child(Input::new(&self.new_cl_input).small()))
                                    .child(
                                        Button::new("cl-add")
                                            .xsmall()
                                            .outline()
                                            .label("+List")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                let name = this
                                                    .new_cl_input
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .to_string();
                                                if !name.is_empty() {
                                                    this.changelists.push(Changelist {
                                                        id: Uuid::new_v4(),
                                                        name,
                                                        is_default: false,
                                                        paths: Vec::new(),
                                                    });
                                                    this.active_changelist =
                                                        this.changelists.len() - 1;
                                                    this.new_cl_input.update(cx, |i, cx| {
                                                        i.set_value("", window, cx);
                                                    });
                                                    cx.notify();
                                                }
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("git-changes-list")
                            .flex_1()
                            .overflow_y_scroll()
                            .p_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .mb_1()
                                    .child(format!("Staged Changes ({})", staged.len())),
                            )
                            .children(staged.into_iter().enumerate().map(|(ix, f)| {
                                let p_sel = f.path.clone();
                                let p_un = f.path.clone();
                                h_flex()
                                    .id(("st-file", ix))
                                    .px_1()
                                    .py(px(2.0))
                                    .justify_between()
                                    .items_center()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.list_active))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.select_file_diff(p_sel.clone(), true, cx);
                                    }))
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.success)
                                                    .child(f.index_status.badge()),
                                            )
                                            .child(div().text_xs().truncate().child(f.path)),
                                    )
                                    .child(
                                        Button::new(("unstage-f", ix))
                                            .xsmall()
                                            .ghost()
                                            .label("-")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(repo) = this.repo(cx) {
                                                    let _ = repo.unstage_files(&[p_un.as_str()]);
                                                    this.refresh_status_only(cx);
                                                }
                                            })),
                                    )
                            }))
                            .child(
                                h_flex()
                                    .mt_3()
                                    .mb_1()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(format!(
                                                "Unstaged / Untracked ({})",
                                                filtered_unstaged.len()
                                            )),
                                    )
                                    .child(
                                        Button::new("git-shelve")
                                            .xsmall()
                                            .ghost()
                                            .label("Shelve")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.shelve_current_changes(cx);
                                            })),
                                    ),
                            )
                            .children(filtered_unstaged.into_iter().enumerate().map(|(ix, f)| {
                                let p_sel = f.path.clone();
                                let p_st = f.path.clone();
                                let p_rev = f.path.clone();
                                let p_cl = f.path.clone();
                                let is_untracked = f.is_untracked();
                                let has_custom_cl = self.changelists.len() > 1;
                                h_flex()
                                    .id(("un-file", ix))
                                    .px_1()
                                    .py(px(2.0))
                                    .justify_between()
                                    .items_center()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.list_active))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.select_file_diff(p_sel.clone(), false, cx);
                                    }))
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.warning)
                                                    .child(f.worktree_status.badge()),
                                            )
                                            .child(div().text_xs().truncate().child(f.path)),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .when(has_custom_cl, |h| {
                                                h.child(
                                                    Button::new(("mv-cl", ix))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("CL")
                                                        .tooltip("Assign file to last custom changelist")
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                if let Some(cl) =
                                                                    this.changelists.last_mut()
                                                                {
                                                                    if !cl.paths.contains(&p_cl) {
                                                                        cl.paths.push(p_cl.clone());
                                                                    }
                                                                    this.banner = Some(format!(
                                                                        "Assigned {} to changelist '{}'",
                                                                        p_cl, cl.name
                                                                    ));
                                                                }
                                                                cx.notify();
                                                            },
                                                        )),
                                                )
                                            })
                                            .child(
                                                Button::new(("stage-f", ix))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("+")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(repo) = this.repo(cx) {
                                                            let _ =
                                                                repo.stage_files(&[p_st.as_str()]);
                                                            this.refresh_status_only(cx);
                                                        }
                                                    })),
                                            )
                                            .when(!is_untracked, |h| {
                                                h.child(
                                                    Button::new(("rev-f", ix))
                                                        .xsmall()
                                                        .ghost()
                                                        .label("↺")
                                                        .tooltip("Revert tracked file changes")
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                if confirm_destructive {
                                                                    this.pending_confirm = Some(
                                                                        PendingDestructive::RevertFile(
                                                                            p_rev.clone(),
                                                                        ),
                                                                    );
                                                                    cx.notify();
                                                                } else if let Some(repo) =
                                                                    this.repo(cx)
                                                                {
                                                                    let _ = repo
                                                                        .revert_worktree_files(&[
                                                                            p_rev.as_str(),
                                                                        ]);
                                                                    this.refresh_status_only(cx);
                                                                }
                                                            },
                                                        )),
                                                )
                                            }),
                                    )
                            })),
                    )
                    .child(
                        v_flex()
                            .p_2()
                            .gap_1()
                            .border_t_1()
                            .border_color(theme.border)
                            .bg(theme.sidebar)
                            .child(Input::new(&self.commit_msg_input).small())
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(
                                        Button::new("git-amend")
                                            .xsmall()
                                            .label(if self.amend { "[Amend]" } else { "Amend" })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.amend = !this.amend;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("git-commit")
                                            .xsmall()
                                            .primary()
                                            .label("Commit")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.perform_commit(false, window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("git-commit-push")
                                            .xsmall()
                                            .outline()
                                            .label("Commit & Push")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.perform_commit(true, window, cx);
                                            })),
                                    ),
                            ),
                    ),
            )
            .child(self.render_diff_viewer(cx))
            .into_any_element()
    }

    fn render_log_graph_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let lane_colors: [Hsla; 8] = [
            rgb(0x61afef).into(),
            rgb(0x98c379).into(),
            rgb(0xc678dd).into(),
            rgb(0xe5c07b).into(),
            rgb(0x56b6c2).into(),
            rgb(0xe06c75).into(),
            rgb(0xd19a66).into(),
            rgb(0x7aa2f7).into(),
        ];

        let top_pane = h_flex()
            .flex_1()
            .size_full()
            .child(
                v_flex()
                    .w(px(210.0))
                    .h_full()
                    .p_2()
                    .gap_1()
                    .border_r_1()
                    .border_color(theme.border)
                    .bg(theme.sidebar)
                    .child(
                        h_flex()
                            .gap_1()
                            .child(div().flex_1().child(Input::new(&self.new_branch_input).small()))
                            .child(
                                Button::new("git-new-br")
                                    .xsmall()
                                    .primary()
                                    .label("+Br")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let name = this
                                            .new_branch_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        if !name.is_empty() {
                                            if let Some(repo) = this.repo(cx) {
                                                match repo.create_branch(&name, None, true) {
                                                    Ok(_) => {
                                                        this.banner = Some(format!(
                                                            "Switched to new branch '{name}'"
                                                        ));
                                                        this.new_branch_input.update(cx, |i, cx| {
                                                            i.set_value("", window, cx);
                                                        });
                                                        this.refresh_all(cx);
                                                    }
                                                    Err(e) => {
                                                        this.banner = Some(format!("{e}"));
                                                        cx.notify();
                                                    }
                                                }
                                            }
                                        }
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("git-branches-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .mb_1()
                                    .child(format!("Branches ({})", self.branches.len())),
                            )
                            .children(self.branches.iter().enumerate().map(|(bi, br)| {
                                let name = br.name.clone();
                                let name_del = br.name.clone();
                                let is_cur = br.is_current;
                                let is_remote = br.is_remote;
                                let label = if is_cur {
                                    format!("* {}", br.name)
                                } else {
                                    br.name.clone()
                                };
                                h_flex()
                                    .id(("br-row", bi))
                                    .px_1()
                                    .py(px(2.0))
                                    .justify_between()
                                    .items_center()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.list_active))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(repo) = this.repo(cx) {
                                            match repo.checkout(&name) {
                                                Ok(_) => {
                                                    this.banner = Some(format!("Checked out {name}"));
                                                    this.refresh_all(cx);
                                                }
                                                Err(e) => {
                                                    this.banner = Some(format!("{e}"));
                                                    cx.notify();
                                                }
                                            }
                                        }
                                    }))
                                    .child(
                                        div()
                                            .text_xs()
                                            .truncate()
                                            .font_weight(if is_cur {
                                                FontWeight::BOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .child(label),
                                    )
                                    .when(!is_cur && !is_remote, |h| {
                                        h.child(
                                            Button::new(("br-del", bi))
                                                .xsmall()
                                                .ghost()
                                                .label("×")
                                                .tooltip("Delete branch")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(repo) = this.repo(cx) {
                                                        match repo.delete_branch(&name_del, false) {
                                                            Ok(_) => {
                                                                this.banner = Some(format!(
                                                                    "Deleted branch {name_del}"
                                                                ));
                                                                this.refresh_all(cx);
                                                            }
                                                            Err(_) => {
                                                                // Ask explicit confirmation before -D
                                                                this.pending_confirm = Some(
                                                                    PendingDestructive::ForceDeleteBranch(
                                                                        name_del.clone(),
                                                                    ),
                                                                );
                                                                cx.notify();
                                                            }
                                                        }
                                                    }
                                                })),
                                        )
                                    })
                            }))
                            .when(!self.tags.is_empty(), |d| {
                                d.child(
                                    div()
                                        .mt_2()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(format!("Tags ({})", self.tags.len())),
                                )
                                .children(self.tags.iter().take(20).map(|t| {
                                    div()
                                        .px_1()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(t.clone())
                                }))
                            }),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .h_full()
                    .border_r_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .p_1()
                            .gap_1()
                            .border_b_1()
                            .border_color(theme.border)
                            .child(div().flex_1().child(Input::new(&self.log_filter_input).small()))
                            .child(
                                Button::new("log-filter-go")
                                    .xsmall()
                                    .outline()
                                    .label("Filter")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.reload_log_from_start(cx);
                                    })),
                            )
                            .child(
                                Button::new("log-load-more")
                                    .xsmall()
                                    .outline()
                                    .label(if self.loading_graph {
                                        "Loading…"
                                    } else {
                                        "Load More"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.load_more_log(cx);
                                    })),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{} commits", self.graph_rows.len())),
                            ),
                    )
                    .child(
                        uniform_list(
                            "git-graph-list",
                            self.graph_rows.len(),
                            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                                let theme = cx.theme();
                                let list_active = theme.list_active;
                                let muted_fg = theme.muted_foreground;
                                let primary = theme.primary;
                                let primary_bg = theme.primary.opacity(0.2);
                                let selected_oid = this
                                    .selected_commit
                                    .as_ref()
                                    .map(|d| d.commit.oid.clone());

                                range
                                    .map(|ri| {
                                        let row = &this.graph_rows[ri];
                                        let oid = row.commit.oid.clone();
                                        let is_selected = selected_oid.as_deref() == Some(oid.as_str());
                                        let lane = row.lane;
                                        let color = lane_colors[row.color_idx % lane_colors.len()];
                                        let edges = row.edges.clone();
                                        let lane_width =
                                            ((row.lane_count.max(1) + 1) * 14).min(140) as f32;

                                        h_flex()
                                            .id(("graph-row", ri))
                                            .w_full()
                                            .h(px(24.0))
                                            .px_2()
                                            .gap_2()
                                            .items_center()
                                            .cursor_pointer()
                                            .bg(if is_selected {
                                                list_active
                                            } else {
                                                transparent_black()
                                            })
                                            .hover(move |s| s.bg(list_active))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.load_commit_details(oid.clone(), cx);
                                            }))
                                            .child(
                                                canvas(
                                                    |_, _, _| (),
                                                    move |bounds, _, window, _| {
                                                        let mid_y = bounds.origin.y
                                                            + bounds.size.height * 0.5;
                                                        for edge in &edges {
                                                            let ec = lane_colors[edge.color_idx
                                                                % lane_colors.len()];
                                                            let x1 = bounds.origin.x
                                                                + px((edge.from_lane * 14 + 7)
                                                                    as f32);
                                                            if edge.from_lane == edge.to_lane {
                                                                // Fast GPU quad for straight vertical lanes (no path tessellation)
                                                                window.paint_quad(fill(
                                                                    Bounds::new(
                                                                        point(
                                                                            x1 - px(0.9),
                                                                            bounds.origin.y,
                                                                        ),
                                                                        size(
                                                                            px(1.8),
                                                                            bounds.size.height,
                                                                        ),
                                                                    ),
                                                                    ec,
                                                                ));
                                                            } else {
                                                                let x2 = bounds.origin.x
                                                                    + px((edge.to_lane * 14 + 7)
                                                                        as f32);
                                                                let mut builder =
                                                                    PathBuilder::stroke(px(1.6));
                                                                builder.move_to(point(
                                                                    x1,
                                                                    bounds.origin.y,
                                                                ));
                                                                builder.line_to(point(
                                                                    x2,
                                                                    bounds.origin.y
                                                                        + bounds.size.height,
                                                                ));
                                                                if let Ok(path) = builder.build() {
                                                                    window.paint_path(path, ec);
                                                                }
                                                            }
                                                        }
                                                        let cx_pt = bounds.origin.x
                                                            + px((lane * 14 + 7) as f32);
                                                        window.paint_quad(
                                                            fill(
                                                                Bounds::new(
                                                                    point(
                                                                        cx_pt - px(3.5),
                                                                        mid_y - px(3.5),
                                                                    ),
                                                                    size(px(7.0), px(7.0)),
                                                                ),
                                                                color,
                                                            )
                                                            .corner_radii(px(3.5)),
                                                        );
                                                    },
                                                )
                                                .w(px(lane_width))
                                                .h(px(24.0)),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted_fg)
                                                    .child(row.commit.short_oid.clone()),
                                            )
                                            .children(row.commit.refs.iter().take(2).map(|r| {
                                                div()
                                                    .px_1()
                                                    .rounded_sm()
                                                    .bg(primary_bg)
                                                    .text_xs()
                                                    .text_color(primary)
                                                    .child(r.clone())
                                            }))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_xs()
                                                    .truncate()
                                                    .child(row.commit.subject.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted_fg)
                                                    .child(row.commit.author_name.clone()),
                                            )
                                            .into_any_element()
                                    })
                                    .collect()
                            }),
                        )
                        .flex_1()
                        .size_full(),
                    ),
            )
            .child(
                v_flex()
                    .w(px(280.0))
                    .h_full()
                    .p_2()
                    .gap_2()
                    .bg(theme.sidebar)
                    .child(match self.selected_commit.clone() {
                        None => div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Select a commit to inspect details and changed files.")
                            .into_any_element(),
                        Some(det) => {
                            let oid_cp = det.commit.oid.clone();
                            let oid_rv = det.commit.oid.clone();
                            let oid_rst = det.commit.oid.clone();
                            v_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(det.commit.subject),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!(
                                            "{} • {}",
                                            det.commit.short_oid, det.commit.author_name
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .flex_wrap()
                                        .child(
                                            Button::new("cm-cp")
                                                .xsmall()
                                                .outline()
                                                .label("Cherry-Pick")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    let oid = oid_cp.clone();
                                                    this.run_git_action(
                                                        "git.cherry_pick",
                                                        move |repo| {
                                                            repo.cherry_pick(&oid)?;
                                                            Ok("Cherry-pick applied".into())
                                                        },
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            Button::new("cm-rev")
                                                .xsmall()
                                                .outline()
                                                .label("Revert")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    let oid = oid_rv.clone();
                                                    this.run_git_action(
                                                        "git.revert",
                                                        move |repo| {
                                                            repo.revert_commit(&oid)?;
                                                            Ok("Revert commit created".into())
                                                        },
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            Button::new("cm-rst")
                                                .xsmall()
                                                .danger()
                                                .label("Reset --hard")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    // Always confirm reset --hard!
                                                    this.pending_confirm = Some(
                                                        PendingDestructive::ResetHard(
                                                            oid_rst.clone(),
                                                        ),
                                                    );
                                                    cx.notify();
                                                })),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(format!("Changed Files ({})", det.changed_files.len())),
                                )
                                .child(
                                    div()
                                        .id("commit-cf-scroll")
                                        .flex_1()
                                        .overflow_y_scroll()
                                        .children(det.changed_files.into_iter().enumerate().map(
                                            |(ci, cf)| {
                                                let oid_diff = det.commit.oid.clone();
                                                let path_diff = cf.path.clone();
                                                let path_open = cf.path.clone();
                                                let is_sel = self
                                                    .selected_commit_file
                                                    .as_deref()
                                                    == Some(cf.path.as_str());
                                                let list_active = theme.list_active;
                                                h_flex()
                                                    .id(("commit-cf-row", ci))
                                                    .w_full()
                                                    .px_1()
                                                    .py(px(3.0))
                                                    .gap_1()
                                                    .justify_between()
                                                    .items_center()
                                                    .rounded_sm()
                                                    .cursor_pointer()
                                                    .bg(if is_sel {
                                                        list_active
                                                    } else {
                                                        transparent_black()
                                                    })
                                                    .hover(move |s| s.bg(list_active))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.load_commit_file_diff(
                                                            oid_diff.clone(),
                                                            path_diff.clone(),
                                                            cx,
                                                        );
                                                    }))
                                                    .child(
                                                        h_flex()
                                                            .flex_1()
                                                            .gap_1()
                                                            .overflow_hidden()
                                                            .text_xs()
                                                            .child(
                                                                div()
                                                                    .text_color(theme.info)
                                                                    .child(cf.status),
                                                            )
                                                            .child(
                                                                div()
                                                                    .truncate()
                                                                    .child(cf.path),
                                                            ),
                                                    )
                                                    .child(
                                                        Button::new(("commit-cf-open", ci))
                                                            .xsmall()
                                                            .ghost()
                                                            .cursor_pointer()
                                                            .label("↗")
                                                            .tooltip("Open file in Editor")
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if let Some(root) = this
                                                                        .workbench
                                                                        .read(cx)
                                                                        .primary_root()
                                                                    {
                                                                        let full =
                                                                            root.join(&path_open);
                                                                        this.workbench.update(
                                                                            cx,
                                                                            |wb, cx| {
                                                                                wb.open_file(
                                                                                    full, None, cx,
                                                                                );
                                                                            },
                                                                        );
                                                                    }
                                                                },
                                                            )),
                                                    )
                                            },
                                        )),
                                )
                                .into_any_element()
                        }
                    }),
            )
            .into_any_element();

        let show_commit_diff = self.selected_commit_file.is_some();
        if !show_commit_diff {
            return top_pane;
        }

        let commit_short = self
            .selected_commit
            .as_ref()
            .map(|d| d.commit.short_oid.clone())
            .unwrap_or_default();
        let file_label = self.selected_commit_file.clone().unwrap_or_default();
        let diff_body = if self.loading_commit_file_diff {
            div()
                .p_3()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Loading commit diff…")
                .into_any_element()
        } else if let Some(ref diff) = self.commit_file_diff {
            self.render_readonly_diff_body(diff, cx)
        } else {
            div()
                .p_3()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("No diff available for this file.")
                .into_any_element()
        };

        v_flex()
            .flex_1()
            .size_full()
            .child(div().flex_1().w_full().overflow_hidden().child(top_pane))
            .child(
                v_flex()
                    .h(px(280.0))
                    .w_full()
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .child(
                        h_flex()
                            .px_2()
                            .py_1()
                            .justify_between()
                            .items_center()
                            .bg(theme.tab_bar)
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(format!("Commit {commit_short} — {file_label}")),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        Button::new("cm-diff-mode")
                                            .xsmall()
                                            .outline()
                                            .cursor_pointer()
                                            .label(match self.diff_mode {
                                                DiffViewMode::SideBySide => "Side-by-Side",
                                                DiffViewMode::Unified => "Unified",
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.diff_mode = match this.diff_mode {
                                                    DiffViewMode::SideBySide => {
                                                        DiffViewMode::Unified
                                                    }
                                                    DiffViewMode::Unified => {
                                                        DiffViewMode::SideBySide
                                                    }
                                                };
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("cm-diff-close")
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .label("×")
                                            .tooltip("Close diff preview")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.selected_commit_file = None;
                                                this.commit_file_diff = None;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("commit-diff-body-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .child(diff_body),
                    ),
            )
            .into_any_element()
    }

    /// Reusable read-only Side-by-Side / Unified Diff renderer used by Commit Details & Compare / Diff-with.
    fn render_readonly_diff_body(&self, diff: &FileDiff, cx: &App) -> AnyElement {
        let theme = cx.theme();
        if diff.is_binary {
            return div()
                .p_3()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Binary file — content differs.")
                .into_any_element();
        }
        if diff.hunks.is_empty() {
            return div()
                .p_3()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("No differences (files are identical).")
                .into_any_element();
        }

        v_flex()
            .w_full()
            .font_family("Consolas")
            .text_xs()
            .children(diff.hunks.iter().map(|hunk| {
                let hunk_body: AnyElement = match self.diff_mode {
                    DiffViewMode::Unified => v_flex()
                        .children(hunk.lines.iter().map(|line| {
                            let (prefix, bg) = match line.kind {
                                DiffLineKind::Added => ("+", theme.success.opacity(0.16)),
                                DiffLineKind::Removed => ("-", theme.danger.opacity(0.16)),
                                DiffLineKind::Context => (" ", transparent_black()),
                            };
                            h_flex()
                                .px_2()
                                .gap_2()
                                .bg(bg)
                                .child(
                                    div()
                                        .w(px(34.0))
                                        .text_color(theme.muted_foreground)
                                        .child(
                                            line.old_line
                                                .map(|n| n.to_string())
                                                .unwrap_or_default(),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(px(34.0))
                                        .text_color(theme.muted_foreground)
                                        .child(
                                            line.new_line
                                                .map(|n| n.to_string())
                                                .unwrap_or_default(),
                                        ),
                                )
                                .child(div().child(format!("{prefix}{}", line.content)))
                        }))
                        .into_any_element(),
                    DiffViewMode::SideBySide => {
                        let aligned = collapse_unchanged_rows(align_hunk_side_by_side(hunk), 3);
                        v_flex()
                            .children(aligned.into_iter().map(|row| {
                                if let AlignedRowKind::Collapsed { hidden_lines } = row.kind {
                                    return div()
                                        .px_2()
                                        .py(px(2.0))
                                        .bg(theme.secondary)
                                        .text_color(theme.muted_foreground)
                                        .child(format!(
                                            "... {hidden_lines} unchanged lines collapsed ..."
                                        ))
                                        .into_any_element();
                                }
                                let left_bg = match row.kind {
                                    AlignedRowKind::Removed | AlignedRowKind::Modified => {
                                        theme.danger.opacity(0.15)
                                    }
                                    _ => transparent_black(),
                                };
                                let right_bg = match row.kind {
                                    AlignedRowKind::Added | AlignedRowKind::Modified => {
                                        theme.success.opacity(0.15)
                                    }
                                    _ => transparent_black(),
                                };
                                h_flex()
                                    .w_full()
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .px_1()
                                            .gap_1()
                                            .bg(left_bg)
                                            .border_r_1()
                                            .border_color(theme.border)
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .w(px(32.0))
                                                    .text_color(theme.muted_foreground)
                                                    .child(
                                                        row.left_line_no
                                                            .map(|n| n.to_string())
                                                            .unwrap_or_default(),
                                                    ),
                                            )
                                            .children(row.left_spans.into_iter().map(|sp| {
                                                div()
                                                    .when(sp.emphasized, |d| {
                                                        d.bg(theme.danger.opacity(0.35))
                                                    })
                                                    .child(sp.text)
                                            })),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .px_1()
                                            .gap_1()
                                            .bg(right_bg)
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .w(px(32.0))
                                                    .text_color(theme.muted_foreground)
                                                    .child(
                                                        row.right_line_no
                                                            .map(|n| n.to_string())
                                                            .unwrap_or_default(),
                                                    ),
                                            )
                                            .children(row.right_spans.into_iter().map(|sp| {
                                                div()
                                                    .when(sp.emphasized, |d| {
                                                        d.bg(theme.success.opacity(0.35))
                                                    })
                                                    .child(sp.text)
                                            })),
                                    )
                                    .into_any_element()
                            }))
                            .into_any_element()
                    }
                };
                v_flex()
                    .mb_2()
                    .child(
                        div()
                            .px_2()
                            .py(px(2.0))
                            .bg(theme.secondary)
                            .text_color(theme.info)
                            .child(hunk.header.clone()),
                    )
                    .child(hunk_body)
            }))
            .into_any_element()
    }

    fn render_compare_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(cmp) = self.compare.clone() else {
            return div()
                .flex_1()
                .p_4()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Right-click a file in the Workspace tree and choose 'Git: Show File History' or 'Git: Diff with...' to compare against any revision, branch, or tag.")
                .into_any_element();
        };

        let lane_colors = [
            theme.primary,
            theme.info,
            theme.success,
            theme.warning,
            theme.danger,
        ];
        let is_history = cmp.picker_mode == ComparePickerMode::FileHistory;
        let list_active = theme.list_active;
        let muted_fg = theme.muted_foreground;
        let primary = theme.primary;
        let primary_bg = theme.primary.opacity(0.2);

        let picker_body: AnyElement = match cmp.picker_mode {
            ComparePickerMode::RevisionGraph | ComparePickerMode::FileHistory => v_flex()
                .flex_1()
                .size_full()
                .child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .gap_1()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .when(!is_history, |h| {
                                    h.child(
                                        Button::new("cmp-file-only")
                                            .xsmall()
                                            .outline()
                                            .cursor_pointer()
                                            .label(if cmp.file_only_graph {
                                                "[File Only]"
                                            } else {
                                                "All Commits"
                                            })
                                            .tooltip("Toggle between full repo graph and commits touching this file")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(c) = this.compare.as_mut() {
                                                    c.file_only_graph = !c.file_only_graph;
                                                }
                                                this.reload_compare_graph(cx);
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("cmp-load-more")
                                        .xsmall()
                                        .outline()
                                        .cursor_pointer()
                                        .label(if cmp.loading_graph {
                                            "Loading…"
                                        } else {
                                            "Load More"
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.load_more_compare_graph(cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .child(format!("{} commits", cmp.graph_rows.len())),
                        ),
                )
                .child(
                    uniform_list(
                        "compare-graph-list",
                        cmp.graph_rows.len(),
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            let Some(c) = this.compare.as_ref() else {
                                return Vec::new();
                            };
                            let sel_rev = c.selected_rev.clone();
                            let history_mode = c.picker_mode == ComparePickerMode::FileHistory;
                            range
                                .map(|ri| {
                                    let row = &c.graph_rows[ri];
                                    let oid = row.commit.oid.clone();
                                    let oid_wt = row.commit.oid.clone();
                                    let label = format!(
                                        "{} ({})",
                                        row.commit.short_oid, row.commit.subject
                                    );
                                    let label_wt = format!(
                                        "WT vs {}",
                                        row.commit.short_oid
                                    );
                                    let is_sel = sel_rev.as_deref() == Some(oid.as_str());
                                    let lane = row.lane;
                                    let color = lane_colors[row.color_idx % lane_colors.len()];
                                    let edges = row.edges.clone();
                                    let lane_width =
                                        ((row.lane_count.max(1) + 1) * 14).min(110) as f32;

                                    h_flex()
                                        .id(("cmp-graph-row", ri))
                                        .w_full()
                                        .h(px(24.0))
                                        .px_2()
                                        .gap_1()
                                        .items_center()
                                        .cursor_pointer()
                                        .bg(if is_sel {
                                            list_active
                                        } else {
                                            transparent_black()
                                        })
                                        .hover(move |s| s.bg(list_active))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.run_compare_against_rev(
                                                oid.clone(),
                                                label.clone(),
                                                history_mode,
                                                cx,
                                            );
                                        }))
                                        .child(
                                            canvas(
                                                |_, _, _| (),
                                                move |bounds, _, window, _| {
                                                    let mid_y = bounds.origin.y
                                                        + bounds.size.height * 0.5;
                                                    for edge in &edges {
                                                        let ec = lane_colors
                                                            [edge.color_idx % lane_colors.len()];
                                                        let x1 = bounds.origin.x
                                                            + px((edge.from_lane * 14 + 7) as f32);
                                                        if edge.from_lane == edge.to_lane {
                                                            window.paint_quad(fill(
                                                                Bounds::new(
                                                                    point(
                                                                        x1 - px(0.9),
                                                                        bounds.origin.y,
                                                                    ),
                                                                    size(
                                                                        px(1.8),
                                                                        bounds.size.height,
                                                                    ),
                                                                ),
                                                                ec,
                                                            ));
                                                        } else {
                                                            let x2 = bounds.origin.x
                                                                + px((edge.to_lane * 14 + 7)
                                                                    as f32);
                                                            let mut builder =
                                                                PathBuilder::stroke(px(1.6));
                                                            builder.move_to(point(
                                                                x1,
                                                                bounds.origin.y,
                                                            ));
                                                            builder.line_to(point(
                                                                x2,
                                                                bounds.origin.y
                                                                    + bounds.size.height,
                                                            ));
                                                            if let Ok(path) = builder.build() {
                                                                window.paint_path(path, ec);
                                                            }
                                                        }
                                                    }
                                                    let cx_pt = bounds.origin.x
                                                        + px((lane * 14 + 7) as f32);
                                                    window.paint_quad(
                                                        fill(
                                                            Bounds::new(
                                                                point(
                                                                    cx_pt - px(3.5),
                                                                    mid_y - px(3.5),
                                                                ),
                                                                size(px(7.0), px(7.0)),
                                                            ),
                                                            color,
                                                        )
                                                        .corner_radii(px(3.5)),
                                                    );
                                                },
                                            )
                                            .w(px(lane_width))
                                            .h(px(24.0)),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted_fg)
                                                .child(row.commit.short_oid.clone()),
                                        )
                                        .children(row.commit.refs.iter().take(1).map(|r| {
                                            div()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(primary_bg)
                                                .text_xs()
                                                .text_color(primary)
                                                .child(r.clone())
                                        }))
                                        .child(
                                            div()
                                                .flex_1()
                                                .text_xs()
                                                .truncate()
                                                .child(row.commit.subject.clone()),
                                        )
                                        .when(history_mode, |h| {
                                            h.child(
                                                Button::new(("cmp-vs-wt", ri))
                                                    .xsmall()
                                                    .ghost()
                                                    .cursor_pointer()
                                                    .label("vs WT")
                                                    .tooltip("Diff Working Tree against this revision")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.run_compare_against_rev(
                                                            oid_wt.clone(),
                                                            label_wt.clone(),
                                                            false,
                                                            cx,
                                                        );
                                                    })),
                                            )
                                        })
                                        .into_any_element()
                                })
                                .collect()
                        }),
                    )
                    .flex_1()
                    .size_full(),
                )
                .into_any_element(),
            ComparePickerMode::Branches => div()
                .id("cmp-branches-scroll")
                .flex_1()
                .overflow_y_scroll()
                .p_1()
                .children(self.branches.iter().enumerate().map(|(bi, b)| {
                    let bname = b.name.clone();
                    let label = format!("branch:{bname}");
                    let is_sel = cmp.selected_rev.as_deref() == Some(bname.as_str());
                    h_flex()
                        .id(("cmp-br", bi))
                        .px_2()
                        .py_1()
                        .justify_between()
                        .items_center()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(if is_sel {
                            list_active
                        } else {
                            transparent_black()
                        })
                        .hover(move |s| s.bg(list_active))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.run_compare_against_rev(bname.clone(), label.clone(), false, cx);
                        }))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(if b.is_current {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .child(if b.is_current {
                                    format!("● {}", b.name)
                                } else {
                                    b.name.clone()
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .child(if b.is_remote { "remote" } else { "local" }),
                        )
                }))
                .into_any_element(),
            ComparePickerMode::Tags => div()
                .id("cmp-tags-scroll")
                .flex_1()
                .overflow_y_scroll()
                .p_1()
                .when(self.tags.is_empty(), |d| {
                    d.child(
                        div()
                            .p_2()
                            .text_xs()
                            .text_color(muted_fg)
                            .child("No tags found in this repository."),
                    )
                })
                .children(self.tags.iter().enumerate().map(|(ti, tag)| {
                    let tname = tag.clone();
                    let label = format!("tag:{tname}");
                    let is_sel = cmp.selected_rev.as_deref() == Some(tname.as_str());
                    h_flex()
                        .id(("cmp-tag", ti))
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(if is_sel {
                            list_active
                        } else {
                            transparent_black()
                        })
                        .hover(move |s| s.bg(list_active))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.run_compare_against_rev(tname.clone(), label.clone(), false, cx);
                        }))
                        .child(div().text_xs().child(tag.clone()))
                }))
                .into_any_element(),
        };

        let right_diff_body = if cmp.loading_diff {
            div()
                .p_4()
                .text_xs()
                .text_color(muted_fg)
                .child("Computing diff…")
                .into_any_element()
        } else if let Some(ref diff) = cmp.diff {
            self.render_readonly_diff_body(diff, cx)
        } else {
            div()
                .p_4()
                .text_xs()
                .text_color(muted_fg)
                .child("Select a revision from the Commit Graph, a Branch, or a Tag on the left to inspect the diff.")
                .into_any_element()
        };

        let file_for_open = cmp.file_path.clone();
        let rev_label = cmp
            .selected_label
            .clone()
            .unwrap_or_else(|| "Select Revision".into());

        h_flex()
            .flex_1()
            .size_full()
            .child(
                v_flex()
                    .w(px(450.0))
                    .h_full()
                    .border_r_1()
                    .border_color(theme.border)
                    .bg(theme.sidebar)
                    .child(
                        v_flex()
                            .p_2()
                            .gap_1()
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(format!("File: {}", cmp.file_path)),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .flex_wrap()
                                    .child(
                                        Button::new("cmp-mode-graph")
                                            .xsmall()
                                            .cursor_pointer()
                                            .label(
                                                if cmp.picker_mode
                                                    == ComparePickerMode::RevisionGraph
                                                {
                                                    "[Revision Graph]"
                                                } else {
                                                    "Revision Graph"
                                                },
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let need_reload = this
                                                    .compare
                                                    .as_ref()
                                                    .map(|c| {
                                                        c.picker_mode
                                                            != ComparePickerMode::RevisionGraph
                                                            || c.graph_rows.is_empty()
                                                    })
                                                    .unwrap_or(false);
                                                if let Some(c) = this.compare.as_mut() {
                                                    c.picker_mode =
                                                        ComparePickerMode::RevisionGraph;
                                                }
                                                if need_reload {
                                                    this.reload_compare_graph(cx);
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("cmp-mode-br")
                                            .xsmall()
                                            .cursor_pointer()
                                            .label(if cmp.picker_mode == ComparePickerMode::Branches {
                                                format!("[Branches ({})]", self.branches.len())
                                            } else {
                                                format!("Branches ({})", self.branches.len())
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(c) = this.compare.as_mut() {
                                                    c.picker_mode = ComparePickerMode::Branches;
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("cmp-mode-tag")
                                            .xsmall()
                                            .cursor_pointer()
                                            .label(if cmp.picker_mode == ComparePickerMode::Tags {
                                                format!("[Tags ({})]", self.tags.len())
                                            } else {
                                                format!("Tags ({})", self.tags.len())
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(c) = this.compare.as_mut() {
                                                    c.picker_mode = ComparePickerMode::Tags;
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("cmp-mode-hist")
                                            .xsmall()
                                            .cursor_pointer()
                                            .label(
                                                if cmp.picker_mode == ComparePickerMode::FileHistory
                                                {
                                                    "[File History]"
                                                } else {
                                                    "File History"
                                                },
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(c) = this.compare.as_mut() {
                                                    c.picker_mode = ComparePickerMode::FileHistory;
                                                    c.file_only_graph = true;
                                                }
                                                this.reload_compare_graph(cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(picker_body),
            )
            .child(
                v_flex()
                    .flex_1()
                    .h_full()
                    .bg(theme.background)
                    .child(
                        h_flex()
                            .px_2()
                            .py_1()
                            .justify_between()
                            .items_center()
                            .bg(theme.tab_bar)
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(format!("{} — {}", cmp.file_path, rev_label)),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        Button::new("cmp-diff-mode")
                                            .xsmall()
                                            .outline()
                                            .cursor_pointer()
                                            .label(match self.diff_mode {
                                                DiffViewMode::SideBySide => "Side-by-Side",
                                                DiffViewMode::Unified => "Unified",
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.diff_mode = match this.diff_mode {
                                                    DiffViewMode::SideBySide => {
                                                        DiffViewMode::Unified
                                                    }
                                                    DiffViewMode::Unified => {
                                                        DiffViewMode::SideBySide
                                                    }
                                                };
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("cmp-open-file")
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .label("Open File")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(root) =
                                                    this.workbench.read(cx).primary_root()
                                                {
                                                    let full = root.join(&file_for_open);
                                                    this.workbench.update(cx, |wb, cx| {
                                                        wb.open_file(full, None, cx);
                                                    });
                                                }
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("cmp-diff-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .child(right_diff_body),
                    ),
            )
            .into_any_element()
    }

    fn render_review_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let has_baseline = self.workbench.read(cx).review_session.baseline.is_some();
        let comments = self.workbench.read(cx).review_session.comments.clone();
        let total_ins: usize = self.review_files.iter().map(|f| f.insertions).sum();
        let total_del: usize = self.review_files.iter().map(|f| f.deletions).sum();
        let reviewed_cnt = self.review_files.iter().filter(|f| f.is_reviewed).count();

        h_flex()
            .flex_1()
            .size_full()
            .child(
                v_flex()
                    .w(px(330.0))
                    .h_full()
                    .p_2()
                    .gap_2()
                    .border_r_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("rev-new-base")
                                    .xsmall()
                                    .primary()
                                    .label(if has_baseline {
                                        "Reset Baseline"
                                    } else {
                                        "Create Baseline"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.create_review_baseline(cx);
                                    })),
                            )
                            .child(
                                Button::new("rev-copy-fb")
                                    .xsmall()
                                    .outline()
                                    .label("Copy Feedback")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let md = this
                                            .workbench
                                            .read(cx)
                                            .review_session
                                            .format_comments_for_agent();
                                        if !md.is_empty() {
                                            cx.write_to_clipboard(ClipboardItem::new_string(md));
                                            this.banner = Some(
                                                "Copied Agent review feedback to clipboard".into(),
                                            );
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("rev-to-commit")
                                    .xsmall()
                                    .ghost()
                                    .label("→ Commit")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sub_tab = GitSubTab::Changes;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "Reviewed {}/{} • +{} / -{}",
                                reviewed_cnt,
                                self.review_files.len(),
                                total_ins,
                                total_del
                            )),
                    )
                    .child(
                        div()
                            .id("rev-files-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .children(self.review_files.iter().enumerate().map(|(ix, rf)| {
                                let p_toggle = rf.path.clone();
                                let p_open = rf.path.clone();
                                let diff_clone = rf.diff.clone();
                                let next_rev = !rf.is_reviewed;
                                h_flex()
                                    .id(("rev-file", ix))
                                    .px_1()
                                    .py(px(3.0))
                                    .justify_between()
                                    .items_center()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.list_active))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.selected_file = Some((p_open.clone(), false));
                                        this.active_diff = Some(diff_clone.clone());
                                        cx.notify();
                                    }))
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .overflow_hidden()
                                            .child(
                                                Button::new(("rev-chk", ix))
                                                    .xsmall()
                                                    .ghost()
                                                    .label(if rf.is_reviewed { "[✓]" } else { "[ ]" })
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(repo) = this.repo(cx) {
                                                            this.workbench.update(cx, |wb, _| {
                                                                wb.review_session.mark_reviewed(
                                                                    &repo, &p_toggle, next_rev,
                                                                );
                                                            });
                                                            this.refresh_review(cx);
                                                        }
                                                    })),
                                            )
                                            .child(div().text_xs().truncate().child(rf.path.clone())),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("+{} -{}", rf.insertions, rf.deletions)),
                                    )
                            })),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .border_t_1()
                            .border_color(theme.border)
                            .pt_2()
                            .child(Input::new(&self.review_comment_input).small())
                            .child(
                                Button::new("rev-add-note")
                                    .xsmall()
                                    .outline()
                                    .label("Add Comment for Agent")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let body = this
                                            .review_comment_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        let path = this
                                            .selected_file
                                            .as_ref()
                                            .map(|(p, _)| p.clone())
                                            .unwrap_or_else(|| "general".into());
                                        if !body.is_empty() {
                                            this.workbench.update(cx, |wb, _| {
                                                wb.review_session.add_comment(path, 1, 1, body);
                                            });
                                            this.review_comment_input.update(cx, |i, cx| {
                                                i.set_value("", window, cx);
                                            });
                                            cx.notify();
                                        }
                                    })),
                            )
                            .children(comments.into_iter().map(|c| {
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("• {}: {}", c.path, c.body))
                            })),
                    ),
            )
            .child(self.render_diff_viewer(cx))
            .into_any_element()
    }

    fn render_conflicts_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let conflicted: Vec<_> = self.status.conflicted_files().into_iter().cloned().collect();
        let mono_font = self
            .workbench
            .read(cx)
            .config
            .appearance
            .mono_font_family
            .clone();
        let preview_text = if self.conflict_file.is_some() {
            resolve_conflict_content(&self.conflict_raw, &self.conflict_choices)
        } else {
            String::new()
        };

        v_flex()
            .flex_1()
            .size_full()
            .p_2()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!(
                                "3-Pane Merge Conflict Resolver ({} conflicted files)",
                                conflicted.len()
                            )),
                    )
                    .when(self.conflict_file.is_some(), |h| {
                        h.child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("cf-save")
                                        .xsmall()
                                        .outline()
                                        .label("Save Resolved")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.save_resolved_conflict(false, cx);
                                        })),
                                )
                                .child(
                                    Button::new("cf-save-stage")
                                        .xsmall()
                                        .primary()
                                        .label("Save & Mark Resolved (git add)")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.save_resolved_conflict(true, cx);
                                        })),
                                ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .children(conflicted.into_iter().enumerate().map(|(ci, f)| {
                        let p = f.path.clone();
                        Button::new(("cf-file", ci))
                            .xsmall()
                            .outline()
                            .label(f.path)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_conflict_file(p.clone(), cx);
                            }))
                    })),
            )
            .child(if self.conflict_blocks.is_empty() {
                div()
                    .flex_1()
                    .p_4()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No active merge conflict blocks. Conflicted files appear above automatically during merge/rebase conflicts.")
                    .into_any_element()
            } else {
                div()
                    .id("cf-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .font_family(mono_font)
                    .text_xs()
                    .child(
                        v_flex()
                            .gap_3()
                            .children(self.conflict_blocks.iter().enumerate().map(|(bi, blk)| {
                                let choice = self.conflict_choices.get(bi).copied().flatten();
                                v_flex()
                                    .border_1()
                                    .border_color(theme.border)
                                    .rounded_sm()
                                    .child(
                                        h_flex()
                                            .px_2()
                                            .py_1()
                                            .justify_between()
                                            .bg(theme.secondary)
                                            .child(div().child(format!(
                                                "Conflict #{} (L{}-L{})",
                                                bi + 1,
                                                blk.start_line,
                                                blk.end_line
                                            )))
                                            .child(
                                                h_flex()
                                                    .gap_1()
                                                    .child(
                                                        Button::new(("cf-ours", bi))
                                                            .xsmall()
                                                            .label(if choice == Some(ConflictChoice::Ours) {
                                                                "[Accept Ours]"
                                                            } else {
                                                                "Accept Ours"
                                                            })
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if let Some(slot) =
                                                                        this.conflict_choices.get_mut(bi)
                                                                    {
                                                                        *slot = Some(
                                                                            ConflictChoice::Ours,
                                                                        );
                                                                    }
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new(("cf-both", bi))
                                                            .xsmall()
                                                            .label(if choice == Some(ConflictChoice::Both) {
                                                                "[Accept Both]"
                                                            } else {
                                                                "Accept Both"
                                                            })
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if let Some(slot) =
                                                                        this.conflict_choices.get_mut(bi)
                                                                    {
                                                                        *slot = Some(
                                                                            ConflictChoice::Both,
                                                                        );
                                                                    }
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new(("cf-theirs", bi))
                                                            .xsmall()
                                                            .label(if choice == Some(ConflictChoice::Theirs) {
                                                                "[Accept Theirs]"
                                                            } else {
                                                                "Accept Theirs"
                                                            })
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if let Some(slot) =
                                                                        this.conflict_choices.get_mut(bi)
                                                                    {
                                                                        *slot = Some(
                                                                            ConflictChoice::Theirs,
                                                                        );
                                                                    }
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        // 3 columns: Ours | Base/Result | Theirs
                                        h_flex()
                                            .w_full()
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .p_2()
                                                    .bg(theme.info.opacity(0.08))
                                                    .border_r_1()
                                                    .border_color(theme.border)
                                                    .child(
                                                        div()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .child(format!("OURS ({})", blk.ours_label)),
                                                    )
                                                    .child(div().child(blk.ours.clone())),
                                            )
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .p_2()
                                                    .bg(theme.success.opacity(0.08))
                                                    .border_r_1()
                                                    .border_color(theme.border)
                                                    .child(
                                                        div()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .child("RESULT"),
                                                    )
                                                    .child(div().child(match choice {
                                                        Some(ConflictChoice::Ours) => {
                                                            blk.ours.clone()
                                                        }
                                                        Some(ConflictChoice::Theirs) => {
                                                            blk.theirs.clone()
                                                        }
                                                        Some(ConflictChoice::Both) => {
                                                            format!("{}\n{}", blk.ours, blk.theirs)
                                                        }
                                                        None => blk
                                                            .base
                                                            .clone()
                                                            .unwrap_or_else(|| "(unresolved)".into()),
                                                    })),
                                            )
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .p_2()
                                                    .bg(theme.warning.opacity(0.08))
                                                    .child(
                                                        div()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .child(format!(
                                                                "THEIRS ({})",
                                                                blk.theirs_label
                                                            )),
                                                    )
                                                    .child(div().child(blk.theirs.clone())),
                                            ),
                                    )
                            }))
                            .child(
                                div()
                                    .p_2()
                                    .rounded_sm()
                                    .bg(theme.secondary)
                                    .child(format!("Merged File Preview ({} bytes)", preview_text.len())),
                            ),
                    )
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_rebase_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let todo = build_rebase_todo(&self.rebase_plan);

        v_flex()
            .flex_1()
            .size_full()
            .p_2()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Interactive Rebase Planner (Pick / Squash / Fixup / Drop)"),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("rb-load-5")
                                    .xsmall()
                                    .outline()
                                    .label("Load Last 5")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.load_rebase_plan(5, cx);
                                    })),
                            )
                            .child(
                                Button::new("rb-load-15")
                                    .xsmall()
                                    .outline()
                                    .label("Load Last 15")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.load_rebase_plan(15, cx);
                                    })),
                            )
                            .child(
                                Button::new("rb-copy")
                                    .xsmall()
                                    .primary()
                                    .label("Copy Rebase Todo")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let script = build_rebase_todo(&this.rebase_plan);
                                        cx.write_to_clipboard(ClipboardItem::new_string(script));
                                        this.banner =
                                            Some("Copied git-rebase-todo to clipboard".into());
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .id("rb-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .children(self.rebase_plan.iter().enumerate().map(|(ix, item)| {
                        let len = self.rebase_plan.len();
                        h_flex()
                            .id(("rb-row", ix))
                            .px_2()
                            .py_1()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(theme.border.opacity(0.4))
                            .child(
                                Button::new(("rb-act", ix))
                                    .xsmall()
                                    .outline()
                                    .label(item.action.keyword())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(it) = this.rebase_plan.get_mut(ix) {
                                            it.action = it.action.next();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("rb-up", ix))
                                    .xsmall()
                                    .ghost()
                                    .label("↑")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if ix > 0 {
                                            this.rebase_plan.swap(ix, ix - 1);
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new(("rb-dn", ix))
                                    .xsmall()
                                    .ghost()
                                    .label("↓")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if ix + 1 < len {
                                            this.rebase_plan.swap(ix, ix + 1);
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.info)
                                    .child(item.short_oid.clone()),
                            )
                            .child(div().flex_1().text_xs().truncate().child(item.subject.clone()))
                    })),
            )
            .when(!todo.is_empty(), |d| {
                d.child(
                    div()
                        .p_2()
                        .rounded_sm()
                        .bg(theme.secondary)
                        .text_xs()
                        .child(todo),
                )
            })
            .into_any_element()
    }

    fn render_tools_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        div()
            .id("git-tools-scroll")
            .flex_1()
            .overflow_y_scroll()
            .p_2()
            .child(
                v_flex()
                    .gap_4()
                    .child(
                        h_flex()
                            .gap_4()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_2()
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(format!(
                                                        "Git Stashes ({})",
                                                        self.stashes.len()
                                                    )),
                                            )
                                            .child(
                                                Button::new("stash-push")
                                                    .xsmall()
                                                    .outline()
                                                    .label("Stash Working Tree")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        if let Some(repo) = this.repo(cx) {
                                                            let _ = repo.stash_push(
                                                                Some("HandsDown stash"),
                                                                true,
                                                            );
                                                            this.refresh_all(cx);
                                                        }
                                                    })),
                                            ),
                                    )
                                    .children(self.stashes.iter().enumerate().map(|(si, st)| {
                                        let r = st.reference.clone();
                                        h_flex()
                                            .justify_between()
                                            .p_1()
                                            .rounded_sm()
                                            .bg(theme.secondary)
                                            .child(div().text_xs().child(format!(
                                                "{}: {}",
                                                st.reference, st.message
                                            )))
                                            .child(
                                                Button::new(("stash-pop", si))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("Pop")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(repo) = this.repo(cx) {
                                                            match repo.stash_apply(&r, true) {
                                                                Ok(_) => this.refresh_all(cx),
                                                                Err(e) => {
                                                                    this.banner =
                                                                        Some(format!("{e}"));
                                                                    cx.notify();
                                                                }
                                                            }
                                                        }
                                                    })),
                                            )
                                    })),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(format!(
                                                "HandsDown Shelves ({}) — Independent of Git Stash",
                                                self.shelves.len()
                                            )),
                                    )
                                    .children(self.shelves.iter().enumerate().map(|(si, sh)| {
                                        let patch = sh.unified_patch.clone();
                                        h_flex()
                                            .justify_between()
                                            .p_1()
                                            .rounded_sm()
                                            .bg(theme.secondary)
                                            .child(div().text_xs().child(sh.name.clone()))
                                            .child(
                                                Button::new(("shelf-apply", si))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("Unshelve")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(repo) = this.repo(cx) {
                                                            let res = repo.run_with_stdin(
                                                                &[
                                                                    "apply",
                                                                    "--whitespace=nowarn",
                                                                    "-",
                                                                ],
                                                                Some(patch.as_bytes()),
                                                            );
                                                            if let Err(e) = res {
                                                                this.banner = Some(format!("{e}"));
                                                            } else {
                                                                this.banner =
                                                                    Some("Unshelved patch".into());
                                                                this.refresh_status_only(cx);
                                                            }
                                                        }
                                                    })),
                                            )
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_4()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(format!("Worktrees ({})", self.worktrees.len())),
                                    )
                                    .children(self.worktrees.iter().map(|wt| {
                                        div()
                                            .p_1()
                                            .rounded_sm()
                                            .bg(theme.secondary)
                                            .text_xs()
                                            .child(format!(
                                                "{} [{}]",
                                                wt.path,
                                                wt.branch.as_deref().unwrap_or("detached")
                                            ))
                                    })),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(format!(
                                                "Submodules ({})",
                                                self.submodules.len()
                                            )),
                                    )
                                    .children(self.submodules.iter().map(|sm| {
                                        div()
                                            .p_1()
                                            .rounded_sm()
                                            .bg(theme.secondary)
                                            .text_xs()
                                            .child(format!(
                                                "{} {} ({})",
                                                sm.status_char, sm.path, sm.description
                                            ))
                                    })),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("Reflog (Last {})", self.reflog_entries.len())),
                            )
                            .children(self.reflog_entries.iter().take(20).map(|rf| {
                                h_flex()
                                    .gap_2()
                                    .text_xs()
                                    .child(div().text_color(theme.info).child(rf.short_oid.clone()))
                                    .child(
                                        div()
                                            .text_color(theme.muted_foreground)
                                            .child(rf.selector.clone()),
                                    )
                                    .child(div().truncate().child(rf.action.clone()))
                            })),
                    ),
            )
            .into_any_element()
    }
}

impl Render for GitPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let branch_badge = self.branch_badge();
        let conflict_count = self.status.conflicted_files().len();

        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                h_flex()
                    .px_2()
                    .h(px(32.0))
                    .justify_between()
                    .items_center()
                    .bg(theme.tab_bar)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new("git-tab-chg")
                                    .xsmall()
                                    .cursor_pointer()
                                    .label(if self.sub_tab == GitSubTab::Changes {
                                        "[Changes]"
                                    } else {
                                        "Changes"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sub_tab = GitSubTab::Changes;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("git-tab-log")
                                    .xsmall()
                                    .cursor_pointer()
                                    .label(if self.sub_tab == GitSubTab::LogGraph {
                                        "[Log / Graph]"
                                    } else {
                                        "Log / Graph"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sub_tab = GitSubTab::LogGraph;
                                        if this.dirty_log || this.graph_rows.is_empty() {
                                            this.reload_log_from_start(cx);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .when(self.compare.is_some(), |h| {
                                h.child(
                                    Button::new("git-tab-cmp")
                                        .xsmall()
                                        .cursor_pointer()
                                        .label(if self.sub_tab == GitSubTab::Compare {
                                            "[Compare / History]"
                                        } else {
                                            "Compare / History"
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.sub_tab = GitSubTab::Compare;
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                Button::new("git-tab-rev")
                                    .xsmall()
                                    .cursor_pointer()
                                    .label(if self.sub_tab == GitSubTab::Review {
                                        "[Agent Review]"
                                    } else {
                                        "Agent Review"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sub_tab = GitSubTab::Review;
                                        this.refresh_review(cx);
                                    })),
                            )
                            .child(
                                Button::new("git-tab-cf")
                                    .xsmall()
                                    .cursor_pointer()
                                    .label(if self.sub_tab == GitSubTab::Conflicts {
                                        format!("[Conflicts ({conflict_count})]")
                                    } else {
                                        format!("Conflicts ({conflict_count})")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sub_tab = GitSubTab::Conflicts;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("git-tab-rb")
                                    .xsmall()
                                    .cursor_pointer()
                                    .label(if self.sub_tab == GitSubTab::InteractiveRebase {
                                        "[Rebase]"
                                    } else {
                                        "Rebase"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sub_tab = GitSubTab::InteractiveRebase;
                                        if this.rebase_plan.is_empty() {
                                            this.load_rebase_plan(10, cx);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("git-tab-tools")
                                    .xsmall()
                                    .cursor_pointer()
                                    .label(if self.sub_tab == GitSubTab::Tools {
                                        "[Stash/Shelf/WT]"
                                    } else {
                                        "Stash/Shelf/WT"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sub_tab = GitSubTab::Tools;
                                        this.refresh_tools(cx);
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                div()
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded_sm()
                                    .bg(theme.secondary)
                                    .text_xs()
                                    .child(branch_badge),
                            )
                            .child(
                                Button::new("git-fetch")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("Fetch")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.run_git_action(
                                            "git.fetch",
                                            |repo| {
                                                repo.fetch(None)?;
                                                Ok("Fetch completed".into())
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("git-pull")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("Pull")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.run_git_action(
                                            "git.pull",
                                            |repo| {
                                                repo.pull(false)?;
                                                Ok("Pull completed".into())
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("git-push")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("Push")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.run_git_action(
                                            "git.push",
                                            |repo| {
                                                repo.push(None)?;
                                                Ok("Push completed".into())
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("git-refresh")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("↻")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_all(cx);
                                    })),
                            ),
                    ),
            )
            .when_some(self.pending_confirm.clone(), |this, pending| {
                let prompt = match pending {
                    PendingDestructive::RevertFile(p) => {
                        format!("Confirm destructive revert: discard uncommitted changes in '{p}'?")
                    }
                    PendingDestructive::ResetHard(oid) => {
                        format!("Confirm destructive git reset --hard {oid}? Uncommitted changes will be lost!")
                    }
                    PendingDestructive::ForceDeleteBranch(br) => {
                        format!("Branch '{br}' is unmerged. Force delete with git branch -D?")
                    }
                };
                this.child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .bg(theme.danger.opacity(0.18))
                        .border_b_1()
                        .border_color(theme.danger)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(prompt),
                        )
                        .child(
                            Button::new("destr-yes")
                                .xsmall()
                                .danger()
                                .label("Confirm")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.execute_confirmed_destructive(cx);
                                })),
                        )
                        .child(
                            Button::new("destr-no")
                                .xsmall()
                                .outline()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.pending_confirm = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when_some(self.banner.clone(), |this, msg| {
                this.child(
                    div()
                        .px_2()
                        .py(px(2.0))
                        .text_xs()
                        .text_color(theme.info)
                        .border_b_1()
                        .border_color(theme.border)
                        .child(msg),
                )
            })
            .child(match self.sub_tab {
                GitSubTab::Changes => self.render_changes_tab(cx),
                GitSubTab::LogGraph => self.render_log_graph_tab(cx),
                GitSubTab::Compare => self.render_compare_tab(cx),
                GitSubTab::Review => self.render_review_tab(cx),
                GitSubTab::Conflicts => self.render_conflicts_tab(cx),
                GitSubTab::InteractiveRebase => self.render_rebase_tab(cx),
                GitSubTab::Tools => self.render_tools_tab(cx),
            })
    }
}
