<p align="center">
  <img src="assets/handsdown-icon.svg" width="96" height="96" alt="HandsDown Icon" />
</p>

<h1 align="center">HandsDown</h1>

<p align="center">
  Lightweight, high-performance, native cross-platform developer workbench built with <strong>Rust + GPUI</strong> (<code>gpui-kit</code>).
</p>

HandsDown is designed as a fast, zero-global-index companion to local coding agents for code reading & editing, code review, Git workflows, and terminal operations.

## Design Principles

- **Native GPUI rendering** — No Electron, Tauri, WebView, or JS/CSS UI runtime.
- **No Global Index** — Zero workspace-wide full-text, symbol, or Git log index databases. Directory enumeration, ripgrep search, Tree-sitter highlighting, and Git CLI queries run on demand with bounded caches.
- **Modular Cargo Workspace** — Core domain, filesystem, search, terminal, and Git logic live in GPUI-free crates (`hd-core`, `hd-fs`, `hd-search`, `hd-terminal`, `hd-git`).
- **Windows + WSL First** — Unified `WorkspaceBackend` abstraction with Local and WSL backends, ConPTY + WSL terminal profiles, and `wslpath`-aware drag-and-drop path conversion.
- **Agent-Friendly External Change Tracking & Review** — Review Baseline snapshots, external change coalescing without overwriting unsaved edits, hunk-level review/revert, and copyable file:line references.

## Workspace Crates

| Crate | Purpose | GPUI Dependency |
|---|---|---|
| `hd-core` | Config (TOML), Workspace state, Backend trait (Local + WSL), Path conversion, Keybindings, Bounded caches | No |
| `hd-fs` | On-demand directory listing, `notify` watcher with event coalescing, atomic save & conflict detection, large-file mmap/chunk reader with sparse line index & tail follow | No |
| `hd-search` | Ripgrep-core (`grep-searcher` + `grep-regex` + `ignore`) streaming global search, replace preview/apply, and on-demand fuzzy file finder | No |
| `hd-terminal` | `alacritty_terminal` + `portable-pty` engine, Shell profile discovery (PowerShell, CMD, WSL, Bash/Zsh), reflow-preserving scrollback snapshots, OSC 7/133 shell integration | No |
| `hd-git` | System Git CLI wrapper, Local Changes, partial hunk/line stage/unstage, side-by-side & unified diff alignment, paginated Graph lane layout, Branch/Remote/Stash/Worktree/Blame/Reflog, Shelf/Changelist, Review Baseline | No |
| `hd-app` | Native GPUI + `gpui-kit` desktop workbench (`handsdown` binary) | Yes |

## Prerequisites

- Rust 1.85+ (verified with Rust 1.97.1, Edition 2024; `gpui-kit = "=0.11.0"` locked for stable Rust compatibility)
- Visual Studio 2022 C++ Build Tools + Windows 10/11 SDK on Windows
- Git CLI in `PATH`
- Optional: WSL2 distributions (verified against `Ubuntu-22.04`)

## Build & Run

```powershell
# Run all 33 workspace unit and integration tests
cargo test --workspace

# Run in debug mode (optionally pass a workspace folder)
cargo run -p hd-app -- C:\path\to\project

# Build optimized release binary
cargo build --release -p hd-app
.\target\release\handsdown.exe
```

## Verification Status

- `cargo test --workspace`: **33 passed, 0 failed** (`hd-core` 16, `hd-fs` 6, `hd-git` 5, `hd-search` 2, `hd-terminal` 4)
- Live Windows ConPTY spawn/echo/resize test: **passed**
- Live Windows WSL2 (`Ubuntu-22.04`) `uname` + `wslpath` integration test: **passed**
- Release binary (`target/release/handsdown.exe`, `76.45 MB`): **compiled, linked with precompiled DirectX HLSL shaders, and benchmarked** (`505 ms` cold window ready, `78.27 MB` idle working set, `~0%` idle CPU)

## License

Dual-licensed under Apache-2.0 OR MIT.
