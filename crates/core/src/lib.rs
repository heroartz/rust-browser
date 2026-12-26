//! Core domain types, configuration, tab lifecycle models, page routing, and
//! shared contracts for the Velo Windows-native browser.

pub mod config;
pub mod page;
pub mod session;
pub mod tab;
pub mod updater;
pub mod workspace;

pub use config::{
    AppConfig, LayoutMode, PerformanceProfile, SearchEngine, StartupBehavior, SuspensionPolicy,
    ThemeMode, WebColorScheme, WebThemePreference, WindowBoundsConfig,
};
pub use page::{InternalPage, PageTarget, resolve_input, sanitize_download_filename};
pub use session::{
    Bookmark, BrowserSourceKind, DetectedBrowserProfile, DownloadRecord, HistoryEntry,
    ImportOptions, ImportReport, ImportedEmail, SavedAccount, SessionSnapshot,
};
pub use tab::{
    SuspensionAction, TabId, TabLifecycle, TabMemoryState, TabMeta, evaluate_suspension,
    evaluate_suspension_for_visible, evaluate_suspension_with_pressure,
};
pub use updater::{
    DEFAULT_UPDATE_CHECK_INTERVAL_SECS, SemVer, UpdateCache, UpdateCheckOutcome, UpdateReleaseInfo,
    parse_github_owner_repo, parse_github_release_response, parse_sha256_for_asset,
    verify_sha256_hex,
};
pub use workspace::{
    ClosedEntry, ClosedTabStack, GlanceState, MAX_CLOSED_STACK, SplitOrientation, SplitPane,
    SplitViewState, TabGroup, TabGroupColor, TabGroupId, Workspace, WorkspaceId,
    WorkspaceSessionMeta, tabs_to_demote_on_workspace_switch,
};
