use crate::state::{WorkbenchEvent, WorkbenchModel};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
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
            IconName::FileCode,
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
                .placeholder("Filter by action, description, or keystroke...")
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
        crate::ui::apply_handsdown_theme(pref, Some(window), cx);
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
        let list_hover = theme.list_hover;
        let primary = theme.primary;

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
                let caps_el = crate::ui::keycap_pills(&rule.keystroke, cx.theme());

                h_flex()
                    .id((SharedString::from(format!("kb-row-{title}")), ri))
                    .w_full()
                    .px_3()
                    .py(px(8.0))
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(border.opacity(0.5))
                    .hover(move |s| s.bg(list_hover))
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
                                        d.child(crate::ui::pill_badge(
                                            "Conflict",
                                            warning,
                                            warning.opacity(0.16),
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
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
                                    .icon(IconName::X)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.editing_kb_action = None;
                                        cx.notify();
                                    })),
                            )
                            .into_any_element()
                    } else {
                        h_flex()
                            .id((SharedString::from(format!("kb-cap-{title}")), ri))
                            .px(px(4.0))
                            .py(px(2.0))
                            .rounded_md()
                            .cursor_pointer()
                            .when(is_conflicting, |d| {
                                d.border_1().border_color(warning.opacity(0.75))
                            })
                            .hover(move |s| s.bg(list_hover))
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
                            .child(caps_el)
                            .into_any_element()
                    })
                    .into_any_element()
            })
            .collect();

        v_flex()
            .w_full()
            .rounded_lg()
            .bg(theme.background)
            .border_1()
            .border_color(if has_module_conflict {
                warning.opacity(0.65)
            } else {
                border.opacity(0.85)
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
                            .child(Icon::new(icon).xsmall().text_color(primary))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(fg)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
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
                                d.child(crate::ui::pill_badge(
                                    format!("{} conflict(s)", module_conflicts.len()),
                                    warning,
                                    warning.opacity(0.16),
                                ))
                            })
                            .child(crate::ui::pill_badge(
                                format!("{}", rules.len()),
                                muted,
                                secondary,
                            )),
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

        let matches_query = |k: &KeybindingRule| -> bool {
            if kb_filter.is_empty() {
                return true;
            }
            let cap_str = crate::ui::split_keycaps(&k.keystroke)
                .join("+")
                .to_lowercase();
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
        let card_bg = theme.sidebar;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let border = theme.border;
        let secondary = theme.secondary;
        let warning = theme.warning;
        let primary = theme.primary;
        let info = theme.info;

        let seg_theme = crate::ui::segmented_track(theme);
        let seg_diff = crate::ui::segmented_track(theme);
        let seg_kb = crate::ui::segmented_track(theme);
        let sw_ws_sep = crate::ui::toggle_switch("sw-ws-sep", cfg.workspace.separate_by_type, theme);
        let sw_wrap = crate::ui::toggle_switch("sw-wrap", cfg.editor.word_wrap, theme);
        let sw_persist = crate::ui::toggle_switch("sw-persist-term", cfg.terminal.persist_history, theme);
        let sw_diag = crate::ui::toggle_switch("sw-diag", cfg.performance.show_diagnostics, theme);
        let search_ic = crate::ui::search_icon(theme);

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

        let setting_row = |title: &'static str,
                           desc: &'static str,
                           control: AnyElement,
                           top_border: bool|
         -> AnyElement {
            h_flex()
                .w_full()
                .py(px(10.0))
                .gap_4()
                .items_center()
                .justify_between()
                .when(top_border, |d| {
                    d.border_t_1().border_color(border.opacity(0.55))
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(fg)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(muted)
                                .child(desc),
                        ),
                )
                .child(control)
                .into_any_element()
        };

        let section_header = |icon: IconName, title: &'static str, subtitle: &'static str| {
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded_md()
                        .bg(primary.opacity(0.14))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(icon).xsmall().text_color(primary)),
                )
                .child(
                    v_flex()
                        .gap(px(1.0))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(fg)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(muted)
                                .child(subtitle),
                        ),
                )
        };

        div()
            .size_full()
            .overflow_y_scrollbar()
            .id("settings-scroll")
            .bg(bg)
            .text_color(fg)
            .px_6()
            .py_5()
            .child(
                v_flex()
                    .gap_5()
                    .max_w(px(880.0))
                    // Page Title
                    .child(
                        v_flex()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(fg)
                                    .child("Settings"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Appearance, workspace behavior, quick commands, diagnostics & keyboard shortcuts"),
                            ),
                    )
                    // 1. Appearance Card
                    .child(
                        v_flex()
                            .p_4()
                            .gap_2()
                            .rounded_xl()
                            .bg(card_bg)
                            .border_1()
                            .border_color(border.opacity(0.85))
                            .child(section_header(
                                IconName::Palette,
                                "Appearance",
                                "Choose how HandsDown surfaces and accents render",
                            ))
                            .child(setting_row(
                                "Color Theme",
                                "Obsidian Slate dark mode, Clean Studio light mode, or follow OS",
                                seg_theme
                                    .child(
                                        Button::new("set-th-dark")
                                            .xsmall()
                                            .cursor_pointer()
                                            .when(cfg.appearance.theme == ThemePreference::Dark, |b| b.primary())
                                            .when(cfg.appearance.theme != ThemePreference::Dark, |b| b.ghost())
                                            .icon(IconName::Moon)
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
                                            .when(cfg.appearance.theme != ThemePreference::Light, |b| b.ghost())
                                            .icon(IconName::Sun)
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
                                            .when(cfg.appearance.theme != ThemePreference::System, |b| b.ghost())
                                            .label("System")
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.set_theme(ThemePreference::System, w, cx);
                                            })),
                                    )
                                    .into_any_element(),
                                false,
                            )),
                    )
                    // 2. Workspace, Editor, Terminal & Git Preferences Card
                    .child(
                        v_flex()
                            .p_4()
                            .gap_1()
                            .rounded_xl()
                            .bg(card_bg)
                            .border_1()
                            .border_color(border.opacity(0.85))
                            .child(
                                div()
                                    .pb_2()
                                    .child(section_header(
                                        IconName::SlidersHorizontal,
                                        "Preferences",
                                        "Workspace layout, code editor, diff viewer & terminal persistence",
                                    )),
                            )
                            .child(setting_row(
                                "Separate Workspaces by Type",
                                "Group Directory Workspaces and Terminal-only Workspaces into separate sections",
                                sw_ws_sep
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.workbench.update(cx, |wb, cx| {
                                                wb.config.workspace.separate_by_type =
                                                    !wb.config.workspace.separate_by_type;
                                                wb.save_config(cx);
                                            });
                                        }),
                                    )
                                    .into_any_element(),
                                false,
                            ))
                            .child(setting_row(
                                "Editor Word Wrap",
                                "Soft-wrap long lines inside code editor buffers",
                                sw_wrap
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.workbench.update(cx, |wb, cx| {
                                                wb.config.editor.word_wrap =
                                                    !wb.config.editor.word_wrap;
                                                wb.save_config(cx);
                                            });
                                        }),
                                    )
                                    .into_any_element(),
                                true,
                            ))
                            .child(setting_row(
                                "Default Diff Layout",
                                "Preferred layout when opening Git file diffs and revision comparisons",
                                seg_diff
                                    .child(
                                        Button::new("set-diff-sbs")
                                            .xsmall()
                                            .cursor_pointer()
                                            .when(cfg.git.default_diff_mode == DiffViewMode::SideBySide, |b| b.primary())
                                            .when(cfg.git.default_diff_mode != DiffViewMode::SideBySide, |b| b.ghost())
                                            .label("Side-by-Side")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.config.git.default_diff_mode = DiffViewMode::SideBySide;
                                                    wb.save_config(cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("set-diff-uni")
                                            .xsmall()
                                            .cursor_pointer()
                                            .when(cfg.git.default_diff_mode == DiffViewMode::Unified, |b| b.primary())
                                            .when(cfg.git.default_diff_mode != DiffViewMode::Unified, |b| b.ghost())
                                            .label("Unified")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.workbench.update(cx, |wb, cx| {
                                                    wb.config.git.default_diff_mode = DiffViewMode::Unified;
                                                    wb.save_config(cx);
                                                });
                                            })),
                                    )
                                    .into_any_element(),
                                true,
                            ))
                            .child(setting_row(
                                "Persist Terminal Scrollback Snapshots",
                                "Save reflow-preserving terminal output snapshots across restarts",
                                sw_persist
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.workbench.update(cx, |wb, cx| {
                                                wb.config.terminal.persist_history =
                                                    !wb.config.terminal.persist_history;
                                                wb.save_config(cx);
                                            });
                                        }),
                                    )
                                    .into_any_element(),
                                true,
                            ))
                            .child(setting_row(
                                "Status Bar Performance Diagnostics",
                                "Display boot time, directory cache size, and active terminal counts in the status bar",
                                sw_diag
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.workbench.update(cx, |wb, cx| {
                                                wb.config.performance.show_diagnostics =
                                                    !wb.config.performance.show_diagnostics;
                                                wb.save_config(cx);
                                            });
                                        }),
                                    )
                                    .into_any_element(),
                                true,
                            )),
                    )
                    // 3. Performance & Storage Diagnostics Card
                    .child(
                        v_flex()
                            .p_4()
                            .gap_3()
                            .rounded_xl()
                            .bg(card_bg)
                            .border_1()
                            .border_color(border.opacity(0.85))
                            .child(section_header(
                                IconName::Activity,
                                "Diagnostics & Storage",
                                "Live runtime metrics, performance trace log, and terminal snapshot storage",
                            ))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(crate::ui::pill_badge(
                                        format!("Startup {} ms", diag.startup_ms),
                                        info,
                                        info.opacity(0.14),
                                    ))
                                    .child(crate::ui::pill_badge(
                                        format!(
                                            "Dir Cache: {} ({} KB · {} hits / {} miss)",
                                            diag.dir_cache.entries,
                                            diag.dir_cache.approx_bytes / 1024,
                                            diag.dir_cache.hits,
                                            diag.dir_cache.misses
                                        ),
                                        fg,
                                        secondary,
                                    ))
                                    .child(crate::ui::pill_badge(
                                        format!("Quick Open: {} files", diag.quick_open_entries),
                                        fg,
                                        secondary,
                                    ))
                                    .child(crate::ui::pill_badge(
                                        format!("Watchers: {}", diag.watcher_batches),
                                        fg,
                                        secondary,
                                    ))
                                    .child(crate::ui::pill_badge(
                                        format!("Editors: {}", diag.open_editors),
                                        fg,
                                        secondary,
                                    ))
                                    .child(crate::ui::pill_badge(
                                        format!("Terminals: {}", diag.active_terminals),
                                        fg,
                                        secondary,
                                    )),
                            )
                            .child({
                                let log_path = crate::perf_log::log_file_path();
                                let log_open = log_path.clone();
                                let log_copy = log_path.to_string_lossy().to_string();
                                h_flex()
                                    .pt_2()
                                    .border_t_1()
                                    .border_color(border.opacity(0.55))
                                    .justify_between()
                                    .items_center()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(muted)
                                            .truncate()
                                            .child(format!("Log: {}", log_path.display())),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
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
                                                    .icon(IconName::Copy)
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
                                            .child(
                                                Button::new("set-clear-saved-hist")
                                                    .xsmall()
                                                    .danger()
                                                    .cursor_pointer()
                                                    .icon(IconName::Eraser)
                                                    .label("Clear Snapshots")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        let _ = hd_terminal::clear_all_snapshots(&hd_terminal::snapshot_dir());
                                                        this.workbench.update(cx, |wb, cx| {
                                                            wb.set_status("Cleared all saved terminal snapshots", cx);
                                                        });
                                                    })),
                                            ),
                                    )
                            }),
                    )
                    // 4. Workspace Quick Commands Card
                    .child(
                        v_flex()
                            .p_4()
                            .gap_3()
                            .rounded_xl()
                            .bg(card_bg)
                            .border_1()
                            .border_color(border.opacity(0.85))
                            .child(section_header(
                                IconName::Terminal,
                                "Workspace Quick Commands",
                                "Saved per focused workspace — executed manually on demand",
                            ))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(div().w(px(160.0)).child(Input::new(&self.cmd_name_input).small()))
                                    .child(div().flex_1().child(Input::new(&self.cmd_body_input).small()))
                                    .child(
                                        Button::new("qcmd-add")
                                            .xsmall()
                                            .primary()
                                            .cursor_pointer()
                                            .icon(IconName::Plus)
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
                                    .px_3()
                                    .py(px(6.0))
                                    .rounded_lg()
                                    .bg(bg)
                                    .border_1()
                                    .border_color(border.opacity(0.65))
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(fg)
                                                    .child(q.name),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(muted)
                                                    .truncate()
                                                    .child(q.command),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .child(
                                                Button::new(("qcmd-run", ci))
                                                    .xsmall()
                                                    .primary()
                                                    .cursor_pointer()
                                                    .icon(IconName::Play)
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
                                                    .label("New Tab")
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
                    // 5. Keybindings Card (Module-Separated: Global / Editor / Terminal / Git)
                    .child(
                        v_flex()
                            .p_4()
                            .gap_3()
                            .rounded_xl()
                            .bg(card_bg)
                            .border_1()
                            .border_color(border.opacity(0.85))
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(section_header(
                                        IconName::Keyboard,
                                        "Keybindings",
                                        "Grouped by focus context — click any keycap to customize",
                                    ))
                                    .child(
                                        Button::new("kb-reset")
                                            .xsmall()
                                            .outline()
                                            .cursor_pointer()
                                            .icon(IconName::RotateCcw)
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
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .justify_between()
                                    .flex_wrap()
                                    .child(
                                        seg_kb
                                            .child(tab_all)
                                            .child(tab_global)
                                            .child(tab_editor)
                                            .child(tab_terminal)
                                            .child(tab_git),
                                    )
                                    .child(
                                        h_flex()
                                            .w(px(280.0))
                                            .gap_2()
                                            .items_center()
                                            .child(search_ic)
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .child(Input::new(&self.kb_filter_input).small()),
                                            ),
                                    ),
                            )
                            .when(!conflicts.is_empty(), |d| {
                                d.child(
                                    h_flex()
                                        .px_3()
                                        .py(px(7.0))
                                        .rounded_lg()
                                        .bg(warning.opacity(0.14))
                                        .border_1()
                                        .border_color(warning.opacity(0.5))
                                        .text_xs()
                                        .text_color(warning)
                                        .child(format!(
                                            "{} keybinding conflict(s) detected within the same module — click a highlighted keycap to resolve.",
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
