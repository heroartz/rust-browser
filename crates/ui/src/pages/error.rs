//! Page shown when a site cannot be loaded.
//!
//! It is drawn by the browser itself, in the dark Geist palette, so it works without a
//! network and never shows a raw error message as page content or window title.

use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{FONT_MONO, FONT_SANS, GeistPalette, box_style, pill_button_style};
use iced::widget::{Space, button, column, container, row, text};
use iced::{Alignment, Color, Element, Length};
use velo_core::TabId;
use velo_engine::LoadErrorKind;

const TEXT_WIDTH: f32 = 460.0;

/// Why a tab has no page to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadError {
    pub url: String,
    pub reason: Reason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Network(LoadErrorKind),
    /// The page needs WebView2 (DRM, local files, extensions) and it did not start.
    WebView2Unavailable,
}

/// What the page says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explanation {
    pub title: &'static str,
    pub description: String,
    pub code: &'static str,
}

impl LoadError {
    #[must_use]
    pub fn host(&self) -> &str {
        let address = self.url.strip_prefix("view-source:").unwrap_or(&self.url);
        let host = address
            .split_once("://")
            .map_or(address, |(_, rest)| rest)
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        if host.is_empty() { address } else { host }
    }

    #[must_use]
    pub fn explain(&self) -> Explanation {
        let host = self.host();
        let (title, description, code) = match self.reason {
            Reason::Network(LoadErrorKind::HostNotFound) => (
                "Bu siteye ulaşılamıyor",
                format!(
                    "{host} adresi bulunamadı. Adreste yazım hatası olup olmadığını ve internet bağlantınızı denetleyin."
                ),
                "DNS_HOST_NOT_FOUND",
            ),
            Reason::Network(LoadErrorKind::Offline) => (
                "İnternet bağlantısı yok",
                String::from(
                    "Bilgisayarınız internete bağlı görünmüyor. Ağ kablosunu veya Wi-Fi bağlantısını denetleyin.",
                ),
                "NETWORK_OFFLINE",
            ),
            Reason::Network(LoadErrorKind::ConnectionFailed) => (
                "Siteye bağlanılamadı",
                format!(
                    "{host} bağlantıyı kabul etmedi veya yarıda kesti. Site geçici olarak kapalı olabilir."
                ),
                "CONNECTION_FAILED",
            ),
            Reason::Network(LoadErrorKind::Timeout) => (
                "Site yanıt vermedi",
                format!("{host} beklenen sürede yanıt vermedi. Biraz sonra yeniden deneyin."),
                "CONNECTION_TIMED_OUT",
            ),
            Reason::Network(LoadErrorKind::Tls) => (
                "Güvenli bağlantı kurulamadı",
                format!(
                    "{host} güvenilir bir bağlantı sunamadı. Bilgilerinizi korumak için sayfa açılmadı."
                ),
                "TLS_CONNECTION_FAILED",
            ),
            Reason::Network(LoadErrorKind::Blocked) => (
                "Sayfa engellendi",
                format!(
                    "Adblock Shield, {host} adresini reklam veya izleyici listesinde buldu. Açmak için bu sitede engellemeyi kapatın."
                ),
                "BLOCKED_BY_ADBLOCK",
            ),
            Reason::Network(LoadErrorKind::InvalidUrl) => (
                "Adres geçersiz",
                String::from("Velo bu adresi açamıyor. Adresi denetleyip yeniden yazın."),
                "INVALID_ADDRESS",
            ),
            Reason::Network(LoadErrorKind::RedirectLoop) => (
                "Sayfa açılamıyor",
                format!(
                    "{host} sizi sürekli başka bir adrese yönlendiriyor. Bu sitenin çerezlerini silmek işe yarayabilir."
                ),
                "TOO_MANY_REDIRECTS",
            ),
            Reason::Network(LoadErrorKind::UnsupportedContent) => (
                "Bu içerik gösterilemiyor",
                format!("{host} Velo'nun açamadığı türde bir içerik gönderdi."),
                "UNSUPPORTED_CONTENT",
            ),
            Reason::Network(LoadErrorKind::Other) => (
                "Sayfa yüklenemedi",
                format!("{host} geçersiz bir yanıt gönderdi. Biraz sonra yeniden deneyin."),
                "INVALID_RESPONSE",
            ),
            Reason::WebView2Unavailable => (
                "WebView2 başlatılamadı",
                String::from(
                    "Bu sayfa Microsoft Edge WebView2 Runtime gerektiriyor. Kurulu olduğunu denetleyip yeniden deneyin.",
                ),
                "WEBVIEW2_UNAVAILABLE",
            ),
        };
        Explanation {
            title,
            description,
            code,
        }
    }
}

pub fn view(tab_id: TabId, error: &LoadError, in_private: bool) -> Element<'static, Message> {
    let palette = if in_private {
        GeistPalette::INCOGNITO
    } else {
        GeistPalette::DARK
    };
    let Explanation {
        title,
        description,
        code,
    } = error.explain();

    let content = column![
        icons::view(Icon::Globe, 28.0, palette.text_secondary),
        Space::new().height(Length::Fixed(8.0)),
        text(title)
            .size(24)
            .font(FONT_SANS)
            .color(palette.text_primary),
        text(description)
            .size(14)
            .font(FONT_SANS)
            .color(palette.text_secondary),
        Space::new().height(Length::Fixed(10.0)),
        row![
            button(text("Yeniden Dene").size(13).font(FONT_SANS))
                .padding([9, 18])
                .on_press(Message::RetryLoad(tab_id))
                .style(move |_, status| pill_button_style(palette, true, status)),
            button(text("Yeni Sekme").size(13).font(FONT_SANS))
                .padding([9, 16])
                .on_press(Message::NewTab)
                .style(move |_, status| pill_button_style(palette, false, status)),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
        Space::new().height(Length::Fixed(14.0)),
        text(code)
            .size(11.5)
            .font(FONT_MONO)
            .color(palette.text_secondary),
    ]
    .spacing(8)
    .max_width(TEXT_WIDTH);

    container(content)
        .padding(32)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(url: &str, kind: LoadErrorKind) -> LoadError {
        LoadError {
            url: url.to_owned(),
            reason: Reason::Network(kind),
        }
    }

    #[test]
    fn every_failure_has_a_readable_explanation() {
        use LoadErrorKind as K;
        let mut codes = Vec::new();
        for kind in [
            K::HostNotFound,
            K::Offline,
            K::ConnectionFailed,
            K::Timeout,
            K::Tls,
            K::Blocked,
            K::InvalidUrl,
            K::RedirectLoop,
            K::UnsupportedContent,
            K::Other,
        ] {
            let page = error("https://example.com/a", kind).explain();
            assert!(!page.title.is_empty() && !page.description.is_empty());
            for raw in ["os error", "Io(", "Err(", "::"] {
                assert!(!page.description.contains(raw), "{kind:?}");
            }
            codes.push(page.code);
        }
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), 10);
    }

    #[test]
    fn a_missing_host_is_named_in_the_text() {
        let error = error(
            "https://no-such-site.example:8443/path?q=1",
            LoadErrorKind::HostNotFound,
        );
        assert_eq!(error.host(), "no-such-site.example:8443");
        assert!(error.explain().description.contains("no-such-site.example"));
    }
}
