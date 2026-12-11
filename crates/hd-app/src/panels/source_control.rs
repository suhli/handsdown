use crate::perf_log::PerfSpan;
use crate::state::{DiffTabSource, GitViewKind, WorkbenchEvent, WorkbenchModel};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_git::{GitRepo, RepoStatus, StashEntry};
use std::path::PathBuf;

#[derive(Debug, Clone)]
enum PendingScDestructive {
    DiscardFile(String),
    DropStash(String),
}

/// VS Code-style Source Control sidebar panel:
/// - Commit message input, Commit / Commit & Push / Amend
/// - Collapsible Staged Changes & Changes lists (click to open Diff tab in Editor, +/- Stage/Unstage, Discard, Open File)
/// - Collapsible Stashes section with Stash creation + Stash list (click to inspect Stash Diff tab in Editor, Apply / Pop / Drop)
pub struct SourceControlPanel {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    is_valid_repo: bool,
    repo_root: Option<PathBuf>,
    status: RepoStatus,
    stashes: Vec<StashEntry>,
    commit_msg_input: Entity<InputState>,
    stash_msg_input: Entity<InputState>,
    amend: bool,
    include_untracked_stash: bool,
    staged_open: bool,
    changes_open: bool,
    stashes_open: bool,
    selected_key: Option<String>,
    pending_confirm: Option<PendingScDestructive>,
    banner: Option<String>,
    loading: bool,
    generation: u64,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for SourceControlPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SourceControlPanel {
    pub fn new(
        workbench: Entity<WorkbenchModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let commit_msg_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Message (Enter to commit)..."));
        let stash_msg_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Stash message (optional)..."));

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&workbench, |this, _, ev, cx| match ev {
            WorkbenchEvent::WorkspaceChanged => {
                this.on_workspace_changed(cx);
            }
            WorkbenchEvent::GitRefreshRequested => {
                this.refresh(cx);
            }
            WorkbenchEvent::FsChanged(batch) => {
                if batch.git_state_changed || !batch.modified_paths.is_empty() {
                    this.refresh(cx);
                }
            }
            _ => {}
        }));

        subs.push(cx.subscribe_in(&commit_msg_input, window, |this, _, ev, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.perform_commit(false, window, cx);
            }
        }));

        subs.push(cx.subscribe_in(&stash_msg_input, window, |this, _, ev, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.perform_stash_push(window, cx);
            }
        }));

        Self {
            workbench,
            focus_handle,
            is_valid_repo: false,
            repo_root: None,
            status: RepoStatus::default(),
            stashes: Vec::new(),
            commit_msg_input,
            stash_msg_input,
            amend: false,
            include_untracked_stash: true,
            staged_open: true,
            changes_open: true,
            stashes_open: true,
            selected_key: None,
            pending_confirm: None,
            banner: None,
            loading: false,
            generation: 0,
            _subscriptions: subs,
        }
    }

    pub fn total_changes(&self) -> usize {
        if !self.is_valid_repo {
            0
        } else {
            self.status.files.len()
        }
    }

    fn repo(&self, cx: &App) -> Option<GitRepo> {
        self.workbench.read(cx).primary_git_repo()
    }

    fn on_workspace_changed(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        self.is_valid_repo = false;
        self.repo_root = None;
        self.status = RepoStatus::default();
        self.stashes.clear();
        self.selected_key = None;
        self.pending_confirm = None;
        self.banner = None;
        self.refresh(cx);
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else {
            self.is_valid_repo = false;
            self.repo_root = None;
            self.status = RepoStatus::default();
            self.stashes.clear();
            self.loading = false;
            cx.notify();
            return;
        };
        let root = repo.root().to_path_buf();
        let epoch = self.generation;
        self.loading = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("sc.refresh", root.display().to_string());
                    if !repo.is_valid_repo() {
                        return Ok::<_, anyhow::Error>(None);
                    }
                    let st = repo.status()?;
                    let stashes = repo.list_stashes().unwrap_or_default();
                    Ok(Some((root, st, stashes)))
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.generation != epoch {
                    return;
                }
                this.loading = false;
                match res {
                    Ok(Some((root, st, stashes))) => {
                        this.is_valid_repo = true;
                        this.repo_root = Some(root);
                        this.status = st;
                        this.stashes = stashes;
                    }
                    Ok(None) => {
                        this.is_valid_repo = false;
                        this.repo_root = None;
                        this.status = RepoStatus::default();
                        this.stashes.clear();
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

    fn run_git_op<F>(&mut self, op: &'static str, work: F, cx: &mut Context<Self>)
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
                        this.banner = if msg.is_empty() { None } else { Some(msg.clone()) };
                        this.workbench.update(cx, |wb, cx| {
                            if !msg.is_empty() {
                                wb.set_status(msg, cx);
                            }
                            cx.emit(WorkbenchEvent::GitRefreshRequested);
                        });
                    }
                    Err(err) => {
                        let msg = format!("{err}");
                        this.banner = Some(msg.clone());
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status(msg, cx);
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn perform_commit(&mut self, push_after: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let msg = self.commit_msg_input.read(cx).value().to_string();
        if msg.trim().is_empty() {
            self.banner = Some("Please enter a commit message".into());
            cx.notify();
            return;
        }
        let amend = self.amend;
        let epoch = self.generation;
        let commit_input = self.commit_msg_input.clone();
        self.banner = Some(if push_after {
            "Committing & pushing…".into()
        } else {
            "Committing…".into()
        });
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("sc.commit", if push_after { "push" } else { "local" });
                    repo.commit(&msg, amend, push_after)
                })
                .await;

            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != epoch {
                    return;
                }
                match res {
                    Ok(res) => {
                        let summary = format!(
                            "Committed {}{}",
                            res.oid.unwrap_or_default(),
                            if res.pushed { " & pushed" } else { "" }
                        );
                        this.banner = Some(summary.clone());
                        commit_input.update(cx, |inp, cx| {
                            inp.set_value("", window, cx);
                        });
                        this.amend = false;
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status(summary, cx);
                            cx.emit(WorkbenchEvent::GitRefreshRequested);
                        });
                    }
                    Err(err) => {
                        let err_msg = format!("{err}");
                        this.banner = Some(err_msg.clone());
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status(err_msg, cx);
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn perform_stash_push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.repo(cx) else { return };
        let typed = self.stash_msg_input.read(cx).value().trim().to_string();
        let message = if typed.is_empty() { None } else { Some(typed) };
        let include_untracked = self.include_untracked_stash;
        let epoch = self.generation;
        let stash_input = self.stash_msg_input.clone();
        self.banner = Some("Creating stash…".into());
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("sc.stash_push", repo.root().display().to_string());
                    repo.stash_push(message.as_deref(), include_untracked)
                })
                .await;

            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != epoch {
                    return;
                }
                match res {
                    Ok(out) => {
                        let summary = out
                            .lines()
                            .next()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Created stash")
                            .to_string();
                        this.banner = Some(summary.clone());
                        stash_input.update(cx, |inp, cx| {
                            inp.set_value("", window, cx);
                        });
                        this.stashes_open = true;
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status(summary, cx);
                            cx.emit(WorkbenchEvent::GitRefreshRequested);
                        });
                    }
                    Err(err) => {
                        let msg = format!("Stash failed: {err}");
                        this.banner = Some(msg.clone());
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status(msg, cx);
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn execute_confirmed_destructive(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_confirm.take() else {
            return;
        };
        match pending {
            PendingScDestructive::DiscardFile(path) => {
                self.run_git_op(
                    "sc.discard",
                    move |repo| {
                        repo.revert_worktree_files(&[path.as_str()])?;
                        Ok(format!("Discarded changes in {path}"))
                    },
                    cx,
                );
            }
            PendingScDestructive::DropStash(reference) => {
                self.run_git_op(
                    "sc.stash_drop",
                    move |repo| {
                        repo.stash_drop(&reference)?;
                        Ok(format!("Dropped {reference}"))
                    },
                    cx,
                );
            }
        }
    }

    fn open_file_diff(&mut self, rel_path: String, staged: bool, cx: &mut Context<Self>) {
        let Some(root) = self.repo_root.clone() else {
            return;
        };
        let key = format!("{}:{rel_path}", if staged { "st" } else { "un" });
        self.selected_key = Some(key);
        let (source, rev, rev_label) = if staged {
            (DiffTabSource::Staged, "INDEX".to_string(), "Staged".to_string())
        } else {
            (
                DiffTabSource::Unstaged,
                "WORKTREE".to_string(),
                "Working Tree".to_string(),
            )
        };
        self.workbench.update(cx, |wb, cx| {
            wb.open_diff_tab(root, Some(rel_path), false, rev, rev_label, source, cx);
        });
        cx.notify();
    }

    fn open_stash_diff(&mut self, entry: &StashEntry, cx: &mut Context<Self>) {
        let Some(root) = self.repo_root.clone() else {
            return;
        };
        self.selected_key = Some(format!("stash:{}", entry.reference));
        let reference = entry.reference.clone();
        let label = if entry.message.is_empty() {
            reference.clone()
        } else {
            entry.message.clone()
        };
        self.workbench.update(cx, |wb, cx| {
            wb.open_diff_tab(
                root,
                None,
                true,
                reference,
                label,
                DiffTabSource::Stash,
                cx,
            );
        });
        cx.notify();
    }

    fn split_file_path(path: &str) -> (String, String) {
        if let Some((dir, file)) = path.rsplit_once('/') {
            (file.to_string(), dir.to_string())
        } else {
            (path.to_string(), String::new())
        }
    }

    fn branch_summary(&self) -> String {
        let mut s = self.status.branch.clone().unwrap_or_else(|| {
            if self.status.detached {
                "HEAD (detached)".into()
            } else {
                "HEAD".into()
            }
        });
        if self.status.ahead > 0 || self.status.behind > 0 {
            s.push_str(&format!(" ↑{} ↓{}", self.status.ahead, self.status.behind));
        }
        s
    }
}

impl Render for SourceControlPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let staged: Vec<_> = self.status.staged_files().into_iter().cloned().collect();
        let unstaged: Vec<_> = self.status.unstaged_files().into_iter().cloned().collect();
        let stashes = self.stashes.clone();
        let staged_count = staged.len();
        let unstaged_count = unstaged.len();
        let stash_count = stashes.len();
        let confirm_destructive = self.workbench.read(cx).config.git.confirm_destructive;
        let active_ws_id = self.workbench.read(cx).registry.active_workspace_id;
        let repo_name = self
            .repo_root
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .unwrap_or_default();

        let header = h_flex()
            .px_2()
            .py_1()
            .justify_between()
            .items_center()
            .bg(theme.tab_bar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .overflow_hidden()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child({
                                let ws_name = self
                                    .workbench
                                    .read(cx)
                                    .active_workspace()
                                    .map(|w| w.name.clone());
                                match ws_name {
                                    Some(name) => format!("SOURCE CONTROL · {name}"),
                                    None => "SOURCE CONTROL".into(),
                                }
                            }),
                    )
                    .when(self.is_valid_repo, |h| {
                        h.child(
                            div()
                                .px_1()
                                .rounded_sm()
                                .bg(theme.secondary)
                                .text_xs()
                                .text_color(theme.info)
                                .truncate()
                                .child(format!("⎇ {}", self.branch_summary())),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap(px(2.0))
                    .items_center()
                    .child(
                        Button::new("sc-refresh")
                            .xsmall()
                            .ghost()
                            .cursor_pointer()
                            .label("↻")
                            .tooltip("Refresh Status & Stashes")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.refresh(cx);
                            })),
                    )
                    .when(self.is_valid_repo, |h| {
                        h.child(
                            Button::new("sc-fetch")
                                .xsmall()
                                .ghost()
                                .cursor_pointer()
                                .label("⤓")
                                .tooltip("Fetch All")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_git_op(
                                        "sc.fetch",
                                        |repo| {
                                            repo.fetch(None)?;
                                            Ok("Fetch completed".into())
                                        },
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("sc-pull")
                                .xsmall()
                                .ghost()
                                .cursor_pointer()
                                .label("↓")
                                .tooltip("Pull")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_git_op(
                                        "sc.pull",
                                        |repo| {
                                            repo.pull(false)?;
                                            Ok("Pull completed".into())
                                        },
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("sc-push")
                                .xsmall()
                                .ghost()
                                .cursor_pointer()
                                .label("↑")
                                .tooltip("Push")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_git_op(
                                        "sc.push",
                                        |repo| {
                                            repo.push(None)?;
                                            Ok("Push completed".into())
                                        },
                                        cx,
                                    );
                                })),
                        )
                        .when_some(active_ws_id, |h, ws_id| {
                            h.child(
                                Button::new("sc-graph")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(IconName::GitBranch)
                                    .tooltip("Open Full Git Log / Graph Tab")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.workbench.update(cx, |wb, cx| {
                                            wb.open_git_view_tab(
                                                ws_id,
                                                GitViewKind::LogGraph,
                                                cx,
                                            );
                                        });
                                    })),
                            )
                        })
                    }),
            );

        if !self.is_valid_repo {
            return v_flex()
                .size_full()
                .track_focus(&self.focus_handle)
                .bg(theme.sidebar)
                .text_color(theme.foreground)
                .child(header)
                .child(
                    v_flex()
                        .flex_1()
                        .p_3()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(if self.loading {
                                    "Checking Git repository…"
                                } else {
                                    "The active workspace is not a Git repository."
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("Select a Git directory workspace in the Workspace Explorer to stage, commit, and manage stashes."),
                        ),
                );
        }

        let commit_label = if staged_count > 0 {
            format!("Commit ({staged_count})")
        } else {
            "Commit".to_string()
        };

        let staged_arrow = if self.staged_open { "▾" } else { "▸" };
        let changes_arrow = if self.changes_open { "▾" } else { "▸" };
        let stashes_arrow = if self.stashes_open { "▾" } else { "▸" };
        let list_active = theme.list_active;
        let muted = theme.muted_foreground;
        let success = theme.success;
        let warning = theme.warning;
        let info = theme.info;
        let danger = theme.danger;
        let border = theme.border;
        let secondary = theme.secondary;

        v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .bg(theme.sidebar)
            .text_color(theme.foreground)
            .child(header)
            .when(!repo_name.is_empty(), |v| {
                v.child(
                    h_flex()
                        .px_2()
                        .py(px(3.0))
                        .justify_between()
                        .items_center()
                        .border_b_1()
                        .border_color(border.opacity(0.6))
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .overflow_hidden()
                                .child(Icon::new(IconName::Folder).xsmall().text_color(muted))
                                .child(div().text_xs().text_color(muted).truncate().child(repo_name)),
                        )
                        .when(self.loading, |h| {
                            h.child(div().text_xs().text_color(muted).child("Syncing…"))
                        }),
                )
            })
            .child(
                // VS Code-style top Commit Box
                v_flex()
                    .p_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(border)
                    .child(Input::new(&self.commit_msg_input).small())
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new("sc-commit")
                                    .xsmall()
                                    .primary()
                                    .cursor_pointer()
                                    .label(commit_label)
                                    .tooltip("Commit staged changes")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.perform_commit(false, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("sc-commit-push")
                                    .xsmall()
                                    .outline()
                                    .cursor_pointer()
                                    .label("Commit & Push")
                                    .tooltip("Commit staged changes and push")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.perform_commit(true, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("sc-amend")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label(if self.amend { "[Amend]" } else { "Amend" })
                                    .tooltip("Toggle --amend on next commit")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.amend = !this.amend;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .when_some(self.pending_confirm.clone(), |v, pending| {
                let prompt = match pending {
                    PendingScDestructive::DiscardFile(p) => {
                        format!("Discard working tree changes in {p}?")
                    }
                    PendingScDestructive::DropStash(r) => {
                        format!("Permanently drop {r}?")
                    }
                };
                v.child(
                    v_flex()
                        .px_2()
                        .py_1()
                        .gap_1()
                        .bg(danger.opacity(0.14))
                        .border_b_1()
                        .border_color(danger)
                        .child(div().text_xs().child(prompt))
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("sc-confirm-yes")
                                        .xsmall()
                                        .danger()
                                        .cursor_pointer()
                                        .label("Confirm")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.execute_confirmed_destructive(cx);
                                        })),
                                )
                                .child(
                                    Button::new("sc-confirm-no")
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pending_confirm = None;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
            .when_some(self.banner.clone(), |v, msg| {
                v.child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .justify_between()
                        .items_center()
                        .gap_1()
                        .bg(secondary.opacity(0.8))
                        .border_b_1()
                        .border_color(border)
                        .child(div().flex_1().text_xs().truncate().child(msg))
                        .child(
                            Button::new("sc-banner-x")
                                .xsmall()
                                .ghost()
                                .cursor_pointer()
                                .label("×")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.banner = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                // Scrollable collapsible sections: Staged Changes, Changes, Stashes
                div()
                    .flex_1()
                    .size_full()
                    .overflow_y_scrollbar()
                    .id("sc-scroll")
                    .child(
                        // --- Section 1: Staged Changes ---
                        v_flex()
                            .border_b_1()
                            .border_color(border.opacity(0.6))
                            .child(
                                h_flex()
                                    .id("sc-hdr-staged")
                                    .px_2()
                                    .py_1()
                                    .justify_between()
                                    .items_center()
                                    .bg(secondary.opacity(0.45))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.staged_open = !this.staged_open;
                                        cx.notify();
                                    }))
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(format!(
                                                        "{staged_arrow} Staged Changes"
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .px_1()
                                                    .rounded_sm()
                                                    .bg(if staged_count > 0 {
                                                        success.opacity(0.2)
                                                    } else {
                                                        secondary
                                                    })
                                                    .text_xs()
                                                    .text_color(if staged_count > 0 {
                                                        success
                                                    } else {
                                                        muted
                                                    })
                                                    .child(staged_count.to_string()),
                                            ),
                                    )
                                    .when(staged_count > 0, |h| {
                                        h.child(
                                            Button::new("sc-unstage-all")
                                                .xsmall()
                                                .ghost()
                                                .cursor_pointer()
                                                .label("−")
                                                .tooltip("Unstage All Changes")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.run_git_op(
                                                        "sc.unstage_all",
                                                        |repo| {
                                                            repo.unstage_all()?;
                                                            Ok("Unstaged all changes".into())
                                                        },
                                                        cx,
                                                    );
                                                })),
                                        )
                                    }),
                            )
                            .when(self.staged_open, |v| {
                                if staged.is_empty() {
                                    v.child(
                                        div()
                                            .px_3()
                                            .py_1()
                                            .text_xs()
                                            .text_color(muted)
                                            .child("No staged changes"),
                                    )
                                } else {
                                    v.children(staged.into_iter().enumerate().map(|(ix, f)| {
                                        let key = format!("st:{}", f.path);
                                        let is_sel = self.selected_key.as_deref() == Some(key.as_str());
                                        let (fname, dir) = Self::split_file_path(&f.path);
                                        let p_diff = f.path.clone();
                                        let p_open = self.repo_root.as_ref().map(|r| r.join(&f.path));
                                        let p_un = f.path.clone();

                                        h_flex()
                                            .id(("sc-st", ix))
                                            .px_2()
                                            .py(px(2.0))
                                            .justify_between()
                                            .items_center()
                                            .cursor_pointer()
                                            .bg(if is_sel {
                                                list_active
                                            } else {
                                                transparent_black()
                                            })
                                            .hover(move |s| s.bg(list_active))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.open_file_diff(p_diff.clone(), true, cx);
                                            }))
                                            .child(
                                                h_flex()
                                                    .flex_1()
                                                    .gap_1()
                                                    .items_center()
                                                    .overflow_hidden()
                                                    .child(
                                                        div()
                                                            .w(px(14.0))
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(success)
                                                            .child(f.index_status.badge()),
                                                    )
                                                    .child(div().text_xs().truncate().child(fname))
                                                    .when(!dir.is_empty(), |h| {
                                                        h.child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(muted)
                                                                .truncate()
                                                                .child(dir),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap(px(2.0))
                                                    .items_center()
                                                    .when_some(
                                                        p_open.filter(|p| p.is_file()),
                                                        |h, full| {
                                                            h.child(
                                                                Button::new(("sc-st-open", ix))
                                                                    .xsmall()
                                                                    .ghost()
                                                                    .cursor_pointer()
                                                                    .label("↗")
                                                                    .tooltip("Open File")
                                                                    .on_click(cx.listener(
                                                                        move |this, _, _, cx| {
                                                                            cx.stop_propagation();
                                                                            let p = full.clone();
                                                                            this.workbench.update(
                                                                                cx,
                                                                                |wb, cx| {
                                                                                    wb.open_file(
                                                                                        p, None, cx,
                                                                                    );
                                                                                },
                                                                            );
                                                                        },
                                                                    )),
                                                            )
                                                        },
                                                    )
                                                    .child(
                                                        Button::new(("sc-unstage", ix))
                                                            .xsmall()
                                                            .ghost()
                                                            .cursor_pointer()
                                                            .label("−")
                                                            .tooltip("Unstage File")
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    let p = p_un.clone();
                                                                    this.run_git_op(
                                                                        "sc.unstage",
                                                                        move |repo| {
                                                                            repo.unstage_files(&[
                                                                                p.as_str(),
                                                                            ])?;
                                                                            Ok(String::new())
                                                                        },
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    ),
                                            )
                                    }))
                                }
                            }),
                    )
                    .child(
                        // --- Section 2: Changes (Unstaged / Untracked) ---
                        v_flex()
                            .border_b_1()
                            .border_color(border.opacity(0.6))
                            .child(
                                h_flex()
                                    .id("sc-hdr-changes")
                                    .px_2()
                                    .py_1()
                                    .justify_between()
                                    .items_center()
                                    .bg(secondary.opacity(0.45))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.changes_open = !this.changes_open;
                                        cx.notify();
                                    }))
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(format!("{changes_arrow} Changes")),
                                            )
                                            .child(
                                                div()
                                                    .px_1()
                                                    .rounded_sm()
                                                    .bg(if unstaged_count > 0 {
                                                        warning.opacity(0.2)
                                                    } else {
                                                        secondary
                                                    })
                                                    .text_xs()
                                                    .text_color(if unstaged_count > 0 {
                                                        warning
                                                    } else {
                                                        muted
                                                    })
                                                    .child(unstaged_count.to_string()),
                                            ),
                                    )
                                    .when(unstaged_count > 0 || staged_count > 0, |h| {
                                        h.child(
                                            h_flex()
                                                .gap(px(2.0))
                                                .items_center()
                                                .child(
                                                    Button::new("sc-quick-stash")
                                                        .xsmall()
                                                        .ghost()
                                                        .cursor_pointer()
                                                        .label("Stash")
                                                        .tooltip("Stash current changes")
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                cx.stop_propagation();
                                                                this.perform_stash_push(window, cx);
                                                            },
                                                        )),
                                                )
                                                .when(unstaged_count > 0, |h| {
                                                    h.child(
                                                        Button::new("sc-stage-all")
                                                            .xsmall()
                                                            .ghost()
                                                            .cursor_pointer()
                                                            .label("+")
                                                            .tooltip("Stage All Changes")
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    this.run_git_op(
                                                                        "sc.stage_all",
                                                                        |repo| {
                                                                            repo.stage_all()?;
                                                                            Ok("Staged all changes"
                                                                                .into())
                                                                        },
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                }),
                                        )
                                    }),
                            )
                            .when(self.changes_open, |v| {
                                if unstaged.is_empty() {
                                    v.child(
                                        div()
                                            .px_3()
                                            .py_1()
                                            .text_xs()
                                            .text_color(muted)
                                            .child("Working tree clean"),
                                    )
                                } else {
                                    v.children(unstaged.into_iter().enumerate().map(|(ix, f)| {
                                        let key = format!("un:{}", f.path);
                                        let is_sel = self.selected_key.as_deref() == Some(key.as_str());
                                        let (fname, dir) = Self::split_file_path(&f.path);
                                        let p_diff = f.path.clone();
                                        let p_open = self.repo_root.as_ref().map(|r| r.join(&f.path));
                                        let p_st = f.path.clone();
                                        let p_rev = f.path.clone();
                                        let is_untracked = f.is_untracked();

                                        h_flex()
                                            .id(("sc-un", ix))
                                            .px_2()
                                            .py(px(2.0))
                                            .justify_between()
                                            .items_center()
                                            .cursor_pointer()
                                            .bg(if is_sel {
                                                list_active
                                            } else {
                                                transparent_black()
                                            })
                                            .hover(move |s| s.bg(list_active))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.open_file_diff(p_diff.clone(), false, cx);
                                            }))
                                            .child(
                                                h_flex()
                                                    .flex_1()
                                                    .gap_1()
                                                    .items_center()
                                                    .overflow_hidden()
                                                    .child(
                                                        div()
                                                            .w(px(14.0))
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(warning)
                                                            .child(f.worktree_status.badge()),
                                                    )
                                                    .child(div().text_xs().truncate().child(fname))
                                                    .when(!dir.is_empty(), |h| {
                                                        h.child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(muted)
                                                                .truncate()
                                                                .child(dir),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap(px(2.0))
                                                    .items_center()
                                                    .when_some(
                                                        p_open.filter(|p| p.is_file()),
                                                        |h, full| {
                                                            h.child(
                                                                Button::new(("sc-un-open", ix))
                                                                    .xsmall()
                                                                    .ghost()
                                                                    .cursor_pointer()
                                                                    .label("↗")
                                                                    .tooltip("Open File")
                                                                    .on_click(cx.listener(
                                                                        move |this, _, _, cx| {
                                                                            cx.stop_propagation();
                                                                            let p = full.clone();
                                                                            this.workbench.update(
                                                                                cx,
                                                                                |wb, cx| {
                                                                                    wb.open_file(
                                                                                        p, None, cx,
                                                                                    );
                                                                                },
                                                                            );
                                                                        },
                                                                    )),
                                                            )
                                                        },
                                                    )
                                                    .when(!is_untracked, |h| {
                                                        h.child(
                                                            Button::new(("sc-discard", ix))
                                                                .xsmall()
                                                                .ghost()
                                                                .cursor_pointer()
                                                                .label("↺")
                                                                .tooltip("Discard Changes")
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        cx.stop_propagation();
                                                                        if confirm_destructive {
                                                                            this.pending_confirm = Some(
                                                                                PendingScDestructive::DiscardFile(
                                                                                    p_rev.clone(),
                                                                                ),
                                                                            );
                                                                            cx.notify();
                                                                        } else {
                                                                            let p = p_rev.clone();
                                                                            this.run_git_op(
                                                                                "sc.discard",
                                                                                move |repo| {
                                                                                    repo.revert_worktree_files(
                                                                                        &[p.as_str()],
                                                                                    )?;
                                                                                    Ok(format!(
                                                                                        "Discarded {p}"
                                                                                    ))
                                                                                },
                                                                                cx,
                                                                            );
                                                                        }
                                                                    },
                                                                )),
                                                        )
                                                    })
                                                    .child(
                                                        Button::new(("sc-stage", ix))
                                                            .xsmall()
                                                            .ghost()
                                                            .cursor_pointer()
                                                            .label("+")
                                                            .tooltip("Stage File")
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    let p = p_st.clone();
                                                                    this.run_git_op(
                                                                        "sc.stage",
                                                                        move |repo| {
                                                                            repo.stage_files(&[
                                                                                p.as_str(),
                                                                            ])?;
                                                                            Ok(String::new())
                                                                        },
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    ),
                                            )
                                    }))
                                }
                            }),
                    )
                    .child(
                        // --- Section 3: Stashes (Create + List + Inspect Diff + Apply/Pop/Drop) ---
                        v_flex()
                            .child(
                                h_flex()
                                    .id("sc-hdr-stashes")
                                    .px_2()
                                    .py_1()
                                    .justify_between()
                                    .items_center()
                                    .bg(secondary.opacity(0.45))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.stashes_open = !this.stashes_open;
                                        cx.notify();
                                    }))
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(format!("{stashes_arrow} Stashes")),
                                            )
                                            .child(
                                                div()
                                                    .px_1()
                                                    .rounded_sm()
                                                    .bg(if stash_count > 0 {
                                                        info.opacity(0.2)
                                                    } else {
                                                        secondary
                                                    })
                                                    .text_xs()
                                                    .text_color(if stash_count > 0 {
                                                        info
                                                    } else {
                                                        muted
                                                    })
                                                    .child(stash_count.to_string()),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap(px(2.0))
                                            .items_center()
                                            .child(
                                                Button::new("sc-stash-u")
                                                    .xsmall()
                                                    .ghost()
                                                    .cursor_pointer()
                                                    .label(if self.include_untracked_stash {
                                                        "[+u]"
                                                    } else {
                                                        "[-u]"
                                                    })
                                                    .tooltip(if self.include_untracked_stash {
                                                        "Including untracked files when stashing (click to disable)"
                                                    } else {
                                                        "Tracked files only when stashing (click to include untracked)"
                                                    })
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.include_untracked_stash =
                                                            !this.include_untracked_stash;
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            )
                            .when(self.stashes_open, |v| {
                                v.child(
                                    h_flex()
                                        .px_2()
                                        .py_1()
                                        .gap_1()
                                        .items_center()
                                        .border_b_1()
                                        .border_color(border.opacity(0.4))
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(Input::new(&self.stash_msg_input).small()),
                                        )
                                        .child(
                                            Button::new("sc-stash-save")
                                                .xsmall()
                                                .outline()
                                                .cursor_pointer()
                                                .label("Stash")
                                                .tooltip("Stash working tree changes")
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.perform_stash_push(window, cx);
                                                })),
                                        ),
                                )
                                .when(stashes.is_empty(), |v| {
                                    v.child(
                                        div()
                                            .px_3()
                                            .py_1()
                                            .text_xs()
                                            .text_color(muted)
                                            .child("No stashes"),
                                    )
                                })
                                .children(stashes.into_iter().enumerate().map(|(ix, entry)| {
                                    let key = format!("stash:{}", entry.reference);
                                    let is_sel =
                                        self.selected_key.as_deref() == Some(key.as_str());
                                    let e_diff = entry.clone();
                                    let r_apply = entry.reference.clone();
                                    let r_pop = entry.reference.clone();
                                    let r_drop = entry.reference.clone();

                                    v_flex()
                                        .id(("sc-stash", ix))
                                        .px_2()
                                        .py_1()
                                        .gap(px(2.0))
                                        .border_b_1()
                                        .border_color(border.opacity(0.35))
                                        .cursor_pointer()
                                        .bg(if is_sel {
                                            list_active
                                        } else {
                                            transparent_black()
                                        })
                                        .hover(move |s| s.bg(list_active))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_stash_diff(&e_diff, cx);
                                        }))
                                        .child(
                                            h_flex()
                                                .gap_1()
                                                .items_center()
                                                .overflow_hidden()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(info)
                                                        .child(entry.reference.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .text_xs()
                                                        .truncate()
                                                        .child(entry.message.clone()),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_1()
                                                .justify_end()
                                                .child(
                                                    Button::new(("sc-stash-apply", ix))
                                                        .xsmall()
                                                        .ghost()
                                                        .cursor_pointer()
                                                        .label("Apply")
                                                        .tooltip("Apply stash (keep in stash list)")
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                let r = r_apply.clone();
                                                                this.run_git_op(
                                                                    "sc.stash_apply",
                                                                    move |repo| {
                                                                        repo.stash_apply(&r, false)?;
                                                                        Ok(format!("Applied {r}"))
                                                                    },
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    Button::new(("sc-stash-pop", ix))
                                                        .xsmall()
                                                        .ghost()
                                                        .cursor_pointer()
                                                        .label("Pop")
                                                        .tooltip("Pop stash (apply and remove)")
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                let r = r_pop.clone();
                                                                this.run_git_op(
                                                                    "sc.stash_pop",
                                                                    move |repo| {
                                                                        repo.stash_apply(&r, true)?;
                                                                        Ok(format!("Popped {r}"))
                                                                    },
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    Button::new(("sc-stash-drop", ix))
                                                        .xsmall()
                                                        .ghost()
                                                        .cursor_pointer()
                                                        .label("Drop")
                                                        .tooltip("Drop stash entry")
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                if confirm_destructive {
                                                                    this.pending_confirm = Some(
                                                                        PendingScDestructive::DropStash(
                                                                            r_drop.clone(),
                                                                        ),
                                                                    );
                                                                    cx.notify();
                                                                } else {
                                                                    let r = r_drop.clone();
                                                                    this.run_git_op(
                                                                        "sc.stash_drop",
                                                                        move |repo| {
                                                                            repo.stash_drop(&r)?;
                                                                            Ok(format!("Dropped {r}"))
                                                                        },
                                                                        cx,
                                                                    );
                                                                }
                                                            },
                                                        )),
                                                ),
                                        )
                                }))
                            }),
                    ),
            )
    }
}
