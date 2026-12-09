use gpui_kit::{App, KeyBinding, actions};

actions!(
    handsdown,
    [
        QuickOpen,
        CommandPalette,
        GlobalSearch,
        SaveFile,
        FormatDocument,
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
        KeyBinding::new("ctrl-`", ToggleTerminal, None),
        KeyBinding::new("ctrl-shift-g", FocusGit, None),
        KeyBinding::new("ctrl-shift-e", FocusExplorer, None),
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("ctrl-alt-w", SwitchWorkspace, None),
        KeyBinding::new("ctrl-shift-k", ClearTerminalBuffer, None),
        KeyBinding::new("escape", DismissOverlay, None),
    ]);
}
