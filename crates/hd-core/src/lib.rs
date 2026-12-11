pub mod backend;
pub mod cache;
pub mod config;
pub mod path_conv;
pub mod workspace;

pub use backend::{
    CommandOutput, DirEntryInfo, LocalBackend, WorkspaceBackend, WslBackend, create_backend,
};
pub use cache::{BoundedLruCache, CacheStats, CancelToken};
pub use config::{
    AppConfig, AppearanceConfig, DiffViewMode, EditorConfig, FormatterRule, GitConfig, KeyContext,
    KeybindingConflict, KeybindingRule, PerformanceConfig, SearchConfig, ShellKind,
    TerminalConfig, TerminalProfile, ThemePreference, WorkspaceConfig, format_keystroke_display,
    keystroke_matches_spec,
};
pub use path_conv::{
    ParsedWslUnc, PathConversionError, convert_dropped_path_with, default_shell_kind_for_env,
    format_dropped_paths, parse_wsl_unc, quote_for_shell, windows_drive_to_wsl,
    wsl_to_windows_path,
};
pub use workspace::{
    EditorTabState, GitPanelState, QuickCommand, WorkspaceEnv, WorkspaceGroup, WorkspaceKind,
    WorkspaceRegistry, WorkspaceState, WorkspaceTreeItem, is_generic_workspace_name,
    is_legacy_terminal_name, normalize_path_for_match, strip_win_extended_prefix,
};
