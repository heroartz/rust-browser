//! `velo://extensions` — Minimalist Vercel/Geist Chrome Extension manager supporting
//! Chrome Web Store URL/ID install, `.crx`/`.zip` package install, and Unpacked folder loading.

use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, RADIUS, RADIUS_LG, box_style, hairline_style, input_style,
    pill_button_style, toggle_switch,
};
use iced::widget::{Space, button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Color, Element, Length, Padding};
use velo_core::ExtensionRecord;

pub fn view<'a>(
    palette: GeistPalette,
    extensions: &'a [ExtensionRecord],
    store_input: &'a str,
    install_in_progress: bool,
    status_banner: Option<&'a str>,
    pending_install: Option<&'a ExtensionRecord>,
) -> Element<'a, Message> {
    let header =
        row![
            icons::view(Icon::Puzzle, 20.0, palette.accent_blue),
            column![
            text("Extensions")
                .size(22)
                .font(FONT_SANS)
                .color(palette.text_primary),
            text("Install Chrome Web Store (CRX3), .crx/.zip packages, or unpacked MV3/MV2 folders")
                .size(12)
                .font(FONT_SANS)
                .color(palette.text_secondary),
        ]
            .spacing(2)
            .width(Length::Fill),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .width(Length::Fill);

    let install_bar = container(
        column![
            row![
                text_input(
                    "Paste Chrome Web Store URL or 32-char Extension ID...",
                    store_input
                )
                .on_input(Message::ExtensionStoreInputChanged)
                .on_submit(Message::InstallExtensionFromStore)
                .font(FONT_MONO)
                .size(12.5)
                .padding([8, 10])
                .width(Length::Fill)
                .style(move |_, status| input_style(palette, true, status)),
                button(
                    text(if install_in_progress {
                        "Downloading..."
                    } else {
                        "Install from Store"
                    })
                    .size(12)
                    .font(FONT_SANS)
                    .wrapping(text::Wrapping::None),
                )
                .width(Length::Shrink)
                .padding([8, 14])
                .on_press_maybe(
                    (!install_in_progress && !store_input.trim().is_empty())
                        .then_some(Message::InstallExtensionFromStore)
                )
                .style(move |_, status| pill_button_style(palette, true, status)),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill),
            row![
                button(
                    row![
                        icons::view(Icon::Upload, 12.5, palette.text_primary),
                        text("Load .crx / .zip")
                            .size(12)
                            .font(FONT_SANS)
                            .wrapping(text::Wrapping::None),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .width(Length::Shrink)
                .padding([6, 12])
                .on_press_maybe((!install_in_progress).then_some(Message::InstallExtensionFromFile))
                .style(move |_, status| pill_button_style(palette, false, status)),
                button(
                    row![
                        icons::view(Icon::Folder, 12.5, palette.text_primary),
                        text("Load Unpacked Folder")
                            .size(12)
                            .font(FONT_SANS)
                            .wrapping(text::Wrapping::None),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .width(Length::Shrink)
                .padding([6, 12])
                .on_press_maybe(
                    (!install_in_progress).then_some(Message::InstallExtensionFromFolder)
                )
                .style(move |_, status| pill_button_style(palette, false, status)),
                Space::new().width(Length::Fill),
                text(format!("{} installed", extensions.len()))
                    .size(11.5)
                    .font(FONT_MONO)
                    .color(palette.text_secondary),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        ]
        .spacing(10)
        .padding([14, 16]),
    )
    .width(Length::Fill)
    .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, RADIUS_LG));

    let mut content = column![header, install_bar].spacing(14).width(Length::Fill);

    if let Some(banner) = status_banner {
        content = content.push(
            container(
                row![
                    icons::view(Icon::Info, 14.0, palette.accent_blue),
                    text(banner)
                        .size(12)
                        .font(FONT_SANS)
                        .color(palette.text_primary)
                        .width(Length::Fill),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .padding([10, 14]),
            )
            .width(Length::Fill)
            .style(move |_| box_style(palette.bg_surface, palette.border_strong, 1.0, RADIUS)),
        );
    }

    // Permissions approval card before finalizing a newly unpacked extension install.
    if let Some(pending) = pending_install {
        let perms_text = if pending.permissions.is_empty() && pending.host_permissions.is_empty() {
            String::from("No special permissions requested.")
        } else {
            let mut all = pending.permissions.clone();
            all.extend(pending.host_permissions.iter().cloned());
            format!("Permissions: {}", all.join(", "))
        };
        content = content.push(
            container(
                column![
                    row![
                        icons::view(Icon::Shield, 15.0, palette.accent_blue),
                        column![
                            text(format!(
                                "Confirm install: {} v{}",
                                pending.name, pending.version
                            ))
                            .size(13)
                            .font(FONT_SANS)
                            .color(palette.text_primary),
                            text(perms_text)
                                .size(11.5)
                                .font(FONT_MONO)
                                .color(palette.text_secondary),
                        ]
                        .spacing(3)
                        .width(Length::Fill),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center)
                    .width(Length::Fill),
                    row![
                        Space::new().width(Length::Fill),
                        button(
                            text("Cancel")
                                .size(12)
                                .font(FONT_SANS)
                                .wrapping(text::Wrapping::None)
                        )
                        .width(Length::Shrink)
                        .padding([6, 12])
                        .on_press(Message::CancelPendingExtensionInstall)
                        .style(move |_, status| pill_button_style(palette, false, status)),
                        button(
                            text("Approve & Load")
                                .size(12)
                                .font(FONT_SANS)
                                .wrapping(text::Wrapping::None)
                        )
                        .width(Length::Shrink)
                        .padding([6, 14])
                        .on_press(Message::ConfirmPendingExtensionInstall)
                        .style(move |_, status| pill_button_style(palette, true, status)),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .width(Length::Fill),
                ]
                .spacing(10)
                .padding([14, 16]),
            )
            .width(Length::Fill)
            .style(move |_| box_style(palette.bg_elevated, palette.border_focus, 1.0, RADIUS_LG)),
        );
    }

    if extensions.is_empty() {
        content = content.push(
            container(
                column![
                    text("No Chrome extensions installed yet.")
                        .size(13.5)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                    text(
                        "Paste any Chrome Web Store URL above, drop in a .crx/.zip file, or load an unpacked extension folder."
                    )
                    .size(12)
                    .font(FONT_SANS)
                    .color(palette.text_secondary),
                ]
                .spacing(4)
                .padding([20, 18]),
            )
            .width(Length::Fill)
            .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, RADIUS_LG)),
        );
    } else {
        for ext in extensions {
            content = content.push(extension_card(ext, palette));
        }
    }

    container(
        scrollable(
            container(container(content).width(Length::Fill).max_width(820.0))
                .width(Length::Fill)
                .align_x(Alignment::Center)
                .padding(Padding {
                    top: 28.0,
                    right: 28.0,
                    bottom: 48.0,
                    left: 28.0,
                }),
        )
        .width(Length::Fill)
        .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .align_x(Alignment::Center)
    .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0))
    .into()
}

fn extension_card(ext: &ExtensionRecord, palette: GeistPalette) -> Element<'_, Message> {
    let ext_id_toggle = ext.id.clone();
    let ext_id_pin = ext.id.clone();
    let ext_id_incog = ext.id.clone();
    let ext_id_action = ext.id.clone();
    let ext_id_remove = ext.id.clone();

    let badge = container(icons::view(
        Icon::Puzzle,
        16.0,
        if ext.enabled {
            palette.accent_blue
        } else {
            palette.text_secondary
        },
    ))
    .width(Length::Fixed(34.0))
    .height(Length::Fixed(34.0))
    .align_x(Alignment::Center)
    .align_y(Alignment::Center)
    .style(move |_| box_style(palette.bg_elevated, palette.border, 1.0, RADIUS));

    let mut header_col = column![
        row![
            text(&ext.name)
                .size(13.5)
                .font(FONT_SANS)
                .color(palette.text_primary),
            text(format!("v{}", ext.version))
                .size(11.5)
                .font(FONT_MONO)
                .color(palette.text_secondary),
            text(format!("· {}", ext.install_source.label()))
                .size(11)
                .font(FONT_SANS)
                .color(palette.text_secondary),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    ]
    .spacing(3)
    .width(Length::Fill);

    if !ext.description.is_empty() {
        header_col = header_col.push(
            text(&ext.description)
                .size(12)
                .font(FONT_SANS)
                .color(palette.text_secondary),
        );
    }

    if let Some(warning) = &ext.runtime_warning {
        header_col = header_col.push(
            text(format!("Compatibility note: {warning}"))
                .size(11.5)
                .font(FONT_MONO)
                .color(palette.badge_red),
        );
    }

    let top_row = row![
        badge,
        header_col,
        container(toggle_switch(
            ext.enabled,
            Message::ToggleExtensionEnabled(ext_id_toggle),
            palette,
        ))
        .width(Length::Shrink),
    ]
    .spacing(12)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    let mut actions = row![
        button(
            text(if ext.pinned_to_toolbar {
                "Pinned"
            } else {
                "Pin to Toolbar"
            })
            .size(11.5)
            .font(FONT_SANS)
            .wrapping(text::Wrapping::None),
        )
        .width(Length::Shrink)
        .padding([5, 10])
        .on_press(Message::ToggleExtensionPinned(ext_id_pin))
        .style(move |_, status| pill_button_style(palette, ext.pinned_to_toolbar, status)),
        button(
            text(if ext.allow_in_incognito {
                "Incognito: Allowed"
            } else {
                "Allow in Incognito"
            })
            .size(11.5)
            .font(FONT_SANS)
            .wrapping(text::Wrapping::None),
        )
        .width(Length::Shrink)
        .padding([5, 10])
        .on_press(Message::ToggleExtensionIncognito(ext_id_incog))
        .style(move |_, status| pill_button_style(palette, ext.allow_in_incognito, status)),
    ]
    .spacing(6)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    if ext.enabled && (ext.popup_path.is_some() || ext.options_path.is_some()) {
        let label = if ext.popup_path.is_some() {
            "Open Popup"
        } else {
            "Options"
        };
        actions = actions.push(
            button(
                text(label)
                    .size(11.5)
                    .font(FONT_SANS)
                    .wrapping(text::Wrapping::None),
            )
            .width(Length::Shrink)
            .padding([5, 10])
            .on_press(Message::TriggerExtensionAction(ext_id_action))
            .style(move |_, status| pill_button_style(palette, false, status)),
        );
    }

    actions = actions.push(Space::new().width(Length::Fill)).push(
        button(
            text("Remove")
                .size(11.5)
                .font(FONT_SANS)
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Shrink)
        .padding([5, 10])
        .on_press(Message::RemoveExtension(ext_id_remove))
        .style(move |_, status| pill_button_style(palette, false, status)),
    );

    container(
        column![
            top_row,
            container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
                .style(move |_| hairline_style(palette)),
            actions,
        ]
        .spacing(10)
        .padding([14, 16]),
    )
    .width(Length::Fill)
    .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, RADIUS_LG))
    .into()
}
