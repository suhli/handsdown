# HandsDown Roadmap

## Phase 0: Technical Verification — Completed
- [x] Audited toolchain (`rustc 1.97.1`, `git 2.42`, WSL2 `Ubuntu-22.04`), crate versions, and licenses
- [x] Verified `gpui-kit` compatibility on Windows stable Rust: locked `gpui-kit = "=0.11.0"` (`gpui-pre 0.3.14`) after finding `0.12.0`/`0.13.0` depend on unstable `std::mem::DropGuard` and `str::trim_prefix`
- [x] Verified full Debug & Release linking of `handsdown.exe` (GPUI + D3D11 + DirectWrite + DirectX HLSL precompiled shaders + 30+ Tree-sitter languages)
- [x] Verified `alacritty_terminal 0.26` + `portable-pty 0.9` Windows ConPTY live spawn, echo, resize, reflow, CJK width, and high-throughput bursts
- [x] Verified live WSL2 `Ubuntu-22.04` execution (`uname`, `wslpath -a -u`) via `WslBackend`
- [x] Verified side-by-side Diff alignment with inline word highlights and large-file sparse line indexing

## Phase 1: Core Workbench — Completed
- [x] TOML configuration (`AppConfig`) & Workspace registry (1 Directory or 1 Terminal = 1 Workspace, native OS Explorer folder picker, logical nested Workspace Groups & Sub-Groups, right-click menu to Open in Terminal / View Git Info / Group / Remove, optional Settings toggle to separate Directory vs Terminal Workspaces, recent/favorites)
- [x] Native GPUI window, Dark/Light/System theme switching, icon-only Activity Bar with hover tooltips, Status Bar, Dockable Panels (`DockArea` + `DockSkin`)
- [x] On-demand File Tree (`read_dir` depth=1 + bounded LRU cache) with `notify` watcher event coalescing
- [x] Multi-tab Code Editor (`gpui-kit` Editor) with Tree-sitter highlighting, line numbers, folding, built-in search, safe atomic save, external modification conflict banner, auto-reload for clean buffers, copy `path:line:col`, and external Formatter runner
- [x] Quick Open (`Ctrl+P` on-demand `nucleo-matcher`), Command Palette (`Ctrl+Shift+P`), Ripgrep Global Search with Workspace Scope selector (defaulting to active Editor file's Workspace, with dropdown for All Workspaces or any specific Workspace) and Replace Preview & Apply
- [x] Quick Commands & Settings Panel (Theme, Editor, Terminal, Git, Keybindings search/conflict detection/reset, Performance Diagnostics)

## Phase 2: Terminal & WSL Backend — Completed
- [x] Native GPU Canvas Terminal renderer (`window.paint_quad` + grid-aligned text painting with auto-discovered Nerd Font/Powerline/Emoji/CJK font fallbacks, ANSI 16 / 256 / TrueColor, bold/italic/underline/strikeout/inverse, Block/Beam/Underline cursor, draggable right-edge scrollbar & `↓ Bottom` pill, double-click word / triple-click line selection, right-click floating context menu)
- [x] Full TUI keyboard & SGR 1006 / X10 mouse reporting (`F1–F12`, `DECCKM` Application Cursor Keys, modified arrow/nav keys, `Shift+PgUp/PgDn/Home/End` scrollback, mouse click/drag/wheel forwarding for `vim`/`htop`/`tmux`, `Shift` bypass for local selection, and alternate-screen mouse wheel scrolling)
- [x] Hyperlinks (`Ctrl+Click` OSC 8 hyperlinks, auto-detected `http(s)://` URLs, and compiler/stacktrace `file:line[:col]` / `file(line,col)` paths opening directly in the Editor)
- [x] Live Scrollback Search with canvas match highlighting, active-match orange highlight, `Aa` case toggle, `▲/▼` navigation, and auto-scroll to match
- [x] Dynamic pixel-to-cell auto-reflow on window/dock/split resize (updates both PTY and `alacritty_terminal::Term`)
- [x] Native OS file drag-and-drop (`ExternalPaths`) & Explorer-to-Terminal path insertion with `wslpath`, custom automount, cross-distro mismatch error notice, and shell quoting (never auto-executes)
- [x] Native CJK IME support (`EntityInputHandler` + `ElementInputHandler` + underlined preedit overlay at cursor + exact cursor candidate bounds)
- [x] Multi-tab (with inline tab rename) & Horizontal/Vertical Split panes
- [x] Shell Profile auto-discovery (PowerShell 7, Windows PowerShell, CMD, async WSL distros)
- [x] Context-aware shortcuts (`Ctrl+C` smart copy/SIGINT, `Ctrl+V` Bracketed Paste, `Ctrl+Shift+C` force copy, `Ctrl+Shift+K` Clear Buffer)
- [x] Independent operations: Clear Screen, Clear Buffer (screen + scrollback + saved snapshot without killing shell), Reset Terminal, Restart Shell, Search Scrollback
- [x] Reflow-preserving history snapshots (logical lines + ANSI styles + OSC 7 / OSC 9;9 CWD, auto-saved on exit)
- [x] Unified `WorkspaceBackend` (Local + WSL)

## Phase 3: Git Workbench — Completed
- [x] Local Changes (Staged / Unstaged / Untracked) via `git status --porcelain=v2 --branch -z`
- [x] File-level, Hunk-level, AND interactive Line-level Stage / Unstage / Revert
- [x] Side-by-Side & Unified Diff Viewer with inline word-level highlights and collapsed unchanged context
- [x] Single-File History & Git Blame viewer inside Diff pane
- [x] Commit panel (Message, Amend, Commit, Commit & Push, Hook output/error reporting)
- [x] Paginated Git Log & Native GPUI Canvas Graph (3-column IDEA layout: Branches/Tags, Commit Graph with Load More & filtering, Commit Details & Changed Files, Checkout, Create/Delete Branch, Fetch/Pull/Push, Cherry-pick, Revert, Reset `--hard` with explicit confirmation)
- [x] Destructive action confirmation bar (`confirm_destructive`) guarding Revert File, Reset `--hard`, and Force Delete Branch
- [x] Worktrees, Submodules, and Reflog viewer

## Phase 4: Advanced Git & Agent Review — Completed
- [x] Non-destructive Review Baseline snapshot (captures HEAD + working tree without mutating Git branches/index)
- [x] Review Workflow (per-file reviewed state auto-clears on re-edit, +/- stats, review comments, Copy Feedback for Agent, jump to Commit)
- [x] Changelist manager (create custom changelists, filter & assign changed files)
- [x] Stash list/push/pop & HandsDown Shelf (independent of Git Stash)
- [x] Interactive Rebase planner (`pick` / `squash` / `fixup` / `drop`, reorder commits, generate & copy `git-rebase-todo`)
- [x] 3-Pane Merge Conflict Resolver (**Ours | Result | Theirs** with `Accept Ours` / `Accept Both` / `Accept Theirs` / `Save & Mark Resolved`)

## Phase 5: Polish & Performance — Completed (Windows Release Verified)
- [x] Dedicated Large File Mode (`LargeFileReader`: chunked IO, lazy sparse line-offset index, giant single-line clamping, chunked search, Tail Follow with truncation/rotation handling)
- [x] External Formatter integration (`rustfmt`, `prettier`, `ruff`, `gofmt`, `clang-format`, `shfmt`) preserving undo and protecting source files on failure
- [x] On-demand Symbol Outline panel in Editor (zero global symbol index; Rust, TS/JS, Python, Go, C/C++/Java, Markdown, TOML)
- [x] On-demand Performance Diagnostics readout (startup ms, dir cache hits/misses, watcher batches, open editors, active terminals)
- [x] Deferred post-first-frame ConPTY initialization + adaptive-backoff (16ms→250ms) background ticker
- [x] Release build (`target/release/handsdown.exe`) verified and benchmarked on Windows 11
- [x] Interactive UI polish pass: VS Code-style Source Control sidebar (Stage/Commit/Stash list), cascading floating context submenus, virtualized Git Blame tab, IDEA-style Editor right-click Selection History (`git log -L`), bidirectional Diff/Blame/Large-File scrolling with native Scrollbars, and `h_resizable` inner split panes
- [ ] macOS & Linux CI build/packaging and cross-platform verification

## Measured Release Benchmarks (Windows 11 x64, Empty Workspace)

| Metric | Target | Measured (Release) | Notes |
|---|---|---|---|
| Release Binary Size | — | `76.45 MB` | Includes 30+ Tree-sitter grammars + precompiled HLSL shaders + D3D11 + alacritty_terminal |
| Empty Workspace Cold Start (window ready) | `<500 ms` | `505 ms` | Down from 697 ms after deferring ConPTY spawn past first frame |
| Idle Working Set Memory | `<100 MB` | `78.27 MB` | Private memory `81.91 MB`, well under 100 MB target |
| Idle CPU | `~0%` | `1.56%` (31ms / 2s, 2 Windows timer ticks) | Adaptive backoff 16ms → 250ms when terminal & watcher idle |

## Known Issues & Follow-ups
- On Windows, Release builds invoke Windows SDK `fxc.exe` inside `gpui-pre-windows/build.rs` to precompile HLSL shaders and require MSVC Build Tools + Windows 10/11 SDK in the environment.
- Interactive Rebase currently generates and copies the `git-rebase-todo` plan safely; direct non-interactive `GIT_SEQUENCE_EDITOR` execution and custom commit message reword dialogs can be added in a follow-up pass.
- macOS and Linux runtime testing has not been performed yet on this Windows host.
