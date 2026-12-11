//! HandsDown unified modern design system.
//!
//! Provides:
//! - Refined Obsidian-Slate (Dark) & Clean-Studio (Light) layered surface themes
//! - Consistent spacing, corner radii, hairline borders, and typography scales
//! - Reusable UI primitives: panel headers, pill tabs, icon toolbar buttons,
//!   segmented controls, toggle switches, keycaps, badges, and floating menus

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hd_core::ThemePreference;

/// Unified chrome dimensions so every sidebar, tab strip, and bar aligns cleanly.
pub const HEADER_HEIGHT: f32 = 36.0;
pub const STATUS_BAR_HEIGHT: f32 = 26.0;
pub const ACTIVITY_BAR_WIDTH: f32 = 48.0;

/// Switches theme mode (Dark / Light / System) and applies HandsDown's modern
/// multi-layer surface palette (inspired by Zed / Linear / Cursor) so every
/// built-in `gpui-kit` component (Input, Button, Scrollbar, Resize Handle, Editor)
/// inherits the same refined colors and soft radii.
pub fn apply_handsdown_theme(
    pref: ThemePreference,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    match pref {
        ThemePreference::Dark => Theme::change(ThemeMode::Dark, window, cx),
        ThemePreference::Light => Theme::change(ThemeMode::Light, window, cx),
        ThemePreference::System => Theme::sync_system_appearance(window, cx),
    }

    Theme::update(cx, |theme| {
        theme.radius = px(7.0);
        theme.radius_lg = px(11.0);
        theme.shadow = true;

        if theme.is_dark() {
            // Obsidian Slate — layered dark elevation instead of stark flat black
            let c = &mut theme.colors;
            c.background = rgb(0x0f1219).into();
            c.foreground = rgb(0xe6ecf5).into();
            c.sidebar = rgb(0x131720).into();
            c.sidebar_foreground = rgb(0xd7dfec).into();
            c.sidebar_border = rgb(0x212736).into();
            c.sidebar_accent = rgb(0x1c2230).into();
            c.sidebar_accent_foreground = rgb(0xf0f4fa).into();

            c.tab_bar = rgb(0x11151d).into();
            c.tab_bar_segmented = rgb(0x151a24).into();
            c.tab = rgb(0x11151d).into();
            c.tab_foreground = rgb(0x8a95a8).into();
            c.tab_active = rgb(0x1b2130).into();
            c.tab_active_foreground = rgb(0xf1f5fb).into();

            c.popover = rgb(0x181d29).into();
            c.popover_foreground = rgb(0xe6ecf5).into();

            c.secondary = rgb(0x1b2130).into();
            c.secondary_hover = rgb(0x232b3e).into();
            c.secondary_active = rgb(0x2a3349).into();
            c.secondary_foreground = rgb(0xdce3ef).into();

            c.muted = rgb(0x171c27).into();
            c.muted_foreground = rgb(0x8893a7).into();

            c.accent = rgb(0x202738).into();
            c.accent_foreground = rgb(0xf0f4fa).into();

            c.border = rgb(0x222938).into();
            c.input = rgb(0x283145).into();
            c.ring = rgb(0x5b8cff).into();

            c.list = rgb(0x131720).into();
            c.list_hover = rgb(0x1a2030).into();
            c.list_active = rgb(0x1f2a42).into();
            c.list_active_border = rgb(0x3a528a).into();
            c.list_head = rgb(0x141822).into();

            c.primary = rgb(0x5b8cff).into();
            c.primary_hover = rgb(0x709cff).into();
            c.primary_active = rgb(0x4779f0).into();
            c.primary_foreground = rgb(0xffffff).into();

            c.button = rgb(0x1b2130).into();
            c.button_hover = rgb(0x232b3e).into();
            c.button_active = rgb(0x2b344b).into();
            c.button_foreground = rgb(0xe4eaf4).into();
            c.button_primary = rgb(0x5b8cff).into();
            c.button_primary_hover = rgb(0x709cff).into();
            c.button_primary_active = rgb(0x4779f0).into();
            c.button_primary_foreground = rgb(0xffffff).into();

            c.info = rgb(0x60a5fa).into();
            c.success = rgb(0x4ade80).into();
            c.warning = rgb(0xfbbf24).into();
            c.danger = rgb(0xf87171).into();

            c.scrollbar = hsla(0.0, 0.0, 0.0, 0.0);
            c.scrollbar_thumb = hsla(0.61, 0.16, 0.55, 0.28);
            c.scrollbar_thumb_hover = hsla(0.61, 0.22, 0.65, 0.52);
        } else {
            // Clean Studio Light — crisp paper canvas + cool tinted studio chrome
            let c = &mut theme.colors;
            c.background = rgb(0xffffff).into();
            c.foreground = rgb(0x182030).into();
            c.sidebar = rgb(0xf6f8fb).into();
            c.sidebar_foreground = rgb(0x273244).into();
            c.sidebar_border = rgb(0xe3e8f1).into();
            c.sidebar_accent = rgb(0xebf0f7).into();
            c.sidebar_accent_foreground = rgb(0x151c2a).into();

            c.tab_bar = rgb(0xf2f5fa).into();
            c.tab_bar_segmented = rgb(0xeaeff6).into();
            c.tab = rgb(0xf2f5fa).into();
            c.tab_foreground = rgb(0x637085).into();
            c.tab_active = rgb(0xffffff).into();
            c.tab_active_foreground = rgb(0x141b29).into();

            c.popover = rgb(0xffffff).into();
            c.popover_foreground = rgb(0x182030).into();

            c.secondary = rgb(0xedf1f7).into();
            c.secondary_hover = rgb(0xe2e8f2).into();
            c.secondary_active = rgb(0xd7dfec).into();
            c.secondary_foreground = rgb(0x1e293b).into();

            c.muted = rgb(0xf1f4f9).into();
            c.muted_foreground = rgb(0x647187).into();

            c.accent = rgb(0xe9eff8).into();
            c.accent_foreground = rgb(0x141b29).into();

            c.border = rgb(0xe2e7f0).into();
            c.input = rgb(0xd4dce9).into();
            c.ring = rgb(0x3b6ef5).into();

            c.list = rgb(0xf6f8fb).into();
            c.list_hover = rgb(0xedf2f9).into();
            c.list_active = rgb(0xe4edfe).into();
            c.list_active_border = rgb(0x9cb9fb).into();

            c.primary = rgb(0x3b6ef5).into();
            c.primary_hover = rgb(0x2d60eb).into();
            c.primary_active = rgb(0x2251d6).into();
            c.primary_foreground = rgb(0xffffff).into();

            c.button = rgb(0xf2f5fa).into();
            c.button_hover = rgb(0xe6ecf5).into();
            c.button_active = rgb(0xdbe3f0).into();
            c.button_foreground = rgb(0x1e293b).into();
            c.button_primary = rgb(0x3b6ef5).into();
            c.button_primary_hover = rgb(0x2d60eb).into();
            c.button_primary_active = rgb(0x2251d6).into();
            c.button_primary_foreground = rgb(0xffffff).into();

            c.info = rgb(0x2563eb).into();
            c.success = rgb(0x16a34a).into();
            c.warning = rgb(0xd97706).into();
            c.danger = rgb(0xdc2626).into();
        }
    });
}

/// Unified 36px panel header bar used across Explorer, Search, Source Control, and Tab headers.
pub fn panel_header(theme: &Theme) -> Div {
    h_flex()
        .w_full()
        .h(px(HEADER_HEIGHT))
        .px_3()
        .gap_2()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(theme.border.opacity(0.75))
}

/// Subtle uppercase section title for sidebar headers.
pub fn panel_header_title(title: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.muted_foreground)
        .truncate()
        .child(title.into())
}

/// Unified compact icon button (26x26 feel, rounded_md, ghost variant, pointer cursor).
pub fn icon_btn(
    id: impl Into<ElementId>,
    icon: IconName,
    tooltip: impl Into<SharedString>,
) -> Button {
    Button::new(id)
        .xsmall()
        .ghost()
        .cursor_pointer()
        .icon(icon)
        .tooltip(tooltip.into())
}

/// Compact pill badge used for counts, branch pills, env badges, and status tags.
pub fn pill_badge(
    label: impl Into<SharedString>,
    fg: Hsla,
    bg: Hsla,
) -> Div {
    div()
        .px(px(6.0))
        .py(px(1.5))
        .rounded_full()
        .bg(bg)
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(label.into())
}

/// Recessed segmented control container (`Dark | Light | System`, `All | Global | Editor | ...`).
pub fn segmented_track(theme: &Theme) -> Div {
    h_flex()
        .p(px(3.0))
        .gap(px(2.0))
        .items_center()
        .rounded_lg()
        .bg(theme.tab_bar_segmented)
        .border_1()
        .border_color(theme.border.opacity(0.8))
}

/// Subtle 1px vertical toolbar divider.
pub fn toolbar_divider(theme: &Theme) -> Div {
    div()
        .mx(px(2.0))
        .w(px(1.0))
        .h(px(14.0))
        .bg(theme.border)
}

/// Modern pill toggle switch (34x19px track + 15x15px thumb) replacing Qt `"Feature: ON/OFF"` buttons.
pub fn toggle_switch(
    id: impl Into<ElementId>,
    checked: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let track_bg = if checked {
        theme.primary
    } else {
        theme.secondary_hover
    };
    let track_border = if checked {
        theme.primary
    } else {
        theme.border
    };
    let thumb_bg: Hsla = rgb(0xffffff).into();

    h_flex()
        .id(id)
        .w(px(34.0))
        .h(px(19.0))
        .px(px(2.0))
        .items_center()
        .when(checked, |d| d.justify_end())
        .when(!checked, |d| d.justify_start())
        .rounded_full()
        .bg(track_bg)
        .border_1()
        .border_color(track_border)
        .cursor_pointer()
        .child(
            div()
                .w(px(13.0))
                .h(px(13.0))
                .rounded_full()
                .bg(thumb_bg)
                .shadow_xs(),
        )
}

/// Renders a normalized keystroke spec (e.g. `"ctrl-shift-k"`) as crisp modern keycap pills.
pub fn keycap_pills(spec: &str, theme: &Theme) -> AnyElement {
    let caps = split_keycaps(spec);
    let count = caps.len();
    let bg = theme.secondary;
    let border = theme.border;
    let fg = theme.foreground;
    let muted = theme.muted_foreground;

    h_flex()
        .gap(px(3.0))
        .items_center()
        .children(caps.into_iter().enumerate().flat_map(|(i, cap)| {
            let mut out: Vec<AnyElement> = vec![
                div()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded_md()
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg)
                    .child(cap)
                    .into_any_element(),
            ];
            if i + 1 < count {
                out.push(
                    div()
                        .text_size(px(10.0))
                        .text_color(muted)
                        .child("+")
                        .into_any_element(),
                );
            }
            out
        }))
        .into_any_element()
}

pub fn split_keycaps(keystroke: &str) -> Vec<String> {
    let trimmed = keystroke.trim();
    if trimmed.is_empty() {
        return vec!["Unbound".into()];
    }
    let (prefix, trailing_dash) = if trimmed == "-" {
        ("", true)
    } else if let Some(p) = trimmed.strip_suffix("--") {
        (p, true)
    } else {
        (trimmed, false)
    };
    let mut caps = Vec::new();
    for part in prefix.split('-') {
        if part.is_empty() {
            continue;
        }
        let label = match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "Ctrl".into(),
            "shift" => "Shift".into(),
            "alt" | "option" => "Alt".into(),
            "cmd" | "super" | "meta" => "Cmd".into(),
            "tab" => "Tab".into(),
            "enter" => "Enter".into(),
            "escape" | "esc" => "Esc".into(),
            "space" => "Space".into(),
            "backspace" => "Backspace".into(),
            "delete" | "del" => "Del".into(),
            "insert" | "ins" => "Ins".into(),
            "pageup" | "pgup" => "PgUp".into(),
            "pagedown" | "pgdn" => "PgDn".into(),
            "home" => "Home".into(),
            "end" => "End".into(),
            "up" => "↑".into(),
            "down" => "↓".into(),
            "left" => "←".into(),
            "right" => "→".into(),
            other if other.len() == 1 => other.to_ascii_uppercase(),
            other if other.starts_with('f') && other[1..].chars().all(|c| c.is_ascii_digit()) => {
                other.to_ascii_uppercase()
            }
            other => other.to_string(),
        };
        caps.push(label);
    }
    if trailing_dash {
        caps.push("-".into());
    }
    if caps.is_empty() {
        vec![trimmed.to_string()]
    } else {
        caps
    }
}

/// Unified modern floating menu / dropdown shell (`popover` surface, `rounded_lg`, crisp hairline border, shadow).
pub fn floating_menu_shell(
    id: impl Into<ElementId>,
    width: f32,
    theme: &Theme,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .w(px(width))
        .p(px(5.0))
        .gap(px(2.0))
        .rounded_lg()
        .bg(theme.popover)
        .border_1()
        .border_color(theme.border)
        .shadow_lg()
        .occlude()
}

/// Small leading search icon for modern input strips.
pub fn search_icon(theme: &Theme) -> Icon {
    Icon::new(IconName::Search)
        .xsmall()
        .text_color(theme.muted_foreground)
}
