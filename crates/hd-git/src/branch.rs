use crate::cli::GitRepo;
use crate::diff::{FileDiff, parse_unified_diff};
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
    pub full_oid: String,
    pub author: String,
    pub timestamp: i64,
    pub summary: String,
    pub line_content: String,
}

impl BlameLine {
    pub fn is_uncommitted(&self) -> bool {
        !self.full_oid.is_empty() && self.full_oid.bytes().all(|b| b == b'0')
    }
}

#[derive(Debug, Clone)]
pub struct LineHistoryEntry {
    pub oid: String,
    pub short_oid: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub subject: String,
    pub body: String,
    pub diffs: Vec<FileDiff>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReflogEntry {
    pub short_oid: String,
    pub selector: String,
    pub action: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmoduleInfo {
    pub status_char: char,
    pub oid: String,
    pub path: String,
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RebaseAction {
    Pick,
    Reword,
    Squash,
    Fixup,
    Drop,
}

impl RebaseAction {
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Pick => "pick",
            Self::Reword => "reword",
            Self::Squash => "squash",
            Self::Fixup => "fixup",
            Self::Drop => "drop",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Pick => Self::Squash,
            Self::Squash => Self::Fixup,
            Self::Fixup => Self::Drop,
            Self::Drop => Self::Pick,
            Self::Reword => Self::Squash,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebasePlanItem {
    pub oid: String,
    pub short_oid: String,
    pub subject: String,
    pub action: RebaseAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    Ours,
    Theirs,
    Both,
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

    pub fn stash_drop(&self, reference: &str) -> Result<String> {
        self.run_checked(&["stash", "drop", reference])
    }

    pub fn stash_clear(&self) -> Result<String> {
        self.run_checked(&["stash", "clear"])
    }

    /// Returns parsed file diffs for a stash entry (`git stash show -p --include-untracked`).
    pub fn stash_show_diff(&self, reference: &str) -> Result<Vec<FileDiff>> {
        let out = self.run(&[
            "stash",
            "show",
            "-p",
            "--include-untracked",
            "--no-color",
            "--unified=3",
            reference,
        ])?;
        if out.success() {
            return Ok(parse_unified_diff(&out.stdout_string()));
        }
        let raw = self.run_checked(&[
            "stash",
            "show",
            "-p",
            "--no-color",
            "--unified=3",
            reference,
        ])?;
        Ok(parse_unified_diff(&raw))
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
        let mut cur_full_oid = String::new();
        let mut cur_author = String::new();
        let mut cur_time = 0i64;
        let mut cur_summary = String::new();
        let mut line_no = 0usize;

        for line in raw.lines() {
            if let Some(content) = line.strip_prefix('\t') {
                line_no += 1;
                out.push(BlameLine {
                    line_number: line_no,
                    oid: cur_oid.clone(),
                    full_oid: cur_full_oid.clone(),
                    author: cur_author.clone(),
                    timestamp: cur_time,
                    summary: cur_summary.clone(),
                    line_content: content.to_string(),
                });
            } else if let Some(a) = line.strip_prefix("author ") {
                cur_author = a.to_string();
            } else if let Some(t) = line.strip_prefix("author-time ") {
                cur_time = t.parse().unwrap_or(0);
            } else if let Some(s) = line.strip_prefix("summary ") {
                cur_summary = s.to_string();
            } else if line.len() >= 40 && line.as_bytes()[..40].iter().all(|b| b.is_ascii_hexdigit())
            {
                cur_full_oid = line[..40].to_string();
                cur_oid = line[..8].to_string();
            }
        }
        Ok(out)
    }

    /// Runs `git log -L <start_line>,<end_line>:<path>` to retrieve the revision history
    /// and exact evolution diffs for a selected line range (IntelliJ IDEA "Show History for Selection").
    pub fn line_history(
        &self,
        path: &str,
        start_line: usize,
        end_line: usize,
        limit: usize,
    ) -> Result<Vec<LineHistoryEntry>> {
        let s = start_line.max(1);
        let e = end_line.max(s);
        let range_spec = format!("{s},{e}:{path}");
        let lim = format!("-n{}", limit.max(1));
        let raw = self.run_checked(&[
            "log",
            "--no-color",
            &lim,
            "-L",
            &range_spec,
            "--format=__HD_LH__%x1f%H%x1f%h%x1f%an%x1f%ae%x1f%at%x1f%s%x1f%b%x1e",
        ])?;

        let mut entries = Vec::new();
        for chunk in raw.split("__HD_LH__\x1f").skip(1) {
            let (header, diff_part) = match chunk.split_once('\x1e') {
                Some((h, d)) => (h, d),
                None => (chunk, ""),
            };
            let fields: Vec<&str> = header.split('\x1f').collect();
            if fields.len() < 6 {
                continue;
            }
            entries.push(LineHistoryEntry {
                oid: fields[0].trim().to_string(),
                short_oid: fields[1].trim().to_string(),
                author_name: fields[2].trim().to_string(),
                author_email: fields[3].trim().to_string(),
                timestamp: fields[4].trim().parse().unwrap_or(0),
                subject: fields[5].trim().to_string(),
                body: fields.get(6).map(|s| s.trim().to_string()).unwrap_or_default(),
                diffs: parse_unified_diff(diff_part),
            });
        }
        Ok(entries)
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

    pub fn list_submodules(&self) -> Result<Vec<SubmoduleInfo>> {
        let out = self.run(&["submodule", "status"])?;
        if !out.success() {
            return Ok(Vec::new());
        }
        let mut res = Vec::new();
        for line in out.stdout_string().lines() {
            if line.len() < 42 {
                continue;
            }
            let status_char = line.chars().next().unwrap_or(' ');
            let rest = line[1..].trim();
            let mut parts = rest.splitn(3, ' ');
            let oid = parts.next().unwrap_or("").to_string();
            let path = parts.next().unwrap_or("").to_string();
            let description = parts.next().unwrap_or("").to_string();
            if !path.is_empty() {
                res.push(SubmoduleInfo {
                    status_char,
                    oid,
                    path,
                    description,
                });
            }
        }
        Ok(res)
    }

    pub fn add_worktree(&self, path: &str, branch: &str) -> Result<String> {
        self.run_checked(&["worktree", "add", path, branch])
    }

    pub fn remove_worktree(&self, path: &str, force: bool) -> Result<String> {
        if force {
            self.run_checked(&["worktree", "remove", "--force", path])
        } else {
            self.run_checked(&["worktree", "remove", path])
        }
    }

    /// Loads the last `count` linear commits from HEAD in oldest-first order for Interactive Rebase.
    pub fn load_rebase_candidates(&self, count: usize) -> Result<Vec<RebasePlanItem>> {
        let lim = format!("-n{}", count.clamp(1, 50));
        let raw = self.run_checked(&["log", &lim, "--reverse", "--format=%H%x1f%h%x1f%s"])?;
        let mut items = Vec::new();
        for line in raw.lines() {
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() >= 3 {
                items.push(RebasePlanItem {
                    oid: parts[0].to_string(),
                    short_oid: parts[1].to_string(),
                    subject: parts[2].to_string(),
                    action: RebaseAction::Pick,
                });
            }
        }
        Ok(items)
    }
}

/// Formats an ordered list of RebasePlanItems into a standard git-rebase-todo script.
pub fn build_rebase_todo(items: &[RebasePlanItem]) -> String {
    let mut out = String::new();
    for item in items {
        out.push_str(&format!(
            "{} {} {}\n",
            item.action.keyword(),
            item.short_oid,
            item.subject
        ));
    }
    out
}

/// Applies per-block conflict choices to a conflicted file content without altering surrounding lines.
pub fn resolve_conflict_content(content: &str, choices: &[Option<ConflictChoice>]) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let blocks = parse_conflict_blocks(content);
    if blocks.is_empty() {
        return content.to_string();
    }
    let had_trailing_newline = content.ends_with('\n');
    let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());
    let mut cursor = 0usize;

    for (bi, block) in blocks.iter().enumerate() {
        let start_idx = block.start_line.saturating_sub(1);
        let end_idx = block.end_line; // exclusive (1-based end_line)
        while cursor < start_idx && cursor < lines.len() {
            out_lines.push(lines[cursor].to_string());
            cursor += 1;
        }
        match choices.get(bi).copied().flatten() {
            Some(ConflictChoice::Ours) => {
                if !block.ours.is_empty() {
                    out_lines.push(block.ours.clone());
                }
            }
            Some(ConflictChoice::Theirs) => {
                if !block.theirs.is_empty() {
                    out_lines.push(block.theirs.clone());
                }
            }
            Some(ConflictChoice::Both) => {
                if !block.ours.is_empty() {
                    out_lines.push(block.ours.clone());
                }
                if !block.theirs.is_empty() {
                    out_lines.push(block.theirs.clone());
                }
            }
            None => {
                // Leave unresolved block intact
                for line in &lines[start_idx..end_idx.min(lines.len())] {
                    out_lines.push((*line).to_string());
                }
            }
        }
        cursor = end_idx.min(lines.len());
    }

    while cursor < lines.len() {
        out_lines.push(lines[cursor].to_string());
        cursor += 1;
    }

    let mut joined = out_lines.join("\n");
    if had_trailing_newline && !joined.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_resolves_three_way_merge_conflicts_cleanly() {
        let conflicted = "header\n<<<<<<< HEAD\nlet x = 1;\n||||||| base\nlet x = 0;\n=======\nlet x = 2;\n>>>>>>> feature\nfooter\n";
        let blocks = parse_conflict_blocks(conflicted);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].ours, "let x = 1;");
        assert_eq!(blocks[0].base.as_deref(), Some("let x = 0;"));
        assert_eq!(blocks[0].theirs, "let x = 2;");

        assert_eq!(
            resolve_conflict_content(conflicted, &[Some(ConflictChoice::Ours)]),
            "header\nlet x = 1;\nfooter\n"
        );
        assert_eq!(
            resolve_conflict_content(conflicted, &[Some(ConflictChoice::Theirs)]),
            "header\nlet x = 2;\nfooter\n"
        );
        assert_eq!(
            resolve_conflict_content(conflicted, &[Some(ConflictChoice::Both)]),
            "header\nlet x = 1;\nlet x = 2;\nfooter\n"
        );
    }

    #[test]
    fn formats_interactive_rebase_todo() {
        let todo = build_rebase_todo(&[
            RebasePlanItem {
                oid: "1111111".into(),
                short_oid: "1111111".into(),
                subject: "feat: first".into(),
                action: RebaseAction::Pick,
            },
            RebasePlanItem {
                oid: "2222222".into(),
                short_oid: "2222222".into(),
                subject: "fix: typo".into(),
                action: RebaseAction::Fixup,
            },
        ]);
        assert_eq!(todo, "pick 1111111 feat: first\nfixup 2222222 fix: typo\n");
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
