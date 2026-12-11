use gpui_kit::{Action, App, KeyBinding, actions};

actions!(
    handsdown,
    [
        QuickOpen,
        CommandPalette,
        GlobalSearch,
        SaveFile,
        FormatDocument,
        CloseTab,
        NewTab,
        NewFile,
        ReopenClosedTab,
        NextTab,
        PrevTab,
        GoToLine,
        ToggleTerminal,
        FocusGit,
        FocusExplorer,
        OpenSettings,
        ToggleTheme,
        ToggleDiagnostics,
        SwitchWorkspace,
        NewTerminalTab,
        ClearTerminalBuffer,
        CopyFileRef,
        RefreshGit,
        CreateReviewBaseline,
        DismissOverlay,
    ]
);

pub fn bind_default_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-p", QuickOpen, None),
        KeyBinding::new("ctrl-shift-p", CommandPalette, None),
        KeyBinding::new("ctrl-shift-f", GlobalSearch, None),
        KeyBinding::new("ctrl-s", SaveFile, None),
        KeyBinding::new("shift-alt-f", FormatDocument, None),
        KeyBinding::new("ctrl-w", CloseTab, None),
        KeyBinding::new("ctrl-t", NewTab, None),
        KeyBinding::new("ctrl-n", NewFile, None),
        KeyBinding::new("ctrl-shift-t", ReopenClosedTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
        KeyBinding::new("ctrl-g", GoToLine, None),
        KeyBinding::new("ctrl-`", ToggleTerminal, None),
        KeyBinding::new("ctrl-shift-g", FocusGit, None),
        KeyBinding::new("ctrl-shift-e", FocusExplorer, None),
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("ctrl-alt-w", SwitchWorkspace, None),
        KeyBinding::new("ctrl-shift-k", ClearTerminalBuffer, None),
        KeyBinding::new("f5", RefreshGit, None),
        KeyBinding::new("escape", DismissOverlay, None),
    ]);
}

/// Applies customized keybindings from `AppConfig` to GPUI's live keymap.
/// Safely ignores malformed keystroke strings via `KeyBinding::load`.
pub fn apply_config_keybindings(rules: &[hd_core::KeybindingRule], cx: &mut App) {
    let mut bindings = Vec::new();
    for rule in rules {
        let key = rule.keystroke.trim();
        if key.is_empty() {
            continue;
        }
        let action: Option<Box<dyn Action>> = match rule.action.as_str() {
            "workbench.quick_open" => Some(Box::new(QuickOpen)),
            "workbench.command_palette" => Some(Box::new(CommandPalette)),
            "workbench.global_search" => Some(Box::new(GlobalSearch)),
            "workbench.focus_explorer" => Some(Box::new(FocusExplorer)),
            "workbench.toggle_git" => Some(Box::new(FocusGit)),
            "workbench.toggle_terminal" => Some(Box::new(ToggleTerminal)),
            "workbench.switch_workspace" => Some(Box::new(SwitchWorkspace)),
            "workbench.open_settings" => Some(Box::new(OpenSettings)),
            "editor.save" => Some(Box::new(SaveFile)),
            "editor.format" => Some(Box::new(FormatDocument)),
            "editor.close_tab" => Some(Box::new(CloseTab)),
            "editor.new_tab" => Some(Box::new(NewTab)),
            "editor.new_file" => Some(Box::new(NewFile)),
            "editor.reopen_closed_tab" => Some(Box::new(ReopenClosedTab)),
            "editor.next_tab" => Some(Box::new(NextTab)),
            "editor.prev_tab" => Some(Box::new(PrevTab)),
            "editor.goto_line" => Some(Box::new(GoToLine)),
            "terminal.clear_buffer" => Some(Box::new(ClearTerminalBuffer)),
            "git.refresh" => Some(Box::new(RefreshGit)),
            _ => None,
        };
        if let Some(act) = action {
            if let Ok(binding) = KeyBinding::load(key, act, None, false, None, cx) {
                bindings.push(binding);
            }
        }
    }
    if !bindings.is_empty() {
        cx.bind_keys(bindings);
    }
}
