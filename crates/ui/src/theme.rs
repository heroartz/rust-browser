//! Zen Browser-inspired calm charcoal & soft-light design tokens, rounded 8px/10px
//! surfaces, pill toggle switches, and flat `iced` widget styles.

use crate::app::Message;
use iced::widget::{Space, button, container, row, text_input};
use iced::{Alignment, Background, Border, Color, Element, Font, Length, Shadow, Theme};
use velo_core::ThemeMode;

/// Consistent Zen corner radius for sidebar pills, inputs, and buttons.
pub const RADIUS: f32 = 8.0;

/// Larger corner radius for Zen grouped cards, menus, and modals.
pub const RADIUS_LG: f32 = 10.0;

/// Primary UI font (`Segoe UI Variable` on Windows 11).
pub const FONT_SANS: Font = Font::with_name("Segoe UI Variable");

/// Monospace font for URLs, keycaps, RAM telemetry, and shortcuts (`Cascadia Mono`).
pub const FONT_MONO: Font = Font::with_name("Cascadia Mono");

/// Zen-inspired soft charcoal / light color palette.
#[derive(Debug, Clone, Copy)]
pub struct GeistPalette {
    /// Outer window frame & sidebar shell backdrop (`#1C1C1C` dark / `#F2F2F2` light).
    pub bg_base: Color,
    /// Card & secondary content surface (`#242424` dark / `#FFFFFF` light).
    pub bg_surface: Color,
    /// Active tab pill, omnibox, and hovered row surface (`#303030` dark / `#E8E8E8` light).
    pub bg_elevated: Color,
    /// Subtle hover background (`#292929` dark / `#EBEBEB` light).
    pub bg_hover: Color,
    /// Subtle divider & card hairline (`#2E2E2E` dark / `#E0E0E0` light).
    pub border: Color,
    /// Highlighted border for active tab / focused card (`#3E3E3E` dark / `#CCCCCC` light).
    pub border_strong: Color,
    /// Crisp focus ring border (`#4A9EFF` / `#0A84FF`).
    pub border_focus: Color,
    /// Primary readable foreground (`#ECECEC` dark / `#181818` light).
    pub text_primary: Color,
    /// Secondary muted foreground (`#9A9A9A` dark / `#666666` light).
    pub text_secondary: Color,
    /// Zen toggle-switch & focus accent blue (`#0A84FF`).
    pub accent_blue: Color,
    /// Compact adblock badge red-amber pill (`#D94343`).
    pub badge_red: Color,
    pub danger_hover: Color,
    pub danger_text: Color,
    pub selection_bg: Color,
}

const fn hex(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgb(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0)
}

impl GeistPalette {
    /// Zen Charcoal Dark Mode (matching Zen Browser screenshots).
    pub const DARK: Self = Self {
        bg_base: hex(0x1C, 0x1C, 0x1C),
        bg_surface: hex(0x24, 0x24, 0x24),
        bg_elevated: hex(0x32, 0x32, 0x32),
        bg_hover: hex(0x2A, 0x2A, 0x2A),
        border: hex(0x2E, 0x2E, 0x2E),
        border_strong: hex(0x42, 0x42, 0x42),
        border_focus: hex(0x4D, 0x9F, 0xFF),
        text_primary: hex(0xED, 0xED, 0xED),
        text_secondary: hex(0x96, 0x96, 0x96),
        accent_blue: hex(0x0A, 0x84, 0xFF),
        badge_red: hex(0xC9, 0x3B, 0x3B),
        danger_hover: hex(0xC4, 0x2B, 0x2B),
        danger_text: hex(0xFF, 0xFF, 0xFF),
        selection_bg: Color::from_rgba(0.039, 0.518, 1.0, 0.34),
    };

    /// Zen Soft Light Mode.
    pub const LIGHT: Self = Self {
        bg_base: hex(0xF2, 0xF2, 0xF2),
        bg_surface: hex(0xFF, 0xFF, 0xFF),
        bg_elevated: hex(0xE4, 0xE4, 0xE4),
        bg_hover: hex(0xEA, 0xEA, 0xEA),
        border: hex(0xDF, 0xDF, 0xDF),
        border_strong: hex(0xC8, 0xC8, 0xC8),
        border_focus: hex(0x0A, 0x84, 0xFF),
        text_primary: hex(0x18, 0x18, 0x18),
        text_secondary: hex(0x66, 0x66, 0x66),
        accent_blue: hex(0x0A, 0x84, 0xFF),
        badge_red: hex(0xD9, 0x38, 0x38),
        danger_hover: hex(0xE0, 0x24, 0x24),
        danger_text: hex(0xFF, 0xFF, 0xFF),
        selection_bg: Color::from_rgba(0.039, 0.518, 1.0, 0.22),
    };

    /// Chrome-inspired unmistakable Dark Slate Incognito palette (overrides Light & Dark chrome).
    pub const INCOGNITO: Self = Self {
        bg_base: hex(0x1B, 0x1C, 0x20),
        bg_surface: hex(0x23, 0x25, 0x2C),
        bg_elevated: hex(0x2E, 0x31, 0x3B),
        bg_hover: hex(0x29, 0x2C, 0x35),
        border: hex(0x34, 0x38, 0x46),
        border_strong: hex(0x49, 0x4E, 0x62),
        border_focus: hex(0x7C, 0x88, 0xF6),
        text_primary: hex(0xE4, 0xE6, 0xEB),
        text_secondary: hex(0x9C, 0xA3, 0xB5),
        accent_blue: hex(0x7C, 0x88, 0xF6),
        badge_red: hex(0xC9, 0x3B, 0x3B),
        danger_hover: hex(0xC4, 0x2B, 0x2B),
        danger_text: hex(0xFF, 0xFF, 0xFF),
        selection_bg: Color::from_rgba(0.486, 0.533, 0.965, 0.34),
    };

    #[must_use]
    pub const fn from_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::DARK,
            ThemeMode::Light => Self::LIGHT,
        }
    }

    /// Resolves the active UI palette: Incognito mode ALWAYS switches to the unmistakable
    /// dark slate palette regardless of whether normal chrome is Light or Dark.
    #[must_use]
    pub const fn resolve(mode: ThemeMode, in_private: bool) -> Self {
        if in_private {
            Self::INCOGNITO
        } else {
            Self::from_mode(mode)
        }
    }

    #[must_use]
    pub fn iced_theme(mode: ThemeMode) -> Theme {
        match mode {
            ThemeMode::Dark => Theme::Dark,
            ThemeMode::Light => Theme::Light,
        }
    }

    #[must_use]
    pub fn iced_theme_for(mode: ThemeMode, in_private: bool) -> Theme {
        if in_private {
            Theme::Dark
        } else {
            Self::iced_theme(mode)
        }
    }
}

/// Flat surface container style with optional 1px hairline border and corner radius.
#[must_use]
pub fn box_style(
    bg: Color,
    border_color: Color,
    border_width: f32,
    radius: f32,
) -> container::Style {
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

/// Minimal `1px` hairline divider.
#[must_use]
pub fn hairline_style(palette: GeistPalette) -> container::Style {
    container::Style {
        background: Some(Background::Color(palette.border)),
        ..container::Style::default()
    }
}

/// Compact ghost icon button used in the Zen sidebar header & footer.
#[must_use]
pub fn icon_button_style(palette: GeistPalette, status: button::Status) -> button::Style {
    let (bg, fg) = match status {
        button::Status::Hovered => (palette.bg_hover, palette.text_primary),
        button::Status::Pressed => (palette.bg_elevated, palette.text_primary),
        button::Status::Disabled => (Color::TRANSPARENT, palette.border_strong),
        button::Status::Active => (Color::TRANSPARENT, palette.text_secondary),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: fg,
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: RADIUS.into(),
        },
        ..button::Style::default()
    }
}

/// Zen vertical sidebar tab row pill (active = soft elevated grey + subtle border, passive = ghost).
#[must_use]
pub fn tab_button_style(
    palette: GeistPalette,
    is_active: bool,
    status: button::Status,
) -> button::Style {
    let (bg, fg, border_width, border_color) = if is_active {
        (
            palette.bg_elevated,
            palette.text_primary,
            1.0,
            palette.border_strong,
        )
    } else {
        match status {
            button::Status::Hovered | button::Status::Pressed => (
                palette.bg_hover,
                palette.text_primary,
                0.0,
                Color::TRANSPARENT,
            ),
            _ => (
                Color::TRANSPARENT,
                palette.text_secondary,
                0.0,
                Color::TRANSPARENT,
            ),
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

/// Tiny `×` close button inside a vertical tab pill.
#[must_use]
pub fn tab_close_button_style(palette: GeistPalette, status: button::Status) -> button::Style {
    let (bg, fg) = match status {
        button::Status::Hovered | button::Status::Pressed => {
            (palette.border_strong, palette.text_primary)
        }
        _ => (Color::TRANSPARENT, palette.text_secondary),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: fg,
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 5.0.into(),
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

/// Zen rounded secondary / primary pill button (Settings & New Tab).
#[must_use]
pub fn pill_button_style(
    palette: GeistPalette,
    selected: bool,
    status: button::Status,
) -> button::Style {
    let (bg, fg, border_color) = if selected {
        (palette.accent_blue, Color::WHITE, palette.accent_blue)
    } else {
        match status {
            button::Status::Hovered | button::Status::Pressed => (
                palette.bg_elevated,
                palette.text_primary,
                palette.border_strong,
            ),
            _ => (palette.bg_hover, palette.text_primary, palette.border),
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

/// Zen `text_input` style (sidebar omnibox, settings search, command palette).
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
        text_input::Status::Focused { .. } => (palette.bg_surface, palette.border_focus),
        text_input::Status::Hovered => (base_bg, palette.border_strong),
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

/// Command palette & Zen `[•••]` menu row style.
#[must_use]
pub fn palette_row_style(
    palette: GeistPalette,
    is_selected: bool,
    status: button::Status,
) -> button::Style {
    let bg = if is_selected {
        palette.bg_elevated
    } else if matches!(status, button::Status::Hovered | button::Status::Pressed) {
        palette.bg_hover
    } else {
        Color::TRANSPARENT
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: palette.text_primary,
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: RADIUS.into(),
        },
        ..button::Style::default()
    }
}

/// Native Zen-style pill toggle switch (matching Screenshot 3: `#0A84FF` blue when ON,
/// subtle charcoal outline when OFF, smooth crisp thumb).
#[must_use]
pub fn toggle_switch(
    is_on: bool,
    on_toggle: Message,
    palette: GeistPalette,
) -> Element<'static, Message> {
    let track_bg = if is_on {
        palette.accent_blue
    } else {
        palette.bg_base
    };
    let track_border = if is_on {
        palette.accent_blue
    } else {
        palette.border_strong
    };
    let thumb_color = if is_on {
        Color::WHITE
    } else {
        palette.text_secondary
    };

    let thumb = container(
        Space::new()
            .width(Length::Fixed(14.0))
            .height(Length::Fixed(14.0)),
    )
    .width(Length::Fixed(14.0))
    .height(Length::Fixed(14.0))
    .style(move |_| box_style(thumb_color, Color::TRANSPARENT, 0.0, 999.0));

    let inner = if is_on {
        row![Space::new().width(Length::Fill), thumb]
    } else {
        row![thumb, Space::new().width(Length::Fill)]
    }
    .align_y(Alignment::Center)
    .padding(3);

    button(inner)
        .width(Length::Fixed(38.0))
        .height(Length::Fixed(20.0))
        .padding(0)
        .on_press(on_toggle)
        .style(move |_, _| button::Style {
            background: Some(Background::Color(track_bg)),
            border: Border {
                color: track_border,
                width: 1.0,
                radius: 999.0.into(),
            },
            ..button::Style::default()
        })
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incognito_palette_overrides_both_light_and_dark_themes() {
        let light = GeistPalette::resolve(ThemeMode::Light, false);
        let dark = GeistPalette::resolve(ThemeMode::Dark, false);
        let incog_from_light = GeistPalette::resolve(ThemeMode::Light, true);
        let incog_from_dark = GeistPalette::resolve(ThemeMode::Dark, true);

        assert_eq!(incog_from_light.bg_base, GeistPalette::INCOGNITO.bg_base);
        assert_eq!(incog_from_dark.bg_base, GeistPalette::INCOGNITO.bg_base);
        assert_ne!(incog_from_light.bg_base, light.bg_base);
        assert_ne!(incog_from_dark.bg_base, dark.bg_base);
        assert_eq!(
            GeistPalette::iced_theme_for(ThemeMode::Light, true),
            Theme::Dark
        );
    }
}
