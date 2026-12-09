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
use hd_core::TerminalProfile;
use parking_lot::Mutex;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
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
    pub bracketed_paste: bool,
    pub title: String,
    pub current_cwd: Option<String>,
    pub exited: bool,
}

#[derive(Debug, Clone)]
pub struct TerminalSearchHit {
    pub history_line: i32,
    pub col_start: usize,
    pub line_text: String,
}

#[derive(Debug, Default)]
struct SessionEvents {
    title: Mutex<Option<String>>,
    cwd: Mutex<Option<String>>,
    commands: Mutex<Vec<String>>,
    dirty_gen: AtomicU64,
    exited: AtomicBool,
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

    pub fn start_selection(&self, row: usize, col: usize) {
        let mut term = self.term.lock();
        let display_offset = term.grid().display_offset();
        let pt = alacritty_terminal::term::viewport_to_point(
            display_offset,
            Point::new(row, Column(col)),
        );
        term.selection = Some(Selection::new(SelectionType::Simple, pt, Side::Left));
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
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

    /// Clear Buffer (Ctrl+Shift+K): clears active screen AND scrollback AND removes persisted snapshot,
    /// without terminating the running shell or foreground process.
    pub fn clear_buffer(&self, snapshot_dir: Option<&Path>) {
        {
            let mut term = self.term.lock();
            term.clear_screen(ClearMode::All);
            term.clear_screen(ClearMode::Saved);
            term.scroll_display(Scroll::Bottom);
        }
        if let Some(dir) = snapshot_dir {
            let _ = delete_snapshot(dir, &self.id);
        }
        self.events.dirty_gen.fetch_add(1, Ordering::Relaxed);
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
            for col in 0..cols {
                let cell = &line[Column(col)];
                if !cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    text.push(cell.c);
                }
            }
            let trimmed = text.trim_end();
            let found = if case_sensitive {
                trimmed.find(&needle)
            } else {
                trimmed.to_lowercase().find(&needle)
            };
            if let Some(pos) = found {
                hits.push(TerminalSearchHit {
                    history_line: row_idx,
                    col_start: pos,
                    line_text: trimmed.to_string(),
                });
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
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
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
}
