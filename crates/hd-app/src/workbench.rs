use crate::actions::*;
use crate::panels::editor::{EditorPanel, RecentTabKind};
use crate::panels::explorer::ExplorerPanel;
use crate::panels::git::{GitPanel, GitSubTab};
use crate::panels::search::SearchPanel;
use crate::panels::settings::SettingsPanel;
use crate::panels::source_control::SourceControlPanel;
use crate::panels::terminal::TerminalPanel;
use crate::state::{GitQuickOp, GitViewKind, WorkbenchEvent, WorkbenchModel};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::{CancelToken, ThemePreference, WorkspaceEnv, WorkspaceTreeItem};
use hd_search::QuickOpenCandidate;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveOverlay {
    None,
    QuickOpen,
    RecentTabs,
    CommandPalette,
    WorkspaceSwitcher,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftSidebarTab {
    Workspace,
    Search,
    SourceControl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainViewTab {
    Editor,
    Settings,
}

pub struct WorkbenchView {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    active_sidebar: LeftSidebarTab,
    left_sidebar_open: bool,
    active_main: MainViewTab,
    terminal_open: bool,
    explorer: Entity<ExplorerPanel>,
    search: Entity<SearchPanel>,
    source_control: Entity<SourceControlPanel>,
    editor: Entity<EditorPanel>,
    git: Entity<GitPanel>,
    terminal: Entity<TerminalPanel>,
    settings: Entity<SettingsPanel>,
    overlay: ActiveOverlay,
    overlay_input: Entity<InputState>,
    /// Optional parent WorkspaceGroup selected when creating a new Group or Workspace inside the switcher.
    selected_parent_group: Option<Uuid>,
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

        // Apply HandsDown modern layered theme and custom keybindings immediately
        let theme_pref = workbench.read(cx).config.appearance.theme;
        let kb_rules = workbench.read(cx).config.keybindings.clone();
        crate::actions::apply_config_keybindings(&kb_rules, cx);
        crate::ui::apply_handsdown_theme(theme_pref, Some(window), cx);

        let explorer = cx.new(|cx| ExplorerPanel::new(workbench.clone(), window, cx));
        let search = cx.new(|cx| SearchPanel::new(workbench.clone(), window, cx));
        let source_control = cx.new(|cx| SourceControlPanel::new(workbench.clone(), window, cx));
        let editor = cx.new(|cx| EditorPanel::new(workbench.clone(), window, cx));
        let git = cx.new(|cx| GitPanel::new(workbench.clone(), window, cx));
        let terminal = cx.new(|cx| TerminalPanel::new(workbench.clone(), window, cx));
        let settings = cx.new(|cx| SettingsPanel::new(workbench.clone(), window, cx));

        let overlay_input = cx.new(|cx| InputState::new(window, cx).placeholder("Type to search..."));

        let mut subs = Vec::new();
        subs.push(cx.observe(&source_control, |_, _, cx| cx.notify()));
        subs.push(cx.observe(&git, |_, _, cx| cx.notify()));
        subs.push(cx.subscribe_in(&workbench, window, |this, _, ev, _, cx| match ev {
            WorkbenchEvent::OpenFile { .. }
            | WorkbenchEvent::OpenDiffTab { .. }
            | WorkbenchEvent::OpenGitHistoryTab { .. }
            | WorkbenchEvent::OpenGitBlameTab { .. }
            | WorkbenchEvent::OpenLineHistoryTab { .. } => {
                this.active_main = MainViewTab::Editor;
                cx.notify();
            }
            WorkbenchEvent::OpenGitViewTab { view } => {
                this.open_git_in_editor_tab(*view, cx);
            }
            WorkbenchEvent::RunGitQuickOp { op } => {
                let op = *op;
                this.git.update(cx, |g, cx| match op {
                    GitQuickOp::Fetch => g.trigger_fetch(cx),
                    GitQuickOp::Pull => g.trigger_pull(cx),
                    GitQuickOp::Push => g.trigger_push(cx),
                });
            }
            WorkbenchEvent::OpenTerminalAt { .. } => {
                this.terminal_open = true;
                cx.notify();
            }
            _ => {}
        }));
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
                            this.active_main = MainViewTab::Editor;
                            this.workbench.update(cx, |wb, cx| {
                                wb.open_file(first.abs_path, None, cx);
                            });
                        }
                    } else if this.overlay == ActiveOverlay::RecentTabs {
                        let q = input.read(cx).value().trim().to_lowercase();
                        let entries = this.editor.read(cx).recent_tab_entries();
                        let matched = entries.into_iter().find(|e| {
                            q.is_empty()
                                || e.title.to_lowercase().contains(&q)
                                || e.subtitle.to_lowercase().contains(&q)
                        });
                        if let Some(entry) = matched {
                            this.overlay = ActiveOverlay::None;
                            this.active_main = MainViewTab::Editor;
                            this.editor.update(cx, |ed, cx| {
                                ed.activate_recent_tab(entry, window, cx);
                            });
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
        let sc_bg = source_control.clone();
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
                wb.start_watcher_async(cx);
            });
            let _ = git_bg.update(cx, |g, cx| {
                g.refresh_status_only(cx);
            });
            let _ = sc_bg.update(cx, |sc, cx| {
                sc.refresh(cx);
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
            active_sidebar: LeftSidebarTab::Workspace,
            left_sidebar_open: true,
            active_main: MainViewTab::Editor,
            terminal_open: true,
            explorer,
            search,
            source_control,
            editor,
            git,
            terminal,
            settings,
            overlay: ActiveOverlay::None,
            overlay_input,
            selected_parent_group: None,
            quick_open_results: Vec::new(),
            _subscriptions: subs,
        }
    }

    fn pick_directory_workspaces(&mut self, group_id: Option<Uuid>, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add Directory Workspace(s)".into()),
        });
        let wb = self.workbench.clone();
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if !paths.is_empty() {
                    let _ = wb.update(cx, |wb, cx| {
                        wb.create_workspace_from_paths(paths, group_id, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn toggle_or_select_sidebar(&mut self, tab: LeftSidebarTab, cx: &mut Context<Self>) {
        if self.left_sidebar_open && self.active_sidebar == tab {
            self.left_sidebar_open = false;
        } else {
            self.active_sidebar = tab;
            self.left_sidebar_open = true;
            if tab == LeftSidebarTab::SourceControl {
                self.source_control.update(cx, |sc, cx| sc.refresh(cx));
            }
        }
        cx.notify();
    }

    fn select_main(&mut self, tab: MainViewTab, cx: &mut Context<Self>) {
        self.active_main = tab;
        cx.notify();
    }

    fn open_git_in_editor_tab(&mut self, view: GitViewKind, cx: &mut Context<Self>) {
        let sub_tab = match view {
            GitViewKind::Changes => GitSubTab::Changes,
            GitViewKind::LogGraph => GitSubTab::LogGraph,
            GitViewKind::Review => GitSubTab::Review,
            GitViewKind::Conflicts => GitSubTab::Conflicts,
            GitViewKind::InteractiveRebase => GitSubTab::InteractiveRebase,
            GitViewKind::Tools => GitSubTab::Tools,
        };
        let ws_name = self
            .workbench
            .read(cx)
            .active_workspace()
            .map(|w| w.name.clone())
            .unwrap_or_else(|| "Git".into());
        let title = format!("Git: {ws_name}");
        self.git.update(cx, |g, cx| g.select_sub_tab(sub_tab, cx));
        let git_ent = self.git.clone();
        self.editor
            .update(cx, |e, cx| e.open_git_workbench_tab(title, git_ent, cx));
        self.active_main = MainViewTab::Editor;
        cx.notify();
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
        // Immediately focus the overlay input so Ctrl+P / Ctrl+Shift+P / Ctrl+Alt+W can be typed into right away
        let handle = self.overlay_input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);

        if which == ActiveOverlay::QuickOpen {
            // Serve existing cache immediately without blocking UI, then refresh asynchronously
            self.update_quick_open_matches("", cx);
            let wb_ent = self.workbench.clone();
            let roots = self
                .workbench
                .read(cx)
                .focused_directory_workspace()
                .map(|w| w.roots.clone())
                .unwrap_or_else(|| self.workbench.read(cx).active_roots());
            let respect_gi = self.workbench.read(cx).config.search.respect_gitignore;
            cx.spawn(async move |this, cx| {
                let refreshed = cx
                    .background_executor()
                    .spawn(async move {
                        let mut tmp = hd_search::QuickOpenCache::new(
                            10_000,
                            Duration::from_secs(60),
                        );
                        tmp.refresh_if_needed(&roots, respect_gi, &CancelToken::new());
                        tmp
                    })
                    .await;
                let _ = wb_ent.update(cx, |wb, _| {
                    *wb.quick_open_cache.lock() = refreshed;
                });
                let _ = this.update(cx, |this, cx| {
                    if this.overlay == ActiveOverlay::QuickOpen {
                        let q = this.overlay_input.read(cx).value().to_string();
                        this.update_quick_open_matches(&q, cx);
                        cx.notify();
                    }
                });
            })
            .detach();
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
        crate::ui::apply_handsdown_theme(next, Some(window), cx);
        self.workbench.update(cx, |wb, cx| {
            wb.config.appearance.theme = next;
            wb.save_config(cx);
        });
        cx.notify();
    }

    fn pick_workspace_via_explorer(&mut self, group_id: Option<Uuid>, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Select Folder(s) to Create Workspace".into()),
        });
        let wb = self.workbench.clone();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if !paths.is_empty() {
                    let _ = wb.update(cx, |wb, cx| {
                        wb.create_workspace_from_paths(paths, group_id, cx);
                    });
                    let _ = this.update(cx, |this, cx| {
                        this.overlay = ActiveOverlay::None;
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn render_workspace_tree_rows(
        &self,
        items: Vec<WorkspaceTreeItem>,
        active_id: Option<Uuid>,
        all_group_ids: Vec<(Uuid, String)>,
        id_offset: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        v_flex()
            .gap(px(2.0))
            .children(items.into_iter().enumerate().map(|(ix, item)| {
                let row_key = id_offset + ix;
                match item {
                    WorkspaceTreeItem::Group {
                        group,
                        depth,
                        workspace_count,
                        child_group_count,
                    } => {
                        let gid = group.id;
                        let is_target = self.selected_parent_group == Some(gid);
                        let arrow = if group.collapsed { "▸" } else { "▾" };
                        let counts = if child_group_count > 0 {
                            format!("{workspace_count} ws, {child_group_count} sub")
                        } else {
                            format!("{workspace_count} ws")
                        };

                        h_flex()
                            .id(("ws-grp", row_key))
                            .pl(px((depth * 16 + 6) as f32))
                            .pr_2()
                            .py_1()
                            .justify_between()
                            .items_center()
                            .rounded_sm()
                            .bg(if is_target {
                                theme.primary.opacity(0.16)
                            } else {
                                theme.secondary.opacity(0.55)
                            })
                            .child(
                                h_flex()
                                    .id(("ws-grp-lbl", row_key))
                                    .gap_2()
                                    .items_center()
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.workbench.update(cx, |wb, cx| {
                                            wb.toggle_workspace_group(gid, cx);
                                        });
                                        cx.notify();
                                    }))
                                    .child(div().text_xs().child(format!("{arrow} ▣ {}", group.name)))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(counts),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        Button::new(("grp-sub", row_key))
                                            .xsmall()
                                            .cursor_pointer()
                                            .when(is_target, |b| b.primary())
                                            .when(!is_target, |b| b.ghost())
                                            .label(if is_target { "Target" } else { "+Sub" })
                                            .tooltip("Select this Group as parent for creating a Sub-Group or Workspace")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if this.selected_parent_group == Some(gid) {
                                                    this.selected_parent_group = None;
                                                } else {
                                                    this.selected_parent_group = Some(gid);
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new(("grp-del", row_key))
                                            .xsmall()
                                            .ghost()
                                            .label("×")
                                            .tooltip("Remove Group (member Workspaces & Sub-Groups are preserved)")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if this.selected_parent_group == Some(gid) {
                                                    this.selected_parent_group = None;
                                                }
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.delete_workspace_group(gid, cx);
                                                });
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .into_any_element()
                    }
                    WorkspaceTreeItem::Workspace { workspace, depth } => {
                        let id = workspace.id;
                        let is_active = Some(id) == active_id;
                        let star = if workspace.favorite { "★" } else { "☆" };
                        let cur_group = workspace.group_id;
                        // Cycle target group: None -> g0 -> g1 -> ... -> None
                        let next_group = if all_group_ids.is_empty() {
                            None
                        } else if let Some(cg) = cur_group {
                            let pos = all_group_ids.iter().position(|(gid, _)| *gid == cg);
                            match pos {
                                Some(p) if p + 1 < all_group_ids.len() => Some(all_group_ids[p + 1].0),
                                _ => None,
                            }
                        } else {
                            Some(all_group_ids[0].0)
                        };
                        let has_groups = !all_group_ids.is_empty();
                        let is_term = workspace.is_terminal();
                        let type_badge = if is_term { "Terminal" } else { "Dir" };
                        let ws_icon = if is_term {
                            IconName::Terminal
                        } else {
                            IconName::Folder
                        };
                        let env_text = match &workspace.env {
                            WorkspaceEnv::Local => "Local".to_string(),
                            WorkspaceEnv::Wsl { distro, .. } => format!("WSL:{distro}"),
                            WorkspaceEnv::Ssh { host, .. } => format!("SSH:{host}"),
                        };

                        h_flex()
                            .id(("ws-item", row_key))
                            .pl(px((depth * 16 + 8) as f32))
                            .pr_2()
                            .py_1()
                            .justify_between()
                            .items_center()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(if is_active {
                                theme.list_active
                            } else {
                                gpui_kit::transparent_black()
                            })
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
                                    .items_center()
                                    .overflow_hidden()
                                    .child(
                                        Button::new(("ws-star", row_key))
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
                                    .child(Icon::new(ws_icon).xsmall().text_color(theme.muted_foreground))
                                    .child(div().text_xs().truncate().child(workspace.name)),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("{type_badge} • {env_text}")),
                                    )
                                    .when(has_groups, |h| {
                                        h.child(
                                            Button::new(("ws-mvgrp", row_key))
                                                .xsmall()
                                                .ghost()
                                                .label("→Grp")
                                                .tooltip("Move Workspace to next Group (or Ungrouped)")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.workbench.update(cx, |wb, cx| {
                                                        wb.assign_workspace_to_group(
                                                            id,
                                                            next_group,
                                                            cx,
                                                        );
                                                    });
                                                    cx.notify();
                                                })),
                                        )
                                    })
                                    .child(
                                        Button::new(("ws-del", row_key))
                                            .xsmall()
                                            .ghost()
                                            .label("×")
                                            .tooltip("Remove Workspace")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.remove_workspace(id, cx);
                                                });
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .into_any_element()
                    }
                }
            }))
            .into_any_element()
    }

    fn render_overlay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.overlay == ActiveOverlay::None {
            return None;
        }
        let border = cx.theme().border;
        let list_active = cx.theme().list_active;
        let muted_fg = cx.theme().muted_foreground;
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
                        .hover(move |s| s.bg(list_active))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.overlay = ActiveOverlay::None;
                            this.active_main = MainViewTab::Editor;
                            this.workbench.update(cx, |wb, cx| {
                                wb.open_file(abs.clone(), None, cx);
                            });
                            cx.notify();
                        }))
                        .child(div().text_xs().child(item.rel_path.clone()))
                }))
                .into_any_element(),
            ActiveOverlay::RecentTabs => {
                let entries = self.editor.read(cx).recent_tab_entries();
                let filtered: Vec<_> = entries
                    .into_iter()
                    .filter(|e| {
                        query.is_empty()
                            || e.title.to_lowercase().contains(&query)
                            || e.subtitle.to_lowercase().contains(&query)
                    })
                    .collect();
                let info_col = cx.theme().info;
                let primary_col = cx.theme().primary;
                let sec_col = cx.theme().secondary;

                if filtered.is_empty() {
                    div()
                        .py_4()
                        .px_2()
                        .text_xs()
                        .text_color(muted_fg)
                        .child("No recent tabs yet. Open a file, Git Diff, Blame, or History tab first.")
                        .into_any_element()
                } else {
                    v_flex()
                        .max_h(px(360.0))
                        .id("recent-tabs-list")
                        .overflow_y_scroll()
                        .gap(px(2.0))
                        .children(filtered.into_iter().enumerate().map(|(ix, entry)| {
                            let icon = match entry.kind {
                                RecentTabKind::File => IconName::FileCode,
                                RecentTabKind::Diff => IconName::GitCompare,
                                RecentTabKind::GitHistory
                                | RecentTabKind::GitBlame
                                | RecentTabKind::LineHistory
                                | RecentTabKind::GitWorkbench => IconName::GitBranch,
                            };
                            let icon_col = match entry.kind {
                                RecentTabKind::File => primary_col,
                                _ => info_col,
                            };
                            let title = entry.title.clone();
                            let subtitle = entry.subtitle.clone();
                            let is_open = entry.is_open;
                            h_flex()
                                .id(("recent-tab-item", ix))
                                .px_2()
                                .py(px(6.0))
                                .gap_2()
                                .rounded_md()
                                .items_center()
                                .justify_between()
                                .cursor_pointer()
                                .when(ix == 0, |d| d.bg(list_active.opacity(0.65)))
                                .hover(move |s| s.bg(list_active))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.overlay = ActiveOverlay::None;
                                    this.active_main = MainViewTab::Editor;
                                    this.editor.update(cx, |ed, cx| {
                                        ed.activate_recent_tab(entry.clone(), window, cx);
                                    });
                                    cx.notify();
                                }))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_2()
                                        .items_center()
                                        .child(Icon::new(icon).xsmall().text_color(icon_col))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .truncate()
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(muted_fg)
                                                .truncate()
                                                .child(subtitle),
                                        ),
                                )
                                .child(crate::ui::pill_badge(
                                    if is_open { "Open" } else { "Closed" },
                                    if is_open { primary_col } else { muted_fg },
                                    if is_open {
                                        primary_col.opacity(0.14)
                                    } else {
                                        sec_col
                                    },
                                ))
                        }))
                        .into_any_element()
                }
            }
            ActiveOverlay::CommandPalette => {
                let commands: Vec<(&'static str, &'static str)> = vec![
                    ("Quick Open File", "Ctrl+P"),
                    ("Recent Tabs (Files, Diff & Git Views)", "Ctrl+E"),
                    ("Add Directory Workspace (Folder Picker)", "Ctrl+O"),
                    ("Open in Terminal (Selected Dir / Workspace)", "Ctrl+Alt+T"),
                    ("Global Search (ripgrep)", "Ctrl+Shift+F"),
                    ("Save Active File", "Ctrl+S"),
                    ("Format Active Document", "Shift+Alt+F"),
                    ("Close Other Tabs", "Ctrl+Shift+W"),
                    ("Close Tabs to the Left", "Ctrl+Alt+Left"),
                    ("Close Tabs to the Right", "Ctrl+Alt+Right"),
                    ("Close All Tabs", "Ctrl+Alt+K"),
                    ("Toggle Bottom Terminal Dock", "Ctrl+`"),
                    ("New Terminal Tab", ""),
                    ("Clear Terminal Buffer & Snapshot", "Ctrl+Shift+K"),
                    ("Source Control (Stage / Commit / Stash)", "Ctrl+Shift+G"),
                    ("Open Git Log / Graph Tab", ""),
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
                                    .py(px(5.0))
                                    .rounded_md()
                                    .justify_between()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(list_active))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.overlay = ActiveOverlay::None;
                                        match label {
                                            "Quick Open File" => {
                                                this.open_overlay(ActiveOverlay::QuickOpen, window, cx)
                                            }
                                            "Recent Tabs (Files, Diff & Git Views)" => {
                                                this.open_overlay(ActiveOverlay::RecentTabs, window, cx)
                                            }
                                            "Add Directory Workspace (Folder Picker)" => {
                                                this.pick_directory_workspaces(None, cx);
                                            }
                                            "Open in Terminal (Selected Dir / Workspace)" => {
                                                this.terminal_open = true;
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.open_terminal_at_selected(cx);
                                                });
                                            }
                                            "Global Search (ripgrep)" => {
                                                this.active_sidebar = LeftSidebarTab::Search;
                                                this.left_sidebar_open = true;
                                            }
                                            "Save Active File" => {
                                                this.editor.update(cx, |e, cx| e.save_active(false, cx))
                                            }
                                            "Format Active Document" => {
                                                this.editor.update(cx, |e, cx| e.format_active(window, cx))
                                            }
                                            "Close Other Tabs" => {
                                                this.editor.update(cx, |e, cx| e.close_other_tabs(cx))
                                            }
                                            "Close Tabs to the Left" => {
                                                this.editor.update(cx, |e, cx| e.close_tabs_to_left(cx))
                                            }
                                            "Close Tabs to the Right" => {
                                                this.editor.update(cx, |e, cx| e.close_tabs_to_right(cx))
                                            }
                                            "Close All Tabs" => {
                                                this.editor.update(cx, |e, cx| e.close_all_tabs(cx))
                                            }
                                            "Toggle Bottom Terminal Dock" => {
                                                this.terminal_open = !this.terminal_open;
                                            }
                                            "New Terminal Tab" => {
                                                this.terminal_open = true;
                                                this.terminal.update(cx, |t, cx| t.spawn_new_tab(None, cx))
                                            }
                                            "Clear Terminal Buffer & Snapshot" => {
                                                this.terminal.update(cx, |t, cx| t.clear_active_buffer(cx))
                                            }
                                            "Source Control (Stage / Commit / Stash)" => {
                                                this.active_sidebar = LeftSidebarTab::SourceControl;
                                                this.left_sidebar_open = true;
                                                this.source_control
                                                    .update(cx, |sc, cx| sc.refresh(cx));
                                            }
                                            "Open Git Log / Graph Tab" => {
                                                this.open_git_in_editor_tab(GitViewKind::LogGraph, cx);
                                            }
                                            "Create Agent Review Baseline" => {
                                                this.open_git_in_editor_tab(GitViewKind::Review, cx);
                                                this.git.update(cx, |g, cx| g.create_review_baseline(cx));
                                            }
                                            "Switch Workspace" => {
                                                this.open_overlay(ActiveOverlay::WorkspaceSwitcher, window, cx)
                                            }
                                            "Toggle Dark / Light Theme" => this.toggle_theme(window, cx),
                                            "Open Settings & Keybindings" => {
                                                this.select_main(MainViewTab::Settings, cx);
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
                                            .text_color(muted_fg)
                                            .child(shortcut),
                                    )
                            }),
                    )
                    .into_any_element()
            }
            ActiveOverlay::WorkspaceSwitcher => {
                let wb = self.workbench.read(cx);
                let active_id = wb.registry.active_workspace_id;
                let separate_by_type = wb.config.workspace.separate_by_type;
                let all_group_ids: Vec<(Uuid, String)> = wb
                    .registry
                    .groups
                    .iter()
                    .map(|g| (g.id, g.name.clone()))
                    .collect();
                let parent_label = self
                    .selected_parent_group
                    .and_then(|gid| wb.registry.group_name(gid))
                    .map(|n| format!("Inside Group: {n}"))
                    .unwrap_or_else(|| "Top-Level".into());
                let target_parent = self.selected_parent_group;

                let list_body: AnyElement = if separate_by_type {
                    let dir_items = wb.registry.flatten_tree(&query, Some(true));
                    let nodir_items = wb.registry.flatten_tree(&query, Some(false));
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .px_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted_fg)
                                .child("Directory Workspaces"),
                        )
                        .child(self.render_workspace_tree_rows(
                            dir_items,
                            active_id,
                            all_group_ids.clone(),
                            0,
                            cx,
                        ))
                        .child(
                            div()
                                .px_1()
                                .mt_2()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted_fg)
                                .child("Terminal Workspaces"),
                        )
                        .child(self.render_workspace_tree_rows(
                            nodir_items,
                            active_id,
                            all_group_ids,
                            50_000,
                            cx,
                        ))
                        .into_any_element()
                } else {
                    let items = wb.registry.flatten_tree(&query, None);
                    self.render_workspace_tree_rows(items, active_id, all_group_ids, 0, cx)
                };

                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .items_center()
                            .child(
                                Button::new("ws-add-explorer")
                                    .xsmall()
                                    .primary()
                                    .label("+ Directory (Explorer)")
                                    .tooltip("Open OS File Explorer to add Directory Workspace(s)")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pick_workspace_via_explorer(target_parent, cx);
                                    })),
                            )
                            .child(
                                Button::new("ws-add-blank")
                                    .xsmall()
                                    .outline()
                                    .label("+ Terminal")
                                    .tooltip("Create a new Terminal Workspace")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let typed = this
                                            .overlay_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        let name = if typed.is_empty() {
                                            format!(
                                                "Terminal {}",
                                                this.workbench.read(cx).registry.workspaces.len() + 1
                                            )
                                        } else {
                                            typed
                                        };
                                        this.overlay_input
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                        this.overlay = ActiveOverlay::None;
                                        this.workbench.update(cx, |wb, cx| {
                                            wb.create_terminal_workspace(
                                                name,
                                                WorkspaceEnv::Local,
                                                target_parent,
                                                cx,
                                            );
                                        });
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("ws-add-group")
                                    .xsmall()
                                    .outline()
                                    .label(if target_parent.is_some() {
                                        "+ New Sub-Group"
                                    } else {
                                        "+ New Group"
                                    })
                                    .tooltip("Create an abstract logical Workspace Group (supports nested sub-groups)")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let typed = this
                                            .overlay_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        let name = if typed.is_empty() {
                                            format!(
                                                "Group {}",
                                                this.workbench.read(cx).registry.groups.len() + 1
                                            )
                                        } else {
                                            typed
                                        };
                                        this.overlay_input
                                            .update(cx, |i, cx| i.set_value("", window, cx));
                                        this.workbench.update(cx, |wb, cx| {
                                            wb.create_workspace_group(name, target_parent, cx);
                                        });
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(parent_label),
                            ),
                    )
                    .child(
                        div()
                            .id("ws-tree-scroll")
                            .max_h(px(340.0))
                            .overflow_y_scroll()
                            .child(list_body),
                    )
                    .into_any_element()
            }
        };

        let (header, header_icon) = match self.overlay {
            ActiveOverlay::QuickOpen => ("Quick Open File", IconName::File),
            ActiveOverlay::RecentTabs => (
                "Recent Tabs — Files, Diff & Git Views (Enter to switch/reopen)",
                IconName::ListTree,
            ),
            ActiveOverlay::CommandPalette => ("Command Palette", IconName::Command),
            ActiveOverlay::WorkspaceSwitcher => (
                "Workspaces & Groups — filter or create",
                IconName::Folders,
            ),
            ActiveOverlay::None => ("", IconName::Search),
        };
        let popover_bg = cx.theme().popover;
        let muted = cx.theme().muted_foreground;
        let esc_cap = crate::ui::keycap_pills("esc", cx.theme());
        let search_ic = crate::ui::search_icon(cx.theme());

        Some(
            div()
                .absolute()
                .inset_0()
                .bg(gpui_kit::black().opacity(0.52))
                .flex()
                .justify_center()
                .pt(px(72.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.overlay = ActiveOverlay::None;
                        cx.notify();
                    }),
                )
                .child(
                    v_flex()
                        .w(px(620.0))
                        .bg(popover_bg)
                        .border_1()
                        .border_color(border)
                        .rounded_xl()
                        .shadow_lg()
                        .p_3()
                        .gap_2()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .px_1()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(Icon::new(header_icon).xsmall().text_color(muted))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(muted)
                                                .child(header),
                                        ),
                                )
                                .child(
                                    div()
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.overlay = ActiveOverlay::None;
                                                cx.notify();
                                            }),
                                        )
                                        .child(esc_cap),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(search_ic)
                                .child(div().flex_1().child(Input::new(&self.overlay_input).small())),
                        )
                        .child(div().h(px(1.0)).w_full().bg(border.opacity(0.6)))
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
            .on_action(cx.listener(|this, _: &RecentTabs, window, cx| {
                this.open_overlay(ActiveOverlay::RecentTabs, window, cx);
            }))
            .on_action(cx.listener(|this, _: &AddWorkspace, _, cx| {
                this.pick_directory_workspaces(None, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenInTerminal, window, cx| {
                this.terminal_open = true;
                this.workbench.update(cx, |wb, cx| {
                    wb.open_terminal_at_selected(cx);
                });
                let fh = this.terminal.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CommandPalette, window, cx| {
                this.open_overlay(ActiveOverlay::CommandPalette, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchWorkspace, window, cx| {
                this.open_overlay(ActiveOverlay::WorkspaceSwitcher, window, cx);
            }))
            .on_action(cx.listener(|this, _: &GlobalSearch, window, cx| {
                if this.terminal_open && this.terminal.read(cx).is_focused(window) {
                    this.terminal.update(cx, |t, cx| t.open_search(window, cx));
                } else {
                    this.active_sidebar = LeftSidebarTab::Search;
                    this.left_sidebar_open = true;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &FocusExplorer, _, cx| {
                this.active_sidebar = LeftSidebarTab::Workspace;
                this.left_sidebar_open = true;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &FocusGit, _, cx| {
                this.active_sidebar = LeftSidebarTab::SourceControl;
                this.left_sidebar_open = true;
                this.source_control.update(cx, |sc, cx| sc.refresh(cx));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
                let next = if this.active_main == MainViewTab::Settings {
                    MainViewTab::Editor
                } else {
                    MainViewTab::Settings
                };
                this.select_main(next, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTerminal, _, cx| {
                this.terminal_open = !this.terminal_open;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SaveFile, _, cx| {
                this.editor.update(cx, |e, cx| e.save_active(false, cx));
            }))
            .on_action(cx.listener(|this, _: &FormatDocument, window, cx| {
                this.editor.update(cx, |e, cx| e.format_active(window, cx));
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if this.terminal_open && this.terminal.read(cx).is_focused(window) {
                    this.terminal.update(cx, |t, cx| t.close_active_tab(cx));
                } else {
                    this.editor.update(cx, |e, cx| e.close_active_tab(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &CloseOtherTabs, _, cx| {
                this.editor.update(cx, |e, cx| e.close_other_tabs(cx));
            }))
            .on_action(cx.listener(|this, _: &CloseTabsToLeft, _, cx| {
                this.editor.update(cx, |e, cx| e.close_tabs_to_left(cx));
            }))
            .on_action(cx.listener(|this, _: &CloseTabsToRight, _, cx| {
                this.editor.update(cx, |e, cx| e.close_tabs_to_right(cx));
            }))
            .on_action(cx.listener(|this, _: &CloseAllTabs, _, cx| {
                this.editor.update(cx, |e, cx| e.close_all_tabs(cx));
            }))
            .on_action(cx.listener(|this, _: &NewTab, window, cx| {
                if this.terminal_open && this.terminal.read(cx).is_focused(window) {
                    this.terminal.update(cx, |t, cx| t.spawn_new_tab(None, cx));
                } else {
                    this.active_main = MainViewTab::Editor;
                    this.editor.update(cx, |e, cx| e.new_untitled_tab(window, cx));
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &NewFile, window, cx| {
                this.active_main = MainViewTab::Editor;
                this.editor.update(cx, |e, cx| e.new_untitled_tab(window, cx));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ReopenClosedTab, window, cx| {
                this.active_main = MainViewTab::Editor;
                this.editor
                    .update(cx, |e, cx| e.reopen_last_closed_tab(window, cx));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &NextTab, _, cx| {
                this.editor.update(cx, |e, cx| e.cycle_tab(true, cx));
            }))
            .on_action(cx.listener(|this, _: &PrevTab, _, cx| {
                this.editor.update(cx, |e, cx| e.cycle_tab(false, cx));
            }))
            .on_action(cx.listener(|this, _: &GoToLine, window, cx| {
                this.active_main = MainViewTab::Editor;
                this.editor.update(cx, |e, cx| e.toggle_goto_bar(window, cx));
                cx.notify();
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
            .on_action(cx.listener(|this, _: &CreateReviewBaseline, _, cx| {
                this.open_git_in_editor_tab(GitViewKind::Review, cx);
                this.git.update(cx, |g, cx| g.create_review_baseline(cx));
            }))
            .on_action(cx.listener(|this, _: &NewTerminalTab, _, cx| {
                this.terminal_open = true;
                this.terminal.update(cx, |t, cx| t.spawn_new_tab(None, cx));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &DismissOverlay, _, cx| {
                if this.overlay != ActiveOverlay::None {
                    this.overlay = ActiveOverlay::None;
                    cx.notify();
                }
            }))
            .child({
                let ws_active =
                    self.left_sidebar_open && self.active_sidebar == LeftSidebarTab::Workspace;
                let srch_active =
                    self.left_sidebar_open && self.active_sidebar == LeftSidebarTab::Search;
                let sc_active =
                    self.left_sidebar_open && self.active_sidebar == LeftSidebarTab::SourceControl;
                let sc_changes = self.source_control.read(cx).total_changes();
                let set_active = self.active_main == MainViewTab::Settings;
                let term_active = self.terminal_open;
                let accent = theme.primary;
                let active_pill_bg = accent.opacity(0.14);
                let hover_pill_bg = theme.accent;
                let muted_ic = theme.muted_foreground;

                let act_wrap = |active: bool, btn: Button| {
                    h_flex()
                        .w_full()
                        .h(px(36.0))
                        .px(px(6.0))
                        .justify_center()
                        .items_center()
                        .relative()
                        .when(active, |h| {
                            h.child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top(px(7.0))
                                    .bottom(px(7.0))
                                    .w(px(2.5))
                                    .rounded_r_full()
                                    .bg(accent),
                            )
                        })
                        .child(
                            h_flex()
                                .w(px(34.0))
                                .h(px(32.0))
                                .justify_center()
                                .items_center()
                                .rounded_lg()
                                .cursor_pointer()
                                .bg(if active {
                                    active_pill_bg
                                } else {
                                    transparent_black()
                                })
                                .hover(move |s| {
                                    if active {
                                        s.bg(active_pill_bg)
                                    } else {
                                        s.bg(hover_pill_bg)
                                    }
                                })
                                .text_color(if active { accent } else { muted_ic })
                                .child(btn.cursor_pointer()),
                        )
                };

                let main_view: AnyElement = match self.active_main {
                    MainViewTab::Editor => self.editor.clone().into_any_element(),
                    MainViewTab::Settings => self.settings.clone().into_any_element(),
                };

                let right_area: AnyElement = if self.terminal_open {
                    v_resizable("hd-right-split")
                        .child(resizable_panel().child(main_view))
                        .child(
                            resizable_panel()
                                .size(px(260.0))
                                .size_range(px(120.0)..px(560.0))
                                .child(self.terminal.clone()),
                        )
                        .into_any_element()
                } else {
                    div().size_full().child(main_view).into_any_element()
                };

                let content_area: AnyElement = if self.left_sidebar_open {
                    let sidebar_view: AnyElement = match self.active_sidebar {
                        LeftSidebarTab::Workspace => self.explorer.clone().into_any_element(),
                        LeftSidebarTab::Search => self.search.clone().into_any_element(),
                        LeftSidebarTab::SourceControl => {
                            self.source_control.clone().into_any_element()
                        }
                    };
                    h_resizable("hd-main-split")
                        .child(
                            resizable_panel()
                                .size(px(260.0))
                                .size_range(px(170.0)..px(520.0))
                                .child(sidebar_view),
                        )
                        .child(resizable_panel().child(right_area))
                        .into_any_element()
                } else {
                    right_area
                };

                // Main body: Icon-Only Activity Bar + Resizable Left Sidebar / Main / Bottom Terminal
                h_flex()
                    .flex_1()
                    .size_full()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .w(px(crate::ui::ACTIVITY_BAR_WIDTH))
                            .h_full()
                            .py_2()
                            .gap_1()
                            .items_center()
                            .justify_between()
                            .bg(theme.tab_bar)
                            .border_r_1()
                            .border_color(theme.border.opacity(0.75))
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap(px(2.0))
                                    .items_center()
                                    .child(act_wrap(
                                        ws_active,
                                        Button::new("act-ws")
                                            .small()
                                            .ghost()
                                            .icon(IconName::Folders)
                                            .tooltip("Workspace (Ctrl+Shift+E)")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.toggle_or_select_sidebar(
                                                    LeftSidebarTab::Workspace,
                                                    cx,
                                                );
                                            })),
                                    ))
                                    .child(act_wrap(
                                        srch_active,
                                        Button::new("act-srch")
                                            .small()
                                            .ghost()
                                            .icon(IconName::Search)
                                            .tooltip("Global Search (Ctrl+Shift+F)")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.toggle_or_select_sidebar(
                                                    LeftSidebarTab::Search,
                                                    cx,
                                                );
                                            })),
                                    ))
                                    .child(
                                        act_wrap(
                                            sc_active,
                                            Button::new("act-sc")
                                                .small()
                                                .ghost()
                                                .icon(IconName::GitBranch)
                                                .tooltip("Source Control — Stage, Commit & Stash (Ctrl+Shift+G)")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.toggle_or_select_sidebar(
                                                        LeftSidebarTab::SourceControl,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .when(sc_changes > 0, |w| {
                                            let badge = if sc_changes > 99 {
                                                "99+".to_string()
                                            } else {
                                                sc_changes.to_string()
                                            };
                                            w.child(
                                                div()
                                                    .absolute()
                                                    .right(px(3.0))
                                                    .bottom(px(2.0))
                                                    .px(px(4.0))
                                                    .rounded_full()
                                                    .bg(theme.primary)
                                                    .text_color(theme.primary_foreground)
                                                    .text_size(px(9.0))
                                                    .font_weight(FontWeight::BOLD)
                                                    .child(badge),
                                            )
                                        }),
                                    )
                                    .child(
                                        div()
                                            .my(px(4.0))
                                            .w(px(20.0))
                                            .h(px(1.0))
                                            .bg(theme.border),
                                    )
                                    .child(act_wrap(
                                        term_active,
                                        Button::new("act-term")
                                            .small()
                                            .ghost()
                                            .icon(IconName::SquareTerminal)
                                            .tooltip("Toggle Terminal (Ctrl+`)")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.terminal_open = !this.terminal_open;
                                                cx.notify();
                                            })),
                                    )),
                            )
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap(px(2.0))
                                    .items_center()
                                    .child(act_wrap(
                                        false,
                                        Button::new("act-cmd")
                                            .small()
                                            .ghost()
                                            .icon(IconName::Command)
                                            .tooltip("Command Palette (Ctrl+Shift+P)")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.open_overlay(
                                                    ActiveOverlay::CommandPalette,
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    ))
                                    .child(act_wrap(
                                        false,
                                        Button::new("act-theme")
                                            .small()
                                            .ghost()
                                            .icon(
                                                if self.workbench.read(cx).config.appearance.theme
                                                    == ThemePreference::Dark
                                                {
                                                    IconName::Sun
                                                } else {
                                                    IconName::Moon
                                                },
                                            )
                                            .tooltip("Switch Light / Dark Theme")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.toggle_theme(w, cx);
                                            })),
                                    ))
                                    .child(act_wrap(
                                        set_active,
                                        Button::new("act-set")
                                            .small()
                                            .ghost()
                                            .icon(IconName::Settings)
                                            .tooltip("Settings & Keybindings (Ctrl+,)")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let next = if this.active_main == MainViewTab::Settings {
                                                    MainViewTab::Editor
                                                } else {
                                                    MainViewTab::Settings
                                                };
                                                this.select_main(next, cx);
                                            })),
                                    )),
                            ),
                    )
                    .child(div().flex_1().size_full().overflow_hidden().child(content_area))
            })
            .child(
                // Modern Interactive Status Bar
                h_flex()
                    .w_full()
                    .h(px(crate::ui::STATUS_BAR_HEIGHT))
                    .px_2()
                    .justify_between()
                    .items_center()
                    .bg(theme.tab_bar)
                    .border_t_1()
                    .border_color(theme.border.opacity(0.75))
                    .text_size(px(11.0))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                h_flex()
                                    .id("sb-ws-pill")
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .gap(px(5.0))
                                    .items_center()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .bg(theme.primary.opacity(0.12))
                                    .hover(|s| s.bg(theme.primary.opacity(0.20)))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.open_overlay(ActiveOverlay::WorkspaceSwitcher, w, cx);
                                    }))
                                    .child(
                                        Icon::new(IconName::Folder)
                                            .xsmall()
                                            .text_color(theme.primary),
                                    )
                                    .child(
                                        div()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.foreground)
                                            .child(ws_name),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.0))
                                            .text_color(theme.muted_foreground)
                                            .child(env_badge),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .id("sb-git-pill")
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .gap(px(4.0))
                                    .items_center()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.accent))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_git_in_editor_tab(GitViewKind::LogGraph, cx);
                                    }))
                                    .child(
                                        Icon::new(IconName::GitBranch)
                                            .xsmall()
                                            .text_color(theme.info),
                                    )
                                    .child(div().text_color(theme.foreground).child(branch_badge)),
                            )
                            .child(
                                div()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(status_msg),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .when(show_diag, |h| {
                                h.child(crate::ui::pill_badge(
                                    format!(
                                        "Boot {}ms · {} dirs · {} terms",
                                        diag.startup_ms,
                                        diag.dir_cache.entries,
                                        diag.active_terminals
                                    ),
                                    theme.info,
                                    theme.info.opacity(0.12),
                                ))
                            })
                            .when_some(file_info, |h, (meta, _, ln, col)| {
                                h.child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.5))
                                                .rounded_md()
                                                .bg(theme.secondary)
                                                .text_color(theme.foreground)
                                                .child(format!("Ln {ln}, Col {col}")),
                                        )
                                        .child(
                                            div()
                                                .text_color(theme.muted_foreground)
                                                .child(meta),
                                        ),
                                )
                            }),
                    ),
            )
            .when_some(self.render_overlay(cx), |this, ov| this.child(ov))
    }
}
