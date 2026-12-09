use anyhow::{Context, Result};
use grep_matcher::Matcher;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::sinks::UTF8;
use grep_searcher::{BinaryDetection, SearcherBuilder};
use hd_core::CancelToken;
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchQuery {
    pub pattern: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub is_regex: bool,
    pub include_globs: Vec<String>,
    pub exclude_globs: Vec<String>,
    pub respect_gitignore: bool,
    pub search_hidden: bool,
    pub max_results: usize,
}

impl Default for SearchQuery {
    fn default() -> Self {
        Self {
            pattern: String::new(),
            case_sensitive: false,
            whole_word: false,
            is_regex: false,
            include_globs: Vec::new(),
            exclude_globs: vec![
                ".git/**".into(),
                "target/**".into(),
                "node_modules/**".into(),
            ],
            respect_gitignore: true,
            search_hidden: false,
            max_results: 5_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchMatch {
    pub path: PathBuf,
    pub line_number: usize, // 1-based
    pub col_start: usize,   // 0-based byte offset within line
    pub col_end: usize,
    pub line_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSearchGroup {
    pub path: PathBuf,
    pub matches: Vec<SearchMatch>,
}

#[derive(Debug, Clone, Default)]
pub struct SearchSummary {
    pub groups: Vec<FileSearchGroup>,
    pub total_matches: usize,
    pub files_matched: usize,
    pub truncated: bool,
    pub cancelled: bool,
}

#[derive(Debug, Clone)]
pub struct ReplacePreviewItem {
    pub path: PathBuf,
    pub line_number: usize,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, Default)]
pub struct ReplaceOutcome {
    pub files_modified: usize,
    pub replacements_made: usize,
}

fn build_matcher(query: &SearchQuery) -> Result<grep_regex::RegexMatcher> {
    let mut builder = RegexMatcherBuilder::new();
    builder
        .case_insensitive(!query.case_sensitive)
        .word(query.whole_word)
        .fixed_strings(!query.is_regex);
    builder
        .build(&query.pattern)
        .with_context(|| format!("invalid search pattern: {}", query.pattern))
}

/// Runs ripgrep-core search across workspace roots with cooperative cancellation and streaming batches.
pub fn search_workspace_streaming<F>(
    roots: &[PathBuf],
    query: &SearchQuery,
    cancel: &CancelToken,
    mut on_file_group: F,
) -> Result<SearchSummary>
where
    F: FnMut(&FileSearchGroup),
{
    if query.pattern.is_empty() || roots.is_empty() {
        return Ok(SearchSummary::default());
    }

    let matcher = build_matcher(query)?;
    let mut searcher = SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .line_number(true)
        .build();

    let mut summary = SearchSummary::default();
    let mut grouped: BTreeMap<PathBuf, Vec<SearchMatch>> = BTreeMap::new();

    for root in roots {
        if cancel.is_cancelled() {
            summary.cancelled = true;
            break;
        }
        if !root.exists() {
            continue;
        }

        let mut walker_builder = WalkBuilder::new(root);
        walker_builder
            .hidden(!query.search_hidden)
            .git_ignore(query.respect_gitignore)
            .git_global(query.respect_gitignore)
            .git_exclude(query.respect_gitignore);

        let mut overrides = OverrideBuilder::new(root);
        for inc in &query.include_globs {
            let trimmed = inc.trim();
            if !trimmed.is_empty() {
                let _ = overrides.add(trimmed);
            }
        }
        for exc in &query.exclude_globs {
            let trimmed = exc.trim();
            if !trimmed.is_empty() {
                let neg = if trimmed.starts_with('!') {
                    trimmed.to_string()
                } else {
                    format!("!{trimmed}")
                };
                let _ = overrides.add(&neg);
            }
        }
        if let Ok(built) = overrides.build() {
            walker_builder.overrides(built);
        }

        for entry in walker_builder.build().flatten() {
            if cancel.is_cancelled() {
                summary.cancelled = true;
                break;
            }
            if summary.total_matches >= query.max_results {
                summary.truncated = true;
                break;
            }
            if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                continue;
            }

            let file_path = entry.into_path();
            let mut file_matches = Vec::new();
            let remaining = query.max_results.saturating_sub(summary.total_matches);

            let _ = searcher.search_path(
                &matcher,
                &file_path,
                UTF8(|lnum, line| {
                    if cancel.is_cancelled() || file_matches.len() >= remaining {
                        return Ok(false);
                    }
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    let mut col_start = 0;
                    let mut col_end = 0;
                    if let Ok(Some(m)) = matcher.find(trimmed.as_bytes()) {
                        col_start = m.start();
                        col_end = m.end();
                    }
                    file_matches.push(SearchMatch {
                        path: file_path.clone(),
                        line_number: lnum as usize,
                        col_start,
                        col_end,
                        line_text: trimmed.to_string(),
                    });
                    Ok(true)
                }),
            );

            if !file_matches.is_empty() {
                summary.total_matches += file_matches.len();
                let group = FileSearchGroup {
                    path: file_path.clone(),
                    matches: file_matches.clone(),
                };
                on_file_group(&group);
                grouped.insert(file_path, file_matches);
            }
        }
    }

    summary.files_matched = grouped.len();
    summary.groups = grouped
        .into_iter()
        .map(|(path, matches)| FileSearchGroup { path, matches })
        .collect();
    Ok(summary)
}

pub fn search_workspace(
    roots: &[PathBuf],
    query: &SearchQuery,
    cancel: &CancelToken,
) -> Result<SearchSummary> {
    search_workspace_streaming(roots, query, cancel, |_| {})
}

/// Generates a non-destructive preview of global replacements.
pub fn preview_replace(
    groups: &[FileSearchGroup],
    query: &SearchQuery,
    replacement: &str,
) -> Result<Vec<ReplacePreviewItem>> {
    let matcher = build_matcher(query)?;
    let mut items = Vec::new();
    for group in groups {
        for m in &group.matches {
            let after = replace_in_line(&matcher, &m.line_text, replacement);
            items.push(ReplacePreviewItem {
                path: group.path.clone(),
                line_number: m.line_number,
                before: m.line_text.clone(),
                after,
            });
        }
    }
    Ok(items)
}

/// Applies global replace atomically to all matched files in `groups`.
pub fn apply_replace(
    groups: &[FileSearchGroup],
    query: &SearchQuery,
    replacement: &str,
) -> Result<ReplaceOutcome> {
    let matcher = build_matcher(query)?;
    let mut outcome = ReplaceOutcome::default();

    for group in groups {
        let original = fs::read_to_string(&group.path)
            .with_context(|| format!("failed to read {}", group.path.display()))?;
        let mut count = 0usize;
        let replaced = replace_in_text(&matcher, &original, replacement, &mut count);
        if count > 0 && replaced != original {
            atomic_write_text(&group.path, &replaced)?;
            outcome.files_modified += 1;
            outcome.replacements_made += count;
        }
    }
    Ok(outcome)
}

fn replace_in_line(matcher: &grep_regex::RegexMatcher, line: &str, replacement: &str) -> String {
    let mut dummy = 0;
    replace_in_text(matcher, line, replacement, &mut dummy)
}

fn replace_in_text(
    matcher: &grep_regex::RegexMatcher,
    text: &str,
    replacement: &str,
    count: &mut usize,
) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    let _ = matcher.find_iter(bytes, |m| {
        if m.start() >= last && m.end() <= bytes.len() {
            out.push_str(&text[last..m.start()]);
            out.push_str(replacement);
            last = m.end();
            *count += 1;
        }
        true
    });
    out.push_str(&text[last..]);
    out
}

fn atomic_write_text(path: &Path, text: &str) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("replace");
    let tmp = parent.join(format!(".{name}.hdreplace.tmp"));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ripgrep_search_and_replace_works() {
        let tmp = tempfile::tempdir().unwrap();
        let f1 = tmp.path().join("alpha.rs");
        let f2 = tmp.path().join("beta.rs");
        fs::write(&f1, "fn hello_world() {}\nlet x = hello_world;\n").unwrap();
        fs::write(&f2, "const OTHER: &str = \"hello_world_extra\";\n").unwrap();

        let query = SearchQuery {
            pattern: "hello_world".into(),
            whole_word: true,
            ..Default::default()
        };
        let summary = search_workspace(&[tmp.path().to_path_buf()], &query, &CancelToken::new())
            .unwrap();
        assert_eq!(summary.files_matched, 1);
        assert_eq!(summary.total_matches, 2);

        let preview = preview_replace(&summary.groups, &query, "greet_world").unwrap();
        assert_eq!(preview.len(), 2);
        assert!(preview[0].after.contains("greet_world"));

        let applied = apply_replace(&summary.groups, &query, "greet_world").unwrap();
        assert_eq!(applied.files_modified, 1);
        assert_eq!(applied.replacements_made, 2);
        assert!(fs::read_to_string(&f1).unwrap().contains("fn greet_world()"));
        assert!(fs::read_to_string(&f2).unwrap().contains("hello_world_extra"));
    }
}
