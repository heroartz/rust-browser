//! Native `iced` internal page router (`velo://newtab`, `velo://history`,
//! `velo://downloads`, `velo://settings`, `velo://about`).

pub mod about;
pub mod bookmarks;
pub mod downloads;
pub mod error;
pub mod extensions;
pub mod history;
pub mod newtab;
pub mod settings;

use crate::app::Message;
use crate::downloads::DownloadItem;
use crate::theme::GeistPalette;
use history::HistoryFilter;
use iced::Element;
use settings::SettingsSection;
use velo_core::{
    AppConfig, Bookmark, DetectedBrowserProfile, DownloadRecord, ExtensionRecord, HistoryEntry,
    ImportOptions, ImportReport, ImportedEmail, InternalPage, SavedAccount, UpdateReleaseInfo,
};
use velo_engine::EngineBackendKind;
use velo_win_platform::memory::MemorySnapshot;
use velo_win_platform::system::SystemHardwareProfile;

/// Shared context passed to internal page renderers.
pub struct InternalPageContext<'a> {
    pub palette: GeistPalette,
    pub in_private: bool,
    pub config: &'a AppConfig,
    pub settings_section: SettingsSection,
    pub settings_search: &'a str,
    pub newtab_query: &'a str,
    pub homepage_draft: &'a str,
    pub bookmarks: &'a [Bookmark],
    pub bookmark_folders: &'a [String],
    pub selected_bookmark_folder: &'a str,
    pub bookmarks_search: &'a str,
    pub top_sites: &'a [HistoryEntry],
    pub history_entries: &'a [HistoryEntry],
    pub history_search: &'a str,
    pub history_filter: HistoryFilter,
    pub history_visible_limit: usize,
    pub active_downloads: &'a [DownloadItem],
    pub saved_downloads: &'a [(DownloadRecord, bool)],
    pub downloads_search: &'a str,
    pub downloads_visible_limit: usize,
    pub bookmarks_visible_limit: usize,
    pub allowlisted_hosts: &'a [String],
    pub blocked_count: u64,
    pub db_path_display: &'a str,
    pub memory: MemorySnapshot,
    pub live_webviews: usize,
    /// Engine this window runs.
    pub engine: EngineBackendKind,
    /// Engine the next start will use.
    pub engine_choice: EngineBackendKind,
    pub total_tabs: usize,
    pub detected_profiles: &'a [DetectedBrowserProfile],
    pub selected_profile_idx: usize,
    pub import_options: ImportOptions,
    pub import_in_progress: bool,
    pub last_import_report: Option<&'a ImportReport>,
    pub import_status_banner: Option<&'a str>,
    pub imported_emails: &'a [ImportedEmail],
    pub saved_accounts: &'a [SavedAccount],
    pub accounts_search: &'a str,
    pub emails_visible_limit: usize,
    pub accounts_visible_limit: usize,
    pub update_checking: bool,
    pub update_installing: bool,
    pub update_status_text: Option<&'a str>,
    pub available_update: Option<&'a UpdateReleaseInfo>,
    pub hardware: SystemHardwareProfile,
    pub eco_active: bool,
    pub extensions: &'a [ExtensionRecord],
    pub ext_store_input: &'a str,
    pub ext_install_in_progress: bool,
    pub ext_status_banner: Option<&'a str>,
    pub pending_ext_install: Option<&'a ExtensionRecord>,
}

/// Renders the requested `InternalPage` using the active Zen/Geist palette.
pub fn view<'a>(page: InternalPage, ctx: &InternalPageContext<'a>) -> Element<'a, Message> {
    match page {
        InternalPage::NewTab => {
            if ctx.in_private {
                newtab::view_incognito(
                    ctx.palette,
                    ctx.newtab_query,
                    ctx.config.block_third_party_cookies_in_private,
                )
            } else {
                newtab::view(ctx.palette, ctx.newtab_query, ctx.bookmarks, ctx.top_sites)
            }
        }
        InternalPage::History => history::view(
            ctx.palette,
            ctx.history_entries,
            ctx.history_search,
            ctx.history_filter,
            ctx.history_visible_limit,
        ),
        InternalPage::Bookmarks => bookmarks::view(
            ctx.palette,
            ctx.bookmarks,
            ctx.bookmark_folders,
            ctx.selected_bookmark_folder,
            ctx.bookmarks_search,
            ctx.bookmarks_visible_limit,
        ),
        InternalPage::Downloads => downloads::view(
            ctx.palette,
            ctx.active_downloads,
            ctx.saved_downloads,
            ctx.downloads_search,
            ctx.downloads_visible_limit,
        ),
        InternalPage::Extensions => extensions::view(
            ctx.palette,
            ctx.extensions,
            ctx.ext_store_input,
            ctx.ext_install_in_progress,
            ctx.ext_status_banner,
            ctx.pending_ext_install,
        ),
        InternalPage::Settings => settings::view(ctx),
        InternalPage::About => about::view(
            ctx.palette,
            ctx.memory,
            ctx.engine,
            ctx.live_webviews,
            ctx.total_tabs,
            ctx.blocked_count,
            ctx.db_path_display,
        ),
    }
}
