pub mod branch;
pub mod cli;
pub mod diff;
pub mod graph;
pub mod review;
pub mod status;

pub use branch::{
    BlameLine, BranchInfo, ConflictBlock, ConflictChoice, LineHistoryEntry, RebaseAction,
    RebasePlanItem, ReflogEntry, ResetMode, StashEntry, SubmoduleInfo, WorktreeInfo,
    build_rebase_todo, parse_conflict_blocks, resolve_conflict_content,
};
pub use cli::{GitRepo, discover_workspace_repos};
pub use diff::{
    AlignedDiffRow, AlignedRowKind, DiffHunk, DiffLine, DiffLineKind, FileDiff, InlineSpan,
    align_hunk_side_by_side, collapse_unchanged_rows, compute_inline_spans, compute_text_diff,
    parse_unified_diff,
};
pub use graph::{
    CommitDetails, CommitFileStat, CommitNode, GraphEdge, GraphLayoutState, GraphRow, LogFilter,
};
pub use review::{
    Changelist, ReviewBaseline, ReviewComment, ReviewFileSummary, ReviewSession,
    ReviewedFileMarker, ShelfEntry, list_shelves, save_shelf,
};
pub use status::{ChangedFile, CommitResult, FileChangeKind, RepoStatus, parse_porcelain_v2_z};

#[cfg(test)]
mod integration_tests {
    use super::*;
    use std::fs;

    fn init_temp_repo() -> (tempfile::TempDir, GitRepo) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = GitRepo::open_local(tmp.path());
        repo.run_checked(&["init"]).unwrap();
        repo.run_checked(&["config", "user.name", "HandsDown Test"])
            .unwrap();
        repo.run_checked(&["config", "user.email", "test@handsdown.dev"])
            .unwrap();
        fs::write(tmp.path().join("lib.rs"), "line1\nline2\nline3\nline4\n").unwrap();
        repo.stage_files(&["lib.rs"]).unwrap();
        repo.commit("Initial commit", false, false).unwrap();
        (tmp, repo)
    }

    #[test]
    fn hunk_stage_unstage_commit_preserves_unstaged_edits_and_review_baseline() {
        let (tmp, repo) = init_temp_repo();

        // Capture Review Baseline before external Agent edits
        let mut review = ReviewSession::default();
        let baseline = ReviewSession::capture_baseline(&repo, "Before Agent").unwrap();
        review.set_baseline(baseline);

        // Agent edits two separated regions of lib.rs and creates an untracked file
        fs::write(
            tmp.path().join("lib.rs"),
            "line1_changed\nline2\nline3\nline4\nline5_added\n",
        )
        .unwrap();
        fs::write(tmp.path().join("notes.md"), "agent notes\n").unwrap();

        let status = repo.status().unwrap();
        assert_eq!(status.files.len(), 2);

        // Review session detects changes relative to baseline
        let files = review.compute_review_files(&repo).unwrap();
        assert_eq!(files.len(), 2);
        assert!(!files[0].is_reviewed);

        // Mark lib.rs reviewed
        review.mark_reviewed(&repo, "lib.rs", true);
        let files2 = review.compute_review_files(&repo).unwrap();
        assert!(files2.iter().find(|f| f.path == "lib.rs").unwrap().is_reviewed);

        // Agent modifies lib.rs again -> reviewed flag MUST auto-clear!
        fs::write(
            tmp.path().join("lib.rs"),
            "line1_changed_again\nline2\nline3\nline4\nline5_added\n",
        )
        .unwrap();
        let files3 = review.compute_review_files(&repo).unwrap();
        assert!(!files3.iter().find(|f| f.path == "lib.rs").unwrap().is_reviewed);

        // Stage ONLY line1 change via line-level patch, leaving line5_added unstaged!
        let diffs = repo.diff_working_tree(Some("lib.rs"), false).unwrap();
        assert_eq!(diffs.len(), 1);
        let hunk = &diffs[0].hunks[0];
        // Select only the first two changed lines (-line1, +line1_changed_again)
        let mut selected = Vec::new();
        for (i, l) in hunk.lines.iter().enumerate() {
            if l.content.contains("line1") {
                selected.push(i);
            }
        }
        let patch = hunk.to_patch("lib.rs", "lib.rs", Some(&selected), false);
        repo.stage_patch(&patch).unwrap();

        let st_after = repo.status().unwrap();
        let lib_st = st_after.files.iter().find(|f| f.path == "lib.rs").unwrap();
        assert!(lib_st.is_staged());
        assert!(lib_st.is_unstaged()); // line5_added is still unstaged!

        // Commit staged changes -> unstaged line5_added MUST remain untouched!
        repo.commit("Stage only line1", false, false).unwrap();
        let st_final = repo.status().unwrap();
        let lib_final = st_final.files.iter().find(|f| f.path == "lib.rs").unwrap();
        assert!(!lib_final.is_staged());
        assert!(lib_final.is_unstaged());
        assert!(fs::read_to_string(tmp.path().join("lib.rs"))
            .unwrap()
            .contains("line5_added"));

        // Verify paginated log + graph
        let mut gstate = GraphLayoutState::new();
        let page1 = repo
            .fetch_log_page(&LogFilter::default(), 0, 1, &mut gstate)
            .unwrap();
        let page2 = repo
            .fetch_log_page(&LogFilter::default(), 1, 1, &mut gstate)
            .unwrap();
        assert_eq!(page1.len(), 1);
        assert_eq!(page2.len(), 1);
        assert_eq!(page1[0].commit.subject, "Stage only line1");
        assert_eq!(page2[0].commit.subject, "Initial commit");

        // Verify commit file diff (including root commit) and diff_working_file_against_rev
        let root_oid = &page2[0].commit.oid;
        let root_diff = repo.diff_commit_file(root_oid, "lib.rs").unwrap();
        assert!(!root_diff.hunks.is_empty());

        repo.run_checked(&["tag", "v0.1.0"]).unwrap();
        let vs_tag = repo
            .diff_working_file_against_rev("v0.1.0", "lib.rs")
            .unwrap();
        assert!(!vs_tag.hunks.is_empty());
        let vs_root = repo
            .diff_working_file_against_rev(root_oid, "lib.rs")
            .unwrap();
        assert!(!vs_root.hunks.is_empty());

        // Directory / repo-level diff_working_path_against_rev & diff_commit_path
        let repo_vs_root = repo
            .diff_working_path_against_rev(root_oid, None)
            .unwrap();
        assert!(!repo_vs_root.is_empty());
        let commit_all = repo.diff_commit_path(root_oid, None).unwrap();
        assert!(!commit_all.is_empty());

        // Verify blame_file captures full_oid & line_content, and line_history (git log -L) tracks selection
        let blame = repo.blame_file("lib.rs").unwrap();
        assert_eq!(blame.len(), 5);
        assert_eq!(blame[0].line_content, "line1_changed_again");
        assert_eq!(blame[0].full_oid.len(), 40);
        assert!(!blame[0].is_uncommitted());
        assert!(blame[4].is_uncommitted()); // line5_added is unstaged!

        let lh = repo.line_history("lib.rs", 1, 1, 20).unwrap();
        assert_eq!(lh.len(), 2); // "Stage only line1" + "Initial commit"
        assert_eq!(lh[0].subject, "Stage only line1");
        assert!(!lh[0].diffs.is_empty());
        assert_eq!(lh[1].subject, "Initial commit");

        // Stage All & Unstage All
        repo.stage_all().unwrap();
        let st_all = repo.status().unwrap();
        assert!(!st_all.staged_files().is_empty());
        repo.unstage_all().unwrap();
        let st_none = repo.status().unwrap();
        assert!(st_none.staged_files().is_empty());

        // Stash push, list, show diff, apply, and drop
        repo.stash_push(Some("wip stash test"), true).unwrap();
        let stashes = repo.list_stashes().unwrap();
        assert_eq!(stashes.len(), 1);
        assert!(stashes[0].message.contains("wip stash test"));
        let stash_diffs = repo.stash_show_diff(&stashes[0].reference).unwrap();
        assert!(!stash_diffs.is_empty());
        repo.stash_apply(&stashes[0].reference, false).unwrap();
        repo.stash_drop(&stashes[0].reference).unwrap();
        assert!(repo.list_stashes().unwrap().is_empty());
    }
}
