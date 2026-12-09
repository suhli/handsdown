use crate::state::{DraggedTreePath, WorkbenchEvent, WorkbenchModel};
use alacritty_terminal::vte::ansi::CursorShape;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::{ShellKind, TerminalProfile, WslBackend, format_dropped_paths};
use hd_terminal::{
    TermColor, TerminalFrame, TerminalSearchHit, TerminalSession, load_snapshot, save_snapshot,
    snapshot_dir,
};
use parking_lot::Mutex;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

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
    cursor_row: usize,
    cursor_col: usize,
}

pub struct TerminalPane {
    pub session: Arc<TerminalSession>,
    pub custom_title: Option<String>,
    pub last_rendered_gen: u64,
    pub dragging_selection: bool,
    geometry: Arc<Mutex<Option<PaneGeometry>>>,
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
    rename_input: Entity<InputState>,
    renaming_tab: Option<usize>,
    profile_menu_open: bool,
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
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let q = input.read(cx).value().to_string();
                this.run_search(&q, cx);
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
            rename_input,
            renaming_tab: None,
            profile_menu_open: false,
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
                    panes: vec![TerminalPane {
                        session: Arc::new(session),
                        custom_title: restored.as_ref().map(|s| s.tab_title.clone()),
                        last_rendered_gen: 0,
                        dragging_selection: false,
                        geometry: Arc::new(Mutex::new(None)),
                    }],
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
        if let Some(ref def_id) = wb.config.terminal.default_profile_id {
            if let Some(p) = wb.terminal_profiles.iter().find(|p| &p.id == def_id) {
                return p.clone();
            }
        }
        if let Some(hd_core::WorkspaceEnv::Wsl { distro, .. }) =
            wb.active_workspace().map(|w| &w.env)
        {
            if let Some(p) = wb.terminal_profiles.iter().find(|p| {
                matches!(&p.kind, ShellKind::Wsl { distro: d } if d.eq_ignore_ascii_case(distro))
            }) {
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
                    panes: vec![TerminalPane {
                        session: Arc::new(session),
                        custom_title,
                        last_rendered_gen: 0,
                        dragging_selection: false,
                        geometry: Arc::new(Mutex::new(None)),
                    }],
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
                tab.panes.push(TerminalPane {
                    session: Arc::new(session),
                    custom_title: None,
                    last_rendered_gen: 0,
                    dragging_selection: false,
                    geometry: Arc::new(Mutex::new(None)),
                });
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
            session.clear_buffer(Some(&snapshot_dir()));
            self.notice = Some("Cleared buffer & saved snapshot (shell still running)".into());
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

    fn run_search(&mut self, query: &str, cx: &mut Context<Self>) {
        if let Some(session) = self.active_session() {
            self.search_hits = session.search_history(query, false, 100);
            self.notice = Some(format!("{} scrollback matches", self.search_hits.len()));
        }
        cx.notify();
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

    fn handle_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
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

        // Context-aware Terminal shortcuts
        if ctrl && shift && ks.key.eq_ignore_ascii_case("c") {
            if let Some(sel) = session.selected_text() {
                cx.write_to_clipboard(ClipboardItem::new_string(sel));
                session.clear_selection();
                self.notice = Some("Copied selection".into());
                cx.notify();
            }
            return;
        }
        if ctrl && shift && ks.key.eq_ignore_ascii_case("k") {
            self.clear_active_buffer(cx);
            return;
        }
        if ctrl && !shift && !alt && ks.key.eq_ignore_ascii_case("c") {
            if let Ok(Some(copied)) = session.handle_ctrl_c() {
                cx.write_to_clipboard(ClipboardItem::new_string(copied));
                self.notice = Some("Copied selection".into());
                cx.notify();
            }
            return;
        }
        if ctrl && !shift && !alt && ks.key.eq_ignore_ascii_case("v") {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let _ = session.paste_text(&text);
                }
            }
            return;
        }

        let seq: Option<Vec<u8>> = match ks.key.as_str() {
            "enter" => Some(b"\r".to_vec()),
            "backspace" => Some(vec![0x7f]),
            "tab" => Some(if shift { b"\x1b[Z".to_vec() } else { b"\t".to_vec() }),
            "escape" => Some(vec![0x1b]),
            "up" => Some(b"\x1b[A".to_vec()),
            "down" => Some(b"\x1b[B".to_vec()),
            "right" => Some(b"\x1b[C".to_vec()),
            "left" => Some(b"\x1b[D".to_vec()),
            "home" => Some(b"\x1b[H".to_vec()),
            "end" => Some(b"\x1b[F".to_vec()),
            "pageup" => Some(b"\x1b[5~".to_vec()),
            "pagedown" => Some(b"\x1b[6~".to_vec()),
            "delete" => Some(b"\x1b[3~".to_vec()),
            "insert" => Some(b"\x1b[2~".to_vec()),
            "f1" => Some(b"\x1bOP".to_vec()),
            "f2" => Some(b"\x1bOQ".to_vec()),
            "f3" => Some(b"\x1bOR".to_vec()),
            "f4" => Some(b"\x1bOS".to_vec()),
            key if ctrl && key.len() == 1 => {
                let b = key.as_bytes()[0].to_ascii_lowercase();
                if b.is_ascii_lowercase() {
                    Some(vec![b - b'a' + 1])
                } else {
                    None
                }
            }
            // Note: Printable text with alt is handled here; plain printable text also works via EntityInputHandler
            _ if alt => ks.key_char.as_ref().map(|s| {
                let mut v = vec![0x1b];
                v.extend_from_slice(s.as_bytes());
                v
            }),
            _ => None,
        };

        if let Some(bytes) = seq {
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
        self.record_snapshot_ids(cx);
        self.sync_terminal_count(cx);
        cx.notify();
    }

    fn mouse_to_cell(geo: Option<PaneGeometry>, pos: Point<Pixels>, rows: usize, cols: usize) -> (usize, usize) {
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
        let session_drag = Arc::clone(&pane.session);
        let geo_paint = Arc::clone(&pane.geometry);
        let geo_click = Arc::clone(&pane.geometry);
        let geo_drag = Arc::clone(&pane.geometry);
        let focus_handle = self.focus_handle.clone();
        let entity_handle = cx.entity();
        let preedit = if is_active {
            self.ime_preedit.clone()
        } else {
            None
        };
        let font_family: SharedString = mono_font.to_string().into();

        let bg_default: Hsla = rgb(0x111318).into();
        let fg_default: Hsla = rgb(0xe4e8f0).into();
        let split_border = cx.theme().border;

        div()
            .id(("term-pane", pane_ix))
            .flex_1()
            .size_full()
            .overflow_hidden()
            .bg(bg_default)
            .cursor_text()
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
                    window.focus(&this.focus_handle, cx);
                    if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                        tab.active_pane = pane_ix;
                        if let Some(p) = tab.panes.get_mut(pane_ix) {
                            p.dragging_selection = true;
                        }
                    }
                    let frame = session_click.render_frame();
                    let (row, col) =
                        Self::mouse_to_cell(*geo_click.lock(), ev.position, frame.rows, frame.cols);
                    session_click.start_selection(row, col);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                let dragging = this
                    .tabs
                    .get(this.active_tab)
                    .and_then(|t| t.panes.get(pane_ix))
                    .map(|p| p.dragging_selection)
                    .unwrap_or(false);
                if dragging && ev.pressed_button == Some(MouseButton::Left) {
                    let frame = session_drag.render_frame();
                    let (row, col) =
                        Self::mouse_to_cell(*geo_drag.lock(), ev.position, frame.rows, frame.cols);
                    session_drag.update_selection(row, col);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, _| {
                    if let Some(p) = this
                        .tabs
                        .get_mut(this.active_tab)
                        .and_then(|t| t.panes.get_mut(pane_ix))
                    {
                        p.dragging_selection = false;
                    }
                }),
            )
            .on_scroll(cx.listener(move |_, ev: &ScrollEvent, _, cx| {
                let delta_y = match ev.delta {
                    ScrollDelta::Lines(pt) => pt.y as i32 * 3,
                    ScrollDelta::Pixels(pt) => (f32::from(pt.y) / 16.0) as i32,
                };
                if delta_y != 0 {
                    session_scroll.scroll_display(delta_y);
                    cx.notify();
                }
            }))
            .child(
                // Native GPU Canvas renderer: exact monospace cell metrics + dynamic auto-reflow on resize!
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        let base_font = Font {
                            family: font_family.clone(),
                            features: FontFeatures::default(),
                            fallbacks: None,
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

                        // Dynamic auto-reflow: resize PTY & alacritty_terminal whenever pane bounds change!
                        let avail_w = f32::from(bounds.size.width);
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
                            cursor_row: frame.cursor_row,
                            cursor_col: frame.cursor_col,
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
                            window,
                            cx,
                        );
                    },
                )
                .size_full(),
            )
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
    window: &mut Window,
    cx: &mut App,
) {
    let line_height = px(cell_h);
    let sel_bg = hsla(0.59, 0.65, 0.35, 0.62);

    for (row_idx, cells) in frame.lines.iter().enumerate() {
        let row_y = bounds.origin.y + px(row_idx as f32 * cell_h);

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

        // Pass 2: build styled TextRuns for the entire row and shape/paint in ONE call per row!
        let mut row_text = String::with_capacity(cells.len());
        let mut runs: Vec<TextRun> = Vec::new();
        for cell in cells {
            if cell.wide_spacer {
                continue;
            }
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

            let ch = cell.c;
            let ch_len = ch.len_utf8();
            row_text.push(ch);

            if let Some(last) = runs.last_mut() {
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
            runs.push(TextRun {
                len: ch_len,
                font,
                color: fg,
                background_color: None,
                underline,
                strikethrough,
            });
        }

        if !row_text.trim_end().is_empty() {
            let shaped = window
                .text_system()
                .shape_line(row_text.into(), font_px, &runs, None);
            let _ = shaped.paint(
                point(bounds.origin.x, row_y),
                line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let profiles = self.workbench.read(cx).terminal_profiles.clone();
        let mono_font = self.workbench.read(cx).config.terminal.font_family.clone();
        let font_size = self.workbench.read(cx).config.terminal.font_size;
        let active_cwd = self
            .active_session()
            .and_then(|s| s.current_cwd())
            .unwrap_or_default();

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

        v_flex()
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev, _, cx| {
                this.handle_key_down(ev, cx);
            }))
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                h_flex()
                    .w_full()
                    .h(px(30.0))
                    .px_1()
                    .gap_1()
                    .bg(theme.tab_bar)
                    .border_b_1()
                    .border_color(theme.border)
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_1()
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
                                h_flex()
                                    .id(("term-tab", ix))
                                    .px_2()
                                    .h(px(24.0))
                                    .gap_1()
                                    .rounded_sm()
                                    .items_center()
                                    .cursor_pointer()
                                    .bg(if active { theme.tab_active } else { theme.tab_bar })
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
                                    .child(div().text_xs().child(title))
                                    .child(
                                        Button::new(("term-tab-ren", ix))
                                            .xsmall()
                                            .ghost()
                                            .cursor_pointer()
                                            .label("✎")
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
                                            .label("×")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.close_tab(ix, cx);
                                            })),
                                    )
                            }))
                            .child(
                                h_flex()
                                    .items_center()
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
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new("term-split-h")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("Split H")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.split_active_tab(SplitLayout::Horizontal, cx);
                                    })),
                            )
                            .child(
                                Button::new("term-split-v")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("Split V")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.split_active_tab(SplitLayout::Vertical, cx);
                                    })),
                            )
                            .child(
                                Button::new("term-clr-scr")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("Cls")
                                    .tooltip("Clear Screen only")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(s) = this.active_session() {
                                            s.clear_screen();
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("term-clear-buf")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("Clear Buf")
                                    .tooltip("Ctrl+Shift+K: Clear Screen, Scrollback & Saved Snapshot")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.clear_active_buffer(cx);
                                    })),
                            )
                            .child(
                                Button::new("term-reset")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("Reset")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(s) = this.active_session() {
                                            s.reset_terminal();
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("term-restart")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("Restart")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(s) = this.active_session() {
                                            let _ = s.restart_shell();
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("term-find")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("Find")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_search = !this.show_search;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("term-snap")
                                    .xsmall()
                                    .ghost()
                                    .cursor_pointer()
                                    .label("Save Snap")
                                    .tooltip("Save reflow-preserving terminal snapshot")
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
                        .gap_2()
                        .bg(theme.secondary)
                        .border_b_1()
                        .border_color(theme.border)
                        .child(div().w(px(260.0)).child(Input::new(&self.search_input).small()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("{} hits", self.search_hits.len())),
                        ),
                )
            })
            .when(!active_cwd.is_empty() || self.notice.is_some(), |this| {
                this.child(
                    h_flex()
                        .px_2()
                        .py(px(2.0))
                        .justify_between()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .border_b_1()
                        .border_color(theme.border)
                        .child(active_cwd)
                        .child(self.notice.clone().unwrap_or_default()),
                )
            })
            .child(match self.tabs.get(self.active_tab) {
                None => div()
                    .flex_1()
                    .p_4()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No active terminal. Click a shell profile above to start one.")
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
    }
}
