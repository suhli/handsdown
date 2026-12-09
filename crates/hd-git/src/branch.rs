use crate::cli::GitRepo;
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchInfo {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    pub upstream: Option<String>,
    pub head_short_oid: String,
    pub subject: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StashEntry {
    pub index: usize,
    pub reference: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub path: String,
    pub head: String,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlameLine {
    pub line_number: usize,
    pub oid: String,
    pub author: String,
    pub timestamp: i64,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReflogEntry {
    pub short_oid: String,
    pub selector: String,
    pub action: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictBlock {
    pub start_line: usize,
    pub end_line: usize,
    pub ours_label: String,
    pub theirs_label: String,
    pub ours: String,
    pub base: Option<String>,
    pub theirs: String,
}

impl GitRepo {
    pub fn list_branches(&self) -> Result<Vec<BranchInfo>> {
        let raw = self.run_checked(&[
            "for-each-ref",
            "--format=%(HEAD)%09%(refname:short)%09%(refname)%09%(upstream:short)%09%(objectname:short)%09%(contents:subject)",
            "refs/heads",
            "refs/remotes",
        ])?;
        let mut out = Vec::new();
        for line in raw.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 6 {
                continue;
            }
            out.push(BranchInfo {
                is_current: parts[0].trim() == "*",
                name: parts[1].to_string(),
                is_remote: parts[2].starts_with("refs/remotes/"),
                upstream: if parts[3].is_empty() {
                    None
                } else {
                    Some(parts[3].to_string())
                },
                head_short_oid: parts[4].to_string(),
                subject: parts[5].to_string(),
            });
        }
        Ok(out)
    }

    pub fn list_tags(&self) -> Result<Vec<String>> {
        let raw = self.run_checked(&["tag", "--sort=-creatordate"])?;
        Ok(raw
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect())
    }

    pub fn create_branch(&self, name: &str, start_point: Option<&str>, checkout: bool) -> Result<()> {
        let mut args = if checkout {
            vec!["checkout", "-b", name]
        } else {
            vec!["branch", name]
        };
        if let Some(sp) = start_point {
            args.push(sp);
        }
        self.run_checked(&args)?;
        Ok(())
    }

    pub fn checkout(&self, target: &str) -> Result<String> {
        self.run_checked(&["checkout", target])
    }

    pub fn rename_branch(&self, old_name: &str, new_name: &str) -> Result<()> {
        self.run_checked(&["branch", "-m", old_name, new_name])?;
        Ok(())
    }

    pub fn delete_branch(&self, name: &str, force: bool) -> Result<()> {
        let flag = if force { "-D" } else { "-d" };
        self.run_checked(&["branch", flag, name])?;
        Ok(())
    }

    pub fn fetch(&self, remote: Option<&str>) -> Result<String> {
        match remote {
            Some(r) => self.run_checked(&["fetch", r, "--prune"]),
            None => self.run_checked(&["fetch", "--all", "--prune"]),
        }
    }

    pub fn pull(&self, rebase: bool) -> Result<String> {
        if rebase {
            self.run_checked(&["pull", "--rebase"])
        } else {
            self.run_checked(&["pull"])
        }
    }

    pub fn push(&self, set_upstream_remote: Option<(&str, &str)>) -> Result<String> {
        match set_upstream_remote {
            Some((remote, branch)) => self.run_checked(&["push", "-u", remote, branch]),
            None => self.run_checked(&["push"]),
        }
    }

    pub fn cherry_pick(&self, oid: &str) -> Result<String> {
        self.run_checked(&["cherry-pick", oid])
    }

    pub fn revert_commit(&self, oid: &str) -> Result<String> {
        self.run_checked(&["revert", "--no-edit", oid])
    }

    pub fn reset(&self, target: &str, mode: ResetMode) -> Result<String> {
        let flag = match mode {
            ResetMode::Soft => "--soft",
            ResetMode::Mixed => "--mixed",
            ResetMode::Hard => "--hard",
        };
        self.run_checked(&["reset", flag, target])
    }

    pub fn list_stashes(&self) -> Result<Vec<StashEntry>> {
        let raw = self.run_checked(&["stash", "list", "--format=%gd%x09%gs"])?;
        let mut out = Vec::new();
        for (idx, line) in raw.lines().enumerate() {
            if let Some((r, msg)) = line.split_once('\t') {
                out.push(StashEntry {
                    index: idx,
                    reference: r.to_string(),
                    message: msg.to_string(),
                });
            }
        }
        Ok(out)
    }

    pub fn stash_push(&self, message: Option<&str>, include_untracked: bool) -> Result<String> {
        let mut args = vec!["stash", "push"];
        if include_untracked {
            args.push("-u");
        }
        if let Some(m) = message {
            args.push("-m");
            args.push(m);
        }
        self.run_checked(&args)
    }

    pub fn stash_apply(&self, reference: &str, pop: bool) -> Result<String> {
        let cmd = if pop { "pop" } else { "apply" };
        self.run_checked(&["stash", cmd, reference])
    }

    pub fn list_worktrees(&self) -> Result<Vec<WorktreeInfo>> {
        let raw = self.run_checked(&["worktree", "list", "--porcelain"])?;
        let mut out = Vec::new();
        let mut path = None;
        let mut head = String::new();
        let mut branch = None;

        for line in raw.lines() {
            if line.trim().is_empty() {
                if let Some(p) = path.take() {
                    out.push(WorktreeInfo {
                        path: p,
                        head: std::mem::take(&mut head),
                        branch: branch.take(),
                    });
                }
            } else if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(p.to_string());
            } else if let Some(h) = line.strip_prefix("HEAD ") {
                head = h.to_string();
            } else if let Some(b) = line.strip_prefix("branch ") {
                branch = Some(b.trim_start_matches("refs/heads/").to_string());
            }
        }
        if let Some(p) = path {
            out.push(WorktreeInfo {
                path: p,
                head,
                branch,
            });
        }
        Ok(out)
    }

    pub fn blame_file(&self, path: &str) -> Result<Vec<BlameLine>> {
        let raw = self.run_checked(&["blame", "--line-porcelain", "--", path])?;
        let mut out = Vec::new();
        let mut cur_oid = String::new();
        let mut cur_author = String::new();
        let mut cur_time = 0i64;
        let mut cur_summary = String::new();
        let mut line_no = 0usize;

        for line in raw.lines() {
            if line.starts_with('\t') {
                line_no += 1;
                out.push(BlameLine {
                    line_number: line_no,
                    oid: cur_oid.clone(),
                    author: cur_author.clone(),
                    timestamp: cur_time,
                    summary: cur_summary.clone(),
                });
            } else if let Some(a) = line.strip_prefix("author ") {
                cur_author = a.to_string();
            } else if let Some(t) = line.strip_prefix("author-time ") {
                cur_time = t.parse().unwrap_or(0);
            } else if let Some(s) = line.strip_prefix("summary ") {
                cur_summary = s.to_string();
            } else if line.len() >= 40 && line.as_bytes()[..40].iter().all(|b| b.is_ascii_hexdigit())
            {
                cur_oid = line[..8].to_string();
            }
        }
        Ok(out)
    }

    pub fn reflog(&self, limit: usize) -> Result<Vec<ReflogEntry>> {
        let lim = format!("-n{limit}");
        let raw = self.run_checked(&["reflog", &lim, "--format=%h%x09%gd%x09%gs"])?;
        let mut out = Vec::new();
        for line in raw.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() >= 3 {
                out.push(ReflogEntry {
                    short_oid: parts[0].to_string(),
                    selector: parts[1].to_string(),
                    action: parts[2].to_string(),
                });
            }
        }
        Ok(out)
    }
}

/// Parses 2-way or diff3-style 3-way Git merge conflict markers for the 3-pane Merge Conflict Resolver.
pub fn parse_conflict_blocks(content: &str) -> Vec<ConflictBlock> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = content.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        if let Some(ours_label) = lines[i].strip_prefix("<<<<<<<") {
            let start_line = i + 1;
            let ours_label = ours_label.trim().to_string();
            i += 1;
            let mut ours = Vec::new();
            let mut base: Option<Vec<&str>> = None;
            let mut theirs = Vec::new();
            let mut section = 0u8; // 0 = ours, 1 = base, 2 = theirs
            let mut theirs_label = String::new();
            let mut closed = false;

            while i < lines.len() {
                if lines[i].starts_with("|||||||") {
                    section = 1;
                    base = Some(Vec::new());
                } else if lines[i].starts_with("=======") {
                    section = 2;
                } else if let Some(tl) = lines[i].strip_prefix(">>>>>>>") {
                    theirs_label = tl.trim().to_string();
                    closed = true;
                    break;
                } else {
                    match section {
                        0 => ours.push(lines[i]),
                        1 => {
                            if let Some(b) = base.as_mut() {
                                b.push(lines[i]);
                            }
                        }
                        _ => theirs.push(lines[i]),
                    }
                }
                i += 1;
            }

            if closed {
                blocks.push(ConflictBlock {
                    start_line,
                    end_line: i + 1,
                    ours_label,
                    theirs_label,
                    ours: ours.join("\n"),
                    base: base.map(|b| b.join("\n")),
                    theirs: theirs.join("\n"),
                });
            }
        }
        i += 1;
    }

    blocks
}
