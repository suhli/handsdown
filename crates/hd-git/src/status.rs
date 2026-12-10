use crate::cli::GitRepo;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileChangeKind {
    Unmodified,
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Unmerged,
    Untracked,
}

impl FileChangeKind {
    pub fn from_porcelain_char(c: char) -> Self {
        match c {
            'M' => Self::Modified,
            'A' => Self::Added,
            'D' => Self::Deleted,
            'R' => Self::Renamed,
            'C' => Self::Copied,
            'T' => Self::TypeChanged,
            'U' => Self::Unmerged,
            '?' => Self::Untracked,
            _ => Self::Unmodified,
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Unmodified => " ",
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Copied => "C",
            Self::TypeChanged => "T",
            Self::Unmerged => "U",
            Self::Untracked => "?",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    pub orig_path: Option<String>,
    pub index_status: FileChangeKind,
    pub worktree_status: FileChangeKind,
}

impl ChangedFile {
    pub fn is_staged(&self) -> bool {
        !matches!(
            self.index_status,
            FileChangeKind::Unmodified | FileChangeKind::Untracked
        )
    }

    pub fn is_unstaged(&self) -> bool {
        !matches!(
            self.worktree_status,
            FileChangeKind::Unmodified | FileChangeKind::Untracked
        )
    }

    pub fn is_untracked(&self) -> bool {
        self.worktree_status == FileChangeKind::Untracked
    }

    pub fn is_conflicted(&self) -> bool {
        self.index_status == FileChangeKind::Unmerged
            || self.worktree_status == FileChangeKind::Unmerged
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RepoStatus {
    pub head_oid: Option<String>,
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub detached: bool,
    pub files: Vec<ChangedFile>,
}

impl RepoStatus {
    pub fn staged_files(&self) -> Vec<&ChangedFile> {
        self.files.iter().filter(|f| f.is_staged()).collect()
    }

    pub fn unstaged_files(&self) -> Vec<&ChangedFile> {
        self.files
            .iter()
            .filter(|f| f.is_unstaged() || f.is_untracked())
            .collect()
    }

    pub fn conflicted_files(&self) -> Vec<&ChangedFile> {
        self.files.iter().filter(|f| f.is_conflicted()).collect()
    }
}

#[derive(Debug, Clone)]
pub struct CommitResult {
    pub oid: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub pushed: bool,
}

impl GitRepo {
    pub fn status(&self) -> Result<RepoStatus> {
        let out = self.run(&[
            "status",
            "--porcelain=v2",
            "--branch",
            "--untracked-files=all",
            "-z",
        ])?;
        if !out.success() {
            bail!("git status failed: {}", out.stderr_string().trim());
        }
        Ok(parse_porcelain_v2_z(&out.stdout))
    }

    pub fn stage_files(&self, paths: &[&str]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut args = vec!["add", "--"];
        args.extend_from_slice(paths);
        self.run_checked(&args)?;
        Ok(())
    }

    pub fn unstage_files(&self, paths: &[&str]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        // Check if HEAD exists; on unborn branch use git rm --cached
        let has_head = self
            .run(&["rev-parse", "--verify", "HEAD"])
            .map(|o| o.success())
            .unwrap_or(false);
        let mut args = if has_head {
            vec!["reset", "HEAD", "--"]
        } else {
            vec!["rm", "--cached", "-q", "--"]
        };
        args.extend_from_slice(paths);
        self.run_checked(&args)?;
        Ok(())
    }

    pub fn stage_all(&self) -> Result<()> {
        self.run_checked(&["add", "-A"])?;
        Ok(())
    }

    pub fn unstage_all(&self) -> Result<()> {
        let has_head = self
            .run(&["rev-parse", "--verify", "HEAD"])
            .map(|o| o.success())
            .unwrap_or(false);
        if has_head {
            self.run_checked(&["reset", "HEAD"])?;
        } else {
            self.run_checked(&["rm", "--cached", "-r", "-q", "."])?;
        }
        Ok(())
    }

    /// Reverts working tree changes for specific tracked files only.
    /// Does not remove untracked files unless caller explicitly deletes them.
    pub fn revert_worktree_files(&self, paths: &[&str]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut args = vec!["checkout", "--"];
        args.extend_from_slice(paths);
        self.run_checked(&args)?;
        Ok(())
    }

    /// Stages a unified diff patch (hunk-level or line-level) into the Git index.
    pub fn stage_patch(&self, unified_patch: &str) -> Result<()> {
        let out = self.run_with_stdin(
            &["apply", "--cached", "--unidiff-zero", "--whitespace=nowarn", "-"],
            Some(unified_patch.as_bytes()),
        )?;
        if !out.success() {
            bail!("failed to stage patch: {}", out.stderr_string().trim());
        }
        Ok(())
    }

    /// Unstages a unified diff patch (hunk-level or line-level) from the Git index.
    pub fn unstage_patch(&self, unified_patch: &str) -> Result<()> {
        let out = self.run_with_stdin(
            &[
                "apply",
                "--cached",
                "--reverse",
                "--unidiff-zero",
                "--whitespace=nowarn",
                "-",
            ],
            Some(unified_patch.as_bytes()),
        )?;
        if !out.success() {
            bail!("failed to unstage patch: {}", out.stderr_string().trim());
        }
        Ok(())
    }

    /// Reverts a unified diff patch (hunk-level or line-level) in the working tree.
    pub fn revert_worktree_patch(&self, unified_patch: &str) -> Result<()> {
        let out = self.run_with_stdin(
            &["apply", "--reverse", "--unidiff-zero", "--whitespace=nowarn", "-"],
            Some(unified_patch.as_bytes()),
        )?;
        if !out.success() {
            bail!(
                "failed to revert worktree patch: {}",
                out.stderr_string().trim()
            );
        }
        Ok(())
    }

    /// Creates a commit with currently staged changes (leaving unstaged changes untouched).
    /// Captures hook stdout/stderr cleanly when hooks succeed or reject the commit.
    pub fn commit(&self, message: &str, amend: bool, push_after: bool) -> Result<CommitResult> {
        if message.trim().is_empty() {
            bail!("commit message cannot be empty");
        }
        let mut args = vec!["commit", "-m", message];
        if amend {
            args.push("--amend");
        }
        let out = self.run(&args)?;
        if !out.success() {
            bail!(
                "git commit failed (exit {}):\n{}\n{}",
                out.exit_code,
                out.stdout_string().trim(),
                out.stderr_string().trim()
            );
        }
        let oid = self
            .run_checked(&["rev-parse", "--short", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string());

        let mut pushed = false;
        let mut stdout = out.stdout_string();
        let mut stderr = out.stderr_string();
        if push_after {
            let push_out = self.run(&["push"])?;
            if !push_out.success() {
                bail!(
                    "commit succeeded ({:?}), but push failed: {}",
                    oid,
                    push_out.stderr_string().trim()
                );
            }
            pushed = true;
            stdout.push_str(&push_out.stdout_string());
            stderr.push_str(&push_out.stderr_string());
        }

        Ok(CommitResult {
            oid,
            stdout,
            stderr,
            pushed,
        })
    }
}

pub fn parse_porcelain_v2_z(bytes: &[u8]) -> RepoStatus {
    let mut status = RepoStatus::default();
    let records: Vec<&[u8]> = bytes.split(|&b| b == 0).collect();
    let mut i = 0;

    while i < records.len() {
        let rec = records[i];
        i += 1;
        if rec.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(rec);
        if let Some(rest) = text.strip_prefix("# branch.oid ") {
            if rest != "(initial)" {
                status.head_oid = Some(rest.to_string());
            }
        } else if let Some(rest) = text.strip_prefix("# branch.head ") {
            if rest == "(detached)" {
                status.detached = true;
            } else {
                status.branch = Some(rest.to_string());
            }
        } else if let Some(rest) = text.strip_prefix("# branch.upstream ") {
            status.upstream = Some(rest.to_string());
        } else if let Some(rest) = text.strip_prefix("# branch.ab ") {
            for token in rest.split_whitespace() {
                if let Some(a) = token.strip_prefix('+') {
                    status.ahead = a.parse().unwrap_or(0);
                } else if let Some(b) = token.strip_prefix('-') {
                    status.behind = b.parse().unwrap_or(0);
                }
            }
        } else if let Some(rest) = text.strip_prefix("1 ") {
            // 1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>
            let mut parts = rest.splitn(8, ' ');
            let xy = parts.next().unwrap_or("..");
            let mut xy_chars = xy.chars();
            let x = xy_chars.next().unwrap_or('.');
            let y = xy_chars.next().unwrap_or('.');
            if let Some(path) = parts.nth(6) {
                status.files.push(ChangedFile {
                    path: path.to_string(),
                    orig_path: None,
                    index_status: FileChangeKind::from_porcelain_char(x),
                    worktree_status: FileChangeKind::from_porcelain_char(y),
                });
            }
        } else if let Some(rest) = text.strip_prefix("2 ") {
            // 2 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <X><score> <path>\0<origPath>
            let mut parts = rest.splitn(9, ' ');
            let xy = parts.next().unwrap_or("..");
            let mut xy_chars = xy.chars();
            let x = xy_chars.next().unwrap_or('.');
            let y = xy_chars.next().unwrap_or('.');
            let path = parts.nth(7).unwrap_or("").to_string();
            let orig_path = if i < records.len() && !records[i].is_empty() {
                let p = String::from_utf8_lossy(records[i]).to_string();
                i += 1;
                Some(p)
            } else {
                None
            };
            status.files.push(ChangedFile {
                path,
                orig_path,
                index_status: FileChangeKind::from_porcelain_char(x),
                worktree_status: FileChangeKind::from_porcelain_char(y),
            });
        } else if let Some(rest) = text.strip_prefix("u ") {
            // Unmerged entry: u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>
            let mut parts = rest.splitn(10, ' ');
            if let Some(path) = parts.nth(9) {
                status.files.push(ChangedFile {
                    path: path.to_string(),
                    orig_path: None,
                    index_status: FileChangeKind::Unmerged,
                    worktree_status: FileChangeKind::Unmerged,
                });
            }
        } else if let Some(path) = text.strip_prefix("? ") {
            status.files.push(ChangedFile {
                path: path.to_string(),
                orig_path: None,
                index_status: FileChangeKind::Unmodified,
                worktree_status: FileChangeKind::Untracked,
            });
        }
    }

    status
}
