use crate::actions::*;
use crate::panels::editor::EditorPanel;
use crate::panels::explorer::ExplorerPanel;
use crate::panels::git::GitPanel;
use crate::panels::search::SearchPanel;
use crate::panels::settings::SettingsPanel;
use crate::panels::terminal::TerminalPanel;
use crate::state::WorkbenchModel;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{DockArea, DockLayout, DockPlacement, DockSkin, panel_handle};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::{CancelToken, ThemePreference, WorkspaceEnv, WorkspaceState};
use hd_search::QuickOpenCandidate;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveOverlay {
    None,
    QuickOpen,
    CommandPalette,
    WorkspaceSwitcher,
}

pub struct WorkbenchView {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    dock_area: Entity<DockArea>,
    _dock_skin: Rc<DockSkin>,
    explorer: Entity<ExplorerPanel>,
    search: Entity<SearchPanel>,
    editor: Entity<EditorPanel>,
    git: Entity<GitPanel>,
    terminal: Entity<TerminalPanel>,
    settings: Entity<SettingsPanel>,
    overlay: ActiveOverlay,
    overlay_input: Entity<InputState>,
    quick_open_results: Vec<QuickOpenCandidate>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for WorkbenchView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl WorkbenchView {
    pub fn new(
        initial_root: Option<PathBuf>,
        boot_started: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let workbench = cx.new(|_| WorkbenchModel::new(initial_root, boot_started));

        // Apply configured theme immediately
        let theme_pref = workbench.read(cx).config.appearance.theme;
        match theme_pref {
            ThemePreference::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
            ThemePreference::Light => Theme::change(ThemeMode::Light, Some(window), cx),
            ThemePreference::System => Theme::sync_system_appearance(Some(window), cx),
        }

        let explorer = cx.new(|cx| ExplorerPanel::new(workbench.clone(), window, cx));
        let search = cx.new(|cx| SearchPanel::new(workbench.clone(), window, cx));
        let editor = cx.new(|cx| EditorPanel::new(workbench.clone(), window, cx));
        let git = cx.new(|cx| GitPanel::new(workbench.clone(), window, cx));
        let terminal = cx.new(|cx| TerminalPanel::new(workbench.clone(), window, cx));
        let settings = cx.new(|cx| SettingsPanel::new(workbench.clone(), window, cx));

        let (dock_area, dock_skin) = DockSkin::dock_area("handsdown-main", Some(1), window, cx);
        let left_layout = DockLayout::tabs()
            .panel_view(panel_handle(explorer.clone()), cx)
            .panel_view(panel_handle(search.clone()), cx);
        let center_layout = DockLayout::tabs()
            .panel_view(panel_handle(editor.clone()), cx)
            .panel_view(panel_handle(git.clone()), cx)
            .panel_view(panel_handle(settings.clone()), cx);
        let bottom_layout = DockLayout::tabs().panel_view(panel_handle(terminal.clone()), cx);

        dock_area.update(cx, |area, cx| {
            area.set_center(center_layout, window, cx);
            area.set_dock(DockPlacement::Left, left_layout, window, cx);
            area.set_dock_size(DockPlacement::Left, px(260.0), window, cx);
            area.set_dock(DockPlacement::Bottom, bottom_layout, window, cx);
            area.set_dock_size(DockPlacement::Bottom, px(260.0), window, cx);
        });

        let overlay_input = cx.new(|cx| InputState::new(window, cx).placeholder("Type to search..."));

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(&overlay_input, window, |this, input, ev, window, cx| {
            match ev {
                InputEvent::Change => {
                    if this.overlay == ActiveOverlay::QuickOpen {
                        let q = input.read(cx).value().to_string();
                        this.update_quick_open_matches(&q, cx);
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    if this.overlay == ActiveOverlay::QuickOpen {
                        if let Some(first) = this.quick_open_results.first().cloned() {
                            this.overlay = ActiveOverlay::None;
                            this.workbench.update(cx, |wb, cx| {
                                wb.open_file(first.abs_path, None, cx);
                            });
                            this.select_panel(&this.editor.clone(), window, cx);
                        }
                    }
                    cx.notify();
                }
                _ => {}
            }
        }));

        // Non-blocking startup: defer ConPTY spawn, WSL discovery, FS watcher, and initial Git status!
        let wb_bg = workbench.clone();
        let git_bg = git.clone();
        let term_bg = terminal.clone();
        cx.spawn(async move |_, cx| {
            // Defer initial terminal ConPTY spawn past first frame paint
            cx.background_executor()
                .timer(Duration::from_millis(60))
                .await;
            let _ = term_bg.update(cx, |t, cx| {
                t.ensure_initial_tab(cx);
            });
            let wsl_profiles = cx
                .background_executor()
                .spawn(async move { hd_terminal::discover_wsl_profiles() })
                .await;
            let _ = wb_bg.update(cx, |wb, cx| {
                wb.merge_discovered_wsl_profiles(wsl_profiles, cx);
                wb.start_watcher();
            });
            let _ = git_bg.update(cx, |g, cx| {
                g.refresh_status_only(cx);
            });
        })
        .detach();

        // Adaptive-backoff event-coalescing ticker: 16ms during active terminal output,
        // backing off to 250ms when completely idle so idle CPU stays near 0%.
        cx.spawn(async move |this, cx| {
            let mut interval_ms: u64 = 16;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(interval_ms))
                    .await;
                let res = this.update(cx, |this, cx| {
                    let term_dirty = this.terminal.update(cx, |t, cx| t.poll_dirty(cx));
                    this.workbench.update(cx, |wb, cx| wb.poll_watcher(cx));
                    this.editor.update(cx, |ed, cx| ed.poll_large_file_tail(cx));
                    term_dirty
                });
                match res {
                    Ok(true) => interval_ms = 16,
                    Ok(false) => interval_ms = (interval_ms.saturating_mul(2)).min(250),
                    Err(_) => break,
                }
            }
        })
        .detach();

        // Persist terminal reflow snapshots & workspace state cleanly on application quit
        let term_quit = terminal.clone();
        let wb_quit = workbench.clone();
        subs.push(cx.on_app_quit(move |_, cx| {
            term_quit.read(cx).save_all_snapshots(cx);
            let wb = wb_quit.read(cx);
            let _ = wb.registry.save_to(&wb.registry_path);
            async {}
        }));

        // Record true post-initialization startup latency
        let elapsed = boot_started.elapsed().as_millis();
        workbench.update(cx, |wb, _| {
            wb.startup_ms = elapsed;
        });

        Self {
            workbench,
            focus_handle,
            dock_area,
            _dock_skin: dock_skin,
            explorer,
            search,
            editor,
            git,
            terminal,
            settings,
            overlay: ActiveOverlay::None,
            overlay_input,
            quick_open_results: Vec::new(),
            _subscriptions: subs,
        }
    }

    fn select_panel<P: gpui_kit::component::dock::BasePanel>(
        &self,
        panel: &Entity<P>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = gpui_kit::component::dock::PanelId::from(panel.entity_id());
        self.dock_area.update(cx, |area, cx| {
            area.select_panel(id, window, cx);
        });
    }

    fn open_overlay(
        &mut self,
        which: ActiveOverlay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay = which;
        self.overlay_input.update(cx, |inp, cx| {
            inp.set_value("", window, cx);
        });
        if which == ActiveOverlay::QuickOpen {
            let roots = self.workbench.read(cx).active_roots();
            let respect_gi = self.workbench.read(cx).config.search.respect_gitignore;
            self.workbench
                .read(cx)
                .quick_open_cache
                .lock()
                .refresh_if_needed(&roots, respect_gi, &CancelToken::new());
            self.update_quick_open_matches("", cx);
        }
        cx.notify();
    }

    fn update_quick_open_matches(&mut self, query: &str, cx: &App) {
        self.quick_open_results = self
            .workbench
            .read(cx)
            .quick_open_cache
            .lock()
            .fuzzy_match(query, 30);
    }

    fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = match self.workbench.read(cx).config.appearance.theme {
            ThemePreference::Dark => ThemePreference::Light,
            ThemePreference::Light | ThemePreference::System => ThemePreference::Dark,
        };
        match next {
            ThemePreference::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
            ThemePreference::Light => Theme::change(ThemeMode::Light, Some(window), cx),
            ThemePreference::System => Theme::sync_system_appearance(Some(window), cx),
        }
        self.workbench.update(cx, |wb, cx| {
            wb.config.appearance.theme = next;
            wb.save_config(cx);
        });
        cx.notify();
    }

    fn render_overlay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.overlay == ActiveOverlay::None {
            return None;
        }
        let theme = cx.theme();
        let query = self.overlay_input.read(cx).value().to_lowercase();

        let body: AnyElement = match self.overlay {
            ActiveOverlay::None => return None,
            ActiveOverlay::QuickOpen => v_flex()
                .max_h(px(360.0))
                .id("qo-list")
                .overflow_y_scroll()
                .children(self.quick_open_results.iter().enumerate().map(|(ix, item)| {
                    let abs = item.abs_path.clone();
                    h_flex()
                        .id(("qo-item", ix))
                        .px_2()
                        .py_1()
                        .justify_between()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.list_active))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.overlay = ActiveOverlay::None;
                            this.workbench.update(cx, |wb, cx| {
                                wb.open_file(abs.clone(), None, cx);
                            });
                            this.select_panel(&this.editor.clone(), window, cx);
                            cx.notify();
                        }))
                        .child(div().text_xs().child(item.rel_path.clone()))
                }))
                .into_any_element(),
            ActiveOverlay::CommandPalette => {
                let commands: Vec<(&'static str, &'static str)> = vec![
                    ("Quick Open File", "Ctrl+P"),
                    ("Global Search (ripgrep)", "Ctrl+Shift+F"),
                    ("Save Active File", "Ctrl+S"),
                    ("Format Active Document", "Shift+Alt+F"),
                    ("Toggle Bottom Terminal Dock", "Ctrl+`"),
                    ("New Terminal Tab", ""),
                    ("Clear Terminal Buffer & Snapshot", "Ctrl+Shift+K"),
                    ("Focus Git & Review Panel", "Ctrl+Shift+G"),
                    ("Create Agent Review Baseline", ""),
                    ("Switch Workspace", "Ctrl+Alt+W"),
                    ("Toggle Dark / Light Theme", ""),
                    ("Open Settings & Keybindings", "Ctrl+,"),
                    ("Toggle Performance Diagnostics", ""),
                ];
                v_flex()
                    .max_h(px(360.0))
                    .id("cmd-list")
                    .overflow_y_scroll()
                    .children(
                        commands
                            .into_iter()
                            .filter(|(label, _)| {
                                query.is_empty() || label.to_lowercase().contains(&query)
                            })
                            .enumerate()
                            .map(|(ix, (label, shortcut))| {
                                h_flex()
                                    .id(("cp-item", ix))
                                    .px_2()
                                    .py_1()
                                    .justify_between()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.list_active))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.overlay = ActiveOverlay::None;
                                        match label {
                                            "Quick Open File" => {
                                                this.open_overlay(ActiveOverlay::QuickOpen, window, cx)
                                            }
                                            "Global Search (ripgrep)" => {
                                                this.select_panel(&this.search.clone(), window, cx)
                                            }
                                            "Save Active File" => {
                                                this.editor.update(cx, |e, cx| e.save_active(false, cx))
                                            }
                                            "Format Active Document" => {
                                                this.editor.update(cx, |e, cx| e.format_active(window, cx))
                                            }
                                            "Toggle Bottom Terminal Dock" => {
                                                this.dock_area.update(cx, |a, cx| {
                                                    a.toggle_dock(DockPlacement::Bottom, window, cx)
                                                })
                                            }
                                            "New Terminal Tab" => {
                                                this.terminal.update(cx, |t, cx| t.spawn_new_tab(None, cx))
                                            }
                                            "Clear Terminal Buffer & Snapshot" => {
                                                this.terminal.update(cx, |t, cx| t.clear_active_buffer(cx))
                                            }
                                            "Focus Git & Review Panel" => {
                                                this.select_panel(&this.git.clone(), window, cx)
                                            }
                                            "Create Agent Review Baseline" => {
                                                this.select_panel(&this.git.clone(), window, cx);
                                                this.git.update(cx, |g, cx| g.create_review_baseline(cx));
                                            }
                                            "Switch Workspace" => {
                                                this.open_overlay(ActiveOverlay::WorkspaceSwitcher, window, cx)
                                            }
                                            "Toggle Dark / Light Theme" => this.toggle_theme(window, cx),
                                            "Open Settings & Keybindings" => {
                                                this.select_panel(&this.settings.clone(), window, cx)
                                            }
                                            "Toggle Performance Diagnostics" => {
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.config.performance.show_diagnostics =
                                                        !wb.config.performance.show_diagnostics;
                                                    wb.save_config(cx);
                                                })
                                            }
                                            _ => {}
                                        }
                                        cx.notify();
                                    }))
                                    .child(div().text_xs().child(label))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(shortcut),
                                    )
                            }),
                    )
                    .into_any_element()
            }
            ActiveOverlay::WorkspaceSwitcher => {
                let workspaces = self.workbench.read(cx).registry.workspaces.clone();
                let active_id = self.workbench.read(cx).registry.active_workspace_id;
                v_flex()
                    .max_h(px(360.0))
                    .gap_1()
                    .child(
                        h_flex()
                            .px_2()
                            .py_1()
                            .justify_between()
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child("Recent & Favorite Workspaces"))
                            .child(
                                Button::new("ws-new-term")
                                    .xsmall()
                                    .outline()
                                    .label("+ Pure Terminal Workspace")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let ws = WorkspaceState::new_terminal_only(
                                            "Terminal Only",
                                            WorkspaceEnv::Local,
                                        );
                                        this.overlay = ActiveOverlay::None;
                                        this.workbench.update(cx, |wb, cx| {
                                            wb.add_and_switch_workspace(ws, cx);
                                        });
                                        cx.notify();
                                    })),
                            ),
                    )
                    .children(workspaces.into_iter().enumerate().map(|(ix, ws)| {
                        let id = ws.id;
                        let is_active = Some(id) == active_id;
                        let star = if ws.favorite { "★" } else { "☆" };
                        h_flex()
                            .id(("ws-item", ix))
                            .px_2()
                            .py_1()
                            .justify_between()
                            .cursor_pointer()
                            .bg(if is_active { theme.list_active } else { gpui_kit::transparent_black() })
                            .hover(|s| s.bg(theme.list_active))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.overlay = ActiveOverlay::None;
                                this.workbench.update(cx, |wb, cx| {
                                    wb.switch_workspace(id, cx);
                                });
                                cx.notify();
                            }))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Button::new(("ws-star", ix))
                                            .xsmall()
                                            .ghost()
                                            .label(star)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.registry.toggle_favorite(id);
                                                    let _ = wb.registry.save_to(&wb.registry_path);
                                                    cx.notify();
                                                });
                                            })),
                                    )
                                    .child(div().text_xs().child(ws.name)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(match ws.env {
                                        WorkspaceEnv::Local => "Local".into(),
                                        WorkspaceEnv::Wsl { distro, .. } => format!("WSL:{distro}"),
                                        WorkspaceEnv::Ssh { host, .. } => format!("SSH:{host}"),
                                    }),
                            )
                    }))
                    .into_any_element()
            }
        };

        let header = match self.overlay {
            ActiveOverlay::QuickOpen => "Quick Open (Ctrl+P)",
            ActiveOverlay::CommandPalette => "Command Palette (Ctrl+Shift+P)",
            ActiveOverlay::WorkspaceSwitcher => "Switch Workspace (Ctrl+Alt+W)",
            ActiveOverlay::None => "",
        };

        Some(
            div()
                .absolute()
                .inset_0()
                .bg(gpui_kit::black().opacity(0.42))
                .flex()
                .justify_center()
                .pt(px(64.0))
                .child(
                    v_flex()
                        .w(px(560.0))
                        .bg(theme.background)
                        .border_1()
                        .border_color(theme.border)
                        .rounded_md()
                        .shadow_lg()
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
                                        .child(header),
                                )
                                .child(
                                    Button::new("ov-close")
                                        .xsmall()
                                        .ghost()
                                        .label("Esc")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.overlay = ActiveOverlay::None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(Input::new(&self.overlay_input).small())
                        .child(body),
                )
                .into_any_element(),
        )
    }
}

impl Render for WorkbenchView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let wb = self.workbench.read(cx);
        let ws_name = wb
            .active_workspace()
            .map(|w| w.name.clone())
            .unwrap_or_else(|| "HandsDown".into());
        let env_badge = match wb.active_workspace().map(|w| &w.env) {
            Some(WorkspaceEnv::Wsl { distro, .. }) => format!("WSL: {distro}"),
            Some(WorkspaceEnv::Ssh { host, .. }) => format!("SSH: {host}"),
            _ => "Local".into(),
        };
        let status_msg = wb.status_message.clone();
        let show_diag = wb.config.performance.show_diagnostics;
        let diag = wb.diagnostics();
        let branch_badge = self.git.read(cx).branch_badge();
        let file_info = self.editor.read(cx).active_file_summary(cx);

        v_flex()
            .size_full()
            .relative()
            .track_focus(&self.focus_handle)
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_action(cx.listener(|this, _: &QuickOpen, window, cx| {
                this.open_overlay(ActiveOverlay::QuickOpen, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CommandPalette, window, cx| {
                this.open_overlay(ActiveOverlay::CommandPalette, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchWorkspace, window, cx| {
                this.open_overlay(ActiveOverlay::WorkspaceSwitcher, window, cx);
            }))
            .on_action(cx.listener(|this, _: &GlobalSearch, window, cx| {
                this.dock_area.update(cx, |a, cx| {
                    if !a.is_dock_open(DockPlacement::Left) {
                        a.toggle_dock(DockPlacement::Left, window, cx);
                    }
                });
                this.select_panel(&this.search.clone(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusExplorer, window, cx| {
                this.select_panel(&this.explorer.clone(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusGit, window, cx| {
                this.select_panel(&this.git.clone(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.select_panel(&this.settings.clone(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTerminal, window, cx| {
                this.dock_area.update(cx, |a, cx| {
                    a.toggle_dock(DockPlacement::Bottom, window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &SaveFile, _, cx| {
                this.editor.update(cx, |e, cx| e.save_active(false, cx));
            }))
            .on_action(cx.listener(|this, _: &FormatDocument, window, cx| {
                this.editor.update(cx, |e, cx| e.format_active(window, cx));
            }))
            .on_action(cx.listener(|this, _: &ClearTerminalBuffer, _, cx| {
                this.terminal.update(cx, |t, cx| t.clear_active_buffer(cx));
            }))
            .on_action(cx.listener(|this, _: &CopyFileRef, _, cx| {
                this.editor.update(cx, |e, cx| e.copy_active_file_ref(cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleTheme, window, cx| {
                this.toggle_theme(window, cx);
            }))
            .on_action(cx.listener(|this, _: &RefreshGit, _, cx| {
                this.workbench.update(cx, |_, cx| {
                    cx.emit(crate::state::WorkbenchEvent::GitRefreshRequested);
                });
            }))
            .on_action(cx.listener(|this, _: &CreateReviewBaseline, window, cx| {
                this.select_panel(&this.git.clone(), window, cx);
                this.git.update(cx, |g, cx| g.create_review_baseline(cx));
            }))
            .on_action(cx.listener(|this, _: &NewTerminalTab, _, cx| {
                this.terminal.update(cx, |t, cx| t.spawn_new_tab(None, cx));
            }))
            .on_action(cx.listener(|this, _: &DismissOverlay, _, cx| {
                if this.overlay != ActiveOverlay::None {
                    this.overlay = ActiveOverlay::None;
                    cx.notify();
                }
            }))
            .child(
                // Main body: Activity Bar + DockArea
                h_flex()
                    .flex_1()
                    .size_full()
                    .overflow_hidden()
                    .child(
                        // Compact Activity Bar
                        v_flex()
                            .w(px(44.0))
                            .h_full()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .bg(theme.tab_bar)
                            .border_r_1()
                            .border_color(theme.border)
                            .child(
                                v_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Button::new("act-exp")
                                            .xsmall()
                                            .ghost()
                                            .label("Files")
                                            .tooltip("Explorer (Ctrl+Shift+E)")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.select_panel(&this.explorer.clone(), w, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("act-srch")
                                            .xsmall()
                                            .ghost()
                                            .label("Find")
                                            .tooltip("Global Search (Ctrl+Shift+F)")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.select_panel(&this.search.clone(), w, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("act-edit")
                                            .xsmall()
                                            .ghost()
                                            .label("Code")
                                            .tooltip("Editor")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.select_panel(&this.editor.clone(), w, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("act-git")
                                            .xsmall()
                                            .ghost()
                                            .label("Git")
                                            .tooltip("Git & Agent Review (Ctrl+Shift+G)")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.select_panel(&this.git.clone(), w, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("act-term")
                                            .xsmall()
                                            .ghost()
                                            .label(">_")
                                            .tooltip("Toggle Terminal (Ctrl+`)")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.dock_area.update(cx, |a, cx| {
                                                    a.toggle_dock(DockPlacement::Bottom, w, cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("act-qo")
                                            .xsmall()
                                            .ghost()
                                            .label("Open")
                                            .tooltip("Quick Open (Ctrl+P)")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.open_overlay(ActiveOverlay::QuickOpen, w, cx);
                                            })),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Button::new("act-cmd")
                                            .xsmall()
                                            .ghost()
                                            .label("Cmd")
                                            .tooltip("Command Palette (Ctrl+Shift+P)")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.open_overlay(
                                                    ActiveOverlay::CommandPalette,
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new("act-theme")
                                            .xsmall()
                                            .ghost()
                                            .label("☀/☾")
                                            .tooltip("Switch Light / Dark Theme")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.toggle_theme(w, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("act-set")
                                            .xsmall()
                                            .ghost()
                                            .label("⚙")
                                            .tooltip("Settings & Keybindings (Ctrl+,)")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.select_panel(&this.settings.clone(), w, cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(div().flex_1().size_full().child(self.dock_area.clone())),
            )
            .child(
                // Compact Status Bar
                h_flex()
                    .w_full()
                    .h(px(24.0))
                    .px_2()
                    .justify_between()
                    .items_center()
                    .bg(theme.tab_bar)
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(
                                Button::new("sb-ws")
                                    .xsmall()
                                    .ghost()
                                    .label(format!("{ws_name} [{env_badge}]"))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.open_overlay(ActiveOverlay::WorkspaceSwitcher, w, cx);
                                    })),
                            )
                            .child(
                                Button::new("sb-git")
                                    .xsmall()
                                    .ghost()
                                    .label(format!("⎇ {branch_badge}"))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.select_panel(&this.git.clone(), w, cx);
                                    })),
                            )
                            .child(div().text_color(theme.muted_foreground).child(status_msg)),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .when(show_diag, |h| {
                                h.child(
                                    div()
                                        .text_color(theme.info)
                                        .child(format!(
                                            "Boot {}ms • Dirs {} • Terms {}",
                                            diag.startup_ms,
                                            diag.dir_cache.entries,
                                            diag.active_terminals
                                        )),
                                )
                            })
                            .when_some(file_info, |h, (meta, _, ln, col)| {
                                h.child(
                                    div()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("Ln {ln}, Col {col} • {meta}")),
                                )
                            }),
                    ),
            )
            .when_some(self.render_overlay(cx), |this, ov| this.child(ov))
    }
}
