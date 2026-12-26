//! Core domain types, configuration, tab lifecycle models, page routing, and
//! shared contracts for the Velo Windows-native browser.

pub mod config;
pub mod page;
pub mod session;
pub mod tab;
pub mod updater;

pub use config::{
    AppConfig, LayoutMode, SearchEngine, SuspensionPolicy, ThemeMode, WebColorScheme,
    WebThemePreference,
};
pub use page::{InternalPage, PageTarget, resolve_input};
pub use session::{
    Bookmark, BrowserSourceKind, DetectedBrowserProfile, DownloadRecord, HistoryEntry,
    ImportOptions, ImportReport, ImportedEmail, SavedAccount, SessionSnapshot,
};
pub use tab::{SuspensionAction, TabId, TabLifecycle, TabMemoryState, TabMeta, evaluate_suspension};
pub use updater::{
    DEFAULT_UPDATE_CHECK_INTERVAL_SECS, SemVer, UpdateCache, UpdateCheckOutcome,
    UpdateReleaseInfo, parse_github_owner_repo, parse_github_release_response,
};
