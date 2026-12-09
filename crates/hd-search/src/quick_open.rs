use hd_core::CancelToken;
use ignore::WalkBuilder;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct QuickOpenCandidate {
    pub abs_path: PathBuf,
    pub rel_path: String,
    pub score: u32,
}

/// Short-lived, bounded in-memory candidate list for Quick Open (`Ctrl+P`).
/// Never persisted to disk; regenerated on demand when stale or invalidated by watcher.
#[derive(Debug)]
pub struct QuickOpenCache {
    entries: Vec<(PathBuf, String)>,
    populated_at: Option<Instant>,
    ttl: Duration,
    max_files: usize,
}

impl QuickOpenCache {
    pub fn new(max_files: usize, ttl: Duration) -> Self {
        Self {
            entries: Vec::new(),
            populated_at: None,
            ttl,
            max_files: max_files.max(100),
        }
    }

    pub fn invalidate(&mut self) {
        self.populated_at = None;
        self.entries.clear();
    }

    pub fn is_fresh(&self) -> bool {
        self.populated_at
            .map(|t| t.elapsed() < self.ttl)
            .unwrap_or(false)
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Populates candidates on demand respecting `.gitignore` and bounded by `max_files`.
    pub fn refresh_if_needed(
        &mut self,
        roots: &[PathBuf],
        respect_gitignore: bool,
        cancel: &CancelToken,
    ) {
        if self.is_fresh() {
            return;
        }
        self.entries.clear();
        for root in roots {
            if cancel.is_cancelled() || self.entries.len() >= self.max_files {
                break;
            }
            if !root.exists() {
                continue;
            }
            let walker = WalkBuilder::new(root)
                .hidden(false)
                .git_ignore(respect_gitignore)
                .git_global(respect_gitignore)
                .git_exclude(respect_gitignore)
                .filter_entry(|e| {
                    let name = e.file_name().to_string_lossy();
                    name != ".git" && name != "target" && name != "node_modules"
                })
                .build();

            for entry in walker.flatten() {
                if cancel.is_cancelled() || self.entries.len() >= self.max_files {
                    break;
                }
                if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                    continue;
                }
                let abs = entry.into_path();
                let rel = relative_display(root, &abs);
                self.entries.push((abs, rel));
            }
        }
        self.populated_at = Some(Instant::now());
    }

    /// Fuzzy-matches the query against cached candidates and returns the top `limit` matches.
    pub fn fuzzy_match(&self, query: &str, limit: usize) -> Vec<QuickOpenCandidate> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self
                .entries
                .iter()
                .take(limit)
                .map(|(abs, rel)| QuickOpenCandidate {
                    abs_path: abs.clone(),
                    rel_path: rel.clone(),
                    score: 0,
                })
                .collect();
        }

        let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
        let pattern = Pattern::parse(trimmed, CaseMatching::Smart, Normalization::Smart);
        let mut buf = Vec::new();
        let mut scored = Vec::new();

        for (abs, rel) in &self.entries {
            buf.clear();
            let hay = Utf32Str::new(rel, &mut buf);
            if let Some(score) = pattern.score(hay, &mut matcher) {
                scored.push(QuickOpenCandidate {
                    abs_path: abs.clone(),
                    rel_path: rel.clone(),
                    score,
                });
            }
        }

        scored.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.rel_path.len().cmp(&b.rel_path.len()))
        });
        scored.truncate(limit);
        scored
    }
}

fn relative_display(root: &Path, abs: &Path) -> String {
    abs.strip_prefix(root)
        .unwrap_or(abs)
        .to_string_lossy()
        .replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn quick_open_fuzzy_matches_paths_on_demand() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("src/terminal")).unwrap();
        fs::write(tmp.path().join("src/terminal/reflow.rs"), "").unwrap();
        fs::write(tmp.path().join("src/main.rs"), "").unwrap();

        let mut cache = QuickOpenCache::new(1000, Duration::from_secs(30));
        cache.refresh_if_needed(&[tmp.path().to_path_buf()], true, &CancelToken::new());
        let hits = cache.fuzzy_match("tref", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rel_path, "src/terminal/reflow.rs");
    }
}
