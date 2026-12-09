use crate::state::{WorkbenchEvent, WorkbenchModel};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::{DirEntryInfo, WorkspaceEnv, WorkspaceState};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub struct ExplorerPanel {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    expanded: HashSet<PathBuf>,
    loaded_dirs: HashMap<PathBuf, Vec<DirEntryInfo>>,
    selected_path: Option<PathBuf>,
    open_path_input: Entity<InputState>,
    show_open_box: bool,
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
        "Explorer"
    }
}

impl ExplorerPanel {
    pub fn new(
        workbench: Entity<WorkbenchModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let open_path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Path (e.g. C:\\Projects\\app or /home/dev in WSL)")
        });

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&workbench, |this, _, event, cx| match event {
            WorkbenchEvent::FsChanged(batch) => {
                if batch.overflowed {
                    this.refresh_expanded(cx);
                } else {
                    for dir in &batch.affected_dirs {
                        if this.expanded.contains(dir) || this.loaded_dirs.contains_key(dir) {
                            this.reload_dir(dir.clone(), cx);
                        }
                    }
                }
            }
            WorkbenchEvent::WorkspaceChanged => {
                this.expanded.clear();
                this.loaded_dirs.clear();
                this.ensure_roots_loaded(cx);
                cx.notify();
            }
            _ => {}
        }));

        subs.push(cx.subscribe_in(&open_path_input, window, |this, input, ev, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                let raw = input.read(cx).value().trim().to_string();
                if !raw.is_empty() {
                    this.open_workspace_path(raw, window, cx);
                }
            }
        }));

        let mut panel = Self {
            workbench,
            focus_handle,
            expanded: HashSet::new(),
            loaded_dirs: HashMap::new(),
            selected_path: None,
            open_path_input,
            show_open_box: false,
            error_banner: None,
            _subscriptions: subs,
        };
        panel.ensure_roots_loaded(cx);
        panel
    }

    fn ensure_roots_loaded(&mut self, cx: &mut Context<Self>) {
        let roots = self.workbench.read(cx).active_roots();
        for root in roots {
            self.expanded.insert(root.clone());
            self.reload_dir(root, cx);
        }
    }

    fn refresh_expanded(&mut self, cx: &mut Context<Self>) {
        let dirs: Vec<PathBuf> = self.expanded.iter().cloned().collect();
        for dir in dirs {
            self.reload_dir(dir, cx);
        }
    }

    fn reload_dir(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let res = self.workbench.read(cx).read_dir_cached(&dir);
        match res {
            Ok(entries) => {
                self.loaded_dirs.insert(dir, entries);
                self.error_banner = None;
            }
            Err(err) => {
                self.error_banner = Some(format!("Read error: {err}"));
            }
        }
        cx.notify();
    }

    fn toggle_dir(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if self.expanded.contains(&dir) {
            self.expanded.remove(&dir);
        } else {
            self.expanded.insert(dir.clone());
            if !self.loaded_dirs.contains_key(&dir) {
                self.reload_dir(dir, cx);
            }
        }
        cx.notify();
    }

    fn open_workspace_path(&mut self, raw: String, window: &mut Window, cx: &mut Context<Self>) {
        let path = PathBuf::from(&raw);
        let ws = if let Some(unc) = hd_core::parse_wsl_unc(&raw) {
            let name = PathBuf::from(&unc.linux_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("WSL")
                .to_string();
            let mut w = WorkspaceState::new_local(name, vec![PathBuf::from(&unc.linux_path)]);
            w.env = WorkspaceEnv::Wsl {
                distro: unc.distro,
                automount_root: "/mnt".into(),
            };
            w
        } else if path.exists() {
            let abs = std::fs::canonicalize(&path).unwrap_or(path);
            let name = abs
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Workspace")
                .to_string();
            WorkspaceState::new_local(name, vec![abs])
        } else {
            self.error_banner = Some(format!("Path does not exist: {raw}"));
            cx.notify();
            return;
        };

        self.show_open_box = false;
        self.error_banner = None;
        self.open_path_input.update(cx, |inp, cx| {
            inp.set_value("", window, cx);
        });
        self.workbench.update(cx, |wb, cx| {
            wb.add_and_switch_workspace(ws, cx);
        });
    }

    fn flatten_visible_rows(&self, roots: &[PathBuf]) -> Vec<(usize, DirEntryInfo)> {
        let mut out = Vec::new();
        for root in roots {
            if let Some(entries) = self.loaded_dirs.get(root) {
                for entry in entries {
                    self.collect_node(entry, 0, &mut out);
                }
            }
        }
        out
    }

    fn collect_node(&self, entry: &DirEntryInfo, depth: usize, out: &mut Vec<(usize, DirEntryInfo)>) {
        out.push((depth, entry.clone()));
        if entry.is_dir && self.expanded.contains(&entry.path) {
            if let Some(children) = self.loaded_dirs.get(&entry.path) {
                for child in children {
                    self.collect_node(child, depth + 1, out);
                }
            }
        }
    }
}

impl Render for ExplorerPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let ws = self.workbench.read(cx).active_workspace().cloned();
        let roots = ws.as_ref().map(|w| w.roots.clone()).unwrap_or_default();
        let ws_name = ws
            .as_ref()
            .map(|w| w.name.clone())
            .unwrap_or_else(|| "No Workspace".into());
        let env_label = match ws.as_ref().map(|w| &w.env) {
            Some(WorkspaceEnv::Wsl { distro, .. }) => format!("WSL: {distro}"),
            Some(WorkspaceEnv::Ssh { host, .. }) => format!("SSH: {host}"),
            _ => "Local".to_string(),
        };
        let rows = self.flatten_visible_rows(&roots);

        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .text_color(theme.foreground)
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(ws_name),
                            )
                            .child(
                                div()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(theme.secondary)
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(env_label),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("exp-open-folder")
                                    .xsmall()
                                    .ghost()
                                    .label("+Dir")
                                    .tooltip("Open local folder or WSL path")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_open_box = !this.show_open_box;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("exp-term-ws")
                                    .xsmall()
                                    .ghost()
                                    .label("+Term")
                                    .tooltip("New pure terminal workspace")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let ws = WorkspaceState::new_terminal_only(
                                            "Terminal Workspace",
                                            WorkspaceEnv::Local,
                                        );
                                        this.workbench.update(cx, |wb, cx| {
                                            wb.add_and_switch_workspace(ws, cx);
                                        });
                                    })),
                            )
                            .child(
                                Button::new("exp-refresh")
                                    .xsmall()
                                    .ghost()
                                    .label("↻")
                                    .tooltip("Refresh expanded directories")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.workbench.read(cx).dir_cache.lock().clear();
                                        this.refresh_expanded(cx);
                                    })),
                            ),
                    ),
            )
            .when(self.show_open_box, |this| {
                this.child(
                    h_flex()
                        .p_1()
                        .gap_1()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(div().flex_1().child(Input::new(&self.open_path_input).small()))
                        .child(
                            Button::new("exp-open-go")
                                .xsmall()
                                .primary()
                                .label("Open")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let raw = this.open_path_input.read(cx).value().trim().to_string();
                                    if !raw.is_empty() {
                                        this.open_workspace_path(raw, window, cx);
                                    }
                                })),
                        ),
                )
            })
            .when_some(self.error_banner.clone(), |this, err| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(err),
                )
            })
            .child(
                div()
                    .id("explorer-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_1()
                    .when(roots.is_empty(), |this| {
                        this.child(
                            div()
                                .p_3()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("Terminal-only workspace (no project directories). Click +Dir to open a folder."),
                        )
                    })
                    .children(rows.into_iter().enumerate().map(|(ix, (depth, entry))| {
                        let is_selected = self.selected_path.as_ref() == Some(&entry.path);
                        let is_expanded = self.expanded.contains(&entry.path);
                        let icon = if entry.is_dir {
                            if is_expanded { "▾ " } else { "▸ " }
                        } else {
                            "  "
                        };
                        let path_for_click = entry.path.clone();
                        let path_for_term = entry.path.clone();
                        let is_dir = entry.is_dir;
                        let bg = if is_selected {
                            theme.list_active
                        } else {
                            gpui_kit::transparent_black()
                        };

                        h_flex()
                            .id(("tree-row", ix))
                            .w_full()
                            .pl(px((depth * 14 + 6) as f32))
                            .pr_1()
                            .py(px(2.0))
                            .rounded_sm()
                            .bg(bg)
                            .hover(|s| s.bg(theme.list_active.opacity(0.6)))
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected_path = Some(path_for_click.clone());
                                if is_dir {
                                    this.toggle_dir(path_for_click.clone(), cx);
                                } else {
                                    this.workbench.update(cx, |wb, cx| {
                                        wb.open_file(path_for_click.clone(), None, cx);
                                    });
                                }
                            }))
                            .child(
                                h_flex()
                                    .gap_1()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(icon),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .truncate()
                                            .font_weight(if is_dir {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .child(entry.name),
                                    ),
                            )
                            .child(
                                Button::new(("send-term", ix))
                                    .xsmall()
                                    .ghost()
                                    .label(">_")
                                    .tooltip("Insert converted path into active Terminal")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.workbench.update(cx, |_, cx| {
                                            cx.emit(WorkbenchEvent::SendPathToTerminal(
                                                path_for_term.clone(),
                                            ));
                                        });
                                    })),
                            )
                    })),
            )
    }
}
