use crate::snapshot::{
    CellStyle, LogicalLine, StyledSpan, TermColor, TerminalSnapshot, delete_snapshot,
    logical_lines_to_ansi_replay,
};
use alacritty_terminal::Term;
use alacritty_terminal::event::{Event as AlacrittyEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config as TermConfig, TermMode};
use alacritty_terminal::vte::ansi::{self, ClearMode, Color, CursorShape, Handler, NamedColor};
use anyhow::{Context, Result};
use chrono::Utc;
use hd_core::{ShellKind, TerminalProfile};
use parking_lot::Mutex;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone, Copy)]
pub struct GridSize {
    pub cols: usize,
    pub rows: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Debug, Clone)]
pub struct RenderCell {
    pub col: usize,
    pub c: char,
    pub fg: TermColor,
    pub bg: TermColor,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub strikeout: bool,
    pub wide: bool,
    pub wide_spacer: bool,
    pub selected: bool,
    pub hyperlink_uri: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermSelectionKind {
    Simple,
    Semantic,
    Lines,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermMouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermMouseAction {
    Press,
    Release,
    Drag,
    Move,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TermModifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TerminalModes {
    pub app_cursor: bool,
    pub alt_screen: bool,
    pub alt_scroll: bool,
    pub bracketed_paste: bool,
    pub mouse_reporting: bool,
    pub mouse_drag: bool,
    pub mouse_motion: bool,
    pub sgr_mouse: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectedLinkTarget {
    Url(String),
    FilePath {
        path: String,
        line: Option<usize>,
        col: Option<usize>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedTerminalLink {
    pub start_col: usize,
    pub end_col: usize,
    pub target: DetectedLinkTarget,
    pub display: String,
}

#[derive(Debug, Clone)]
pub struct TerminalFrame {
    pub cols: usize,
    pub rows: usize,
    pub lines: Vec<Vec<RenderCell>>,
    pub cursor_col: usize,
    pub cursor_row: usize,
    pub cursor_visible: bool,
    pub cursor_shape: CursorShape,
    pub display_offset: usize,
    pub history_size: usize,
    pub alt_screen: bool,
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    pub mouse_reporting: bool,
    pub title: String,
    pub current_cwd: Option<String>,
    pub exited: bool,
}

#[derive(Debug, Clone)]
pub struct TerminalSearchHit {
    pub history_line: i32,
    pub col_start: usize,
    pub col_end: usize,
    pub line_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearBufferAction {
    /// Alternate screen (TUI such as vim/htop/tmux): cleared scrollback & snapshot only, left TUI screen intact.
    AltScreenScrollbackOnly,
    /// PowerShell/Pwsh (PSReadLine) or POSIX/WSL shell (Bash/Zsh/Fish): cleared buffer + sent Ctrl+L (`\x0c`) for clean prompt redraw at row 0.
    ShellCtrlLRedraw,
    /// Windows CMD at an idle prompt: cleared buffer + ran `cls` so ConPTY resets cursor to `(0, 0)` with a fresh prompt.
    CmdClsRedraw,
    /// Windows CMD with a busy foreground command or partial input: cleared scrollback + lines above cursor without interrupting input/process.
    CmdPreservedActiveLine,
    /// Headless or exited terminal: cleared local grid, scrollback, and snapshot.
    LocalGridOnly,
}

#[derive(Debug, Default)]
struct SessionEvents {
    title: Mutex<Option<String>>,
    cwd: Mutex<Option<String>>,
    commands: Mutex<Vec<String>>,
    dirty_gen: AtomicU64,
    exited: AtomicBool,
    /// Short window after Clear Buffer during which any blank lines pushed into scrollback
    /// by shell/ConPTY `ED 2` (`\x1b[2J`) redraw sequences are automatically purged.
    purge_scrollback_until: Mutex<Option<Instant>>,
}

#[derive(Clone)]
struct ProxyListener {
    events: Arc<SessionEvents>,
    pty_writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
}

impl EventListener for ProxyListener {
    fn send_event(&self, event: AlacrittyEvent) {
        match event {
            AlacrittyEvent::Title(t) => {
                *self.events.title.lock() = Some(t);
                self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
            }
            AlacrittyEvent::ResetTitle => {
                *self.events.title.lock() = None;
                self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
            }
            AlacrittyEvent::PtyWrite(data) => {
                if let Some(writer) = self.pty_writer.lock().as_mut() {
                    let _ = writer.write_all(data.as_bytes());
                    let _ = writer.flush();
                }
            }
            AlacrittyEvent::Wakeup => {
                self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
            }
            AlacrittyEvent::Exit => {
                self.events.exited.store(true, Ordering::Relaxed);
                self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

pub struct TerminalSession {
    pub id: String,
    pub profile: TerminalProfile,
    term: Arc<Mutex<Term<ProxyListener>>>,
    events: Arc<SessionEvents>,
    pty_master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    pty_writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    size: Mutex<GridSize>,
    scrollback_limit: usize,
    restored_from_snapshot: bool,
}

impl TerminalSession {
    /// Creates an in-memory terminal emulator without spawning a PTY (for headless testing & reflow checks).
    pub fn new_headless(profile: TerminalProfile, cols: usize, rows: usize, scrollback: usize) -> Self {
        let events = Arc::new(SessionEvents::default());
        let pty_writer = Arc::new(Mutex::new(None));
        let listener = ProxyListener {
            events: Arc::clone(&events),
            pty_writer: Arc::clone(&pty_writer),
        };
        let cfg = TermConfig {
            scrolling_history: scrollback,
            ..Default::default()
        };
        let size = GridSize {
            cols: cols.max(2),
            rows: rows.max(1),
        };
        let term = Term::new(cfg, &size, listener);

        Self {
            id: Uuid::new_v4().to_string(),
            profile,
            term: Arc::new(Mutex::new(term)),
            events,
            pty_master: Mutex::new(None),
            pty_writer,
            size: Mutex::new(size),
            scrollback_limit: scrollback,
            restored_from_snapshot: false,
        }
    }

    /// Spawns a live PTY session (ConPTY on Windows, PTY on Unix, WSL via `wsl.exe`)
    /// and optionally replays a reflow-preserving historical snapshot cleanly separated from the new shell.
    pub fn spawn(
        profile: TerminalProfile,
        cwd: Option<&str>,
        cols: usize,
        rows: usize,
        scrollback: usize,
        restored: Option<&TerminalSnapshot>,
    ) -> Result<Self> {
        let mut session = Self::new_headless(profile.clone(), cols, rows, scrollback);

        if let Some(snap) = restored {
            session.id = snap.id.clone();
            session.restored_from_snapshot = true;
            if let Some(ref saved_cwd) = snap.last_cwd {
                *session.events.cwd.lock() = Some(saved_cwd.clone());
            }
            if !snap.command_history.is_empty() {
                *session.events.commands.lock() = snap.command_history.clone();
            }
            if !snap.logical_lines.is_empty() {
                let mut replay = logical_lines_to_ansi_replay(&snap.logical_lines);
                replay.extend_from_slice(
                    b"\r\n\x1b[2m--- Restored history snapshot (new shell session started) ---\x1b[0m\r\n",
                );
                session.feed_bytes(&replay);
            }
        }

        let effective_cwd = cwd
            .map(|s| s.to_string())
            .or_else(|| session.events.cwd.lock().clone())
            .or_else(|| profile.initial_cwd.clone());

        session.start_pty(effective_cwd.as_deref())?;
        Ok(session)
    }

    fn start_pty(&self, cwd: Option<&str>) -> Result<()> {
        let pty_system = native_pty_system();
        let sz = *self.size.lock();
        let pair = pty_system
            .openpty(PtySize {
                rows: sz.rows as u16,
                cols: sz.cols as u16,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("failed to open PTY pair")?;

        let mut cmd = CommandBuilder::new(&self.profile.program);
        for arg in &self.profile.args {
            cmd.arg(arg);
        }
        if let Some(dir) = cwd {
            if !dir.is_empty() {
                match &self.profile.kind {
                    hd_core::ShellKind::Wsl { .. } => {
                        // Pass `--cd` before distro shell startup
                        if dir.starts_with('/') {
                            cmd.arg("--cd");
                            cmd.arg(dir);
                        } else if Path::new(dir).exists() {
                            cmd.cwd(dir);
                        }
                    }
                    _ => {
                        if Path::new(dir).exists() {
                            cmd.cwd(dir);
                        }
                    }
                }
            }
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for (k, v) in &self.profile.env {
            cmd.env(k, v);
        }

        let _child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("failed to spawn terminal '{}'", self.profile.program))?;

        let mut reader = pair
            .master
            .try_clone_reader()
            .context("failed to clone PTY reader")?;
        let writer = pair
            .master
            .take_writer()
            .context("failed to acquire PTY writer")?;

        *self.pty_master.lock() = Some(pair.master);
        *self.pty_writer.lock() = Some(writer);
        self.events.exited.store(false, Ordering::Relaxed);

        let term_arc = Arc::clone(&self.term);
        let events_arc = Arc::clone(&self.events);

        thread::Builder::new()
            .name(format!("hd-pty-{}", &self.id[..self.id.len().min(8)]))
            .spawn(move || {
                let mut parser: ansi::Processor = ansi::Processor::new();
                let mut osc_scanner = OscIntegrationScanner::default();
                let mut buf = vec![0u8; 32 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => {
                            events_arc.exited.store(true, Ordering::Relaxed);
                            events_arc.dirty_gen.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                        Ok(n) => {
                            let chunk = &buf[..n];
                            osc_scanner.scan(chunk, &events_arc);
                            {
                                let mut term = term_arc.lock();
                                parser.advance(&mut *term, chunk);
                                let purge_active = {
                                    let mut guard = events_arc.purge_scrollback_until.lock();
                                    match *guard {
                                        Some(deadline) if Instant::now() < deadline => true,
                                        Some(_) => {
                                            *guard = None;
                                            false
                                        }
                                        None => false,
                                    }
                                };
                                if purge_active && term.grid().history_size() > 0 {
                                    term.clear_screen(ClearMode::Saved);
                                }
                            }
                            events_arc.dirty_gen.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(_) => {
                            events_arc.exited.store(true, Ordering::Relaxed);
                            events_arc.dirty_gen.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            })?;

        Ok(())
    }

    /// Feeds raw VT/ANSI bytes directly into the terminal emulator (used for snapshot replay & tests).
    pub fn feed_bytes(&self, bytes: &[u8]) {
        let mut parser: ansi::Processor = ansi::Processor::new();
        let mut osc_scanner = OscIntegrationScanner::default();
        osc_scanner.scan(bytes, &self.events);
        {
            let mut term = self.term.lock();
            parser.advance(&mut *term, bytes);
        }
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn write_input(&self, bytes: &[u8]) -> Result<()> {
        if let Some(writer) = self.pty_writer.lock().as_mut() {
            writer.write_all(bytes)?;
            writer.flush()?;
        }
        Ok(())
    }

    /// Pastes text honoring Bracketed Paste mode when enabled by the running shell/TUI.
    pub fn paste_text(&self, text: &str) -> Result<()> {
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        if bracketed {
            let mut payload = Vec::with_capacity(text.len() + 12);
            payload.extend_from_slice(b"\x1b[200~");
            payload.extend_from_slice(text.as_bytes());
            payload.extend_from_slice(b"\x1b[201~");
            self.write_input(&payload)
        } else {
            self.write_input(text.as_bytes())
        }
    }

    /// Context-aware Ctrl+C: returns selected text to copy if a selection exists;
    /// otherwise sends ETX (`\x03`) interrupt to PTY without copying.
    pub fn handle_ctrl_c(&self) -> Result<Option<String>> {
        if let Some(selected) = self.selected_text() {
            if !selected.is_empty() {
                self.clear_selection();
                return Ok(Some(selected));
            }
        }
        self.write_input(&[0x03])?;
        Ok(None)
    }

    /// Resizes both the PTY (notifying TUI apps like Vim/htop/tmux) and `alacritty_terminal::Term`
    /// (triggering live buffer & scrollback reflow).
    pub fn resize(&self, cols: usize, rows: usize) {
        let cols = cols.max(2);
        let rows = rows.max(1);
        let new_size = GridSize { cols, rows };
        {
            let mut sz = self.size.lock();
            if sz.cols == cols && sz.rows == rows {
                return;
            }
            *sz = new_size;
        }
        {
            let mut term = self.term.lock();
            term.resize(new_size);
        }
        if let Some(master) = self.pty_master.lock().as_ref() {
            let _ = master.resize(PtySize {
                rows: rows as u16,
                cols: cols as u16,
                pixel_width: 0,
                pixel_height: 0,
            });
        }
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn scroll_display(&self, delta_lines: i32) {
        let mut term = self.term.lock();
        term.scroll_display(Scroll::Delta(delta_lines));
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn scroll_to_bottom(&self) {
        let mut term = self.term.lock();
        term.scroll_display(Scroll::Bottom);
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn scroll_to_top(&self) {
        let mut term = self.term.lock();
        term.scroll_display(Scroll::Top);
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn scroll_page_up(&self) {
        let mut term = self.term.lock();
        term.scroll_display(Scroll::PageUp);
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn scroll_page_down(&self) {
        let mut term = self.term.lock();
        term.scroll_display(Scroll::PageDown);
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    /// Sets the scrollback display offset directly (`0` = bottom/live, `history_size` = top).
    pub fn scroll_to_offset(&self, target_offset: usize) {
        let mut term = self.term.lock();
        let history = term.grid().history_size();
        let clamped = target_offset.min(history);
        let cur = term.grid().display_offset();
        let delta = clamped as i32 - cur as i32;
        if delta != 0 {
            term.scroll_display(Scroll::Delta(delta));
            self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Scrolls the viewport so `history_line` (where negative = scrollback, `0..rows` = live screen)
    /// appears near the vertical center of the terminal pane.
    pub fn scroll_to_history_line(&self, history_line: i32) {
        let mut term = self.term.lock();
        let rows = term.grid().screen_lines() as i32;
        let history = term.grid().history_size() as i32;
        let target_offset = ((rows / 2) - history_line).clamp(0, history) as usize;
        let cur = term.grid().display_offset();
        let delta = target_offset as i32 - cur as i32;
        if delta != 0 {
            term.scroll_display(Scroll::Delta(delta));
            self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn mode_flags(&self) -> TerminalModes {
        let mode = *self.term.lock().mode();
        TerminalModes {
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
            alt_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            mouse_reporting: mode.intersects(TermMode::MOUSE_MODE),
            mouse_drag: mode.contains(TermMode::MOUSE_DRAG),
            mouse_motion: mode.contains(TermMode::MOUSE_MOTION),
            sgr_mouse: mode.contains(TermMode::SGR_MOUSE),
        }
    }

    /// Forwards a mouse event to the running TUI when mouse reporting is active.
    /// Returns `Ok(true)` if the event was consumed by mouse reporting, `Ok(false)` otherwise.
    pub fn send_mouse_event(
        &self,
        button: TermMouseButton,
        action: TermMouseAction,
        row: usize,
        col: usize,
        mods: TermModifiers,
    ) -> Result<bool> {
        let flags = self.mode_flags();
        if !flags.mouse_reporting {
            return Ok(false);
        }
        match action {
            TermMouseAction::Move if !flags.mouse_motion => return Ok(false),
            TermMouseAction::Drag if !(flags.mouse_drag || flags.mouse_motion) => return Ok(false),
            _ => {}
        }

        let mut cb: u8 = match button {
            TermMouseButton::Left => 0,
            TermMouseButton::Middle => 1,
            TermMouseButton::Right => 2,
            TermMouseButton::WheelUp => 64,
            TermMouseButton::WheelDown => 65,
            TermMouseButton::None => 3,
        };
        if matches!(action, TermMouseAction::Drag | TermMouseAction::Move) {
            cb |= 32;
        }
        if mods.shift {
            cb |= 4;
        }
        if mods.alt {
            cb |= 8;
        }
        if mods.ctrl {
            cb |= 16;
        }

        let col1 = col + 1;
        let row1 = row + 1;

        if flags.sgr_mouse {
            let suffix = if action == TermMouseAction::Release {
                'm'
            } else {
                'M'
            };
            let seq = format!("\x1b[<{cb};{col1};{row1}{suffix}");
            self.write_input(seq.as_bytes())?;
            Ok(true)
        } else {
            // Standard X10/normal encoding (coordinates capped at 223)
            let code = if action == TermMouseAction::Release {
                3 | (cb & (4 | 8 | 16))
            } else {
                cb
            };
            let cx = (col1.min(223) as u8).saturating_add(32);
            let cy = (row1.min(223) as u8).saturating_add(32);
            self.write_input(&[0x1b, b'[', b'M', code.saturating_add(32), cx, cy])?;
            Ok(true)
        }
    }

    pub fn start_selection(&self, row: usize, col: usize) {
        self.start_selection_mode(row, col, TermSelectionKind::Simple);
    }

    pub fn start_selection_mode(&self, row: usize, col: usize, kind: TermSelectionKind) {
        let mut term = self.term.lock();
        let display_offset = term.grid().display_offset();
        let pt = alacritty_terminal::term::viewport_to_point(
            display_offset,
            Point::new(row, Column(col)),
        );
        let sel_type = match kind {
            TermSelectionKind::Simple => SelectionType::Simple,
            TermSelectionKind::Semantic => SelectionType::Semantic,
            TermSelectionKind::Lines => SelectionType::Lines,
        };
        term.selection = Some(Selection::new(sel_type, pt, Side::Left));
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn select_all(&self) {
        let mut term = self.term.lock();
        let grid = term.grid();
        let cols = grid.columns();
        let rows = grid.screen_lines();
        let history = grid.history_size() as i32;
        if cols == 0 || rows == 0 {
            return;
        }
        let start = Point::new(Line(-history), Column(0));
        let end = Point::new(Line(rows as i32 - 1), Column(cols - 1));
        let mut sel = Selection::new(SelectionType::Simple, start, Side::Left);
        sel.update(end, Side::Right);
        term.selection = Some(sel);
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn clear_saved_history(&self, snapshot_dir: &Path) {
        let _ = delete_snapshot(snapshot_dir, &self.id);
    }

    pub fn update_selection(&self, row: usize, col: usize) {
        let mut term = self.term.lock();
        let display_offset = term.grid().display_offset();
        let pt = alacritty_terminal::term::viewport_to_point(
            display_offset,
            Point::new(row, Column(col)),
        );
        if let Some(sel) = term.selection.as_mut() {
            sel.update(pt, Side::Right);
        }
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn clear_selection(&self) {
        let mut term = self.term.lock();
        term.selection = None;
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn selected_text(&self) -> Option<String> {
        self.term.lock().selection_to_string()
    }

    pub fn clear_screen(&self) {
        let mut term = self.term.lock();
        term.clear_screen(ClearMode::All);
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn clear_scrollback(&self) {
        let mut term = self.term.lock();
        term.clear_screen(ClearMode::Saved);
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    /// Clear Buffer (default `Ctrl+Shift+K` on Windows/Linux, `Cmd+K` on macOS):
    /// clears active screen, scrollback, selection, and saved snapshot without killing the shell,
    /// adapting prompt redraw and ConPTY synchronization to the active `ShellKind` and terminal mode:
    /// - Alternate screen (`vim`/`htop`/`tmux`): clears scrollback & snapshot only (never disturbs TUI).
    /// - PowerShell / Pwsh / Bash / Zsh / Fish / WSL / Custom: clears grid + scrollback and sends `Ctrl+L` (`\x0c`)
    ///   so PSReadLine / Readline / Zle / Fish clears ConPTY/PTY viewport, homes cursor to `(0, 0)`, and redraws the prompt
    ///   while preserving any partially-typed command.
    /// - Windows CMD (`cmd.exe`): never sends `^L`; at an idle `C:\...>` prompt runs `cls\r` to sync ConPTY cursor to `(0, 0)`,
    ///   and when busy or with partial input clears scrollback + lines above cursor while preserving the active line.
    pub fn clear_buffer(&self, snapshot_dir: Option<&Path>) -> ClearBufferAction {
        let has_live_pty = !self.is_exited() && self.pty_writer.lock().is_some();

        let (action, pty_redraw_bytes): (ClearBufferAction, Option<&'static [u8]>) = {
            let mut term = self.term.lock();
            term.selection = None;
            term.scroll_display(Scroll::Bottom);

            if term.mode().contains(TermMode::ALT_SCREEN) {
                term.clear_screen(ClearMode::Saved);
                (ClearBufferAction::AltScreenScrollbackOnly, None)
            } else if !has_live_pty {
                term.clear_screen(ClearMode::All);
                term.clear_screen(ClearMode::Saved);
                term.goto(0, 0);
                (ClearBufferAction::LocalGridOnly, None)
            } else {
                match self.profile.kind {
                    ShellKind::Cmd => {
                        let cursor_pt = term.grid().cursor.point;
                        let cols = term.grid().columns();
                        let line = &term.grid()[cursor_pt.line];
                        let mut before = String::with_capacity(cursor_pt.column.0);
                        let mut after = String::new();
                        for col in 0..cols {
                            let cell = &line[Column(col)];
                            if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                                || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
                            {
                                continue;
                            }
                            if col < cursor_pt.column.0 {
                                before.push(cell.c);
                            } else {
                                after.push(cell.c);
                            }
                        }

                        if is_idle_cmd_prompt(&before, &after) {
                            term.clear_screen(ClearMode::All);
                            term.clear_screen(ClearMode::Saved);
                            term.goto(0, 0);
                            (ClearBufferAction::CmdClsRedraw, Some(b"cls\r"))
                        } else {
                            // Preserve active command/process output row while wiping scrollback & rows above
                            term.clear_screen(ClearMode::Saved);
                            if cursor_pt.line.0 > 0 {
                                term.grid_mut().reset_region(..cursor_pt.line);
                            }
                            (ClearBufferAction::CmdPreservedActiveLine, None)
                        }
                    }
                    ShellKind::PowerShell
                    | ShellKind::Pwsh
                    | ShellKind::Bash
                    | ShellKind::Zsh
                    | ShellKind::Fish
                    | ShellKind::Wsl { .. }
                    | ShellKind::Custom => {
                        term.clear_screen(ClearMode::All);
                        term.clear_screen(ClearMode::Saved);
                        term.goto(0, 0);
                        (ClearBufferAction::ShellCtrlLRedraw, Some(b"\x0c"))
                    }
                }
            }
        };

        if let Some(dir) = snapshot_dir {
            let _ = delete_snapshot(dir, &self.id);
        }

        if let Some(bytes) = pty_redraw_bytes {
            *self.events.purge_scrollback_until.lock() =
                Some(Instant::now() + Duration::from_millis(350));
            let _ = self.write_input(bytes);
        }

        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
        action
    }

    pub fn reset_terminal(&self) {
        let mut term = self.term.lock();
        term.reset_state();
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn restart_shell(&self) -> Result<()> {
        *self.pty_writer.lock() = None;
        *self.pty_master.lock() = None;
        self.reset_terminal();
        let cwd = self.events.cwd.lock().clone();
        self.start_pty(cwd.as_deref())
    }

    pub fn dirty_generation(&self) -> u64 {
        self.events.dirty_gen.load(Ordering::Relaxed)
    }

    pub fn is_exited(&self) -> bool {
        self.events.exited.load(Ordering::Relaxed)
    }

    pub fn current_cwd(&self) -> Option<String> {
        self.events.cwd.lock().clone()
    }

    pub fn title(&self) -> String {
        self.events
            .title
            .lock()
            .clone()
            .unwrap_or_else(|| self.profile.name.clone())
    }

    pub fn is_restored_from_snapshot(&self) -> bool {
        self.restored_from_snapshot
    }

    pub fn scrollback_limit(&self) -> usize {
        self.scrollback_limit
    }

    /// Captures a reflow-preserving snapshot (logical lines joined across `WRAPLINE` soft wraps,
    /// preserving ANSI/Indexed/TrueColor styling and OSC 7 CWD).
    pub fn capture_snapshot(&self, max_logical_lines: usize) -> TerminalSnapshot {
        let logical_lines = self.extract_logical_lines(max_logical_lines);
        TerminalSnapshot {
            id: self.id.clone(),
            tab_title: self.title(),
            profile: self.profile.clone(),
            last_cwd: self.current_cwd(),
            saved_at: Utc::now(),
            logical_lines,
            command_history: self.events.commands.lock().clone(),
        }
    }

    pub fn extract_logical_lines(&self, max_logical_lines: usize) -> Vec<LogicalLine> {
        let term = self.term.lock();
        let grid = term.grid();
        let cols = grid.columns();
        let history = grid.history_size() as i32;
        let screen = grid.screen_lines() as i32;

        let mut logical_lines: Vec<LogicalLine> = Vec::new();
        let mut current_spans: Vec<StyledSpan> = Vec::new();

        for row_idx in -history..screen {
            let line = &grid[Line(row_idx)];
            let mut row_wraps = false;
            if cols > 0 {
                row_wraps = line[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            }

            // Trim trailing empty default cells unless line wraps
            let mut last_non_empty = cols;
            if !row_wraps {
                while last_non_empty > 0 {
                    let cell = &line[Column(last_non_empty - 1)];
                    if cell.c == ' '
                        && !cell.flags.contains(Flags::INVERSE)
                        && cell.bg == Color::Named(NamedColor::Background)
                    {
                        last_non_empty -= 1;
                    } else {
                        break;
                    }
                }
            }

            for col in 0..last_non_empty {
                let cell = &line[Column(col)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                    || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                let style = cell_style_from_alacritty(cell.fg, cell.bg, cell.flags);
                let ch = cell.c;
                if let Some(last_span) = current_spans.last_mut() {
                    if last_span.style == style {
                        last_span.text.push(ch);
                    } else {
                        current_spans.push(StyledSpan {
                            text: ch.to_string(),
                            style,
                        });
                    }
                } else {
                    current_spans.push(StyledSpan {
                        text: ch.to_string(),
                        style,
                    });
                }
            }

            if !row_wraps {
                logical_lines.push(LogicalLine {
                    spans: std::mem::take(&mut current_spans),
                });
            }
        }

        if !current_spans.is_empty() {
            logical_lines.push(LogicalLine {
                spans: current_spans,
            });
        }

        // Trim trailing completely blank lines
        while logical_lines.last().is_some_and(|l| l.is_empty()) {
            logical_lines.pop();
        }

        if logical_lines.len() > max_logical_lines {
            let drop_count = logical_lines.len() - max_logical_lines;
            logical_lines.drain(0..drop_count);
        }

        logical_lines
    }

    /// Searches scrollback and visible buffer for `query`.
    pub fn search_history(&self, query: &str, case_sensitive: bool, limit: usize) -> Vec<TerminalSearchHit> {
        if query.is_empty() {
            return Vec::new();
        }
        let needle = if case_sensitive {
            query.to_string()
        } else {
            query.to_lowercase()
        };
        let term = self.term.lock();
        let grid = term.grid();
        let cols = grid.columns();
        let history = grid.history_size() as i32;
        let screen = grid.screen_lines() as i32;
        let mut hits = Vec::new();

        for row_idx in -history..screen {
            if hits.len() >= limit {
                break;
            }
            let line = &grid[Line(row_idx)];
            let mut text = String::with_capacity(cols);
            // Map each char index in `text` back to its grid column (handles wide CJK/Emoji cells!)
            let mut char_to_col: Vec<usize> = Vec::with_capacity(cols);
            for col in 0..cols {
                let cell = &line[Column(col)];
                if !cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                    && !cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    text.push(cell.c);
                    char_to_col.push(col);
                }
            }
            let trimmed = text.trim_end();
            if trimmed.is_empty() {
                continue;
            }
            let haystack = if case_sensitive {
                trimmed.to_string()
            } else {
                trimmed.to_lowercase()
            };
            let needle_chars = needle.chars().count();
            let mut search_from = 0usize;
            while search_from < haystack.len() && hits.len() < limit {
                let Some(rel_pos) = haystack[search_from..].find(&needle) else {
                    break;
                };
                let match_byte = search_from + rel_pos;
                let char_idx = haystack[..match_byte].chars().count();
                let end_char_idx = (char_idx + needle_chars).saturating_sub(1);
                let col_start = char_to_col.get(char_idx).copied().unwrap_or(char_idx);
                let mut col_end = char_to_col
                    .get(end_char_idx)
                    .copied()
                    .map(|c| c + 1)
                    .unwrap_or(col_start + needle_chars);
                if col_end <= col_start {
                    col_end = col_start + 1;
                }
                hits.push(TerminalSearchHit {
                    history_line: row_idx,
                    col_start,
                    col_end,
                    line_text: trimmed.to_string(),
                });
                search_from = match_byte + needle.len().max(1);
            }
        }
        hits
    }

    /// Snapshots visible cells for native GPUI rendering.
    pub fn render_frame(&self) -> TerminalFrame {
        let term = self.term.lock();
        let grid = term.grid();
        let cols = grid.columns();
        let rows = grid.screen_lines();
        let display_offset = grid.display_offset();
        let history_size = grid.history_size();
        let mode = *term.mode();
        let content = term.renderable_content();
        let selection = content.selection;
        let cursor = content.cursor;

        let mut lines = Vec::with_capacity(rows);
        for row in 0..rows {
            let grid_line_idx = Line(row as i32 - display_offset as i32);
            let grid_line = &grid[grid_line_idx];
            let mut row_cells = Vec::with_capacity(cols);
            for col in 0..cols {
                let cell = &grid_line[Column(col)];
                let pt = Point::new(grid_line_idx, Column(col));
                let indexed = alacritty_terminal::grid::Indexed { point: pt, cell };
                let selected = selection
                    .map(|sel| sel.contains_cell(&indexed, pt, cursor.shape))
                    .unwrap_or(false);
                row_cells.push(RenderCell {
                    col,
                    c: cell.c,
                    fg: convert_color(cell.fg, true),
                    bg: convert_color(cell.bg, false),
                    bold: cell.flags.contains(Flags::BOLD),
                    dim: cell.flags.contains(Flags::DIM),
                    italic: cell.flags.contains(Flags::ITALIC),
                    underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                    inverse: cell.flags.contains(Flags::INVERSE),
                    strikeout: cell.flags.contains(Flags::STRIKEOUT),
                    wide: cell.flags.contains(Flags::WIDE_CHAR),
                    wide_spacer: cell.flags.contains(Flags::WIDE_CHAR_SPACER),
                    selected,
                    hyperlink_uri: cell.hyperlink().map(|h| h.uri().to_string()),
                });
            }
            lines.push(row_cells);
        }

        let cursor_viewport = alacritty_terminal::term::point_to_viewport(display_offset, cursor.point);
        let (cursor_row, cursor_col, cursor_visible) = match cursor_viewport {
            Some(vp) => (
                vp.line,
                vp.column.0,
                mode.contains(TermMode::SHOW_CURSOR) && cursor.shape != CursorShape::Hidden,
            ),
            None => (0, 0, false),
        };

        TerminalFrame {
            cols,
            rows,
            lines,
            cursor_col,
            cursor_row,
            cursor_visible,
            cursor_shape: cursor.shape,
            display_offset,
            history_size,
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            mouse_reporting: mode.intersects(TermMode::MOUSE_MODE),
            title: self.title(),
            current_cwd: self.current_cwd(),
            exited: self.is_exited(),
        }
    }
}

fn convert_color(color: Color, is_fg: bool) -> TermColor {
    match color {
        Color::Named(NamedColor::Foreground) => TermColor::DefaultFg,
        Color::Named(NamedColor::Background) => TermColor::DefaultBg,
        Color::Named(named) => {
            let idx = named as u8;
            if idx < 16 {
                TermColor::Indexed(idx)
            } else if is_fg {
                TermColor::DefaultFg
            } else {
                TermColor::DefaultBg
            }
        }
        Color::Indexed(i) => TermColor::Indexed(i),
        Color::Spec(rgb) => TermColor::Rgb(rgb.r, rgb.g, rgb.b),
    }
}

fn cell_style_from_alacritty(fg: Color, bg: Color, flags: Flags) -> CellStyle {
    let fg_c = convert_color(fg, true);
    let bg_c = convert_color(bg, false);
    CellStyle {
        fg: if fg_c == TermColor::DefaultFg {
            None
        } else {
            Some(fg_c)
        },
        bg: if bg_c == TermColor::DefaultBg {
            None
        } else {
            Some(bg_c)
        },
        bold: flags.contains(Flags::BOLD),
        dim: flags.contains(Flags::DIM),
        italic: flags.contains(Flags::ITALIC),
        underline: flags.intersects(Flags::ALL_UNDERLINES),
        inverse: flags.contains(Flags::INVERSE),
        strikeout: flags.contains(Flags::STRIKEOUT),
    }
}

/// Lightweight streaming OSC scanner for Shell Integration:
/// - OSC 7 (`ESC ] 7 ; file://host/path BEL|ST`) -> tracks live CWD
/// - OSC 9;9 (`ESC ] 9 ; 9 ; "C:\path" BEL|ST`) -> Windows Terminal / PowerShell CWD
/// - OSC 133;C / command markers -> tracks command metadata without logging raw stdin/passwords
#[derive(Default)]
struct OscIntegrationScanner {
    in_osc: bool,
    saw_esc: bool,
    buf: Vec<u8>,
}

impl OscIntegrationScanner {
    fn scan(&mut self, bytes: &[u8], events: &SessionEvents) {
        for &b in bytes {
            if !self.in_osc {
                if self.saw_esc {
                    self.saw_esc = false;
                    if b == b']' {
                        self.in_osc = true;
                        self.buf.clear();
                    }
                } else if b == 0x1b {
                    self.saw_esc = true;
                }
                continue;
            }

            if b == 0x07 {
                self.dispatch(events);
                self.in_osc = false;
                self.saw_esc = false;
                self.buf.clear();
            } else if self.saw_esc && b == b'\\' {
                if self.buf.last() == Some(&0x1b) {
                    self.buf.pop();
                }
                self.dispatch(events);
                self.in_osc = false;
                self.saw_esc = false;
                self.buf.clear();
            } else {
                self.saw_esc = b == 0x1b;
                if self.buf.len() < 4096 {
                    self.buf.push(b);
                }
            }
        }
    }

    fn dispatch(&self, events: &SessionEvents) {
        let Ok(payload) = std::str::from_utf8(&self.buf) else {
            return;
        };
        if let Some(uri) = payload.strip_prefix("7;") {
            if let Some(cwd) = parse_osc7_file_uri(uri) {
                *events.cwd.lock() = Some(cwd);
            }
        } else if let Some(win_cwd) = payload.strip_prefix("9;9;") {
            let trimmed = win_cwd.trim().trim_matches('"');
            if !trimmed.is_empty() {
                *events.cwd.lock() = Some(trimmed.to_string());
            }
        }
    }
}

pub fn parse_osc7_file_uri(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let slash_idx = rest.find('/')?;
    let path_encoded = &rest[slash_idx..];
    let decoded = percent_decode(path_encoded);
    // On Windows `file:///C:/Users/dev` -> `C:/Users/dev`
    if decoded.len() >= 3
        && decoded.as_bytes()[0] == b'/'
        && decoded.as_bytes()[1].is_ascii_alphabetic()
        && decoded.as_bytes()[2] == b':'
    {
        Some(decoded[1..].to_string())
    } else {
        Some(decoded)
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h1), Some(h2)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h1 << 4) | h2);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Encodes keyboard input into VT/xterm escape sequences for Vim, htop, tmux, and TUI CLIs.
/// Handles DECCKM (`app_cursor`), F1–F12, modified arrows/Home/End/PgUp/PgDn/Ins/Del,
/// Ctrl+Backspace, Ctrl+A..Z, Ctrl+Space, and Alt+<key>.
pub fn encode_terminal_key(
    key: &str,
    key_char: Option<&str>,
    ctrl: bool,
    shift: bool,
    alt: bool,
    app_cursor: bool,
) -> Option<Vec<u8>> {
    let mod_code: u8 = 1 + if shift { 1 } else { 0 } + if alt { 2 } else { 0 } + if ctrl { 4 } else { 0 };
    let has_mod = mod_code > 1;

    match key {
        "enter" => {
            if alt {
                Some(b"\x1b\r".to_vec())
            } else {
                Some(b"\r".to_vec())
            }
        }
        "backspace" => {
            if ctrl {
                Some(vec![0x08])
            } else if alt {
                Some(vec![0x1b, 0x7f])
            } else {
                Some(vec![0x7f])
            }
        }
        "tab" => Some(if shift { b"\x1b[Z".to_vec() } else { b"\t".to_vec() }),
        "escape" => Some(vec![0x1b]),
        "space" if ctrl => Some(vec![0x00]),
        "up" | "down" | "right" | "left" => {
            let letter = match key {
                "up" => 'A',
                "down" => 'B',
                "right" => 'C',
                _ => 'D',
            };
            if has_mod {
                Some(format!("\x1b[1;{mod_code}{letter}").into_bytes())
            } else if app_cursor {
                Some(format!("\x1bO{letter}").into_bytes())
            } else {
                Some(format!("\x1b[{letter}").into_bytes())
            }
        }
        "home" | "end" => {
            let letter = if key == "home" { 'H' } else { 'F' };
            if has_mod {
                Some(format!("\x1b[1;{mod_code}{letter}").into_bytes())
            } else if app_cursor {
                Some(format!("\x1bO{letter}").into_bytes())
            } else {
                Some(format!("\x1b[{letter}").into_bytes())
            }
        }
        "insert" | "delete" | "pageup" | "pagedown" => {
            let code = match key {
                "insert" => 2,
                "delete" => 3,
                "pageup" => 5,
                _ => 6,
            };
            if has_mod {
                Some(format!("\x1b[{code};{mod_code}~").into_bytes())
            } else {
                Some(format!("\x1b[{code}~").into_bytes())
            }
        }
        "f1" | "f2" | "f3" | "f4" => {
            let letter = match key {
                "f1" => 'P',
                "f2" => 'Q',
                "f3" => 'R',
                _ => 'S',
            };
            if has_mod {
                Some(format!("\x1b[1;{mod_code}{letter}").into_bytes())
            } else {
                Some(format!("\x1bO{letter}").into_bytes())
            }
        }
        "f5" | "f6" | "f7" | "f8" | "f9" | "f10" | "f11" | "f12" => {
            let code = match key {
                "f5" => 15,
                "f6" => 17,
                "f7" => 18,
                "f8" => 19,
                "f9" => 20,
                "f10" => 21,
                "f11" => 23,
                _ => 24,
            };
            if has_mod {
                Some(format!("\x1b[{code};{mod_code}~").into_bytes())
            } else {
                Some(format!("\x1b[{code}~").into_bytes())
            }
        }
        k if ctrl && k.len() == 1 => {
            let b = k.as_bytes()[0].to_ascii_lowercase();
            let ctrl_byte = match b {
                b'a'..=b'z' => Some(b - b'a' + 1),
                b'@' | b'2' => Some(0x00),
                b'[' | b'3' => Some(0x1b),
                b'\\' | b'4' => Some(0x1c),
                b']' | b'5' => Some(0x1d),
                b'^' | b'6' => Some(0x1e),
                b'_' | b'7' | b'/' => Some(0x1f),
                _ => None,
            }?;
            if alt {
                Some(vec![0x1b, ctrl_byte])
            } else {
                Some(vec![ctrl_byte])
            }
        }
        _ if alt => key_char.map(|s| {
            let mut v = Vec::with_capacity(s.len() + 1);
            v.push(0x1b);
            v.extend_from_slice(s.as_bytes());
            v
        }),
        _ => None,
    }
}

/// Detects either an explicit OSC 8 hyperlink, an HTTP(S) URL, or a compiler/stacktrace
/// file path (`path/to/file.rs:42:10` / `C:\path\file.rs:12`) under `hover_col` in a row.
pub fn detect_link_in_row(cells: &[RenderCell], hover_col: usize) -> Option<DetectedTerminalLink> {
    if cells.is_empty() || hover_col >= cells.len() {
        return None;
    }

    // 1. Explicit OSC 8 hyperlink
    if let Some(ref uri) = cells[hover_col].hyperlink_uri {
        let mut start = hover_col;
        while start > 0 && cells[start - 1].hyperlink_uri.as_deref() == Some(uri.as_str()) {
            start -= 1;
        }
        let mut end = hover_col;
        while end + 1 < cells.len()
            && cells[end + 1].hyperlink_uri.as_deref() == Some(uri.as_str())
        {
            end += 1;
        }
        return Some(DetectedTerminalLink {
            start_col: start,
            end_col: end,
            display: uri.clone(),
            target: DetectedLinkTarget::Url(uri.clone()),
        });
    }

    // 2. Build row text with exact char -> grid col mapping
    let mut text = String::with_capacity(cells.len());
    let mut char_to_col: Vec<usize> = Vec::with_capacity(cells.len());
    let mut hover_char_idx: Option<usize> = None;
    for cell in cells {
        if cell.wide_spacer {
            continue;
        }
        if cell.col == hover_col || (cell.wide && cell.col + 1 == hover_col) {
            hover_char_idx = Some(char_to_col.len());
        }
        text.push(cell.c);
        char_to_col.push(cell.col);
    }
    let h_idx = hover_char_idx?;
    let chars: Vec<char> = text.chars().collect();
    if h_idx >= chars.len() || chars[h_idx].is_whitespace() {
        return None;
    }

    // Expand to whitespace/delimiter-bounded token around hover
    let is_token_char = |c: char| {
        !c.is_whitespace() && !matches!(c, '"' | '\'' | '`' | '<' | '>' | '[' | ']' | '{' | '}')
    };
    if !is_token_char(chars[h_idx]) {
        return None;
    }
    let mut tok_start = h_idx;
    while tok_start > 0 && is_token_char(chars[tok_start - 1]) {
        tok_start -= 1;
    }
    let mut tok_end = h_idx;
    while tok_end + 1 < chars.len() && is_token_char(chars[tok_end + 1]) {
        tok_end += 1;
    }

    // Trim surrounding unmatched punctuation like `(https://foo.com),` or `src/a.rs:10,`
    while tok_start < tok_end && matches!(chars[tok_start], '(' | ',' | ';') {
        tok_start += 1;
    }
    while tok_end > tok_start
        && matches!(chars[tok_end], ',' | ';' | '.' | ')' | '!' | '?')
    {
        if chars[tok_end] == ')' {
            // Keep balanced parens in URLs or `file.rs(12,3)`
            let slice: String = chars[tok_start..=tok_end].iter().collect();
            if slice.contains('(') {
                break;
            }
        }
        tok_end -= 1;
    }
    if h_idx < tok_start || h_idx > tok_end {
        return None;
    }

    let token: String = chars[tok_start..=tok_end].iter().collect();
    let start_col = char_to_col[tok_start];
    let end_col = char_to_col[tok_end];

    // 2a. HTTP/HTTPS URL
    if token.starts_with("https://") || token.starts_with("http://") {
        if token.len() > 10 {
            return Some(DetectedTerminalLink {
                start_col,
                end_col,
                display: token.clone(),
                target: DetectedLinkTarget::Url(token),
            });
        }
    }

    // 2b. File path with optional `:line[:col]` or `(line[,col])`
    if let Some((path, line, col)) = parse_terminal_file_ref(&token) {
        let display = match (line, col) {
            (Some(l), Some(c)) => format!("{path}:{l}:{c}"),
            (Some(l), None) => format!("{path}:{l}"),
            _ => path.clone(),
        };
        return Some(DetectedTerminalLink {
            start_col,
            end_col,
            display,
            target: DetectedLinkTarget::FilePath { path, line, col },
        });
    }

    None
}

fn parse_terminal_file_ref(token: &str) -> Option<(String, Option<usize>, Option<usize>)> {
    let trimmed = token.trim_end_matches(':');
    if trimmed.len() < 3 {
        return None;
    }

    // Handle MSVC-style `path\file.rs(42,10)` or `path\file.rs(42)`
    if let Some(open_p) = trimmed.rfind('(') {
        if trimmed.ends_with(')') && open_p > 1 {
            let inside = &trimmed[open_p + 1..trimmed.len() - 1];
            let mut parts = inside.split(',');
            if let Some(ln) = parts.next().and_then(|s| s.trim().parse::<usize>().ok()) {
                let col = parts.next().and_then(|s| s.trim().parse::<usize>().ok());
                let path = &trimmed[..open_p];
                if looks_like_file_path(path) {
                    return Some((path.to_string(), Some(ln), col));
                }
            }
        }
    }

    // Handle `path/file.rs:42:10` or `path/file.rs:42` (preserving Windows drive `C:\...`)
    let drive_prefix_len = if trimmed.len() >= 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
    {
        2
    } else {
        0
    };
    let rest = &trimmed[drive_prefix_len..];
    let mut parts: Vec<&str> = rest.split(':').collect();
    let mut line: Option<usize> = None;
    let mut col: Option<usize> = None;

    if parts.len() >= 3 {
        if let (Ok(l), Ok(c)) = (
            parts[parts.len() - 2].parse::<usize>(),
            parts[parts.len() - 1].parse::<usize>(),
        ) {
            parts.truncate(parts.len() - 2);
            line = Some(l);
            col = Some(c);
        }
    }
    if line.is_none() && parts.len() >= 2 {
        if let Ok(l) = parts[parts.len() - 1].parse::<usize>() {
            parts.truncate(parts.len() - 1);
            line = Some(l);
        }
    }

    let path = format!("{}{}", &trimmed[..drive_prefix_len], parts.join(":"));
    if looks_like_file_path(&path) && (line.is_some() || path.contains('/') || path.contains('\\')) {
        Some((path, line, col))
    } else {
        None
    }
}

fn looks_like_file_path(path: &str) -> bool {
    if path.is_empty() || path.contains("://") {
        return false;
    }
    let file_part = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if file_part.is_empty() || file_part == "." || file_part == ".." {
        return false;
    }
    // Must contain a path separator or a plausible file extension (e.g. Cargo.toml, main.rs)
    if let Some((stem, ext)) = file_part.rsplit_once('.') {
        !stem.is_empty()
            && !ext.is_empty()
            && ext.len() <= 10
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
    } else {
        false
    }
}

/// Returns true when a `cmd.exe` cursor line looks like an idle prompt (e.g. `C:\Users\dev>`)
/// with no text typed after the prompt and no redirection `>` inside a typed command.
pub fn is_idle_cmd_prompt(before_cursor: &str, after_cursor: &str) -> bool {
    if !after_cursor.trim().is_empty() {
        return false;
    }
    let trimmed = before_cursor.trim_end();
    trimmed.len() >= 2 && trimmed.ends_with('>') && trimmed.matches('>').count() == 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use hd_core::ShellKind;
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    fn test_profile() -> TerminalProfile {
        TerminalProfile {
            id: "test".into(),
            name: "Test".into(),
            kind: ShellKind::PowerShell,
            program: "powershell.exe".into(),
            args: vec![],
            env: HashMap::new(),
            initial_cwd: None,
        }
    }

    #[test]
    fn reflows_logical_lines_on_resize_and_preserves_across_snapshot_restore() {
        let session = TerminalSession::new_headless(test_profile(), 20, 10, 1000);
        // Write a 35-character logical line with ANSI TrueColor that wraps at width 20
        session.feed_bytes(b"\x1b[38;2;100;200;255m1234567890abcdefghijKLMNOPQRSTUVWXY\x1b[0m\r\n");
        // Emit OSC 7 CWD update
        session.feed_bytes(b"\x1b]7;file://localhost/home/dev/my%20repo\x07");

        assert_eq!(session.current_cwd().as_deref(), Some("/home/dev/my repo"));

        // Capture logical snapshot while narrow (20 cols)
        let snap = session.capture_snapshot(100);
        assert_eq!(snap.logical_lines.len(), 1);
        assert_eq!(
            snap.logical_lines[0].plain_text(),
            "1234567890abcdefghijKLMNOPQRSTUVWXY"
        );

        // Resize live terminal to 60 cols -> line should unwrap onto a single visual row!
        session.resize(60, 10);
        let frame_wide = session.render_frame();
        let row0: String = frame_wide.lines[0].iter().map(|c| c.c).collect();
        assert!(row0.starts_with("1234567890abcdefghijKLMNOPQRSTUVWXY"));

        // Replay snapshot into a fresh 15-col terminal -> reflows to 15 cols, then widens to 50 cols!
        let restored = TerminalSession::new_headless(test_profile(), 15, 10, 1000);
        restored.feed_bytes(&logical_lines_to_ansi_replay(&snap.logical_lines));
        restored.resize(50, 10);
        let rframe = restored.render_frame();
        let r0: String = rframe.lines[0].iter().map(|c| c.c).collect();
        assert!(r0.starts_with("1234567890abcdefghijKLMNOPQRSTUVWXY"));
    }

    #[test]
    fn high_throughput_output_and_clear_buffer_work() {
        let session = TerminalSession::new_headless(test_profile(), 80, 24, 2000);
        let mut burst = Vec::new();
        for i in 0..3000 {
            burst.extend_from_slice(format!("log line {i} \x1b[32mOK\x1b[0m\r\n").as_bytes());
        }
        session.feed_bytes(&burst);
        let frame = session.render_frame();
        assert!(frame.history_size <= 2000);
        let hits = session.search_history("log line 2999", true, 10);
        assert_eq!(hits.len(), 1);

        session.clear_buffer(None);
        let after = session.render_frame();
        assert_eq!(after.history_size, 0);
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn conpty_live_shell_echo_and_resize() {
        let profile = TerminalProfile {
            id: "cmd".into(),
            name: "CMD".into(),
            kind: ShellKind::Cmd,
            program: "cmd.exe".into(),
            args: vec!["/Q".into()],
            env: HashMap::new(),
            initial_cwd: None,
        };
        let session = TerminalSession::spawn(profile, None, 80, 24, 500, None).unwrap();
        session.write_input(b"echo HANDSDOWN_CONPTY_OK\r\n").unwrap();

        let deadline = Instant::now() + Duration::from_secs(6);
        let mut saw_marker = false;
        while Instant::now() < deadline {
            if !session
                .search_history("HANDSDOWN_CONPTY_OK", true, 5)
                .is_empty()
            {
                saw_marker = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(saw_marker, "expected ConPTY output to contain echo marker");
        session.resize(100, 30);
        let frame = session.render_frame();
        assert_eq!(frame.cols, 100);
        assert_eq!(frame.rows, 30);
        let _ = session.write_input(b"exit\r\n");
    }

    #[test]
    fn encodes_full_tui_keys_and_decckm() {
        // Normal cursor vs DECCKM application cursor
        assert_eq!(
            encode_terminal_key("up", None, false, false, false, false).as_deref(),
            Some(b"\x1b[A".as_slice())
        );
        assert_eq!(
            encode_terminal_key("up", None, false, false, false, true).as_deref(),
            Some(b"\x1bOA".as_slice())
        );
        // Modified arrows use CSI 1;<mod><letter>
        assert_eq!(
            encode_terminal_key("right", None, true, false, false, false).as_deref(),
            Some(b"\x1b[1;5C".as_slice())
        );
        assert_eq!(
            encode_terminal_key("left", None, true, true, false, true).as_deref(),
            Some(b"\x1b[1;6D".as_slice())
        );
        // F1-F4 and F5-F12
        assert_eq!(
            encode_terminal_key("f1", None, false, false, false, false).as_deref(),
            Some(b"\x1bOP".as_slice())
        );
        assert_eq!(
            encode_terminal_key("f5", None, false, false, false, false).as_deref(),
            Some(b"\x1b[15~".as_slice())
        );
        assert_eq!(
            encode_terminal_key("f12", None, false, true, false, false).as_deref(),
            Some(b"\x1b[24;2~".as_slice())
        );
        // Ctrl+Backspace, Ctrl+Space, Shift+Tab, Alt+x
        assert_eq!(
            encode_terminal_key("backspace", None, true, false, false, false).as_deref(),
            Some([0x08].as_slice())
        );
        assert_eq!(
            encode_terminal_key("space", None, true, false, false, false).as_deref(),
            Some([0x00].as_slice())
        );
        assert_eq!(
            encode_terminal_key("tab", None, false, true, false, false).as_deref(),
            Some(b"\x1b[Z".as_slice())
        );
        assert_eq!(
            encode_terminal_key("x", Some("x"), false, false, true, false).as_deref(),
            Some(b"\x1bx".as_slice())
        );
    }

    #[test]
    fn detects_osc8_urls_and_file_line_links() {
        let session = TerminalSession::new_headless(test_profile(), 120, 10, 100);
        session.feed_bytes(
            b"See https://example.com/docs/intro. and crates/hd-app/src/main.rs:42:10\r\n",
        );
        session.feed_bytes(b"MSVC C:\\proj\\app.rs(18,4) failed\r\n");
        session.feed_bytes(b"\x1b]8;;https://github.com/suhli/handsdown\x07HandsDown\x1b]8;;\x07\r\n");

        let frame = session.render_frame();

        // Row 0: URL (trailing period stripped)
        let url_link = detect_link_in_row(&frame.lines[0], 10).expect("should detect URL");
        assert_eq!(
            url_link.target,
            DetectedLinkTarget::Url("https://example.com/docs/intro".into())
        );

        // Row 0: Rust file:line:col
        let rs_col = frame.lines[0]
            .iter()
            .position(|c| c.c == 'c' && frame.lines[0][c.col + 1].c == 'r')
            .unwrap();
        let file_link = detect_link_in_row(&frame.lines[0], rs_col + 5).expect("should detect file");
        assert_eq!(
            file_link.target,
            DetectedLinkTarget::FilePath {
                path: "crates/hd-app/src/main.rs".into(),
                line: Some(42),
                col: Some(10),
            }
        );

        // Row 1: MSVC path(line,col)
        let msvc_link = detect_link_in_row(&frame.lines[1], 8).expect("should detect MSVC path");
        assert_eq!(
            msvc_link.target,
            DetectedLinkTarget::FilePath {
                path: "C:\\proj\\app.rs".into(),
                line: Some(18),
                col: Some(4),
            }
        );

        // Row 2: OSC 8 explicit hyperlink
        let osc8_link = detect_link_in_row(&frame.lines[2], 2).expect("should detect OSC 8 link");
        assert_eq!(
            osc8_link.target,
            DetectedLinkTarget::Url("https://github.com/suhli/handsdown".into())
        );
        assert_eq!(osc8_link.start_col, 0);
        assert_eq!(osc8_link.end_col, 8);
    }

    #[test]
    fn tracks_tui_modes_and_multi_match_search_scroll() {
        let session = TerminalSession::new_headless(test_profile(), 80, 5, 500);
        // Enable DECCKM + SGR 1006 mouse tracking
        session.feed_bytes(b"\x1b[?1h\x1b[?1000h\x1b[?1006h");
        let modes = session.mode_flags();
        assert!(modes.app_cursor);
        assert!(modes.mouse_reporting);
        assert!(modes.sgr_mouse);

        // Emit lines into scrollback with multiple occurrences on one line
        session.feed_bytes(b"foo bar foo baz\r\n");
        for i in 0..20 {
            session.feed_bytes(format!("filler line {i}\r\n").as_bytes());
        }
        let hits = session.search_history("foo", false, 50);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].col_start, 0);
        assert_eq!(hits[0].col_end, 3);
        assert_eq!(hits[1].col_start, 8);
        assert_eq!(hits[1].col_end, 11);

        // Scroll directly to the history line and verify viewport display_offset updates
        session.scroll_to_history_line(hits[0].history_line);
        let frame = session.render_frame();
        assert!(frame.display_offset > 0);
    }

    #[test]
    fn clear_buffer_adapts_to_alt_screen_and_cmd_prompt_detection() {
        // Alt-screen TUI must NOT be wiped, only scrollback purged
        let session = TerminalSession::new_headless(test_profile(), 80, 10, 500);
        for i in 0..30 {
            session.feed_bytes(format!("normal line {i}\r\n").as_bytes());
        }
        // Enter alt screen, home cursor, and write TUI content
        session.feed_bytes(b"\x1b[?1049h\x1b[HVIM_TUI_BUFFER");
        let act = session.clear_buffer(None);
        assert_eq!(act, ClearBufferAction::AltScreenScrollbackOnly);
        let frame = session.render_frame();
        assert!(frame.alt_screen);
        let row0: String = frame.lines[0].iter().map(|c| c.c).collect();
        assert!(row0.starts_with("VIM_TUI_BUFFER"));

        // Leave alt screen -> normal headless clear homes cursor to (0, 0) with 0 scrollback
        session.feed_bytes(b"\x1b[?1049l");
        let act2 = session.clear_buffer(None);
        assert_eq!(act2, ClearBufferAction::LocalGridOnly);
        let frame2 = session.render_frame();
        assert_eq!(frame2.history_size, 0);
        assert_eq!((frame2.cursor_row, frame2.cursor_col), (0, 0));

        // CMD idle prompt detection
        assert!(is_idle_cmd_prompt("C:\\Users\\dev>", ""));
        assert!(is_idle_cmd_prompt("D:\\Projects\\handsdown>", "   "));
        assert!(!is_idle_cmd_prompt("C:\\Users\\dev>cargo test", ""));
        assert!(!is_idle_cmd_prompt("C:\\Users\\dev>echo hi >", ""));
        assert!(!is_idle_cmd_prompt("C:\\Users\\dev>", "dir"));
        assert!(!is_idle_cmd_prompt("Compiling hd-app...", ""));
    }
}
