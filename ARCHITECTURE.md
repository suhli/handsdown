# HandsDown Architecture

## 1. Crate Dependency Graph

```
                    ┌──────────┐
                    │  hd-app  │  (GPUI + gpui-kit UI shell, Dock, Editor, Terminal Canvas, Git Views)
                    └────┬─────┘
        ┌───────────┬────┴────┬────────────┐
        ▼           ▼         ▼            ▼
  ┌──────────┐ ┌─────────┐ ┌─────────────┐ ┌────────┐
  │  hd-fs   │ │hd-search│ │ hd-terminal │ │ hd-git │
  └────┬─────┘ └────┬────┘ └──────┬──────┘ └───┬────┘
       └────────────┴──────┬──────┴────────────┘
                           ▼
                     ┌───────────┐
                     │  hd-core  │  (Config, Workspace, Backend, PathConv, BoundedCache)
                     └───────────┘
```

All business logic crates (`hd-core`, `hd-fs`, `hd-search`, `hd-terminal`, `hd-git`) have **zero dependency on GPUI**. This enforces clean separation of concerns, fast headless unit/integration testing, and straightforward reuse across platforms and future remote helpers.

## 2. Locked Technology Stack & License Audit

| Module | Crate / Tool | Version | License | Notes |
|---|---|---|---|---|
| UI Framework & Components | `gpui-kit` (`gpui-pre 0.3.14` + `gpui-base 0.11.0` + `gpui-component 0.11.0` + `gpui-kit-assets 0.11.0`) | `=0.11.0` | Apache-2.0 | Locked to `0.11.0` after Phase 0 verification: `0.12.0`/`0.13.0` (`gpui-pre 0.3.15/0.3.16`) rely on unstable `DropGuard` / `trim_prefix` on Rust 1.97.1–1.99.1; `0.11.0` builds cleanly on default stable Rust with zero patches and includes Tree-sitter Code Editor + DockArea + DockSkin + Theme |
| Terminal Emulation | `alacritty_terminal` | `0.26.x` | Apache-2.0 | Full VT/ANSI/TrueColor/AlternateScreen/Reflow state machine |
| PTY | `portable-pty` | `0.9.x` | MIT | Windows ConPTY + Unix PTY |
| Global Search & Ignore | `grep-searcher`, `grep-regex`, `ignore` | `0.1.x` / `0.4.x` | Unlicense OR MIT | Ripgrep core crates; works without external `rg`, uses WSL `rg` when targeting WSL |
| Fuzzy Matching | `nucleo-matcher` | `0.3.x` | MPL-2.0 | Fast on-demand Quick Open fuzzy matcher (no persistent index) |
| File Watching | `notify` | `8.x` | CC0-1.0 / Artistic-2.0 | Wrapped with bounded event coalescing and debounce |
| Diff Algorithm | `similar` | `2.x` | Apache-2.0 | Line-level & inline word/char diff alignment |
| Large File IO | `memmap2`, `encoding_rs` | `0.9.x` / `0.8.x` | MIT / Apache-2.0 / BSD-3-Clause | Chunked/mmap reading + sparse line offset index |
| Configuration | `toml`, `serde`, `serde_json` | `0.8` / `1.x` | MIT OR Apache-2.0 | Human-editable TOML config + JSON state snapshots |
| Git | System `git` CLI | Runtime | GPL-2.0 (external CLI) | Full compatibility with user SSH, GPG, Hooks, LFS, Credential Helpers, Worktrees |

## 3. Core Architectural Constraints

### 3.1 Zero Global Index Architecture
- **Startup**: Main window initializes immediately with empty/cached UI state; never blocks on Git, WSL, or filesystem scanning.
- **File Tree**: Enumerates only expanded directories on demand (`read_dir` depth = 1).
- **Quick Open**: Streams paths via `ignore::WalkBuilder` with a bounded cap and short-lived in-memory cache invalidated on directory change.
- **Global Search**: Streams ripgrep matches with atomic `CancellationToken`, batch delivery, and result cap.
- **Git Graph**: Paginates `git log --skip=N -n PAGE_SIZE --parents` and maintains incremental lane state across pages without indexing the repository.
- **Large Files**: Files exceeding the configurable threshold (default 10 MB) open in dedicated Large File Mode using chunked/mmap reads and an on-demand sparse line-offset index (indexing every N lines with bounded memory).

### 3.2 Workspace Backend Abstraction (`hd-core::backend`)
`WorkspaceBackend` unifies Local and WSL environments (and reserves space for future SSH backends):
- Path conversion (`windows_to_wsl`, `wsl_to_windows`, `wsl_unc_to_linux`, shell quoting, `wslpath` fallback)
- Command execution (`Local` direct spawn vs `Wsl { distro }` via `wsl.exe -d <distro> --cd <dir> -- <cmd>`)
- File read/write, directory enumeration, search, Git execution, and Formatter invocation

### 3.3 Terminal Engine & Reflow-Preserving Snapshots (`hd-terminal`)
- Wraps `alacritty_terminal::Term` + `portable-pty` reader thread with backpressure/coalesced redraw signals so high-throughput output never starves the UI thread.
- **Snapshot Format**: Serializes logical lines (joining cells marked `WRAPLINE` into logical lines with run-length encoded ANSI/TrueColor style spans), NOT fixed-width plain text. On restore or resize, logical lines reflow cleanly to the new column width.
- **Shell Integration**: Tracks working directory via OSC 7 and command boundaries via OSC 133 without persisting raw stdin (avoiding password leakage).

### 3.4 External Change Tracking & Review Baseline (`hd-fs` + `hd-git`)
- `hd-fs::watcher` coalesces rapid filesystem events (e.g., an external coding agent editing dozens of files) into deduplicated batches within a configurable debounce window (default 150ms).
- Safe save checks file mtime + content hash before writing; external edits never silently overwrite dirty editor buffers.
- `hd-git::review` creates an isolated Review Baseline under HandsDown's app state directory (recording `HEAD`, staged/unstaged patch snapshots, and untracked file digests) without modifying the user's Git index, branches, or reflog.

### 3.5 UI-Thread Isolation, Virtualization & Performance Logging (`hd-app::perf_log`)
- **Strict UI vs Background Threading**: All subprocess invocations (`git`, `rg`, `wsl.exe`), filesystem enumeration (`read_dir`), `notify` watcher setup/teardown, and workspace registry disk persistence execute on `cx.background_executor()` with generation/epoch guards to discard stale in-flight completions.
- **Virtualized Git Graph**: `GitPanel`'s Log/Graph list uses GPUI's native `uniform_list` so only visible rows are laid out and painted, using GPU quads (`paint_quad`) for straight vertical lanes and `PathBuilder` only for diagonal merge/branch edges.
- **Performance Logging**: Structured logs with thread IDs and millisecond timings are written to `%LOCALAPPDATA%\handsdown\logs\handsdown.log` (5 MiB bounded rotation on startup). Any UI-thread `PerfSpan::ui` exceeding `16 ms` automatically emits a `WARN [perf.ui] SLOW UI-THREAD OP` entry.
