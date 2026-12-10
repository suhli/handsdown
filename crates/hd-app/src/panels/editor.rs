use crate::panels::git::GitPanel;
use crate::panels::git_views::{
    DiffTabRequest, DiffTabView, GitHistoryTabRequest, GitHistoryTabView, HistoryPickerMode,
};
use crate::state::{WorkbenchEvent, WorkbenchModel};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState, Position};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::CancelToken;
use hd_fs::{
    DecodedTextMeta, DocumentSymbol, FileFingerprint, LargeFileLine, LargeFileReader, SaveOutcome,
    TailUpdate, detect_language_from_path, extract_symbols, format_with_external_tool,
    load_document, save_document_safe,
};
use std::path::PathBuf;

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
    GitWorkbench(Entity<GitPanel>),
}

pub struct OpenTab {
    pub path: PathBuf,
    pub title: String,
    pub is_untitled: bool,
    pub body: TabBody,
}

pub struct EditorPanel {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    tabs: Vec<OpenTab>,
    active_index: Option<usize>,
    closed_history: Vec<PathBuf>,
    untitled_seq: usize,
    goto_input: Entity<InputState>,
    show_goto_bar: bool,
    show_outline: bool,
    outline_symbols: Vec<DocumentSymbol>,
    large_search_input: Entity<InputState>,
    status_notice: Option<String>,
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
                    commit_own_diff,
                } => {
                    this.open_diff_tab(
                        DiffTabRequest {
                            repo_root: repo_root.clone(),
                            rel_path: rel_path.clone(),
                            is_dir: *is_dir,
                            rev: rev.clone(),
                            rev_label: rev_label.clone(),
                            commit_own_diff: *commit_own_diff,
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
            closed_history: Vec::new(),
            untitled_seq: 0,
            goto_input,
            show_goto_bar: false,
            show_outline: false,
            outline_symbols: Vec::new(),
            large_search_input,
            status_notice: None,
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
        let wb = self.workbench.clone();
        let view = cx.new(|cx| DiffTabView::new(wb, request, cx));
        self.tabs.push(OpenTab {
            path: key,
            title,
            is_untitled: true,
            body: TabBody::Diff(view),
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
        let wb = self.workbench.clone();
        let view = cx.new(|cx| GitHistoryTabView::new(wb, request, cx));
        if let Some(existing_ix) = self.tabs.iter().position(|t| t.path == key) {
            self.tabs[existing_ix].title = title;
            self.tabs[existing_ix].body = TabBody::GitHistory(view);
            self.active_index = Some(existing_ix);
        } else {
            self.tabs.push(OpenTab {
                path: key,
                title,
                is_untitled: true,
                body: TabBody::GitHistory(view),
            });
            self.active_index = Some(self.tabs.len() - 1);
        }
        self.status_notice = None;
        self.sync_open_count(cx);
        cx.notify();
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
                    self.tabs.push(OpenTab {
                        path,
                        title,
                        is_untitled: false,
                        body: TabBody::Binary {
                            size_bytes: doc.fingerprint.len,
                        },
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

    pub fn reopen_last_closed_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.closed_history.pop() {
            if path.exists() {
                self.open_path(path, None, window, cx);
            }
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
            TabBody::Binary { .. }
            | TabBody::Diff(_)
            | TabBody::GitHistory(_)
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
        if !removed.is_untitled {
            self.closed_history.push(removed.path);
            if self.closed_history.len() > 20 {
                self.closed_history.remove(0);
            }
        }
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

    fn sync_open_count(&self, cx: &mut Context<Self>) {
        let count = self.tabs.len();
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                // Tab bar + Editor actions
                h_flex()
                    .w_full()
                    .h(px(30.0))
                    .bg(theme.tab_bar)
                    .border_b_1()
                    .border_color(theme.border)
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .id("editor-tabs-strip")
                            .flex_1()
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
                                let label = if conflict {
                                    format!("⚠ {}", tab.title)
                                } else if dirty {
                                    format!("● {}", tab.title)
                                } else {
                                    tab.title.clone()
                                };
                                let tab_icon: Option<IconName> = match &tab.body {
                                    TabBody::Diff(_) => Some(IconName::GitCompare),
                                    TabBody::GitHistory(_) | TabBody::GitWorkbench(_) => {
                                        Some(IconName::GitBranch)
                                    }
                                    _ => None,
                                };
                                h_flex()
                                    .id(("ed-tab", ix))
                                    .px_2()
                                    .h(px(29.0))
                                    .gap_1()
                                    .items_center()
                                    .cursor_pointer()
                                    .border_r_1()
                                    .border_color(theme.border)
                                    .bg(if selected {
                                        theme.tab_active
                                    } else {
                                        theme.tab_bar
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
                                    .when_some(tab_icon, |h, icon| {
                                        h.child(Icon::new(icon).xsmall().text_color(theme.info))
                                    })
                                    .child(div().text_xs().child(label))
                                    .child(
                                        Button::new(("ed-tab-close", ix))
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .label("×")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.close_tab(ix, cx);
                                            })),
                                    )
                            })),
                    )
                    .when(is_code_or_large, |h| {
                        h.child(
                            h_flex()
                                .px_1()
                                .gap_1()
                                .items_center()
                                .child(
                                    Button::new("ed-save")
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .label("Save")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.save_active(false, cx);
                                        })),
                                )
                                .child(
                                    Button::new("ed-fmt")
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .label("Fmt")
                                        .tooltip("Format Document via configured external formatter")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.format_active(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("ed-goto")
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .label(":Line")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.toggle_goto_bar(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("ed-outline")
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .label(if self.show_outline { "[Outline]" } else { "Outline" })
                                        .tooltip("On-demand Symbol Outline for current file")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_outline = !this.show_outline;
                                            if this.show_outline {
                                                this.refresh_outline(cx);
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("ed-copy-ref")
                                        .xsmall()
                                        .ghost()
                                        .cursor_pointer()
                                        .label("Copy Ref")
                                        .tooltip("Copy path:line:col")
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
                    .gap_2()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("HandsDown Workbench"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Ctrl+P Quick Open • Ctrl+Shift+F Global Search • Ctrl+Shift+P Command Palette • Ctrl+` Terminal"),
                    )
                    .into_any_element(),
                Some(tab) => match &tab.body {
                    TabBody::Code { editor, .. } => h_flex()
                        .flex_1()
                        .size_full()
                        .child(
                            div()
                                .flex_1()
                                .size_full()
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
                                            .id("ed-outline-scroll")
                                            .flex_1()
                                            .overflow_y_scroll()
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
                        .into_any_element(),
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
                                    .id("large-file-body")
                                    .flex_1()
                                    .overflow_y_scroll()
                                    .p_2()
                                    .font_family(self.workbench.read(cx).config.appearance.mono_font_family.clone())
                                    .children(lines_clone.into_iter().map(|line| {
                                        let suffix = if line.truncated {
                                            format!(" ... [truncated, {} bytes total]", line.total_line_bytes)
                                        } else {
                                            String::new()
                                        };
                                        h_flex()
                                            .gap_2()
                                            .text_xs()
                                            .child(
                                                div()
                                                    .w(px(64.0))
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!("{:>7}", line.line_number)),
                                            )
                                            .child(div().flex_1().child(format!("{}{}", line.text, suffix)))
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
                    TabBody::GitWorkbench(view) => div()
                        .flex_1()
                        .size_full()
                        .overflow_hidden()
                        .child(view.clone())
                        .into_any_element(),
                },
            })
    }
}
