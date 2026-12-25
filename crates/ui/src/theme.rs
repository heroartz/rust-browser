//! Vercel / Geist Design System tokens, typography, and flat 1px-bordered `iced` styles.

use iced::widget::{button, container, text_input};
use iced::{Background, Border, Color, Font, Shadow, Theme};
use velo_core::ThemeMode;

/// Consistent Vercel/Geist corner radius across interactive controls and modals.
pub const RADIUS: f32 = 6.0;

/// Primary UI font (`Segoe UI Variable` on Windows 11, crisp sans-serif fallback).
pub const FONT_SANS: Font = Font::with_name("Segoe UI Variable");

/// Monospace font for URL bar, keycaps, RAM metrics, and command hints (`Cascadia Mono`).
pub const FONT_MONO: Font = Font::with_name("Cascadia Mono");

/// High-contrast monochrome Geist color palette.
#[derive(Debug, Clone, Copy)]
pub struct GeistPalette {
    pub bg_base: Color,
    pub bg_surface: Color,
    pub bg_elevated: Color,
    pub border: Color,
    pub border_strong: Color,
    pub border_focus: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub accent_blue: Color,
    pub danger_hover: Color,
    pub danger_text: Color,
    pub selection_bg: Color,
}

const fn hex(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgb(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0)
}

impl GeistPalette {
    /// Geist Dark Mode (Default): `#000000` / `#0A0A0A` / `#111111` / `#222222`.
    pub const DARK: Self = Self {
        bg_base: hex(0x00, 0x00, 0x00),
        bg_surface: hex(0x0A, 0x0A, 0x0A),
        bg_elevated: hex(0x11, 0x11, 0x11),
        border: hex(0x22, 0x22, 0x22),
        border_strong: hex(0x33, 0x33, 0x33),
        border_focus: hex(0xED, 0xED, 0xED),
        text_primary: hex(0xED, 0xED, 0xED),
        text_secondary: hex(0x88, 0x88, 0x88),
        accent_blue: hex(0x00, 0x70, 0xF3),
        danger_hover: hex(0xC4, 0x2B, 0x2B),
        danger_text: hex(0xFF, 0xFF, 0xFF),
        selection_bg: Color::from_rgba(0.0, 0.439, 0.953, 0.35),
    };

    /// Geist Light Mode: `#FFFFFF` / `#FAFAFA` / `#F4F4F4` / `#EAEAEA`.
    pub const LIGHT: Self = Self {
        bg_base: hex(0xFF, 0xFF, 0xFF),
        bg_surface: hex(0xFA, 0xFA, 0xFA),
        bg_elevated: hex(0xF4, 0xF4, 0xF4),
        border: hex(0xEA, 0xEA, 0xEA),
        border_strong: hex(0xD4, 0xD4, 0xD4),
        border_focus: hex(0x17, 0x17, 0x17),
        text_primary: hex(0x17, 0x17, 0x17),
        text_secondary: hex(0x66, 0x66, 0x66),
        accent_blue: hex(0x00, 0x70, 0xF3),
        danger_hover: hex(0xE0, 0x24, 0x24),
        danger_text: hex(0xFF, 0xFF, 0xFF),
        selection_bg: Color::from_rgba(0.0, 0.439, 0.953, 0.22),
    };

    #[must_use]
    pub const fn from_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::DARK,
            ThemeMode::Light => Self::LIGHT,
        }
    }

    #[must_use]
    pub fn iced_theme(mode: ThemeMode) -> Theme {
        match mode {
            ThemeMode::Dark => Theme::Dark,
            ThemeMode::Light => Theme::Light,
        }
    }
}

/// Flat surface container style (no gradients, crisp optional border).
#[must_use]
pub fn box_style(bg: Color, border_color: Color, border_width: f32, radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            color: border_color,
            width: border_width,
            radius: radius.into(),
        },
        shadow: Shadow::default(),
        ..container::Style::default()
    }
}

/// Minimal hairline divider (`1px`).
#[must_use]
pub fn hairline_style(palette: GeistPalette) -> container::Style {
    container::Style {
        background: Some(Background::Color(palette.border)),
        ..container::Style::default()
    }
}

/// Compact topbar icon button (`←`, `→`, `↻`, `+`).
#[must_use]
pub fn icon_button_style(palette: GeistPalette, status: button::Status) -> button::Style {
    let (bg, fg, border_color) = match status {
        button::Status::Hovered => (palette.bg_elevated, palette.text_primary, palette.border),
        button::Status::Pressed => (palette.bg_surface, palette.text_primary, palette.border_focus),
        button::Status::Disabled => (Color::TRANSPARENT, palette.border, Color::TRANSPARENT),
        button::Status::Active => (Color::TRANSPARENT, palette.text_secondary, Color::TRANSPARENT),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: fg,
        border: Border {
            color: border_color,
            width: if border_color == Color::TRANSPARENT { 0.0 } else { 1.0 },
            radius: RADIUS.into(),
        },
        ..button::Style::default()
    }
}

/// Tab pill style (active tab highlighted with `bg_elevated` + `1px` border).
#[must_use]
pub fn tab_button_style(
    palette: GeistPalette,
    is_active: bool,
    status: button::Status,
) -> button::Style {
    let (bg, fg, border_width, border_color) = if is_active {
        (palette.bg_elevated, palette.text_primary, 1.0, palette.border_strong)
    } else {
        match status {
            button::Status::Hovered | button::Status::Pressed => {
                (palette.bg_surface, palette.text_primary, 1.0, palette.border)
            }
            _ => (Color::TRANSPARENT, palette.text_secondary, 0.0, Color::TRANSPARENT),
        }
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: fg,
        border: Border {
            color: border_color,
            width: border_width,
            radius: RADIUS.into(),
        },
        ..button::Style::default()
    }
}

/// Tiny `×` close button inside a tab.
#[must_use]
pub fn tab_close_button_style(palette: GeistPalette, status: button::Status) -> button::Style {
    let (bg, fg) = match status {
        button::Status::Hovered | button::Status::Pressed => {
            (palette.border, palette.text_primary)
        }
        _ => (Color::TRANSPARENT, palette.text_secondary),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: fg,
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 4.0.into(),
        },
        ..button::Style::default()
    }
}

/// Custom Win32 frameless window control buttons (`—`, `□`, `×`).
#[must_use]
pub fn window_control_style(
    palette: GeistPalette,
    is_close: bool,
    status: button::Status,
) -> button::Style {
    let (bg, fg) = match status {
        button::Status::Hovered | button::Status::Pressed => {
            if is_close {
                (palette.danger_hover, palette.danger_text)
            } else {
                (palette.bg_elevated, palette.text_primary)
            }
        }
        _ => (palette.bg_base, palette.text_secondary),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: fg,
        border: Border::default(),
        ..button::Style::default()
    }
}

/// High-contrast primary/secondary pill buttons for Settings and New Tab pages.
#[must_use]
pub fn pill_button_style(
    palette: GeistPalette,
    selected: bool,
    status: button::Status,
) -> button::Style {
    let (bg, fg, border_color) = if selected {
        (palette.text_primary, palette.bg_base, palette.text_primary)
    } else {
        match status {
            button::Status::Hovered | button::Status::Pressed => {
                (palette.bg_elevated, palette.text_primary, palette.border_focus)
            }
            _ => (palette.bg_surface, palette.text_secondary, palette.border),
        }
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: fg,
        border: Border {
            color: border_color,
            width: 1.0,
            radius: RADIUS.into(),
        },
        ..button::Style::default()
    }
}

/// Geist `text_input` style (address bar, newtab search box, command palette input).
#[must_use]
pub fn input_style(
    palette: GeistPalette,
    elevated: bool,
    status: text_input::Status,
) -> text_input::Style {
    let base_bg = if elevated {
        palette.bg_elevated
    } else {
        palette.bg_surface
    };

    let (bg, border_color) = match status {
        text_input::Status::Focused { .. } => (palette.bg_base, palette.border_focus),
        text_input::Status::Hovered => (base_bg, palette.text_secondary),
        text_input::Status::Active | text_input::Status::Disabled => (base_bg, palette.border),
    };

    text_input::Style {
        background: Background::Color(bg),
        border: Border {
            color: border_color,
            width: 1.0,
            radius: RADIUS.into(),
        },
        icon: palette.text_secondary,
        placeholder: palette.text_secondary,
        value: palette.text_primary,
        selection: palette.selection_bg,
    }
}

/// Command palette selectable result row style.
#[must_use]
pub fn palette_row_style(
    palette: GeistPalette,
    is_selected: bool,
    status: button::Status,
) -> button::Style {
    let (bg, border_color) = if is_selected {
        (palette.bg_elevated, palette.border)
    } else if matches!(status, button::Status::Hovered | button::Status::Pressed) {
        (palette.bg_elevated, Color::TRANSPARENT)
    } else {
        (Color::TRANSPARENT, Color::TRANSPARENT)
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: palette.text_primary,
        border: Border {
            color: border_color,
            width: if border_color == Color::TRANSPARENT { 0.0 } else { 1.0 },
            radius: RADIUS.into(),
        },
        ..button::Style::default()
    }
}
