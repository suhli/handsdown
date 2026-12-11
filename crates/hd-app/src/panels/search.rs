use crate::state::{WorkbenchEvent, WorkbenchModel};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::CancelToken;
use hd_search::{
    ReplacePreviewItem, SearchQuery, SearchSummary, apply_replace, preview_replace,
    search_workspace,
};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchScope {
    /// Default: searches the currently focused Workspace
    /// (falling back to the active Editor's workspace or first Directory Workspace).
    FocusedWorkspace,
    /// Searches across all Directory Workspaces in the registry.
    AllWorkspaces,
    /// Searches a specific Workspace by ID.
    Workspace(Uuid),
}

pub struct SearchPanel {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    query_input: Entity<InputState>,
    include_input: Entity<InputState>,
    exclude_input: Entity<InputState>,
    replace_input: Entity<InputState>,
    scope: SearchScope,
    scope_menu_open: bool,
    case_sensitive: bool,
    whole_word: bool,
    is_regex: bool,
    show_replace: bool,
    searching: bool,
    active_cancel: Option<CancelToken>,
    summary: SearchSummary,
    replace_preview: Vec<ReplacePreviewItem>,
    status_text: String,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PanelEvent> for SearchPanel {}

impl Focusable for SearchPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for SearchPanel {
    fn panel_name(&self) -> &'static str {
        "handsdown.search"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for SearchPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Search"
    }
}

impl SearchPanel {
    pub fn new(
        workbench: Entity<WorkbenchModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let query_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search in files (ripgrep)..."));
        let include_input = cx.new(|cx| InputState::new(window, cx).placeholder("Include glob (e.g. *.rs)"));
        let exclude_input = cx.new(|cx| InputState::new(window, cx).placeholder("Exclude glob (e.g. target/**)"));
        let replace_input = cx.new(|cx| InputState::new(window, cx).placeholder("Replace with..."));

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(&query_input, window, |this, _, ev, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.run_search(cx);
            }
        }));
        subs.push(cx.subscribe(&workbench, |this, wb, ev, cx| match ev {
            WorkbenchEvent::ActiveEditorChanged | WorkbenchEvent::WorkspaceChanged => {
                if let SearchScope::Workspace(id) = this.scope {
                    let exists = wb
                        .read(cx)
                        .registry
                        .workspaces
                        .iter()
                        .any(|w| w.id == id && w.has_directories());
                    if !exists {
                        this.scope = SearchScope::FocusedWorkspace;
                    }
                }
                cx.notify();
            }
            _ => {}
        }));

        Self {
            workbench,
            focus_handle,
            query_input,
            include_input,
            exclude_input,
            replace_input,
            scope: SearchScope::FocusedWorkspace,
            scope_menu_open: false,
            case_sensitive: false,
            whole_word: false,
            is_regex: false,
            show_replace: false,
            searching: false,
            active_cancel: None,
            summary: SearchSummary::default(),
            replace_preview: Vec::new(),
            status_text: "Enter pattern and press Enter".into(),
            _subscriptions: subs,
        }
    }

    fn resolve_search_roots(&self, cx: &App) -> (String, Vec<PathBuf>) {
        let wb = self.workbench.read(cx);
        match self.scope {
            SearchScope::FocusedWorkspace => {
                if let Some(ws) = wb.focused_directory_workspace() {
                    (format!("Focused: {}", ws.name), ws.roots.clone())
                } else if let Some(parent) = wb
                    .active_editor_path
                    .as_deref()
                    .and_then(|p| p.parent())
                {
                    let name = parent
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("Folder");
                    (format!("Focused: {name}"), vec![parent.to_path_buf()])
                } else {
                    ("Focused (no folder)".into(), Vec::new())
                }
            }
            SearchScope::AllWorkspaces => {
                let roots = wb.registry.all_directory_roots();
                (format!("All Workspaces ({})", roots.len()), roots)
            }
            SearchScope::Workspace(id) => {
                if let Some(ws) = wb.registry.workspaces.iter().find(|w| w.id == id) {
                    (ws.name.clone(), ws.roots.clone())
                } else if let Some(ws) = wb.focused_directory_workspace() {
                    (format!("Focused: {}", ws.name), ws.roots.clone())
                } else {
                    ("No folder".into(), Vec::new())
                }
            }
        }
    }

    fn select_scope(&mut self, scope: SearchScope, cx: &mut Context<Self>) {
        self.scope = scope;
        self.scope_menu_open = false;
        if !self.query_input.read(cx).value().trim().is_empty() {
            self.run_search(cx);
        } else {
            cx.notify();
        }
    }

    fn build_query(&self, cx: &App) -> SearchQuery {
        let cfg = &self.workbench.read(cx).config.search;
        let include_raw = self.include_input.read(cx).value().to_string();
        let exclude_raw = self.exclude_input.read(cx).value().to_string();
        let include_globs = include_raw
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let mut exclude_globs = cfg.exclude_globs.clone();
        for g in exclude_raw.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
            exclude_globs.push(g.to_string());
        }
        SearchQuery {
            pattern: self.query_input.read(cx).value().to_string(),
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
            is_regex: self.is_regex,
            include_globs,
            exclude_globs,
            respect_gitignore: cfg.respect_gitignore,
            search_hidden: cfg.search_hidden,
            max_results: cfg.max_results,
        }
    }

    pub fn run_search(&mut self, cx: &mut Context<Self>) {
        if let Some(prev) = self.active_cancel.take() {
            prev.cancel();
        }
        let query = self.build_query(cx);
        if query.pattern.is_empty() {
            self.summary = SearchSummary::default();
            self.replace_preview.clear();
            self.status_text = "Enter pattern to search".into();
            cx.notify();
            return;
        }
        let (scope_label, roots) = self.resolve_search_roots(cx);
        if roots.is_empty() {
            self.summary = SearchSummary::default();
            self.replace_preview.clear();
            self.status_text = format!("No searchable directories in {scope_label}");
            cx.notify();
            return;
        }
        let cancel = CancelToken::new();
        self.active_cancel = Some(cancel.clone());
        self.searching = true;
        self.replace_preview.clear();
        self.status_text = format!("Searching {scope_label}...");
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { search_workspace(&roots, &query, &cancel) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.searching = false;
                match res {
                    Ok(summary) => {
                        this.status_text = format!(
                            "{} matches in {} files ({}){}",
                            summary.total_matches,
                            summary.files_matched,
                            scope_label,
                            if summary.truncated { " • capped" } else { "" }
                        );
                        this.summary = summary;
                    }
                    Err(err) => {
                        this.status_text = format!("Search error: {err}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_search(&mut self, cx: &mut Context<Self>) {
        if let Some(tok) = self.active_cancel.take() {
            tok.cancel();
        }
        self.searching = false;
        self.status_text = "Search cancelled".into();
        cx.notify();
    }

    fn run_replace_preview(&mut self, cx: &mut Context<Self>) {
        let query = self.build_query(cx);
        let replacement = self.replace_input.read(cx).value().to_string();
        match preview_replace(&self.summary.groups, &query, &replacement) {
            Ok(items) => {
                self.status_text = format!("Replace preview: {} lines affected", items.len());
                self.replace_preview = items;
            }
            Err(err) => {
                self.status_text = format!("Preview error: {err}");
            }
        }
        cx.notify();
    }

    fn run_replace_apply(&mut self, cx: &mut Context<Self>) {
        let query = self.build_query(cx);
        let replacement = self.replace_input.read(cx).value().to_string();
        match apply_replace(&self.summary.groups, &query, &replacement) {
            Ok(outcome) => {
                self.status_text = format!(
                    "Replaced {} occurrences across {} files",
                    outcome.replacements_made, outcome.files_modified
                );
                self.replace_preview.clear();
                self.run_search(cx);
            }
            Err(err) => {
                self.status_text = format!("Replace failed: {err}");
                cx.notify();
            }
        }
    }
}

impl SearchPanel {
    fn render_scope_dropdown(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.scope_menu_open {
            return None;
        }
        let theme = cx.theme();
        let wb = self.workbench.read(cx);
        let focused_ws_name = wb
            .focused_directory_workspace()
            .map(|w| w.name.clone())
            .unwrap_or_else(|| "none".into());
        let dir_workspaces: Vec<(Uuid, String)> = wb
            .registry
            .workspaces
            .iter()
            .filter(|w| w.has_directories())
            .map(|w| (w.id, w.name.clone()))
            .collect();
        let all_count = wb.registry.all_directory_roots().len();

        let list_active = theme.list_active;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;

        let mut items: Vec<AnyElement> = Vec::new();

        // Option 1: Focused Workspace (default)
        let is_focused = self.scope == SearchScope::FocusedWorkspace;
        items.push(
            h_flex()
                .id("srch-scope-opt-focused")
                .px_2()
                .py_1()
                .gap_2()
                .items_center()
                .rounded_sm()
                .cursor_pointer()
                .bg(if is_focused { list_active } else { transparent_black() })
                .hover(move |s| s.bg(list_active))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.select_scope(SearchScope::FocusedWorkspace, cx);
                    }),
                )
                .child(Icon::new(IconName::Folder).xsmall().text_color(muted))
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(fg)
                        .truncate()
                        .child(format!("Focused Workspace ({focused_ws_name})")),
                )
                .into_any_element(),
        );

        // Option 2: All Workspaces
        let is_all = self.scope == SearchScope::AllWorkspaces;
        items.push(
            h_flex()
                .id("srch-scope-opt-all")
                .px_2()
                .py_1()
                .gap_2()
                .items_center()
                .rounded_sm()
                .cursor_pointer()
                .bg(if is_all { list_active } else { transparent_black() })
                .hover(move |s| s.bg(list_active))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.select_scope(SearchScope::AllWorkspaces, cx);
                    }),
                )
                .child(Icon::new(IconName::Folders).xsmall().text_color(muted))
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(fg)
                        .truncate()
                        .child(format!("All Workspaces ({all_count})")),
                )
                .into_any_element(),
        );

        if !dir_workspaces.is_empty() {
            items.push(div().my(px(2.0)).h(px(1.0)).w_full().bg(border).into_any_element());
            for (ix, (ws_id, ws_name)) in dir_workspaces.into_iter().enumerate() {
                let selected = self.scope == SearchScope::Workspace(ws_id);
                items.push(
                    h_flex()
                        .id(("srch-scope-opt-ws", ix))
                        .px_2()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(if selected { list_active } else { transparent_black() })
                        .hover(move |s| s.bg(list_active))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.select_scope(SearchScope::Workspace(ws_id), cx);
                            }),
                        )
                        .child(Icon::new(IconName::Folder).xsmall().text_color(muted))
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(fg)
                                .truncate()
                                .child(ws_name),
                        )
                        .into_any_element(),
                );
            }
        }

        Some(
            div()
                .absolute()
                .inset_0()
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.scope_menu_open = false;
                                cx.notify();
                            }),
                        ),
                )
                .child(
                    v_flex()
                        .id("srch-scope-menu")
                        .absolute()
                        .top(px(102.0))
                        .left(px(8.0))
                        .right(px(8.0))
                        .max_h(px(260.0))
                        .overflow_y_scroll()
                        .p(px(5.0))
                        .gap(px(2.0))
                        .rounded_lg()
                        .bg(theme.popover)
                        .border_1()
                        .border_color(border)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .children(items),
                )
                .into_any_element(),
        )
    }
}

impl Render for SearchPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (scope_label, active_search_roots) = self.resolve_search_roots(cx);
        let is_all_scope = self.scope == SearchScope::AllWorkspaces;
        let dropdown = self.render_scope_dropdown(cx);

        let theme = cx.theme();
        let bg_sidebar = theme.sidebar;
        let fg = theme.foreground;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let secondary = theme.secondary;
        let list_active = theme.list_active;
        let danger = theme.danger;
        let success = theme.success;

        // Precompute display labels for result groups without holding `wb` read lock across closures
        let group_labels: Vec<String> = {
            let wb = self.workbench.read(cx);
            self.summary
                .groups
                .iter()
                .map(|group| {
                    if let Some(ws) = wb.workspace_for_path(&group.path) {
                        let rel = ws
                            .roots
                            .iter()
                            .find_map(|r| group.path.strip_prefix(r).ok())
                            .unwrap_or(&group.path)
                            .to_string_lossy()
                            .replace('\\', "/");
                        if is_all_scope {
                            format!("[{}] {}", ws.name, rel)
                        } else {
                            rel
                        }
                    } else {
                        active_search_roots
                            .iter()
                            .find_map(|r| group.path.strip_prefix(r).ok())
                            .unwrap_or(&group.path)
                            .to_string_lossy()
                            .replace('\\', "/")
                    }
                })
                .collect()
        };

        v_flex()
            .relative()
            .size_full()
            .bg(bg_sidebar)
            .text_color(fg)
            .child(
                crate::ui::panel_header(theme)
                    .child(crate::ui::panel_header_title("SEARCH", theme)),
            )
            .child(
                v_flex()
                    .p_2()
                    .gap(px(6.0))
                    .border_b_1()
                    .border_color(border.opacity(0.75))
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(div().flex_1().child(Input::new(&self.query_input).small()))
                            .child(
                                Button::new("srch-go")
                                    .xsmall()
                                    .primary()
                                    .cursor_pointer()
                                    .label(if self.searching { "Stop" } else { "Find" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.searching {
                                            this.cancel_search(cx);
                                        } else {
                                            this.run_search(cx);
                                        }
                                    })),
                            ),
                    )
                    .child(
                        // Workspace search scope selector dropdown trigger
                        h_flex()
                            .id("srch-scope-trigger")
                            .w_full()
                            .px_2()
                            .py(px(4.0))
                            .gap_1()
                            .items_center()
                            .justify_between()
                            .rounded_md()
                            .bg(secondary.opacity(0.75))
                            .border_1()
                            .border_color(border.opacity(0.85))
                            .cursor_pointer()
                            .hover(move |s| s.bg(list_active))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.scope_menu_open = !this.scope_menu_open;
                                cx.notify();
                            }))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .gap_1()
                                    .items_center()
                                    .overflow_hidden()
                                    .child(
                                        Icon::new(if is_all_scope {
                                            IconName::Folders
                                        } else {
                                            IconName::Folder
                                        })
                                        .xsmall()
                                        .text_color(muted_fg),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_xs()
                                            .truncate()
                                            .child(scope_label),
                                    ),
                            )
                            .child(Icon::new(IconName::ChevronDown).xsmall().text_color(muted_fg)),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("srch-case")
                                    .xsmall()
                                    .cursor_pointer()
                                    .when(self.case_sensitive, |b| b.primary())
                                    .when(!self.case_sensitive, |b| b.outline())
                                    .label("Aa")
                                    .tooltip("Match Case")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.case_sensitive = !this.case_sensitive;
                                        this.run_search(cx);
                                    })),
                            )
                            .child(
                                Button::new("srch-word")
                                    .xsmall()
                                    .cursor_pointer()
                                    .when(self.whole_word, |b| b.primary())
                                    .when(!self.whole_word, |b| b.outline())
                                    .label("\\b")
                                    .tooltip("Match Whole Word")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.whole_word = !this.whole_word;
                                        this.run_search(cx);
                                    })),
                            )
                            .child(
                                Button::new("srch-regex")
                                    .xsmall()
                                    .cursor_pointer()
                                    .when(self.is_regex, |b| b.primary())
                                    .when(!self.is_regex, |b| b.outline())
                                    .label(".*")
                                    .tooltip("Use Regular Expression")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.is_regex = !this.is_regex;
                                        this.run_search(cx);
                                    })),
                            )
                            .child(
                                Button::new("srch-repl-toggle")
                                    .xsmall()
                                    .cursor_pointer()
                                    .when(self.show_replace, |b| b.primary())
                                    .when(!self.show_replace, |b| b.outline())
                                    .label("Replace")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_replace = !this.show_replace;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(div().flex_1().child(Input::new(&self.include_input).small()))
                            .child(div().flex_1().child(Input::new(&self.exclude_input).small())),
                    )
                    .when(self.show_replace, |this| {
                        this.child(
                            h_flex()
                                .gap_1()
                                .child(div().flex_1().child(Input::new(&self.replace_input).small()))
                                .child(
                                    Button::new("srch-repl-prev")
                                        .xsmall()
                                        .outline()
                                        .cursor_pointer()
                                        .label("Preview")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.run_replace_preview(cx);
                                        })),
                                )
                                .child(
                                    Button::new("srch-repl-all")
                                        .xsmall()
                                        .danger()
                                        .cursor_pointer()
                                        .label("Apply")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.run_replace_apply(cx);
                                        })),
                                ),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(self.status_text.clone()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .size_full()
                    .overflow_y_scrollbar()
                    .id("search-results-scroll")
                    .p_1()
                    .when(!self.replace_preview.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .mb_2()
                                .p_1()
                                .rounded_sm()
                                .bg(secondary)
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Replace Preview"),
                                )
                                .children(self.replace_preview.iter().take(40).map(|item| {
                                    v_flex()
                                        .py(px(2.0))
                                        .text_xs()
                                        .child(
                                            div()
                                                .text_color(danger)
                                                .child(format!("- L{}: {}", item.line_number, item.before)),
                                        )
                                        .child(
                                            div()
                                                .text_color(success)
                                                .child(format!("+ L{}: {}", item.line_number, item.after)),
                                        )
                                })),
                        )
                    })
                    .children(self.summary.groups.iter().enumerate().map(|(gi, group)| {
                        let rel = group_labels
                            .get(gi)
                            .cloned()
                            .unwrap_or_else(|| group.path.to_string_lossy().to_string());
                        v_flex()
                            .mb_2()
                            .child(
                                h_flex()
                                    .px_1()
                                    .py(px(2.0))
                                    .justify_between()
                                    .bg(secondary.opacity(0.6))
                                    .rounded_sm()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .truncate()
                                            .child(rel),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted_fg)
                                            .child(format!("{}", group.matches.len())),
                                    ),
                            )
                            .children(group.matches.iter().take(50).enumerate().map(|(mi, m)| {
                                let target_path: PathBuf = m.path.clone();
                                let line_no = m.line_number;
                                h_flex()
                                    .id(("srch-hit", gi * 1000 + mi))
                                    .px_2()
                                    .py(px(2.0))
                                    .gap_2()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(list_active))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.workbench.update(cx, |wb, cx| {
                                            wb.open_file(target_path.clone(), Some(line_no), cx);
                                        });
                                    }))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted_fg)
                                            .child(format!("{line_no}:")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .truncate()
                                            .child(m.line_text.trim().to_string()),
                                    )
                            }))
                    })),
            )
            .when_some(dropdown, |this, menu| this.child(menu))
    }
}
