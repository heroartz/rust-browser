//! Pixel-aligned minimalist vector SVG icons (Zen / Lucide style, uniform 1.5px stroke).
//!
//! All `svg::Handle` instances are initialized once in a `OnceLock` table and cloned
//! via Arc ref-count (zero per-frame heap allocation or re-hashing at 120+ FPS).

use crate::app::Message;
use iced::widget::svg;
use iced::{Color, Element, Length};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Icon {
    ArrowLeft = 0,
    ArrowRight,
    Refresh,
    Plus,
    Close,
    Minimize,
    Maximize,
    Settings,
    Search,
    Globe,
    Star,
    StarFilled,
    Shield,
    ShieldOff,
    Download,
    Moon,
    Pin,
    Cpu,
    Sliders,
    Trash,
    ExternalLink,
    MoreHorizontal,
    Sidebar,
    History,
    Bookmark,
    ChevronRight,
    Info,
    Folder,
    Link,
    Keyboard,
    Tabs,
    Mail,
    Copy,
    Key,
    Upload,
    Check,
    Volume2,
    VolumeX,
    Columns,
    Eye,
    Layers,
    Lock,
    ChevronDown,
    Puzzle,
    Incognito,
}

const ICON_COUNT: usize = 45;

const ALL_ICONS: [Icon; ICON_COUNT] = [
    Icon::ArrowLeft,
    Icon::ArrowRight,
    Icon::Refresh,
    Icon::Plus,
    Icon::Close,
    Icon::Minimize,
    Icon::Maximize,
    Icon::Settings,
    Icon::Search,
    Icon::Globe,
    Icon::Star,
    Icon::StarFilled,
    Icon::Shield,
    Icon::ShieldOff,
    Icon::Download,
    Icon::Moon,
    Icon::Pin,
    Icon::Cpu,
    Icon::Sliders,
    Icon::Trash,
    Icon::ExternalLink,
    Icon::MoreHorizontal,
    Icon::Sidebar,
    Icon::History,
    Icon::Bookmark,
    Icon::ChevronRight,
    Icon::Info,
    Icon::Folder,
    Icon::Link,
    Icon::Keyboard,
    Icon::Tabs,
    Icon::Mail,
    Icon::Copy,
    Icon::Key,
    Icon::Upload,
    Icon::Check,
    Icon::Volume2,
    Icon::VolumeX,
    Icon::Columns,
    Icon::Eye,
    Icon::Layers,
    Icon::Lock,
    Icon::ChevronDown,
    Icon::Puzzle,
    Icon::Incognito,
];

static SVG_HANDLES: OnceLock<[svg::Handle; ICON_COUNT]> = OnceLock::new();

fn cached_handle(kind: Icon) -> svg::Handle {
    let table = SVG_HANDLES.get_or_init(|| {
        std::array::from_fn(|i| svg::Handle::from_memory(ALL_ICONS[i].svg_bytes()))
    });
    table[kind as usize].clone()
}

impl Icon {
    #[must_use]
    const fn svg_bytes(self) -> &'static [u8] {
        match self {
            Self::ArrowLeft => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M13 8H3"/><path d="M7 4L3 8l4 4"/></svg>"#,
            Self::ArrowRight => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M3 8h10"/><path d="M9 4l4 4-4 4"/></svg>"#,
            Self::Refresh => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M13.5 8a5.5 5.5 0 1 1-1.4-3.7L13.5 5.5"/><path d="M13.5 2.5v3h-3"/></svg>"#,
            Self::Plus => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round"><path d="M8 3v10"/><path d="M3 8h10"/></svg>"#,
            Self::Close => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round"><path d="M4 4l8 8"/><path d="M12 4l-8 8"/></svg>"#,
            Self::Minimize => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round"><path d="M3.5 8.5h9"/></svg>"#,
            Self::Maximize => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="3.5" y="3.5" width="9" height="9" rx="1.5"/></svg>"#,
            Self::Settings => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="8" r="2.2"/><path d="M8 2v1.5M8 12.5V14M3.8 3.8l1 1M11.2 11.2l1 1M2 8h1.5M12.5 8H14M3.8 12.2l1-1M11.2 4.8l1-1"/></svg>"#,
            Self::Search => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><circle cx="7.2" cy="7.2" r="4.2"/><path d="M13.5 13.5l-3.1-3.1"/></svg>"#,
            Self::Globe => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="8" r="5.5"/><path d="M2.5 8h11"/><path d="M8 2.5a8.5 8.5 0 0 1 0 11a8.5 8.5 0 0 1 0-11z"/></svg>"#,
            Self::Star => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M8 2.2l1.8 3.6 4 .6-2.9 2.8.7 4L8 11.3l-3.6 1.9.7-4-2.9-2.8 4-.6L8 2.2z"/></svg>"#,
            Self::StarFilled => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="white" stroke="white" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"><path d="M8 2.2l1.8 3.6 4 .6-2.9 2.8.7 4L8 11.3l-3.6 1.9.7-4-2.9-2.8 4-.6L8 2.2z"/></svg>"#,
            Self::Shield => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M8 2L3 4.2v3.6c0 3 2.1 5.3 5 6.2 2.9-.9 5-3.2 5-6.2V4.2L8 2z"/></svg>"#,
            Self::ShieldOff => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M8 2L3 4.2v3.6c0 3 2.1 5.3 5 6.2 2.9-.9 5-3.2 5-6.2V4.2L8 2z"/><path d="M3 3l10 10"/></svg>"#,
            Self::Download => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M8 2.5v7.5"/><path d="M5 7.5L8 10.5l3-3"/><path d="M3 13h10"/></svg>"#,
            Self::Moon => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M12.8 9.8A5.2 5.2 0 0 1 6.2 3.2a5.5 5.5 0 1 0 6.6 6.6z"/></svg>"#,
            Self::Pin => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M9.5 2.5l4 4-3 3-1 3.5-3-3-3.5 3.5"/><path d="M6.5 9.5L3 6l3.5-1 3-2.5"/></svg>"#,
            Self::Cpu => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="4" width="8" height="8" rx="1.2"/><path d="M6 2v2M10 2v2M6 12v2M10 12v2M2 6h2M2 10h2M12 6h2M12 10h2"/></svg>"#,
            Self::Sliders => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round"><path d="M3 4.5h10M3 8h10M3 11.5h10"/><circle cx="6" cy="4.5" r="1.2" fill="white"/><circle cx="10.5" cy="8" r="1.2" fill="white"/><circle cx="7" cy="11.5" r="1.2" fill="white"/></svg>"#,
            Self::Trash => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M3 4.5h10"/><path d="M6 4.5V3h4v1.5"/><path d="M4.5 4.5l.7 8.5h5.6l.7-8.5"/></svg>"#,
            Self::ExternalLink => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M9.5 3H13v3.5"/><path d="M7.5 8.5L13 3"/><path d="M12 9v3.5a.5.5 0 0 1-.5.5h-8a.5.5 0 0 1-.5-.5v-8a.5.5 0 0 1 .5-.5H7"/></svg>"#,
            Self::MoreHorizontal => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="white"><circle cx="3.5" cy="8" r="1.2"/><circle cx="8" cy="8" r="1.2"/><circle cx="12.5" cy="8" r="1.2"/></svg>"#,
            Self::Sidebar => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="2.2" y="2.8" width="11.6" height="10.4" rx="1.8"/><path d="M6 2.8v10.4"/></svg>"#,
            Self::History => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M2.8 8a5.2 5.2 0 1 0 1.4-3.6L2.8 5.8"/><path d="M2.8 3v2.8h2.8"/><path d="M8 5.5V8l2 1.2"/></svg>"#,
            Self::Bookmark => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M4 2.5h8a.8.8 0 0 1 .8.8v10.2L8 10.7l-4.8 2.8V3.3a.8.8 0 0 1 .8-.8z"/></svg>"#,
            Self::ChevronRight => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M6 3.8L10.2 8 6 12.2"/></svg>"#,
            Self::Info => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="8" r="5.6"/><path d="M8 7.5v3.5"/><circle cx="8" cy="5.2" r="0.6" fill="white" stroke="none"/></svg>"#,
            Self::Folder => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 4.2a1.2 1.2 0 0 1 1.2-1.2h3l1.4 1.6h4.2a1.2 1.2 0 0 1 1.2 1.2v5.8a1.2 1.2 0 0 1-1.2 1.2H3.7a1.2 1.2 0 0 1-1.2-1.2V4.2z"/></svg>"#,
            Self::Link => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M6.8 9.2a2.8 2.8 0 0 0 4 0l1.6-1.6a2.8 2.8 0 0 0-4-4l-.9.9"/><path d="M9.2 6.8a2.8 2.8 0 0 0-4 0L3.6 8.4a2.8 2.8 0 0 0 4 4l.9-.9"/></svg>"#,
            Self::Keyboard => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="4" width="12" height="8" rx="1.5"/><path d="M5 7h.5M8 7h.5M11 7h.5M5.5 9.8h5"/></svg>"#,
            Self::Tabs => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="2.2" y="3" width="11.6" height="10" rx="1.6"/><path d="M2.2 6.2h11.6"/><path d="M7.5 3v3.2"/></svg>"#,
            Self::Mail => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="2.2" y="3.5" width="11.6" height="9" rx="1.5"/><path d="M2.6 4.5L8 8.8l5.4-4.3"/></svg>"#,
            Self::Copy => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="5.5" y="5.5" width="8" height="8" rx="1.4"/><path d="M10.5 5.5V3.8A1.3 1.3 0 0 0 9.2 2.5H3.8A1.3 1.3 0 0 0 2.5 3.8v5.4a1.3 1.3 0 0 0 1.3 1.3h1.7"/></svg>"#,
            Self::Key => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><circle cx="5.5" cy="8.5" r="2.8"/><path d="M8 7.5L13.2 2.8"/><path d="M11 4.8l1.6 1.6"/><path d="M12.5 3.5l1.3 1.3"/></svg>"#,
            Self::Upload => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M8 10.5V3"/><path d="M5 5.8L8 2.8l3 3"/><path d="M3 13h10"/></svg>"#,
            Self::Check => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M3.2 8.4L6.5 11.6L12.8 4.6"/></svg>"#,
            Self::Volume2 => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 6.2h2.6l3.4-2.7v9L5.1 9.8H2.5z"/><path d="M11 5.6a3.5 3.5 0 0 1 0 4.8"/><path d="M12.8 3.8a6 6 0 0 1 0 8.4"/></svg>"#,
            Self::VolumeX => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 6.2h2.6l3.4-2.7v9L5.1 9.8H2.5z"/><path d="M11 6l3 4M14 6l-3 4"/></svg>"#,
            Self::Columns => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="2.2" y="2.8" width="11.6" height="10.4" rx="1.6"/><path d="M8 2.8v10.4"/></svg>"#,
            Self::Eye => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M1.8 8s2.4-4 6.2-4 6.2 4 6.2 4-2.4 4-6.2 4-6.2-4-6.2-4z"/><circle cx="8" cy="8" r="1.8"/></svg>"#,
            Self::Layers => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M8 2.2L2.2 5.4 8 8.6l5.8-3.2L8 2.2z"/><path d="M2.2 8.2L8 11.4l5.8-3.2"/><path d="M2.2 10.8L8 14l5.8-3.2"/></svg>"#,
            Self::Lock => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="3.5" y="7" width="9" height="6.5" rx="1.4"/><path d="M5.5 7V5.2a2.5 2.5 0 0 1 5 0V7"/></svg>"#,
            Self::ChevronDown => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M3.8 6L8 10.2 12.2 6"/></svg>"#,
            Self::Puzzle => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M6.2 2.5a1.5 1.5 0 0 1 3 0v1h2.3a1 1 0 0 1 1 1v2.3h1a1.5 1.5 0 0 1 0 3h-1v2.7a1 1 0 0 1-1 1H3.5a1 1 0 0 1-1-1V9.8h1a1.5 1.5 0 0 0 0-3h-1V4.5a1 1 0 0 1 1-1h2.7v-1z"/></svg>"#,
            Self::Incognito => br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="white" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M2 7.5h12"/><path d="M4.2 7.5L5.3 3.2a1 1 0 0 1 1-.7h3.4a1 1 0 0 1 1 .7l1.1 4.3"/><circle cx="5.4" cy="11.2" r="2"/><circle cx="10.6" cy="11.2" r="2"/><path d="M7.4 11.2h1.2"/></svg>"#,
        }
    }
}

/// Renders a pixel-aligned monochrome vector SVG icon tinted to `color`.
#[must_use]
pub fn view(kind: Icon, size: f32, color: Color) -> Element<'static, Message> {
    svg::Svg::new(cached_handle(kind))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_, _| svg::Style { color: Some(color) })
        .into()
}
