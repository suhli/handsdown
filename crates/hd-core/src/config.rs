use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DiffViewMode {
    #[default]
    SideBySide,
    Unified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum KeyContext {
    #[default]
    Global,
    Editor,
    Terminal,
    Git,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeybindingRule {
    pub action: String,
    pub keystroke: String,
    pub context: KeyContext,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeybindingConflict {
    pub keystroke: String,
    pub context: KeyContext,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShellKind {
    PowerShell,
    Pwsh,
    Cmd,
    Wsl { distro: String },
    Bash,
    Zsh,
    Fish,
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalProfile {
    pub id: String,
    pub name: String,
    pub kind: ShellKind,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub initial_cwd: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatterRule {
    pub language: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_true")]
    pub stdin: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub theme: ThemePreference,
    pub ui_font_family: String,
    pub ui_font_size: f32,
    pub mono_font_family: String,
    pub mono_font_size: f32,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            theme: ThemePreference::Dark,
            ui_font_family: if cfg!(target_os = "windows") {
                "Segoe UI".to_string()
            } else if cfg!(target_os = "macos") {
                ".AppleSystemUIFont".to_string()
            } else {
                "Inter".to_string()
            },
            ui_font_size: 13.0,
            mono_font_family: if cfg!(target_os = "windows") {
                "Cascadia Mono".to_string()
            } else if cfg!(target_os = "macos") {
                "Menlo".to_string()
            } else {
                "JetBrains Mono".to_string()
            },
            mono_font_size: 13.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorConfig {
    pub tab_size: usize,
    pub insert_spaces: bool,
    pub word_wrap: bool,
    pub show_line_numbers: bool,
    pub show_indent_guides: bool,
    pub large_file_threshold_mb: u64,
    pub auto_reload_clean_files: bool,
    pub format_on_save: bool,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            tab_size: 4,
            insert_spaces: true,
            word_wrap: false,
            show_line_numbers: true,
            show_indent_guides: true,
            large_file_threshold_mb: 10,
            auto_reload_clean_files: true,
            format_on_save: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    pub default_profile_id: Option<String>,
    pub font_family: String,
    pub font_size: f32,
    pub scrollback_lines: usize,
    pub snapshot_max_lines: usize,
    pub snapshot_max_disk_mb: u64,
    pub persist_history: bool,
    pub shell_integration: bool,
    pub custom_profiles: Vec<TerminalProfile>,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            default_profile_id: None,
            font_family: AppearanceConfig::default().mono_font_family,
            font_size: 13.0,
            scrollback_lines: 10_000,
            snapshot_max_lines: 2_000,
            snapshot_max_disk_mb: 50,
            persist_history: true,
            shell_integration: true,
            custom_profiles: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GitConfig {
    pub git_binary: String,
    pub default_diff_mode: DiffViewMode,
    pub log_page_size: usize,
    pub auto_refresh_on_focus: bool,
    pub confirm_destructive: bool,
}

impl Default for GitConfig {
    fn default() -> Self {
        Self {
            git_binary: "git".to_string(),
            default_diff_mode: DiffViewMode::SideBySide,
            log_page_size: 200,
            auto_refresh_on_focus: true,
            confirm_destructive: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    pub respect_gitignore: bool,
    pub search_hidden: bool,
    pub max_results: usize,
    pub exclude_globs: Vec<String>,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            respect_gitignore: true,
            search_hidden: false,
            max_results: 5_000,
            exclude_globs: vec![
                ".git/**".to_string(),
                "node_modules/**".to_string(),
                "target/**".to_string(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PerformanceConfig {
    pub watcher_debounce_ms: u64,
    pub max_cached_dirs: usize,
    pub max_quick_open_files: usize,
    pub show_diagnostics: bool,
}

impl Default for PerformanceConfig {
    fn default() -> Self {
        Self {
            watcher_debounce_ms: 150,
            max_cached_dirs: 256,
            max_quick_open_files: 50_000,
            show_diagnostics: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WorkspaceConfig {
    /// When true, separates workspaces into Directory vs Terminal-only categories in Workspace lists.
    /// When false (default), all workspaces are shown unified as Workspaces.
    pub separate_by_type: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub appearance: AppearanceConfig,
    pub editor: EditorConfig,
    pub terminal: TerminalConfig,
    pub git: GitConfig,
    pub search: SearchConfig,
    pub workspace: WorkspaceConfig,
    pub performance: PerformanceConfig,
    pub formatters: Vec<FormatterRule>,
    pub keybindings: Vec<KeybindingRule>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            appearance: AppearanceConfig::default(),
            editor: EditorConfig::default(),
            terminal: TerminalConfig::default(),
            git: GitConfig::default(),
            search: SearchConfig::default(),
            workspace: WorkspaceConfig::default(),
            performance: PerformanceConfig::default(),
            formatters: default_formatters(),
            keybindings: default_keybindings(),
        }
    }
}

pub fn default_formatters() -> Vec<FormatterRule> {
    vec![
        FormatterRule {
            language: "rust".into(),
            program: "rustfmt".into(),
            args: vec!["--edition".into(), "2024".into()],
            stdin: true,
            enabled: true,
        },
        FormatterRule {
            language: "typescript".into(),
            program: "prettier".into(),
            args: vec!["--stdin-filepath".into(), "{file}".into()],
            stdin: true,
            enabled: true,
        },
        FormatterRule {
            language: "javascript".into(),
            program: "prettier".into(),
            args: vec!["--stdin-filepath".into(), "{file}".into()],
            stdin: true,
            enabled: true,
        },
        FormatterRule {
            language: "python".into(),
            program: "ruff".into(),
            args: vec!["format".into(), "--stdin-filename".into(), "{file}".into(), "-".into()],
            stdin: true,
            enabled: true,
        },
        FormatterRule {
            language: "go".into(),
            program: "gofmt".into(),
            args: vec![],
            stdin: true,
            enabled: true,
        },
        FormatterRule {
            language: "cpp".into(),
            program: "clang-format".into(),
            args: vec!["--assume-filename={file}".into()],
            stdin: true,
            enabled: true,
        },
        FormatterRule {
            language: "bash".into(),
            program: "shfmt".into(),
            args: vec![],
            stdin: true,
            enabled: true,
        },
    ]
}

pub fn default_keybindings() -> Vec<KeybindingRule> {
    vec![
        // Global
        KeybindingRule {
            action: "workbench.command_palette".into(),
            keystroke: "ctrl-shift-p".into(),
            context: KeyContext::Global,
            description: "Open Command Palette".into(),
        },
        KeybindingRule {
            action: "workbench.quick_open".into(),
            keystroke: "ctrl-p".into(),
            context: KeyContext::Global,
            description: "Quick Open File".into(),
        },
        KeybindingRule {
            action: "workbench.recent_tabs".into(),
            keystroke: "ctrl-e".into(),
            context: KeyContext::Global,
            description: "Recent Tabs (Files, Diff & Git Views)".into(),
        },
        KeybindingRule {
            action: "workbench.add_workspace".into(),
            keystroke: "ctrl-o".into(),
            context: KeyContext::Global,
            description: "Add Directory Workspace (Folder Picker)".into(),
        },
        KeybindingRule {
            action: "workbench.open_in_terminal".into(),
            keystroke: "ctrl-alt-t".into(),
            context: KeyContext::Global,
            description: "Open in Terminal (Selected Workspace / Dir / File's Folder)".into(),
        },
        KeybindingRule {
            action: "workbench.global_search".into(),
            keystroke: "ctrl-shift-f".into(),
            context: KeyContext::Global,
            description: "Global Search".into(),
        },
        KeybindingRule {
            action: "workbench.focus_explorer".into(),
            keystroke: "ctrl-shift-e".into(),
            context: KeyContext::Global,
            description: "Focus Workspace Explorer".into(),
        },
        KeybindingRule {
            action: "workbench.toggle_git".into(),
            keystroke: "ctrl-shift-g".into(),
            context: KeyContext::Global,
            description: "Focus Source Control".into(),
        },
        KeybindingRule {
            action: "workbench.toggle_terminal".into(),
            keystroke: "ctrl-`".into(),
            context: KeyContext::Global,
            description: "Toggle Terminal Panel".into(),
        },
        KeybindingRule {
            action: "workbench.switch_workspace".into(),
            keystroke: "ctrl-alt-w".into(),
            context: KeyContext::Global,
            description: "Switch Workspace".into(),
        },
        KeybindingRule {
            action: "workbench.open_settings".into(),
            keystroke: "ctrl-,".into(),
            context: KeyContext::Global,
            description: "Toggle Settings".into(),
        },
        // Editor
        KeybindingRule {
            action: "editor.save".into(),
            keystroke: "ctrl-s".into(),
            context: KeyContext::Editor,
            description: "Save Active File".into(),
        },
        KeybindingRule {
            action: "editor.close_tab".into(),
            keystroke: "ctrl-w".into(),
            context: KeyContext::Editor,
            description: "Close Active Tab".into(),
        },
        KeybindingRule {
            action: "editor.close_other_tabs".into(),
            keystroke: "ctrl-shift-w".into(),
            context: KeyContext::Editor,
            description: "Close Other Tabs".into(),
        },
        KeybindingRule {
            action: "editor.close_tabs_left".into(),
            keystroke: "ctrl-alt-left".into(),
            context: KeyContext::Editor,
            description: "Close Tabs to the Left".into(),
        },
        KeybindingRule {
            action: "editor.close_tabs_right".into(),
            keystroke: "ctrl-alt-right".into(),
            context: KeyContext::Editor,
            description: "Close Tabs to the Right".into(),
        },
        KeybindingRule {
            action: "editor.close_all_tabs".into(),
            keystroke: "ctrl-alt-k".into(),
            context: KeyContext::Editor,
            description: "Close All Tabs".into(),
        },
        KeybindingRule {
            action: "editor.new_tab".into(),
            keystroke: "ctrl-t".into(),
            context: KeyContext::Editor,
            description: "New Editor Tab".into(),
        },
        KeybindingRule {
            action: "editor.new_file".into(),
            keystroke: "ctrl-n".into(),
            context: KeyContext::Editor,
            description: "New Untitled File".into(),
        },
        KeybindingRule {
            action: "editor.reopen_closed_tab".into(),
            keystroke: "ctrl-shift-t".into(),
            context: KeyContext::Editor,
            description: "Reopen Last Closed Tab".into(),
        },
        KeybindingRule {
            action: "editor.next_tab".into(),
            keystroke: "ctrl-tab".into(),
            context: KeyContext::Editor,
            description: "Switch to Next Editor Tab".into(),
        },
        KeybindingRule {
            action: "editor.prev_tab".into(),
            keystroke: "ctrl-shift-tab".into(),
            context: KeyContext::Editor,
            description: "Switch to Previous Editor Tab".into(),
        },
        KeybindingRule {
            action: "editor.find".into(),
            keystroke: "ctrl-f".into(),
            context: KeyContext::Editor,
            description: "Find in File".into(),
        },
        KeybindingRule {
            action: "editor.goto_line".into(),
            keystroke: "ctrl-g".into(),
            context: KeyContext::Editor,
            description: "Go to Line".into(),
        },
        KeybindingRule {
            action: "editor.format".into(),
            keystroke: "shift-alt-f".into(),
            context: KeyContext::Editor,
            description: "Format Document".into(),
        },
        // Terminal
        KeybindingRule {
            action: "terminal.copy_or_interrupt".into(),
            keystroke: "ctrl-c".into(),
            context: KeyContext::Terminal,
            description: "Copy selection, or send SIGINT when no selection".into(),
        },
        KeybindingRule {
            action: "terminal.paste".into(),
            keystroke: "ctrl-v".into(),
            context: KeyContext::Terminal,
            description: "Paste into Terminal".into(),
        },
        KeybindingRule {
            action: "terminal.force_copy".into(),
            keystroke: "ctrl-shift-c".into(),
            context: KeyContext::Terminal,
            description: "Force Copy from Terminal".into(),
        },
        KeybindingRule {
            action: "terminal.select_all".into(),
            keystroke: "ctrl-shift-a".into(),
            context: KeyContext::Terminal,
            description: "Select All Terminal Content".into(),
        },
        KeybindingRule {
            action: "terminal.find".into(),
            keystroke: "ctrl-shift-f".into(),
            context: KeyContext::Terminal,
            description: "Find in Terminal Scrollback".into(),
        },
        KeybindingRule {
            action: "terminal.clear_buffer".into(),
            keystroke: if cfg!(target_os = "macos") {
                "cmd-k".into()
            } else {
                "ctrl-shift-k".into()
            },
            context: KeyContext::Terminal,
            description: "Clear Screen, Scrollback & Saved Snapshot".into(),
        },
        KeybindingRule {
            action: "terminal.new_tab".into(),
            keystroke: "ctrl-t".into(),
            context: KeyContext::Terminal,
            description: "New Terminal Tab (when focused)".into(),
        },
        KeybindingRule {
            action: "terminal.close_tab".into(),
            keystroke: "ctrl-w".into(),
            context: KeyContext::Terminal,
            description: "Close Active Terminal Tab (when focused)".into(),
        },
        KeybindingRule {
            action: "terminal.scroll_page_up".into(),
            keystroke: "shift-pageup".into(),
            context: KeyContext::Terminal,
            description: "Scroll Scrollback Page Up".into(),
        },
        KeybindingRule {
            action: "terminal.scroll_page_down".into(),
            keystroke: "shift-pagedown".into(),
            context: KeyContext::Terminal,
            description: "Scroll Scrollback Page Down".into(),
        },
        KeybindingRule {
            action: "terminal.scroll_top".into(),
            keystroke: "shift-home".into(),
            context: KeyContext::Terminal,
            description: "Scroll to Top of History".into(),
        },
        KeybindingRule {
            action: "terminal.scroll_bottom".into(),
            keystroke: "shift-end".into(),
            context: KeyContext::Terminal,
            description: "Scroll to Bottom (Live Prompt)".into(),
        },
        // Git
        KeybindingRule {
            action: "git.refresh".into(),
            keystroke: "f5".into(),
            context: KeyContext::Git,
            description: "Refresh Git Status".into(),
        },
    ]
}

impl AppConfig {
    pub fn config_dir() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("handsdown")
    }

    pub fn data_dir() -> PathBuf {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("handsdown")
    }

    pub fn default_config_path() -> PathBuf {
        Self::config_dir().join("config.toml")
    }

    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config at {}", path.display()))?;
        let mut parsed: Self = toml::from_str(&raw)
            .with_context(|| format!("failed to parse TOML config at {}", path.display()))?;
        parsed.merge_missing_default_keybindings();
        Ok(parsed)
    }

    fn merge_missing_default_keybindings(&mut self) {
        for def in default_keybindings() {
            if !self.keybindings.iter().any(|k| k.action == def.action) {
                self.keybindings.push(def);
            }
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let content = toml::to_string_pretty(self)?;
        let tmp_path = path.with_extension("toml.tmp");
        fs::write(&tmp_path, content)?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    }

    pub fn detect_keybinding_conflicts(&self) -> Vec<KeybindingConflict> {
        let mut map: HashMap<(KeyContext, String), Vec<String>> = HashMap::new();
        for rule in &self.keybindings {
            let norm = rule.keystroke.trim().to_ascii_lowercase();
            if norm.is_empty() {
                continue;
            }
            map.entry((rule.context, norm))
                .or_default()
                .push(rule.action.clone());
        }
        let mut conflicts: Vec<KeybindingConflict> = map
            .into_iter()
            .filter(|(_, actions)| actions.len() > 1)
            .map(|((context, keystroke), actions)| KeybindingConflict {
                keystroke,
                context,
                actions,
            })
            .collect();
        conflicts.sort_by(|a, b| a.keystroke.cmp(&b.keystroke));
        conflicts
    }

    pub fn reset_keybindings(&mut self) {
        self.keybindings = default_keybindings();
    }

    pub fn keybinding_for(&self, action: &str) -> Option<&str> {
        self.keybindings
            .iter()
            .find(|r| r.action == action)
            .map(|r| r.keystroke.as_str())
    }

    pub fn formatter_for_language(&self, language: &str) -> Option<&FormatterRule> {
        self.formatters
            .iter()
            .find(|f| f.enabled && f.language.eq_ignore_ascii_case(language))
    }
}

/// Checks whether a pressed keystroke matches a configured keybinding string such as
/// `"ctrl-shift-k"`, `"cmd-k"`, `"ctrl-l"`, `"shift-pageup"`, or `"ctrl--"`.
pub fn keystroke_matches_spec(
    spec: &str,
    ctrl: bool,
    shift: bool,
    alt: bool,
    platform: bool,
    key: &str,
) -> bool {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut want_ctrl = false;
    let mut want_shift = false;
    let mut want_alt = false;
    let mut want_platform = false;
    let mut want_key: Option<&str> = None;

    let (prefix, trailing_dash) = if trimmed == "-" {
        ("", true)
    } else if let Some(p) = trimmed.strip_suffix("--") {
        (p, true)
    } else {
        (trimmed, false)
    };

    for part in prefix.split('-') {
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => want_ctrl = true,
            "shift" => want_shift = true,
            "alt" | "option" => want_alt = true,
            "cmd" | "super" | "meta" | "win" => want_platform = true,
            _ => want_key = Some(part),
        }
    }
    if trailing_dash {
        want_key = Some("-");
    }

    let Some(expected_key) = want_key else {
        return false;
    };
    let norm_expected = match expected_key.to_ascii_lowercase().as_str() {
        "esc" => "escape",
        "del" => "delete",
        "ins" => "insert",
        "pgup" => "pageup",
        "pgdn" => "pagedown",
        _ => expected_key,
    };
    ctrl == want_ctrl
        && shift == want_shift
        && alt == want_alt
        && platform == want_platform
        && key.eq_ignore_ascii_case(norm_expected)
}

/// Formats a normalized keybinding spec (e.g. `"ctrl-shift-k"`) for tooltips and menus (`"Ctrl+Shift+K"`).
pub fn format_keystroke_display(spec: &str) -> String {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (prefix, trailing_dash) = if trimmed == "-" {
        ("", true)
    } else if let Some(p) = trimmed.strip_suffix("--") {
        (p, true)
    } else {
        (trimmed, false)
    };
    let mut parts: Vec<String> = Vec::new();
    for part in prefix.split('-') {
        if part.is_empty() {
            continue;
        }
        let label = match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "Ctrl".into(),
            "shift" => "Shift".into(),
            "alt" | "option" => "Alt".into(),
            "cmd" | "super" | "meta" => "Cmd".into(),
            "pageup" => "PgUp".into(),
            "pagedown" => "PgDn".into(),
            "escape" | "esc" => "Esc".into(),
            "delete" | "del" => "Del".into(),
            "insert" | "ins" => "Ins".into(),
            "tab" => "Tab".into(),
            "home" => "Home".into(),
            "end" => "End".into(),
            other if other.len() == 1 => other.to_ascii_uppercase(),
            other if other.starts_with('f') && other[1..].chars().all(|c| c.is_ascii_digit()) => {
                other.to_ascii_uppercase()
            }
            other => other.to_string(),
        };
        parts.push(label);
    }
    if trailing_dash {
        parts.push("-".into());
    }
    parts.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut cfg = AppConfig::default();
        cfg.appearance.theme = ThemePreference::Light;
        cfg.editor.tab_size = 2;
        cfg.save_to(&path).unwrap();

        let loaded = AppConfig::load_or_default(&path).unwrap();
        assert_eq!(loaded.appearance.theme, ThemePreference::Light);
        assert_eq!(loaded.editor.tab_size, 2);
        assert!(loaded.detect_keybinding_conflicts().is_empty());
    }

    #[test]
    fn detects_keybinding_conflicts() {
        let mut cfg = AppConfig::default();
        cfg.keybindings.push(KeybindingRule {
            action: "custom.dup".into(),
            keystroke: "CTRL-P".into(),
            context: KeyContext::Global,
            description: "Duplicate".into(),
        });
        let conflicts = cfg.detect_keybinding_conflicts();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].keystroke, "ctrl-p");
        assert_eq!(conflicts[0].actions.len(), 2);
    }

    #[test]
    fn matches_and_formats_keystroke_specs() {
        assert!(keystroke_matches_spec(
            "ctrl-shift-k",
            true,
            true,
            false,
            false,
            "k"
        ));
        assert!(!keystroke_matches_spec(
            "ctrl-shift-k",
            true,
            false,
            false,
            false,
            "k"
        ));
        assert!(keystroke_matches_spec(
            "cmd-k",
            false,
            false,
            false,
            true,
            "K"
        ));
        assert!(keystroke_matches_spec(
            "shift-pgup",
            false,
            true,
            false,
            false,
            "pageup"
        ));
        assert!(keystroke_matches_spec(
            "ctrl--",
            true,
            false,
            false,
            false,
            "-"
        ));
        assert_eq!(format_keystroke_display("ctrl-shift-k"), "Ctrl+Shift+K");
        assert_eq!(format_keystroke_display("shift-pageup"), "Shift+PgUp");
    }
}
