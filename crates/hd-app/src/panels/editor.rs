use crate::panels::git::GitPanel;
use crate::panels::git_views::{
    DiffTabRequest, DiffTabView, GitBlameTabRequest, GitBlameTabView, GitHistoryTabRequest,
    GitHistoryTabView, HistoryPickerMode, LineHistoryTabRequest, LineHistoryTabView,
};
use crate::state::{GitDiffTargetKind, GitViewKind, WorkbenchEvent, WorkbenchModel};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{
    Copy as EditorCopy, Cut as EditorCut, Editor, EditorState, Input, InputEvent, InputState,
    Paste as EditorPaste, Position, SelectAll as EditorSelectAll,
};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::CancelToken;
use hd_fs::{
    DecodedTextMeta, DocumentSymbol, FileFingerprint, LargeFileLine, LargeFileReader, SaveOutcome,
    TailUpdate, detect_language_from_path, extract_symbols, format_with_external_tool,
    load_document, save_document_safe,
};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub enum TabBody {
    Code {
        editor: Entity<EditorState>,
        meta: DecodedTextMeta,
        language: String,
        fingerprint: FileFingerprint,
        dirty: bool,
        external_conflict: bool,
    },
    LargeFile {
        reader: LargeFileReader,
        start_line: usize,
        visible_lines: Vec<LargeFileLine>,
        tail_follow: bool,
        search_matches: Vec<hd_fs::LargeFileMatch>,
    },
    Binary {
        size_bytes: u64,
    },
    Diff(Entity<DiffTabView>),
    GitHistory(Entity<GitHistoryTabView>),
    GitBlame(Entity<GitBlameTabView>),
    LineHistory(Entity<LineHistoryTabView>),
    GitWorkbench(Entity<GitPanel>),
}

#[derive(Debug, Clone)]
struct EditorContextMenuState {
    position: Point<Pixels>,
    file_path: PathBuf,
    is_untitled: bool,
    start_line: usize,
    end_line: usize,
    /// `(optional workspace_id, repo_root, posix rel_path)` when file is inside a Git repo/workspace.
    repo_info: Option<(Option<Uuid>, PathBuf, String)>,
    open_path: Vec<&'static str>,
}

enum EditorCtxEntry {
    Header(String),
    Separator,
    Action {
        id: &'static str,
        label: String,
        on_click: Box<dyn Fn(&mut EditorPanel, &mut Window, &mut Context<EditorPanel>)>,
    },
    Submenu {
        id: &'static str,
        label: String,
        items: Vec<EditorCtxEntry>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecentTabKind {
    File,
    Diff,
    GitHistory,
    GitBlame,
    LineHistory,
    GitWorkbench,
}

#[derive(Debug, Clone)]
pub enum RecentTabSpec {
    File(PathBuf),
    Diff(DiffTabRequest),
    GitHistory(GitHistoryTabRequest),
    GitBlame(GitBlameTabRequest),
    LineHistory(LineHistoryTabRequest),
    GitWorkbench,
}

#[derive(Debug, Clone)]
pub struct RecentTabEntry {
    pub key: PathBuf,
    pub title: String,
    pub subtitle: String,
    pub kind: RecentTabKind,
    pub is_open: bool,
    pub reopen: Option<RecentTabSpec>,
}

#[derive(Debug, Clone)]
struct RecentClosedTab {
    key: PathBuf,
    title: String,
    subtitle: String,
    kind: RecentTabKind,
    reopen: RecentTabSpec,
}

pub struct OpenTab {
    pub path: PathBuf,
    pub title: String,
    pub is_untitled: bool,
    pub body: TabBody,
    pub reopen: Option<RecentTabSpec>,
}

pub struct EditorPanel {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    tabs: Vec<OpenTab>,
    active_index: Option<usize>,
    tab_mru: Vec<PathBuf>,
    recent_closed: Vec<RecentClosedTab>,
    closed_history: Vec<PathBuf>,
    untitled_seq: usize,
    goto_input: Entity<InputState>,
    show_goto_bar: bool,
    show_outline: bool,
    outline_symbols: Vec<DocumentSymbol>,
    large_search_input: Entity<InputState>,
    status_notice: Option<String>,
    context_menu: Option<EditorContextMenuState>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PanelEvent> for EditorPanel {}

impl Focusable for EditorPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for EditorPanel {
    fn panel_name(&self) -> &'static str {
        "handsdown.editor"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for EditorPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Editor"
    }
}

impl EditorPanel {
    pub fn new(
        workbench: Entity<WorkbenchModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let goto_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Line number (or byte offset in Large File)")
        });
        let large_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Chunked search in large file...")
        });

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(&workbench, window, |this, _, event, window, cx| {
            match event {
                WorkbenchEvent::OpenFile { path, line } => {
                    this.open_path(path.clone(), *line, window, cx);
                }
                WorkbenchEvent::OpenDiffTab {
                    repo_root,
                    rel_path,
                    is_dir,
                    rev,
                    rev_label,
                    source,
                } => {
                    this.open_diff_tab(
                        DiffTabRequest {
                            repo_root: repo_root.clone(),
                            rel_path: rel_path.clone(),
                            is_dir: *is_dir,
                            rev: rev.clone(),
                            rev_label: rev_label.clone(),
                            source: *source,
                        },
                        cx,
                    );
                }
                WorkbenchEvent::OpenGitHistoryTab {
                    repo_root,
                    rel_path,
                    is_dir,
                    target,
                } => {
                    let req = match target {
                        Some(tgt) => GitHistoryTabRequest::from_diff_target(
                            repo_root.clone(),
                            rel_path.clone(),
                            *is_dir,
                            *tgt,
                        ),
                        None => GitHistoryTabRequest {
                            repo_root: repo_root.clone(),
                            rel_path: rel_path.clone(),
                            is_dir: *is_dir,
                            initial_mode: HistoryPickerMode::History,
                        },
                    };
                    this.open_git_history_tab(req, cx);
                }
                WorkbenchEvent::OpenGitBlameTab {
                    repo_root,
                    rel_path,
                    initial_line,
                } => {
                    this.open_git_blame_tab(
                        GitBlameTabRequest {
                            repo_root: repo_root.clone(),
                            rel_path: rel_path.clone(),
                            initial_line: *initial_line,
                        },
                        cx,
                    );
                }
                WorkbenchEvent::OpenLineHistoryTab {
                    repo_root,
                    rel_path,
                    start_line,
                    end_line,
                } => {
                    this.open_line_history_tab(
                        LineHistoryTabRequest {
                            repo_root: repo_root.clone(),
                            rel_path: rel_path.clone(),
                            start_line: *start_line,
                            end_line: *end_line,
                        },
                        cx,
                    );
                }
                WorkbenchEvent::FsChanged(batch) => {
                    this.handle_external_changes(&batch.modified_paths, window, cx);
                }
                _ => {}
            }
        }));

        subs.push(cx.subscribe_in(&goto_input, window, |this, input, ev, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                let raw = input.read(cx).value().trim().to_string();
                if let Ok(num) = raw.parse::<usize>() {
                    this.jump_to_line(num.max(1), window, cx);
                    this.show_goto_bar = false;
                }
            }
        }));

        subs.push(cx.subscribe_in(
            &large_search_input,
            window,
            |this, input, ev, _, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    let q = input.read(cx).value().to_string();
                    this.run_large_file_search(&q, cx);
                }
            },
        ));

        Self {
            workbench,
            focus_handle,
            tabs: Vec::new(),
            active_index: None,
            tab_mru: Vec::new(),
            recent_closed: Vec::new(),
            closed_history: Vec::new(),
            untitled_seq: 0,
            goto_input,
            show_goto_bar: false,
            show_outline: false,
            outline_symbols: Vec::new(),
            large_search_input,
            status_notice: None,
            context_menu: None,
            _subscriptions: subs,
        }
    }

    pub fn active_file_summary(&self, cx: &App) -> Option<(String, String, usize, usize)> {
        let ix = self.active_index?;
        let tab = self.tabs.get(ix)?;
        match &tab.body {
            TabBody::Code {
                editor,
                meta,
                language,
                ..
            } => {
                let pos = editor.read(cx).cursor_position();
                Some((
                    format!("{} • {} • {}", language, meta.encoding_name, meta.line_ending.label()),
                    tab.path.to_string_lossy().to_string(),
                    pos.line as usize + 1,
                    pos.character as usize + 1,
                ))
            }
            TabBody::LargeFile {
                reader, start_line, ..
            } => Some((
                format!(
                    "LARGE FILE • {:.1} MB • sparse idx {} KB",
                    reader.file_size() as f64 / (1024.0 * 1024.0),
                    reader.index_memory_bytes() / 1024
                ),
                tab.path.to_string_lossy().to_string(),
                *start_line + 1,
                1,
            )),
            TabBody::Binary { size_bytes } => Some((
                format!("BINARY • {size_bytes} B"),
                tab.path.to_string_lossy().to_string(),
                1,
                1,
            )),
            TabBody::Diff(view) => Some((
                view.read(cx).summary(),
                tab.title.clone(),
                1,
                1,
            )),
            TabBody::GitHistory(view) => Some((
                view.read(cx).summary(),
                tab.title.clone(),
                1,
                1,
            )),
            TabBody::GitBlame(view) => Some((
                view.read(cx).summary(),
                tab.title.clone(),
                1,
                1,
            )),
            TabBody::LineHistory(view) => Some((
                view.read(cx).summary(),
                tab.title.clone(),
                1,
                1,
            )),
            TabBody::GitWorkbench(view) => Some((
                format!("GIT • {}", view.read(cx).branch_badge()),
                tab.title.clone(),
                1,
                1,
            )),
        }
    }

    /// Opens (or activates if already open) the Git Workbench (`Changes / Log / Review / Conflicts / Rebase / Stash`)
    /// as a first-class tab inside `EditorPanel`.
    pub fn open_git_workbench_tab(
        &mut self,
        title: String,
        git: Entity<GitPanel>,
        cx: &mut Context<Self>,
    ) {
        let key = PathBuf::from("git://workbench");
        if let Some(existing_ix) = self.tabs.iter().position(|t| t.path == key) {
            self.tabs[existing_ix].title = title;
            self.active_index = Some(existing_ix);
        } else {
            self.tabs.push(OpenTab {
                path: key,
                title,
                is_untitled: true,
                body: TabBody::GitWorkbench(git),
                reopen: Some(RecentTabSpec::GitWorkbench),
            });
            self.active_index = Some(self.tabs.len() - 1);
        }
        self.status_notice = None;
        self.sync_open_count(cx);
        cx.notify();
    }

    /// Opens (or activates if already open) a standalone Diff tab inside EditorPanel.
    pub fn open_diff_tab(&mut self, request: DiffTabRequest, cx: &mut Context<Self>) {
        let key = request.tab_key();
        if let Some(existing_ix) = self.tabs.iter().position(|t| t.path == key) {
            self.active_index = Some(existing_ix);
            if let Some(TabBody::Diff(view)) = self.tabs.get(existing_ix).map(|t| &t.body) {
                view.update(cx, |v, cx| v.reload(cx));
            }
            self.sync_open_count(cx);
            cx.notify();
            return;
        }
        let title = request.tab_title();
        let reopen_req = request.clone();
        let wb = self.workbench.clone();
        let view = cx.new(|cx| DiffTabView::new(wb, request, cx));
        self.tabs.push(OpenTab {
            path: key,
            title,
            is_untitled: true,
            body: TabBody::Diff(view),
            reopen: Some(RecentTabSpec::Diff(reopen_req)),
        });
        self.active_index = Some(self.tabs.len() - 1);
        self.status_notice = None;
        self.sync_open_count(cx);
        cx.notify();
    }

    /// Opens (or replaces/activates) a Git History / Revision Graph Compare tab inside EditorPanel.
    pub fn open_git_history_tab(
        &mut self,
        request: GitHistoryTabRequest,
        cx: &mut Context<Self>,
    ) {
        let key = request.tab_key();
        let title = request.tab_title();
        let reopen_req = request.clone();
        let wb = self.workbench.clone();
        let view = cx.new(|cx| GitHistoryTabView::new(wb, request, cx));
        if let Some(existing_ix) = self.tabs.iter().position(|t| t.path == key) {
            self.tabs[existing_ix].title = title;
            self.tabs[existing_ix].body = TabBody::GitHistory(view);
            self.tabs[existing_ix].reopen = Some(RecentTabSpec::GitHistory(reopen_req));
            self.active_index = Some(existing_ix);
        } else {
            self.tabs.push(OpenTab {
                path: key,
                title,
                is_untitled: true,
                body: TabBody::GitHistory(view),
                reopen: Some(RecentTabSpec::GitHistory(reopen_req)),
            });
            self.active_index = Some(self.tabs.len() - 1);
        }
        self.status_notice = None;
        self.sync_open_count(cx);
        cx.notify();
    }

    /// Opens (or activates & jumps to line in) a Git Blame tab inside EditorPanel.
    pub fn open_git_blame_tab(&mut self, request: GitBlameTabRequest, cx: &mut Context<Self>) {
        let key = request.tab_key();
        let target_line = request.initial_line;
        if let Some(existing_ix) = self.tabs.iter().position(|t| t.path == key) {
            self.active_index = Some(existing_ix);
            if let Some(TabBody::GitBlame(view)) = self.tabs.get(existing_ix).map(|t| &t.body) {
                view.update(cx, |v, cx| {
                    if let Some(ln) = target_line {
                        v.jump_to_line(ln, cx);
                    }
                    v.reload(cx);
                });
            }
            self.sync_open_count(cx);
            cx.notify();
            return;
        }
        let title = request.tab_title();
        let reopen_req = request.clone();
        let wb = self.workbench.clone();
        let view = cx.new(|cx| GitBlameTabView::new(wb, request, cx));
        self.tabs.push(OpenTab {
            path: key,
            title,
            is_untitled: true,
            body: TabBody::GitBlame(view),
            reopen: Some(RecentTabSpec::GitBlame(reopen_req)),
        });
        self.active_index = Some(self.tabs.len() - 1);
        self.status_notice = None;
        self.sync_open_count(cx);
        cx.notify();
    }

    /// Opens (or activates & reloads) a Line/Selection History (`git log -L`) tab inside EditorPanel.
    pub fn open_line_history_tab(
        &mut self,
        request: LineHistoryTabRequest,
        cx: &mut Context<Self>,
    ) {
        let key = request.tab_key();
        if let Some(existing_ix) = self.tabs.iter().position(|t| t.path == key) {
            self.active_index = Some(existing_ix);
            if let Some(TabBody::LineHistory(view)) = self.tabs.get(existing_ix).map(|t| &t.body) {
                view.update(cx, |v, cx| v.reload(cx));
            }
            self.sync_open_count(cx);
            cx.notify();
            return;
        }
        let title = request.tab_title();
        let reopen_req = request.clone();
        let wb = self.workbench.clone();
        let view = cx.new(|cx| LineHistoryTabView::new(wb, request, cx));
        self.tabs.push(OpenTab {
            path: key,
            title,
            is_untitled: true,
            body: TabBody::LineHistory(view),
            reopen: Some(RecentTabSpec::LineHistory(reopen_req)),
        });
        self.active_index = Some(self.tabs.len() - 1);
        self.status_notice = None;
        self.sync_open_count(cx);
        cx.notify();
    }

    /// Resolves `(optional workspace_id, repo_root, posix rel_path)` for an open file.
    fn resolve_repo_for_file(
        &self,
        path: &Path,
        cx: &App,
    ) -> Option<(Option<Uuid>, PathBuf, String)> {
        let clean = hd_core::strip_win_extended_prefix(path.to_path_buf());
        let wb = self.workbench.read(cx);
        if let Some(ws) = wb.registry.workspace_for_path(&clean) {
            if let Some(root) = ws.primary_root() {
                let clean_root = hd_core::strip_win_extended_prefix(root.clone());
                if let Ok(rel) = clean.strip_prefix(&clean_root) {
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    if !rel_str.is_empty() {
                        return Some((Some(ws.id), clean_root, rel_str));
                    }
                }
            }
        }
        // Fallback: walk up parents looking for `.git`
        let mut cur = clean.parent();
        while let Some(dir) = cur {
            if dir.join(".git").exists() {
                if let Ok(rel) = clean.strip_prefix(dir) {
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    if !rel_str.is_empty() {
                        return Some((None, dir.to_path_buf(), rel_str));
                    }
                }
            }
            cur = dir.parent();
        }
        None
    }

    /// Computes exact 1-based `(start_line, end_line)` for the active editor's selection (or cursor line).
    fn selection_line_range(editor: &Entity<EditorState>, cx: &App) -> (usize, usize) {
        let state = editor.read(cx);
        let range = state.selected_range();
        let cursor_ln = state.cursor_position().line as usize + 1;
        if range.start == range.end {
            return (cursor_ln, cursor_ln);
        }
        let text = state.value();
        let bytes = text.as_bytes();
        let start = range.start.min(bytes.len());
        let mut end = range.end.min(bytes.len());
        if end > start && bytes.get(end - 1) == Some(&b'\n') {
            end -= 1;
        }
        let start_line = bytes[..start].iter().filter(|&&b| b == b'\n').count() + 1;
        let end_line = bytes[..end].iter().filter(|&&b| b == b'\n').count() + 1;
        (start_line.max(1), end_line.max(start_line.max(1)))
    }

    fn open_blame_for_active(&mut self, cx: &mut Context<Self>) {
        let Some(ix) = self.active_index else { return };
        let Some(tab) = self.tabs.get(ix) else {
            return;
        };
        if tab.is_untitled {
            self.status_notice = Some("Save file before running Git Blame".into());
            cx.notify();
            return;
        }
        let path = tab.path.clone();
        let line = match &tab.body {
            TabBody::Code { editor, .. } => Some(Self::selection_line_range(editor, cx).0),
            TabBody::LargeFile { start_line, .. } => Some(*start_line + 1),
            _ => None,
        };
        if let Some((ws_id, repo_root, rel_path)) = self.resolve_repo_for_file(&path, cx) {
            self.workbench.update(cx, |wb, cx| {
                wb.open_git_blame_tab(ws_id, repo_root, rel_path, line, cx);
            });
        } else {
            self.status_notice = Some("File is not inside a Git repository".into());
            cx.notify();
        }
    }

    fn dispatch_editor_action(
        &self,
        action: Box<dyn Action>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ix) = self.active_index {
            if let Some(TabBody::Code { editor, .. }) = self.tabs.get(ix).map(|t| &t.body) {
                let fh = editor.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
                window.dispatch_action(action, cx);
            }
        }
    }

    pub fn open_path(
        &mut self,
        path: PathBuf,
        line: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing_ix) = self.tabs.iter().position(|t| t.path == path) {
            self.active_index = Some(existing_ix);
            if let Some(ln) = line {
                self.jump_to_line(ln, window, cx);
            }
            self.sync_open_count(cx);
            cx.notify();
            return;
        }

        let title = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Untitled")
            .to_string();

        let threshold_bytes = self
            .workbench
            .read(cx)
            .config
            .editor
            .large_file_threshold_mb
            .saturating_mul(1024 * 1024);

        let file_size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if file_size > threshold_bytes && threshold_bytes > 0 {
            match LargeFileReader::open(&path) {
                Ok(mut reader) => {
                    let start = line.unwrap_or(1).saturating_sub(1);
                    let visible = reader.read_lines_window(start, 80, 4096).unwrap_or_default();
                    let reopen_path = path.clone();
                    self.tabs.push(OpenTab {
                        path,
                        title,
                        is_untitled: false,
                        body: TabBody::LargeFile {
                            reader,
                            start_line: start,
                            visible_lines: visible,
                            tail_follow: false,
                            search_matches: Vec::new(),
                        },
                        reopen: Some(RecentTabSpec::File(reopen_path)),
                    });
                    self.active_index = Some(self.tabs.len() - 1);
                    self.sync_open_count(cx);
                    cx.notify();
                    return;
                }
                Err(err) => {
                    self.status_notice = Some(format!("Failed to open large file: {err}"));
                    cx.notify();
                    return;
                }
            }
        }

        match load_document(&path) {
            Ok(doc) => {
                if doc.meta.is_binary {
                    let reopen_path = path.clone();
                    self.tabs.push(OpenTab {
                        path,
                        title,
                        is_untitled: false,
                        body: TabBody::Binary {
                            size_bytes: doc.fingerprint.len,
                        },
                        reopen: Some(RecentTabSpec::File(reopen_path)),
                    });
                } else {
                    let language = detect_language_from_path(&path).to_string();
                    let cfg = self.workbench.read(cx).config.editor.clone();
                    let lang_clone = language.clone();
                    let editor = cx.new(|cx| {
                        EditorState::new(window, cx)
                            .language(lang_clone)
                            .line_number(cfg.show_line_numbers)
                            .folding(true)
                            .soft_wrap(cfg.word_wrap)
                            .searchable(true)
                            .context_menu(false)
                    });
                    let text_owned = doc.text;
                    editor.update(cx, |ed, cx| {
                        ed.set_value(text_owned, window, cx);
                    });

                    let tab_path = path.clone();
                    let sub = cx.subscribe(&editor, move |this, _, ev, cx| {
                        if matches!(ev, InputEvent::Change) {
                            if let Some(tab) = this.tabs.iter_mut().find(|t| t.path == tab_path) {
                                if let TabBody::Code { dirty, .. } = &mut tab.body {
                                    *dirty = true;
                                }
                            }
                            cx.notify();
                        }
                    });
                    self._subscriptions.push(sub);

                    let reopen_path = path.clone();
                    self.tabs.push(OpenTab {
                        path,
                        title,
                        is_untitled: false,
                        body: TabBody::Code {
                            editor,
                            meta: doc.meta,
                            language,
                            fingerprint: doc.fingerprint,
                            dirty: false,
                            external_conflict: false,
                        },
                        reopen: Some(RecentTabSpec::File(reopen_path)),
                    });
                }
                self.active_index = Some(self.tabs.len() - 1);
                if let Some(ln) = line {
                    self.jump_to_line(ln, window, cx);
                }
                self.status_notice = None;
                self.sync_open_count(cx);
                cx.notify();
            }
            Err(err) => {
                self.status_notice = Some(format!("Open failed: {err}"));
                cx.notify();
            }
        }
    }

    /// Opens a fresh untitled scratch buffer (`Ctrl+N` / `Ctrl+T` in Editor).
    pub fn new_untitled_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.untitled_seq += 1;
        let title = format!("Untitled-{}", self.untitled_seq);
        let virtual_path = PathBuf::from(format!("untitled://{title}"));
        let cfg = self.workbench.read(cx).config.editor.clone();
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("plaintext")
                .line_number(cfg.show_line_numbers)
                .folding(true)
                .soft_wrap(cfg.word_wrap)
                .searchable(true)
                .context_menu(false)
        });
        let tab_path = virtual_path.clone();
        let sub = cx.subscribe(&editor, move |this, _, ev, cx| {
            if matches!(ev, InputEvent::Change) {
                if let Some(tab) = this.tabs.iter_mut().find(|t| t.path == tab_path) {
                    if let TabBody::Code { dirty, .. } = &mut tab.body {
                        *dirty = true;
                    }
                }
                cx.notify();
            }
        });
        self._subscriptions.push(sub);

        let focus = editor.read(cx).focus_handle(cx);
        self.tabs.push(OpenTab {
            path: virtual_path,
            title,
            is_untitled: true,
            body: TabBody::Code {
                editor,
                meta: DecodedTextMeta {
                    encoding_name: "UTF-8",
                    had_bom: false,
                    line_ending: hd_fs::LineEnding::Lf,
                    is_binary: false,
                },
                language: "plaintext".into(),
                fingerprint: FileFingerprint {
                    len: 0,
                    modified_nanos: 0,
                    content_hash: 0,
                },
                dirty: false,
                external_conflict: false,
            },
            reopen: None,
        });
        self.active_index = Some(self.tabs.len() - 1);
        self.status_notice = None;
        self.sync_open_count(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    pub fn close_active_tab(&mut self, cx: &mut Context<Self>) {
        if let Some(ix) = self.active_index {
            self.close_tab(ix, cx);
        }
    }

    pub fn close_other_tabs(&mut self, cx: &mut Context<Self>) {
        let Some(keep_ix) = self.active_index else {
            return;
        };
        if keep_ix >= self.tabs.len() || self.tabs.len() <= 1 {
            return;
        }
        let mut kept = None;
        let all: Vec<OpenTab> = self.tabs.drain(..).collect();
        for (i, tab) in all.into_iter().enumerate() {
            if i == keep_ix {
                kept = Some(tab);
            } else {
                self.record_closed_tab(&tab);
            }
        }
        if let Some(t) = kept {
            self.tabs.push(t);
            self.active_index = Some(0);
        } else {
            self.active_index = None;
        }
        self.sync_open_count(cx);
        cx.notify();
    }

    pub fn close_tabs_to_left(&mut self, cx: &mut Context<Self>) {
        let Some(cur) = self.active_index else {
            return;
        };
        if cur == 0 || cur >= self.tabs.len() {
            return;
        }
        let closed: Vec<OpenTab> = self.tabs.drain(0..cur).collect();
        for tab in closed {
            self.record_closed_tab(&tab);
        }
        self.active_index = Some(0);
        self.sync_open_count(cx);
        cx.notify();
    }

    pub fn close_tabs_to_right(&mut self, cx: &mut Context<Self>) {
        let Some(cur) = self.active_index else {
            return;
        };
        if cur + 1 >= self.tabs.len() {
            return;
        }
        let closed: Vec<OpenTab> = self.tabs.drain((cur + 1)..).collect();
        for tab in closed {
            self.record_closed_tab(&tab);
        }
        self.sync_open_count(cx);
        cx.notify();
    }

    pub fn close_all_tabs(&mut self, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        let closed: Vec<OpenTab> = self.tabs.drain(..).collect();
        for tab in closed {
            self.record_closed_tab(&tab);
        }
        self.active_index = None;
        self.sync_open_count(cx);
        cx.notify();
    }

    pub fn reopen_last_closed_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(last) = self.recent_closed.pop() {
            self.reopen_tab_spec(last.reopen, window, cx);
            return;
        }
        if let Some(path) = self.closed_history.pop() {
            if path.exists() {
                self.open_path(path, None, window, cx);
            }
        }
    }

    fn tab_kind(tab: &OpenTab) -> RecentTabKind {
        match &tab.body {
            TabBody::Code { .. } | TabBody::LargeFile { .. } | TabBody::Binary { .. } => {
                RecentTabKind::File
            }
            TabBody::Diff(_) => RecentTabKind::Diff,
            TabBody::GitHistory(_) => RecentTabKind::GitHistory,
            TabBody::GitBlame(_) => RecentTabKind::GitBlame,
            TabBody::LineHistory(_) => RecentTabKind::LineHistory,
            TabBody::GitWorkbench(_) => RecentTabKind::GitWorkbench,
        }
    }

    fn tab_subtitle(tab: &OpenTab) -> String {
        match &tab.body {
            TabBody::Code { .. } | TabBody::LargeFile { .. } | TabBody::Binary { .. } => {
                if tab.is_untitled {
                    "Untitled".into()
                } else {
                    tab.path
                        .parent()
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_default()
                }
            }
            TabBody::Diff(_) => "Git Diff".into(),
            TabBody::GitHistory(_) => "Git History".into(),
            TabBody::GitBlame(_) => "Git Blame".into(),
            TabBody::LineHistory(_) => "Selection History".into(),
            TabBody::GitWorkbench(_) => "Git Workbench".into(),
        }
    }

    fn record_closed_tab(&mut self, tab: &OpenTab) {
        if !tab.is_untitled {
            self.closed_history.push(tab.path.clone());
            if self.closed_history.len() > 25 {
                self.closed_history.remove(0);
            }
        }
        if let Some(reopen) = tab.reopen.clone() {
            self.recent_closed.retain(|r| r.key != tab.path);
            self.recent_closed.push(RecentClosedTab {
                key: tab.path.clone(),
                title: tab.title.clone(),
                subtitle: Self::tab_subtitle(tab),
                kind: Self::tab_kind(tab),
                reopen,
            });
            if self.recent_closed.len() > 30 {
                self.recent_closed.remove(0);
            }
        }
    }

    fn reopen_tab_spec(
        &mut self,
        spec: RecentTabSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match spec {
            RecentTabSpec::File(path) => {
                if path.exists() {
                    self.open_path(path, None, window, cx);
                }
            }
            RecentTabSpec::Diff(req) => self.open_diff_tab(req, cx),
            RecentTabSpec::GitHistory(req) => self.open_git_history_tab(req, cx),
            RecentTabSpec::GitBlame(req) => self.open_git_blame_tab(req, cx),
            RecentTabSpec::LineHistory(req) => self.open_line_history_tab(req, cx),
            RecentTabSpec::GitWorkbench => {
                self.workbench.update(cx, |wb, cx| {
                    if let Some(ws_id) = wb.registry.active_workspace_id {
                        wb.open_git_view_tab(ws_id, GitViewKind::Changes, cx);
                    }
                });
            }
        }
    }

    /// Returns MRU-ordered recent tabs (open tabs — with previous tab first for IDEA-style
    /// `Ctrl+E` + `Enter` instant switching — followed by recently closed files/diff/git tabs).
    pub fn recent_tab_entries(&self) -> Vec<RecentTabEntry> {
        let mut open_ordered: Vec<&OpenTab> = Vec::with_capacity(self.tabs.len());
        for key in &self.tab_mru {
            if let Some(tab) = self.tabs.iter().find(|t| &t.path == key) {
                open_ordered.push(tab);
            }
        }
        for tab in &self.tabs {
            if !open_ordered.iter().any(|t| t.path == tab.path) {
                open_ordered.push(tab);
            }
        }
        // IDEA ergonomics: if 2+ tabs are open, place the previously active tab at index 0
        // so pressing Ctrl+E then Enter immediately flips back to the previous tab!
        if open_ordered.len() >= 2 {
            open_ordered.swap(0, 1);
        }

        let mut out: Vec<RecentTabEntry> = open_ordered
            .into_iter()
            .map(|t| RecentTabEntry {
                key: t.path.clone(),
                title: t.title.clone(),
                subtitle: Self::tab_subtitle(t),
                kind: Self::tab_kind(t),
                is_open: true,
                reopen: t.reopen.clone(),
            })
            .collect();

        for closed in self.recent_closed.iter().rev() {
            if out.iter().any(|e| e.key == closed.key) {
                continue;
            }
            out.push(RecentTabEntry {
                key: closed.key.clone(),
                title: closed.title.clone(),
                subtitle: closed.subtitle.clone(),
                kind: closed.kind,
                is_open: false,
                reopen: Some(closed.reopen.clone()),
            });
        }
        out
    }

    pub fn activate_recent_tab(
        &mut self,
        entry: RecentTabEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ix) = self.tabs.iter().position(|t| t.path == entry.key) {
            self.active_index = Some(ix);
            self.sync_open_count(cx);
            cx.notify();
            return;
        }
        if let Some(spec) = entry.reopen {
            self.recent_closed.retain(|r| r.key != entry.key);
            self.reopen_tab_spec(spec, window, cx);
        }
    }

    pub fn cycle_tab(&mut self, forward: bool, cx: &mut Context<Self>) {
        let len = self.tabs.len();
        if len <= 1 {
            return;
        }
        let cur = self.active_index.unwrap_or(0);
        let next = if forward {
            (cur + 1) % len
        } else {
            (cur + len - 1) % len
        };
        self.active_index = Some(next);
        self.sync_open_count(cx);
        cx.notify();
    }

    pub fn toggle_goto_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_goto_bar = !self.show_goto_bar;
        if self.show_goto_bar {
            let handle = self.goto_input.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }
        cx.notify();
    }

    pub fn save_active(&mut self, force_overwrite: bool, cx: &mut Context<Self>) {
        let Some(ix) = self.active_index else { return };
        let Some(tab) = self.tabs.get_mut(ix) else {
            return;
        };
        if tab.is_untitled {
            let suggested_dir = self
                .workbench
                .read(cx)
                .primary_root()
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            let suggested_name = format!("{}.txt", tab.title);
            let rx = cx.prompt_for_new_path(&suggested_dir, Some(&suggested_name));
            cx.spawn(async move |this, cx| {
                if let Ok(Ok(Some(chosen_path))) = rx.await {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(t) = this.tabs.get_mut(ix) {
                            t.path = chosen_path.clone();
                            t.title = chosen_path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("Untitled")
                                .to_string();
                            t.is_untitled = false;
                            if let TabBody::Code { language, .. } = &mut t.body {
                                *language = detect_language_from_path(&chosen_path).to_string();
                            }
                        }
                        this.save_active(true, cx);
                    });
                }
            })
            .detach();
            return;
        }
        let path = tab.path.clone();
        if let TabBody::Code {
            editor,
            meta,
            fingerprint,
            dirty,
            external_conflict,
            ..
        } = &mut tab.body
        {
            let text = editor.read(cx).value().to_string();
            match save_document_safe(&path, &text, *meta, Some(*fingerprint), force_overwrite) {
                Ok(SaveOutcome::Saved { new_fingerprint }) => {
                    *fingerprint = new_fingerprint;
                    *dirty = false;
                    *external_conflict = false;
                    self.status_notice = Some(format!("Saved {}", tab.title));
                    self.workbench.update(cx, |wb, cx| {
                        wb.set_status(format!("Saved {}", path.display()), cx);
                    });
                }
                Ok(SaveOutcome::ExternalConflict { .. }) => {
                    *external_conflict = true;
                    self.status_notice = Some(
                        "External modification detected — resolve conflict before saving!"
                            .to_string(),
                    );
                }
                Err(err) => {
                    self.status_notice = Some(format!("Save failed: {err}"));
                }
            }
        }
        cx.notify();
    }

    pub fn reload_active_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.active_index else { return };
        let Some(tab) = self.tabs.get_mut(ix) else {
            return;
        };
        if let TabBody::Code {
            editor,
            meta,
            fingerprint,
            dirty,
            external_conflict,
            ..
        } = &mut tab.body
        {
            if let Ok(doc) = load_document(&tab.path) {
                editor.update(cx, |ed, cx| {
                    ed.set_value(doc.text, window, cx);
                });
                *meta = doc.meta;
                *fingerprint = doc.fingerprint;
                *dirty = false;
                *external_conflict = false;
                self.status_notice = Some(format!("Reloaded {} from disk", tab.title));
            }
        }
        cx.notify();
    }

    pub fn format_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.active_index else { return };
        let Some(tab) = self.tabs.get(ix) else { return };
        let path = tab.path.clone();
        let (editor, language) = match &tab.body {
            TabBody::Code {
                editor, language, ..
            } => (editor.clone(), language.clone()),
            _ => return,
        };

        let rule = self
            .workbench
            .read(cx)
            .config
            .formatter_for_language(&language)
            .cloned();
        let Some(rule) = rule else {
            self.status_notice = Some(format!("No formatter configured for '{language}'"));
            cx.notify();
            return;
        };

        let backend = self.workbench.read(cx).backend.clone();
        let source = editor.read(cx).value().to_string();
        match format_with_external_tool(backend.as_ref(), &rule, &path, &source) {
            Ok(formatted) => {
                if formatted != source {
                    editor.update(cx, |ed, cx| {
                        ed.set_value(formatted, window, cx);
                    });
                    if let Some(TabBody::Code { dirty, .. }) =
                        self.tabs.get_mut(ix).map(|t| &mut t.body)
                    {
                        *dirty = true;
                    }
                    self.status_notice = Some(format!("Formatted with {}", rule.program));
                } else {
                    self.status_notice = Some("Already formatted".into());
                }
            }
            Err(err) => {
                // Never touches source file on disk when formatter fails!
                self.status_notice = Some(format!("Format failed (file untouched): {err}"));
            }
        }
        cx.notify();
    }

    pub fn copy_active_file_ref(&mut self, cx: &mut Context<Self>) {
        if let Some((_, path, line, col)) = self.active_file_summary(cx) {
            let reference = format!("{path}:{line}:{col}");
            cx.write_to_clipboard(ClipboardItem::new_string(reference.clone()));
            self.status_notice = Some(format!("Copied {reference}"));
            self.workbench.update(cx, |wb, cx| {
                wb.set_status(format!("Copied {reference}"), cx);
            });
            cx.notify();
        }
    }

    pub fn refresh_outline(&mut self, cx: &App) {
        self.outline_symbols.clear();
        let Some(ix) = self.active_index else { return };
        let Some(tab) = self.tabs.get(ix) else { return };
        if let TabBody::Code {
            editor, language, ..
        } = &tab.body
        {
            let text = editor.read(cx).value();
            self.outline_symbols = extract_symbols(language, &text);
        }
    }

    pub fn jump_to_line(&mut self, one_based_line: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.active_index else { return };
        let Some(tab) = self.tabs.get_mut(ix) else {
            return;
        };
        match &mut tab.body {
            TabBody::Code { editor, .. } => {
                let target = Position::new(one_based_line.saturating_sub(1) as u32, 0);
                editor.update(cx, |ed, cx| {
                    ed.unfold_at(target, cx);
                    ed.set_cursor_position(target, window, cx);
                });
            }
            TabBody::LargeFile {
                reader,
                start_line,
                visible_lines,
                ..
            } => {
                let start = one_based_line.saturating_sub(1);
                if let Ok(lines) = reader.read_lines_window(start, 80, 4096) {
                    *start_line = start;
                    *visible_lines = lines;
                }
            }
            TabBody::GitBlame(view) => {
                view.update(cx, |v, cx| v.jump_to_line(one_based_line, cx));
            }
            TabBody::Binary { .. }
            | TabBody::Diff(_)
            | TabBody::GitHistory(_)
            | TabBody::LineHistory(_)
            | TabBody::GitWorkbench(_) => {}
        }
        cx.notify();
    }

    pub fn poll_large_file_tail(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        for tab in &mut self.tabs {
            if let TabBody::LargeFile {
                reader,
                start_line,
                visible_lines,
                tail_follow,
                ..
            } = &mut tab.body
            {
                if *tail_follow {
                    if let Ok(upd) = reader.poll_tail_follow(16 * 1024) {
                        match upd {
                            TailUpdate::Appended { .. } => {
                                let _ = reader.ensure_indexed_to_line(usize::MAX / 2);
                                let end_start = reader.known_line_count().saturating_sub(60);
                                if let Ok(lines) = reader.read_lines_window(end_start, 80, 4096) {
                                    *start_line = end_start;
                                    *visible_lines = lines;
                                    changed = true;
                                }
                            }
                            TailUpdate::TruncatedOrRotated { .. } => {
                                if let Ok(lines) = reader.read_lines_window(0, 80, 4096) {
                                    *start_line = 0;
                                    *visible_lines = lines;
                                    changed = true;
                                }
                            }
                            TailUpdate::Unchanged => {}
                        }
                    }
                }
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn run_large_file_search(&mut self, query: &str, cx: &mut Context<Self>) {
        let Some(ix) = self.active_index else { return };
        let Some(tab) = self.tabs.get_mut(ix) else {
            return;
        };
        if let TabBody::LargeFile {
            reader,
            search_matches,
            ..
        } = &mut tab.body
        {
            match reader.search_chunked(query, false, 200, &CancelToken::new()) {
                Ok(hits) => {
                    *search_matches = hits;
                }
                Err(err) => {
                    self.status_notice = Some(format!("Large search error: {err}"));
                }
            }
        }
        cx.notify();
    }

    fn handle_external_changes(
        &mut self,
        modified_paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let auto_reload = self.workbench.read(cx).config.editor.auto_reload_clean_files;
        let mut any_changed = false;

        for tab in &mut self.tabs {
            let matches_path = modified_paths.iter().any(|p| p == &tab.path);
            if !matches_path {
                continue;
            }
            if let TabBody::Code {
                editor,
                meta,
                fingerprint,
                dirty,
                external_conflict,
                ..
            } = &mut tab.body
            {
                let Ok(disk_fp) = FileFingerprint::from_path(&tab.path) else {
                    continue;
                };
                if disk_fp.content_hash == fingerprint.content_hash {
                    continue;
                }
                if *dirty {
                    // NEVER silently overwrite unsaved edits!
                    *external_conflict = true;
                    any_changed = true;
                } else if auto_reload {
                    if let Ok(doc) = load_document(&tab.path) {
                        editor.update(cx, |ed, cx| {
                            ed.set_value(doc.text, window, cx);
                        });
                        *meta = doc.meta;
                        *fingerprint = doc.fingerprint;
                        any_changed = true;
                    }
                }
            }
        }

        if any_changed {
            cx.notify();
        }
    }

    fn close_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(ix);
        self.record_closed_tab(&removed);
        if self.tabs.is_empty() {
            self.active_index = None;
        } else if let Some(active) = self.active_index {
            if ix < active {
                self.active_index = Some(active - 1);
            } else if active >= self.tabs.len() {
                self.active_index = Some(self.tabs.len() - 1);
            }
        }
        self.sync_open_count(cx);
        cx.notify();
    }

    fn render_editor_menu_panel(
        &self,
        menu_id: &'static str,
        entries: Vec<EditorCtxEntry>,
        depth: usize,
        open_path: &[&'static str],
        panel_x: f32,
        viewport_w: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const MENU_W: f32 = 248.0;
        const EDGE_MARGIN: f32 = 8.0;

        let border_col = cx.theme().border;
        let fg_col = cx.theme().foreground;
        let muted_col = cx.theme().muted_foreground;
        let list_active = cx.theme().list_active;

        let mut rendered: Vec<AnyElement> = Vec::with_capacity(entries.len());
        for entry in entries {
            match entry {
                EditorCtxEntry::Header(title) => {
                    rendered.push(
                        div()
                            .px_2()
                            .py(px(2.0))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted_col)
                            .truncate()
                            .child(title)
                            .into_any_element(),
                    );
                }
                EditorCtxEntry::Separator => {
                    rendered.push(
                        div()
                            .my(px(2.0))
                            .h(px(1.0))
                            .w_full()
                            .bg(border_col)
                            .into_any_element(),
                    );
                }
                EditorCtxEntry::Action {
                    id,
                    label,
                    on_click,
                } => {
                    rendered.push(
                        div()
                            .id(id)
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(fg_col)
                            .cursor_pointer()
                            .hover(move |s| s.bg(list_active))
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                if *hovered {
                                    if let Some(cm) = this.context_menu.as_mut() {
                                        if cm.open_path.len() > depth {
                                            cm.open_path.truncate(depth);
                                            cx.notify();
                                        }
                                    }
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.context_menu = None;
                                    on_click(this, window, cx);
                                    cx.notify();
                                }),
                            )
                            .child(label)
                            .into_any_element(),
                    );
                }
                EditorCtxEntry::Submenu { id, label, items } => {
                    let is_open = open_path.get(depth).copied() == Some(id);
                    let space_right = viewport_w - EDGE_MARGIN - (panel_x + MENU_W);
                    let space_left = panel_x - EDGE_MARGIN;
                    let open_left = space_right < MENU_W && space_left > space_right;
                    let child_x = if open_left {
                        (panel_x - MENU_W).max(EDGE_MARGIN)
                    } else {
                        (panel_x + MENU_W)
                            .min((viewport_w - MENU_W - EDGE_MARGIN).max(EDGE_MARGIN))
                    };

                    let child_popup = if is_open {
                        let sub_box = self.render_editor_menu_panel(
                            id,
                            items,
                            depth + 1,
                            open_path,
                            child_x,
                            viewport_w,
                            cx,
                        );
                        let (anchor, offset) = if open_left {
                            (Anchor::TopRight, point(px(-2.0), px(-5.0)))
                        } else {
                            (Anchor::TopLeft, point(px(MENU_W - 10.0), px(-5.0)))
                        };
                        Some(
                            deferred(
                                anchored()
                                    .anchor(anchor)
                                    .offset(offset)
                                    .snap_to_window_with_margin(Edges::all(px(EDGE_MARGIN)))
                                    .child(sub_box),
                            )
                            .with_priority(22 + depth),
                        )
                    } else {
                        None
                    };

                    rendered.push(
                        h_flex()
                            .id(id)
                            .relative()
                            .px_2()
                            .py_1()
                            .gap_2()
                            .justify_between()
                            .items_center()
                            .rounded_sm()
                            .text_xs()
                            .text_color(fg_col)
                            .cursor_pointer()
                            .bg(if is_open {
                                list_active
                            } else {
                                transparent_black()
                            })
                            .hover(move |s| s.bg(list_active))
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                if *hovered {
                                    if let Some(cm) = this.context_menu.as_mut() {
                                        if cm.open_path.get(depth).copied() != Some(id) {
                                            cm.open_path.truncate(depth);
                                            cm.open_path.push(id);
                                            cx.notify();
                                        }
                                    }
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(cm) = this.context_menu.as_mut() {
                                        cm.open_path.truncate(depth);
                                        cm.open_path.push(id);
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(div().flex_1().truncate().child(label))
                            .child(
                                Icon::new(IconName::ChevronRight)
                                    .xsmall()
                                    .text_color(muted_col),
                            )
                            .when_some(child_popup, |row, popup| row.child(popup))
                            .into_any_element(),
                    );
                }
            }
        }

        v_flex()
            .id(SharedString::from(format!("ed-ctx-panel-{menu_id}")))
            .w(px(MENU_W))
            .p(px(5.0))
            .gap(px(2.0))
            .rounded_lg()
            .bg(cx.theme().popover)
            .border_1()
            .border_color(border_col)
            .shadow_lg()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .children(rendered)
            .into_any_element()
    }

    fn render_editor_context_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        const MENU_W: f32 = 248.0;
        const EDGE_MARGIN: f32 = 8.0;

        let menu = self.context_menu.clone()?;
        let start_ln = menu.start_line;
        let end_ln = menu.end_line;
        let range_label = if start_ln == end_ln {
            format!("L{start_ln}")
        } else {
            format!("L{start_ln}–L{end_ln}")
        };
        let fname = menu
            .file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Editor")
            .to_string();

        let mut entries: Vec<EditorCtxEntry> = vec![
            EditorCtxEntry::Header(format!("{fname} ({range_label})")),
            EditorCtxEntry::Action {
                id: "ed-ctx-copy",
                label: "Copy".into(),
                on_click: Box::new(|this, window, cx| {
                    this.dispatch_editor_action(Box::new(EditorCopy), window, cx);
                }),
            },
            EditorCtxEntry::Action {
                id: "ed-ctx-cut",
                label: "Cut".into(),
                on_click: Box::new(|this, window, cx| {
                    this.dispatch_editor_action(Box::new(EditorCut), window, cx);
                }),
            },
            EditorCtxEntry::Action {
                id: "ed-ctx-paste",
                label: "Paste".into(),
                on_click: Box::new(|this, window, cx| {
                    this.dispatch_editor_action(Box::new(EditorPaste), window, cx);
                }),
            },
            EditorCtxEntry::Action {
                id: "ed-ctx-selall",
                label: "Select All".into(),
                on_click: Box::new(|this, window, cx| {
                    this.dispatch_editor_action(Box::new(EditorSelectAll), window, cx);
                }),
            },
            EditorCtxEntry::Separator,
        ];

        let ref_text = if start_ln == end_ln {
            format!("{}:{start_ln}", menu.file_path.display())
        } else {
            format!("{}:{start_ln}-{end_ln}", menu.file_path.display())
        };
        entries.push(EditorCtxEntry::Action {
            id: "ed-ctx-copyref",
            label: format!("Copy Reference ({range_label})"),
            on_click: Box::new(move |this, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(ref_text.clone()));
                this.status_notice = Some(format!("Copied {ref_text}"));
            }),
        });
        entries.push(EditorCtxEntry::Action {
            id: "ed-ctx-goto",
            label: "Go to Line...".into(),
            on_click: Box::new(|this, window, cx| {
                this.toggle_goto_bar(window, cx);
            }),
        });
        entries.push(EditorCtxEntry::Action {
            id: "ed-ctx-fmt",
            label: "Format Document".into(),
            on_click: Box::new(|this, window, cx| {
                this.format_active(window, cx);
            }),
        });

        if !menu.is_untitled {
            if let Some((ws_id, repo_root, rel_path)) = menu.repo_info.clone() {
                let sel_hist_label = if start_ln == end_ln {
                    format!("Show History for Line (L{start_ln})")
                } else {
                    format!("Show History for Selection (L{start_ln}–L{end_ln})")
                };
                let r_lh = repo_root.clone();
                let p_lh = rel_path.clone();
                let r_bl = repo_root.clone();
                let p_bl = rel_path.clone();
                let r_fh = repo_root.clone();
                let p_fh = rel_path.clone();

                let diff_targets: [(&'static str, &'static str, GitDiffTargetKind); 4] = [
                    ("ed-ctx-d-head", "HEAD (Working Tree)", GitDiffTargetKind::Head),
                    (
                        "ed-ctx-d-rev",
                        "Specific Revision (Graph)...",
                        GitDiffTargetKind::RevisionGraph,
                    ),
                    ("ed-ctx-d-br", "Branch...", GitDiffTargetKind::Branch),
                    ("ed-ctx-d-tag", "Tag...", GitDiffTargetKind::Tag),
                ];
                let diff_sub_items: Vec<EditorCtxEntry> = diff_targets
                    .into_iter()
                    .map(|(did, dlabel, kind)| {
                        let root_d = repo_root.clone();
                        let rel_d = rel_path.clone();
                        EditorCtxEntry::Action {
                            id: did,
                            label: dlabel.into(),
                            on_click: Box::new(move |this, _, cx| {
                                let effective_ws = ws_id.or_else(|| {
                                    this.workbench.read(cx).registry.active_workspace_id
                                });
                                if let Some(w) = effective_ws {
                                    this.workbench.update(cx, |wb, cx| {
                                        wb.open_git_diff_with_tab(
                                            w,
                                            root_d.clone(),
                                            Some(rel_d.clone()),
                                            false,
                                            kind,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        }
                    })
                    .collect();

                let git_sub_items = vec![
                    EditorCtxEntry::Action {
                        id: "ed-ctx-git-sel-hist",
                        label: sel_hist_label,
                        on_click: Box::new(move |this, _, cx| {
                            this.workbench.update(cx, |wb, cx| {
                                wb.open_line_history_tab(
                                    r_lh.clone(),
                                    p_lh.clone(),
                                    start_ln,
                                    end_ln,
                                    cx,
                                );
                            });
                        }),
                    },
                    EditorCtxEntry::Action {
                        id: "ed-ctx-git-blame",
                        label: "Annotate with Git Blame".into(),
                        on_click: Box::new(move |this, _, cx| {
                            this.workbench.update(cx, |wb, cx| {
                                wb.open_git_blame_tab(
                                    ws_id,
                                    r_bl.clone(),
                                    p_bl.clone(),
                                    Some(start_ln),
                                    cx,
                                );
                            });
                        }),
                    },
                    EditorCtxEntry::Action {
                        id: "ed-ctx-git-file-hist",
                        label: "Show File History".into(),
                        on_click: Box::new(move |this, _, cx| {
                            let effective_ws = ws_id
                                .or_else(|| this.workbench.read(cx).registry.active_workspace_id);
                            if let Some(w) = effective_ws {
                                this.workbench.update(cx, |wb, cx| {
                                    wb.open_git_history_tab(
                                        w,
                                        r_fh.clone(),
                                        Some(p_fh.clone()),
                                        false,
                                        cx,
                                    );
                                });
                            }
                        }),
                    },
                    EditorCtxEntry::Submenu {
                        id: "ed-ctx-git-diff-sub",
                        label: "Diff with...".into(),
                        items: diff_sub_items,
                    },
                    EditorCtxEntry::Separator,
                    EditorCtxEntry::Action {
                        id: "ed-ctx-git-changes",
                        label: "Local Changes & Commit".into(),
                        on_click: Box::new(move |this, _, cx| {
                            let effective_ws = ws_id
                                .or_else(|| this.workbench.read(cx).registry.active_workspace_id);
                            if let Some(w) = effective_ws {
                                this.workbench.update(cx, |wb, cx| {
                                    wb.open_git_view_tab(w, GitViewKind::Changes, cx);
                                });
                            }
                        }),
                    },
                ];

                entries.push(EditorCtxEntry::Separator);
                entries.push(EditorCtxEntry::Submenu {
                    id: "ed-ctx-git-sub",
                    label: "Git".into(),
                    items: git_sub_items,
                });
            }
        }

        let viewport = window.viewport_size();
        let vw = f32::from(viewport.width);
        let pos_x = f32::from(menu.position.x);
        let root_open_left = pos_x + MENU_W > vw - EDGE_MARGIN;
        let root_x = if root_open_left {
            (pos_x - MENU_W).max(EDGE_MARGIN)
        } else {
            pos_x.max(EDGE_MARGIN)
        };
        let root_panel = self.render_editor_menu_panel(
            "root",
            entries,
            0,
            &menu.open_path,
            root_x,
            vw,
            cx,
        );

        Some(
            div()
                .child(
                    deferred(
                        anchored()
                            .position(point(px(0.0), px(0.0)))
                            .child(
                                div()
                                    .id("ed-ctx-backdrop")
                                    .w(viewport.width)
                                    .h(viewport.height)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.context_menu = None;
                                            cx.notify();
                                        }),
                                    )
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(|this, _, _, cx| {
                                            this.context_menu = None;
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    )
                    .with_priority(20),
                )
                .child(
                    deferred(
                        anchored()
                            .anchor(if root_open_left {
                                Anchor::TopRight
                            } else {
                                Anchor::TopLeft
                            })
                            .position(menu.position)
                            .snap_to_window_with_margin(Edges::all(px(EDGE_MARGIN)))
                            .child(root_panel),
                    )
                    .with_priority(21),
                )
                .into_any_element(),
        )
    }

    fn sync_open_count(&mut self, cx: &mut Context<Self>) {
        let count = self.tabs.len();
        if let Some(active_tab) = self.active_index.and_then(|ix| self.tabs.get(ix)) {
            let key = active_tab.path.clone();
            self.tab_mru.retain(|k| k != &key);
            self.tab_mru.insert(0, key);
            if self.tab_mru.len() > 64 {
                self.tab_mru.truncate(64);
            }
        }
        self.tab_mru
            .retain(|k| self.tabs.iter().any(|t| &t.path == k));
        let active_path = self
            .active_index
            .and_then(|ix| self.tabs.get(ix))
            .filter(|t| !t.is_untitled)
            .map(|t| t.path.clone());
        self.workbench.update(cx, |wb, cx| {
            wb.open_editors_count = count;
            wb.set_active_editor_path(active_path, cx);
        });
    }
}

impl Render for EditorPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let active_ix = self.active_index;

        let conflict_active = active_ix
            .and_then(|i| self.tabs.get(i))
            .map(|t| matches!(t.body, TabBody::Code { external_conflict: true, .. }))
            .unwrap_or(false);
        let is_code_or_large = active_ix
            .and_then(|i| self.tabs.get(i))
            .map(|t| matches!(t.body, TabBody::Code { .. } | TabBody::LargeFile { .. }))
            .unwrap_or(false);

        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                // Modern Pill Tab Bar + Compact Icon Toolbar
                h_flex()
                    .w_full()
                    .h(px(crate::ui::HEADER_HEIGHT))
                    .px(px(6.0))
                    .gap_2()
                    .bg(theme.tab_bar)
                    .border_b_1()
                    .border_color(theme.border.opacity(0.75))
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .id("editor-tabs-strip")
                            .flex_1()
                            .gap(px(3.0))
                            .overflow_x_scroll()
                            .items_center()
                            .children(self.tabs.iter().enumerate().map(|(ix, tab)| {
                                let selected = active_ix == Some(ix);
                                let dirty =
                                    matches!(tab.body, TabBody::Code { dirty: true, .. });
                                let conflict = matches!(
                                    tab.body,
                                    TabBody::Code {
                                        external_conflict: true,
                                        ..
                                    }
                                );
                                let tab_icon: IconName = match &tab.body {
                                    TabBody::Diff(_) => IconName::GitCompare,
                                    TabBody::GitHistory(_)
                                    | TabBody::GitBlame(_)
                                    | TabBody::LineHistory(_)
                                    | TabBody::GitWorkbench(_) => IconName::GitBranch,
                                    _ => IconName::FileCode,
                                };
                                let icon_color = match &tab.body {
                                    TabBody::Diff(_)
                                    | TabBody::GitHistory(_)
                                    | TabBody::GitBlame(_)
                                    | TabBody::LineHistory(_)
                                    | TabBody::GitWorkbench(_) => theme.info,
                                    _ if selected => theme.primary,
                                    _ => theme.muted_foreground,
                                };
                                let hover_bg = theme.list_hover;
                                h_flex()
                                    .id(("ed-tab", ix))
                                    .relative()
                                    .px(px(9.0))
                                    .h(px(27.0))
                                    .gap(px(6.0))
                                    .rounded_md()
                                    .items_center()
                                    .cursor_pointer()
                                    .bg(if selected {
                                        theme.tab_active
                                    } else {
                                        transparent_black()
                                    })
                                    .when(selected, |t| {
                                        t.border_1().border_color(theme.border.opacity(0.85))
                                    })
                                    .hover(move |s| {
                                        if selected {
                                            s
                                        } else {
                                            s.bg(hover_bg)
                                        }
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.active_index = Some(ix);
                                        this.sync_open_count(cx);
                                        cx.notify();
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Middle,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.close_tab(ix, cx);
                                        }),
                                    )
                                    .child(Icon::new(tab_icon).xsmall().text_color(icon_color))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(if selected {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if selected {
                                                theme.tab_active_foreground
                                            } else {
                                                theme.tab_foreground
                                            })
                                            .child(tab.title.clone()),
                                    )
                                    .when(conflict, |h| {
                                        h.child(
                                            div()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .rounded_full()
                                                .bg(theme.warning),
                                        )
                                    })
                                    .when(!conflict && dirty, |h| {
                                        h.child(
                                            div()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .rounded_full()
                                                .bg(theme.primary),
                                        )
                                    })
                                    .child(
                                        Button::new(("ed-tab-close", ix))
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .icon(IconName::X)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.close_tab(ix, cx);
                                            })),
                                    )
                            })),
                    )
                    .when(is_code_or_large, |h| {
                        h.child(
                            h_flex()
                                .gap(px(2.0))
                                .items_center()
                                .child(
                                    crate::ui::icon_btn(
                                        "ed-save",
                                        IconName::Save,
                                        "Save File (Ctrl+S)",
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.save_active(false, cx);
                                    })),
                                )
                                .child(
                                    crate::ui::icon_btn(
                                        "ed-fmt",
                                        IconName::WandSparkles,
                                        "Format Document (Shift+Alt+F)",
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.format_active(window, cx);
                                    })),
                                )
                                .child(crate::ui::toolbar_divider(theme))
                                .child(
                                    crate::ui::icon_btn(
                                        "ed-goto",
                                        IconName::Hash,
                                        "Go to Line (Ctrl+G)",
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_goto_bar(window, cx);
                                    })),
                                )
                                .child(
                                    Button::new("ed-outline")
                                        .xsmall()
                                        .cursor_pointer()
                                        .when(self.show_outline, |b| b.primary())
                                        .when(!self.show_outline, |b| b.ghost())
                                        .icon(IconName::ListTree)
                                        .tooltip("Toggle Symbol Outline")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_outline = !this.show_outline;
                                            if this.show_outline {
                                                this.refresh_outline(cx);
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    crate::ui::icon_btn(
                                        "ed-blame",
                                        IconName::GitCommitHorizontal,
                                        "Annotate with Git Blame",
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_blame_for_active(cx);
                                    })),
                                )
                                .child(
                                    crate::ui::icon_btn(
                                        "ed-copy-ref",
                                        IconName::Copy,
                                        "Copy path:line:col reference",
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.copy_active_file_ref(cx);
                                    })),
                                ),
                        )
                    }),
            )
            .when(self.show_goto_bar, |this| {
                this.child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .gap_2()
                        .bg(theme.secondary)
                        .border_b_1()
                        .border_color(theme.border)
                        .child(div().w(px(240.0)).child(Input::new(&self.goto_input).small()))
                        .child(
                            Button::new("ed-goto-submit")
                                .xsmall()
                                .primary()
                                .label("Go")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let raw = this.goto_input.read(cx).value().trim().to_string();
                                    if let Ok(n) = raw.parse::<usize>() {
                                        this.jump_to_line(n.max(1), window, cx);
                                        this.show_goto_bar = false;
                                    }
                                })),
                        ),
                )
            })
            .when(conflict_active, |this| {
                this.child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .bg(theme.warning.opacity(0.2))
                        .border_b_1()
                        .border_color(theme.warning)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("External modification conflict: disk changed while buffer has unsaved edits."),
                        )
                        .child(
                            Button::new("ed-reload-disk")
                                .xsmall()
                                .outline()
                                .label("Reload from Disk")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reload_active_from_disk(window, cx);
                                })),
                        )
                        .child(
                            Button::new("ed-force-save")
                                .xsmall()
                                .danger()
                                .label("Overwrite Disk")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.save_active(true, cx);
                                })),
                        ),
                )
            })
            .when_some(self.status_notice.clone(), |this, notice| {
                this.child(
                    div()
                        .px_2()
                        .py(px(2.0))
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .border_b_1()
                        .border_color(theme.border)
                        .child(notice),
                )
            })
            .child(match active_ix.and_then(|i| self.tabs.get(i)) {
                None => v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .child(
                        v_flex()
                            .w(px(400.0))
                            .p_5()
                            .gap_4()
                            .rounded_xl()
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(theme.border.opacity(0.8))
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                div()
                                                    .w(px(26.0))
                                                    .h(px(26.0))
                                                    .rounded_lg()
                                                    .bg(theme.primary.opacity(0.16))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(
                                                        Icon::new(IconName::Braces)
                                                            .small()
                                                            .text_color(theme.primary),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_base()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.foreground)
                                                    .child("HandsDown"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("Native Rust + GPUI workbench for code, Git & terminal"),
                                    ),
                            )
                            .child(div().h(px(1.0)).w_full().bg(theme.border.opacity(0.6)))
                            .child(
                                v_flex()
                                    .gap_2()
                                    .children(
                                        [
                                            ("Quick Open File", "ctrl-p"),
                                            ("Recent Tabs (Files & Git Views)", "ctrl-e"),
                                            ("Add Directory Workspace", "ctrl-o"),
                                            ("Open in Terminal (Selected Dir)", "ctrl-alt-t"),
                                            ("Global Search", "ctrl-shift-f"),
                                            ("Command Palette", "ctrl-shift-p"),
                                            ("Toggle Terminal", "ctrl-`"),
                                        ]
                                        .into_iter()
                                        .map(|(label, ks)| {
                                            h_flex()
                                                .w_full()
                                                .justify_between()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child(label),
                                                )
                                                .child(crate::ui::keycap_pills(ks, theme))
                                        }),
                                    ),
                            ),
                    )
                    .into_any_element(),
                Some(tab) => match &tab.body {
                    TabBody::Code { editor, .. } => {
                        let editor_for_ctx = editor.clone();
                        let tab_path_ctx = tab.path.clone();
                        let tab_untitled_ctx = tab.is_untitled;
                        h_flex()
                            .flex_1()
                            .size_full()
                            .child(
                                div()
                                    .flex_1()
                                    .size_full()
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            let (start_line, end_line) =
                                                Self::selection_line_range(&editor_for_ctx, cx);
                                            let repo_info = if tab_untitled_ctx {
                                                None
                                            } else {
                                                this.resolve_repo_for_file(&tab_path_ctx, cx)
                                            };
                                            this.context_menu = Some(EditorContextMenuState {
                                                position: ev.position,
                                                file_path: tab_path_ctx.clone(),
                                                is_untitled: tab_untitled_ctx,
                                                start_line,
                                                end_line,
                                                repo_info,
                                                open_path: Vec::new(),
                                            });
                                            cx.notify();
                                        }),
                                    )
                                    .child(Editor::new(editor).bordered(false).h(relative(1.0))),
                            )
                        .when(self.show_outline, |h| {
                            let syms = self.outline_symbols.clone();
                            h.child(
                                v_flex()
                                    .w(px(230.0))
                                    .h_full()
                                    .bg(theme.sidebar)
                                    .border_l_1()
                                    .border_color(theme.border)
                                    .child(
                                        h_flex()
                                            .px_2()
                                            .py_1()
                                            .justify_between()
                                            .border_b_1()
                                            .border_color(theme.border)
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(format!("Outline ({})", syms.len())),
                                            )
                                            .child(
                                                Button::new("ed-outline-ref")
                                                    .xsmall()
                                                    .ghost()
                                                    .label("↻")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.refresh_outline(cx);
                                                        cx.notify();
                                                    })),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .size_full()
                                            .overflow_y_scrollbar()
                                            .id("ed-outline-scroll")
                                            .p_1()
                                            .children(syms.into_iter().enumerate().map(
                                                |(si, sym)| {
                                                    let ln = sym.line;
                                                    h_flex()
                                                        .id(("sym-row", si))
                                                        .pl(px((sym.depth * 10 + 4) as f32))
                                                        .pr_1()
                                                        .py(px(2.0))
                                                        .gap_1()
                                                        .cursor_pointer()
                                                        .hover(|s| s.bg(theme.list_active))
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.jump_to_line(ln, window, cx);
                                                            },
                                                        ))
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(theme.info)
                                                                .child(sym.kind.badge()),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .text_xs()
                                                                .truncate()
                                                                .child(sym.name),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(theme.muted_foreground)
                                                                .child(format!("{ln}")),
                                                        )
                                                },
                                            )),
                                    ),
                            )
                        })
                        .into_any_element()
                    }
                    TabBody::LargeFile {
                        reader,
                        start_line,
                        visible_lines,
                        tail_follow,
                        search_matches,
                    } => {
                        let start = *start_line;
                        let following = *tail_follow;
                        let size_mb = reader.file_size() as f64 / (1024.0 * 1024.0);
                        let lines_clone = visible_lines.clone();
                        let matches_clone = search_matches.clone();

                        v_flex()
                            .flex_1()
                            .size_full()
                            .child(
                                h_flex()
                                    .px_2()
                                    .py_1()
                                    .gap_2()
                                    .items_center()
                                    .bg(theme.secondary)
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(format!("Large File Mode ({size_mb:.2} MB, Read-Only)")),
                                    )
                                    .child(
                                        Button::new("lf-prev")
                                            .xsmall()
                                            .outline()
                                            .label("▲ Prev 80")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.jump_to_line(start.saturating_sub(80) + 1, window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("lf-next")
                                            .xsmall()
                                            .outline()
                                            .label("▼ Next 80")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.jump_to_line(start + 81, window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("lf-tail")
                                            .xsmall()
                                            .label(if following { "Tail: ON" } else { "Tail: OFF" })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(ix) = this.active_index {
                                                    if let Some(TabBody::LargeFile { tail_follow, .. }) =
                                                        this.tabs.get_mut(ix).map(|t| &mut t.body)
                                                    {
                                                        *tail_follow = !*tail_follow;
                                                    }
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div()
                                            .w(px(220.0))
                                            .child(Input::new(&self.large_search_input).small()),
                                    ),
                            )
                            .when(!matches_clone.is_empty(), |this| {
                                this.child(
                                    h_flex()
                                        .px_2()
                                        .py_1()
                                        .gap_2()
                                        .bg(theme.muted)
                                        .child(
                                            div()
                                                .text_xs()
                                                .child(format!("{} matches (click first few to jump):", matches_clone.len())),
                                        )
                                        .children(matches_clone.iter().take(5).enumerate().map(
                                            |(mi, hit)| {
                                                let ln = hit.approx_line.unwrap_or(1);
                                                Button::new(("lf-hit", mi))
                                                    .xsmall()
                                                    .ghost()
                                                    .label(format!("@~L{ln}"))
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        this.jump_to_line(ln, window, cx);
                                                    }))
                                            },
                                        )),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .size_full()
                                    .overflow_scrollbar()
                                    .id("large-file-body")
                                    .p_2()
                                    .font_family(self.workbench.read(cx).config.appearance.mono_font_family.clone())
                                    .children(lines_clone.into_iter().map(|line| {
                                        let suffix = if line.truncated {
                                            format!(" ... [truncated, {} bytes total]", line.total_line_bytes)
                                        } else {
                                            String::new()
                                        };
                                        h_flex()
                                            .min_w_full()
                                            .gap_2()
                                            .text_xs()
                                            .child(
                                                div()
                                                    .w(px(64.0))
                                                    .flex_shrink_0()
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!("{:>7}", line.line_number)),
                                            )
                                            .child(
                                                div()
                                                    .whitespace_nowrap()
                                                    .pr_4()
                                                    .child(format!("{}{}", line.text, suffix)),
                                            )
                                    })),
                            )
                            .into_any_element()
                    }
                    TabBody::Binary { size_bytes } => div()
                        .flex_1()
                        .p_4()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(format!("Binary file ({size_bytes} bytes) — editing disabled."))
                        .into_any_element(),
                    TabBody::Diff(view) => div()
                        .flex_1()
                        .size_full()
                        .overflow_hidden()
                        .child(view.clone())
                        .into_any_element(),
                    TabBody::GitHistory(view) => div()
                        .flex_1()
                        .size_full()
                        .overflow_hidden()
                        .child(view.clone())
                        .into_any_element(),
                    TabBody::GitBlame(view) => div()
                        .flex_1()
                        .size_full()
                        .overflow_hidden()
                        .child(view.clone())
                        .into_any_element(),
                    TabBody::LineHistory(view) => div()
                        .flex_1()
                        .size_full()
                        .overflow_hidden()
                        .child(view.clone())
                        .into_any_element(),
                    TabBody::GitWorkbench(view) => div()
                        .flex_1()
                        .size_full()
                        .overflow_hidden()
                        .child(view.clone())
                        .into_any_element(),
                },
            })
            .when_some(self.render_editor_context_menu(window, cx), |this, cm| {
                this.child(cm)
            })
    }
}
