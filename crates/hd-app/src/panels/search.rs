use crate::state::WorkbenchModel;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::CancelToken;
use hd_search::{
    ReplacePreviewItem, SearchQuery, SearchSummary, apply_replace, preview_replace,
    search_workspace,
};
use std::path::PathBuf;

pub struct SearchPanel {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    query_input: Entity<InputState>,
    include_input: Entity<InputState>,
    exclude_input: Entity<InputState>,
    replace_input: Entity<InputState>,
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

        let sub = cx.subscribe_in(&query_input, window, |this, _, ev, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.run_search(cx);
            }
        });

        Self {
            workbench,
            focus_handle,
            query_input,
            include_input,
            exclude_input,
            replace_input,
            case_sensitive: false,
            whole_word: false,
            is_regex: false,
            show_replace: false,
            searching: false,
            active_cancel: None,
            summary: SearchSummary::default(),
            replace_preview: Vec::new(),
            status_text: "Enter pattern and press Enter".into(),
            _subscriptions: vec![sub],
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
        let roots = self.workbench.read(cx).active_roots();
        let cancel = CancelToken::new();
        self.active_cancel = Some(cancel.clone());
        self.searching = true;
        self.replace_preview.clear();
        self.status_text = "Searching...".into();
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
                            "{} matches in {} files{}",
                            summary.total_matches,
                            summary.files_matched,
                            if summary.truncated { " (capped)" } else { "" }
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

impl Render for SearchPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let primary_root = self.workbench.read(cx).primary_root();

        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .text_color(theme.foreground)
            .child(
                v_flex()
                    .p_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .gap_1()
                            .child(div().flex_1().child(Input::new(&self.query_input).small()))
                            .child(
                                Button::new("srch-go")
                                    .xsmall()
                                    .primary()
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
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("srch-case")
                                    .xsmall()
                                    .label(if self.case_sensitive { "[Aa]" } else { "Aa" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.case_sensitive = !this.case_sensitive;
                                        this.run_search(cx);
                                    })),
                            )
                            .child(
                                Button::new("srch-word")
                                    .xsmall()
                                    .label(if self.whole_word { "[\\b]" } else { "\\b" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.whole_word = !this.whole_word;
                                        this.run_search(cx);
                                    })),
                            )
                            .child(
                                Button::new("srch-regex")
                                    .xsmall()
                                    .label(if self.is_regex { "[.*]" } else { ".*" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.is_regex = !this.is_regex;
                                        this.run_search(cx);
                                    })),
                            )
                            .child(
                                Button::new("srch-repl-toggle")
                                    .xsmall()
                                    .ghost()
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
                                        .label("Preview")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.run_replace_preview(cx);
                                        })),
                                )
                                .child(
                                    Button::new("srch-repl-all")
                                        .xsmall()
                                        .danger()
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
                            .text_color(theme.muted_foreground)
                            .child(self.status_text.clone()),
                    ),
            )
            .child(
                div()
                    .id("search-results-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_1()
                    .when(!self.replace_preview.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .mb_2()
                                .p_1()
                                .rounded_sm()
                                .bg(theme.secondary)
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
                                                .text_color(theme.danger)
                                                .child(format!("- L{}: {}", item.line_number, item.before)),
                                        )
                                        .child(
                                            div()
                                                .text_color(theme.success)
                                                .child(format!("+ L{}: {}", item.line_number, item.after)),
                                        )
                                })),
                        )
                    })
                    .children(self.summary.groups.iter().enumerate().map(|(gi, group)| {
                        let rel = primary_root
                            .as_ref()
                            .and_then(|r| group.path.strip_prefix(r).ok())
                            .unwrap_or(&group.path)
                            .to_string_lossy()
                            .replace('\\', "/");
                        v_flex()
                            .mb_2()
                            .child(
                                h_flex()
                                    .px_1()
                                    .py(px(2.0))
                                    .justify_between()
                                    .bg(theme.secondary.opacity(0.6))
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
                                            .text_color(theme.muted_foreground)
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
                                    .hover(|s| s.bg(theme.list_active))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.workbench.update(cx, |wb, cx| {
                                            wb.open_file(target_path.clone(), Some(line_no), cx);
                                        });
                                    }))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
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
    }
}
