use crate::cli::GitRepo;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub content: String,
    pub has_newline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub header: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub old_path: String,
    pub new_path: String,
    pub is_binary: bool,
    pub is_new_file: bool,
    pub is_deleted_file: bool,
    pub hunks: Vec<DiffHunk>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSpan {
    pub text: String,
    pub emphasized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlignedRowKind {
    Context,
    Modified,
    Added,
    Removed,
    Collapsed { hidden_lines: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlignedDiffRow {
    pub kind: AlignedRowKind,
    pub left_line_no: Option<usize>,
    pub right_line_no: Option<usize>,
    pub left_spans: Vec<InlineSpan>,
    pub right_spans: Vec<InlineSpan>,
}

impl DiffHunk {
    /// Builds a valid unified patch for either the full hunk (`selected_lines: None`)
    /// or a specific subset of added/removed line indices within `self.lines` (for line-level staging!).
    pub fn to_patch(
        &self,
        old_path: &str,
        new_path: &str,
        selected_lines: Option<&[usize]>,
        reverse_selection_mode: bool,
    ) -> String {
        let mut body_lines = Vec::new();
        let mut old_count = 0usize;
        let mut new_count = 0usize;

        for (idx, line) in self.lines.iter().enumerate() {
            let is_selected = selected_lines
                .map(|sel| sel.contains(&idx))
                .unwrap_or(true);
            match line.kind {
                DiffLineKind::Context => {
                    body_lines.push(format!(" {}", line.content));
                    old_count += 1;
                    new_count += 1;
                }
                DiffLineKind::Added => {
                    if is_selected {
                        body_lines.push(format!("+{}", line.content));
                        new_count += 1;
                    } else if reverse_selection_mode {
                        // For unstaging a subset of lines, unselected additions remain as context
                        body_lines.push(format!(" {}", line.content));
                        old_count += 1;
                        new_count += 1;
                    }
                }
                DiffLineKind::Removed => {
                    if is_selected {
                        body_lines.push(format!("-{}", line.content));
                        old_count += 1;
                    } else if !reverse_selection_mode {
                        // For staging a subset of lines, unselected removals remain as context
                        body_lines.push(format!(" {}", line.content));
                        old_count += 1;
                        new_count += 1;
                    }
                }
            }
        }

        let mut patch = String::new();
        patch.push_str(&format!("--- a/{old_path}\n"));
        patch.push_str(&format!("+++ b/{new_path}\n"));
        patch.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            self.old_start, old_count, self.new_start, new_count
        ));
        for l in body_lines {
            patch.push_str(&l);
            patch.push('\n');
        }
        patch
    }
}

impl GitRepo {
    pub fn diff_working_tree(&self, path: Option<&str>, staged: bool) -> Result<Vec<FileDiff>> {
        let mut args = vec!["diff", "--no-color", "--unified=3"];
        if staged {
            args.push("--cached");
        }
        if let Some(p) = path {
            args.push("--");
            args.push(p);
        }
        let raw = self.run_checked(&args)?;
        Ok(parse_unified_diff(&raw))
    }

    pub fn diff_revisions(&self, from_rev: &str, to_rev: &str, path: Option<&str>) -> Result<Vec<FileDiff>> {
        let mut args = vec!["diff", "--no-color", "--unified=3", from_rev, to_rev];
        if let Some(p) = path {
            args.push("--");
            args.push(p);
        }
        let raw = self.run_checked(&args)?;
        Ok(parse_unified_diff(&raw))
    }

    pub fn show_file_at_rev(&self, rev: &str, path: &str) -> Result<String> {
        let spec = format!("{rev}:{path}");
        self.run_checked(&["show", &spec])
    }

    /// Compares a specific revision (commit hash, branch, tag, or `HEAD`) against the
    /// current working-tree file at `path`. Returns an empty-hunks `FileDiff` when identical.
    pub fn diff_working_file_against_rev(&self, rev: &str, path: &str) -> Result<FileDiff> {
        let out = self.run(&["diff", "--no-color", "--unified=3", rev, "--", path])?;
        if out.success() {
            let mut diffs = parse_unified_diff(&out.stdout_string());
            if let Some(d) = diffs.pop() {
                return Ok(d);
            }
            // Identical or untracked: verify whether the file existed at `rev`
            let rev_text = self.show_file_at_rev(rev, path).ok();
            let full = self.root().join(path);
            let wt_text = self
                .backend()
                .read_file(&full)
                .ok()
                .and_then(|b| String::from_utf8(b).ok());
            return match (rev_text, wt_text) {
                (Some(old), Some(new)) if old != new => Ok(compute_text_diff(path, &old, &new)),
                (None, Some(new)) => {
                    let mut d = compute_text_diff(path, "", &new);
                    d.is_new_file = true;
                    Ok(d)
                }
                (Some(old), None) => {
                    let mut d = compute_text_diff(path, &old, "");
                    d.is_deleted_file = true;
                    Ok(d)
                }
                _ => Ok(FileDiff {
                    old_path: path.to_string(),
                    new_path: path.to_string(),
                    is_binary: false,
                    is_new_file: false,
                    is_deleted_file: false,
                    hunks: Vec::new(),
                }),
            };
        }
        anyhow::bail!(
            "git diff {} -- {} failed: {}",
            rev,
            path,
            out.stderr_string().trim()
        );
    }

    /// Returns the diff introduced by commit `oid` for a single `path` (handles root commits too).
    pub fn diff_commit_file(&self, oid: &str, path: &str) -> Result<FileDiff> {
        let mut diffs = self.diff_commit_path(oid, Some(path))?;
        if let Some(d) = diffs.pop() {
            Ok(d)
        } else {
            Ok(FileDiff {
                old_path: path.to_string(),
                new_path: path.to_string(),
                is_binary: false,
                is_new_file: false,
                is_deleted_file: false,
                hunks: Vec::new(),
            })
        }
    }

    /// Compares a specific revision (commit hash, branch, tag, or `HEAD`) against the
    /// current working tree for either a single file, a subdirectory, or the whole repo (`None`).
    pub fn diff_working_path_against_rev(
        &self,
        rev: &str,
        rel_path: Option<&str>,
    ) -> Result<Vec<FileDiff>> {
        let clean_path = rel_path.map(str::trim).filter(|p| !p.is_empty() && *p != ".");
        let mut args = vec!["diff", "--no-color", "--unified=3", rev];
        if let Some(p) = clean_path {
            args.push("--");
            args.push(p);
        }
        let out = self.run(&args)?;
        if !out.success() {
            anyhow::bail!(
                "git diff {} failed: {}",
                rev,
                out.stderr_string().trim()
            );
        }
        let diffs = parse_unified_diff(&out.stdout_string());
        if !diffs.is_empty() {
            return Ok(diffs);
        }
        // Single-file untracked/new/deleted fallback when git diff returns empty
        if let Some(p) = clean_path {
            let full = self.root().join(p);
            if !full.is_dir() {
                let single = self.diff_working_file_against_rev(rev, p)?;
                if !single.hunks.is_empty() || single.is_new_file || single.is_deleted_file {
                    return Ok(vec![single]);
                }
            }
        }
        Ok(Vec::new())
    }

    /// Returns all file diffs introduced by commit `oid`, optionally scoped to a file or directory `rel_path`.
    pub fn diff_commit_path(&self, oid: &str, rel_path: Option<&str>) -> Result<Vec<FileDiff>> {
        let clean_path = rel_path.map(str::trim).filter(|p| !p.is_empty() && *p != ".");
        let mut args = vec!["show", "--no-color", "--unified=3", "--format=", oid];
        if let Some(p) = clean_path {
            args.push("--");
            args.push(p);
        }
        let raw = self.run_checked(&args)?;
        Ok(parse_unified_diff(&raw))
    }
}

pub fn parse_unified_diff(raw: &str) -> Vec<FileDiff> {
    let mut files = Vec::new();
    let mut current_file: Option<FileDiff> = None;
    let mut current_hunk: Option<DiffHunk> = None;
    let mut old_ln = 0usize;
    let mut new_ln = 0usize;

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(h) = current_hunk.take() {
                if let Some(f) = current_file.as_mut() {
                    f.hunks.push(h);
                }
            }
            if let Some(f) = current_file.take() {
                files.push(f);
            }
            let (old_p, new_p) = parse_diff_git_paths(rest);
            current_file = Some(FileDiff {
                old_path: old_p,
                new_path: new_p,
                is_binary: false,
                is_new_file: false,
                is_deleted_file: false,
                hunks: Vec::new(),
            });
            continue;
        }

        let Some(file) = current_file.as_mut() else {
            continue;
        };

        if line.starts_with("new file mode") {
            file.is_new_file = true;
        } else if line.starts_with("deleted file mode") {
            file.is_deleted_file = true;
        } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
            file.is_binary = true;
        } else if let Some(p) = line.strip_prefix("--- a/") {
            file.old_path = p.to_string();
        } else if let Some(p) = line.strip_prefix("+++ b/") {
            file.new_path = p.to_string();
        } else if line.starts_with("@@ ") {
            if let Some(h) = current_hunk.take() {
                file.hunks.push(h);
            }
            if let Some((os, oc, ns, nc)) = parse_hunk_header(line) {
                old_ln = os;
                new_ln = ns;
                current_hunk = Some(DiffHunk {
                    old_start: os,
                    old_count: oc,
                    new_start: ns,
                    new_count: nc,
                    header: line.to_string(),
                    lines: Vec::new(),
                });
            }
        } else if let Some(hunk) = current_hunk.as_mut() {
            if let Some(content) = line.strip_prefix('+') {
                hunk.lines.push(DiffLine {
                    kind: DiffLineKind::Added,
                    old_line: None,
                    new_line: Some(new_ln),
                    content: content.to_string(),
                    has_newline: true,
                });
                new_ln += 1;
            } else if let Some(content) = line.strip_prefix('-') {
                hunk.lines.push(DiffLine {
                    kind: DiffLineKind::Removed,
                    old_line: Some(old_ln),
                    new_line: None,
                    content: content.to_string(),
                    has_newline: true,
                });
                old_ln += 1;
            } else if let Some(content) = line.strip_prefix(' ') {
                hunk.lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_ln),
                    new_line: Some(new_ln),
                    content: content.to_string(),
                    has_newline: true,
                });
                old_ln += 1;
                new_ln += 1;
            } else if line.starts_with("\\ No newline at end of file") {
                if let Some(last) = hunk.lines.last_mut() {
                    last.has_newline = false;
                }
            }
        }
    }

    if let Some(h) = current_hunk.take() {
        if let Some(f) = current_file.as_mut() {
            f.hunks.push(h);
        }
    }
    if let Some(f) = current_file.take() {
        files.push(f);
    }

    files
}

fn parse_diff_git_paths(rest: &str) -> (String, String) {
    // Format: a/foo b/foo
    if let Some(idx) = rest.find(" b/") {
        let a = rest[..idx].trim_start_matches("a/").to_string();
        let b = rest[idx + 3..].to_string();
        (a, b)
    } else {
        let mut it = rest.split_whitespace();
        let a = it.next().unwrap_or("").trim_start_matches("a/").to_string();
        let b = it.next().unwrap_or("").trim_start_matches("b/").to_string();
        (a, b)
    }
}

fn parse_hunk_header(header: &str) -> Option<(usize, usize, usize, usize)> {
    // @@ -old_start,old_count +new_start,new_count @@
    let inner = header.strip_prefix("@@ ")?;
    let end = inner.find(" @@")?;
    let range_part = &inner[..end];
    let mut parts = range_part.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let (os, oc) = parse_range(old_part)?;
    let (ns, nc) = parse_range(new_part)?;
    Some((os, oc, ns, nc))
}

fn parse_range(s: &str) -> Option<(usize, usize)> {
    if let Some((a, b)) = s.split_once(',') {
        Some((a.parse().ok()?, b.parse().ok()?))
    } else {
        Some((s.parse().ok()?, 1))
    }
}

/// Aligns a DiffHunk into Side-by-Side rows with inline word-level diff highlights.
pub fn align_hunk_side_by_side(hunk: &DiffHunk) -> Vec<AlignedDiffRow> {
    let mut rows = Vec::new();
    let mut i = 0;
    let lines = &hunk.lines;

    while i < lines.len() {
        if lines[i].kind == DiffLineKind::Context {
            let l = &lines[i];
            rows.push(AlignedDiffRow {
                kind: AlignedRowKind::Context,
                left_line_no: l.old_line,
                right_line_no: l.new_line,
                left_spans: vec![InlineSpan {
                    text: l.content.clone(),
                    emphasized: false,
                }],
                right_spans: vec![InlineSpan {
                    text: l.content.clone(),
                    emphasized: false,
                }],
            });
            i += 1;
            continue;
        }

        let mut removed = Vec::new();
        let mut added = Vec::new();
        while i < lines.len() && lines[i].kind != DiffLineKind::Context {
            match lines[i].kind {
                DiffLineKind::Removed => removed.push(&lines[i]),
                DiffLineKind::Added => added.push(&lines[i]),
                DiffLineKind::Context => break,
            }
            i += 1;
        }

        let paired = removed.len().max(added.len());
        for idx in 0..paired {
            match (removed.get(idx), added.get(idx)) {
                (Some(r), Some(a)) => {
                    let (left_spans, right_spans) = compute_inline_spans(&r.content, &a.content);
                    rows.push(AlignedDiffRow {
                        kind: AlignedRowKind::Modified,
                        left_line_no: r.old_line,
                        right_line_no: a.new_line,
                        left_spans,
                        right_spans,
                    });
                }
                (Some(r), None) => {
                    rows.push(AlignedDiffRow {
                        kind: AlignedRowKind::Removed,
                        left_line_no: r.old_line,
                        right_line_no: None,
                        left_spans: vec![InlineSpan {
                            text: r.content.clone(),
                            emphasized: true,
                        }],
                        right_spans: Vec::new(),
                    });
                }
                (None, Some(a)) => {
                    rows.push(AlignedDiffRow {
                        kind: AlignedRowKind::Added,
                        left_line_no: None,
                        right_line_no: a.new_line,
                        left_spans: Vec::new(),
                        right_spans: vec![InlineSpan {
                            text: a.content.clone(),
                            emphasized: true,
                        }],
                    });
                }
                (None, None) => {}
            }
        }
    }

    rows
}

pub fn compute_inline_spans(old: &str, new: &str) -> (Vec<InlineSpan>, Vec<InlineSpan>) {
    let diff = TextDiff::from_words(old, new);
    let mut left = Vec::new();
    let mut right = Vec::new();

    for change in diff.iter_all_changes() {
        let text = change.value().to_string();
        match change.tag() {
            ChangeTag::Equal => {
                left.push(InlineSpan {
                    text: text.clone(),
                    emphasized: false,
                });
                right.push(InlineSpan {
                    text,
                    emphasized: false,
                });
            }
            ChangeTag::Delete => {
                left.push(InlineSpan {
                    text,
                    emphasized: true,
                });
            }
            ChangeTag::Insert => {
                right.push(InlineSpan {
                    text,
                    emphasized: true,
                });
            }
        }
    }
    (left, right)
}

/// Computes a FileDiff directly between two in-memory text buffers using `similar`.
pub fn compute_text_diff(path: &str, old_text: &str, new_text: &str) -> FileDiff {
    let diff = TextDiff::from_lines(old_text, new_text);
    let mut hunks = Vec::new();

    for group in diff.grouped_ops(3) {
        let mut lines = Vec::new();
        let mut old_start = usize::MAX;
        let mut new_start = usize::MAX;
        let mut old_count = 0usize;
        let mut new_count = 0usize;

        for op in group {
            for change in diff.iter_changes(&op) {
                let old_idx = change.old_index().map(|i| i + 1);
                let new_idx = change.new_index().map(|i| i + 1);
                if let Some(o) = old_idx {
                    old_start = old_start.min(o);
                    old_count += 1;
                }
                if let Some(n) = new_idx {
                    new_start = new_start.min(n);
                    new_count += 1;
                }
                let kind = match change.tag() {
                    ChangeTag::Equal => DiffLineKind::Context,
                    ChangeTag::Delete => DiffLineKind::Removed,
                    ChangeTag::Insert => DiffLineKind::Added,
                };
                lines.push(DiffLine {
                    kind,
                    old_line: old_idx,
                    new_line: new_idx,
                    content: change.value().trim_end_matches(['\r', '\n']).to_string(),
                    has_newline: !change.missing_newline(),
                });
            }
        }

        if old_start == usize::MAX {
            old_start = 0;
        }
        if new_start == usize::MAX {
            new_start = 0;
        }
        hunks.push(DiffHunk {
            old_start,
            old_count,
            new_start,
            new_count,
            header: format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@"),
            lines,
        });
    }

    FileDiff {
        old_path: path.to_string(),
        new_path: path.to_string(),
        is_binary: false,
        is_new_file: old_text.is_empty() && !new_text.is_empty(),
        is_deleted_file: !old_text.is_empty() && new_text.is_empty(),
        hunks,
    }
}

/// Collapses runs of unchanged Context rows longer than `2 * context_keep + 2`.
pub fn collapse_unchanged_rows(
    rows: Vec<AlignedDiffRow>,
    context_keep: usize,
) -> Vec<AlignedDiffRow> {
    let mut out = Vec::with_capacity(rows.len());
    let mut i = 0;
    while i < rows.len() {
        if rows[i].kind != AlignedRowKind::Context {
            out.push(rows[i].clone());
            i += 1;
            continue;
        }
        let start = i;
        while i < rows.len() && rows[i].kind == AlignedRowKind::Context {
            i += 1;
        }
        let len = i - start;
        if len > context_keep * 2 + 2 {
            out.extend_from_slice(&rows[start..start + context_keep]);
            out.push(AlignedDiffRow {
                kind: AlignedRowKind::Collapsed {
                    hidden_lines: len - context_keep * 2,
                },
                left_line_no: None,
                right_line_no: None,
                left_spans: Vec::new(),
                right_spans: Vec::new(),
            });
            out.extend_from_slice(&rows[i - context_keep..i]);
        } else {
            out.extend_from_slice(&rows[start..i]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_side_by_side_with_inline_highlights() {
        let diff = compute_text_diff(
            "demo.rs",
            "let count = 10;\nlet name = \"old\";\n",
            "let count = 10;\nlet name = \"new\";\nlet extra = true;\n",
        );
        assert_eq!(diff.hunks.len(), 1);
        let rows = align_hunk_side_by_side(&diff.hunks[0]);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].kind, AlignedRowKind::Context);
        assert_eq!(rows[1].kind, AlignedRowKind::Modified);
        assert!(rows[1].left_spans.iter().any(|s| s.emphasized && s.text.contains("old")));
        assert!(rows[1].right_spans.iter().any(|s| s.emphasized && s.text.contains("new")));
        assert_eq!(rows[2].kind, AlignedRowKind::Added);
    }
}
