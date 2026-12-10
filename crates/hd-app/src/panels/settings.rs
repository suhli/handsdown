use crate::state::{WorkbenchEvent, WorkbenchModel};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::{DiffViewMode, QuickCommand, ThemePreference};
use uuid::Uuid;

pub struct SettingsPanel {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    kb_filter_input: Entity<InputState>,
    cmd_name_input: Entity<InputState>,
    cmd_body_input: Entity<InputState>,
}

impl EventEmitter<PanelEvent> for SettingsPanel {}

impl Focusable for SettingsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for SettingsPanel {
    fn panel_name(&self) -> &'static str {
        "handsdown.settings"
    }

    fn closable(&self, _: &App) -> bool {
        true
    }
}

impl Panel for SettingsPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Settings & Commands"
    }
}

impl SettingsPanel {
    pub fn new(
        workbench: Entity<WorkbenchModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let kb_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter keybindings..."));
        let cmd_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Command name (e.g. Build)"));
        let cmd_body_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Shell command (e.g. cargo test)"));

        Self {
            workbench,
            focus_handle,
            kb_filter_input,
            cmd_name_input,
            cmd_body_input,
        }
    }

    fn set_theme(&mut self, pref: ThemePreference, window: &mut Window, cx: &mut Context<Self>) {
        match pref {
            ThemePreference::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
            ThemePreference::Light => Theme::change(ThemeMode::Light, Some(window), cx),
            ThemePreference::System => Theme::sync_system_appearance(Some(window), cx),
        }
        self.workbench.update(cx, |wb, cx| {
            wb.config.appearance.theme = pref;
            wb.save_config(cx);
        });
        cx.notify();
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let cfg = self.workbench.read(cx).config.clone();
        let conflicts = cfg.detect_keybinding_conflicts();
        let diag = self.workbench.read(cx).diagnostics();
        let quick_cmds = self
            .workbench
            .read(cx)
            .active_workspace()
            .map(|w| w.quick_commands.clone())
            .unwrap_or_default();
        let kb_filter = self.kb_filter_input.read(cx).value().to_lowercase();

        div()
            .size_full()
            .overflow_y_scrollbar()
            .id("settings-scroll")
            .bg(theme.background)
            .text_color(theme.foreground)
            .p_4()
            .child(
                v_flex()
                    .gap_4()
                    .max_w(px(860.0))
                    // 1. Appearance
                    .child(
                        v_flex()
                            .p_3()
                            .gap_2()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Appearance"))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(div().text_xs().child("Theme:"))
                                    .child(
                                        Button::new("set-th-dark")
                                            .xsmall()
                                            .cursor_pointer()
                                            .label(if cfg.appearance.theme == ThemePreference::Dark { "[Dark]" } else { "Dark" })
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.set_theme(ThemePreference::Dark, w, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("set-th-light")
                                            .xsmall()
                                            .cursor_pointer()
                                            .label(if cfg.appearance.theme == ThemePreference::Light { "[Light]" } else { "Light" })
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.set_theme(ThemePreference::Light, w, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("set-th-sys")
                                            .xsmall()
                                            .cursor_pointer()
                                            .label(if cfg.appearance.theme == ThemePreference::System { "[System]" } else { "System" })
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.set_theme(ThemePreference::System, w, cx);
                                            })),
                                    ),
                            ),
                    )
                    // 2. Editor, Git, Terminal & Storage
                    .child(
                        v_flex()
                            .p_3()
                            .gap_2()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Editor, Terminal, Git & Storage"))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(
                                        Button::new("set-ws-sep")
                                            .xsmall()
                                            .outline()
                                            .cursor_pointer()
                                            .label(format!(
                                                "Separate Workspaces by Type (Dir/Term): {}",
                                                if cfg.workspace.separate_by_type { "ON" } else { "OFF" }
                                            ))
                                            .tooltip("Toggle whether Directory Workspaces and Terminal-only Workspaces are grouped separately in Workspace lists")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.config.workspace.separate_by_type =
                                                        !wb.config.workspace.separate_by_type;
                                                    wb.save_config(cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("set-wrap")
                                            .xsmall()
                                            .outline()
                                            .cursor_pointer()
                                            .label(format!("Word Wrap: {}", if cfg.editor.word_wrap { "ON" } else { "OFF" }))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.config.editor.word_wrap = !wb.config.editor.word_wrap;
                                                    wb.save_config(cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("set-diff")
                                            .xsmall()
                                            .outline()
                                            .cursor_pointer()
                                            .label(format!("Default Diff: {:?}", cfg.git.default_diff_mode))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.config.git.default_diff_mode = match wb.config.git.default_diff_mode {
                                                        DiffViewMode::SideBySide => DiffViewMode::Unified,
                                                        DiffViewMode::Unified => DiffViewMode::SideBySide,
                                                    };
                                                    wb.save_config(cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("set-persist-term")
                                            .xsmall()
                                            .outline()
                                            .cursor_pointer()
                                            .label(format!("Persist Terminal History: {}", if cfg.terminal.persist_history { "ON" } else { "OFF" }))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.config.terminal.persist_history = !wb.config.terminal.persist_history;
                                                    wb.save_config(cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("set-clear-saved-hist")
                                            .xsmall()
                                            .danger()
                                            .cursor_pointer()
                                            .label("Clear All Saved Terminal History")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let _ = hd_terminal::clear_all_snapshots(&hd_terminal::snapshot_dir());
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.set_status("Cleared all saved terminal snapshots", cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("set-diag")
                                            .xsmall()
                                            .outline()
                                            .cursor_pointer()
                                            .label(format!("Diagnostics Bar: {}", if cfg.performance.show_diagnostics { "ON" } else { "OFF" }))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.config.performance.show_diagnostics = !wb.config.performance.show_diagnostics;
                                                    wb.save_config(cx);
                                                });
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "Diagnostics — Startup: {}ms • Dir Cache: {} entries ({} KB, hits {}, misses {}) • Quick Open: {} files • Watcher batches: {} • Open Editors: {} • Active Terminals: {}",
                                        diag.startup_ms,
                                        diag.dir_cache.entries,
                                        diag.dir_cache.approx_bytes / 1024,
                                        diag.dir_cache.hits,
                                        diag.dir_cache.misses,
                                        diag.quick_open_entries,
                                        diag.watcher_batches,
                                        diag.open_editors,
                                        diag.active_terminals
                                    )),
                            )
                            .child({
                                let log_path = crate::perf_log::log_file_path();
                                let log_open = log_path.clone();
                                let log_copy = log_path.to_string_lossy().to_string();
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("Perf Log: {}", log_path.display())),
                                    )
                                    .child(
                                        Button::new("set-open-log")
                                            .xsmall()
                                            .outline()
                                            .cursor_pointer()
                                            .label("Open Log")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.open_file(log_open.clone(), None, cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("set-copy-log")
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .label("Copy Path")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    log_copy.clone(),
                                                ));
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.set_status("Copied perf log path", cx);
                                                });
                                            })),
                                    )
                            }),
                    )
                    // 3. Workspace Quick Commands
                    .child(
                        v_flex()
                            .p_3()
                            .gap_2()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Workspace Quick Commands (Manual Execution Only)"),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().w(px(160.0)).child(Input::new(&self.cmd_name_input).small()))
                                    .child(div().flex_1().child(Input::new(&self.cmd_body_input).small()))
                                    .child(
                                        Button::new("qcmd-add")
                                            .xsmall()
                                            .primary()
                                            .label("Add")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                let name = this.cmd_name_input.read(cx).value().trim().to_string();
                                                let command = this.cmd_body_input.read(cx).value().trim().to_string();
                                                if !name.is_empty() && !command.is_empty() {
                                                    this.workbench.update(cx, |wb, cx| {
                                                        if let Some(ws) = wb.registry.active_mut() {
                                                            ws.quick_commands.push(QuickCommand {
                                                                id: Uuid::new_v4(),
                                                                name,
                                                                command,
                                                                cwd: None,
                                                                env_override: None,
                                                                shortcut: None,
                                                                run_in_new_terminal: false,
                                                            });
                                                            let _ = wb.registry.save_to(&wb.registry_path);
                                                        }
                                                        cx.notify();
                                                    });
                                                    this.cmd_name_input.update(cx, |i, cx| i.set_value("", window, cx));
                                                    this.cmd_body_input.update(cx, |i, cx| i.set_value("", window, cx));
                                                }
                                            })),
                                    ),
                            )
                            .children(quick_cmds.into_iter().enumerate().map(|(ci, q)| {
                                let cmd_cur = q.command.clone();
                                let cmd_new = q.command.clone();
                                h_flex()
                                    .justify_between()
                                    .p_1()
                                    .rounded_sm()
                                    .bg(theme.secondary)
                                    .child(
                                        div()
                                            .text_xs()
                                            .child(format!("{} — {}", q.name, q.command)),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .child(
                                                Button::new(("qcmd-run", ci))
                                                    .xsmall()
                                                    .primary()
                                                    .label("Run")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.workbench.update(cx, |_, cx| {
                                                            cx.emit(WorkbenchEvent::RunCommandInTerminal {
                                                                command: cmd_cur.clone(),
                                                                new_tab: false,
                                                            });
                                                        });
                                                    })),
                                            )
                                            .child(
                                                Button::new(("qcmd-run-new", ci))
                                                    .xsmall()
                                                    .outline()
                                                    .label("Run New Tab")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.workbench.update(cx, |_, cx| {
                                                            cx.emit(WorkbenchEvent::RunCommandInTerminal {
                                                                command: cmd_new.clone(),
                                                                new_tab: true,
                                                            });
                                                        });
                                                    })),
                                            ),
                                    )
                            })),
                    )
                    // 4. Keybindings & Conflict Detection
                    .child(
                        v_flex()
                            .p_3()
                            .gap_2()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Keybindings"))
                                    .child(
                                        Button::new("kb-reset")
                                            .xsmall()
                                            .outline()
                                            .label("Reset Defaults")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.config.reset_keybindings();
                                                    wb.save_config(cx);
                                                });
                                            })),
                                    ),
                            )
                            .child(Input::new(&self.kb_filter_input).small())
                            .when(!conflicts.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.warning)
                                        .child(format!("{} keybinding conflict(s) detected!", conflicts.len())),
                                )
                            })
                            .children(
                                cfg.keybindings
                                    .iter()
                                    .filter(|k| {
                                        kb_filter.is_empty()
                                            || k.action.to_lowercase().contains(&kb_filter)
                                            || k.keystroke.to_lowercase().contains(&kb_filter)
                                            || k.description.to_lowercase().contains(&kb_filter)
                                    })
                                    .map(|k| {
                                        h_flex()
                                            .justify_between()
                                            .py(px(2.0))
                                            .border_b_1()
                                            .border_color(theme.border.opacity(0.4))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .child(format!("{} ({:?})", k.description, k.context)),
                                            )
                                            .child(
                                                div()
                                                    .px_1()
                                                    .rounded_sm()
                                                    .bg(theme.secondary)
                                                    .text_xs()
                                                    .child(k.keystroke.clone()),
                                            )
                                    }),
                            ),
                    ),
            )
    }
}
