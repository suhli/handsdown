use crate::state::{DraggedTreePath, WorkbenchEvent, WorkbenchModel};
use alacritty_terminal::vte::ansi::CursorShape;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::{
    ShellKind, TerminalProfile, WslBackend, format_dropped_paths, format_keystroke_display,
    keystroke_matches_spec,
};
use hd_terminal::{
    ClearBufferAction, DetectedLinkTarget, DetectedTerminalLink, RenderCell, TermColor,
    TermModifiers, TermMouseAction, TermMouseButton, TermSelectionKind, TerminalFrame,
    TerminalSearchHit, TerminalSession, detect_link_in_row, encode_terminal_key, load_snapshot,
    save_snapshot, snapshot_dir,
};
use parking_lot::Mutex;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

const SCROLLBAR_GUTTER: f32 = 10.0;

static TERM_FONT_FALLBACKS: OnceLock<FontFallbacks> = OnceLock::new();

/// Discovers installed Nerd Fonts / Powerline / Symbol / Emoji / CJK fallback fonts once
/// so Oh My Posh, Starship, Powerlevel10k, Chinese, and Emoji glyphs render cleanly instead of `▯`.
fn terminal_font_fallbacks(window: &Window) -> FontFallbacks {
    TERM_FONT_FALLBACKS
        .get_or_init(|| {
            let installed = window.text_system().all_font_names();
            let mut ordered: Vec<String> = Vec::new();
            let mut push_unique = |name: String| {
                if !ordered.iter().any(|x| x.eq_ignore_ascii_case(&name)) {
                    ordered.push(name);
                }
            };

            // 1. Dedicated Nerd Font Symbols & Nerd-patched monospace fonts (highest priority for PUA icons)
            for name in &installed {
                let low = name.to_ascii_lowercase();
                if low.contains("symbols nerd") {
                    push_unique(name.clone());
                }
            }
            for name in &installed {
                let low = name.to_ascii_lowercase();
                if low.contains("nerd")
                    || low.ends_with(" nf")
                    || low.contains(" nf ")
                    || low.ends_with(" nfm")
                    || low.ends_with(" nfp")
                    || low.contains("powerline")
                {
                    push_unique(name.clone());
                }
            }

            // 2. Modern developer monospace fonts that include Powerline / box-drawing glyphs
            for preferred in [
                "Cascadia Code NF",
                "Cascadia Mono NF",
                "Cascadia Code PL",
                "Cascadia Mono PL",
                "CaskaydiaCove Nerd Font",
                "CaskaydiaMono Nerd Font",
                "MesloLGS NF",
                "MesloLGM Nerd Font",
                "JetBrainsMono Nerd Font",
                "FiraCode Nerd Font",
                "Hack Nerd Font",
                "Cascadia Code",
                "Cascadia Mono",
                "Consolas",
                "DejaVu Sans Mono",
                // Emoji & Symbol fallbacks
                "Segoe UI Emoji",
                "Segoe UI Symbol",
                "Segoe UI Historic",
                "Noto Color Emoji",
                "Apple Color Emoji",
                // CJK fallbacks
                "Microsoft YaHei UI",
                "Microsoft YaHei",
                "PingFang SC",
                "Noto Sans CJK SC",
                "SimSun",
            ] {
                if let Some(exact) = installed
                    .iter()
                    .find(|n| n.eq_ignore_ascii_case(preferred))
                {
                    push_unique(exact.clone());
                }
            }

            FontFallbacks::from_fonts(ordered)
        })
        .clone()
}

/// Returns true for PUA (Nerd Font / Powerline / Devicons), Emoji, and wide/symbol blocks
/// whose fallback font advance widths may differ slightly from the primary monospace `cell_w`
/// and should therefore be anchored at their exact grid column `bounds.origin.x + col * cell_w`.
fn is_grid_anchored_glyph(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0xE000..=0xF8FF      // BMP Private Use Area (Powerline, Nerd Fonts, FontAwesome, Devicons)
        | 0xF0000..=0x10FFFF // Supplementary PUA (Material Design Icons in Nerd Fonts v3+)
        | 0x2300..=0x27BF    // Misc Technical / Dingbats / Geometric / Arrows
        | 0x2B00..=0x2BFF    // Misc Symbols and Arrows
        | 0x1F000..=0x1FAFF  // Emoji & Pictographs
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitLayout {
    Single,
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy)]
struct PaneGeometry {
    bounds: Bounds<Pixels>,
    cell_w: f32,
    cell_h: f32,
    rows: usize,
    cols: usize,
    cursor_row: usize,
    cursor_col: usize,
    history_size: usize,
    display_offset: usize,
}

#[derive(Debug, Clone)]
struct TerminalContextMenuState {
    position: Point<Pixels>,
    pane_ix: usize,
}

pub struct TerminalPane {
    pub session: Arc<TerminalSession>,
    pub custom_title: Option<String>,
    pub last_rendered_gen: u64,
    pub dragging_selection: bool,
    pub dragging_scrollbar: bool,
    pub hovered_link: Option<(usize, DetectedTerminalLink)>,
    pub last_hover_cell: Option<(usize, usize)>,
    geometry: Arc<Mutex<Option<PaneGeometry>>>,
}

impl TerminalPane {
    fn new(session: TerminalSession, custom_title: Option<String>) -> Self {
        Self {
            session: Arc::new(session),
            custom_title,
            last_rendered_gen: 0,
            dragging_selection: false,
            dragging_scrollbar: false,
            hovered_link: None,
            last_hover_cell: None,
            geometry: Arc::new(Mutex::new(None)),
        }
    }
}

pub struct TerminalTab {
    pub panes: Vec<TerminalPane>,
    pub active_pane: usize,
    pub split: SplitLayout,
}

pub struct TerminalPanel {
    workbench: Entity<WorkbenchModel>,
    focus_handle: FocusHandle,
    tabs: Vec<TerminalTab>,
    active_tab: usize,
    search_input: Entity<InputState>,
    show_search: bool,
    search_hits: Vec<TerminalSearchHit>,
    active_search_idx: usize,
    search_case_sensitive: bool,
    rename_input: Entity<InputState>,
    renaming_tab: Option<usize>,
    profile_menu_open: bool,
    context_menu: Option<TerminalContextMenuState>,
    ime_preedit: Option<String>,
    notice: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PanelEvent> for TerminalPanel {}

impl Focusable for TerminalPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for TerminalPanel {
    fn panel_name(&self) -> &'static str {
        "handsdown.terminal"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for TerminalPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Terminal"
    }
}

/// Native GPUI IME handler so Chinese/Japanese/Korean input methods compose smoothly
/// right at the terminal cursor and commit UTF-8 straight to the PTY.
impl EntityInputHandler for TerminalPanel {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let preedit = self.ime_preedit.as_deref().unwrap_or("");
        let utf16: Vec<u16> = preedit.encode_utf16().collect();
        let start = range.start.min(utf16.len());
        let end = range.end.min(utf16.len());
        *adjusted_range = Some(start..end);
        Some(String::from_utf16_lossy(&utf16[start..end]))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let len = self
            .ime_preedit
            .as_deref()
            .map(|s| s.encode_utf16().count())
            .unwrap_or(0);
        Some(UTF16Selection {
            range: len..len,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let preedit = self.ime_preedit.as_deref()?;
        if preedit.is_empty() {
            None
        } else {
            Some(0..preedit.encode_utf16().count())
        }
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.ime_preedit = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_preedit = None;
        if !text.is_empty() {
            if let Some(session) = self.active_session() {
                session.scroll_to_bottom();
                let _ = session.write_input(text.as_bytes());
            }
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_preedit = if new_text.is_empty() {
            None
        } else {
            Some(new_text.to_string())
        };
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let geo = self
            .tabs
            .get(self.active_tab)
            .and_then(|t| t.panes.get(t.active_pane))
            .and_then(|p| *p.geometry.lock());
        if let Some(g) = geo {
            let x = g.bounds.origin.x + px(g.cursor_col as f32 * g.cell_w);
            let y = g.bounds.origin.y + px(g.cursor_row as f32 * g.cell_h);
            Some(Bounds::new(point(x, y), size(px(g.cell_w), px(g.cell_h))))
        } else {
            Some(Bounds::new(
                element_bounds.origin,
                size(px(8.0), px(18.0)),
            ))
        }
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(0)
    }
}

impl TerminalPanel {
    pub fn new(
        workbench: Entity<WorkbenchModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search terminal scrollback..."));
        let rename_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("New tab name..."));

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&workbench, |this, _, ev, cx| match ev {
            WorkbenchEvent::OpenTerminalAt { cwd, title, env } => {
                let profile = this.profile_for_env(env, cx);
                let cwd_str = cwd.as_ref().map(|p| p.to_string_lossy().to_string());
                this.spawn_tab_with(profile, cwd_str.as_deref(), Some(title.clone()), cx);
            }
            WorkbenchEvent::RunCommandInTerminal { command, new_tab } => {
                if *new_tab || this.tabs.is_empty() {
                    this.spawn_new_tab(None, cx);
                }
                if let Some(session) = this.active_session() {
                    let mut cmd = command.clone();
                    if !cmd.ends_with('\n') {
                        cmd.push('\r');
                    }
                    let _ = session.write_input(cmd.as_bytes());
                }
                cx.notify();
            }
            _ => {}
        }));

        subs.push(cx.subscribe_in(&search_input, window, |this, input, ev, _, cx| {
            match ev {
                InputEvent::Change => {
                    let q = input.read(cx).value().to_string();
                    this.run_search(&q, false, cx);
                }
                InputEvent::PressEnter { shift, .. } => {
                    let q = input.read(cx).value().to_string();
                    if this.search_hits.is_empty() && !q.is_empty() {
                        this.run_search(&q, false, cx);
                    } else if !this.search_hits.is_empty() {
                        // Enter moves toward older matches (▲); Shift+Enter moves toward newer matches (▼)
                        let delta = if *shift { 1 } else { -1 };
                        this.jump_search_hit(delta, cx);
                    }
                }
                _ => {}
            }
        }));

        subs.push(cx.subscribe_in(&rename_input, window, |this, input, ev, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let title = input.read(cx).value().trim().to_string();
                if let Some(tab_ix) = this.renaming_tab.take() {
                    if !title.is_empty() {
                        if let Some(tab) = this.tabs.get_mut(tab_ix) {
                            if let Some(pane) = tab.panes.get_mut(tab.active_pane) {
                                pane.custom_title = Some(title);
                            }
                        }
                    }
                }
                cx.notify();
            }
        }));

        Self {
            workbench,
            focus_handle,
            tabs: Vec::new(),
            active_tab: 0,
            search_input,
            show_search: false,
            search_hits: Vec::new(),
            active_search_idx: 0,
            search_case_sensitive: false,
            rename_input,
            renaming_tab: None,
            profile_menu_open: false,
            context_menu: None,
            ime_preedit: None,
            notice: None,
            _subscriptions: subs,
        }
    }

    pub fn ensure_initial_tab(&mut self, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            self.spawn_initial_tab(cx);
            cx.notify();
        }
    }

    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_search = true;
        self.context_menu = None;
        self.search_input.update(cx, |inp, cx| inp.focus(window, cx));
        cx.notify();
    }

    pub fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_search = false;
        self.search_hits.clear();
        self.active_search_idx = 0;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn spawn_initial_tab(&mut self, cx: &mut Context<Self>) {
        let persist = self.workbench.read(cx).config.terminal.persist_history;
        let saved_id = self
            .workbench
            .read(cx)
            .active_workspace()
            .and_then(|w| w.terminal_snapshot_ids.first().cloned());

        let restored = if persist {
            saved_id
                .as_deref()
                .and_then(|id| load_snapshot(&snapshot_dir(), id).ok().flatten())
        } else {
            None
        };

        let profile = restored
            .as_ref()
            .map(|s| s.profile.clone())
            .unwrap_or_else(|| self.default_profile(cx));

        let cwd = self
            .workbench
            .read(cx)
            .primary_root()
            .map(|p| p.to_string_lossy().to_string());
        let scrollback = self.workbench.read(cx).config.terminal.scrollback_lines;

        match TerminalSession::spawn(profile, cwd.as_deref(), 100, 24, scrollback, restored.as_ref())
        {
            Ok(session) => {
                self.tabs.push(TerminalTab {
                    panes: vec![TerminalPane::new(
                        session,
                        restored.as_ref().map(|s| s.tab_title.clone()),
                    )],
                    active_pane: 0,
                    split: SplitLayout::Single,
                });
                self.record_snapshot_ids(cx);
                self.sync_terminal_count(cx);
            }
            Err(err) => {
                self.notice = Some(format!("Failed to start terminal: {err}"));
            }
        }
    }

    fn default_profile(&self, cx: &App) -> TerminalProfile {
        let wb = self.workbench.read(cx);
        // When the focused workspace runs inside WSL, prefer its matching WSL distro shell
        if let Some(hd_core::WorkspaceEnv::Wsl { distro, .. }) =
            wb.active_workspace().map(|w| &w.env)
        {
            if let Some(p) = wb.terminal_profiles.iter().find(|p| {
                matches!(&p.kind, ShellKind::Wsl { distro: d } if d.eq_ignore_ascii_case(distro))
            }) {
                return p.clone();
            }
        }
        if let Some(ref def_id) = wb.config.terminal.default_profile_id {
            if let Some(p) = wb.terminal_profiles.iter().find(|p| &p.id == def_id) {
                return p.clone();
            }
        }
        wb.terminal_profiles.first().cloned().unwrap_or_else(|| TerminalProfile {
            id: "fallback".into(),
            name: "Shell".into(),
            kind: ShellKind::PowerShell,
            program: if cfg!(target_os = "windows") {
                "powershell.exe".into()
            } else {
                "/bin/bash".into()
            },
            args: vec![],
            env: Default::default(),
            initial_cwd: None,
        })
    }

    fn profile_for_env(&self, env: &hd_core::WorkspaceEnv, cx: &App) -> TerminalProfile {
        let wb = self.workbench.read(cx);
        if let hd_core::WorkspaceEnv::Wsl { distro, .. } = env {
            if let Some(p) = wb.terminal_profiles.iter().find(|p| {
                matches!(&p.kind, ShellKind::Wsl { distro: d } if d.eq_ignore_ascii_case(distro))
            }) {
                return p.clone();
            }
        }
        self.default_profile(cx)
    }

    pub fn spawn_tab_with(
        &mut self,
        profile: TerminalProfile,
        cwd: Option<&str>,
        custom_title: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let scrollback = self.workbench.read(cx).config.terminal.scrollback_lines;
        match TerminalSession::spawn(profile, cwd, 100, 24, scrollback, None) {
            Ok(session) => {
                self.tabs.push(TerminalTab {
                    panes: vec![TerminalPane::new(session, custom_title)],
                    active_pane: 0,
                    split: SplitLayout::Single,
                });
                self.active_tab = self.tabs.len() - 1;
                self.notice = None;
                self.record_snapshot_ids(cx);
                self.sync_terminal_count(cx);
            }
            Err(err) => {
                self.notice = Some(format!("Spawn failed: {err}"));
            }
        }
        cx.notify();
    }

    pub fn spawn_new_tab(&mut self, profile_override: Option<TerminalProfile>, cx: &mut Context<Self>) {
        let profile = profile_override.unwrap_or_else(|| self.default_profile(cx));
        let cwd = self
            .workbench
            .read(cx)
            .primary_root()
            .map(|p| p.to_string_lossy().to_string());
        self.spawn_tab_with(profile, cwd.as_deref(), None, cx);
    }

    pub fn split_active_tab(&mut self, layout: SplitLayout, cx: &mut Context<Self>) {
        let profile = self.default_profile(cx);
        let cwd = self
            .active_session()
            .and_then(|s| s.current_cwd())
            .or_else(|| {
                self.workbench
                    .read(cx)
                    .primary_root()
                    .map(|p| p.to_string_lossy().to_string())
            });
        let scrollback = self.workbench.read(cx).config.terminal.scrollback_lines;
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        match TerminalSession::spawn(profile, cwd.as_deref(), 60, 20, scrollback, None) {
            Ok(session) => {
                tab.panes.push(TerminalPane::new(session, None));
                tab.split = layout;
                tab.active_pane = tab.panes.len() - 1;
                self.sync_terminal_count(cx);
            }
            Err(err) => {
                self.notice = Some(format!("Split failed: {err}"));
            }
        }
        cx.notify();
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    pub fn close_active_tab(&mut self, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            self.close_tab(self.active_tab, cx);
        }
    }

    pub fn active_session(&self) -> Option<Arc<TerminalSession>> {
        let tab = self.tabs.get(self.active_tab)?;
        tab.panes.get(tab.active_pane).map(|p| Arc::clone(&p.session))
    }

    pub fn poll_dirty(&mut self, cx: &mut Context<Self>) -> bool {
        let mut any_dirty = false;
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                let g = pane.session.dirty_generation();
                if g != pane.last_rendered_gen {
                    pane.last_rendered_gen = g;
                    any_dirty = true;
                }
            }
        }
        if any_dirty {
            cx.notify();
        }
        any_dirty
    }

    pub fn clear_active_buffer(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.active_session() {
            let action = session.clear_buffer(Some(&snapshot_dir()));
            self.search_hits.clear();
            self.active_search_idx = 0;
            self.notice = Some(
                match action {
                    ClearBufferAction::AltScreenScrollbackOnly => {
                        "Cleared scrollback & snapshot (TUI alternate screen preserved)"
                    }
                    ClearBufferAction::ShellCtrlLRedraw => {
                        "Cleared buffer & snapshot (shell prompt redrawn)"
                    }
                    ClearBufferAction::CmdClsRedraw => {
                        "Cleared buffer & snapshot (CMD viewport synced)"
                    }
                    ClearBufferAction::CmdPreservedActiveLine => {
                        "Cleared scrollback & snapshot (active CMD line preserved)"
                    }
                    ClearBufferAction::LocalGridOnly => {
                        "Cleared buffer & saved snapshot"
                    }
                }
                .into(),
            );
            cx.notify();
        }
    }

    pub fn save_all_snapshots(&self, cx: &App) {
        let cfg = &self.workbench.read(cx).config.terminal;
        if !cfg.persist_history {
            return;
        }
        let dir = snapshot_dir();
        for tab in &self.tabs {
            for pane in &tab.panes {
                let snap = pane.session.capture_snapshot(cfg.snapshot_max_lines);
                let _ = save_snapshot(&dir, &snap, cfg.snapshot_max_disk_mb);
            }
        }
    }

    /// Converts one or more dropped host paths (from Windows Explorer or HandsDown File Tree)
    /// into target-shell paths with `wslpath` + quoting and inserts them without auto-executing.
    pub fn insert_dropped_paths(&mut self, host_paths: &[&Path], cx: &mut Context<Self>) {
        if host_paths.is_empty() {
            return;
        }
        let Some(session) = self.active_session() else {
            return;
        };
        let target_shell = session.profile.kind.clone();
        let automount = match self.workbench.read(cx).active_workspace().map(|w| &w.env) {
            Some(hd_core::WorkspaceEnv::Wsl { automount_root, .. }) => automount_root.clone(),
            _ => "/mnt".to_string(),
        };

        let converted = format_dropped_paths(
            host_paths,
            &target_shell,
            &automount,
            |distro: &str, raw: &str| WslBackend::new(distro, &automount).wslpath_to_linux(raw),
        );
        match converted {
            Ok(quoted) => {
                // Insert converted path(s) ONLY — never send '\r' or auto-execute!
                let _ = session.write_input(format!("{quoted} ").as_bytes());
                self.notice = Some(format!("Inserted path: {quoted}"));
            }
            Err(err) => {
                self.notice = Some(format!("Drop path error: {err}"));
            }
        }
        cx.notify();
    }

    fn run_search(&mut self, query: &str, keep_index: bool, cx: &mut Context<Self>) {
        if query.is_empty() {
            self.search_hits.clear();
            self.active_search_idx = 0;
            cx.notify();
            return;
        }
        if let Some(session) = self.active_session() {
            self.search_hits = session.search_history(query, self.search_case_sensitive, 500);
            if self.search_hits.is_empty() {
                self.active_search_idx = 0;
                self.notice = Some("No scrollback matches".into());
            } else {
                if !keep_index || self.active_search_idx >= self.search_hits.len() {
                    // Start from the most recent match (closest to current prompt)
                    self.active_search_idx = self.search_hits.len() - 1;
                }
                let hit = &self.search_hits[self.active_search_idx];
                session.scroll_to_history_line(hit.history_line);
                self.notice = Some(format!(
                    "Match {} / {}",
                    self.active_search_idx + 1,
                    self.search_hits.len()
                ));
            }
        }
        cx.notify();
    }

    fn jump_search_hit(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.search_hits.is_empty() {
            return;
        }
        let len = self.search_hits.len() as isize;
        let next = ((self.active_search_idx as isize + delta).rem_euclid(len)) as usize;
        self.active_search_idx = next;
        if let Some(session) = self.active_session() {
            let hit = &self.search_hits[next];
            session.scroll_to_history_line(hit.history_line);
        }
        self.notice = Some(format!("Match {} / {}", next + 1, self.search_hits.len()));
        cx.notify();
    }

    fn open_terminal_link(
        &mut self,
        link: &DetectedTerminalLink,
        session: &TerminalSession,
        cx: &mut Context<Self>,
    ) {
        match &link.target {
            DetectedLinkTarget::Url(url) => {
                cx.open_url(url);
                self.notice = Some(format!("Opened URL: {url}"));
            }
            DetectedLinkTarget::FilePath { path, line, .. } => {
                if let Some(resolved) = self.resolve_terminal_file_path(path, session, cx) {
                    let display = resolved.display().to_string();
                    self.workbench.update(cx, |wb, cx| {
                        wb.open_file(resolved, *line, cx);
                    });
                    self.notice = Some(match line {
                        Some(ln) => format!("Opened {display}:{ln}"),
                        None => format!("Opened {display}"),
                    });
                } else {
                    self.notice = Some(format!("File not found: {path}"));
                }
            }
        }
        cx.notify();
    }

    fn resolve_terminal_file_path(
        &self,
        raw: &str,
        session: &TerminalSession,
        cx: &App,
    ) -> Option<PathBuf> {
        let p = PathBuf::from(raw);
        if p.is_absolute() && p.exists() {
            return Some(p);
        }

        // Handle WSL paths (`/home/user/...` or relative inside WSL shell)
        if let ShellKind::Wsl { distro } = &session.profile.kind {
            if raw.starts_with('/') {
                let unc = PathBuf::from(format!(
                    "\\\\wsl.localhost\\{}\\{}",
                    distro,
                    raw.trim_start_matches('/').replace('/', "\\")
                ));
                if unc.exists() {
                    return Some(unc);
                }
            }
        }

        // Try relative to live terminal CWD (from OSC 7 / OSC 9;9)
        if let Some(cwd) = session.current_cwd() {
            let candidate = Path::new(&cwd).join(raw);
            if candidate.exists() {
                return Some(candidate);
            }
            if let ShellKind::Wsl { distro } = &session.profile.kind {
                if cwd.starts_with('/') {
                    let linux_full = format!(
                        "{}/{}",
                        cwd.trim_end_matches('/'),
                        raw.trim_start_matches("./")
                    );
                    let unc = PathBuf::from(format!(
                        "\\\\wsl.localhost\\{}\\{}",
                        distro,
                        linux_full.trim_start_matches('/').replace('/', "\\")
                    ));
                    if unc.exists() {
                        return Some(unc);
                    }
                }
            }
        }

        // Try relative to active workspace root and any open directory workspace roots
        let wb = self.workbench.read(cx);
        if let Some(root) = wb.primary_root() {
            let candidate = root.join(raw);
            if candidate.exists() {
                return Some(candidate);
            }
        }
        for ws in &wb.registry.workspaces {
            for root in &ws.roots {
                let candidate = root.join(raw);
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    fn record_snapshot_ids(&self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self
            .tabs
            .iter()
            .flat_map(|t| t.panes.iter().map(|p| p.session.id.clone()))
            .collect();
        self.workbench.update(cx, |wb, _| {
            if let Some(ws) = wb.registry.active_mut() {
                ws.terminal_snapshot_ids = ids;
            }
            let _ = wb.registry.save_to(&wb.registry_path);
        });
    }

    fn sync_terminal_count(&self, cx: &mut Context<Self>) {
        let count: usize = self.tabs.iter().map(|t| t.panes.len()).sum();
        self.workbench.update(cx, |wb, _| {
            wb.active_terminals_count = count;
        });
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // When an IME composition is active, let the OS IME handle key events via EntityInputHandler
        if self.ime_preedit.is_some() {
            return;
        }
        let Some(session) = self.active_session() else {
            return;
        };
        let ks = &event.keystroke;
        let ctrl = ks.modifiers.control;
        let shift = ks.modifiers.shift;
        let alt = ks.modifiers.alt;
        let platform = ks.modifiers.platform;
        let key = ks.key.as_str();

        // Resolve live Terminal keybindings from AppConfig (with safe defaults)
        let matches_action = |action: &str, default_spec: &str| -> bool {
            let wb = self.workbench.read(cx);
            let spec = wb.config.keybinding_for(action).unwrap_or(default_spec);
            keystroke_matches_spec(spec, ctrl, shift, alt, platform, key)
        };

        let default_clear_buf = if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-shift-k"
        };

        // Context-aware customizable Terminal shortcuts
        if matches_action("terminal.clear_buffer", default_clear_buf) {
            cx.stop_propagation();
            self.clear_active_buffer(cx);
            return;
        }
        if matches_action("terminal.find", "ctrl-shift-f") {
            cx.stop_propagation();
            self.open_search(window, cx);
            return;
        }
        if matches_action("terminal.select_all", "ctrl-shift-a") {
            cx.stop_propagation();
            session.select_all();
            cx.notify();
            return;
        }
        if matches_action("terminal.force_copy", "ctrl-shift-c") {
            cx.stop_propagation();
            if let Some(sel) = session.selected_text() {
                cx.write_to_clipboard(ClipboardItem::new_string(sel));
                session.clear_selection();
                self.notice = Some("Copied selection".into());
                cx.notify();
            }
            return;
        }
        if matches_action("terminal.copy_or_interrupt", "ctrl-c") {
            if let Ok(Some(copied)) = session.handle_ctrl_c() {
                cx.write_to_clipboard(ClipboardItem::new_string(copied));
                self.notice = Some("Copied selection".into());
                cx.notify();
            }
            return;
        }
        if matches_action("terminal.paste", "ctrl-v") {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let _ = session.paste_text(&text);
                }
            }
            return;
        }

        // Scrollback navigation shortcuts when not in alternate screen
        let modes = session.mode_flags();
        if !modes.alt_screen {
            if matches_action("terminal.scroll_page_up", "shift-pageup") {
                session.scroll_page_up();
                cx.notify();
                return;
            }
            if matches_action("terminal.scroll_page_down", "shift-pagedown") {
                session.scroll_page_down();
                cx.notify();
                return;
            }
            if matches_action("terminal.scroll_top", "shift-home") {
                session.scroll_to_top();
                cx.notify();
                return;
            }
            if matches_action("terminal.scroll_bottom", "shift-end") {
                session.scroll_to_bottom();
                cx.notify();
                return;
            }
        }

        if let Some(bytes) = encode_terminal_key(
            ks.key.as_str(),
            ks.key_char.as_deref(),
            ctrl,
            shift,
            alt,
            modes.app_cursor,
        ) {
            session.scroll_to_bottom();
            let _ = session.write_input(&bytes);
        }
    }

    fn close_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.tabs.remove(ix);
        if self.active_tab >= self.tabs.len() && !self.tabs.is_empty() {
            self.active_tab = self.tabs.len() - 1;
        }
        self.context_menu = None;
        self.record_snapshot_ids(cx);
        self.sync_terminal_count(cx);
        cx.notify();
    }

    fn mouse_to_cell(
        geo: Option<PaneGeometry>,
        pos: Point<Pixels>,
        rows: usize,
        cols: usize,
    ) -> (usize, usize) {
        if let Some(g) = geo {
            let rel_x = (f32::from(pos.x - g.bounds.origin.x)).max(0.0);
            let rel_y = (f32::from(pos.y - g.bounds.origin.y)).max(0.0);
            let col = ((rel_x / g.cell_w).floor() as usize).min(cols.saturating_sub(1));
            let row = ((rel_y / g.cell_h).floor() as usize).min(rows.saturating_sub(1));
            (row, col)
        } else {
            (0, 0)
        }
    }

    fn is_in_scrollbar_zone(geo: Option<PaneGeometry>, pos: Point<Pixels>) -> bool {
        if let Some(g) = geo {
            if g.history_size == 0 {
                return false;
            }
            let right_edge = f32::from(g.bounds.origin.x + g.bounds.size.width);
            f32::from(pos.x) >= right_edge - (SCROLLBAR_GUTTER + 4.0)
        } else {
            false
        }
    }

    fn scrollbar_offset_for_pos(geo: Option<PaneGeometry>, pos: Point<Pixels>) -> Option<usize> {
        let g = geo?;
        if g.history_size == 0 {
            return None;
        }
        let h = f32::from(g.bounds.size.height).max(1.0);
        let rel_y = f32::from(pos.y - g.bounds.origin.y).clamp(0.0, h);
        let ratio_from_top = rel_y / h;
        // top of track = history_size (oldest), bottom of track = 0 (live prompt)
        let offset = ((1.0 - ratio_from_top) * g.history_size as f32).round() as usize;
        Some(offset.min(g.history_size))
    }

    fn to_term_mods(mods: Modifiers) -> TermModifiers {
        TermModifiers {
            shift: mods.shift,
            alt: mods.alt,
            ctrl: mods.control,
        }
    }

    fn render_context_menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        const MENU_W: f32 = 236.0;
        let menu = self.context_menu.clone()?;
        let session = self
            .tabs
            .get(self.active_tab)
            .and_then(|t| t.panes.get(menu.pane_ix))
            .map(|p| Arc::clone(&p.session))
            .or_else(|| self.active_session())?;

        let has_selection = session.selected_text().is_some();
        let theme = cx.theme();
        let border_col = theme.border;
        let fg_col = theme.foreground;
        let muted_col = theme.muted_foreground;
        let list_active = theme.list_active;

        let shortcut_label = |action: &str, fallback: &str| -> String {
            let wb = self.workbench.read(cx);
            let spec = wb.config.keybinding_for(action).unwrap_or(fallback);
            format_keystroke_display(spec)
        };
        let copy_sc = shortcut_label("terminal.force_copy", "ctrl-shift-c");
        let paste_sc = shortcut_label("terminal.paste", "ctrl-v");
        let sel_all_sc = shortcut_label("terminal.select_all", "ctrl-shift-a");
        let find_sc = shortcut_label("terminal.find", "ctrl-shift-f");
        let clear_buf_sc = shortcut_label(
            "terminal.clear_buffer",
            if cfg!(target_os = "macos") {
                "cmd-k"
            } else {
                "ctrl-shift-k"
            },
        );

        let make_item = |id: &'static str,
                         label: &'static str,
                         shortcut: String,
                         enabled: bool,
                         on_click: Box<dyn Fn(&mut TerminalPanel, &mut Window, &mut Context<TerminalPanel>)>|
         -> AnyElement {
            let row = h_flex()
                .id(id)
                .px_2()
                .py_1()
                .gap_2()
                .items_center()
                .justify_between()
                .rounded_sm()
                .text_xs()
                .text_color(if enabled { fg_col } else { muted_col })
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .hover(move |s| s.bg(list_active))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.context_menu = None;
                                on_click(this, window, cx);
                                cx.notify();
                            }),
                        )
                })
                .child(div().child(label))
                .when(!shortcut.is_empty(), |d| {
                    d.child(div().text_color(muted_col).child(shortcut))
                });
            row.into_any_element()
        };

        let sep = || {
            div()
                .my(px(2.0))
                .h(px(1.0))
                .w_full()
                .bg(border_col)
                .into_any_element()
        };

        let s_copy = Arc::clone(&session);
        let s_paste = Arc::clone(&session);
        let s_sel_all = Arc::clone(&session);
        let s_cls = Arc::clone(&session);
        let s_clr_sb = Arc::clone(&session);
        let s_clr_saved = Arc::clone(&session);
        let s_reset = Arc::clone(&session);
        let s_restart = Arc::clone(&session);

        let items: Vec<AnyElement> = vec![
            make_item(
                "term-ctx-copy",
                "Copy",
                copy_sc,
                has_selection,
                Box::new(move |this, _, cx| {
                    if let Some(sel) = s_copy.selected_text() {
                        cx.write_to_clipboard(ClipboardItem::new_string(sel));
                        s_copy.clear_selection();
                        this.notice = Some("Copied selection".into());
                    }
                }),
            ),
            make_item(
                "term-ctx-paste",
                "Paste",
                paste_sc,
                true,
                Box::new(move |_, _, cx| {
                    if let Some(item) = cx.read_from_clipboard() {
                        if let Some(text) = item.text() {
                            let _ = s_paste.paste_text(&text);
                        }
                    }
                }),
            ),
            make_item(
                "term-ctx-select-all",
                "Select All",
                sel_all_sc,
                true,
                Box::new(move |_, _, _| {
                    s_sel_all.select_all();
                }),
            ),
            make_item(
                "term-ctx-find",
                "Find in Scrollback",
                find_sc,
                true,
                Box::new(|this, window, cx| {
                    this.open_search(window, cx);
                }),
            ),
            sep(),
            make_item(
                "term-ctx-split-h",
                "Split Horizontally",
                String::new(),
                true,
                Box::new(|this, _, cx| {
                    this.split_active_tab(SplitLayout::Horizontal, cx);
                }),
            ),
            make_item(
                "term-ctx-split-v",
                "Split Vertically",
                String::new(),
                true,
                Box::new(|this, _, cx| {
                    this.split_active_tab(SplitLayout::Vertical, cx);
                }),
            ),
            sep(),
            make_item(
                "term-ctx-cls",
                "Clear Screen",
                String::new(),
                true,
                Box::new(move |this, _, _| {
                    s_cls.clear_screen();
                    this.notice = Some("Cleared screen".into());
                }),
            ),
            make_item(
                "term-ctx-clr-sb",
                "Clear Scrollback",
                String::new(),
                true,
                Box::new(move |this, _, _| {
                    s_clr_sb.clear_scrollback();
                    this.search_hits.clear();
                    this.notice = Some("Cleared scrollback".into());
                }),
            ),
            make_item(
                "term-ctx-clr-buf",
                "Clear Buffer & Snapshot",
                clear_buf_sc,
                true,
                Box::new(|this, _, cx| {
                    this.clear_active_buffer(cx);
                }),
            ),
            make_item(
                "term-ctx-clr-saved",
                "Clear Saved History",
                String::new(),
                true,
                Box::new(move |this, _, _| {
                    s_clr_saved.clear_saved_history(&snapshot_dir());
                    this.notice = Some("Cleared saved history snapshot".into());
                }),
            ),
            sep(),
            make_item(
                "term-ctx-reset",
                "Reset Terminal",
                String::new(),
                true,
                Box::new(move |this, _, _| {
                    s_reset.reset_terminal();
                    this.notice = Some("Terminal reset".into());
                }),
            ),
            make_item(
                "term-ctx-restart",
                "Restart Shell",
                String::new(),
                true,
                Box::new(move |this, _, _| {
                    match s_restart.restart_shell() {
                        Ok(()) => this.notice = Some("Shell restarted".into()),
                        Err(err) => this.notice = Some(format!("Restart failed: {err}")),
                    }
                }),
            ),
            make_item(
                "term-ctx-save-snap",
                "Save Snapshot",
                String::new(),
                true,
                Box::new(|this, _, cx| {
                    this.save_all_snapshots(cx);
                    this.notice = Some("Saved terminal snapshots".into());
                }),
            ),
        ];

        let viewport = window.viewport_size();
        let panel = crate::ui::floating_menu_shell("term-ctx-panel", MENU_W, theme)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .children(items);

        Some(
            div()
                .child(
                    deferred(
                        anchored()
                            .position(point(px(0.0), px(0.0)))
                            .child(
                                div()
                                    .id("term-ctx-backdrop")
                                    .w(viewport.width)
                                    .h(viewport.height)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.context_menu = None;
                                            cx.notify();
                                        }),
                                    )
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(|this, _, _, cx| {
                                            this.context_menu = None;
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    )
                    .with_priority(10),
                )
                .child(
                    deferred(
                        anchored()
                            .position(menu.position)
                            .snap_to_window_with_margin(Edges::all(px(8.0)))
                            .child(panel),
                    )
                    .with_priority(11),
                )
                .into_any_element(),
        )
    }

    fn render_pane(
        &self,
        pane_ix: usize,
        pane: &TerminalPane,
        is_active: bool,
        is_split: bool,
        mono_font: &str,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session_paint = Arc::clone(&pane.session);
        let session_scroll = Arc::clone(&pane.session);
        let session_click = Arc::clone(&pane.session);
        let session_rclick = Arc::clone(&pane.session);
        let session_mclick = Arc::clone(&pane.session);
        let session_up_l = Arc::clone(&pane.session);
        let session_up_r = Arc::clone(&pane.session);
        let session_up_m = Arc::clone(&pane.session);
        let session_drag = Arc::clone(&pane.session);
        let session_bottom = Arc::clone(&pane.session);

        let geo_paint = Arc::clone(&pane.geometry);
        let geo_click = Arc::clone(&pane.geometry);
        let geo_rclick = Arc::clone(&pane.geometry);
        let geo_mclick = Arc::clone(&pane.geometry);
        let geo_up_l = Arc::clone(&pane.geometry);
        let geo_up_r = Arc::clone(&pane.geometry);
        let geo_up_m = Arc::clone(&pane.geometry);
        let geo_drag = Arc::clone(&pane.geometry);
        let geo_scroll = Arc::clone(&pane.geometry);

        let focus_handle = self.focus_handle.clone();
        let entity_handle = cx.entity();
        let preedit = if is_active {
            self.ime_preedit.clone()
        } else {
            None
        };
        let search_hits = if is_active && self.show_search {
            self.search_hits.clone()
        } else {
            Vec::new()
        };
        let active_search_idx = self.active_search_idx;
        let hovered_link = pane.hovered_link.clone();
        let dragging_scrollbar = pane.dragging_scrollbar;
        let has_hovered_link = hovered_link.is_some();
        let font_family: SharedString = mono_font.to_string().into();

        let scrolled_up_lines = pane
            .geometry
            .lock()
            .map(|g| g.display_offset)
            .unwrap_or(0);

        let bg_default: Hsla = rgb(0x0d1017).into();
        let fg_default: Hsla = rgb(0xe6ecf5).into();
        let split_border = cx.theme().border;
        let pill_bg = cx.theme().secondary;
        let pill_fg = cx.theme().foreground;

        div()
            .id(("term-pane", pane_ix))
            .relative()
            .flex_1()
            .size_full()
            .overflow_hidden()
            .bg(bg_default)
            .when(has_hovered_link, |d| d.cursor_pointer())
            .when(!has_hovered_link, |d| d.cursor_text())
            .when(is_split && pane_ix > 0, |d| {
                d.border_l_1().border_color(split_border)
            })
            .p(px(6.0))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                    tab.active_pane = pane_ix;
                }
                let refs: Vec<&Path> = paths.paths().iter().map(|p| p.as_path()).collect();
                this.insert_dropped_paths(&refs, cx);
            }))
            .on_drop(cx.listener(move |this, dragged: &DraggedTreePath, _, cx| {
                if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                    tab.active_pane = pane_ix;
                }
                this.insert_dropped_paths(&[dragged.0.as_path()], cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    this.context_menu = None;
                    this.profile_menu_open = false;
                    window.focus(&this.focus_handle, cx);
                    if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                        tab.active_pane = pane_ix;
                    }

                    let geo = *geo_click.lock();

                    // 1. Scrollbar hit zone drag
                    if Self::is_in_scrollbar_zone(geo, ev.position) {
                        if let Some(p) = this
                            .tabs
                            .get_mut(this.active_tab)
                            .and_then(|t| t.panes.get_mut(pane_ix))
                        {
                            p.dragging_scrollbar = true;
                        }
                        if let Some(off) = Self::scrollbar_offset_for_pos(geo, ev.position) {
                            session_click.scroll_to_offset(off);
                        }
                        cx.notify();
                        return;
                    }

                    let frame = session_click.render_frame();
                    let (row, col) =
                        Self::mouse_to_cell(geo, ev.position, frame.rows, frame.cols);

                    // 2. Ctrl+Click hyperlink or file:line path jump
                    if ev.modifiers.control {
                        if let Some(cells) = frame.lines.get(row) {
                            if let Some(link) = detect_link_in_row(cells, col) {
                                this.open_terminal_link(&link, &session_click, cx);
                                return;
                            }
                        }
                    }

                    // 3. TUI SGR 1006 / X10 mouse reporting (Shift bypasses for local text selection)
                    let modes = session_click.mode_flags();
                    if !ev.modifiers.shift && modes.mouse_reporting {
                        let _ = session_click.send_mouse_event(
                            TermMouseButton::Left,
                            TermMouseAction::Press,
                            row,
                            col,
                            Self::to_term_mods(ev.modifiers),
                        );
                        cx.notify();
                        return;
                    }

                    // 4. Local text selection: single=Simple, double=Word(Semantic), triple=Lines
                    let kind = if ev.click_count >= 3 {
                        TermSelectionKind::Lines
                    } else if ev.click_count == 2 {
                        TermSelectionKind::Semantic
                    } else {
                        TermSelectionKind::Simple
                    };
                    if let Some(p) = this
                        .tabs
                        .get_mut(this.active_tab)
                        .and_then(|t| t.panes.get_mut(pane_ix))
                    {
                        p.dragging_selection = true;
                    }
                    session_click.start_selection_mode(row, col, kind);
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    this.context_menu = None;
                    window.focus(&this.focus_handle, cx);
                    if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                        tab.active_pane = pane_ix;
                    }
                    let modes = session_mclick.mode_flags();
                    if !ev.modifiers.shift && modes.mouse_reporting {
                        let geo = *geo_mclick.lock();
                        let (rows, cols) = geo.map(|g| (g.rows, g.cols)).unwrap_or((24, 80));
                        let (row, col) = Self::mouse_to_cell(geo, ev.position, rows, cols);
                        let _ = session_mclick.send_mouse_event(
                            TermMouseButton::Middle,
                            TermMouseAction::Press,
                            row,
                            col,
                            Self::to_term_mods(ev.modifiers),
                        );
                    } else if let Some(item) = cx.read_from_clipboard() {
                        if let Some(text) = item.text() {
                            let _ = session_mclick.paste_text(&text);
                        }
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.profile_menu_open = false;
                    window.focus(&this.focus_handle, cx);
                    if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                        tab.active_pane = pane_ix;
                    }
                    let modes = session_rclick.mode_flags();
                    if !ev.modifiers.shift && modes.mouse_reporting {
                        let geo = *geo_rclick.lock();
                        let (rows, cols) = geo.map(|g| (g.rows, g.cols)).unwrap_or((24, 80));
                        let (row, col) = Self::mouse_to_cell(geo, ev.position, rows, cols);
                        let _ = session_rclick.send_mouse_event(
                            TermMouseButton::Right,
                            TermMouseAction::Press,
                            row,
                            col,
                            Self::to_term_mods(ev.modifiers),
                        );
                    } else {
                        this.context_menu = Some(TerminalContextMenuState {
                            position: ev.position,
                            pane_ix,
                        });
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                let (dragging_sel, dragging_sb, prev_cell) = this
                    .tabs
                    .get(this.active_tab)
                    .and_then(|t| t.panes.get(pane_ix))
                    .map(|p| (p.dragging_selection, p.dragging_scrollbar, p.last_hover_cell))
                    .unwrap_or((false, false, None));

                let geo = *geo_drag.lock();

                if dragging_sb && ev.pressed_button == Some(MouseButton::Left) {
                    if let Some(off) = Self::scrollbar_offset_for_pos(geo, ev.position) {
                        session_drag.scroll_to_offset(off);
                        cx.notify();
                    }
                    return;
                }

                let (rows, cols) = geo.map(|g| (g.rows, g.cols)).unwrap_or((24, 80));
                let (row, col) = Self::mouse_to_cell(geo, ev.position, rows, cols);

                if dragging_sel && ev.pressed_button == Some(MouseButton::Left) {
                    session_drag.update_selection(row, col);
                    cx.notify();
                    return;
                }

                // TUI mouse drag / any-motion forwarding
                let modes = session_drag.mode_flags();
                if !ev.modifiers.shift && modes.mouse_reporting && prev_cell != Some((row, col)) {
                    let drag_btn = match ev.pressed_button {
                        Some(MouseButton::Left) if modes.mouse_drag || modes.mouse_motion => {
                            Some(TermMouseButton::Left)
                        }
                        Some(MouseButton::Middle) if modes.mouse_drag || modes.mouse_motion => {
                            Some(TermMouseButton::Middle)
                        }
                        Some(MouseButton::Right) if modes.mouse_drag || modes.mouse_motion => {
                            Some(TermMouseButton::Right)
                        }
                        None if modes.mouse_motion => Some(TermMouseButton::None),
                        _ => None,
                    };
                    if let Some(btn) = drag_btn {
                        let _ = session_drag.send_mouse_event(
                            btn,
                            TermMouseAction::Drag,
                            row,
                            col,
                            Self::to_term_mods(ev.modifiers),
                        );
                    }
                }

                // Hover hyperlink / file:line detection (only recompute when cursor enters a new cell)
                if prev_cell != Some((row, col)) {
                    let frame = session_drag.render_frame();
                    let next_link = frame
                        .lines
                        .get(row)
                        .and_then(|cells| detect_link_in_row(cells, col))
                        .map(|link| (row, link));

                    let mut changed = false;
                    if let Some(p) = this
                        .tabs
                        .get_mut(this.active_tab)
                        .and_then(|t| t.panes.get_mut(pane_ix))
                    {
                        p.last_hover_cell = Some((row, col));
                        if p.hovered_link != next_link {
                            p.hovered_link = next_link;
                            changed = true;
                        }
                    }
                    if changed {
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseUpEvent, _, cx| {
                    let was_sb = this
                        .tabs
                        .get_mut(this.active_tab)
                        .and_then(|t| t.panes.get_mut(pane_ix))
                        .map(|p| {
                            let sb = p.dragging_scrollbar;
                            p.dragging_selection = false;
                            p.dragging_scrollbar = false;
                            sb
                        })
                        .unwrap_or(false);
                    if was_sb {
                        cx.notify();
                        return;
                    }
                    let modes = session_up_l.mode_flags();
                    if !ev.modifiers.shift && modes.mouse_reporting {
                        let geo = *geo_up_l.lock();
                        let (rows, cols) = geo.map(|g| (g.rows, g.cols)).unwrap_or((24, 80));
                        let (row, col) = Self::mouse_to_cell(geo, ev.position, rows, cols);
                        let _ = session_up_l.send_mouse_event(
                            TermMouseButton::Left,
                            TermMouseAction::Release,
                            row,
                            col,
                            Self::to_term_mods(ev.modifiers),
                        );
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(move |_, ev: &MouseUpEvent, _, _| {
                    let modes = session_up_m.mode_flags();
                    if !ev.modifiers.shift && modes.mouse_reporting {
                        let geo = *geo_up_m.lock();
                        let (rows, cols) = geo.map(|g| (g.rows, g.cols)).unwrap_or((24, 80));
                        let (row, col) = Self::mouse_to_cell(geo, ev.position, rows, cols);
                        let _ = session_up_m.send_mouse_event(
                            TermMouseButton::Middle,
                            TermMouseAction::Release,
                            row,
                            col,
                            Self::to_term_mods(ev.modifiers),
                        );
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(move |_, ev: &MouseUpEvent, _, _| {
                    let modes = session_up_r.mode_flags();
                    if !ev.modifiers.shift && modes.mouse_reporting {
                        let geo = *geo_up_r.lock();
                        let (rows, cols) = geo.map(|g| (g.rows, g.cols)).unwrap_or((24, 80));
                        let (row, col) = Self::mouse_to_cell(geo, ev.position, rows, cols);
                        let _ = session_up_r.send_mouse_event(
                            TermMouseButton::Right,
                            TermMouseAction::Release,
                            row,
                            col,
                            Self::to_term_mods(ev.modifiers),
                        );
                    }
                }),
            )
            .on_scroll(cx.listener(move |_, ev: &ScrollEvent, _, cx| {
                let delta_y = match ev.delta {
                    ScrollDelta::Lines(pt) => (pt.y * 3.0).round() as i32,
                    ScrollDelta::Pixels(pt) => (f32::from(pt.y) / 16.0).round() as i32,
                };
                if delta_y == 0 {
                    return;
                }
                let modes = session_scroll.mode_flags();
                if !ev.modifiers.shift && modes.mouse_reporting {
                    let geo = *geo_scroll.lock();
                    let (rows, cols) = geo.map(|g| (g.rows, g.cols)).unwrap_or((24, 80));
                    let (row, col) = Self::mouse_to_cell(geo, ev.position, rows, cols);
                    let btn = if delta_y > 0 {
                        TermMouseButton::WheelUp
                    } else {
                        TermMouseButton::WheelDown
                    };
                    let steps = (delta_y.unsigned_abs() as usize).clamp(1, 5);
                    for _ in 0..steps {
                        let _ = session_scroll.send_mouse_event(
                            btn,
                            TermMouseAction::Press,
                            row,
                            col,
                            Self::to_term_mods(ev.modifiers),
                        );
                    }
                } else if !ev.modifiers.shift && modes.alt_screen {
                    // Alternate scroll: send Up/Down arrow keys in `less`, `man`, `git log`
                    let key = if delta_y > 0 { "up" } else { "down" };
                    if let Some(seq) = encode_terminal_key(key, None, false, false, false, modes.app_cursor) {
                        let steps = (delta_y.unsigned_abs() as usize).clamp(1, 5);
                        let mut buf = Vec::with_capacity(seq.len() * steps);
                        for _ in 0..steps {
                            buf.extend_from_slice(&seq);
                        }
                        let _ = session_scroll.write_input(&buf);
                    }
                } else {
                    session_scroll.scroll_display(delta_y);
                }
                cx.notify();
            }))
            .child(
                // Native GPU Canvas renderer: exact monospace cell metrics, Nerd Font/CJK fallbacks,
                // cell-aligned glyph painting, search match highlights, link underlines, and scrollbar!
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        let base_font = Font {
                            family: font_family.clone(),
                            features: FontFeatures::default(),
                            fallbacks: Some(terminal_font_fallbacks(window)),
                            weight: FontWeight::NORMAL,
                            style: FontStyle::Normal,
                        };
                        let font_px = px(font_size);
                        let font_id = window.text_system().resolve_font(&base_font);
                        let measured_w = f32::from(
                            window.text_system().layout_width(font_id, font_px, 'M'),
                        );
                        let cell_w = if measured_w > 2.0 {
                            measured_w
                        } else {
                            font_size * 0.6
                        };
                        let cell_h = (font_size * 1.38).round().max(12.0);

                        // Dynamic auto-reflow reserving a stable right gutter for the scrollbar
                        let avail_w = (f32::from(bounds.size.width) - SCROLLBAR_GUTTER).max(0.0);
                        let avail_h = f32::from(bounds.size.height);
                        if avail_w > cell_w * 4.0 && avail_h > cell_h {
                            let target_cols = ((avail_w / cell_w).floor() as usize).clamp(10, 500);
                            let target_rows = ((avail_h / cell_h).floor() as usize).clamp(2, 200);
                            session_paint.resize(target_cols, target_rows);
                        }

                        // Register native IME input handler for the active terminal pane
                        if is_active {
                            window.handle_input(
                                &focus_handle,
                                ElementInputHandler::new(bounds, entity_handle.clone()),
                                cx,
                            );
                        }

                        let frame = session_paint.render_frame();
                        *geo_paint.lock() = Some(PaneGeometry {
                            bounds,
                            cell_w,
                            cell_h,
                            rows: frame.rows,
                            cols: frame.cols,
                            cursor_row: frame.cursor_row,
                            cursor_col: frame.cursor_col,
                            history_size: frame.history_size,
                            display_offset: frame.display_offset,
                        });

                        paint_terminal_canvas(
                            &frame,
                            bounds,
                            &base_font,
                            font_px,
                            cell_w,
                            cell_h,
                            fg_default,
                            bg_default,
                            preedit.as_deref(),
                            &search_hits,
                            active_search_idx,
                            hovered_link.as_ref().map(|(r, l)| (*r, l)),
                            dragging_scrollbar,
                            window,
                            cx,
                        );
                    },
                )
                .size_full(),
            )
            .when(scrolled_up_lines > 0, |d| {
                d.child(
                    div()
                        .id(("term-scroll-bottom", pane_ix))
                        .absolute()
                        .right(px(16.0))
                        .bottom(px(8.0))
                        .px_2()
                        .py(px(2.0))
                        .rounded_sm()
                        .bg(pill_bg)
                        .border_1()
                        .border_color(split_border)
                        .text_xs()
                        .text_color(pill_fg)
                        .shadow_sm()
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_, _, _, cx| {
                                cx.stop_propagation();
                                session_bottom.scroll_to_bottom();
                                cx.notify();
                            }),
                        )
                        .child(format!("↓ Bottom ({scrolled_up_lines})")),
                )
            })
            .into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_terminal_canvas(
    frame: &TerminalFrame,
    bounds: Bounds<Pixels>,
    base_font: &Font,
    font_px: Pixels,
    cell_w: f32,
    cell_h: f32,
    default_fg: Hsla,
    default_bg: Hsla,
    ime_preedit: Option<&str>,
    search_hits: &[TerminalSearchHit],
    active_search_idx: usize,
    hovered_link: Option<(usize, &DetectedTerminalLink)>,
    scrollbar_dragging: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let line_height = px(cell_h);
    let sel_bg = hsla(0.59, 0.65, 0.35, 0.62);
    let match_bg = hsla(0.11, 0.85, 0.46, 0.34);
    let active_match_bg = hsla(0.08, 0.95, 0.52, 0.64);
    let link_underline_color: Hsla = rgb(0x61afef).into();

    let paint_segment = |seg_col: usize,
                         seg_text: &mut String,
                         seg_runs: &mut Vec<TextRun>,
                         row_y: Pixels,
                         window: &mut Window,
                         cx: &mut App| {
        if seg_text.is_empty() || seg_runs.is_empty() {
            seg_text.clear();
            seg_runs.clear();
            return;
        }
        let text = std::mem::take(seg_text);
        let runs = std::mem::take(seg_runs);
        if !text.trim_end().is_empty() {
            let shaped = window
                .text_system()
                .shape_line(text.into(), font_px, &runs, None);
            let x = bounds.origin.x + px(seg_col as f32 * cell_w);
            let _ = shaped.paint(
                point(x, row_y),
                line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
    };

    for (row_idx, cells) in frame.lines.iter().enumerate() {
        let row_y = bounds.origin.y + px(row_idx as f32 * cell_h);
        let history_line = row_idx as i32 - frame.display_offset as i32;

        // Pass 1: paint non-default cell background quads & selection highlights (run-merged)
        let mut bg_run_start: Option<(usize, Hsla)> = None;
        for cell in cells {
            let mut bg = if cell.bg == TermColor::DefaultBg {
                None
            } else {
                Some(resolve_term_color(cell.bg, default_fg, default_bg))
            };
            if cell.inverse {
                bg = Some(resolve_term_color(cell.fg, default_fg, default_bg));
            } else if cell.selected {
                bg = Some(sel_bg);
            }

            match (bg_run_start, bg) {
                (Some((start_col, cur_bg)), Some(next_bg)) if cur_bg == next_bg => {
                    let _ = start_col;
                }
                (Some((start_col, cur_bg)), next) => {
                    let x = bounds.origin.x + px(start_col as f32 * cell_w);
                    let w = px((cell.col - start_col) as f32 * cell_w);
                    window.paint_quad(fill(Bounds::new(point(x, row_y), size(w, line_height)), cur_bg));
                    bg_run_start = next.map(|c| (cell.col, c));
                }
                (None, Some(c)) => {
                    bg_run_start = Some((cell.col, c));
                }
                (None, None) => {}
            }
        }
        if let Some((start_col, cur_bg)) = bg_run_start {
            let x = bounds.origin.x + px(start_col as f32 * cell_w);
            let w = px((cells.len().saturating_sub(start_col)) as f32 * cell_w);
            window.paint_quad(fill(Bounds::new(point(x, row_y), size(w, line_height)), cur_bg));
        }

        // Pass 1.5: paint scrollback search match highlights on this visible row
        if !search_hits.is_empty() {
            for (hit_idx, hit) in search_hits.iter().enumerate() {
                if hit.history_line != history_line {
                    continue;
                }
                let start = hit.col_start.min(frame.cols);
                let end = hit.col_end.clamp(start + 1, frame.cols);
                let x = bounds.origin.x + px(start as f32 * cell_w);
                let w = px((end - start) as f32 * cell_w);
                let bg = if hit_idx == active_search_idx {
                    active_match_bg
                } else {
                    match_bg
                };
                window.paint_quad(fill(Bounds::new(point(x, row_y), size(w, line_height)), bg));
            }
        }

        // Pass 2: cell-grid-aligned text painting.
        // Batches contiguous narrow ASCII/Latin cells for high speed, while anchoring
        // wide CJK/Emoji and PUA/Nerd Font/Powerline glyphs at exact `col * cell_w`!
        let mut seg_start_col: usize = 0;
        let mut seg_next_col: usize = 0;
        let mut seg_text = String::with_capacity(cells.len());
        let mut seg_runs: Vec<TextRun> = Vec::new();

        for cell in cells {
            if cell.wide_spacer {
                continue;
            }
            let (font, fg, underline, strikethrough) = cell_text_style(cell, base_font, default_fg, default_bg);
            let ch = cell.c;

            // Anchor wide chars and PUA/Nerd Font/Emoji glyphs at their exact cell grid X coordinate
            if cell.wide || is_grid_anchored_glyph(ch) {
                paint_segment(seg_start_col, &mut seg_text, &mut seg_runs, row_y, window, cx);
                if ch != ' ' || underline.is_some() || strikethrough.is_some() {
                    let s = ch.to_string();
                    let run = TextRun {
                        len: s.len(),
                        font,
                        color: fg,
                        background_color: None,
                        underline,
                        strikethrough,
                    };
                    let shaped = window
                        .text_system()
                        .shape_line(s.into(), font_px, &[run], None);
                    let x = bounds.origin.x + px(cell.col as f32 * cell_w);
                    let _ = shaped.paint(
                        point(x, row_y),
                        line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
                seg_start_col = cell.col + if cell.wide { 2 } else { 1 };
                seg_next_col = seg_start_col;
                continue;
            }

            if seg_text.is_empty() {
                seg_start_col = cell.col;
                seg_next_col = cell.col;
            } else if cell.col != seg_next_col {
                paint_segment(seg_start_col, &mut seg_text, &mut seg_runs, row_y, window, cx);
                seg_start_col = cell.col;
                seg_next_col = cell.col;
            }

            let ch_len = ch.len_utf8();
            seg_text.push(ch);
            seg_next_col += 1;

            if let Some(last) = seg_runs.last_mut() {
                if last.color == fg
                    && last.font.weight == font.weight
                    && last.font.style == font.style
                    && last.underline == underline
                    && last.strikethrough == strikethrough
                {
                    last.len += ch_len;
                    continue;
                }
            }
            seg_runs.push(TextRun {
                len: ch_len,
                font,
                color: fg,
                background_color: None,
                underline,
                strikethrough,
            });
        }
        paint_segment(seg_start_col, &mut seg_text, &mut seg_runs, row_y, window, cx);

        // Pass 2.5: hovered hyperlink / file:line underline
        if let Some((h_row, link)) = hovered_link {
            if h_row == row_idx {
                let start = link.start_col.min(frame.cols);
                let end = (link.end_col + 1).clamp(start + 1, frame.cols);
                let x = bounds.origin.x + px(start as f32 * cell_w);
                let w = px((end - start) as f32 * cell_w);
                window.paint_quad(fill(
                    Bounds::new(point(x, row_y + line_height - px(2.0)), size(w, px(1.5))),
                    link_underline_color,
                ));
            }
        }
    }

    // Pass 3: paint cursor (Block / Beam / Underline)
    if frame.cursor_visible && frame.cursor_row < frame.rows && frame.cursor_col < frame.cols {
        let cx_x = bounds.origin.x + px(frame.cursor_col as f32 * cell_w);
        let cy_y = bounds.origin.y + px(frame.cursor_row as f32 * cell_h);
        let cursor_color = hsla(0.58, 0.85, 0.72, 0.78);
        let cursor_bounds = match frame.cursor_shape {
            CursorShape::Beam => Bounds::new(point(cx_x, cy_y), size(px(2.0), line_height)),
            CursorShape::Underline => Bounds::new(
                point(cx_x, cy_y + line_height - px(2.0)),
                size(px(cell_w), px(2.0)),
            ),
            _ => Bounds::new(point(cx_x, cy_y), size(px(cell_w), line_height)),
        };
        window.paint_quad(fill(cursor_bounds, cursor_color));

        // Pass 4: paint live CJK IME preedit composition overlay right at the cursor!
        if let Some(preedit) = ime_preedit {
            if !preedit.is_empty() {
                let run = TextRun {
                    len: preedit.len(),
                    font: base_font.clone(),
                    color: rgb(0xffffff).into(),
                    background_color: None,
                    underline: Some(UnderlineStyle {
                        thickness: px(1.5),
                        color: Some(rgb(0x61afef).into()),
                        wavy: false,
                    }),
                    strikethrough: None,
                };
                let shaped = window
                    .text_system()
                    .shape_line(preedit.to_string().into(), font_px, &[run], None);
                window.paint_quad(fill(
                    Bounds::new(point(cx_x, cy_y), size(shaped.width + px(4.0), line_height)),
                    rgb(0x28324a),
                ));
                let _ = shaped.paint(
                    point(cx_x + px(2.0), cy_y),
                    line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        }
    }

    // Pass 5: paint visible right-edge scrollbar whenever scrollback history exists
    if frame.history_size > 0 {
        let track_h = f32::from(bounds.size.height).max(1.0);
        let track_x = bounds.origin.x + bounds.size.width - px(7.0);
        let track_w = px(6.0);
        window.paint_quad(fill(
            Bounds::new(point(track_x, bounds.origin.y), size(track_w, bounds.size.height)),
            hsla(0.0, 0.0, 1.0, 0.05),
        ));

        let total_lines = (frame.rows + frame.history_size) as f32;
        let thumb_h = ((frame.rows as f32 / total_lines) * track_h).clamp(22.0, track_h);
        let scrollable_px = (track_h - thumb_h).max(0.0);
        let top_ratio = 1.0 - (frame.display_offset as f32 / frame.history_size as f32).clamp(0.0, 1.0);
        let thumb_y = bounds.origin.y + px(top_ratio * scrollable_px);
        let thumb_color = if scrollbar_dragging {
            hsla(0.58, 0.65, 0.65, 0.85)
        } else {
            hsla(0.0, 0.0, 0.78, 0.42)
        };
        window.paint_quad(fill(
            Bounds::new(point(track_x, thumb_y), size(track_w, px(thumb_h))),
            thumb_color,
        ));
    }
}

fn cell_text_style(
    cell: &RenderCell,
    base_font: &Font,
    default_fg: Hsla,
    default_bg: Hsla,
) -> (Font, Hsla, Option<UnderlineStyle>, Option<StrikethroughStyle>) {
    let mut fg = resolve_term_color(cell.fg, default_fg, default_bg);
    if cell.inverse {
        fg = if cell.bg == TermColor::DefaultBg {
            default_bg
        } else {
            resolve_term_color(cell.bg, default_fg, default_bg)
        };
    }
    if cell.dim {
        fg = fg.opacity(0.6);
    }

    let mut font = base_font.clone();
    if cell.bold {
        font.weight = FontWeight::BOLD;
    }
    if cell.italic {
        font.style = FontStyle::Italic;
    }
    let underline = if cell.underline || cell.hyperlink_uri.is_some() {
        Some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(fg),
            wavy: false,
        })
    } else {
        None
    };
    let strikethrough = if cell.strikeout {
        Some(StrikethroughStyle {
            thickness: px(1.0),
            color: Some(fg),
        })
    } else {
        None
    };
    (font, fg, underline, strikethrough)
}

fn resolve_term_color(color: TermColor, default_fg: Hsla, default_bg: Hsla) -> Hsla {
    match color {
        TermColor::DefaultFg => default_fg,
        TermColor::DefaultBg => default_bg,
        TermColor::Rgb(r, g, b) => {
            rgba(((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | 0xff).into()
        }
        TermColor::Indexed(idx) => indexed_color_to_hsla(idx),
    }
}

fn indexed_color_to_hsla(idx: u8) -> Hsla {
    const ANSI16: [u32; 16] = [
        0x1e222a, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xdce0e8, 0x5c6370,
        0xf28b94, 0xb5e890, 0xf7d794, 0x82c6ff, 0xdda0f0, 0x76d7e3, 0xffffff,
    ];
    if idx < 16 {
        return rgb(ANSI16[idx as usize]).into();
    }
    if idx < 232 {
        let v = idx - 16;
        let r = (v / 36) * 51;
        let g = ((v % 36) / 6) * 51;
        let b = (v % 6) * 51;
        return rgba(((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | 0xff).into();
    }
    let gray = 8 + (idx - 232) * 10;
    rgba(((gray as u32) << 24) | ((gray as u32) << 16) | ((gray as u32) << 8) | 0xff).into()
}

impl Render for TerminalPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let context_menu_el = self.render_context_menu(window, cx);
        let theme = cx.theme();
        let profiles = self.workbench.read(cx).terminal_profiles.clone();
        let mono_font = self.workbench.read(cx).config.terminal.font_family.clone();
        let font_size = self.workbench.read(cx).config.terminal.font_size;
        let active_cwd = self
            .active_session()
            .and_then(|s| s.current_cwd())
            .unwrap_or_default();
        let hover_link_hint = self
            .tabs
            .get(self.active_tab)
            .and_then(|t| t.panes.get(t.active_pane))
            .and_then(|p| p.hovered_link.as_ref())
            .map(|(_, link)| format!("Ctrl+Click: {}", link.display));

        let profile_dropdown: Option<AnyElement> = if self.profile_menu_open {
            let bg = theme.background;
            let border = theme.border;
            let list_active = theme.list_active;
            let fg = theme.foreground;
            let muted = theme.muted_foreground;
            let prof_items: Vec<AnyElement> = profiles
                .iter()
                .enumerate()
                .map(|(pi, prof)| {
                    let prof_clone = prof.clone();
                    let name = prof.name.clone();
                    let badge = match prof.kind {
                        ShellKind::Wsl { .. } => "WSL",
                        ShellKind::Pwsh => "PS7",
                        ShellKind::PowerShell => "PS",
                        ShellKind::Cmd => "CMD",
                        ShellKind::Bash => "Bash",
                        ShellKind::Zsh => "Zsh",
                        ShellKind::Fish => "Fish",
                        ShellKind::Custom => "Shell",
                    };
                    h_flex()
                        .id(("term-prof-item", pi))
                        .px_2()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .rounded_sm()
                        .cursor_pointer()
                        .hover(move |s| s.bg(list_active))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.profile_menu_open = false;
                                this.spawn_new_tab(Some(prof_clone.clone()), cx);
                            }),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .overflow_hidden()
                                .child(Icon::new(IconName::Terminal).xsmall().text_color(muted))
                                .child(div().text_xs().text_color(fg).truncate().child(name)),
                        )
                        .child(div().text_xs().text_color(muted).child(badge))
                        .into_any_element()
                })
                .collect();

            Some(
                div()
                    .absolute()
                    .inset_0()
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.profile_menu_open = false;
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        v_flex()
                            .id("term-profile-dropdown")
                            .absolute()
                            .top(px(30.0))
                            .left(px(8.0))
                            .w(px(230.0))
                            .max_h(px(240.0))
                            .overflow_y_scroll()
                            .p_1()
                            .gap(px(2.0))
                            .rounded_md()
                            .bg(bg)
                            .border_1()
                            .border_color(border)
                            .shadow_lg()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                div()
                                    .px_2()
                                    .py(px(2.0))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(muted)
                                    .child("New Terminal Profile"),
                            )
                            .children(prof_items),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        let status_right = hover_link_hint
            .or_else(|| self.notice.clone())
            .unwrap_or_default();

        let search_count_label = if self.search_hits.is_empty() {
            "0 hits".to_string()
        } else {
            format!("{} / {}", self.active_search_idx + 1, self.search_hits.len())
        };

        v_flex()
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev, window, cx| {
                this.handle_key_down(ev, window, cx);
            }))
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                // Modern Pill Tab Bar + Compact Lucide Icon Action Cluster
                h_flex()
                    .w_full()
                    .h(px(crate::ui::HEADER_HEIGHT))
                    .px(px(6.0))
                    .gap_2()
                    .bg(theme.tab_bar)
                    .border_b_1()
                    .border_color(theme.border.opacity(0.75))
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap(px(3.0))
                            .items_center()
                            .children(self.tabs.iter().enumerate().map(|(ix, tab)| {
                                let active = ix == self.active_tab;
                                let title = tab
                                    .panes
                                    .get(tab.active_pane)
                                    .map(|p| {
                                        p.custom_title
                                            .clone()
                                            .unwrap_or_else(|| p.session.title())
                                    })
                                    .unwrap_or_else(|| "Terminal".into());
                                let hover_bg = theme.list_hover;
                                h_flex()
                                    .id(("term-tab", ix))
                                    .px(px(8.0))
                                    .h(px(26.0))
                                    .gap(px(5.0))
                                    .rounded_md()
                                    .items_center()
                                    .cursor_pointer()
                                    .bg(if active {
                                        theme.tab_active
                                    } else {
                                        transparent_black()
                                    })
                                    .when(active, |t| {
                                        t.border_1().border_color(theme.border.opacity(0.85))
                                    })
                                    .hover(move |s| {
                                        if active {
                                            s
                                        } else {
                                            s.bg(hover_bg)
                                        }
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.active_tab = ix;
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Middle,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.close_tab(ix, cx);
                                        }),
                                    )
                                    .child(
                                        Icon::new(IconName::Terminal).xsmall().text_color(
                                            if active {
                                                theme.primary
                                            } else {
                                                theme.muted_foreground
                                            },
                                        ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(if active {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if active {
                                                theme.tab_active_foreground
                                            } else {
                                                theme.tab_foreground
                                            })
                                            .child(title),
                                    )
                                    .child(
                                        Button::new(("term-tab-ren", ix))
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .icon(IconName::Pencil)
                                            .tooltip("Rename terminal tab")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.renaming_tab = Some(ix);
                                                this.rename_input
                                                    .update(cx, |i, cx| i.set_value("", window, cx));
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new(("term-tab-x", ix))
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .icon(IconName::X)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.close_tab(ix, cx);
                                            })),
                                    )
                            }))
                            .child(
                                h_flex()
                                    .ml(px(2.0))
                                    .items_center()
                                    .rounded_md()
                                    .bg(theme.secondary.opacity(0.6))
                                    .border_1()
                                    .border_color(theme.border.opacity(0.75))
                                    .child(
                                        Button::new("term-new-default")
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .icon(IconName::Plus)
                                            .tooltip("New Terminal (default shell)")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.profile_menu_open = false;
                                                this.spawn_new_tab(None, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("term-new-menu")
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .icon(IconName::ChevronDown)
                                            .tooltip("Select shell profile (PowerShell, CMD, WSL...)")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.profile_menu_open = !this.profile_menu_open;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap(px(2.0))
                            .items_center()
                            .child(
                                Button::new("term-find")
                                    .xsmall()
                                    .cursor_pointer()
                                    .when(self.show_search, |b| b.primary())
                                    .when(!self.show_search, |b| b.ghost())
                                    .icon(IconName::Search)
                                    .tooltip("Find in Scrollback (Ctrl+Shift+F)")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if this.show_search {
                                            this.close_search(window, cx);
                                        } else {
                                            this.open_search(window, cx);
                                        }
                                    })),
                            )
                            .child(
                                crate::ui::icon_btn(
                                    "term-split-h",
                                    IconName::Columns2,
                                    "Split Horizontally",
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.split_active_tab(SplitLayout::Horizontal, cx);
                                })),
                            )
                            .child(
                                crate::ui::icon_btn(
                                    "term-split-v",
                                    IconName::Rows2,
                                    "Split Vertically",
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.split_active_tab(SplitLayout::Vertical, cx);
                                })),
                            )
                            .child(crate::ui::toolbar_divider(theme))
                            .child({
                                let clear_buf_tip = {
                                    let wb = self.workbench.read(cx);
                                    let spec = wb.config.keybinding_for("terminal.clear_buffer").unwrap_or(
                                        if cfg!(target_os = "macos") { "cmd-k" } else { "ctrl-shift-k" }
                                    );
                                    format!(
                                        "Clear Buffer & Snapshot ({}) — adapts to PowerShell/CMD/WSL/Bash",
                                        format_keystroke_display(spec)
                                    )
                                };
                                crate::ui::icon_btn(
                                    "term-clear-buf",
                                    IconName::Eraser,
                                    clear_buf_tip,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_active_buffer(cx);
                                }))
                            })
                            .child(
                                crate::ui::icon_btn(
                                    "term-restart",
                                    IconName::RotateCcw,
                                    "Restart Shell (more actions in right-click menu)",
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(s) = this.active_session() {
                                        let _ = s.restart_shell();
                                        cx.notify();
                                    }
                                })),
                            )
                            .child(
                                crate::ui::icon_btn(
                                    "term-snap",
                                    IconName::Camera,
                                    "Save reflow-preserving terminal snapshot",
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.save_all_snapshots(cx);
                                    this.notice = Some("Saved terminal snapshots".into());
                                    cx.notify();
                                })),
                            ),
                    ),
            )
            .when(self.renaming_tab.is_some(), |this| {
                this.child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .gap_2()
                        .bg(theme.secondary)
                        .border_b_1()
                        .border_color(theme.border)
                        .child(div().w(px(220.0)).child(Input::new(&self.rename_input).small()))
                        .child(
                            Button::new("term-ren-cancel")
                                .xsmall()
                                .ghost()
                                .cursor_pointer()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.renaming_tab = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when(self.show_search, |this| {
                this.child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .gap_1()
                        .items_center()
                        .bg(theme.secondary)
                        .border_b_1()
                        .border_color(theme.border)
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            if ev.keystroke.key == "escape" {
                                cx.stop_propagation();
                                this.close_search(window, cx);
                            }
                        }))
                        .child(div().w(px(240.0)).child(Input::new(&self.search_input).small()))
                        .child(
                            Button::new("term-search-case")
                                .xsmall()
                                .cursor_pointer()
                                .when(self.search_case_sensitive, |b| b.primary())
                                .when(!self.search_case_sensitive, |b| b.ghost())
                                .label("Aa")
                                .tooltip("Toggle case sensitivity")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.search_case_sensitive = !this.search_case_sensitive;
                                    let q = this.search_input.read(cx).value().to_string();
                                    this.run_search(&q, false, cx);
                                })),
                        )
                        .child(
                            crate::ui::icon_btn(
                                "term-search-prev",
                                IconName::ChevronUp,
                                "Previous (older) match",
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.jump_search_hit(-1, cx);
                            })),
                        )
                        .child(
                            crate::ui::icon_btn(
                                "term-search-next",
                                IconName::ChevronDown,
                                "Next (newer) match",
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.jump_search_hit(1, cx);
                            })),
                        )
                        .child(crate::ui::pill_badge(
                            search_count_label,
                            theme.muted_foreground,
                            theme.tab_bar,
                        ))
                        .child(
                            crate::ui::icon_btn(
                                "term-search-close",
                                IconName::X,
                                "Close search (Esc)",
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_search(window, cx);
                            })),
                        ),
                )
            })
            .when(!active_cwd.is_empty() || !status_right.is_empty(), |this| {
                this.child(
                    h_flex()
                        .px_2()
                        .py(px(2.0))
                        .justify_between()
                        .gap_2()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .border_b_1()
                        .border_color(theme.border)
                        .child(div().truncate().child(active_cwd))
                        .child(div().truncate().child(status_right)),
                )
            })
            .child(match self.tabs.get(self.active_tab) {
                None => div()
                    .flex_1()
                    .p_4()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No active terminal. Click + above to start one.")
                    .into_any_element(),
                Some(tab) => {
                    let active_pane_ix = tab.active_pane;
                    let is_split = tab.panes.len() > 1;
                    let rendered_panes: Vec<AnyElement> = tab
                        .panes
                        .iter()
                        .enumerate()
                        .map(|(pi, pane)| {
                            self.render_pane(
                                pi,
                                pane,
                                pi == active_pane_ix,
                                is_split,
                                &mono_font,
                                font_size,
                                cx,
                            )
                        })
                        .collect();

                    match tab.split {
                        SplitLayout::Vertical => v_flex()
                            .flex_1()
                            .size_full()
                            .gap_1()
                            .children(rendered_panes)
                            .into_any_element(),
                        SplitLayout::Single | SplitLayout::Horizontal => h_flex()
                            .flex_1()
                            .size_full()
                            .gap_1()
                            .children(rendered_panes)
                            .into_any_element(),
                    }
                }
            })
            .when_some(profile_dropdown, |this, menu| this.child(menu))
            .when_some(context_menu_el, |this, menu| this.child(menu))
    }
}
