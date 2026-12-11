use anyhow::{Result, bail};
use hd_core::{CommandOutput, LocalBackend, WorkspaceBackend};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone)]
pub struct GitRepo {
    root: PathBuf,
    git_binary: String,
    backend: Arc<dyn WorkspaceBackend>,
}

impl std::fmt::Debug for GitRepo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitRepo")
            .field("root", &self.root)
            .field("git_binary", &self.git_binary)
            .field("env", self.backend.env())
            .finish()
    }
}

impl GitRepo {
    pub fn open_local(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            git_binary: "git".to_string(),
            backend: Arc::new(LocalBackend::new()),
        }
    }

    pub fn with_backend(
        root: impl Into<PathBuf>,
        git_binary: impl Into<String>,
        backend: Arc<dyn WorkspaceBackend>,
    ) -> Self {
        Self {
            root: root.into(),
            git_binary: git_binary.into(),
            backend,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn backend(&self) -> &dyn WorkspaceBackend {
        self.backend.as_ref()
    }

    pub fn run(&self, args: &[&str]) -> Result<CommandOutput> {
        self.run_with_stdin(args, None)
    }

    pub fn run_with_stdin(&self, args: &[&str], stdin: Option<&[u8]>) -> Result<CommandOutput> {
        let mut full_args = Vec::with_capacity(args.len() + 3);
        if is_read_only_git_cmd(args) {
            full_args.push("--no-optional-locks");
        }
        full_args.push("-c");
        full_args.push("core.quotepath=false");
        full_args.extend_from_slice(args);
        self.backend
            .run_command(&self.git_binary, &full_args, Some(&self.root), stdin)
    }

    pub fn run_checked(&self, args: &[&str]) -> Result<String> {
        let out = self.run(args)?;
        if !out.success() {
            bail!(
                "git {} failed (exit {}): {}",
                args.join(" "),
                out.exit_code,
                out.stderr_string().trim()
            );
        }
        Ok(out.stdout_string())
    }

    pub fn is_valid_repo(&self) -> bool {
        self.run(&["rev-parse", "--is-inside-work-tree"])
            .map(|o| o.success() && o.stdout_string().trim() == "true")
            .unwrap_or(false)
    }

    pub fn toplevel(&self) -> Result<PathBuf> {
        let out = self.run_checked(&["rev-parse", "--show-toplevel"])?;
        Ok(PathBuf::from(out.trim()))
    }
}

/// Discovers Git repositories across workspace roots without deep recursive scanning
/// (checks each root itself and immediate child directories).
pub fn discover_workspace_repos(
    roots: &[PathBuf],
    git_binary: &str,
    backend: Arc<dyn WorkspaceBackend>,
) -> Vec<GitRepo> {
    let mut found = Vec::new();
    let mut seen = Vec::new();

    for root in roots {
        let candidate = GitRepo::with_backend(root.clone(), git_binary, Arc::clone(&backend));
        if candidate.is_valid_repo() {
            if let Ok(top) = candidate.toplevel() {
                if !seen.contains(&top) {
                    seen.push(top.clone());
                    found.push(GitRepo::with_backend(top, git_binary, Arc::clone(&backend)));
                }
            }
            continue;
        }
        if let Ok(entries) = backend.read_dir(root) {
            for entry in entries.into_iter().filter(|e| e.is_dir) {
                if entry.name.starts_with('.') {
                    continue;
                }
                let sub = GitRepo::with_backend(entry.path.clone(), git_binary, Arc::clone(&backend));
                if sub.is_valid_repo() {
                    if let Ok(top) = sub.toplevel() {
                        if !seen.contains(&top) {
                            seen.push(top.clone());
                            found.push(GitRepo::with_backend(top, git_binary, Arc::clone(&backend)));
                        }
                    }
                }
            }
        }
    }

    found
}

/// Returns true for read-only Git subcommands where `--no-optional-locks` should be passed
/// so background status/log/diff refreshes never create `.git/index.lock` or trigger watcher loops.
fn is_read_only_git_cmd(args: &[&str]) -> bool {
    let Some(cmd) = args.first().copied() else {
        return false;
    };
    match cmd {
        "status" | "diff" | "log" | "show" | "blame" | "rev-parse" | "reflog" | "ls-files"
        | "for-each-ref" | "cat-file" | "merge-base" => true,
        "stash" => matches!(args.get(1).copied(), Some("list" | "show")),
        "worktree" => matches!(args.get(1).copied(), Some("list")),
        "submodule" => matches!(args.get(1).copied(), Some("status")),
        "branch" => !args.iter().any(|a| {
            matches!(
                *a,
                "-d" | "-D" | "-m" | "-M" | "-c" | "-C" | "--delete" | "--move" | "--set-upstream-to"
            )
        }),
        "tag" => args.len() == 1 || args.iter().any(|a| *a == "-l" || *a == "--list"),
        _ => false,
    }
}
