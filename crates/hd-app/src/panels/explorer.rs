use crate::perf_log::PerfSpan;
use crate::state::{DraggedTreePath, WorkbenchEvent, WorkbenchModel};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::{DirEntryInfo, WorkspaceEnv, WorkspaceTreeItem};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use uuid::Uuid;

struct DragLabelView(String);

impl Render for DragLabelView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .bg(cx.theme().secondary)
            .border_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(cx.theme().foreground)
            .child(self.0.clone())
    }
}

#[derive(Debug, Clone)]
enum ContextTarget {
    Group {
        group_id: Uuid,
        name: String,
    },
    DirectoryWorkspace {
        workspace_id: Uuid,
        name: String,
        path: PathBuf,
        env: WorkspaceEnv,
    },
    TerminalWorkspace {
        workspace_id: Uuid,
        name: String,
        env: WorkspaceEnv,
    },
    SubFolder {
        workspace_id: Uuid,
        path: PathBuf,
        env: WorkspaceEnv,
    },
}

#[derive(Debug, Clone)]
struct ContextMenuState {
    position: Point<Pixels>,
    target: ContextTarget,
}

#[derive(Debug, Clone)]
enum InlineCreateMode {
    Group { parent_id: Option<Uuid> },
    TerminalWorkspace { group_id: Option<Uuid> },
}

pub struct ExplorerPanel {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    expanded_workspaces: HashSet<Uuid>,
    known_workspaces: HashSet<Uuid>,
    expanded_dirs: HashSet<PathBuf>,
    loaded_dirs: HashMap<PathBuf, Vec<DirEntryInfo>>,
    loading_dirs: HashSet<PathBuf>,
    highlighted_workspace: Option<Uuid>,
    selected_path: Option<PathBuf>,
    inline_input: Entity<InputState>,
    inline_create: Option<InlineCreateMode>,
    context_menu: Option<ContextMenuState>,
    error_banner: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PanelEvent> for ExplorerPanel {}

impl Focusable for ExplorerPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ExplorerPanel {
    fn panel_name(&self) -> &'static str {
        "handsdown.explorer"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for ExplorerPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Workspace"
    }
}

impl ExplorerPanel {
    pub fn new(
        workbench: Entity<WorkbenchModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let inline_input = cx.new(|cx| InputState::new(window, cx).placeholder("Name..."));

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&workbench, |this, _, event, cx| match event {
            WorkbenchEvent::FsChanged(batch) => {
                if batch.overflowed {
                    this.refresh_all_expanded(cx);
                } else {
                    for dir in &batch.affected_dirs {
                        if this.expanded_dirs.contains(dir) || this.loaded_dirs.contains_key(dir) {
                            let env = this.workbench.read(cx).backend.env().clone();
                            this.reload_dir(dir.clone(), &env, cx);
                        }
                    }
                }
            }
            WorkbenchEvent::WorkspaceChanged | WorkbenchEvent::ConfigChanged => {
                let valid_ids: HashSet<Uuid> = this
                    .workbench
                    .read(cx)
                    .registry
                    .workspaces
                    .iter()
                    .map(|w| w.id)
                    .collect();
                this.expanded_workspaces.retain(|id| valid_ids.contains(id));
                this.known_workspaces.retain(|id| valid_ids.contains(id));
                // Only auto-expand newly added Directory Workspaces so collapsed ones stay collapsed
                this.auto_expand_new_workspaces(cx);
                cx.notify();
            }
            WorkbenchEvent::HighlightWorkspace(ws_id) => {
                let target = *ws_id;
                this.highlighted_workspace = Some(target);
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(1600))
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.highlighted_workspace == Some(target) {
                            this.highlighted_workspace = None;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            _ => {}
        }));

        subs.push(cx.subscribe_in(&inline_input, window, |this, input, ev, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                let raw = input.read(cx).value().trim().to_string();
                this.submit_inline_create(raw, window, cx);
            }
        }));

        let mut panel = Self {
            workbench,
            focus_handle,
            expanded_workspaces: HashSet::new(),
            known_workspaces: HashSet::new(),
            expanded_dirs: HashSet::new(),
            loaded_dirs: HashMap::new(),
            loading_dirs: HashSet::new(),
            highlighted_workspace: None,
            selected_path: None,
            inline_input,
            inline_create: None,
            context_menu: None,
            error_banner: None,
            _subscriptions: subs,
        };
        panel.auto_expand_new_workspaces(cx);
        panel
    }

    fn auto_expand_new_workspaces(&mut self, cx: &mut Context<Self>) {
        let (all_ids, active_ws) = {
            let wb = self.workbench.read(cx);
            let ids: Vec<Uuid> = wb.registry.workspaces.iter().map(|w| w.id).collect();
            (ids, wb.active_workspace().cloned())
        };
        let mut newly_seen = HashSet::new();
        for id in all_ids {
            if self.known_workspaces.insert(id) {
                newly_seen.insert(id);
            }
        }
        if let Some(ws) = active_ws {
            if ws.has_directories() && newly_seen.contains(&ws.id) {
                self.expanded_workspaces.insert(ws.id);
                if let Some(root) = ws.primary_root().cloned() {
                    self.expanded_dirs.insert(root.clone());
                    self.reload_dir(root, &ws.env, cx);
                }
            }
        }
    }

    fn refresh_all_expanded(&mut self, cx: &mut Context<Self>) {
        self.workbench.read(cx).dir_cache.lock().clear();
        let dirs: Vec<PathBuf> = self.expanded_dirs.iter().cloned().collect();
        let default_env = self.workbench.read(cx).backend.env().clone();
        for dir in dirs {
            self.reload_dir(dir, &default_env, cx);
        }
    }

    /// Loads a single directory level asynchronously on `cx.background_executor()`,
    /// serving instant RAM cache hits synchronously without flicker.
    fn reload_dir(&mut self, dir: PathBuf, env: &WorkspaceEnv, cx: &mut Context<Self>) {
        if let Some(cached) = self.workbench.read(cx).read_dir_cached_only(&dir) {
            self.loaded_dirs.insert(dir, cached);
            self.error_banner = None;
            cx.notify();
            return;
        }
        if !self.loading_dirs.insert(dir.clone()) {
            return;
        }
        let backend = match self.workbench.read(cx).backend_for_env(env) {
            Ok(b) => b,
            Err(err) => {
                self.loading_dirs.remove(&dir);
                self.error_banner = Some(format!("Backend error: {err}"));
                cx.notify();
                return;
            }
        };
        let dir_bg = dir.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("dir.read_dir", dir_bg.display().to_string());
                    backend.read_dir(&dir_bg)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading_dirs.remove(&dir);
                match res {
                    Ok(entries) => {
                        this.workbench
                            .read(cx)
                            .insert_dir_cache(dir.clone(), entries.clone());
                        this.loaded_dirs.insert(dir, entries);
                        this.error_banner = None;
                    }
                    Err(err) => {
                        this.error_banner = Some(format!("Read error: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_dir(&mut self, dir: PathBuf, env: &WorkspaceEnv, cx: &mut Context<Self>) {
        let _span = PerfSpan::ui_with("explorer.toggle_dir", dir.display().to_string());
        if self.expanded_dirs.contains(&dir) {
            self.expanded_dirs.remove(&dir);
        } else {
            self.expanded_dirs.insert(dir.clone());
            if !self.loaded_dirs.contains_key(&dir) {
                self.reload_dir(dir, env, cx);
            }
        }
        cx.notify();
    }

    /// Purely toggles expand/collapse of a Directory Workspace in O(1) without triggering
    /// heavy workspace-switch / watcher / Git side effects.
    fn toggle_dir_workspace(
        &mut self,
        ws_id: Uuid,
        root: PathBuf,
        env: &WorkspaceEnv,
        cx: &mut Context<Self>,
    ) {
        let _span = PerfSpan::ui_with("explorer.toggle_workspace", root.display().to_string());
        if self.expanded_workspaces.contains(&ws_id) {
            self.expanded_workspaces.remove(&ws_id);
        } else {
            self.expanded_workspaces.insert(ws_id);
            self.expanded_dirs.insert(root.clone());
            if !self.loaded_dirs.contains_key(&root) {
                self.reload_dir(root, env, cx);
            }
        }
        cx.notify();
    }

    /// Opens native OS File Explorer / Finder folder picker to create Directory Workspace(s).
    fn pick_directory_workspaces(&mut self, group_id: Option<Uuid>, cx: &mut Context<Self>) {
        self.context_menu = None;
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Select Directory Workspace(s)".into()),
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

    fn begin_inline_create(&mut self, mode: InlineCreateMode, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.inline_create = Some(mode);
        self.inline_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        cx.notify();
    }

    fn submit_inline_create(&mut self, raw: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mode) = self.inline_create.take() else {
            return;
        };
        let name = if raw.is_empty() {
            match mode {
                InlineCreateMode::Group { .. } => {
                    format!("Group {}", self.workbench.read(cx).registry.groups.len() + 1)
                }
                InlineCreateMode::TerminalWorkspace { .. } => {
                    format!(
                        "Terminal {}",
                        self.workbench.read(cx).registry.workspaces.len() + 1
                    )
                }
            }
        } else {
            raw
        };
        self.inline_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));

        match mode {
            InlineCreateMode::Group { parent_id } => {
                self.workbench.update(cx, |wb, cx| {
                    wb.create_workspace_group(name, parent_id, cx);
                });
            }
            InlineCreateMode::TerminalWorkspace { group_id } => {
                self.workbench.update(cx, |wb, cx| {
                    wb.create_terminal_workspace(name, WorkspaceEnv::Local, group_id, cx);
                });
            }
        }
        cx.notify();
    }

    fn collect_dir_entries(
        &self,
        entry: &DirEntryInfo,
        depth: usize,
        out: &mut Vec<(usize, DirEntryInfo)>,
    ) {
        out.push((depth, entry.clone()));
        if entry.is_dir && self.expanded_dirs.contains(&entry.path) {
            if let Some(children) = self.loaded_dirs.get(&entry.path) {
                for child in children {
                    self.collect_dir_entries(child, depth + 1, out);
                }
            }
        }
    }

    fn render_tree_section(
        &self,
        items: Vec<WorkspaceTreeItem>,
        active_ws_id: Option<Uuid>,
        id_base: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        v_flex()
            .gap(px(1.0))
            .children(items.into_iter().enumerate().map(|(ix, item)| {
                let row_id = id_base + ix;
                match item {
                    WorkspaceTreeItem::Group {
                        group,
                        depth,
                        workspace_count,
                        child_group_count,
                    } => {
                        let gid = group.id;
                        let gname = group.name.clone();
                        let chev = if group.collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        };
                        let count_badge = if child_group_count > 0 {
                            format!("{workspace_count} / {child_group_count}g")
                        } else {
                            format!("{workspace_count}")
                        };

                        h_flex()
                            .id(("ws-side-grp", row_id))
                            .w_full()
                            .pl(px((depth * 14 + 6) as f32))
                            .pr_2()
                            .py(px(3.0))
                            .gap_1()
                            .rounded_sm()
                            .items_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.list_active.opacity(0.6)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.context_menu = None;
                                    this.workbench.update(cx, |wb, cx| {
                                        wb.toggle_workspace_group(gid, cx);
                                    });
                                }),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    let _span = PerfSpan::ui("explorer.open_context_menu.group");
                                    this.context_menu = Some(ContextMenuState {
                                        position: ev.position,
                                        target: ContextTarget::Group {
                                            group_id: gid,
                                            name: gname.clone(),
                                        },
                                    });
                                    cx.notify();
                                }),
                            )
                            .child(
                                Icon::new(chev)
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                Icon::new(IconName::Layers)
                                    .xsmall()
                                    .text_color(theme.info),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(group.name),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(count_badge),
                            )
                            .into_any_element()
                    }
                    WorkspaceTreeItem::Workspace { workspace, depth } => {
                        let ws_id = workspace.id;
                        let is_active = Some(ws_id) == active_ws_id;
                        let is_highlighted = self.highlighted_workspace == Some(ws_id);
                        let ws_name = workspace.name.clone();
                        let ws_env = workspace.env.clone();

                        if workspace.is_terminal() {
                            let ws_name_click = ws_name.clone();
                            let ws_env_click = ws_env.clone();
                            let ws_name_ctx = ws_name.clone();
                            let ws_env_ctx = ws_env.clone();

                            return h_flex()
                                .id(("ws-side-term", row_id))
                                .w_full()
                                .pl(px((depth * 14 + 18) as f32))
                                .pr_2()
                                .py(px(3.0))
                                .gap_1()
                                .rounded_sm()
                                .items_center()
                                .cursor_pointer()
                                .bg(if is_active {
                                    theme.list_active
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .hover(|s| s.bg(theme.list_active.opacity(0.6)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.context_menu = None;
                                    this.workbench.update(cx, |wb, cx| {
                                        wb.switch_workspace(ws_id, cx);
                                        wb.open_terminal_for(
                                            None,
                                            ws_name_click.clone(),
                                            ws_env_click.clone(),
                                            cx,
                                        );
                                    });
                                }))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                        this.context_menu = Some(ContextMenuState {
                                            position: ev.position,
                                            target: ContextTarget::TerminalWorkspace {
                                                workspace_id: ws_id,
                                                name: ws_name_ctx.clone(),
                                                env: ws_env_ctx.clone(),
                                            },
                                        });
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    Icon::new(IconName::Terminal)
                                        .xsmall()
                                        .text_color(theme.muted_foreground),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .text_xs()
                                        .truncate()
                                        .font_weight(if is_active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .child(ws_name),
                                )
                                .into_any_element();
                        }

                        // Directory Workspace — expandable inline to browse files cleanly
                        let root_path = workspace.primary_root().cloned().unwrap_or_default();
                        let is_expanded = self.expanded_workspaces.contains(&ws_id);
                        let chev = if is_expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        };
                        let folder_icon = if is_expanded {
                            IconName::FolderOpen
                        } else {
                            IconName::Folder
                        };

                        let root_click = root_path.clone();
                        let env_click = ws_env.clone();
                        let root_chev = root_path.clone();
                        let env_chev = ws_env.clone();
                        let root_ctx = root_path.clone();
                        let env_ctx = ws_env.clone();
                        let name_ctx = ws_name.clone();
                        let root_drag = root_path.clone();
                        let name_drag = ws_name.clone();
                        let is_loading_root = self.loading_dirs.contains(&root_path);

                        let mut file_rows = Vec::new();
                        if is_expanded {
                            if let Some(entries) = self.loaded_dirs.get(&root_path) {
                                for entry in entries {
                                    self.collect_dir_entries(entry, depth + 1, &mut file_rows);
                                }
                            }
                        }

                        v_flex()
                            .child(
                                h_flex()
                                    .id(("ws-side-dir", row_id))
                                    .w_full()
                                    .pl(px((depth * 14 + 6) as f32))
                                    .pr_2()
                                    .py(px(3.0))
                                    .gap_1()
                                    .rounded_sm()
                                    .items_center()
                                    .cursor_pointer()
                                    .bg(if is_highlighted {
                                        theme.primary.opacity(0.22)
                                    } else if is_active {
                                        theme.list_active
                                    } else {
                                        gpui_kit::transparent_black()
                                    })
                                    .when(is_highlighted, |row| {
                                        row.border_1().border_color(theme.primary)
                                    })
                                    .hover(|s| s.bg(theme.list_active.opacity(0.6)))
                                    .on_drag(DraggedTreePath(root_drag), move |_, _, _, cx| {
                                        let label = name_drag.clone();
                                        cx.new(|_| DragLabelView(label))
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.context_menu = None;
                                        this.toggle_dir_workspace(
                                            ws_id,
                                            root_click.clone(),
                                            &env_click,
                                            cx,
                                        );
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                            let _span = PerfSpan::ui("explorer.open_context_menu.dir_ws");
                                            this.context_menu = Some(ContextMenuState {
                                                position: ev.position,
                                                target: ContextTarget::DirectoryWorkspace {
                                                    workspace_id: ws_id,
                                                    name: name_ctx.clone(),
                                                    path: root_ctx.clone(),
                                                    env: env_ctx.clone(),
                                                },
                                            });
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .p(px(2.0))
                                            .rounded_sm()
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.context_menu = None;
                                                    this.toggle_dir_workspace(
                                                        ws_id,
                                                        root_chev.clone(),
                                                        &env_chev,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(
                                                Icon::new(chev)
                                                    .xsmall()
                                                    .text_color(theme.muted_foreground),
                                            ),
                                    )
                                    .child(
                                        Icon::new(folder_icon)
                                            .xsmall()
                                            .text_color(theme.primary),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_xs()
                                            .truncate()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(ws_name),
                                    )
                                    .when(is_loading_root, |h| {
                                        h.child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child("…"),
                                        )
                                    })
                                    .when(matches!(ws_env, WorkspaceEnv::Wsl { .. }), |h| {
                                        h.child(
                                            div()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(theme.secondary)
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child("WSL"),
                                        )
                                    }),
                            )
                            .children(file_rows.into_iter().enumerate().map(|(fi, (fdepth, entry))| {
                                let is_sel = self.selected_path.as_ref() == Some(&entry.path);
                                let is_dir = entry.is_dir;
                                let dir_open = self.expanded_dirs.contains(&entry.path);
                                let p_click = entry.path.clone();
                                let p_drag = entry.path.clone();
                                let p_ctx = entry.path.clone();
                                let drag_lbl = entry.name.clone();
                                let env_f = ws_env.clone();
                                let env_f_ctx = ws_env.clone();

                                h_flex()
                                    .id(("ws-file-row", row_id * 10_000 + fi))
                                    .w_full()
                                    .pl(px((fdepth * 14 + 8) as f32))
                                    .pr_2()
                                    .py(px(2.5))
                                    .gap_1()
                                    .rounded_sm()
                                    .items_center()
                                    .cursor_pointer()
                                    .bg(if is_sel {
                                        theme.list_active
                                    } else {
                                        gpui_kit::transparent_black()
                                    })
                                    .hover(|s| s.bg(theme.list_active.opacity(0.6)))
                                    .on_drag(DraggedTreePath(p_drag), move |_, _, _, cx| {
                                        let label = drag_lbl.clone();
                                        cx.new(|_| DragLabelView(label))
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.context_menu = None;
                                        this.selected_path = Some(p_click.clone());
                                        if is_dir {
                                            this.toggle_dir(p_click.clone(), &env_f, cx);
                                        } else {
                                            this.workbench.update(cx, |wb, cx| {
                                                wb.open_file(p_click.clone(), None, cx);
                                            });
                                        }
                                    }))
                                    .when(is_dir, |row| {
                                        row.on_mouse_down(
                                            MouseButton::Right,
                                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                this.context_menu = Some(ContextMenuState {
                                                    position: ev.position,
                                                    target: ContextTarget::SubFolder {
                                                        workspace_id: ws_id,
                                                        path: p_ctx.clone(),
                                                        env: env_f_ctx.clone(),
                                                    },
                                                });
                                                cx.notify();
                                            }),
                                        )
                                    })
                                    .child(if is_dir {
                                        Icon::new(if dir_open {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        })
                                        .xsmall()
                                        .text_color(theme.muted_foreground)
                                        .into_any_element()
                                    } else {
                                        div().w(px(12.0)).into_any_element()
                                    })
                                    .child(
                                        Icon::new(if is_dir {
                                            if dir_open {
                                                IconName::FolderOpen
                                            } else {
                                                IconName::Folder
                                            }
                                        } else {
                                            IconName::File
                                        })
                                        .xsmall()
                                        .text_color(theme.muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_xs()
                                            .truncate()
                                            .font_weight(if is_dir {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .child(entry.name),
                                    )
                            }))
                            .into_any_element()
                    }
                }
            }))
            .into_any_element()
    }

    fn render_context_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.context_menu.clone()?;
        let theme = cx.theme();
        let groups: Vec<(Uuid, String)> = self
            .workbench
            .read(cx)
            .registry
            .groups
            .iter()
            .map(|g| (g.id, g.name.clone()))
            .collect();

        let header_title = match &menu.target {
            ContextTarget::DirectoryWorkspace { name, .. } => format!("Directory: {name}"),
            ContextTarget::TerminalWorkspace { name, .. } => format!("Terminal: {name}"),
            ContextTarget::Group { name, .. } => format!("Group: {name}"),
            ContextTarget::SubFolder { path, .. } => {
                let fname = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Folder");
                format!("Folder: {fname}")
            }
        };

        let mut actions: Vec<AnyElement> = vec![div()
            .px_2()
            .py(px(2.0))
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.muted_foreground)
            .truncate()
            .child(header_title)
            .into_any_element()];
        let mut add_item = |id: &'static str,
                            label: String,
                            danger: bool,
                            on_click: Box<dyn Fn(&mut Self, &mut Window, &mut Context<Self>)>| {
            let color = if danger { theme.danger } else { theme.foreground };
            let list_active = theme.list_active;
            actions.push(
                div()
                    .id(id)
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(color)
                    .cursor_pointer()
                    .hover(move |s| s.bg(list_active))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            let _span = PerfSpan::ui_with("explorer.context_action", id);
                            cx.stop_propagation();
                            this.context_menu = None;
                            on_click(this, window, cx);
                            cx.notify();
                        }),
                    )
                    .child(label)
                    .into_any_element(),
            );
        };

        match menu.target {
            ContextTarget::DirectoryWorkspace {
                workspace_id,
                name,
                path,
                env,
            } => {
                let p_term = path.clone();
                let n_term = name.clone();
                let e_term = env.clone();
                add_item(
                    "ctx-open-term",
                    "Open in Terminal".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_terminal_for(Some(p_term.clone()), n_term.clone(), e_term.clone(), cx);
                        });
                    }),
                );
                add_item(
                    "ctx-open-git",
                    "View Git Info".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_git_for_workspace(workspace_id, cx);
                        });
                    }),
                );
                for (gi, (gid, gname)) in groups.iter().take(6).enumerate() {
                    let gid = *gid;
                    let item_id: &'static str = match gi {
                        0 => "ctx-mv-g0",
                        1 => "ctx-mv-g1",
                        2 => "ctx-mv-g2",
                        3 => "ctx-mv-g3",
                        4 => "ctx-mv-g4",
                        _ => "ctx-mv-g5",
                    };
                    add_item(
                        item_id,
                        format!("Move to Group: {gname}"),
                        false,
                        Box::new(move |this, _, cx| {
                            this.workbench.update(cx, |wb, cx| {
                                wb.assign_workspace_to_group(workspace_id, Some(gid), cx);
                            });
                        }),
                    );
                }
                if !groups.is_empty() {
                    add_item(
                        "ctx-mv-ungroup",
                        "Move to Top-Level (Ungroup)".into(),
                        false,
                        Box::new(move |this, _, cx| {
                            this.workbench.update(cx, |wb, cx| {
                                wb.assign_workspace_to_group(workspace_id, None, cx);
                            });
                        }),
                    );
                }
                add_item(
                    "ctx-rm-ws",
                    "Remove Workspace".into(),
                    true,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.remove_workspace(workspace_id, cx);
                        });
                    }),
                );
            }
            ContextTarget::SubFolder {
                workspace_id,
                path,
                env,
            } => {
                let p_term = path.clone();
                let title = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Terminal")
                    .to_string();
                let e_term = env.clone();
                add_item(
                    "ctx-sub-term",
                    "Open Folder in Terminal".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_terminal_for(Some(p_term.clone()), title.clone(), e_term.clone(), cx);
                        });
                    }),
                );
                add_item(
                    "ctx-sub-git",
                    "View Git Info".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_git_for_workspace(workspace_id, cx);
                        });
                    }),
                );
                let p_ref = path.clone();
                let e_ref = env.clone();
                add_item(
                    "ctx-sub-ref",
                    "Refresh Folder".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.read(cx).dir_cache.lock().invalidate(&p_ref);
                        this.reload_dir(p_ref.clone(), &e_ref, cx);
                    }),
                );
            }
            ContextTarget::TerminalWorkspace {
                workspace_id,
                name,
                env,
            } => {
                let n = name.clone();
                let e = env.clone();
                add_item(
                    "ctx-term-open",
                    "Open Terminal".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_terminal_for(None, n.clone(), e.clone(), cx);
                        });
                    }),
                );
                for (gi, (gid, gname)) in groups.iter().take(6).enumerate() {
                    let gid = *gid;
                    let item_id: &'static str = match gi {
                        0 => "ctx-tmv-g0",
                        1 => "ctx-tmv-g1",
                        2 => "ctx-tmv-g2",
                        3 => "ctx-tmv-g3",
                        4 => "ctx-tmv-g4",
                        _ => "ctx-tmv-g5",
                    };
                    add_item(
                        item_id,
                        format!("Move to Group: {gname}"),
                        false,
                        Box::new(move |this, _, cx| {
                            this.workbench.update(cx, |wb, cx| {
                                wb.assign_workspace_to_group(workspace_id, Some(gid), cx);
                            });
                        }),
                    );
                }
                if !groups.is_empty() {
                    add_item(
                        "ctx-tmv-ungroup",
                        "Move to Top-Level (Ungroup)".into(),
                        false,
                        Box::new(move |this, _, cx| {
                            this.workbench.update(cx, |wb, cx| {
                                wb.assign_workspace_to_group(workspace_id, None, cx);
                            });
                        }),
                    );
                }
                add_item(
                    "ctx-term-rm",
                    "Remove Workspace".into(),
                    true,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.remove_workspace(workspace_id, cx);
                        });
                    }),
                );
            }
            ContextTarget::Group { group_id, name: _ } => {
                add_item(
                    "ctx-grp-dir",
                    "Add Directory Workspace (Explorer)...".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.pick_directory_workspaces(Some(group_id), cx);
                    }),
                );
                add_item(
                    "ctx-grp-term",
                    "Add Terminal Workspace...".into(),
                    false,
                    Box::new(move |this, window, cx| {
                        this.begin_inline_create(
                            InlineCreateMode::TerminalWorkspace {
                                group_id: Some(group_id),
                            },
                            window,
                            cx,
                        );
                    }),
                );
                add_item(
                    "ctx-grp-sub",
                    "New Sub-Group...".into(),
                    false,
                    Box::new(move |this, window, cx| {
                        this.begin_inline_create(
                            InlineCreateMode::Group {
                                parent_id: Some(group_id),
                            },
                            window,
                            cx,
                        );
                    }),
                );
                add_item(
                    "ctx-grp-del",
                    "Delete Group (Keep Children)".into(),
                    true,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.delete_workspace_group(group_id, cx);
                        });
                    }),
                );
            }
        }

        // Clamp context menu nicely inside sidebar area
        let top = (f32::from(menu.position.y) - 36.0).max(28.0);
        let left = (f32::from(menu.position.x) - 48.0).clamp(8.0, 120.0);

        Some(
            div()
                .absolute()
                .inset_0()
                // Dismiss backdrop as sibling behind the menu so clicks on menu items never bubble into it
                .child(
                    div()
                        .absolute()
                        .inset_0()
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
                )
                .child(
                    v_flex()
                        .absolute()
                        .top(px(top))
                        .left(px(left))
                        .w(px(210.0))
                        .p_1()
                        .gap(px(2.0))
                        .rounded_md()
                        .bg(theme.background)
                        .border_1()
                        .border_color(theme.border)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .children(actions),
                )
                .into_any_element(),
        )
    }
}

impl Render for ExplorerPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg_sidebar = cx.theme().sidebar;
        let fg = cx.theme().foreground;
        let border = cx.theme().border;
        let muted_fg = cx.theme().muted_foreground;
        let danger = cx.theme().danger;

        let wb = self.workbench.read(cx);
        let active_ws_id = wb.registry.active_workspace_id;
        let separate_by_type = wb.config.workspace.separate_by_type;

        let tree_body: AnyElement = if separate_by_type {
            let dir_items = wb.registry.flatten_tree("", Some(true));
            let term_items = wb.registry.flatten_tree("", Some(false));
            v_flex()
                .gap_2()
                .child(
                    div()
                        .px_2()
                        .pt_1()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted_fg)
                        .child("DIRECTORIES"),
                )
                .child(self.render_tree_section(dir_items, active_ws_id, 0, cx))
                .child(
                    div()
                        .px_2()
                        .pt_2()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted_fg)
                        .child("TERMINALS"),
                )
                .child(self.render_tree_section(term_items, active_ws_id, 50_000, cx))
                .into_any_element()
        } else {
            let items = wb.registry.flatten_tree("", None);
            self.render_tree_section(items, active_ws_id, 0, cx)
        };

        let inline_hint = match &self.inline_create {
            Some(InlineCreateMode::Group { parent_id: Some(_) }) => Some("New Sub-Group:"),
            Some(InlineCreateMode::Group { parent_id: None }) => Some("New Group:"),
            Some(InlineCreateMode::TerminalWorkspace { .. }) => Some("New Terminal Workspace:"),
            None => None,
        };

        v_flex()
            .size_full()
            .relative()
            .bg(bg_sidebar)
            .text_color(fg)
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("WORKSPACES"),
                    )
                    .child(
                        h_flex()
                            .gap(px(2.0))
                            .child(
                                Button::new("ws-add-dir")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(IconName::FolderPlus)
                                    .tooltip("Add Directory Workspace (Explorer)...")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pick_directory_workspaces(None, cx);
                                    })),
                            )
                            .child(
                                Button::new("ws-add-term")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(IconName::Terminal)
                                    .tooltip("Add Terminal Workspace")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.begin_inline_create(
                                            InlineCreateMode::TerminalWorkspace { group_id: None },
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("ws-add-grp")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(IconName::LayersPlus)
                                    .tooltip("New Workspace Group")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.begin_inline_create(
                                            InlineCreateMode::Group { parent_id: None },
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("ws-refresh")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .icon(IconName::RefreshCw)
                                    .tooltip("Refresh expanded directories")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_all_expanded(cx);
                                    })),
                            ),
                    ),
            )
            .when_some(inline_hint, |this, hint| {
                this.child(
                    v_flex()
                        .p_1()
                        .gap_1()
                        .border_b_1()
                        .border_color(border)
                        .child(div().text_xs().text_color(muted_fg).child(hint))
                        .child(
                            h_flex()
                                .gap_1()
                                .child(div().flex_1().child(Input::new(&self.inline_input).small()))
                                .child(
                                    Button::new("inline-ok")
                                        .xsmall()
                                        .primary()
                                        .cursor_pointer()
                                        .label("OK")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let raw = this
                                                .inline_input
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_string();
                                            this.submit_inline_create(raw, window, cx);
                                        })),
                                ),
                        ),
                )
            })
            .when_some(self.error_banner.clone(), |this, err| {
                this.child(div().px_2().py_1().text_xs().text_color(danger).child(err))
            })
            .child(
                div()
                    .id("workspace-sidebar-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_1()
                    .child(tree_body),
            )
            .when_some(self.render_context_menu(cx), |this, cm| this.child(cm))
    }
}
