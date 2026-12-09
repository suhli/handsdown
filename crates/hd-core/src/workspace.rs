use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceEnv {
    #[default]
    Local,
    Wsl {
        distro: String,
        #[serde(default = "default_automount")]
        automount_root: String,
    },
    /// Reserved for future SSH Remote Backend.
    Ssh {
        host: String,
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        port: Option<u16>,
    },
}

fn default_automount() -> String {
    "/mnt".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorTabState {
    pub path: PathBuf,
    pub cursor_line: usize,
    pub cursor_col: usize,
    pub scroll_line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickCommand {
    pub id: Uuid,
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env_override: Option<WorkspaceEnv>,
    #[serde(default)]
    pub shortcut: Option<String>,
    #[serde(default)]
    pub run_in_new_terminal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GitPanelState {
    pub selected_repo: Option<PathBuf>,
    pub active_tab: String,
    pub filter_query: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceState {
    pub id: Uuid,
    pub name: String,
    /// Empty roots represents a pure terminal-only workspace.
    pub roots: Vec<PathBuf>,
    pub env: WorkspaceEnv,
    #[serde(default)]
    pub favorite: bool,
    pub last_opened: DateTime<Utc>,
    #[serde(default)]
    pub recent_files: Vec<PathBuf>,
    #[serde(default)]
    pub open_tabs: Vec<EditorTabState>,
    #[serde(default)]
    pub active_tab_index: Option<usize>,
    #[serde(default)]
    pub dock_layout_json: Option<String>,
    #[serde(default)]
    pub git_panel: GitPanelState,
    #[serde(default)]
    pub quick_commands: Vec<QuickCommand>,
    #[serde(default)]
    pub terminal_snapshot_ids: Vec<String>,
}

const MAX_RECENT_FILES: usize = 50;

impl WorkspaceState {
    pub fn new_local(name: impl Into<String>, roots: Vec<PathBuf>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            roots,
            env: WorkspaceEnv::Local,
            favorite: false,
            last_opened: Utc::now(),
            recent_files: Vec::new(),
            open_tabs: Vec::new(),
            active_tab_index: None,
            dock_layout_json: None,
            git_panel: GitPanelState::default(),
            quick_commands: Vec::new(),
            terminal_snapshot_ids: Vec::new(),
        }
    }

    pub fn new_terminal_only(name: impl Into<String>, env: WorkspaceEnv) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            roots: Vec::new(),
            env,
            favorite: false,
            last_opened: Utc::now(),
            recent_files: Vec::new(),
            open_tabs: Vec::new(),
            active_tab_index: None,
            dock_layout_json: None,
            git_panel: GitPanelState::default(),
            quick_commands: Vec::new(),
            terminal_snapshot_ids: Vec::new(),
        }
    }

    pub fn is_terminal_only(&self) -> bool {
        self.roots.is_empty()
    }

    pub fn primary_root(&self) -> Option<&PathBuf> {
        self.roots.first()
    }

    pub fn record_recent_file(&mut self, path: PathBuf) {
        self.recent_files.retain(|p| p != &path);
        self.recent_files.insert(0, path);
        if self.recent_files.len() > MAX_RECENT_FILES {
            self.recent_files.truncate(MAX_RECENT_FILES);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WorkspaceRegistry {
    pub active_workspace_id: Option<Uuid>,
    pub workspaces: Vec<WorkspaceState>,
}

const MAX_WORKSPACES: usize = 64;

impl WorkspaceRegistry {
    pub fn default_path() -> PathBuf {
        crate::config::AppConfig::data_dir().join("workspaces.json")
    }

    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let data = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, data)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn upsert(&mut self, mut ws: WorkspaceState) -> Uuid {
        ws.last_opened = Utc::now();
        let id = ws.id;
        if let Some(existing) = self.workspaces.iter_mut().find(|w| w.id == id) {
            *existing = ws;
        } else {
            self.workspaces.insert(0, ws);
        }
        // Keep favorites and most recent workspaces within bound.
        self.workspaces.sort_by(|a, b| {
            b.favorite
                .cmp(&a.favorite)
                .then_with(|| b.last_opened.cmp(&a.last_opened))
        });
        if self.workspaces.len() > MAX_WORKSPACES {
            self.workspaces.truncate(MAX_WORKSPACES);
        }
        self.active_workspace_id = Some(id);
        id
    }

    pub fn active(&self) -> Option<&WorkspaceState> {
        let id = self.active_workspace_id?;
        self.workspaces.iter().find(|w| w.id == id)
    }

    pub fn active_mut(&mut self) -> Option<&mut WorkspaceState> {
        let id = self.active_workspace_id?;
        self.workspaces.iter_mut().find(|w| w.id == id)
    }

    pub fn toggle_favorite(&mut self, id: Uuid) {
        if let Some(ws) = self.workspaces.iter_mut().find(|w| w.id == id) {
            ws.favorite = !ws.favorite;
        }
    }
}
