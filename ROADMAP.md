# HandsDown Roadmap

## Phase 0: Technical Verification — Completed
- [x] Audited toolchain (`rustc 1.97.1`, `git 2.42`, WSL2 `Ubuntu-22.04`), crate versions, and licenses
- [x] Verified `gpui-kit` compatibility on Windows stable Rust: locked `gpui-kit = "=0.11.0"` (`gpui-pre 0.3.14`) after finding `0.12.0`/`0.13.0` depend on unstable `std::mem::DropGuard` and `str::trim_prefix`
- [x] Verified full native linking of `handsdown.exe` (GPUI + D3D11 + DirectWrite + 30+ Tree-sitter languages)
- [x] Verified `alacritty_terminal 0.26` + `portable-pty 0.9` Windows ConPTY live spawn, echo, resize, reflow, CJK width, and high-throughput bursts
- [x] Verified live WSL2 `Ubuntu-22.04` execution (`uname`, `wslpath -a -u`) via `WslBackend`
- [x] Verified side-by-side Diff alignment with inline word highlights and large-file sparse line indexing

## Phase 1: Core Workbench — Completed (MVP Ready)
- [x] TOML configuration (`AppConfig`) & Workspace registry (multi-root & pure terminal-only workspaces, recent/favorites)
- [x] Native GPUI window, Dark/Light/System theme switching, Activity Bar, Status Bar, Dockable Panels (`DockArea` + `DockSkin`)
- [x] On-demand File Tree (`read_dir` depth=1 + bounded LRU cache) with `notify` watcher event coalescing
- [x] Multi-tab Code Editor (`gpui-kit` Editor) with Tree-sitter highlighting, line numbers, folding, built-in search, safe atomic save, external modification conflict banner, auto-reload for clean buffers, copy `path:line:col`, and external Formatter runner
- [x] Quick Open (`Ctrl+P` on-demand `nucleo-matcher`), Command Palette (`Ctrl+Shift+P`), Ripgrep Global Search with Replace Preview & Apply
- [x] Quick Commands & Settings Panel (Theme, Editor, Terminal, Git, Keybindings search/conflict detection/reset, Performance Diagnostics)

## Phase 2: Terminal & WSL Backend — Completed (Core Ready)
- [x] Native GPUI Terminal renderer (ANSI 16 / 256 / TrueColor, bold/italic/underline/inverse, cursor, wheel scrollback, mouse text selection, Unicode/CJK)
- [x] Multi-tab & Horizontal/Vertical Split panes
- [x] Shell Profile auto-discovery (PowerShell 7, Windows PowerShell, CMD, async WSL distros)
- [x] Context-aware shortcuts (`Ctrl+C` smart copy/SIGINT, `Ctrl+V` Bracketed Paste, `Ctrl+Shift+C` force copy, `Ctrl+Shift+K` Clear Buffer)
- [x] Independent operations: Clear Buffer (clears screen + scrollback + snapshot without killing shell), Reset Terminal, Restart Shell, Search Scrollback
- [x] Reflow-preserving history snapshots (logical lines + ANSI styles + OSC 7 / OSC 9;9 CWD, auto-saved on exit)
- [x] Explorer-to-Terminal path conversion (`wslpath` + custom automount + WSL UNC cross-distro error detection + shell quoting)
- [x] Unified `WorkspaceBackend` (Local + WSL)
- [ ] System file manager OS drag-and-drop hook & glyph-atlas canvas fast path for extreme (>50MB/s) terminal throughput
- [ ] Full CJK IME composition preedit overlay directly inside the terminal canvas

## Phase 3: Git Workbench — Completed (Core Ready)
- [x] Local Changes (Staged / Unstaged / Untracked) via `git status --porcelain=v2 --branch -z`
- [x] File-level & Hunk-level Stage, Unstage, and Revert (plus line-level patch generator in `hd-git`)
- [x] Side-by-Side & Unified Diff Viewer with inline word-level highlights and collapsed unchanged context
- [x] Commit panel (Message, Amend, Commit, Commit & Push, Hook error/output reporting)
- [x] Paginated Git Log & Native GPUI Canvas Graph (3-column IDEA layout: Branches/Tags, Commit Graph with Load More & filtering, Commit Details & Changed Files, Checkout, Create Branch, Fetch/Pull/Push, Cherry-pick, Revert)
- [ ] Line-level interactive checkbox selection in Diff Viewer UI, File History panel, Blame gutter overlay, and Reflog/Worktree/Submodule UI views (backend CLI methods already implemented in `hd-git`)

## Phase 4: Advanced Git & Agent Review — Partially Completed
- [x] Non-destructive Review Baseline snapshot (captures HEAD + working tree without mutating Git branches/index)
- [x] Review Workflow (per-file reviewed state auto-clears on re-edit, +/- stats, review comments, Copy Feedback for Agent, jump to Commit)
- [x] Stash list/push/pop & HandsDown Shelf (independent of Git Stash)
- [ ] Changelist UI grouping, Interactive Rebase planner UI, and 3-pane Merge Conflict Resolver UI (`parse_conflict_blocks` already implemented in `hd-git`)

## Phase 5: Polish & Performance — In Progress
- [x] Dedicated Large File Mode (`LargeFileReader`: chunked IO, lazy sparse line-offset index, giant single-line clamping, chunked search, Tail Follow with truncation/rotation handling)
- [x] External Formatter integration (`rustfmt`, `prettier`, `ruff`, `gofmt`, `clang-format`, `shfmt`) preserving undo and protecting source files on failure
- [x] On-demand Performance Diagnostics readout (startup ms, dir cache hits/misses, watcher batches, open editors, active terminals)
- [ ] On-demand Tree-sitter Symbol Outline panel
- [ ] Release build profiling (`<500ms` cold start, `<100MB` idle RAM, `~0%` idle CPU) and macOS / Linux CI packaging

## Known Issues & Notes
- On Windows, compiling with `cargo` requires MSVC Build Tools (`link.exe` / Windows SDK) in the environment (or running from a Visual Studio Developer Prompt).
- Terminal pane sizing currently initializes to default 100x26 (60x20 on split) and calls `TerminalSession::resize` programmatically; dynamic ResizeObserver-style pixel-to-cell auto-reflow on GPUI layout bounds change is queued next.
- Release build (`cargo build --release -p hd-app`) has not been timed yet; debug build (`target/debug/handsdown.exe`) and all 25 unit/integration tests pass cleanly.
