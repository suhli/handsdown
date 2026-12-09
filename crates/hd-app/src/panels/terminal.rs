use crate::state::{WorkbenchEvent, WorkbenchModel};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::{ShellKind, TerminalProfile, WslBackend, convert_dropped_path_with};
use hd_terminal::{
    TermColor, TerminalFrame, TerminalSearchHit, TerminalSession, load_snapshot, save_snapshot,
    snapshot_dir,
};
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitLayout {
    Single,
    Horizontal,
    Vertical,
}

pub struct TerminalPane {
    pub session: Arc<TerminalSession>,
    pub custom_title: Option<String>,
    pub last_rendered_gen: u64,
    pub dragging_selection: bool,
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

impl TerminalPanel {
    pub fn new(
        workbench: Entity<WorkbenchModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search terminal scrollback..."));

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&workbench, |this, _, ev, cx| match ev {
            WorkbenchEvent::SendPathToTerminal(path) => {
                this.insert_dropped_path(path, cx);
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

        let mut panel = Self {
            workbench,
            focus_handle,
            tabs: Vec::new(),
            active_tab: 0,
            search_input,
            show_search: false,
            search_hits: Vec::new(),
            notice: None,
            _subscriptions: subs,
        };

        // Start one terminal tab lazily using saved snapshot if available
        panel.spawn_initial_tab(cx);
        panel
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

        match TerminalSession::spawn(profile, cwd.as_deref(), 100, 26, scrollback, restored.as_ref())
        {
            Ok(session) => {
                self.tabs.push(TerminalTab {
                    panes: vec![TerminalPane {
                        session: Arc::new(session),
                        custom_title: None,
                        last_rendered_gen: 0,
                        dragging_selection: false,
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
        // Match WSL workspace automatically when workspace env is WSL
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

    pub fn spawn_new_tab(&mut self, profile_override: Option<TerminalProfile>, cx: &mut Context<Self>) {
        let profile = profile_override.unwrap_or_else(|| self.default_profile(cx));
        let cwd = self
            .workbench
            .read(cx)
            .primary_root()
            .map(|p| p.to_string_lossy().to_string());
        let scrollback = self.workbench.read(cx).config.terminal.scrollback_lines;
        match TerminalSession::spawn(profile, cwd.as_deref(), 100, 26, scrollback, None) {
            Ok(session) => {
                self.tabs.push(TerminalTab {
                    panes: vec![TerminalPane {
                        session: Arc::new(session),
                        custom_title: None,
                        last_rendered_gen: 0,
                        dragging_selection: false,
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

    pub fn active_session(&self) -> Option<Arc<TerminalSession>> {
        let tab = self.tabs.get(self.active_tab)?;
        tab.panes.get(tab.active_pane).map(|p| Arc::clone(&p.session))
    }

    /// Polled on lightweight timer tick (coalesced via atomic generation counter — zero work when idle!).
    pub fn poll_dirty(&mut self, cx: &mut Context<Self>) {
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

    pub fn insert_dropped_path(&mut self, host_path: &Path, cx: &mut Context<Self>) {
        let Some(session) = self.active_session() else {
            return;
        };
        let raw = host_path.to_string_lossy();
        let target_shell = session.profile.kind.clone();
        let converted = convert_dropped_path_with(
            &raw,
            &target_shell,
            "/mnt",
            Some(|distro: &str, p: &str| {
                WslBackend::new(distro, "/mnt").wslpath_to_linux(p)
            }),
        );
        match converted {
            Ok(quoted) => {
                // Insert path ONLY — never auto-execute!
                let _ = session.write_input(format!("{quoted} ").as_bytes());
                self.notice = Some(format!("Inserted path: {quoted}"));
            }
            Err(err) => {
                self.notice = Some(format!("Path conversion error: {err}"));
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

        // Standard VT/xterm key encoding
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
            key if ctrl && key.len() == 1 => {
                let b = key.as_bytes()[0].to_ascii_lowercase();
                if b.is_ascii_lowercase() {
                    Some(vec![b - b'a' + 1])
                } else {
                    None
                }
            }
            _ => ks.key_char.as_ref().map(|s| {
                if alt {
                    let mut v = vec![0x1b];
                    v.extend_from_slice(s.as_bytes());
                    v
                } else {
                    s.as_bytes().to_vec()
                }
            }),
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

    fn render_pane(
        &self,
        pane_ix: usize,
        pane: &TerminalPane,
        is_active: bool,
        mono_font: &str,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let frame = pane.session.render_frame();
        let session_scroll = Arc::clone(&pane.session);
        let session_click = Arc::clone(&pane.session);
        let session_drag = Arc::clone(&pane.session);
        let cell_h = (font_size * 1.38).round();
        let cell_w = (font_size * 0.62).max(6.0);

        let bg_default = rgb(0x111318);
        let fg_default = rgb(0xe4e8f0);

        let pane_border = if is_active {
            cx.theme().primary
        } else {
            cx.theme().border
        };

        div()
            .id(("term-pane", pane_ix))
            .flex_1()
            .size_full()
            .overflow_hidden()
            .bg(bg_default)
            .border_1()
            .border_color(pane_border)
            .p_1()
            .font_family(mono_font.to_string())
            .text_size(px(font_size))
            .line_height(px(cell_h))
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
                    let row = (f32::from(ev.position.y) / cell_h).max(0.0) as usize;
                    let col = (f32::from(ev.position.x) / cell_w).max(0.0) as usize;
                    session_click.start_selection(row.min(frame.rows.saturating_sub(1)), col.min(frame.cols.saturating_sub(1)));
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
                    let row = (f32::from(ev.position.y) / cell_h).max(0.0) as usize;
                    let col = (f32::from(ev.position.x) / cell_w).max(0.0) as usize;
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
            .child(render_terminal_grid(&frame, cell_h, fg_default.into(), bg_default.into()))
            .into_any_element()
    }
}

fn render_terminal_grid(
    frame: &TerminalFrame,
    row_height: f32,
    default_fg: Hsla,
    default_bg: Hsla,
) -> impl IntoElement {
    v_flex()
        .size_full()
        .children(frame.lines.iter().enumerate().map(|(row_idx, cells)| {
            // Merge adjacent cells with identical colors/style into styled runs for fast GPUI layout!
            let mut runs: Vec<(String, Hsla, Option<Hsla>, bool, bool, bool)> = Vec::new();
            for cell in cells {
                if cell.wide_spacer {
                    continue;
                }
                let is_cursor =
                    frame.cursor_visible && row_idx == frame.cursor_row && cell.col == frame.cursor_col;
                let mut fg = resolve_term_color(cell.fg, default_fg, default_bg);
                let mut bg = if cell.bg == TermColor::DefaultBg {
                    None
                } else {
                    Some(resolve_term_color(cell.bg, default_fg, default_bg))
                };
                if cell.inverse || is_cursor {
                    let old_fg = fg;
                    fg = bg.unwrap_or(default_bg);
                    bg = Some(old_fg);
                } else if cell.selected {
                    bg = Some(hsla(0.59, 0.65, 0.35, 0.65));
                }
                if cell.dim {
                    fg = fg.opacity(0.6);
                }

                if let Some(last) = runs.last_mut() {
                    if last.1 == fg
                        && last.2 == bg
                        && last.3 == cell.bold
                        && last.4 == cell.italic
                        && last.5 == cell.underline
                    {
                        last.0.push(cell.c);
                        continue;
                    }
                }
                runs.push((
                    cell.c.to_string(),
                    fg,
                    bg,
                    cell.bold,
                    cell.italic,
                    cell.underline,
                ));
            }

            // Trim trailing empty default-background whitespace run for rendering speed
            while runs
                .last()
                .is_some_and(|r| r.2.is_none() && r.0.bytes().all(|b| b == b' '))
            {
                runs.pop();
            }

            h_flex()
                .h(px(row_height))
                .w_full()
                .whitespace_nowrap()
                .children(runs.into_iter().map(|(text, fg, bg, bold, italic, underline)| {
                    div()
                        .text_color(fg)
                        .when_some(bg, |d, b| d.bg(b))
                        .when(bold, |d| d.font_weight(FontWeight::BOLD))
                        .when(italic, |d| d.italic())
                        .when(underline, |d| d.underline())
                        .child(text)
                }))
        }))
}

fn resolve_term_color(color: TermColor, default_fg: Hsla, default_bg: Hsla) -> Hsla {
    match color {
        TermColor::DefaultFg => default_fg,
        TermColor::DefaultBg => default_bg,
        TermColor::Rgb(r, g, b) => rgba(((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | 0xff).into(),
        TermColor::Indexed(idx) => indexed_color_to_hsla(idx),
    }
}

fn indexed_color_to_hsla(idx: u8) -> Hsla {
    const ANSI16: [u32; 16] = [
        0x1e222a, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xdce0e8,
        0x5c6370, 0xf28b94, 0xb5e890, 0xf7d794, 0x82c6ff, 0xdda0f0, 0x76d7e3, 0xffffff,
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

        v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev, _, cx| {
                this.handle_key_down(ev, cx);
            }))
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                // Terminal tab bar & toolbar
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
                                    .child(div().text_xs().child(title))
                                    .child(
                                        Button::new(("term-tab-x", ix))
                                            .xsmall()
                                            .ghost()
                                            .label("×")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.close_tab(ix, cx);
                                            })),
                                    )
                            }))
                            .children(profiles.into_iter().take(5).enumerate().map(|(pi, prof)| {
                                let label = format!("+ {}", prof.name);
                                Button::new(("term-prof", pi))
                                    .xsmall()
                                    .ghost()
                                    .label(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.spawn_new_tab(Some(prof.clone()), cx);
                                    }))
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new("term-split-h")
                                    .xsmall()
                                    .ghost()
                                    .label("Split H")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.split_active_tab(SplitLayout::Horizontal, cx);
                                    })),
                            )
                            .child(
                                Button::new("term-split-v")
                                    .xsmall()
                                    .ghost()
                                    .label("Split V")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.split_active_tab(SplitLayout::Vertical, cx);
                                    })),
                            )
                            .child(
                                Button::new("term-clear-buf")
                                    .xsmall()
                                    .ghost()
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
                    let rendered_panes: Vec<AnyElement> = tab
                        .panes
                        .iter()
                        .enumerate()
                        .map(|(pi, pane)| {
                            self.render_pane(
                                pi,
                                pane,
                                pi == active_pane_ix,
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
    }
}
