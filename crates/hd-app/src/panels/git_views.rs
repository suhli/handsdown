use crate::perf_log::PerfSpan;
use crate::state::{DiffTabSource, GitDiffTargetKind, WorkbenchModel};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::DiffViewMode;
use hd_git::{
    AlignedRowKind, BranchInfo, CommitDetails, DiffLineKind, FileDiff, GitRepo, GraphLayoutState,
    GraphRow, LogFilter, align_hunk_side_by_side, collapse_unchanged_rows,
};
use std::path::PathBuf;

fn diff_status_and_stats(fd: &FileDiff) -> (&'static str, usize, usize) {
    let badge = if fd.is_new_file {
        "A"
    } else if fd.is_deleted_file {
        "D"
    } else if !fd.old_path.is_empty() && fd.old_path != fd.new_path {
        "R"
    } else {
        "M"
    };
    let mut adds = 0usize;
    let mut dels = 0usize;
    for h in &fd.hunks {
        for l in &h.lines {
            match l.kind {
                DiffLineKind::Added => adds += 1,
                DiffLineKind::Removed => dels += 1,
                DiffLineKind::Context => {}
            }
        }
    }
    (badge, adds, dels)
}

fn split_rel_path(path: &str) -> (&str, &str) {
    if let Some((dir, name)) = path.rsplit_once('/') {
        (name, dir)
    } else {
        (path, "")
    }
}

fn format_commit_ts(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// Shared read-only Side-by-Side / Unified Diff renderer (with inline word-level emphasis &
/// collapsed unchanged context) used inside Editor Diff tabs, Editor History tabs, and Git panel.
pub fn render_file_diff_body(diff: &FileDiff, diff_mode: DiffViewMode, cx: &App) -> AnyElement {
    let theme = cx.theme();
    if diff.is_binary {
        return div()
            .p_4()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child("Binary file — content differs.")
            .into_any_element();
    }
    if diff.hunks.is_empty() {
        return div()
            .p_4()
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
            let hunk_body: AnyElement = match diff_mode {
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
                                                .w(px(34.0))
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
                                                .w(px(34.0))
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

/// Specifies what a `DiffTabView` compares (single file, directory, or whole repo).
#[derive(Debug, Clone)]
pub struct DiffTabRequest {
    pub repo_root: PathBuf,
    pub rel_path: Option<String>,
    pub is_dir: bool,
    pub rev: String,
    pub rev_label: String,
    pub source: DiffTabSource,
}

impl DiffTabRequest {
    pub fn display_target(&self) -> String {
        if self.source == DiffTabSource::Stash {
            return self.rev.clone();
        }
        self.rel_path
            .as_deref()
            .filter(|s| !s.is_empty() && *s != ".")
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                self.repo_root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Repository")
                    .to_string()
            })
    }

    pub fn tab_title(&self) -> String {
        if self.source == DiffTabSource::Stash {
            return format!("Stash: {}", self.rev);
        }
        let short_name = self
            .rel_path
            .as_deref()
            .filter(|s| !s.is_empty() && *s != ".")
            .and_then(|s| s.rsplit('/').next())
            .unwrap_or_else(|| {
                self.repo_root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Repo")
            });
        match self.source {
            DiffTabSource::Staged => format!("{short_name} (Staged)"),
            DiffTabSource::Unstaged => format!("{short_name} (Working Tree)"),
            _ => format!("{short_name} ↔ {}", self.rev_label),
        }
    }

    pub fn tab_key(&self) -> PathBuf {
        let p = self.rel_path.as_deref().unwrap_or(".");
        let kind = match self.source {
            DiffTabSource::WorkingVsRev => "wt",
            DiffTabSource::Commit => "commit",
            DiffTabSource::Staged => "staged",
            DiffTabSource::Unstaged => "unstaged",
            DiffTabSource::Stash => "stash",
        };
        PathBuf::from(format!(
            "diff://{}/{}/{}/{}",
            self.repo_root.display(),
            kind,
            self.rev,
            p
        ))
    }
}

/// Standalone VS Code-style Diff tab view hosted inside `EditorPanel`.
/// Supports both single-file diffs and multi-file directory diffs.
pub struct DiffTabView {
    workbench: Entity<WorkbenchModel>,
    request: DiffTabRequest,
    diff_mode: DiffViewMode,
    diffs: Vec<FileDiff>,
    selected_idx: usize,
    loading: bool,
    error: Option<String>,
}

impl DiffTabView {
    pub fn new(
        workbench: Entity<WorkbenchModel>,
        request: DiffTabRequest,
        cx: &mut Context<Self>,
    ) -> Self {
        let diff_mode = workbench.read(cx).config.git.default_diff_mode;
        let mut view = Self {
            workbench,
            request,
            diff_mode,
            diffs: Vec::new(),
            selected_idx: 0,
            loading: false,
            error: None,
        };
        view.reload(cx);
        view
    }

    pub fn summary(&self) -> String {
        format!(
            "DIFF • {} • {} file(s)",
            self.request.rev_label,
            self.diffs.len()
        )
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let wb = self.workbench.read(cx);
        let repo = GitRepo::with_backend(
            self.request.repo_root.clone(),
            wb.config.git.git_binary.clone(),
            std::sync::Arc::clone(&wb.backend),
        );
        let req = self.request.clone();
        self.loading = true;
        self.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("editor.diff_tab", req.tab_title());
                    if !repo.is_valid_repo() {
                        anyhow::bail!("Not a Git repository");
                    }
                    match req.source {
                        DiffTabSource::Commit => {
                            repo.diff_commit_path(&req.rev, req.rel_path.as_deref())
                        }
                        DiffTabSource::WorkingVsRev => {
                            repo.diff_working_path_against_rev(&req.rev, req.rel_path.as_deref())
                        }
                        DiffTabSource::Staged => {
                            repo.diff_working_tree(req.rel_path.as_deref(), true)
                        }
                        DiffTabSource::Unstaged => {
                            let diffs = repo.diff_working_tree(req.rel_path.as_deref(), false)?;
                            if !diffs.is_empty() {
                                Ok(diffs)
                            } else if let Some(ref p) = req.rel_path {
                                let full = repo.root().join(p);
                                if full.is_file() {
                                    let text = repo
                                        .backend()
                                        .read_file(&full)
                                        .ok()
                                        .and_then(|b| String::from_utf8(b).ok())
                                        .unwrap_or_default();
                                    let mut d = hd_git::compute_text_diff(p, "", &text);
                                    d.is_new_file = true;
                                    Ok(vec![d])
                                } else {
                                    Ok(Vec::new())
                                }
                            } else {
                                Ok(Vec::new())
                            }
                        }
                        DiffTabSource::Stash => repo.stash_show_diff(&req.rev),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match res {
                    Ok(list) => {
                        this.diffs = list;
                        this.selected_idx = 0;
                        this.error = None;
                    }
                    Err(err) => {
                        this.error = Some(format!("{err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for DiffTabView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let show_file_list = self.request.is_dir || self.diffs.len() > 1;
        let current_diff = self.diffs.get(self.selected_idx).cloned();
        let active_rel = current_diff
            .as_ref()
            .map(|d| d.new_path.clone())
            .or_else(|| self.request.rel_path.clone());
        let repo_root_open = self.request.repo_root.clone();
        let list_active = theme.list_active;
        let muted = theme.muted_foreground;

        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .justify_between()
                    .items_center()
                    .bg(theme.secondary.opacity(0.6))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(format!(
                                "{} ↔ {} ({} changed file{})",
                                self.request.display_target(),
                                self.request.rev_label,
                                self.diffs.len(),
                                if self.diffs.len() == 1 { "" } else { "s" }
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new("dtab-mode")
                                    .xsmall()
                                    .outline()
                                    .cursor_pointer()
                                    .label(match self.diff_mode {
                                        DiffViewMode::SideBySide => "Side-by-Side",
                                        DiffViewMode::Unified => "Unified",
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.diff_mode = match this.diff_mode {
                                            DiffViewMode::SideBySide => DiffViewMode::Unified,
                                            DiffViewMode::Unified => DiffViewMode::SideBySide,
                                        };
                                        cx.notify();
                                    })),
                            )
                            .when_some(active_rel, |h, rel| {
                                h.child(
                                    Button::new("dtab-open")
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .label("Open File")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let full = repo_root_open.join(&rel);
                                            if full.is_file() {
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.open_file(full, None, cx);
                                                });
                                            }
                                        })),
                                )
                            })
                            .child(
                                Button::new("dtab-refresh")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("↻")
                                    .tooltip("Refresh diff")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.reload(cx);
                                    })),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .size_full()
                    .overflow_hidden()
                    .when(show_file_list, |h| {
                        let sel = self.selected_idx;
                        h.child(
                            v_flex()
                                .w(px(260.0))
                                .h_full()
                                .bg(theme.sidebar)
                                .border_r_1()
                                .border_color(theme.border)
                                .child(
                                    div()
                                        .px_2()
                                        .py_1()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(muted)
                                        .border_b_1()
                                        .border_color(theme.border)
                                        .child(format!("Changed Files ({})", self.diffs.len())),
                                )
                                .child(
                                    div()
                                        .id("dtab-files-scroll")
                                        .flex_1()
                                        .overflow_y_scroll()
                                        .p_1()
                                        .children(self.diffs.iter().enumerate().map(|(ix, fd)| {
                                            let (badge, adds, dels) = diff_status_and_stats(fd);
                                            let badge_color = match badge {
                                                "A" => theme.success,
                                                "D" => theme.danger,
                                                "R" => theme.warning,
                                                _ => theme.info,
                                            };
                                            let (fname, dir) = split_rel_path(&fd.new_path);
                                            let fname = fname.to_string();
                                            let dir = dir.to_string();
                                            let full_open = self.request.repo_root.join(&fd.new_path);
                                            let is_binary = fd.is_binary;
                                            h_flex()
                                                .id(("dtab-f", ix))
                                                .px_2()
                                                .py(px(3.0))
                                                .gap_1()
                                                .justify_between()
                                                .items_center()
                                                .rounded_sm()
                                                .cursor_pointer()
                                                .bg(if ix == sel {
                                                    list_active
                                                } else {
                                                    transparent_black()
                                                })
                                                .hover(move |s| s.bg(list_active))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.selected_idx = ix;
                                                    cx.notify();
                                                }))
                                                .child(
                                                    h_flex()
                                                        .flex_1()
                                                        .gap_1()
                                                        .items_center()
                                                        .overflow_hidden()
                                                        .child(
                                                            div()
                                                                .w(px(12.0))
                                                                .text_xs()
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(badge_color)
                                                                .child(badge),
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
                                                        .gap(px(3.0))
                                                        .items_center()
                                                        .when(is_binary, |h| {
                                                            h.child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(muted)
                                                                    .child("BIN"),
                                                            )
                                                        })
                                                        .when(!is_binary && adds > 0, |h| {
                                                            h.child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(theme.success)
                                                                    .child(format!("+{adds}")),
                                                            )
                                                        })
                                                        .when(!is_binary && dels > 0, |h| {
                                                            h.child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(theme.danger)
                                                                    .child(format!("-{dels}")),
                                                            )
                                                        })
                                                        .when(full_open.is_file(), |h| {
                                                            h.child(
                                                                Button::new(("dtab-f-open", ix))
                                                                    .xsmall()
                                                                    .ghost()
                                                                    .cursor_pointer()
                                                                    .label("↗")
                                                                    .tooltip("Open file in Editor")
                                                                    .on_click(cx.listener(
                                                                        move |this, _, _, cx| {
                                                                            cx.stop_propagation();
                                                                            let p = full_open.clone();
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
                                                        }),
                                                )
                                        })),
                                ),
                        )
                    })
                    .child(
                        div()
                            .id("dtab-diff-scroll")
                            .flex_1()
                            .h_full()
                            .overflow_y_scroll()
                            .child(if self.loading {
                                div()
                                    .p_4()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Computing diff…")
                                    .into_any_element()
                            } else if let Some(ref err) = self.error {
                                div()
                                    .p_4()
                                    .text_xs()
                                    .text_color(theme.danger)
                                    .child(err.clone())
                                    .into_any_element()
                            } else if let Some(ref d) = current_diff {
                                render_file_diff_body(d, self.diff_mode, cx)
                            } else {
                                div()
                                    .p_4()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("No differences found.")
                                    .into_any_element()
                            }),
                    ),
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryPickerMode {
    RevisionGraph,
    Branches,
    Tags,
    History,
}

#[derive(Debug, Clone)]
pub struct GitHistoryTabRequest {
    pub repo_root: PathBuf,
    pub rel_path: Option<String>,
    pub is_dir: bool,
    pub initial_mode: HistoryPickerMode,
}

impl GitHistoryTabRequest {
    pub fn from_diff_target(
        repo_root: PathBuf,
        rel_path: Option<String>,
        is_dir: bool,
        target: GitDiffTargetKind,
    ) -> Self {
        let initial_mode = match target {
            GitDiffTargetKind::Head | GitDiffTargetKind::RevisionGraph => {
                HistoryPickerMode::RevisionGraph
            }
            GitDiffTargetKind::Branch => HistoryPickerMode::Branches,
            GitDiffTargetKind::Tag => HistoryPickerMode::Tags,
        };
        Self {
            repo_root,
            rel_path,
            is_dir,
            initial_mode,
        }
    }

    pub fn display_target(&self) -> String {
        self.rel_path
            .as_deref()
            .filter(|s| !s.is_empty() && *s != ".")
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                self.repo_root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Repository")
                    .to_string()
            })
    }

    pub fn tab_title(&self) -> String {
        let short_name = self
            .rel_path
            .as_deref()
            .filter(|s| !s.is_empty() && *s != ".")
            .and_then(|s| s.rsplit('/').next())
            .unwrap_or_else(|| {
                self.repo_root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Repo")
            });
        match self.initial_mode {
            HistoryPickerMode::History => format!("History: {short_name}"),
            _ => format!("Diff: {short_name}"),
        }
    }

    pub fn tab_key(&self) -> PathBuf {
        let p = self.rel_path.as_deref().unwrap_or(".");
        let kind = match self.initial_mode {
            HistoryPickerMode::History => "history",
            _ => "compare",
        };
        PathBuf::from(format!(
            "githistory://{}/{}/{}",
            self.repo_root.display(),
            kind,
            p
        ))
    }
}

/// Standalone VS Code-style Git History & Graph Revision Compare tab hosted inside `EditorPanel`.
/// Works uniformly for a File, a SubFolder, or an entire Directory Workspace!
pub struct GitHistoryTabView {
    workbench: Entity<WorkbenchModel>,
    request: GitHistoryTabRequest,
    mode: HistoryPickerMode,
    target_only_graph: bool,
    diff_mode: DiffViewMode,
    branches: Vec<BranchInfo>,
    tags: Vec<String>,
    graph_state: GraphLayoutState,
    graph_rows: Vec<GraphRow>,
    loading_graph: bool,
    selected_rev: Option<String>,
    selected_label: Option<String>,
    selected_commit_own: bool,
    selected_commit_details: Option<CommitDetails>,
    diffs: Vec<FileDiff>,
    selected_diff_idx: usize,
    loading_diff: bool,
    error: Option<String>,
}

impl GitHistoryTabView {
    pub fn new(
        workbench: Entity<WorkbenchModel>,
        request: GitHistoryTabRequest,
        cx: &mut Context<Self>,
    ) -> Self {
        let diff_mode = workbench.read(cx).config.git.default_diff_mode;
        let mode = request.initial_mode;
        let target_only_graph = mode == HistoryPickerMode::History;
        let mut view = Self {
            workbench,
            request,
            mode,
            target_only_graph,
            diff_mode,
            branches: Vec::new(),
            tags: Vec::new(),
            graph_state: GraphLayoutState::new(),
            graph_rows: Vec::new(),
            loading_graph: false,
            selected_rev: None,
            selected_label: None,
            selected_commit_own: mode == HistoryPickerMode::History,
            selected_commit_details: None,
            diffs: Vec::new(),
            selected_diff_idx: 0,
            loading_diff: false,
            error: None,
        };
        view.load_refs(cx);
        if matches!(
            mode,
            HistoryPickerMode::RevisionGraph | HistoryPickerMode::History
        ) {
            view.reload_graph(cx);
        }
        view
    }

    pub fn summary(&self) -> String {
        format!(
            "GIT {} • {} commits",
            self.request.display_target(),
            self.graph_rows.len()
        )
    }

    fn make_repo(&self, cx: &App) -> GitRepo {
        let wb = self.workbench.read(cx);
        GitRepo::with_backend(
            self.request.repo_root.clone(),
            wb.config.git.git_binary.clone(),
            std::sync::Arc::clone(&wb.backend),
        )
    }

    fn load_refs(&mut self, cx: &mut Context<Self>) {
        let repo = self.make_repo(cx);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("editor.history_refs", repo.root().display().to_string());
                    if !repo.is_valid_repo() {
                        return (Vec::new(), Vec::new());
                    }
                    (
                        repo.list_branches().unwrap_or_default(),
                        repo.list_tags().unwrap_or_default(),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.branches = res.0;
                this.tags = res.1;
                cx.notify();
            });
        })
        .detach();
    }

    fn reload_graph(&mut self, cx: &mut Context<Self>) {
        self.graph_state = GraphLayoutState::new();
        self.graph_rows.clear();
        self.loading_graph = false;
        self.load_more_graph(cx);
    }

    fn load_more_graph(&mut self, cx: &mut Context<Self>) {
        if self.loading_graph {
            return;
        }
        let repo = self.make_repo(cx);
        let skip = self.graph_rows.len();
        let page_size = self.workbench.read(cx).config.git.log_page_size;
        let path_filter = if self.mode == HistoryPickerMode::History || self.target_only_graph {
            self.request
                .rel_path
                .clone()
                .filter(|p| !p.is_empty() && p != ".")
        } else {
            None
        };
        let mut gstate = self.graph_state.clone();
        self.loading_graph = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg(
                        "editor.history_graph_page",
                        format!("skip={skip} path={:?}", path_filter),
                    );
                    if !repo.is_valid_repo() {
                        anyhow::bail!("Not a Git repository");
                    }
                    let filter = LogFilter {
                        path: path_filter,
                        ..Default::default()
                    };
                    let rows = repo.fetch_log_page(&filter, skip, page_size, &mut gstate)?;
                    Ok::<_, anyhow::Error>((rows, gstate))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading_graph = false;
                match res {
                    Ok((rows, next_state)) => {
                        let auto_first = this.graph_rows.is_empty()
                            && this.mode == HistoryPickerMode::History
                            && !rows.is_empty();
                        let first_info = if auto_first {
                            Some((
                                rows[0].commit.oid.clone(),
                                format!("{} ({})", rows[0].commit.short_oid, rows[0].commit.subject),
                            ))
                        } else {
                            None
                        };
                        this.graph_rows.extend(rows);
                        this.graph_state = next_state;
                        this.error = None;
                        if let Some((oid, lbl)) = first_info {
                            this.select_revision(oid, lbl, true, cx);
                        }
                    }
                    Err(err) => {
                        this.error = Some(format!("{err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_revision(
        &mut self,
        rev: String,
        label: String,
        commit_own_diff: bool,
        cx: &mut Context<Self>,
    ) {
        let repo = self.make_repo(cx);
        let rel_path = self.request.rel_path.clone();
        self.selected_rev = Some(rev.clone());
        self.selected_label = Some(label);
        self.selected_commit_own = commit_own_diff;
        self.selected_commit_details = None;
        self.loading_diff = true;
        self.diffs.clear();
        self.selected_diff_idx = 0;
        self.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("editor.history_diff", format!("{rev}:{:?}", rel_path));
                    let details = if commit_own_diff {
                        repo.commit_details(&rev).ok()
                    } else {
                        None
                    };
                    let diffs = if commit_own_diff {
                        repo.diff_commit_path(&rev, rel_path.as_deref())?
                    } else {
                        repo.diff_working_path_against_rev(&rev, rel_path.as_deref())?
                    };
                    Ok::<_, anyhow::Error>((diffs, details))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading_diff = false;
                match res {
                    Ok((list, details)) => {
                        this.diffs = list;
                        this.selected_commit_details = details;
                        this.selected_diff_idx = 0;
                    }
                    Err(err) => {
                        this.error = Some(format!("{err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for GitHistoryTabView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let lane_colors = [
            theme.primary,
            theme.info,
            theme.success,
            theme.warning,
            theme.danger,
        ];
        let list_active = theme.list_active;
        let muted = theme.muted_foreground;
        let primary = theme.primary;
        let primary_bg = theme.primary.opacity(0.2);
        let is_history = self.mode == HistoryPickerMode::History;
        let show_multi_files = self.request.is_dir || self.diffs.len() > 1;
        let current_diff = self.diffs.get(self.selected_diff_idx).cloned();

        let picker_body: AnyElement = match self.mode {
            HistoryPickerMode::RevisionGraph | HistoryPickerMode::History => v_flex()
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
                                .when(!is_history, |h| {
                                    h.child(
                                        Button::new("htab-target-only")
                                            .xsmall()
                                            .outline()
                                            .cursor_pointer()
                                            .label(if self.target_only_graph {
                                                "[Target Only]"
                                            } else {
                                                "All Commits"
                                            })
                                            .tooltip("Toggle between full repo graph and commits touching this file/folder")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.target_only_graph = !this.target_only_graph;
                                                this.reload_graph(cx);
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("htab-more")
                                        .xsmall()
                                        .outline()
                                        .cursor_pointer()
                                        .label(if self.loading_graph {
                                            "Loading…"
                                        } else {
                                            "Load More"
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.load_more_graph(cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(format!("{} commits", self.graph_rows.len())),
                        ),
                )
                .child(
                    uniform_list(
                        "editor-history-graph-list",
                        self.graph_rows.len(),
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            let sel_rev = this.selected_rev.clone();
                            let history_mode = this.mode == HistoryPickerMode::History;
                            range
                                .map(|ri| {
                                    let row = &this.graph_rows[ri];
                                    let oid = row.commit.oid.clone();
                                    let oid_wt = row.commit.oid.clone();
                                    let label =
                                        format!("{} ({})", row.commit.short_oid, row.commit.subject);
                                    let label_wt = format!("WT vs {}", row.commit.short_oid);
                                    let is_sel = sel_rev.as_deref() == Some(oid.as_str());
                                    let lane = row.lane;
                                    let color = lane_colors[row.color_idx % lane_colors.len()];
                                    let edges = row.edges.clone();
                                    let lane_width =
                                        ((row.lane_count.max(1) + 1) * 14).min(110) as f32;

                                    h_flex()
                                        .id(("htab-gr", ri))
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
                                            this.select_revision(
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
                                                .text_color(muted)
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
                                                Button::new(("htab-vswt", ri))
                                                    .xsmall()
                                                    .ghost()
                                                    .cursor_pointer()
                                                    .label("vs WT")
                                                    .tooltip("Diff Working Tree against this revision")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.select_revision(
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
            HistoryPickerMode::Branches => div()
                .id("htab-br-scroll")
                .flex_1()
                .overflow_y_scroll()
                .p_1()
                .children(self.branches.iter().enumerate().map(|(bi, b)| {
                    let bname = b.name.clone();
                    let label = format!("branch:{bname}");
                    let is_sel = self.selected_rev.as_deref() == Some(bname.as_str());
                    h_flex()
                        .id(("htab-br", bi))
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
                            this.select_revision(bname.clone(), label.clone(), false, cx);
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
                                .text_color(muted)
                                .child(if b.is_remote { "remote" } else { "local" }),
                        )
                }))
                .into_any_element(),
            HistoryPickerMode::Tags => div()
                .id("htab-tag-scroll")
                .flex_1()
                .overflow_y_scroll()
                .p_1()
                .when(self.tags.is_empty(), |d| {
                    d.child(
                        div()
                            .p_2()
                            .text_xs()
                            .text_color(muted)
                            .child("No tags found in this repository."),
                    )
                })
                .children(self.tags.iter().enumerate().map(|(ti, tag)| {
                    let tname = tag.clone();
                    let label = format!("tag:{tname}");
                    let is_sel = self.selected_rev.as_deref() == Some(tname.as_str());
                    h_flex()
                        .id(("htab-tag", ti))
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
                            this.select_revision(tname.clone(), label.clone(), false, cx);
                        }))
                        .child(div().text_xs().child(tag.clone()))
                }))
                .into_any_element(),
        };

        let rev_label = self
            .selected_label
            .clone()
            .unwrap_or_else(|| "Select Revision".into());
        let open_diff_tab_info = self.selected_rev.clone().map(|rev| {
            let rel_override = current_diff
                .as_ref()
                .map(|d| d.new_path.clone())
                .or_else(|| self.request.rel_path.clone());
            DiffTabRequest {
                repo_root: self.request.repo_root.clone(),
                rel_path: rel_override,
                is_dir: false,
                rev,
                rev_label: rev_label.clone(),
                source: if self.selected_commit_own {
                    DiffTabSource::Commit
                } else {
                    DiffTabSource::WorkingVsRev
                },
            }
        });
        let open_file_path = current_diff
            .as_ref()
            .map(|d| self.request.repo_root.join(&d.new_path))
            .or_else(|| {
                self.request
                    .rel_path
                    .as_ref()
                    .map(|p| self.request.repo_root.join(p))
            })
            .filter(|p| p.is_file());

        h_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                v_flex()
                    .w(px(360.0))
                    .h_full()
                    .bg(theme.sidebar)
                    .border_r_1()
                    .border_color(theme.border)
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
                                    .child(format!(
                                        "{}: {}",
                                        if self.request.is_dir { "Folder" } else { "File" },
                                        self.request.display_target()
                                    )),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .flex_wrap()
                                    .child(
                                        Button::new("htab-m-graph")
                                            .xsmall()
                                            .cursor_pointer()
                                            .label(if self.mode == HistoryPickerMode::RevisionGraph {
                                                "[Revision Graph]"
                                            } else {
                                                "Revision Graph"
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let reload = this.mode
                                                    != HistoryPickerMode::RevisionGraph
                                                    || this.graph_rows.is_empty();
                                                this.mode = HistoryPickerMode::RevisionGraph;
                                                if reload {
                                                    this.reload_graph(cx);
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("htab-m-br")
                                            .xsmall()
                                            .cursor_pointer()
                                            .label(if self.mode == HistoryPickerMode::Branches {
                                                format!("[Branches ({})]", self.branches.len())
                                            } else {
                                                format!("Branches ({})", self.branches.len())
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.mode = HistoryPickerMode::Branches;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("htab-m-tag")
                                            .xsmall()
                                            .cursor_pointer()
                                            .label(if self.mode == HistoryPickerMode::Tags {
                                                format!("[Tags ({})]", self.tags.len())
                                            } else {
                                                format!("Tags ({})", self.tags.len())
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.mode = HistoryPickerMode::Tags;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("htab-m-hist")
                                            .xsmall()
                                            .cursor_pointer()
                                            .label(if self.mode == HistoryPickerMode::History {
                                                "[History]"
                                            } else {
                                                "History"
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.mode = HistoryPickerMode::History;
                                                this.target_only_graph = true;
                                                this.reload_graph(cx);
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
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .px_2()
                            .py_1()
                            .justify_between()
                            .items_center()
                            .bg(theme.secondary.opacity(0.6))
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(format!(
                                        "{} — {}",
                                        self.request.display_target(),
                                        rev_label
                                    )),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        Button::new("htab-dmode")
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
                                    .when_some(open_diff_tab_info, |h, req| {
                                        h.child(
                                            Button::new("htab-pop-diff")
                                                .xsmall()
                                                .ghost()
                                                .cursor_pointer()
                                                .label("Open Diff Tab")
                                                .tooltip("Open this comparison as a dedicated Editor Diff tab")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    let r = req.clone();
                                                    this.workbench.update(cx, |wb, cx| {
                                                        wb.open_diff_tab(
                                                            r.repo_root,
                                                            r.rel_path,
                                                            r.is_dir,
                                                            r.rev,
                                                            r.rev_label,
                                                            r.source,
                                                            cx,
                                                        );
                                                    });
                                                })),
                                        )
                                    })
                                    .when_some(open_file_path, |h, full| {
                                        h.child(
                                            Button::new("htab-open-file")
                                                .xsmall()
                                                .ghost()
                                                .cursor_pointer()
                                                .label("Open File")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    let p = full.clone();
                                                    this.workbench.update(cx, |wb, cx| {
                                                        wb.open_file(p, None, cx);
                                                    });
                                                })),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .size_full()
                            .overflow_hidden()
                            .when(show_multi_files, |h| {
                                let sel = self.selected_diff_idx;
                                let commit_meta = self.selected_commit_details.clone();
                                let border = theme.border;
                                let success = theme.success;
                                let danger = theme.danger;
                                let warning = theme.warning;
                                let info = theme.info;
                                h.child(
                                    v_flex()
                                        .w(px(270.0))
                                        .h_full()
                                        .bg(theme.sidebar)
                                        .border_r_1()
                                        .border_color(border)
                                        .when_some(commit_meta, |v, det| {
                                            let when_str = format_commit_ts(det.commit.timestamp);
                                            let body = det.body.trim().to_string();
                                            v.child(
                                                v_flex()
                                                    .p_2()
                                                    .gap(px(3.0))
                                                    .border_b_1()
                                                    .border_color(border)
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .child(det.commit.subject.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(muted)
                                                            .child(format!(
                                                                "{} • {} • {}",
                                                                det.commit.short_oid,
                                                                det.commit.author_name,
                                                                when_str
                                                            )),
                                                    )
                                                    .when(!body.is_empty(), |v| {
                                                        v.child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(muted)
                                                                .max_h(px(60.0))
                                                                .overflow_hidden()
                                                                .child(body),
                                                        )
                                                    }),
                                            )
                                        })
                                        .child(
                                            div()
                                                .px_2()
                                                .py_1()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(muted)
                                                .border_b_1()
                                                .border_color(border)
                                                .child(format!(
                                                    "Changed Files ({})",
                                                    self.diffs.len()
                                                )),
                                        )
                                        .child(
                                            div()
                                                .id("htab-files-scroll")
                                                .flex_1()
                                                .overflow_y_scroll()
                                                .p_1()
                                                .when(
                                                    self.diffs.is_empty() && !self.loading_diff,
                                                    |d| {
                                                        d.child(
                                                            div()
                                                                .p_2()
                                                                .text_xs()
                                                                .text_color(muted)
                                                                .child(if self.selected_rev.is_some() {
                                                                    "No changed files in scope."
                                                                } else {
                                                                    "Select a commit or ref."
                                                                }),
                                                        )
                                                    },
                                                )
                                                .children(self.diffs.iter().enumerate().map(
                                                    |(ix, fd)| {
                                                        let (badge, adds, dels) =
                                                            diff_status_and_stats(fd);
                                                        let badge_color = match badge {
                                                            "A" => success,
                                                            "D" => danger,
                                                            "R" => warning,
                                                            _ => info,
                                                        };
                                                        let (fname, dir) =
                                                            split_rel_path(&fd.new_path);
                                                        let fname = fname.to_string();
                                                        let dir = dir.to_string();
                                                        let full_open =
                                                            self.request.repo_root.join(&fd.new_path);
                                                        let is_binary = fd.is_binary;
                                                        h_flex()
                                                            .id(("htab-cf", ix))
                                                            .w_full()
                                                            .px_2()
                                                            .py(px(3.0))
                                                            .gap_1()
                                                            .justify_between()
                                                            .items_center()
                                                            .rounded_sm()
                                                            .cursor_pointer()
                                                            .bg(if ix == sel {
                                                                list_active
                                                            } else {
                                                                transparent_black()
                                                            })
                                                            .hover(move |s| s.bg(list_active))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.selected_diff_idx = ix;
                                                                    cx.notify();
                                                                },
                                                            ))
                                                            .child(
                                                                h_flex()
                                                                    .flex_1()
                                                                    .gap_1()
                                                                    .items_center()
                                                                    .overflow_hidden()
                                                                    .child(
                                                                        div()
                                                                            .w(px(12.0))
                                                                            .text_xs()
                                                                            .font_weight(
                                                                                FontWeight::SEMIBOLD,
                                                                            )
                                                                            .text_color(badge_color)
                                                                            .child(badge),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_xs()
                                                                            .truncate()
                                                                            .child(fname),
                                                                    )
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
                                                                    .gap(px(3.0))
                                                                    .items_center()
                                                                    .when(is_binary, |h| {
                                                                        h.child(
                                                                            div()
                                                                                .text_xs()
                                                                                .text_color(muted)
                                                                                .child("BIN"),
                                                                        )
                                                                    })
                                                                    .when(
                                                                        !is_binary && adds > 0,
                                                                        |h| {
                                                                            h.child(
                                                                                div()
                                                                                    .text_xs()
                                                                                    .text_color(
                                                                                        success,
                                                                                    )
                                                                                    .child(format!(
                                                                                        "+{adds}"
                                                                                    )),
                                                                            )
                                                                        },
                                                                    )
                                                                    .when(
                                                                        !is_binary && dels > 0,
                                                                        |h| {
                                                                            h.child(
                                                                                div()
                                                                                    .text_xs()
                                                                                    .text_color(
                                                                                        danger,
                                                                                    )
                                                                                    .child(format!(
                                                                                        "-{dels}"
                                                                                    )),
                                                                            )
                                                                        },
                                                                    )
                                                                    .when(full_open.is_file(), |h| {
                                                                        h.child(
                                                                            Button::new((
                                                                                "htab-cf-open",
                                                                                ix,
                                                                            ))
                                                                            .xsmall()
                                                                            .ghost()
                                                                            .cursor_pointer()
                                                                            .label("↗")
                                                                            .tooltip(
                                                                                "Open file in Editor",
                                                                            )
                                                                            .on_click(cx.listener(
                                                                                move |this,
                                                                                      _,
                                                                                      _,
                                                                                      cx| {
                                                                                    cx.stop_propagation();
                                                                                    let p = full_open
                                                                                        .clone();
                                                                                    this.workbench
                                                                                        .update(
                                                                                            cx,
                                                                                            |wb,
                                                                                             cx| {
                                                                                                wb.open_file(
                                                                                                    p,
                                                                                                    None,
                                                                                                    cx,
                                                                                                );
                                                                                            },
                                                                                        );
                                                                                },
                                                                            )),
                                                                        )
                                                                    }),
                                                            )
                                                    },
                                                )),
                                        ),
                                )
                            })
                            .child(
                                v_flex()
                                    .flex_1()
                                    .h_full()
                                    .overflow_hidden()
                                    .when_some(
                                        current_diff.as_ref().filter(|_| show_multi_files),
                                        |v, d| {
                                            let (badge, adds, dels) = diff_status_and_stats(d);
                                            let badge_color = match badge {
                                                "A" => theme.success,
                                                "D" => theme.danger,
                                                "R" => theme.warning,
                                                _ => theme.info,
                                            };
                                            v.child(
                                                h_flex()
                                                    .px_2()
                                                    .py(px(3.0))
                                                    .gap_2()
                                                    .items_center()
                                                    .bg(theme.tab_bar)
                                                    .border_b_1()
                                                    .border_color(theme.border)
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(badge_color)
                                                            .child(badge),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .text_xs()
                                                            .truncate()
                                                            .child(d.new_path.clone()),
                                                    )
                                                    .when(!d.is_binary, |h| {
                                                        h.child(
                                                            h_flex()
                                                                .gap_1()
                                                                .text_xs()
                                                                .child(
                                                                    div()
                                                                        .text_color(theme.success)
                                                                        .child(format!("+{adds}")),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_color(theme.danger)
                                                                        .child(format!("-{dels}")),
                                                                ),
                                                        )
                                                    }),
                                            )
                                        },
                                    )
                                    .child(
                                        div()
                                            .id("htab-diff-scroll")
                                            .flex_1()
                                            .overflow_y_scroll()
                                            .child(if self.loading_diff {
                                                div()
                                                    .p_4()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child("Computing diff…")
                                                    .into_any_element()
                                            } else if let Some(ref err) = self.error {
                                                div()
                                                    .p_4()
                                                    .text_xs()
                                                    .text_color(theme.danger)
                                                    .child(err.clone())
                                                    .into_any_element()
                                            } else if let Some(ref d) = current_diff {
                                                render_file_diff_body(d, self.diff_mode, cx)
                                            } else if self.selected_rev.is_some() {
                                                div()
                                                    .p_4()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child("No differences found.")
                                                    .into_any_element()
                                            } else {
                                                div()
                                                    .p_4()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child("Select a revision from the Commit Graph, a Branch, or a Tag on the left to inspect differences.")
                                                    .into_any_element()
                                            }),
                                    ),
                            ),
                    ),
            )
    }
}
