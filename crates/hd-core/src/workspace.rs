use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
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

/// Abstract logical Workspace Group (non-physical).
/// Can organize workspaces and arbitrary nested child WorkspaceGroups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGroup {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub parent_group_id: Option<Uuid>,
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceKind {
    #[default]
    Directory,
    Terminal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceState {
    pub id: Uuid,
    pub name: String,
    /// Whether this Workspace represents a Directory or a Terminal.
    #[serde(default)]
    pub kind: WorkspaceKind,
    /// Directory path(s) when `kind == WorkspaceKind::Directory` (normally 1 directory per Workspace).
    pub roots: Vec<PathBuf>,
    pub env: WorkspaceEnv,
    /// Optional logical WorkspaceGroup membership (non-physical).
    #[serde(default)]
    pub group_id: Option<Uuid>,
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
    pub fn new(name: impl Into<String>, roots: Vec<PathBuf>, env: WorkspaceEnv) -> Self {
        let kind = if roots.is_empty() {
            WorkspaceKind::Terminal
        } else {
            WorkspaceKind::Directory
        };
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            kind,
            roots,
            env,
            group_id: None,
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

    pub fn new_directory(path: PathBuf, env: WorkspaceEnv) -> Self {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| path.to_string_lossy().to_string());
        Self::new(name, vec![path], env)
    }

    pub fn new_local(name: impl Into<String>, roots: Vec<PathBuf>) -> Self {
        Self::new(name, roots, WorkspaceEnv::Local)
    }

    pub fn new_terminal(name: impl Into<String>, env: WorkspaceEnv) -> Self {
        Self::new(name, Vec::new(), env)
    }

    pub fn new_empty(name: impl Into<String>, env: WorkspaceEnv) -> Self {
        Self::new_terminal(name, env)
    }

    pub fn is_terminal(&self) -> bool {
        self.kind == WorkspaceKind::Terminal || self.roots.is_empty()
    }

    pub fn has_directories(&self) -> bool {
        self.kind == WorkspaceKind::Directory && !self.roots.is_empty()
    }

    pub fn add_root(&mut self, path: PathBuf) -> bool {
        if self.roots.contains(&path) {
            return false;
        }
        self.roots.push(path);
        self.kind = WorkspaceKind::Directory;
        true
    }

    pub fn remove_root(&mut self, path: &Path) -> bool {
        let before = self.roots.len();
        self.roots.retain(|p| p != path);
        self.roots.len() != before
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

#[derive(Debug, Clone)]
pub enum WorkspaceTreeItem {
    Group {
        group: WorkspaceGroup,
        depth: usize,
        workspace_count: usize,
        child_group_count: usize,
    },
    Workspace {
        workspace: WorkspaceState,
        depth: usize,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WorkspaceRegistry {
    pub active_workspace_id: Option<Uuid>,
    #[serde(default)]
    pub groups: Vec<WorkspaceGroup>,
    pub workspaces: Vec<WorkspaceState>,
}

const MAX_WORKSPACES: usize = 128;

impl WorkspaceRegistry {
    pub fn default_path() -> PathBuf {
        crate::config::AppConfig::data_dir().join("workspaces.json")
    }

    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let mut reg: Self = serde_json::from_str(&raw)?;
        // Migrate legacy names, strip Windows \\?\ prefix, deduplicate directory workspaces, and infer WorkspaceKind
        let mut migrated = false;
        let mut seen_dir_keys: HashSet<(String, String)> = HashSet::new();
        reg.workspaces.retain_mut(|ws| {
            let inferred = if ws.roots.is_empty() {
                WorkspaceKind::Terminal
            } else {
                WorkspaceKind::Directory
            };
            if ws.kind != inferred {
                ws.kind = inferred;
                migrated = true;
            }
            if !ws.roots.is_empty() {
                let cleaned: Vec<PathBuf> = ws
                    .roots
                    .iter()
                    .cloned()
                    .map(strip_win_extended_prefix)
                    .collect();
                if cleaned != ws.roots {
                    ws.roots = cleaned;
                    migrated = true;
                }
                if let Some(primary) = ws.roots.first() {
                    let key = (format!("{:?}", ws.env), normalize_path_for_match(primary));
                    if !seen_dir_keys.insert(key) {
                        migrated = true;
                        return false;
                    }
                }
            }
            if is_legacy_terminal_name(&ws.name) {
                ws.name = ws
                    .primary_root()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "Terminal".to_string());
                migrated = true;
            }
            true
        });
        if let Some(aid) = reg.active_workspace_id {
            if !reg.workspaces.iter().any(|w| w.id == aid) {
                reg.active_workspace_id = reg.workspaces.first().map(|w| w.id);
                migrated = true;
            }
        }
        if migrated {
            let _ = reg.save_to(path);
        }
        Ok(reg)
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

    pub fn rename_workspace(&mut self, id: Uuid, new_name: impl Into<String>) -> bool {
        let name = new_name.into().trim().to_string();
        if name.is_empty() {
            return false;
        }
        if let Some(ws) = self.workspaces.iter_mut().find(|w| w.id == id) {
            ws.name = name;
            true
        } else {
            false
        }
    }

    pub fn remove_workspace(&mut self, id: Uuid) -> bool {
        let before = self.workspaces.len();
        self.workspaces.retain(|w| w.id != id);
        if self.active_workspace_id == Some(id) {
            self.active_workspace_id = self.workspaces.first().map(|w| w.id);
        }
        self.workspaces.len() != before
    }

    /// Creates a new logical Workspace Group, optionally nested under `parent_group_id`.
    pub fn create_group(
        &mut self,
        name: impl Into<String>,
        parent_group_id: Option<Uuid>,
    ) -> Result<Uuid> {
        let name = name.into().trim().to_string();
        if name.is_empty() {
            bail!("workspace group name cannot be empty");
        }
        if let Some(pid) = parent_group_id {
            if !self.groups.iter().any(|g| g.id == pid) {
                bail!("parent workspace group not found");
            }
        }
        let group = WorkspaceGroup {
            id: Uuid::new_v4(),
            name,
            parent_group_id,
            collapsed: false,
        };
        let id = group.id;
        self.groups.push(group);
        Ok(id)
    }

    pub fn rename_group(&mut self, group_id: Uuid, new_name: impl Into<String>) -> bool {
        let name = new_name.into().trim().to_string();
        if name.is_empty() {
            return false;
        }
        if let Some(g) = self.groups.iter_mut().find(|g| g.id == group_id) {
            g.name = name;
            true
        } else {
            false
        }
    }

    pub fn toggle_group_collapsed(&mut self, group_id: Uuid) {
        if let Some(g) = self.groups.iter_mut().find(|g| g.id == group_id) {
            g.collapsed = !g.collapsed;
        }
    }

    /// Moves a Workspace Group under a new parent (or top-level when `None`), rejecting cycles.
    pub fn move_group(&mut self, group_id: Uuid, new_parent: Option<Uuid>) -> Result<()> {
        if !self.groups.iter().any(|g| g.id == group_id) {
            bail!("workspace group not found");
        }
        if let Some(target_parent) = new_parent {
            if target_parent == group_id {
                bail!("cannot move a group into itself");
            }
            if !self.groups.iter().any(|g| g.id == target_parent) {
                bail!("target parent group not found");
            }
            // Walk up ancestors from target_parent to guarantee no cycle is introduced
            let mut cursor = Some(target_parent);
            let mut visited = HashSet::new();
            while let Some(cid) = cursor {
                if cid == group_id {
                    bail!("cannot move a group into one of its descendant sub-groups");
                }
                if !visited.insert(cid) {
                    break;
                }
                cursor = self
                    .groups
                    .iter()
                    .find(|g| g.id == cid)
                    .and_then(|g| g.parent_group_id);
            }
        }
        if let Some(g) = self.groups.iter_mut().find(|g| g.id == group_id) {
            g.parent_group_id = new_parent;
        }
        Ok(())
    }

    /// Deletes a logical group without deleting its workspaces or sub-groups:
    /// child groups and member workspaces are safely re-parented to the deleted group's parent.
    pub fn delete_group(&mut self, group_id: Uuid) -> bool {
        let Some(pos) = self.groups.iter().position(|g| g.id == group_id) else {
            return false;
        };
        let parent_id = self.groups[pos].parent_group_id;
        self.groups.remove(pos);

        for child in &mut self.groups {
            if child.parent_group_id == Some(group_id) {
                child.parent_group_id = parent_id;
            }
        }
        for ws in &mut self.workspaces {
            if ws.group_id == Some(group_id) {
                ws.group_id = parent_id;
            }
        }
        true
    }

    pub fn assign_workspace_to_group(
        &mut self,
        workspace_id: Uuid,
        group_id: Option<Uuid>,
    ) -> Result<()> {
        if let Some(gid) = group_id {
            if !self.groups.iter().any(|g| g.id == gid) {
                bail!("target workspace group not found");
            }
        }
        let Some(ws) = self.workspaces.iter_mut().find(|w| w.id == workspace_id) else {
            bail!("workspace not found");
        };
        ws.group_id = group_id;
        Ok(())
    }

    pub fn group_name(&self, group_id: Uuid) -> Option<&str> {
        self.groups
            .iter()
            .find(|g| g.id == group_id)
            .map(|g| g.name.as_str())
    }

    /// Looks up an existing Directory Workspace matching `path` and `env`
    /// using normalized paths (handling Windows `\\?\` prefix and case-insensitivity).
    pub fn find_directory_workspace(&self, path: &Path, env: &WorkspaceEnv) -> Option<Uuid> {
        let target = normalize_path_for_match(path);
        self.workspaces
            .iter()
            .find(|w| {
                w.env == *env
                    && w.primary_root()
                        .is_some_and(|r| normalize_path_for_match(r) == target)
            })
            .map(|w| w.id)
    }

    /// Expands all collapsed ancestor WorkspaceGroups containing `ws_id` so it is visible.
    pub fn expand_ancestors_of_workspace(&mut self, ws_id: Uuid) -> bool {
        let mut cur_group = self
            .workspaces
            .iter()
            .find(|w| w.id == ws_id)
            .and_then(|w| w.group_id);
        let mut changed = false;
        let mut visited = HashSet::new();
        while let Some(gid) = cur_group {
            if !visited.insert(gid) {
                break;
            }
            if let Some(g) = self.groups.iter_mut().find(|g| g.id == gid) {
                if g.collapsed {
                    g.collapsed = false;
                    changed = true;
                }
                cur_group = g.parent_group_id;
            } else {
                break;
            }
        }
        changed
    }

    /// Finds the Directory Workspace whose root most specifically contains `path`
    /// (longest matching root prefix, handling Windows `\\?\` prefix & case-insensitivity).
    pub fn workspace_for_path(&self, path: &Path) -> Option<&WorkspaceState> {
        let norm_target = normalize_path_for_match(path);
        let mut best: Option<(usize, &WorkspaceState)> = None;
        for ws in &self.workspaces {
            for root in &ws.roots {
                let norm_root = normalize_path_for_match(root);
                if norm_root.is_empty() {
                    continue;
                }
                let matches = norm_target == norm_root
                    || norm_target
                        .strip_prefix(&norm_root)
                        .is_some_and(|rest| rest.starts_with('/'));
                if matches {
                    let score = norm_root.len();
                    if best.map(|(b, _)| score > b).unwrap_or(true) {
                        best = Some((score, ws));
                    }
                }
            }
        }
        best.map(|(_, ws)| ws)
    }

    /// Returns deduplicated roots across all Directory Workspaces.
    pub fn all_directory_roots(&self) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for ws in &self.workspaces {
            for r in &ws.roots {
                let key = normalize_path_for_match(r);
                if seen.insert(key) {
                    out.push(r.clone());
                }
            }
        }
        out
    }

    /// Produces a depth-first flattened list of logical Groups (including nested sub-groups)
    /// and their member Workspaces, optionally filtered by `filter_query` and `only_dirs: Option<bool>`.
    pub fn flatten_tree(
        &self,
        filter_query: &str,
        only_has_dirs: Option<bool>,
    ) -> Vec<WorkspaceTreeItem> {
        let q = filter_query.trim().to_lowercase();
        let mut out = Vec::new();
        let mut visited_groups = HashSet::new();

        // Top-level groups first
        self.collect_group_children(None, 0, &q, only_has_dirs, &mut visited_groups, &mut out);

        // Top-level ungrouped workspaces (or orphaned workspaces whose group no longer exists)
        for ws in &self.workspaces {
            let is_top_level = match ws.group_id {
                None => true,
                Some(gid) => !self.groups.iter().any(|g| g.id == gid),
            };
            if is_top_level && Self::workspace_matches(ws, &q, only_has_dirs) {
                out.push(WorkspaceTreeItem::Workspace {
                    workspace: ws.clone(),
                    depth: 0,
                });
            }
        }

        out
    }

    fn collect_group_children(
        &self,
        parent: Option<Uuid>,
        depth: usize,
        query: &str,
        only_has_dirs: Option<bool>,
        visited: &mut HashSet<Uuid>,
        out: &mut Vec<WorkspaceTreeItem>,
    ) {
        let child_groups: Vec<&WorkspaceGroup> = self
            .groups
            .iter()
            .filter(|g| g.parent_group_id == parent)
            .collect();

        for g in child_groups {
            if !visited.insert(g.id) {
                continue;
            }
            let direct_ws: Vec<&WorkspaceState> = self
                .workspaces
                .iter()
                .filter(|w| w.group_id == Some(g.id) && Self::workspace_matches(w, query, only_has_dirs))
                .collect();
            let sub_count = self
                .groups
                .iter()
                .filter(|sg| sg.parent_group_id == Some(g.id))
                .count();

            out.push(WorkspaceTreeItem::Group {
                group: g.clone(),
                depth,
                workspace_count: direct_ws.len(),
                child_group_count: sub_count,
            });

            if !g.collapsed || !query.is_empty() {
                self.collect_group_children(
                    Some(g.id),
                    depth + 1,
                    query,
                    only_has_dirs,
                    visited,
                    out,
                );
                for ws in direct_ws {
                    out.push(WorkspaceTreeItem::Workspace {
                        workspace: ws.clone(),
                        depth: depth + 1,
                    });
                }
            }
        }
    }

    fn workspace_matches(ws: &WorkspaceState, query: &str, only_has_dirs: Option<bool>) -> bool {
        if let Some(want_dirs) = only_has_dirs {
            if ws.has_directories() != want_dirs {
                return false;
            }
        }
        if query.is_empty() {
            return true;
        }
        ws.name.to_lowercase().contains(query)
            || ws
                .roots
                .iter()
                .any(|r| r.to_string_lossy().to_lowercase().contains(query))
    }
}

pub fn strip_win_extended_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

pub fn normalize_path_for_match(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
        .unwrap_or(&raw);
    let mut normalized = stripped.replace('\\', "/");
    while normalized.len() > 1 && normalized.ends_with('/') {
        normalized.pop();
    }
    #[cfg(windows)]
    {
        normalized.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        normalized
    }
}

pub fn is_legacy_terminal_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case("Terminal Workspace")
        || trimmed.eq_ignore_ascii_case("Terminal Only")
}

pub fn is_generic_workspace_name(name: &str) -> bool {
    let trimmed = name.trim();
    is_legacy_terminal_name(trimmed)
        || trimmed.eq_ignore_ascii_case("Workspace")
        || trimmed
            .strip_prefix("Workspace ")
            .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_workspace_groups_prevent_cycles_and_reparent_safely() {
        let mut reg = WorkspaceRegistry::default();
        let g_work = reg.create_group("Work", None).unwrap();
        let g_backend = reg.create_group("Backend", Some(g_work)).unwrap();
        let g_infra = reg.create_group("Infra", Some(g_backend)).unwrap();

        // Cycle prevention: moving Work into its descendant Infra must fail!
        assert!(reg.move_group(g_work, Some(g_infra)).is_err());
        assert!(reg.move_group(g_work, Some(g_work)).is_err());

        let ws_api = WorkspaceState::new_local("api-server", vec![PathBuf::from("C:/dev/api")]);
        let ws_ops = WorkspaceState::new_empty("ops-console", WorkspaceEnv::Local);
        let id_api = reg.upsert(ws_api);
        let id_ops = reg.upsert(ws_ops);
        reg.assign_workspace_to_group(id_api, Some(g_backend))
            .unwrap();
        reg.assign_workspace_to_group(id_ops, Some(g_infra))
            .unwrap();

        let tree = reg.flatten_tree("", None);
        // Work(0) -> Backend(1) -> Infra(2) -> ops-console(3), api-server(2)
        assert_eq!(tree.len(), 5);

        // Separate by type filter
        let dir_only = reg.flatten_tree("", Some(true));
        let ws_dir_count = dir_only
            .iter()
            .filter(|i| matches!(i, WorkspaceTreeItem::Workspace { .. }))
            .count();
        assert_eq!(ws_dir_count, 1);

        let no_dir_only = reg.flatten_tree("", Some(false));
        let ws_nodir_count = no_dir_only
            .iter()
            .filter(|i| matches!(i, WorkspaceTreeItem::Workspace { .. }))
            .count();
        assert_eq!(ws_nodir_count, 1);

        // Deleting Backend safely re-parents Infra AND api-server to Work!
        assert!(reg.delete_group(g_backend));
        assert_eq!(
            reg.groups.iter().find(|g| g.id == g_infra).unwrap().parent_group_id,
            Some(g_work)
        );
        assert_eq!(
            reg.workspaces.iter().find(|w| w.id == id_api).unwrap().group_id,
            Some(g_work)
        );

        // Round-trip persistence
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("workspaces.json");
        reg.save_to(&path).unwrap();
        let loaded = WorkspaceRegistry::load_or_default(&path).unwrap();
        assert_eq!(loaded.groups.len(), 2);
        assert_eq!(loaded.workspaces.len(), 2);
    }

    #[test]
    fn workspace_can_add_and_remove_multiple_directory_roots() {
        let mut ws = WorkspaceState::new_empty("My Workspace", WorkspaceEnv::Local);
        assert!(!ws.has_directories());
        assert!(ws.add_root(PathBuf::from("C:/proj/a")));
        assert!(!ws.add_root(PathBuf::from("C:/proj/a"))); // dedup
        assert!(ws.add_root(PathBuf::from("C:/proj/b")));
        assert!(ws.has_directories());
        assert_eq!(ws.roots.len(), 2);
        assert!(ws.remove_root(Path::new("C:/proj/a")));
        assert_eq!(ws.roots.len(), 1);
    }

    #[test]
    fn directory_and_terminal_workspaces_separate_and_remove_cleanly() {
        let mut reg = WorkspaceRegistry::default();
        let g = reg.create_group("Services", None).unwrap();
        let mut dir_ws = WorkspaceState::new_directory(
            PathBuf::from("C:/repos/handsdown"),
            WorkspaceEnv::Local,
        );
        assert_eq!(dir_ws.name, "handsdown");
        dir_ws.group_id = Some(g);
        let mut term_ws = WorkspaceState::new_terminal("ops-shell", WorkspaceEnv::Local);
        term_ws.group_id = Some(g);

        assert!(!dir_ws.is_terminal());
        assert!(dir_ws.has_directories());
        assert!(term_ws.is_terminal());
        assert!(!term_ws.has_directories());

        let dir_id = reg.upsert(dir_ws);
        let term_id = reg.upsert(term_ws);

        let dirs_only = reg.flatten_tree("", Some(true));
        assert_eq!(
            dirs_only
                .iter()
                .filter(|i| matches!(i, WorkspaceTreeItem::Workspace { .. }))
                .count(),
            1
        );
        let terms_only = reg.flatten_tree("", Some(false));
        assert_eq!(
            terms_only
                .iter()
                .filter(|i| matches!(i, WorkspaceTreeItem::Workspace { .. }))
                .count(),
            1
        );

        assert!(reg.remove_workspace(term_id));
        assert_eq!(reg.workspaces.len(), 1);
        assert_eq!(reg.active_workspace_id, Some(dir_id));
    }

    #[test]
    fn workspace_for_path_matches_longest_root_and_normalizes_prefix() {
        let mut reg = WorkspaceRegistry::default();
        let parent_ws = WorkspaceState::new_directory(
            PathBuf::from(r"C:\Repos"),
            WorkspaceEnv::Local,
        );
        let child_ws = WorkspaceState::new_directory(
            PathBuf::from(r"\\?\C:\Repos\HandsDown"),
            WorkspaceEnv::Local,
        );
        let other_ws = WorkspaceState::new_directory(
            PathBuf::from(r"C:\Other"),
            WorkspaceEnv::Local,
        );
        let parent_id = reg.upsert(parent_ws);
        let child_id = reg.upsert(child_ws);
        let _other_id = reg.upsert(other_ws);

        let hit_child = reg
            .workspace_for_path(Path::new(r"C:\Repos\HandsDown\crates\hd-app\src\main.rs"))
            .unwrap();
        assert_eq!(hit_child.id, child_id);

        let hit_parent = reg
            .workspace_for_path(Path::new(r"C:\Repos\sibling\readme.md"))
            .unwrap();
        assert_eq!(hit_parent.id, parent_id);

        // Must NOT false-match prefix "C:/Repos" against "C:/ReposExtra/a.rs"
        assert!(reg
            .workspace_for_path(Path::new(r"C:\ReposExtra\a.rs"))
            .is_none());

        assert_eq!(reg.all_directory_roots().len(), 3);
    }

    #[test]
    fn find_directory_workspace_dedups_windows_extended_prefix_and_expands_ancestors() {
        let mut reg = WorkspaceRegistry::default();
        let g_parent = reg.create_group("Work", None).unwrap();
        let g_child = reg.create_group("Apps", Some(g_parent)).unwrap();
        reg.toggle_group_collapsed(g_parent);
        reg.toggle_group_collapsed(g_child);

        let mut ws = WorkspaceState::new_directory(
            PathBuf::from(r"C:\Repos\HandsDown"),
            WorkspaceEnv::Local,
        );
        ws.group_id = Some(g_child);
        let id = reg.upsert(ws);

        assert_eq!(
            reg.find_directory_workspace(
                Path::new(r"\\?\C:\Repos\HandsDown"),
                &WorkspaceEnv::Local
            ),
            Some(id)
        );
        assert!(reg.expand_ancestors_of_workspace(id));
        assert!(!reg.groups.iter().find(|g| g.id == g_parent).unwrap().collapsed);
        assert!(!reg.groups.iter().find(|g| g.id == g_child).unwrap().collapsed);
    }
}
