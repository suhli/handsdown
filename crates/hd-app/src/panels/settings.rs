use crate::state::{WorkbenchEvent, WorkbenchModel};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::{
    DiffViewMode, KeyContext, KeybindingConflict, KeybindingRule, QuickCommand, ThemePreference,
};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeybindingModuleTab {
    All,
    Global,
    Editor,
    Terminal,
    Git,
}

impl KeybindingModuleTab {
    fn matches(self, ctx: KeyContext) -> bool {
        match self {
            Self::All => true,
            Self::Global => ctx == KeyContext::Global,
            Self::Editor => ctx == KeyContext::Editor,
            Self::Terminal => ctx == KeyContext::Terminal,
            Self::Git => ctx == KeyContext::Git,
        }
    }
}

const KEY_MODULES: [KeyContext; 4] = [
    KeyContext::Global,
    KeyContext::Editor,
    KeyContext::Terminal,
    KeyContext::Git,
];

fn module_meta(ctx: KeyContext) -> (&'static str, &'static str, IconName) {
    match ctx {
        KeyContext::Global => (
            "Global",
            "Workbench navigation, overlays & panel toggles",
            IconName::Command,
        ),
        KeyContext::Editor => (
            "Editor",
            "Tabs, file saving, search, navigation & formatting",
            IconName::File,
        ),
        KeyContext::Terminal => (
            "Terminal",
            "Clipboard, scrollback search, buffer & terminal tabs",
            IconName::Terminal,
        ),
        KeyContext::Git => (
            "Git",
            "Repository refresh & source control shortcuts",
            IconName::GitBranch,
        ),
    }
}

/// Splits a normalized keystroke like `"ctrl-shift-pageup"` or `"ctrl-,"` into display keycaps.
fn format_keycaps(keystroke: &str) -> Vec<String> {
    let trimmed = keystroke.trim();
    if trimmed.is_empty() {
        return vec!["Unbound".into()];
    }
    let mut caps = Vec::new();
    for part in trimmed.split('-') {
        if part.is_empty() {
            continue;
        }
        let label = match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "Ctrl".into(),
            "shift" => "Shift".into(),
            "alt" | "option" => "Alt".into(),
            "cmd" | "super" | "meta" => "Cmd".into(),
            "tab" => "Tab".into(),
            "enter" => "Enter".into(),
            "escape" | "esc" => "Esc".into(),
            "space" => "Space".into(),
            "backspace" => "Backspace".into(),
            "delete" => "Del".into(),
            "insert" => "Ins".into(),
            "pageup" => "PgUp".into(),
            "pagedown" => "PgDn".into(),
            "home" => "Home".into(),
            "end" => "End".into(),
            "up" => "↑".into(),
            "down" => "↓".into(),
            "left" => "←".into(),
            "right" => "→".into(),
            other if other.len() == 1 => other.to_ascii_uppercase(),
            other if other.starts_with('f') && other[1..].chars().all(|c| c.is_ascii_digit()) => {
                other.to_ascii_uppercase()
            }
            other => other.to_string(),
        };
        caps.push(label);
    }
    if caps.is_empty() {
        vec![trimmed.to_string()]
    } else {
        caps
    }
}

pub struct SettingsPanel {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    kb_filter_input: Entity<InputState>,
    kb_edit_input: Entity<InputState>,
    kb_module_tab: KeybindingModuleTab,
    editing_kb_action: Option<String>,
    cmd_name_input: Entity<InputState>,
    cmd_body_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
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
        let kb_filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search action, description, or keystroke (e.g. ctrl-shift-k)...")
        });
        let kb_edit_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("e.g. ctrl-shift-k")
        });
        let cmd_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Command name (e.g. Build)"));
        let cmd_body_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Shell command (e.g. cargo test)"));

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(&kb_filter_input, window, |_, _, ev, _, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        }));
        subs.push(cx.subscribe_in(&kb_edit_input, window, |this, _, ev, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.commit_keybinding_edit(cx);
            }
        }));

        Self {
            workbench,
            focus_handle,
            kb_filter_input,
            kb_edit_input,
            kb_module_tab: KeybindingModuleTab::All,
            editing_kb_action: None,
            cmd_name_input,
            cmd_body_input,
            _subscriptions: subs,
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

    fn start_keybinding_edit(
        &mut self,
        action: String,
        current_keystroke: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing_kb_action = Some(action);
        self.kb_edit_input.update(cx, |inp, cx| {
            inp.set_value(current_keystroke, window, cx);
            inp.focus(window, cx);
        });
        cx.notify();
    }

    fn commit_keybinding_edit(&mut self, cx: &mut Context<Self>) {
        let Some(action) = self.editing_kb_action.take() else {
            return;
        };
        let new_ks = self
            .kb_edit_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        if new_ks.is_empty() {
            cx.notify();
            return;
        }
        let mut updated_rules = Vec::new();
        self.workbench.update(cx, |wb, cx| {
            if let Some(rule) = wb.config.keybindings.iter_mut().find(|r| r.action == action) {
                rule.keystroke = new_ks.clone();
            }
            updated_rules = wb.config.keybindings.clone();
            wb.save_config(cx);
            wb.set_status(format!("Updated keybinding for {action} → {new_ks}"), cx);
        });
        crate::actions::apply_config_keybindings(&updated_rules, cx);
        cx.notify();
    }

    fn render_keybinding_module_section(
        &self,
        ctx: KeyContext,
        rules: &[&KeybindingRule],
        conflicts: &[KeybindingConflict],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (title, subtitle, icon) = module_meta(ctx);
        let border = theme.border;
        let tab_bar = theme.tab_bar;
        let secondary = theme.secondary;
        let muted = theme.muted_foreground;
        let fg = theme.foreground;
        let warning = theme.warning;
        let list_active = theme.list_active;

        let module_conflicts: Vec<&KeybindingConflict> =
            conflicts.iter().filter(|c| c.context == ctx).collect();
        let has_module_conflict = !module_conflicts.is_empty();

        let rows: Vec<AnyElement> = rules
            .iter()
            .enumerate()
            .map(|(ri, rule)| {
                let is_editing = self.editing_kb_action.as_deref() == Some(rule.action.as_str());
                let norm_ks = rule.keystroke.trim().to_ascii_lowercase();
                let is_conflicting = module_conflicts
                    .iter()
                    .any(|c| c.keystroke == norm_ks);
                let action_id = rule.action.clone();
                let action_for_edit = rule.action.clone();
                let ks_for_edit = rule.keystroke.clone();
                let desc = rule.description.clone();
                let keycaps = format_keycaps(&rule.keystroke);

                h_flex()
                    .id((SharedString::from(format!("kb-row-{title}")), ri))
                    .w_full()
                    .px_3()
                    .py(px(7.0))
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(border.opacity(0.45))
                    .hover(move |s| s.bg(list_active.opacity(0.45)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(fg)
                                            .truncate()
                                            .child(desc),
                                    )
                                    .when(is_conflicting, |d| {
                                        d.child(
                                            div()
                                                .px(px(5.0))
                                                .py(px(1.0))
                                                .rounded_sm()
                                                .bg(warning.opacity(0.18))
                                                .border_1()
                                                .border_color(warning.opacity(0.6))
                                                .text_xs()
                                                .text_color(warning)
                                                .child("Conflict"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .truncate()
                                    .child(action_id),
                            ),
                    )
                    .child(if is_editing {
                        h_flex()
                            .gap_1()
                            .items_center()
                            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                                if ev.keystroke.key == "escape" {
                                    this.editing_kb_action = None;
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .w(px(150.0))
                                    .child(Input::new(&self.kb_edit_input).small()),
                            )
                            .child(
                                Button::new((SharedString::from(format!("kb-save-{title}")), ri))
                                    .xsmall()
                                    .primary()
                                    .cursor_pointer()
                                    .label("Save")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.commit_keybinding_edit(cx);
                                    })),
                            )
                            .child(
                                Button::new((SharedString::from(format!("kb-cancel-{title}")), ri))
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.editing_kb_action = None;
                                        cx.notify();
                                    })),
                            )
                            .into_any_element()
                    } else {
                        let cap_count = keycaps.len();
                        h_flex()
                            .id((SharedString::from(format!("kb-cap-{title}")), ri))
                            .gap(px(3.0))
                            .items_center()
                            .px(px(4.0))
                            .py(px(2.0))
                            .rounded_sm()
                            .cursor_pointer()
                            .when(is_conflicting, |d| {
                                d.border_1().border_color(warning.opacity(0.75))
                            })
                            .hover(move |s| s.bg(list_active))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.start_keybinding_edit(
                                        action_for_edit.clone(),
                                        ks_for_edit.clone(),
                                        window,
                                        cx,
                                    );
                                }),
                            )
                            .children(keycaps.into_iter().enumerate().flat_map(|(ci, cap)| {
                                let mut els: Vec<AnyElement> = vec![
                                    div()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded_sm()
                                        .bg(secondary)
                                        .border_1()
                                        .border_color(border)
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .child(cap)
                                        .into_any_element(),
                                ];
                                if ci + 1 < cap_count {
                                    els.push(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child("+")
                                            .into_any_element(),
                                    );
                                }
                                els
                            }))
                            .into_any_element()
                    })
                    .into_any_element()
            })
            .collect();

        v_flex()
            .w_full()
            .rounded_md()
            .border_1()
            .border_color(if has_module_conflict {
                warning.opacity(0.65)
            } else {
                border
            })
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .bg(tab_bar)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .min_w_0()
                            .child(Icon::new(icon).small().text_color(fg))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(fg)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .truncate()
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .when(has_module_conflict, |d| {
                                d.child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded_sm()
                                        .bg(warning.opacity(0.18))
                                        .text_xs()
                                        .text_color(warning)
                                        .child(format!("{} conflict(s)", module_conflicts.len())),
                                )
                            })
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(secondary)
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format!("{}", rules.len())),
                            ),
                    ),
            )
            .children(rows)
            .into_any_element()
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cfg = self.workbench.read(cx).config.clone();
        let conflicts = cfg.detect_keybinding_conflicts();
        let diag = self.workbench.read(cx).diagnostics();
        let quick_cmds = self
            .workbench
            .read(cx)
            .active_workspace()
            .map(|w| w.quick_commands.clone())
            .unwrap_or_default();
        let kb_filter = self.kb_filter_input.read(cx).value().trim().to_lowercase();

        // Filter keybindings by text query first so tab counts reflect active search
        let matches_query = |k: &KeybindingRule| -> bool {
            if kb_filter.is_empty() {
                return true;
            }
            let cap_str = format_keycaps(&k.keystroke).join("+").to_lowercase();
            k.action.to_lowercase().contains(&kb_filter)
                || k.keystroke.to_lowercase().contains(&kb_filter)
                || cap_str.contains(&kb_filter)
                || k.description.to_lowercase().contains(&kb_filter)
        };

        let matching_all: Vec<&KeybindingRule> = cfg
            .keybindings
            .iter()
            .filter(|k| matches_query(k))
            .collect();
        let count_for = |tab: KeybindingModuleTab| -> usize {
            matching_all
                .iter()
                .filter(|k| tab.matches(k.context))
                .count()
        };

        let all_cnt = count_for(KeybindingModuleTab::All);
        let global_cnt = count_for(KeybindingModuleTab::Global);
        let editor_cnt = count_for(KeybindingModuleTab::Editor);
        let terminal_cnt = count_for(KeybindingModuleTab::Terminal);
        let git_cnt = count_for(KeybindingModuleTab::Git);

        // Build per-module sections before borrowing theme for the outer layout
        let mut kb_sections: Vec<AnyElement> = Vec::new();
        for module in KEY_MODULES {
            if !self.kb_module_tab.matches(module) {
                continue;
            }
            let module_rules: Vec<&KeybindingRule> = matching_all
                .iter()
                .copied()
                .filter(|k| k.context == module)
                .collect();
            if module_rules.is_empty() {
                continue;
            }
            kb_sections.push(self.render_keybinding_module_section(
                module,
                &module_rules,
                &conflicts,
                cx,
            ));
        }

        let theme = cx.theme();
        let bg = theme.background;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let secondary = theme.secondary;
        let warning = theme.warning;

        let make_module_tab = |id: &'static str,
                               label: String,
                               tab: KeybindingModuleTab,
                               active: KeybindingModuleTab,
                               cx: &mut Context<Self>| {
            let is_active = tab == active;
            Button::new(id)
                .xsmall()
                .cursor_pointer()
                .when(is_active, |b| b.primary())
                .when(!is_active, |b| b.ghost())
                .label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.kb_module_tab = tab;
                    cx.notify();
                }))
        };

        let active_tab = self.kb_module_tab;
        let tab_all = make_module_tab("kb-tab-all", format!("All ({all_cnt})"), KeybindingModuleTab::All, active_tab, cx);
        let tab_global = make_module_tab("kb-tab-global", format!("Global ({global_cnt})"), KeybindingModuleTab::Global, active_tab, cx);
        let tab_editor = make_module_tab("kb-tab-editor", format!("Editor ({editor_cnt})"), KeybindingModuleTab::Editor, active_tab, cx);
        let tab_terminal = make_module_tab("kb-tab-terminal", format!("Terminal ({terminal_cnt})"), KeybindingModuleTab::Terminal, active_tab, cx);
        let tab_git = make_module_tab("kb-tab-git", format!("Git ({git_cnt})"), KeybindingModuleTab::Git, active_tab, cx);

        div()
            .size_full()
            .overflow_y_scrollbar()
            .id("settings-scroll")
            .bg(bg)
            .text_color(fg)
            .p_4()
            .child(
                v_flex()
                    .gap_4()
                    .max_w(px(900.0))
                    // 1. Appearance
                    .child(
                        v_flex()
                            .p_3()
                            .gap_2()
                            .rounded_md()
                            .border_1()
                            .border_color(border)
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Appearance"))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(div().text_xs().text_color(muted).child("Theme:"))
                                    .child(
                                        Button::new("set-th-dark")
                                            .xsmall()
                                            .cursor_pointer()
                                            .when(cfg.appearance.theme == ThemePreference::Dark, |b| b.primary())
                                            .when(cfg.appearance.theme != ThemePreference::Dark, |b| b.outline())
                                            .label("Dark")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.set_theme(ThemePreference::Dark, w, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("set-th-light")
                                            .xsmall()
                                            .cursor_pointer()
                                            .when(cfg.appearance.theme == ThemePreference::Light, |b| b.primary())
                                            .when(cfg.appearance.theme != ThemePreference::Light, |b| b.outline())
                                            .label("Light")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.set_theme(ThemePreference::Light, w, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("set-th-sys")
                                            .xsmall()
                                            .cursor_pointer()
                                            .when(cfg.appearance.theme == ThemePreference::System, |b| b.primary())
                                            .when(cfg.appearance.theme != ThemePreference::System, |b| b.outline())
                                            .label("System")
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
                            .border_color(border)
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Editor, Terminal, Git & Storage"),
                            )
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
                                            .label(format!(
                                                "Word Wrap: {}",
                                                if cfg.editor.word_wrap { "ON" } else { "OFF" }
                                            ))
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
                                            .label(format!(
                                                "Persist Terminal History: {}",
                                                if cfg.terminal.persist_history { "ON" } else { "OFF" }
                                            ))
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
                                            .label(format!(
                                                "Diagnostics Bar: {}",
                                                if cfg.performance.show_diagnostics { "ON" } else { "OFF" }
                                            ))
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
                                    .text_color(muted)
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
                                            .text_color(muted)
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
                            .border_color(border)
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
                                            .cursor_pointer()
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
                                    .items_center()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(secondary)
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
                                                    .cursor_pointer()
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
                                                    .cursor_pointer()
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
                    // 4. Keybindings (Separated by Module: Global / Editor / Terminal / Git)
                    .child(
                        v_flex()
                            .p_3()
                            .gap_3()
                            .rounded_md()
                            .border_1()
                            .border_color(border)
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        v_flex()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child("Keybindings"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child("Grouped by focus context — click any keycap to customize"),
                                            ),
                                    )
                                    .child(
                                        Button::new("kb-reset")
                                            .xsmall()
                                            .outline()
                                            .cursor_pointer()
                                            .label("Reset Defaults")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.editing_kb_action = None;
                                                let mut rules = Vec::new();
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.config.reset_keybindings();
                                                    rules = wb.config.keybindings.clone();
                                                    wb.save_config(cx);
                                                    wb.set_status("Restored default keybindings", cx);
                                                });
                                                crate::actions::apply_config_keybindings(&rules, cx);
                                                cx.notify();
                                            })),
                                    ),
                            )
                            // Module filter bar + search box
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .justify_between()
                                    .flex_wrap()
                                    .child(
                                        h_flex()
                                            .p(px(2.0))
                                            .gap(px(2.0))
                                            .rounded_md()
                                            .bg(secondary)
                                            .border_1()
                                            .border_color(border)
                                            .child(tab_all)
                                            .child(tab_global)
                                            .child(tab_editor)
                                            .child(tab_terminal)
                                            .child(tab_git),
                                    )
                                    .child(
                                        div()
                                            .w(px(280.0))
                                            .child(Input::new(&self.kb_filter_input).small()),
                                    ),
                            )
                            .when(!conflicts.is_empty(), |d| {
                                d.child(
                                    h_flex()
                                        .px_3()
                                        .py(px(6.0))
                                        .rounded_sm()
                                        .bg(warning.opacity(0.14))
                                        .border_1()
                                        .border_color(warning.opacity(0.5))
                                        .text_xs()
                                        .text_color(warning)
                                        .child(format!(
                                            "{} keybinding conflict(s) detected within the same module — click a highlighted binding to resolve.",
                                            conflicts.len()
                                        )),
                                )
                            })
                            .child(if kb_sections.is_empty() {
                                div()
                                    .py_4()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("No keybindings match the current filter.")
                                    .into_any_element()
                            } else {
                                v_flex().gap_3().children(kb_sections).into_any_element()
                            }),
                    ),
            )
    }
}
