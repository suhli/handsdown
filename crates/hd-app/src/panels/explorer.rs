use crate::perf_log::PerfSpan;
use crate::state::{
    DraggedTreePath, GitDiffTargetKind, GitQuickOp, GitViewKind, WorkbenchEvent, WorkbenchModel,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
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
        workspace_root: PathBuf,
        path: PathBuf,
        env: WorkspaceEnv,
    },
    File {
        workspace_id: Uuid,
        workspace_root: PathBuf,
        path: PathBuf,
        env: WorkspaceEnv,
    },
}

#[derive(Debug, Clone)]
struct ContextMenuState {
    position: Point<Pixels>,
    target: ContextTarget,
    /// Open submenu IDs from root outward (e.g. `["git"]` or `["git", "diff"]`).
    open_path: Vec<&'static str>,
}

enum CtxMenuEntry {
    Header(String),
    Separator,
    Action {
        id: &'static str,
        label: String,
        danger: bool,
        on_click: Box<dyn Fn(&mut ExplorerPanel, &mut Window, &mut Context<ExplorerPanel>)>,
    },
    Submenu {
        id: &'static str,
        label: String,
        items: Vec<CtxMenuEntry>,
    },
}

#[derive(Debug, Clone)]
struct FileClipboard {
    path: PathBuf,
    cut: bool,
}

#[derive(Debug, Clone)]
enum InlineCreateMode {
    Group { parent_id: Option<Uuid> },
    TerminalWorkspace { group_id: Option<Uuid> },
    NewFile { dir: PathBuf, env: WorkspaceEnv },
    NewFolder { dir: PathBuf, env: WorkspaceEnv },
    Rename { path: PathBuf, env: WorkspaceEnv },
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
    file_clipboard: Option<FileClipboard>,
    pending_delete: Option<(PathBuf, bool, WorkspaceEnv)>,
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
            file_clipboard: None,
            pending_delete: None,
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

    fn focus_workspace(&mut self, ws_id: Uuid, cx: &mut Context<Self>) {
        self.workbench.update(cx, |wb, cx| {
            wb.switch_workspace(ws_id, cx);
        });
    }

    fn set_context_dir(&mut self, dir: Option<(PathBuf, WorkspaceEnv)>, cx: &mut Context<Self>) {
        self.workbench.update(cx, |wb, _| {
            wb.set_selected_context_dir(dir);
        });
    }

    /// Focuses a Directory Workspace and toggles expand/collapse.
    /// When clicking the workspace title row (`always_toggle == false`) on an unfocused
    /// already-expanded workspace, focuses it without collapsing its tree.
    fn toggle_dir_workspace(
        &mut self,
        ws_id: Uuid,
        root: PathBuf,
        env: &WorkspaceEnv,
        always_toggle: bool,
        cx: &mut Context<Self>,
    ) {
        let _span = PerfSpan::ui_with("explorer.toggle_workspace", root.display().to_string());
        let was_active = self.workbench.read(cx).registry.active_workspace_id == Some(ws_id);
        self.focus_workspace(ws_id, cx);
        self.set_context_dir(Some((root.clone(), env.clone())), cx);
        if !always_toggle && !was_active && self.expanded_workspaces.contains(&ws_id) {
            cx.notify();
            return;
        }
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

    fn begin_inline_create(
        &mut self,
        mode: InlineCreateMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        let prefill = match &mode {
            InlineCreateMode::Rename { path, .. } => path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string(),
            _ => String::new(),
        };
        self.inline_create = Some(mode);
        self.inline_input
            .update(cx, |inp, cx| inp.set_value(prefill, window, cx));
        let focus = self.inline_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn invalidate_and_reload_dir(&mut self, dir: PathBuf, env: &WorkspaceEnv, cx: &mut Context<Self>) {
        self.workbench.read(cx).dir_cache.lock().invalidate(&dir);
        self.loaded_dirs.remove(&dir);
        self.reload_dir(dir, env, cx);
    }

    fn paste_into_dir(&mut self, target_dir: PathBuf, env: WorkspaceEnv, cx: &mut Context<Self>) {
        let Some(clip) = self.file_clipboard.clone() else {
            return;
        };
        let src = clip.path;
        let is_cut = clip.cut;
        let src_parent = src.parent().map(|p| p.to_path_buf());
        let env_after = env.clone();
        let target_after = target_dir.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("fs.paste", target_dir.display().to_string());
                    let file_name = src
                        .file_name()
                        .ok_or_else(|| anyhow::anyhow!("Invalid source path"))?;
                    let dst = if is_cut {
                        let direct = target_dir.join(file_name);
                        if direct == src {
                            return Ok::<_, anyhow::Error>(direct);
                        }
                        if direct.exists() {
                            unique_dest_path(&target_dir, file_name)
                        } else {
                            direct
                        }
                    } else {
                        unique_dest_path(&target_dir, file_name)
                    };
                    if is_cut {
                        if std::fs::rename(&src, &dst).is_err() {
                            copy_entry_recursive(&src, &dst)?;
                            if src.is_dir() {
                                std::fs::remove_dir_all(&src)?;
                            } else {
                                std::fs::remove_file(&src)?;
                            }
                        }
                    } else {
                        copy_entry_recursive(&src, &dst)?;
                    }
                    Ok(dst)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok(dst) => {
                        if is_cut {
                            this.file_clipboard = None;
                        }
                        if let Some(sp) = src_parent {
                            if sp != target_after {
                                this.invalidate_and_reload_dir(sp, &env_after, cx);
                            }
                        }
                        this.invalidate_and_reload_dir(target_after, &env_after, cx);
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status(
                                format!(
                                    "{} {}",
                                    if is_cut { "Moved to" } else { "Pasted" },
                                    dst.file_name().and_then(|n| n.to_str()).unwrap_or("")
                                ),
                                cx,
                            );
                        });
                    }
                    Err(err) => {
                        this.error_banner = Some(format!("Paste failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn duplicate_entry(&mut self, src: PathBuf, env: WorkspaceEnv, cx: &mut Context<Self>) {
        let Some(parent) = src.parent().map(|p| p.to_path_buf()) else {
            return;
        };
        let parent_after = parent.clone();
        let env_after = env.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("fs.duplicate", src.display().to_string());
                    let fname = src
                        .file_name()
                        .ok_or_else(|| anyhow::anyhow!("Invalid file name"))?;
                    let dst = unique_dest_path(&parent, fname);
                    copy_entry_recursive(&src, &dst)?;
                    Ok::<_, anyhow::Error>(dst)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok(dst) => {
                        this.invalidate_and_reload_dir(parent_after, &env_after, cx);
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status(
                                format!(
                                    "Duplicated as {}",
                                    dst.file_name().and_then(|n| n.to_str()).unwrap_or("")
                                ),
                                cx,
                            );
                        });
                    }
                    Err(err) => {
                        this.error_banner = Some(format!("Duplicate failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn execute_confirmed_delete(&mut self, cx: &mut Context<Self>) {
        let Some((path, is_dir, env)) = self.pending_delete.take() else {
            return;
        };
        let parent = path.parent().map(|p| p.to_path_buf());
        let env_after = env.clone();
        cx.spawn(async move |this, cx| {
            let p_bg = path.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _span = PerfSpan::bg("fs.delete", p_bg.display().to_string());
                    if is_dir {
                        std::fs::remove_dir_all(&p_bg)?;
                    } else {
                        std::fs::remove_file(&p_bg)?;
                    }
                    Ok::<_, anyhow::Error>(())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok(()) => {
                        if let Some(p) = parent {
                            this.invalidate_and_reload_dir(p, &env_after, cx);
                        }
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status(
                                format!(
                                    "Deleted {}",
                                    path.file_name().and_then(|n| n.to_str()).unwrap_or("")
                                ),
                                cx,
                            );
                        });
                    }
                    Err(err) => {
                        this.error_banner = Some(format!("Delete failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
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
                InlineCreateMode::NewFile { .. }
                | InlineCreateMode::NewFolder { .. }
                | InlineCreateMode::Rename { .. } => {
                    cx.notify();
                    return;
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
            InlineCreateMode::NewFile { dir, env } => {
                let target = dir.join(&name);
                let dir_after = dir.clone();
                let env_after = env.clone();
                cx.spawn(async move |this, cx| {
                    let t_bg = target.clone();
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            if let Some(p) = t_bg.parent() {
                                std::fs::create_dir_all(p)?;
                            }
                            if !t_bg.exists() {
                                std::fs::write(&t_bg, b"")?;
                            }
                            Ok::<_, anyhow::Error>(t_bg)
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        match res {
                            Ok(created) => {
                                this.invalidate_and_reload_dir(dir_after, &env_after, cx);
                                this.workbench.update(cx, |wb, cx| {
                                    wb.open_file(created, None, cx);
                                });
                            }
                            Err(err) => {
                                this.error_banner = Some(format!("Create file failed: {err}"));
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            InlineCreateMode::NewFolder { dir, env } => {
                let target = dir.join(&name);
                let dir_after = dir.clone();
                let env_after = env.clone();
                cx.spawn(async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            std::fs::create_dir_all(&target)?;
                            Ok::<_, anyhow::Error>(())
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        match res {
                            Ok(()) => this.invalidate_and_reload_dir(dir_after, &env_after, cx),
                            Err(err) => {
                                this.error_banner = Some(format!("Create folder failed: {err}"));
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            InlineCreateMode::Rename { path, env } => {
                let Some(parent) = path.parent().map(|p| p.to_path_buf()) else {
                    return;
                };
                let target = parent.join(&name);
                if target == path {
                    cx.notify();
                    return;
                }
                let parent_after = parent.clone();
                let env_after = env.clone();
                cx.spawn(async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            std::fs::rename(&path, &target)?;
                            Ok::<_, anyhow::Error>(target)
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        match res {
                            Ok(renamed) => {
                                this.invalidate_and_reload_dir(parent_after, &env_after, cx);
                                this.workbench.update(cx, |wb, cx| {
                                    wb.set_status(
                                        format!(
                                            "Renamed to {}",
                                            renamed
                                                .file_name()
                                                .and_then(|n| n.to_str())
                                                .unwrap_or("")
                                        ),
                                        cx,
                                    );
                                });
                            }
                            Err(err) => {
                                this.error_banner = Some(format!("Rename failed: {err}"));
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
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
                                        open_path: Vec::new(),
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
                                .when(is_active, |row| {
                                    row.border_l_2().border_color(theme.primary)
                                })
                                .hover(|s| s.bg(theme.list_active.opacity(0.6)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.context_menu = None;
                                    this.workbench.update(cx, |wb, cx| {
                                        wb.switch_workspace(ws_id, cx);
                                        wb.set_selected_context_dir(None);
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
                                        this.focus_workspace(ws_id, cx);
                                        this.set_context_dir(None, cx);
                                        this.context_menu = Some(ContextMenuState {
                                            position: ev.position,
                                            target: ContextTarget::TerminalWorkspace {
                                                workspace_id: ws_id,
                                                name: ws_name_ctx.clone(),
                                                env: ws_env_ctx.clone(),
                                            },
                                            open_path: Vec::new(),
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
                                    .when(!is_highlighted && is_active, |row| {
                                        row.border_l_2().border_color(theme.primary)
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
                                            false,
                                            cx,
                                        );
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                            let _span = PerfSpan::ui("explorer.open_context_menu.dir_ws");
                                            this.focus_workspace(ws_id, cx);
                                            this.set_context_dir(
                                                Some((root_ctx.clone(), env_ctx.clone())),
                                                cx,
                                            );
                                            this.context_menu = Some(ContextMenuState {
                                                position: ev.position,
                                                target: ContextTarget::DirectoryWorkspace {
                                                    workspace_id: ws_id,
                                                    name: name_ctx.clone(),
                                                    path: root_ctx.clone(),
                                                    env: env_ctx.clone(),
                                                },
                                                open_path: Vec::new(),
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
                                                        true,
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
                                let ws_root_ctx = root_path.clone();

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
                                        this.focus_workspace(ws_id, cx);
                                        let target_dir = if is_dir {
                                            Some(p_click.clone())
                                        } else {
                                            p_click.parent().map(|p| p.to_path_buf())
                                        };
                                        this.set_context_dir(
                                            target_dir.map(|d| (d, env_f.clone())),
                                            cx,
                                        );
                                        if is_dir {
                                            this.toggle_dir(p_click.clone(), &env_f, cx);
                                        } else {
                                            this.workbench.update(cx, |wb, cx| {
                                                wb.open_file(p_click.clone(), None, cx);
                                            });
                                        }
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                            let _span = PerfSpan::ui("explorer.open_context_menu.entry");
                                            this.selected_path = Some(p_ctx.clone());
                                            this.focus_workspace(ws_id, cx);
                                            let target_dir = if is_dir {
                                                Some(p_ctx.clone())
                                            } else {
                                                p_ctx.parent().map(|p| p.to_path_buf())
                                            };
                                            this.set_context_dir(
                                                target_dir.map(|d| (d, env_f_ctx.clone())),
                                                cx,
                                            );
                                            let target = if is_dir {
                                                ContextTarget::SubFolder {
                                                    workspace_id: ws_id,
                                                    workspace_root: ws_root_ctx.clone(),
                                                    path: p_ctx.clone(),
                                                    env: env_f_ctx.clone(),
                                                }
                                            } else {
                                                ContextTarget::File {
                                                    workspace_id: ws_id,
                                                    workspace_root: ws_root_ctx.clone(),
                                                    path: p_ctx.clone(),
                                                    env: env_f_ctx.clone(),
                                                }
                                            };
                                            this.context_menu = Some(ContextMenuState {
                                                position: ev.position,
                                                target,
                                                open_path: Vec::new(),
                                            });
                                            cx.notify();
                                        }),
                                    )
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

    fn render_menu_panel(
        &self,
        menu_id: &'static str,
        entries: Vec<CtxMenuEntry>,
        depth: usize,
        open_path: &[&'static str],
        panel_x: f32,
        viewport_w: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const MENU_W: f32 = 224.0;
        const EDGE_MARGIN: f32 = 8.0;

        let border_col = cx.theme().border;
        let fg_col = cx.theme().foreground;
        let muted_col = cx.theme().muted_foreground;
        let danger_col = cx.theme().danger;
        let list_active = cx.theme().list_active;

        let mut rendered: Vec<AnyElement> = Vec::with_capacity(entries.len());
        for entry in entries {
            match entry {
                CtxMenuEntry::Header(title) => {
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
                CtxMenuEntry::Separator => {
                    rendered.push(
                        div()
                            .my(px(2.0))
                            .h(px(1.0))
                            .w_full()
                            .bg(border_col)
                            .into_any_element(),
                    );
                }
                CtxMenuEntry::Action {
                    id,
                    label,
                    danger,
                    on_click,
                } => {
                    let color = if danger { danger_col } else { fg_col };
                    rendered.push(
                        div()
                            .id(id)
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(color)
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
                }
                CtxMenuEntry::Submenu { id, label, items } => {
                    let is_open = open_path.get(depth).copied() == Some(id);
                    // Prefer opening to the right; flip left when there is more free space on the left.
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
                        let sub_box = self.render_menu_panel(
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
                            .with_priority(12 + depth),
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
            .id(SharedString::from(format!("ctx-panel-{menu_id}")))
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

    fn build_diff_with_submenu(
        ws_id: Uuid,
        repo_root: PathBuf,
        rel_opt: Option<String>,
        is_dir: bool,
        submenu_id: &'static str,
        label: &str,
        id_head: &'static str,
        id_rev: &'static str,
        id_br: &'static str,
        id_tag: &'static str,
    ) -> CtxMenuEntry {
        let targets: [(&'static str, &'static str, GitDiffTargetKind); 4] = [
            (id_head, "HEAD (Working Tree)", GitDiffTargetKind::Head),
            (
                id_rev,
                "Specific Revision (Graph)...",
                GitDiffTargetKind::RevisionGraph,
            ),
            (id_br, "Branch...", GitDiffTargetKind::Branch),
            (id_tag, "Tag...", GitDiffTargetKind::Tag),
        ];
        let items = targets
            .into_iter()
            .map(|(sid, slabel, kind)| {
                let root_d = repo_root.clone();
                let rel_d = rel_opt.clone();
                CtxMenuEntry::Action {
                    id: sid,
                    label: slabel.into(),
                    danger: false,
                    on_click: Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_git_diff_with_tab(
                                ws_id,
                                root_d.clone(),
                                rel_d.clone(),
                                is_dir,
                                kind,
                                cx,
                            );
                        });
                    }),
                }
            })
            .collect();
        CtxMenuEntry::Submenu {
            id: submenu_id,
            label: label.into(),
            items,
        }
    }

    fn build_move_to_group_submenu(
        workspace_id: Uuid,
        groups: &[(Uuid, String)],
        submenu_id: &'static str,
        ungroup_id: &'static str,
        group_ids: [&'static str; 6],
    ) -> Option<CtxMenuEntry> {
        if groups.is_empty() {
            return None;
        }
        let mut items: Vec<CtxMenuEntry> = Vec::new();
        for (gi, (gid, gname)) in groups.iter().take(6).enumerate() {
            let gid = *gid;
            items.push(CtxMenuEntry::Action {
                id: group_ids[gi],
                label: gname.clone(),
                danger: false,
                on_click: Box::new(move |this, _, cx| {
                    this.workbench.update(cx, |wb, cx| {
                        wb.assign_workspace_to_group(workspace_id, Some(gid), cx);
                    });
                }),
            });
        }
        items.push(CtxMenuEntry::Separator);
        items.push(CtxMenuEntry::Action {
            id: ungroup_id,
            label: "Top-Level (Ungroup)".into(),
            danger: false,
            on_click: Box::new(move |this, _, cx| {
                this.workbench.update(cx, |wb, cx| {
                    wb.assign_workspace_to_group(workspace_id, None, cx);
                });
            }),
        });
        Some(CtxMenuEntry::Submenu {
            id: submenu_id,
            label: "Move to Group".into(),
            items,
        })
    }

    fn render_context_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        const MENU_W: f32 = 224.0;
        const EDGE_MARGIN: f32 = 8.0;

        let menu = self.context_menu.clone()?;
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
            ContextTarget::File { path, .. } => {
                let fname = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("File");
                format!("File: {fname}")
            }
        };
        let has_clipboard = self.file_clipboard.is_some();
        let mut entries: Vec<CtxMenuEntry> = vec![CtxMenuEntry::Header(header_title)];

        macro_rules! push_action {
            ($vec:expr, $id:expr, $label:expr, $danger:expr, $cb:expr $(,)?) => {
                $vec.push(CtxMenuEntry::Action {
                    id: $id,
                    label: $label,
                    danger: $danger,
                    on_click: $cb,
                });
            };
        }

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
                push_action!(
                    entries,
                    "ctx-open-term",
                    "Open in Terminal".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_terminal_for(
                                Some(p_term.clone()),
                                n_term.clone(),
                                e_term.clone(),
                                cx,
                            );
                        });
                    }),
                );

                // Floating Git submenu (with nested floating Diff with... submenu!)
                let mut git_items: Vec<CtxMenuEntry> = Vec::new();
                let view_items: [(&'static str, &'static str, GitViewKind); 6] = [
                    ("ctx-ws-g-chg", "Local Changes & Commit", GitViewKind::Changes),
                    ("ctx-ws-g-log", "Log / Graph & Branches", GitViewKind::LogGraph),
                    ("ctx-ws-g-rev", "Agent Review & Baseline", GitViewKind::Review),
                    ("ctx-ws-g-cf", "Merge Conflicts", GitViewKind::Conflicts),
                    ("ctx-ws-g-rb", "Interactive Rebase", GitViewKind::InteractiveRebase),
                    ("ctx-ws-g-tools", "Stash / Shelf / Worktrees", GitViewKind::Tools),
                ];
                for (vid, vlabel, vkind) in view_items {
                    push_action!(
                        git_items,
                        vid,
                        vlabel.into(),
                        false,
                        Box::new(move |this, _, cx| {
                            this.workbench.update(cx, |wb, cx| {
                                wb.open_git_view_tab(workspace_id, vkind, cx);
                            });
                        }),
                    );
                }
                git_items.push(CtxMenuEntry::Separator);
                let root_hist = path.clone();
                push_action!(
                    git_items,
                    "ctx-ws-git-hist",
                    "Show History".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_git_history_tab(workspace_id, root_hist.clone(), None, true, cx);
                        });
                    }),
                );
                git_items.push(Self::build_diff_with_submenu(
                    workspace_id,
                    path.clone(),
                    None,
                    true,
                    "ctx-ws-diff-sub",
                    "Diff with...",
                    "ctx-ws-diff-head",
                    "ctx-ws-diff-rev",
                    "ctx-ws-diff-br",
                    "ctx-ws-diff-tag",
                ));
                git_items.push(CtxMenuEntry::Separator);
                let op_items: [(&'static str, &'static str, GitQuickOp); 3] = [
                    ("ctx-ws-g-fetch", "Fetch", GitQuickOp::Fetch),
                    ("ctx-ws-g-pull", "Pull", GitQuickOp::Pull),
                    ("ctx-ws-g-push", "Push", GitQuickOp::Push),
                ];
                for (oid, olabel, okind) in op_items {
                    push_action!(
                        git_items,
                        oid,
                        olabel.into(),
                        false,
                        Box::new(move |this, _, cx| {
                            this.workbench.update(cx, |wb, cx| {
                                wb.run_git_quick_op(workspace_id, okind, cx);
                            });
                        }),
                    );
                }
                entries.push(CtxMenuEntry::Submenu {
                    id: "ctx-ws-git-sub",
                    label: "Git".into(),
                    items: git_items,
                });

                entries.push(CtxMenuEntry::Separator);
                let p_nf = path.clone();
                let e_nf = env.clone();
                push_action!(
                    entries,
                    "ctx-ws-newfile",
                    "New File...".into(),
                    false,
                    Box::new(move |this, window, cx| {
                        this.begin_inline_create(
                            InlineCreateMode::NewFile {
                                dir: p_nf.clone(),
                                env: e_nf.clone(),
                            },
                            window,
                            cx,
                        );
                    }),
                );
                let p_nd = path.clone();
                let e_nd = env.clone();
                push_action!(
                    entries,
                    "ctx-ws-newdir",
                    "New Folder...".into(),
                    false,
                    Box::new(move |this, window, cx| {
                        this.begin_inline_create(
                            InlineCreateMode::NewFolder {
                                dir: p_nd.clone(),
                                env: e_nd.clone(),
                            },
                            window,
                            cx,
                        );
                    }),
                );
                if has_clipboard {
                    let p_pst = path.clone();
                    let e_pst = env.clone();
                    push_action!(
                        entries,
                        "ctx-ws-paste",
                        "Paste".into(),
                        false,
                        Box::new(move |this, _, cx| {
                            this.paste_into_dir(p_pst.clone(), e_pst.clone(), cx);
                        }),
                    );
                }
                if let Some(mv_sub) = Self::build_move_to_group_submenu(
                    workspace_id,
                    &groups,
                    "ctx-ws-mv-sub",
                    "ctx-mv-ungroup",
                    [
                        "ctx-mv-g0",
                        "ctx-mv-g1",
                        "ctx-mv-g2",
                        "ctx-mv-g3",
                        "ctx-mv-g4",
                        "ctx-mv-g5",
                    ],
                ) {
                    entries.push(mv_sub);
                }
                entries.push(CtxMenuEntry::Separator);
                push_action!(
                    entries,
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
                workspace_root,
                path,
                env,
            } => {
                let p_nf = path.clone();
                let e_nf = env.clone();
                push_action!(
                    entries,
                    "ctx-sub-newfile",
                    "New File...".into(),
                    false,
                    Box::new(move |this, window, cx| {
                        this.begin_inline_create(
                            InlineCreateMode::NewFile {
                                dir: p_nf.clone(),
                                env: e_nf.clone(),
                            },
                            window,
                            cx,
                        );
                    }),
                );
                let p_nd = path.clone();
                let e_nd = env.clone();
                push_action!(
                    entries,
                    "ctx-sub-newdir",
                    "New Folder...".into(),
                    false,
                    Box::new(move |this, window, cx| {
                        this.begin_inline_create(
                            InlineCreateMode::NewFolder {
                                dir: p_nd.clone(),
                                env: e_nd.clone(),
                            },
                            window,
                            cx,
                        );
                    }),
                );
                entries.push(CtxMenuEntry::Separator);
                let p_cp = path.clone();
                push_action!(
                    entries,
                    "ctx-sub-copy",
                    "Copy".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.file_clipboard = Some(FileClipboard {
                            path: p_cp.clone(),
                            cut: false,
                        });
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status("Copied folder to clipboard", cx);
                        });
                    }),
                );
                let p_cut = path.clone();
                push_action!(
                    entries,
                    "ctx-sub-cut",
                    "Cut".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.file_clipboard = Some(FileClipboard {
                            path: p_cut.clone(),
                            cut: true,
                        });
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status("Cut folder to clipboard", cx);
                        });
                    }),
                );
                if has_clipboard {
                    let p_pst = path.clone();
                    let e_pst = env.clone();
                    push_action!(
                        entries,
                        "ctx-sub-paste",
                        "Paste".into(),
                        false,
                        Box::new(move |this, _, cx| {
                            this.paste_into_dir(p_pst.clone(), e_pst.clone(), cx);
                        }),
                    );
                }
                let p_ren = path.clone();
                let e_ren = env.clone();
                push_action!(
                    entries,
                    "ctx-sub-rename",
                    "Rename...".into(),
                    false,
                    Box::new(move |this, window, cx| {
                        this.begin_inline_create(
                            InlineCreateMode::Rename {
                                path: p_ren.clone(),
                                env: e_ren.clone(),
                            },
                            window,
                            cx,
                        );
                    }),
                );
                let p_abs = path.to_string_lossy().to_string();
                push_action!(
                    entries,
                    "ctx-sub-cp-path",
                    "Copy Path".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(p_abs.clone()));
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status("Copied folder path", cx);
                        });
                    }),
                );
                let rel_str = path
                    .strip_prefix(&workspace_root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                let rel_str_cp = rel_str.clone();
                push_action!(
                    entries,
                    "ctx-sub-cp-rel",
                    "Copy Relative Path".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(rel_str_cp.clone()));
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status("Copied relative path", cx);
                        });
                    }),
                );
                entries.push(CtxMenuEntry::Separator);
                let p_term = path.clone();
                let title = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Terminal")
                    .to_string();
                let e_term = env.clone();
                push_action!(
                    entries,
                    "ctx-sub-term",
                    "Open Folder in Terminal".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_terminal_for(
                                Some(p_term.clone()),
                                title.clone(),
                                e_term.clone(),
                                cx,
                            );
                        });
                    }),
                );

                // Floating Git submenu for SubFolder
                let mut git_items: Vec<CtxMenuEntry> = Vec::new();
                let root_hist = workspace_root.clone();
                let rel_hist = Some(rel_str.clone());
                push_action!(
                    git_items,
                    "ctx-sub-git-hist",
                    "Show History".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_git_history_tab(
                                workspace_id,
                                root_hist.clone(),
                                rel_hist.clone(),
                                true,
                                cx,
                            );
                        });
                    }),
                );
                git_items.push(Self::build_diff_with_submenu(
                    workspace_id,
                    workspace_root.clone(),
                    Some(rel_str),
                    true,
                    "ctx-sub-diff-sub",
                    "Diff with...",
                    "ctx-sub-diff-head",
                    "ctx-sub-diff-rev",
                    "ctx-sub-diff-br",
                    "ctx-sub-diff-tag",
                ));
                git_items.push(CtxMenuEntry::Separator);
                push_action!(
                    git_items,
                    "ctx-sub-g-chg",
                    "Local Changes & Commit".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_git_view_tab(workspace_id, GitViewKind::Changes, cx);
                        });
                    }),
                );
                push_action!(
                    git_items,
                    "ctx-sub-g-log",
                    "Log / Graph & Branches".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_git_view_tab(workspace_id, GitViewKind::LogGraph, cx);
                        });
                    }),
                );
                entries.push(CtxMenuEntry::Submenu {
                    id: "ctx-sub-git-sub",
                    label: "Git".into(),
                    items: git_items,
                });

                entries.push(CtxMenuEntry::Separator);
                let p_ref = path.clone();
                let e_ref = env.clone();
                push_action!(
                    entries,
                    "ctx-sub-ref",
                    "Refresh Folder".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.invalidate_and_reload_dir(p_ref.clone(), &e_ref, cx);
                    }),
                );
                let p_del = path.clone();
                let e_del = env.clone();
                push_action!(
                    entries,
                    "ctx-sub-del",
                    "Delete Folder".into(),
                    true,
                    Box::new(move |this, _, _| {
                        this.pending_delete = Some((p_del.clone(), true, e_del.clone()));
                    }),
                );
            }
            ContextTarget::File {
                workspace_id,
                workspace_root,
                path,
                env,
            } => {
                let rel_path = path
                    .strip_prefix(&workspace_root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");

                let p_open = path.clone();
                push_action!(
                    entries,
                    "ctx-file-open",
                    "Open".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_file(p_open.clone(), None, cx);
                        });
                    }),
                );
                entries.push(CtxMenuEntry::Separator);
                let p_cp = path.clone();
                push_action!(
                    entries,
                    "ctx-file-copy",
                    "Copy".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.file_clipboard = Some(FileClipboard {
                            path: p_cp.clone(),
                            cut: false,
                        });
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status("Copied file to clipboard", cx);
                        });
                    }),
                );
                let p_cut = path.clone();
                push_action!(
                    entries,
                    "ctx-file-cut",
                    "Cut".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.file_clipboard = Some(FileClipboard {
                            path: p_cut.clone(),
                            cut: true,
                        });
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status("Cut file to clipboard", cx);
                        });
                    }),
                );
                if has_clipboard {
                    if let Some(parent) = path.parent().map(|p| p.to_path_buf()) {
                        let e_pst = env.clone();
                        push_action!(
                            entries,
                            "ctx-file-paste",
                            "Paste in Folder".into(),
                            false,
                            Box::new(move |this, _, cx| {
                                this.paste_into_dir(parent.clone(), e_pst.clone(), cx);
                            }),
                        );
                    }
                }
                let p_dup = path.clone();
                let e_dup = env.clone();
                push_action!(
                    entries,
                    "ctx-file-dup",
                    "Duplicate".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.duplicate_entry(p_dup.clone(), e_dup.clone(), cx);
                    }),
                );
                let p_ren = path.clone();
                let e_ren = env.clone();
                push_action!(
                    entries,
                    "ctx-file-rename",
                    "Rename...".into(),
                    false,
                    Box::new(move |this, window, cx| {
                        this.begin_inline_create(
                            InlineCreateMode::Rename {
                                path: p_ren.clone(),
                                env: e_ren.clone(),
                            },
                            window,
                            cx,
                        );
                    }),
                );
                let p_abs = path.to_string_lossy().to_string();
                push_action!(
                    entries,
                    "ctx-file-cp-path",
                    "Copy Path".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(p_abs.clone()));
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status("Copied file path", cx);
                        });
                    }),
                );
                let rel_cp = rel_path.clone();
                push_action!(
                    entries,
                    "ctx-file-cp-rel",
                    "Copy Relative Path".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(rel_cp.clone()));
                        this.workbench.update(cx, |wb, cx| {
                            wb.set_status("Copied relative path", cx);
                        });
                    }),
                );

                // Git File Actions + floating Diff with... submenu
                entries.push(CtxMenuEntry::Separator);
                let root_blame = workspace_root.clone();
                let rel_blame = rel_path.clone();
                push_action!(
                    entries,
                    "ctx-file-git-blame",
                    "Git: Annotate with Git Blame".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_git_blame_tab(
                                Some(workspace_id),
                                root_blame.clone(),
                                rel_blame.clone(),
                                None,
                                cx,
                            );
                        });
                    }),
                );
                let root_hist = workspace_root.clone();
                let rel_hist = Some(rel_path.clone());
                push_action!(
                    entries,
                    "ctx-file-git-hist",
                    "Git: Show History".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_git_history_tab(
                                workspace_id,
                                root_hist.clone(),
                                rel_hist.clone(),
                                false,
                                cx,
                            );
                        });
                    }),
                );
                entries.push(Self::build_diff_with_submenu(
                    workspace_id,
                    workspace_root,
                    Some(rel_path),
                    false,
                    "ctx-file-diff-sub",
                    "Git: Diff with...",
                    "ctx-file-diff-head",
                    "ctx-file-diff-rev",
                    "ctx-file-diff-br",
                    "ctx-file-diff-tag",
                ));
                push_action!(
                    entries,
                    "ctx-file-g-chg",
                    "Git: Local Changes & Commit".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_git_view_tab(workspace_id, GitViewKind::Changes, cx);
                        });
                    }),
                );

                entries.push(CtxMenuEntry::Separator);
                let p_del = path.clone();
                let e_del = env.clone();
                push_action!(
                    entries,
                    "ctx-file-del",
                    "Delete File".into(),
                    true,
                    Box::new(move |this, _, _| {
                        this.pending_delete = Some((p_del.clone(), false, e_del.clone()));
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
                push_action!(
                    entries,
                    "ctx-term-open",
                    "Open Terminal".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.workbench.update(cx, |wb, cx| {
                            wb.open_terminal_for(None, n.clone(), e.clone(), cx);
                        });
                    }),
                );
                if let Some(mv_sub) = Self::build_move_to_group_submenu(
                    workspace_id,
                    &groups,
                    "ctx-term-mv-sub",
                    "ctx-tmv-ungroup",
                    [
                        "ctx-tmv-g0",
                        "ctx-tmv-g1",
                        "ctx-tmv-g2",
                        "ctx-tmv-g3",
                        "ctx-tmv-g4",
                        "ctx-tmv-g5",
                    ],
                ) {
                    entries.push(mv_sub);
                }
                entries.push(CtxMenuEntry::Separator);
                push_action!(
                    entries,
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
                push_action!(
                    entries,
                    "ctx-grp-dir",
                    "Add Directory Workspace (Explorer)...".into(),
                    false,
                    Box::new(move |this, _, cx| {
                        this.pick_directory_workspaces(Some(group_id), cx);
                    }),
                );
                push_action!(
                    entries,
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
                push_action!(
                    entries,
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
                entries.push(CtxMenuEntry::Separator);
                push_action!(
                    entries,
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

        let viewport = window.viewport_size();
        let vw = f32::from(viewport.width);
        let pos_x = f32::from(menu.position.x);
        let root_open_left = pos_x + MENU_W > vw - EDGE_MARGIN;
        let root_x = if root_open_left {
            (pos_x - MENU_W).max(EDGE_MARGIN)
        } else {
            pos_x.max(EDGE_MARGIN)
        };
        let root_panel = self.render_menu_panel(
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
                                    .id("explorer-ctx-backdrop")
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
                    .with_priority(10),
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
                    .with_priority(11),
                )
                .into_any_element(),
        )
    }
}

impl Render for ExplorerPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            Some(InlineCreateMode::NewFile { .. }) => Some("New File Name:"),
            Some(InlineCreateMode::NewFolder { .. }) => Some("New Folder Name:"),
            Some(InlineCreateMode::Rename { .. }) => Some("Rename To:"),
            None => None,
        };

        v_flex()
            .size_full()
            .relative()
            .bg(bg_sidebar)
            .text_color(fg)
            .child(
                h_flex()
                    .w_full()
                    .h(px(crate::ui::HEADER_HEIGHT))
                    .px_3()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(border.opacity(0.75))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted_fg)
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
            .when_some(self.pending_delete.clone(), |this, (path, is_dir, _)| {
                let fname = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("item")
                    .to_string();
                let kind = if is_dir { "folder" } else { "file" };
                this.child(
                    v_flex()
                        .p_2()
                        .gap_1()
                        .bg(danger.opacity(0.14))
                        .border_b_1()
                        .border_color(danger)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Delete {kind} '{fname}'?")),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("exp-del-yes")
                                        .xsmall()
                                        .danger()
                                        .cursor_pointer()
                                        .label("Delete")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.execute_confirmed_delete(cx);
                                        })),
                                )
                                .child(
                                    Button::new("exp-del-no")
                                        .xsmall()
                                        .outline()
                                        .cursor_pointer()
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pending_delete = None;
                                            cx.notify();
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
                    .flex_1()
                    .size_full()
                    .overflow_y_scrollbar()
                    .id("workspace-sidebar-scroll")
                    .p_1()
                    .child(tree_body),
            )
            .when_some(self.render_context_menu(window, cx), |this, cm| this.child(cm))
    }
}

fn unique_dest_path(target_dir: &std::path::Path, original_name: &std::ffi::OsStr) -> PathBuf {
    let direct = target_dir.join(original_name);
    if !direct.exists() {
        return direct;
    }
    let name_path = std::path::Path::new(original_name);
    let stem = name_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("copy");
    let ext = name_path.extension().and_then(|e| e.to_str());
    for n in 1..1000usize {
        let candidate_name = match (n, ext) {
            (1, Some(e)) => format!("{stem} copy.{e}"),
            (1, None) => format!("{stem} copy"),
            (k, Some(e)) => format!("{stem} copy {k}.{e}"),
            (k, None) => format!("{stem} copy {k}"),
        };
        let cand = target_dir.join(candidate_name);
        if !cand.exists() {
            return cand;
        }
    }
    target_dir.join(format!("{stem}_copy"))
}

fn copy_entry_recursive(src: &std::path::Path, dst: &std::path::Path) -> anyhow::Result<()> {
    if src.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            let child_src = entry.path();
            let child_dst = dst.join(entry.file_name());
            copy_entry_recursive(&child_src, &child_dst)?;
        }
    } else {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dst)?;
    }
    Ok(())
}
