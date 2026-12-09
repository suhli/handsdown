use crate::cli::GitRepo;
use crate::diff::{FileDiff, compute_text_diff};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Isolated, non-destructive Review Baseline captured before an external coding Agent begins work.
/// Stored under HandsDown's app state directory — NEVER mutates branches, Git Index, or commits!
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewBaseline {
    pub id: Uuid,
    pub label: String,
    pub repo_root: PathBuf,
    pub created_at: DateTime<Utc>,
    pub head_oid: Option<String>,
    /// Bounded snapshot of pre-existing dirty/untracked file contents so diffs relative to
    /// baseline work accurately even when the user started with uncommitted changes.
    pub file_snapshots: HashMap<String, String>,
    pub tracked_dirty_paths: Vec<String>,
    pub untracked_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewedFileMarker {
    pub path: String,
    pub content_hash: u64,
    pub reviewed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewComment {
    pub id: Uuid,
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct ReviewFileSummary {
    pub path: String,
    pub is_reviewed: bool,
    pub insertions: usize,
    pub deletions: usize,
    pub diff: FileDiff,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReviewSession {
    pub baseline: Option<ReviewBaseline>,
    pub reviewed: HashMap<String, ReviewedFileMarker>,
    pub comments: Vec<ReviewComment>,
}

const MAX_SNAPSHOT_FILE_BYTES: usize = 512 * 1024; // 512 KiB per file cap
const MAX_SNAPSHOT_FILES: usize = 256;

impl ReviewSession {
    /// Captures a non-destructive Review Baseline without touching Git branches or Index.
    pub fn capture_baseline(repo: &GitRepo, label: impl Into<String>) -> Result<ReviewBaseline> {
        let status = repo.status()?;
        let mut file_snapshots = HashMap::new();
        let mut tracked_dirty_paths = Vec::new();
        let mut untracked_paths = Vec::new();

        for f in status.files.iter().take(MAX_SNAPSHOT_FILES) {
            if f.is_untracked() {
                untracked_paths.push(f.path.clone());
            } else {
                tracked_dirty_paths.push(f.path.clone());
            }
            let full = repo.root().join(&f.path);
            if let Ok(bytes) = repo.backend().read_file(&full) {
                if bytes.len() <= MAX_SNAPSHOT_FILE_BYTES {
                    if let Ok(text) = String::from_utf8(bytes) {
                        file_snapshots.insert(f.path.clone(), text);
                    }
                }
            }
        }

        Ok(ReviewBaseline {
            id: Uuid::new_v4(),
            label: label.into(),
            repo_root: repo.root().to_path_buf(),
            created_at: Utc::now(),
            head_oid: status.head_oid,
            file_snapshots,
            tracked_dirty_paths,
            untracked_paths,
        })
    }

    pub fn set_baseline(&mut self, baseline: ReviewBaseline) {
        self.baseline = Some(baseline);
        self.reviewed.clear();
        self.comments.clear();
    }

    /// Computes all files modified relative to the active Review Baseline (or HEAD if no baseline),
    /// automatically invalidating `is_reviewed` if a file's content hash changed since it was marked reviewed!
    pub fn compute_review_files(&mut self, repo: &GitRepo) -> Result<Vec<ReviewFileSummary>> {
        let status = repo.status()?;
        let baseline = self.baseline.as_ref();
        let mut summaries = Vec::new();

        for changed in &status.files {
            let full_path = repo.root().join(&changed.path);
            let current_text = repo
                .backend()
                .read_file(&full_path)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();

            let baseline_text = if let Some(b) = baseline {
                if let Some(snap) = b.file_snapshots.get(&changed.path) {
                    snap.clone()
                } else if let Some(ref head) = b.head_oid {
                    repo.show_file_at_rev(head, &changed.path).unwrap_or_default()
                } else {
                    String::new()
                }
            } else {
                repo.show_file_at_rev("HEAD", &changed.path)
                    .unwrap_or_default()
            };

            if baseline_text == current_text {
                continue;
            }

            let diff = compute_text_diff(&changed.path, &baseline_text, &current_text);
            let mut insertions = 0;
            let mut deletions = 0;
            for h in &diff.hunks {
                for l in &h.lines {
                    match l.kind {
                        crate::diff::DiffLineKind::Added => insertions += 1,
                        crate::diff::DiffLineKind::Removed => deletions += 1,
                        crate::diff::DiffLineKind::Context => {}
                    }
                }
            }

            let cur_hash = hash_str(&current_text);
            let is_reviewed = match self.reviewed.get(&changed.path) {
                Some(marker) if marker.content_hash == cur_hash => true,
                Some(_) => {
                    // File changed again after review — auto-clear reviewed marker!
                    self.reviewed.remove(&changed.path);
                    false
                }
                None => false,
            };

            summaries.push(ReviewFileSummary {
                path: changed.path.clone(),
                is_reviewed,
                insertions,
                deletions,
                diff,
            });
        }

        Ok(summaries)
    }

    pub fn mark_reviewed(&mut self, repo: &GitRepo, rel_path: &str, reviewed: bool) {
        if !reviewed {
            self.reviewed.remove(rel_path);
            return;
        }
        let full = repo.root().join(rel_path);
        let text = repo
            .backend()
            .read_file(&full)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_default();
        self.reviewed.insert(
            rel_path.to_string(),
            ReviewedFileMarker {
                path: rel_path.to_string(),
                content_hash: hash_str(&text),
                reviewed_at: Utc::now(),
            },
        );
    }

    pub fn add_comment(&mut self, path: String, line_start: usize, line_end: usize, body: String) {
        self.comments.push(ReviewComment {
            id: Uuid::new_v4(),
            path,
            line_start,
            line_end,
            body,
        });
    }

    /// Formats all review comments cleanly to paste back to an external coding Agent.
    pub fn format_comments_for_agent(&self) -> String {
        if self.comments.is_empty() {
            return String::new();
        }
        let mut out = String::from("## Code Review Feedback\n\n");
        for (idx, c) in self.comments.iter().enumerate() {
            let loc = if c.line_start == c.line_end {
                format!("{}:{}", c.path, c.line_start)
            } else {
                format!("{}:{}-{}", c.path, c.line_start, c.line_end)
            };
            out.push_str(&format!("{}. `{loc}` — {}\n", idx + 1, c.body.trim()));
        }
        out
    }
}

/// HandsDown Changelist (IntelliJ IDEA style logical grouping of changed files).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Changelist {
    pub id: Uuid,
    pub name: String,
    pub is_default: bool,
    pub paths: Vec<String>,
}

/// HandsDown Shelf — independent from Git Stash, stored as patch files in app data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShelfEntry {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub files: Vec<String>,
    pub unified_patch: String,
}

pub fn save_shelf(dir: &Path, entry: &ShelfEntry) -> Result<()> {
    fs::create_dir_all(dir)?;
    let target = dir.join(format!("{}.json", entry.id));
    fs::write(target, serde_json::to_vec_pretty(entry)?)?;
    Ok(())
}

pub fn list_shelves(dir: &Path) -> Result<Vec<ShelfEntry>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.path().extension().and_then(|e| e.to_str()) == Some("json") {
            if let Ok(bytes) = fs::read(entry.path()) {
                if let Ok(shelf) = serde_json::from_slice::<ShelfEntry>(&bytes) {
                    out.push(shelf);
                }
            }
        }
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(out)
}

fn hash_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in s.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
