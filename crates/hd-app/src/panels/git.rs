use crate::state::{WorkbenchEvent, WorkbenchModel};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::DiffViewMode;
use hd_git::{
    AlignedRowKind, BranchInfo, CommitDetails, DiffLineKind, FileDiff, GitRepo, GraphLayoutState,
    GraphRow, LogFilter, RepoStatus, ReviewFileSummary, ReviewSession, ShelfEntry, StashEntry,
    align_hunk_side_by_side, collapse_unchanged_rows, list_shelves, save_shelf,
};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitSubTab {
    Changes,
    LogGraph,
    Review,
    StashesAndShelves,
}

pub struct GitPanel {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    sub_tab: GitSubTab,
    diff_mode: DiffViewMode,
    status: RepoStatus,
    selected_file: Option<(String, bool)>, // (path, staged)
    active_diff: Option<FileDiff>,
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
    review_files: Vec<ReviewFileSummary>,
    stashes: Vec<StashEntry>,
    shelves: Vec<ShelfEntry>,
    banner: Option<String>,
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
        let review_comment_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Review feedback for external Agent (on selected file)...")
        });

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&workbench, |this, _, ev, cx| match ev {
            WorkbenchEvent::WorkspaceChanged | WorkbenchEvent::GitRefreshRequested => {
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
            review_files: Vec::new(),
            stashes: Vec::new(),
            shelves: Vec::new(),
            banner: None,
            _subscriptions: subs,
        }
    }

    pub fn branch_badge(&self) -> String {
        let mut s = self
            .status
            .branch
            .clone()
            .unwrap_or_else(|| if self.status.detached { "HEAD (detached)".into() } else { "No Git".into() });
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

    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        self.refresh_status_only(cx);
        self.reload_log_from_start(cx);
        self.refresh_review(cx);
        self.refresh_stashes_and_shelves(cx);
    }

    pub fn refresh_status_only(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else {
            self.status = RepoStatus::default();
            self.active_diff = None;
            cx.notify();
            return;
        };
        let selected = self.selected_file.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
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
                    Ok::<_, anyhow::Error>((st, diff, branches, tags))
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok((st, diff, branches, tags)) => {
                        this.status = st;
                        this.active_diff = diff;
                        this.branches = branches;
                        this.tags = tags;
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
        self.load_more_log(cx);
    }

    pub fn load_more_log(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let skip = self.graph_rows.len();
        let page_size = self.workbench.read(cx).config.git.log_page_size;
        let query = self.log_filter_input.read(cx).value().trim().to_string();
        let filter = LogFilter {
            message_query: if query.is_empty() { None } else { Some(query) },
            ..Default::default()
        };
        let mut gstate = self.graph_state.clone();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let rows = repo.fetch_log_page(&filter, skip, page_size, &mut gstate)?;
                    Ok::<_, anyhow::Error>((rows, gstate))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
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

    fn select_file_diff(&mut self, path: String, staged: bool, cx: &mut Context<Self>) {
        self.selected_file = Some((path.clone(), staged));
        let Some(repo) = self.repo(cx) else { return };
        match repo.diff_working_tree(Some(&path), staged) {
            Ok(mut diffs) => {
                if let Some(d) = diffs.pop() {
                    self.active_diff = Some(d);
                } else {
                    // Untracked file preview as new-file diff
                    let full = repo.root().join(&path);
                    let text = repo
                        .backend()
                        .read_file(&full)
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())
                        .unwrap_or_default();
                    self.active_diff = Some(hd_git::compute_text_diff(&path, "", &text));
                }
            }
            Err(err) => {
                self.banner = Some(format!("Diff error: {err}"));
            }
        }
        cx.notify();
    }

    fn perform_commit(&mut self, push_after: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let msg = self.commit_msg_input.read(cx).value().to_string();
        match repo.commit(&msg, self.amend, push_after) {
            Ok(res) => {
                self.banner = Some(format!(
                    "Committed {} {}",
                    res.oid.unwrap_or_default(),
                    if res.pushed { "and pushed" } else { "" }
                ));
                self.commit_msg_input.update(cx, |inp, cx| {
                    inp.set_value("", window, cx);
                });
                self.amend = false;
                self.refresh_all(cx);
            }
            Err(err) => {
                self.banner = Some(format!("{err}"));
                cx.notify();
            }
        }
    }

    pub fn create_review_baseline(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        match ReviewSession::capture_baseline(&repo, "Agent Review Baseline") {
            Ok(baseline) => {
                self.workbench.update(cx, |wb, _| {
                    wb.review_session.set_baseline(baseline);
                });
                self.banner =
                    Some("Created Review Baseline (HEAD + working tree captured safely)".into());
                self.sub_tab = GitSubTab::Review;
                self.refresh_review(cx);
            }
            Err(err) => {
                self.banner = Some(format!("Baseline error: {err}"));
                cx.notify();
            }
        }
    }

    fn refresh_review(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let res = self.workbench.update(cx, |wb, _| {
            wb.review_session.compute_review_files(&repo)
        });
        match res {
            Ok(files) => self.review_files = files,
            Err(err) => self.banner = Some(format!("Review error: {err}")),
        }
        cx.notify();
    }

    fn refresh_stashes_and_shelves(&mut self, cx: &mut Context<Self>) {
        if let Some(repo) = self.repo(cx) {
            self.stashes = repo.list_stashes().unwrap_or_default();
        }
        self.shelves = list_shelves(&Self::shelves_dir()).unwrap_or_default();
        cx.notify();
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
            self.banner = Some(format!("Saved shelf '{}' (separate from Git Stash)", entry.name));
            self.refresh_stashes_and_shelves(cx);
        }
    }

    fn render_diff_viewer(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(diff) = self.active_diff.as_ref() else {
            return div()
                .flex_1()
                .p_4()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Select a changed file to inspect its Diff (Side-by-Side or Unified).")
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
        let mono_font = self
            .workbench
            .read(cx)
            .config
            .appearance
            .mono_font_family
            .clone();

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
                                        "[Unified]"
                                    } else {
                                        "Unified"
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
                                    .children(hunk.lines.iter().map(|line| {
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
                                            .px_2()
                                            .bg(bg)
                                            .gap_2()
                                            .child(
                                                div()
                                                    .w(px(36.0))
                                                    .text_color(theme.muted_foreground)
                                                    .child(
                                                        line.old_line
                                                            .map(|n| n.to_string())
                                                            .unwrap_or_default(),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .w(px(36.0))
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

        h_flex()
            .flex_1()
            .size_full()
            .child(
                // Left column: Local Changes + Commit box
                v_flex()
                    .w(px(310.0))
                    .h_full()
                    .border_r_1()
                    .border_color(theme.border)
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
                                            .child(format!("Unstaged / Untracked ({})", unstaged.len())),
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
                            .children(unstaged.into_iter().enumerate().map(|(ix, f)| {
                                let p_sel = f.path.clone();
                                let p_st = f.path.clone();
                                let p_rev = f.path.clone();
                                let is_untracked = f.is_untracked();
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
                                            .child(
                                                Button::new(("stage-f", ix))
                                                    .xsmall()
                                                    .ghost()
                                                    .label("+")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(repo) = this.repo(cx) {
                                                            let _ = repo.stage_files(&[p_st.as_str()]);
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
                                                                if let Some(repo) = this.repo(cx) {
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
                        // Commit Box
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

        // IDEA 3-column layout: Branches/Tags | Paginated Commit Graph | Commit Details
        h_flex()
            .flex_1()
            .size_full()
            .child(
                // Left column: Branches & Tags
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
                                        let name = this.new_branch_input.read(cx).value().trim().to_string();
                                        if !name.is_empty() {
                                            if let Some(repo) = this.repo(cx) {
                                                match repo.create_branch(&name, None, true) {
                                                    Ok(_) => {
                                                        this.banner = Some(format!("Switched to new branch '{name}'"));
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
                                let label = if br.is_current {
                                    format!("* {}", br.name)
                                } else {
                                    br.name.clone()
                                };
                                h_flex()
                                    .id(("br-row", bi))
                                    .px_1()
                                    .py(px(2.0))
                                    .justify_between()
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
                                            .font_weight(if br.is_current {
                                                FontWeight::BOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .child(label),
                                    )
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
                // Middle column: Filter + Paginated Commit Graph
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
                                    .label("Load More")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.load_more_log(cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("git-graph-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .children(self.graph_rows.iter().enumerate().map(|(ri, row)| {
                                let oid = row.commit.oid.clone();
                                let lane = row.lane;
                                let color = lane_colors[row.color_idx % lane_colors.len()];
                                let edges = row.edges.clone();
                                let lane_width = ((row.lane_count.max(1) + 1) * 14).min(140) as f32;

                                h_flex()
                                    .id(("graph-row", ri))
                                    .h(px(24.0))
                                    .px_2()
                                    .gap_2()
                                    .items_center()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.list_active))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(repo) = this.repo(cx) {
                                            if let Ok(details) = repo.commit_details(&oid) {
                                                this.selected_commit = Some(details);
                                                cx.notify();
                                            }
                                        }
                                    }))
                                    .child(
                                        // Native GPUI Canvas drawing lane lines & commit dot
                                        canvas(
                                            |_, _, _| (),
                                            move |bounds, _, window, _| {
                                                let mid_y = bounds.origin.y + bounds.size.height * 0.5;
                                                for edge in &edges {
                                                    let ec = lane_colors[edge.color_idx % lane_colors.len()];
                                                    let x1 = bounds.origin.x + px((edge.from_lane * 14 + 7) as f32);
                                                    let x2 = bounds.origin.x + px((edge.to_lane * 14 + 7) as f32);
                                                    let mut builder = PathBuilder::stroke(px(1.6));
                                                    builder.move_to(point(x1, bounds.origin.y));
                                                    builder.line_to(point(x2, bounds.origin.y + bounds.size.height));
                                                    if let Ok(path) = builder.build() {
                                                        window.paint_path(path, ec);
                                                    }
                                                }
                                                let cx_pt = bounds.origin.x + px((lane * 14 + 7) as f32);
                                                window.paint_quad(fill(
                                                    Bounds::new(
                                                        point(cx_pt - px(3.5), mid_y - px(3.5)),
                                                        size(px(7.0), px(7.0)),
                                                    ),
                                                    color,
                                                ).corner_radii(px(3.5)));
                                            },
                                        )
                                        .w(px(lane_width))
                                        .h(px(24.0)),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(row.commit.short_oid.clone()),
                                    )
                                    .children(row.commit.refs.iter().take(2).map(|r| {
                                        div()
                                            .px_1()
                                            .rounded_sm()
                                            .bg(theme.primary.opacity(0.2))
                                            .text_xs()
                                            .text_color(theme.primary)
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
                                            .text_color(theme.muted_foreground)
                                            .child(row.commit.author_name.clone()),
                                    )
                            })),
                    ),
            )
            .child(
                // Right column: Selected Commit Details & Changed Files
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
                                        .child(
                                            Button::new("cm-cp")
                                                .xsmall()
                                                .outline()
                                                .label("Cherry-Pick")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(repo) = this.repo(cx) {
                                                        match repo.cherry_pick(&oid_cp) {
                                                            Ok(_) => {
                                                                this.banner = Some("Cherry-pick applied".into());
                                                                this.refresh_all(cx);
                                                            }
                                                            Err(e) => {
                                                                this.banner = Some(format!("{e}"));
                                                                cx.notify();
                                                            }
                                                        }
                                                    }
                                                })),
                                        )
                                        .child(
                                            Button::new("cm-rev")
                                                .xsmall()
                                                .outline()
                                                .label("Revert")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(repo) = this.repo(cx) {
                                                        match repo.revert_commit(&oid_rv) {
                                                            Ok(_) => {
                                                                this.banner = Some("Revert commit created".into());
                                                                this.refresh_all(cx);
                                                            }
                                                            Err(e) => {
                                                                this.banner = Some(format!("{e}"));
                                                                cx.notify();
                                                            }
                                                        }
                                                    }
                                                })),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(format!("Changed Files ({})", det.changed_files.len())),
                                )
                                .children(det.changed_files.into_iter().map(|cf| {
                                    h_flex()
                                        .gap_1()
                                        .text_xs()
                                        .child(
                                            div()
                                                .text_color(theme.info)
                                                .child(cf.status),
                                        )
                                        .child(div().truncate().child(cf.path))
                                }))
                                .into_any_element()
                        }
                    }),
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
                                            this.banner =
                                                Some("Copied Agent review feedback to clipboard".into());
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
                                        let body = this.review_comment_input.read(cx).value().trim().to_string();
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

    fn render_stashes_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .flex_1()
            .size_full()
            .p_2()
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
                                    .child(format!("Git Stashes ({})", self.stashes.len())),
                            )
                            .child(
                                Button::new("stash-push")
                                    .xsmall()
                                    .outline()
                                    .label("Stash Working Tree")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(repo) = this.repo(cx) {
                                            let _ = repo.stash_push(Some("HandsDown stash"), true);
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
                            .child(
                                div()
                                    .text_xs()
                                    .child(format!("{}: {}", st.reference, st.message)),
                            )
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
                                                    this.banner = Some(format!("{e}"));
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
                                                &["apply", "--whitespace=nowarn", "-"],
                                                Some(patch.as_bytes()),
                                            );
                                            if let Err(e) = res {
                                                this.banner = Some(format!("{e}"));
                                            } else {
                                                this.banner = Some("Unshelved patch".into());
                                                this.refresh_status_only(cx);
                                            }
                                        }
                                    })),
                            )
                    })),
            )
            .into_any_element()
    }
}

impl Render for GitPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let branch_badge = self.branch_badge();

        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                // Top Git toolbar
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
                                    .label(if self.sub_tab == GitSubTab::Changes {
                                        "[Local Changes]"
                                    } else {
                                        "Local Changes"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sub_tab = GitSubTab::Changes;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("git-tab-log")
                                    .xsmall()
                                    .label(if self.sub_tab == GitSubTab::LogGraph {
                                        "[Log / Graph]"
                                    } else {
                                        "Log / Graph"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sub_tab = GitSubTab::LogGraph;
                                        if this.graph_rows.is_empty() {
                                            this.reload_log_from_start(cx);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("git-tab-rev")
                                    .xsmall()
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
                                Button::new("git-tab-stash")
                                    .xsmall()
                                    .label(if self.sub_tab == GitSubTab::StashesAndShelves {
                                        "[Stash & Shelf]"
                                    } else {
                                        "Stash & Shelf"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sub_tab = GitSubTab::StashesAndShelves;
                                        this.refresh_stashes_and_shelves(cx);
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
                                    .label("Fetch")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(repo) = this.repo(cx) {
                                            match repo.fetch(None) {
                                                Ok(_) => {
                                                    this.banner = Some("Fetch completed".into());
                                                    this.refresh_all(cx);
                                                }
                                                Err(e) => {
                                                    this.banner = Some(format!("{e}"));
                                                    cx.notify();
                                                }
                                            }
                                        }
                                    })),
                            )
                            .child(
                                Button::new("git-pull")
                                    .xsmall()
                                    .ghost()
                                    .label("Pull")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(repo) = this.repo(cx) {
                                            match repo.pull(false) {
                                                Ok(_) => {
                                                    this.banner = Some("Pull completed".into());
                                                    this.refresh_all(cx);
                                                }
                                                Err(e) => {
                                                    this.banner = Some(format!("{e}"));
                                                    cx.notify();
                                                }
                                            }
                                        }
                                    })),
                            )
                            .child(
                                Button::new("git-push")
                                    .xsmall()
                                    .ghost()
                                    .label("Push")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(repo) = this.repo(cx) {
                                            match repo.push(None) {
                                                Ok(_) => {
                                                    this.banner = Some("Push completed".into());
                                                    this.refresh_all(cx);
                                                }
                                                Err(e) => {
                                                    this.banner = Some(format!("{e}"));
                                                    cx.notify();
                                                }
                                            }
                                        }
                                    })),
                            )
                            .child(
                                Button::new("git-refresh")
                                    .xsmall()
                                    .ghost()
                                    .label("↻")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_all(cx);
                                    })),
                            ),
                    ),
            )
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
                GitSubTab::Review => self.render_review_tab(cx),
                GitSubTab::StashesAndShelves => self.render_stashes_tab(cx),
            })
    }
}
