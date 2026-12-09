use crate::cli::GitRepo;
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LogFilter {
    pub rev: Option<String>,
    pub author: Option<String>,
    pub message_query: Option<String>,
    pub path: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitNode {
    pub oid: String,
    pub short_oid: String,
    pub parents: Vec<String>,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub subject: String,
    pub refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphEdge {
    pub from_lane: usize,
    pub to_lane: usize,
    pub color_idx: usize,
}

#[derive(Debug, Clone)]
pub struct GraphRow {
    pub commit: CommitNode,
    pub lane: usize,
    pub color_idx: usize,
    pub lane_count: usize,
    pub edges: Vec<GraphEdge>,
}

#[derive(Debug, Clone)]
pub struct CommitFileStat {
    pub status: String,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct CommitDetails {
    pub commit: CommitNode,
    pub body: String,
    pub changed_files: Vec<CommitFileStat>,
}

/// Incremental branch lane state preserved across pagination pages so 100k+ commit repos
/// render continuous multi-branch & merge commit graphs without loading full history.
#[derive(Debug, Clone, Default)]
pub struct GraphLayoutState {
    /// Each slot holds the commit OID currently expected on that lane (None = free slot).
    active_lanes: Vec<Option<String>>,
    /// Persistent color index per lane.
    lane_colors: Vec<usize>,
    next_color: usize,
}

impl GraphLayoutState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_commit(&mut self, commit: CommitNode) -> GraphRow {
        // Find existing lane waiting for this commit OID, or allocate a lane
        let lane = if let Some(idx) = self
            .active_lanes
            .iter()
            .position(|slot| slot.as_deref() == Some(commit.oid.as_str()))
        {
            idx
        } else if let Some(free) = self.active_lanes.iter().position(|s| s.is_none()) {
            let c = self.alloc_color();
            self.active_lanes[free] = Some(commit.oid.clone());
            self.lane_colors[free] = c;
            free
        } else {
            let idx = self.active_lanes.len();
            let c = self.alloc_color();
            self.active_lanes.push(Some(commit.oid.clone()));
            self.lane_colors.push(c);
            idx
        };

        let color_idx = self.lane_colors[lane];
        let mut edges = Vec::new();

        // Any other lane also pointing to this same commit merges into `lane`
        for idx in 0..self.active_lanes.len() {
            if idx != lane && self.active_lanes[idx].as_deref() == Some(commit.oid.as_str()) {
                edges.push(GraphEdge {
                    from_lane: idx,
                    to_lane: lane,
                    color_idx: self.lane_colors[idx],
                });
                self.active_lanes[idx] = None;
            }
        }

        // First parent continues down `lane`; secondary merge parents spawn/join other lanes
        if let Some(first_parent) = commit.parents.first() {
            self.active_lanes[lane] = Some(first_parent.clone());
            edges.push(GraphEdge {
                from_lane: lane,
                to_lane: lane,
                color_idx,
            });
        } else {
            self.active_lanes[lane] = None;
        }

        for extra_parent in commit.parents.iter().skip(1) {
            let target_lane = if let Some(existing) = self
                .active_lanes
                .iter()
                .position(|s| s.as_deref() == Some(extra_parent.as_str()))
            {
                existing
            } else if let Some(free) = self.active_lanes.iter().position(|s| s.is_none()) {
                let c = self.alloc_color();
                self.active_lanes[free] = Some(extra_parent.clone());
                self.lane_colors[free] = c;
                free
            } else {
                let idx = self.active_lanes.len();
                let c = self.alloc_color();
                self.active_lanes.push(Some(extra_parent.clone()));
                self.lane_colors.push(c);
                idx
            };
            edges.push(GraphEdge {
                from_lane: lane,
                to_lane: target_lane,
                color_idx: self.lane_colors[target_lane],
            });
        }

        // Trim trailing empty lanes so width stays compact
        while self.active_lanes.last().is_some_and(|s| s.is_none()) {
            self.active_lanes.pop();
            self.lane_colors.pop();
        }

        // Keep vertical pass-through edges for other active lanes
        for (idx, slot) in self.active_lanes.iter().enumerate() {
            if idx != lane && slot.is_some() {
                edges.push(GraphEdge {
                    from_lane: idx,
                    to_lane: idx,
                    color_idx: self.lane_colors[idx],
                });
            }
        }

        let lane_count = self.active_lanes.len().max(lane + 1);
        GraphRow {
            commit,
            lane,
            color_idx,
            lane_count,
            edges,
        }
    }

    fn alloc_color(&mut self) -> usize {
        let c = self.next_color % 8;
        self.next_color = self.next_color.wrapping_add(1);
        c
    }
}

impl GitRepo {
    /// Fetches a single paginated slice of Git log and updates `graph_state` continuously.
    pub fn fetch_log_page(
        &self,
        filter: &LogFilter,
        skip: usize,
        limit: usize,
        graph_state: &mut GraphLayoutState,
    ) -> Result<Vec<GraphRow>> {
        let skip_arg = format!("--skip={skip}");
        let limit_arg = format!("-n{limit}");
        let format_arg = "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%ct%x1f%D%x1f%s%x1e";

        let mut args: Vec<String> = vec![
            "log".into(),
            "--topo-order".into(),
            skip_arg,
            limit_arg,
            format_arg.into(),
        ];

        if let Some(ref rev) = filter.rev {
            if !rev.trim().is_empty() {
                args.push(rev.clone());
            } else {
                args.push("--all".into());
            }
        } else {
            args.push("--all".into());
        }

        if let Some(ref author) = filter.author {
            if !author.trim().is_empty() {
                args.push(format!("--author={author}"));
            }
        }
        if let Some(ref q) = filter.message_query {
            if !q.trim().is_empty() {
                args.push(format!("--grep={q}"));
                args.push("-i".into());
            }
        }
        if let Some(ref since) = filter.since {
            if !since.trim().is_empty() {
                args.push(format!("--since={since}"));
            }
        }
        if let Some(ref until) = filter.until {
            if !until.trim().is_empty() {
                args.push(format!("--until={until}"));
            }
        }
        if let Some(ref path) = filter.path {
            if !path.trim().is_empty() {
                args.push("--follow".into());
                args.push("--".into());
                args.push(path.clone());
            }
        }

        let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let out = self.run(&arg_refs)?;
        if !out.success() {
            // Empty/unborn repo returns exit 128 ("does not have any commits yet")
            let err = out.stderr_string();
            if err.contains("does not have any commits") {
                return Ok(Vec::new());
            }
            anyhow::bail!("git log failed: {}", err.trim());
        }

        let mut rows = Vec::new();
        for record in out.stdout_string().split('\x1e') {
            let trimmed = record.trim();
            if trimmed.is_empty() {
                continue;
            }
            let fields: Vec<&str> = trimmed.split('\x1f').collect();
            if fields.len() < 8 {
                continue;
            }
            let parents = fields[2]
                .split_whitespace()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect();
            let refs = fields[6]
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect();
            let commit = CommitNode {
                oid: fields[0].to_string(),
                short_oid: fields[1].to_string(),
                parents,
                author_name: fields[3].to_string(),
                author_email: fields[4].to_string(),
                timestamp: fields[5].parse().unwrap_or(0),
                refs,
                subject: fields[7].to_string(),
            };
            rows.push(graph_state.push_commit(commit));
        }

        Ok(rows)
    }

    pub fn commit_details(&self, oid: &str) -> Result<CommitDetails> {
        let meta_raw = self.run_checked(&[
            "show",
            "--no-patch",
            "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%ct%x1f%D%x1f%s%x1f%b",
            oid,
        ])?;
        let fields: Vec<&str> = meta_raw.split('\x1f').collect();
        let commit = CommitNode {
            oid: fields.first().copied().unwrap_or(oid).trim().to_string(),
            short_oid: fields.get(1).copied().unwrap_or(oid).trim().to_string(),
            parents: fields
                .get(2)
                .copied()
                .unwrap_or("")
                .split_whitespace()
                .map(|s| s.to_string())
                .collect(),
            author_name: fields.get(3).copied().unwrap_or("").to_string(),
            author_email: fields.get(4).copied().unwrap_or("").to_string(),
            timestamp: fields.get(5).and_then(|s| s.parse().ok()).unwrap_or(0),
            refs: fields
                .get(6)
                .copied()
                .unwrap_or("")
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect(),
            subject: fields.get(7).copied().unwrap_or("").trim().to_string(),
        };
        let body = fields.get(8).copied().unwrap_or("").trim().to_string();

        let files_raw = self.run_checked(&[
            "diff-tree",
            "--no-commit-id",
            "--name-status",
            "-r",
            "--root",
            oid,
        ])?;
        let mut changed_files = Vec::new();
        for line in files_raw.lines() {
            let mut parts = line.splitn(2, '\t');
            if let (Some(st), Some(path)) = (parts.next(), parts.next()) {
                changed_files.push(CommitFileStat {
                    status: st.trim().to_string(),
                    path: path.trim().to_string(),
                });
            }
        }

        Ok(CommitDetails {
            commit,
            body,
            changed_files,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_layout_handles_merge_and_pagination_continuity() {
        let mut state = GraphLayoutState::new();
        let merge = CommitNode {
            oid: "m1".into(),
            short_oid: "m1".into(),
            parents: vec!["a1".into(), "b1".into()],
            author_name: "dev".into(),
            author_email: "dev@example.com".into(),
            timestamp: 3,
            subject: "Merge feature".into(),
            refs: vec!["HEAD -> main".into()],
        };
        let b1 = CommitNode {
            oid: "b1".into(),
            short_oid: "b1".into(),
            parents: vec!["root".into()],
            author_name: "dev".into(),
            author_email: "dev@example.com".into(),
            timestamp: 2,
            subject: "Feature commit".into(),
            refs: vec![],
        };
        let a1 = CommitNode {
            oid: "a1".into(),
            short_oid: "a1".into(),
            parents: vec!["root".into()],
            author_name: "dev".into(),
            author_email: "dev@example.com".into(),
            timestamp: 2,
            subject: "Main commit".into(),
            refs: vec![],
        };
        let root = CommitNode {
            oid: "root".into(),
            short_oid: "root".into(),
            parents: vec![],
            author_name: "dev".into(),
            author_email: "dev@example.com".into(),
            timestamp: 1,
            subject: "Initial".into(),
            refs: vec![],
        };

        let r0 = state.push_commit(merge);
        let r1 = state.push_commit(b1);
        let r2 = state.push_commit(a1);
        let r3 = state.push_commit(root);

        assert_eq!(r0.lane, 0);
        assert_eq!(r1.lane, 1);
        assert_eq!(r2.lane, 0);
        assert_eq!(r3.lane, 0);
        // Merge convergence edge from lane 1 -> 0 on root
        assert!(r3.edges.iter().any(|e| e.from_lane == 1 && e.to_lane == 0));
    }
}
