//! Main application state machine (`BrowserApp`):
//! - Dual live layout modes: `LayoutMode::ZenSidebar` (vertical sidebar) and
//!   `LayoutMode::ClassicTop` (Chrome-style 2-row top tabs + pill omnibox)
//! - App-only RAM badge (`velo.exe` Working Set)
//! - True `F11` & HTML5 video fullscreen + taskbar-aware Maximize (`rcWork`)
//! - Automatic omnibox unfocus when clicking into WebView2 (`GotFocus`)

use crate::anim::UiAnimations;
use crate::classic_bar::{self, ClassicBarProps};
use crate::downloads::{self, DOWNLOADS_PANEL_WIDTH, DownloadItem};
use crate::menu::{self, MENU_PANEL_WIDTH};
use crate::overlays::{
    self, BOOKMARKS_BAR_HEIGHT, CONTEXT_PANEL_WIDTH, EXT_POPUP_BAR_HEIGHT, EXTENSIONS_PANEL_WIDTH,
    FIND_BAR_HEIGHT, FIND_INPUT_ID, GLANCE_BAR_HEIGHT, INCOGNITO_PANEL_WIDTH,
    SITE_INFO_PANEL_WIDTH, SPLIT_BAR_HEIGHT, UPDATE_BANNER_HEIGHT,
};
use crate::pages::error::{LoadError, Reason};
use crate::pages::history::HistoryFilter;
use crate::pages::settings::SettingsSection;
use crate::pages::{self, InternalPageContext, newtab::NEWTAB_INPUT_ID};
use crate::palette::{self, PALETTE_INPUT_ID, PaletteCommand, PaletteItem, PaletteState};
use crate::sidebar::{self, SidebarProps};
use crate::theme::{FONT_MONO, FONT_SANS, GeistPalette, RADIUS_LG, box_style, pill_button_style};
use crate::topbar::{self, ADDRESS_BAR_ID, FRAME_PADDING, STATUS_BAR_HEIGHT};
use crate::web::{self, EdgePolicy, PageSurface, WebHost, WebHostConfig, bounds_of, rect_of};
use iced::futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use iced::futures::channel::oneshot;
use iced::futures::{SinkExt, Stream, StreamExt};
use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::widget::{Id, Space, button, column, container, mouse_area, operation, row, stack, text};
use iced::{
    Alignment, Color, Element, Length, Padding, Subscription, Task, Theme, clipboard, stream, time,
    window,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, error, info, warn};
use velo_adblock::AdblockEngine;
use velo_core::{
    AppConfig, Bookmark, ClosedEntry, ClosedTabStack, DEFAULT_UPDATE_CHECK_INTERVAL_SECS,
    DetectedBrowserProfile, DownloadRecord, ExtensionInstallSource, ExtensionRecord, GlanceState,
    HistoryEntry, ImportOptions, ImportReport, ImportedEmail, InternalPage, LayoutMode,
    MemoryPressure, PageTarget, PerformanceProfile, SavedAccount, SearchEngine, SplitOrientation,
    SplitPane, SplitViewState, StartupBehavior, SuspensionAction, TabGroup, TabGroupColor,
    TabGroupId, TabId, TabMemoryState, TabMeta, ThemeMode, UpdateCache, UpdateCheckOutcome,
    UpdateReleaseInfo, WebThemePreference, WindowBoundsConfig, Workspace, WorkspaceId,
    WorkspaceSessionMeta, chrome_web_store_crx_url, evaluate_dynamic_memory_pressure,
    filter_extensions_for_mode, install_extension_from_archive_bytes, install_unpacked_extension,
    parse_chrome_web_store_id, parse_github_owner_repo, parse_github_release_response,
    parse_sha256_for_asset, resolve_input, tabs_to_demote_on_workspace_switch, verify_sha256_hex,
};
use velo_engine::{
    BrowserShortcut, DownloadStatus, DownloadUpdate, EngineBackendKind, EngineEvent,
    TabEngineEvent, ViewportBounds, WebView2Engine, WebView2Pool,
};
use velo_net::CookieJar;
use velo_runtime::is_internal_url;
use velo_storage::chrome_import::{
    discover_browser_profiles, import_chrome_csv_into_db, import_chrome_profile_into_db,
};
use velo_storage::{AsyncDbWriter, COOKIES_FILE, DbWriteOp, StoragePaths, VeloDatabase};
use velo_win_platform::dialog::{
    pick_csv_file, pick_extension_folder, pick_extension_package_file,
};
use velo_win_platform::dwm::{DwmThemeConfig, apply_dwm_styling, sample_dwm_timing, set_dwm_theme};
use velo_win_platform::frameless::{
    TitlebarMetrics, bring_window_to_foreground, client_geometry, close_window, focus_window,
    get_window_bounds, install_frameless_subclass, is_window_focused, is_window_minimized,
    minimize_window, restore_window_bounds, set_edge_hover_callback, set_move_callback,
    set_resize_callback, set_window_fullscreen, toggle_maximize_window, update_titlebar_metrics,
};
use velo_win_platform::http::{
    https_download_bytes, https_download_to_file_with_progress, https_get_json_with_etag,
    https_get_url_text,
};
use velo_win_platform::memory::{
    MemoryPressureLevel, MemorySnapshot, measure_browser_memory_tree, trim_working_set,
};
use velo_win_platform::single_instance::SingleInstanceCommand;
use velo_win_platform::system::{
    SystemHardwareProfile, set_current_thread_background, set_current_thread_below_normal,
    sha256_file_hex,
};
use velo_win_platform::vault::{protect_secret, unprotect_secret};
use velo_win_platform::{open_downloads_folder, open_path_default, reveal_in_explorer};
use windows::Win32::Foundation::{HWND, RECT};

const BLUR_TARGET_ID: &str = "__velo_blur_sink";
const MAINTENANCE_INTERVAL_SECS: u64 = 30;
const TELEMETRY_SAMPLE_SECS_STANDARD: u64 = 3;
const TELEMETRY_SAMPLE_SECS_ECO: u64 = 8;
const UPDATE_STARTUP_DELAY_SECS: u64 = 4;
const UPDATE_HTTP_TIMEOUT_MS: i32 = 6_500;
const UPDATE_DOWNLOAD_TIMEOUT_MS: i32 = 30_000;
const DOWNLOAD_UI_THROTTLE_MS: u128 = 220;
const PALETTE_HISTORY_DEBOUNCE_MS: u64 = 95;
const PAGE_SEARCH_DEBOUNCE_MS: u64 = 55;
const HISTORY_PAGE_CHUNK: usize = 60;
const DOWNLOADS_PAGE_CHUNK: usize = 50;
const BOOKMARKS_PAGE_CHUNK: usize = 80;
const EMAILS_PAGE_CHUNK: usize = 8;
const ACCOUNTS_PAGE_CHUNK: usize = 12;

#[derive(Debug, Clone)]
pub enum PageQueryResult {
    History {
        seq: u64,
        entries: Vec<HistoryEntry>,
    },
    Downloads {
        seq: u64,
        records: Vec<(DownloadRecord, bool)>,
    },
    ImportProfiles {
        profiles: Vec<DetectedBrowserProfile>,
        announce: bool,
    },
    ImportCaches {
        seq: u64,
        emails: Vec<ImportedEmail>,
        accounts: Vec<SavedAccount>,
    },
}

/// CLI flags passed from `main()` into `BrowserApp::boot()`.
#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    pub portable: bool,
    pub fresh: bool,
    pub reset_profile: bool,
    pub in_private: bool,
    pub layout_override: Option<LayoutMode>,
    pub user_data_dir: Option<PathBuf>,
    pub initial_urls: Vec<String>,
    /// Engine name from `--engine`, before the saved setting is considered.
    pub engine: Option<String>,
    /// `--minimal-shell`: the bare Win32 window `velo-bench` measures.
    pub minimal_shell: bool,
}

static LAUNCH_OPTIONS: OnceLock<LaunchOptions> = OnceLock::new();
static ENGINE_EVENT_RX: OnceLock<Mutex<Option<UnboundedReceiver<TabEngineEvent>>>> =
    OnceLock::new();
static SINGLE_INSTANCE_RX: OnceLock<Mutex<Option<UnboundedReceiver<SingleInstanceCommand>>>> =
    OnceLock::new();
static EDGE_HOVER_RX: OnceLock<Mutex<Option<UnboundedReceiver<bool>>>> = OnceLock::new();
static UPDATE_PROGRESS_RX: OnceLock<Mutex<Option<UnboundedReceiver<u8>>>> = OnceLock::new();
static PAGE_QUERY_RX: OnceLock<Mutex<Option<UnboundedReceiver<PageQueryResult>>>> = OnceLock::new();

/// The search engine whose result pages `engine` can draw.
fn effective_search_engine(config: &AppConfig, engine: EngineBackendKind) -> SearchEngine {
    match engine {
        EngineBackendKind::VeloNative => config.search_engine.for_velo_web(),
        EngineBackendKind::WebView2DrmFallback => config.search_engine.clone(),
    }
}

fn launch_engine() -> EngineBackendKind {
    LAUNCH_OPTIONS
        .get()
        .map_or(EngineBackendKind::VeloNative, web::selected_engine)
}

pub fn set_launch_options(opts: LaunchOptions) {
    let _ = LAUNCH_OPTIONS.set(opts);
}

pub fn set_single_instance_rx(rx: UnboundedReceiver<SingleInstanceCommand>) {
    let _ = SINGLE_INSTANCE_RX.set(Mutex::new(Some(rx)));
}

#[derive(Debug, Clone)]
pub enum Message {
    WindowReady(Option<u64>),
    WindowResized(f32),
    EngineEvent(TabEngineEvent),
    SingleInstance(SingleInstanceCommand),
    AnimFrame,
    TelemetryTick,
    MaintenanceTick,
    MemorySampled(MemorySnapshot),

    // Window & shell controls
    Minimize,
    ToggleMaximize,
    ToggleFullscreen,
    Close,
    ToggleSidebar,
    ToggleAppMenu,
    SetLayoutMode(LayoutMode),

    // Tab management & hover
    NewTab,
    SelectTab(TabId),
    CloseTab(TabId),
    CloseActiveTab,
    ReopenClosedTab,
    NextTab,
    PrevTab,
    JumpToTab(usize),
    JumpToLastTab,
    TabHovered(Option<TabId>),

    // Hybrid suspension, memory trimming & telemetry
    SuspendInactiveTabs,
    DiscardInactiveTabs,
    TrimMemoryNow,
    ToggleRamBadge,
    SetSoftSuspendMins(u64),
    SetDiscardMins(u64),
    SetRendererProcessLimit(u32),

    // Adblock & Bookmarks & Storage
    ToggleAdblockGlobal,
    ToggleAdblockForCurrentSite,
    ToggleAdblockForHost(String),
    ToggleBookmarkActive,
    ClearHistory,

    // Downloads Popover & Full Pages (`velo://downloads`, `velo://history`)
    ToggleDownloadsPopover,
    OpenDownloadsPage,
    DownloadsSearchChanged(String),
    OpenDownloadsFolder,
    OpenDownloadedFile(PathBuf),
    DeleteDownloadRecord(i64),
    ClearDownloadsHistory,
    CancelDownload(u64),
    RevealDownloadInFolder(PathBuf),
    HistorySearchChanged(String),
    SelectHistoryFilter(HistoryFilter),
    DeleteHistoryEntry(i64),
    LoadMoreHistory,
    LoadMoreDownloads,
    LoadMoreBookmarks,
    LoadMoreEmails,
    LoadMoreAccounts,
    PageQueryLoaded(PageQueryResult),

    // Navigation & omnibox
    GoBack,
    GoForward,
    GoHome,
    Reload,
    HardReload,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    OpenDevTools,
    ViewPageSource,
    InspectTab(TabId),
    ViewTabSource(TabId),
    OpenHistory,
    AddressChanged(String),
    AddressSubmitted,
    NavigateCurrent(String),

    // New Tab page input
    NewTabQueryChanged(String),
    NewTabQuerySubmitted,

    // Command Palette (`Ctrl+K`)
    TogglePalette,
    PaletteQueryChanged(String),
    PaletteMoveUp,
    PaletteMoveDown,
    PaletteSubmit,
    PaletteExecuteIndex(usize),

    // Settings (`velo://settings`)
    SelectSettingsSection(SettingsSection),
    SettingsSearchChanged(String),
    SelectEngine(EngineBackendKind),
    RetryLoad(TabId),
    PageKey(&'static str),
    PageText(String),
    ReadClipboardForPage,
    SetPerformanceProfile(PerformanceProfile),
    SetStartupBehavior(StartupBehavior),
    SetTheme(ThemeMode),
    SetWebThemePreference(WebThemePreference),
    SetSearchEngine(SearchEngine),
    HomepageDraftChanged(String),
    ApplyHomepage,
    ClearBrowsingData,
    ResetBrowser,
    ReloadCrashedTab,

    // Chrome / Chromium Import & Accounts
    OpenImportSettings,
    RescanBrowserProfiles,
    SelectBrowserProfile(usize),
    ToggleImportHistory,
    ToggleImportBookmarks,
    ToggleImportEmailsAccounts,
    RunChromeProfileImport,
    RunChromeImportAllProfiles,
    StartChromeCsvImport,
    ChromeImportCompleted(Result<ImportReport, String>),
    AccountsSearchChanged(String),
    CopyToClipboard {
        label: String,
        text: String,
    },
    CopyAccountPassword(i64),
    OpenUrlInNewTab(String),
    DeleteImportedEmail(i64),
    DeleteSavedAccount(i64),
    ClearImportedAccounts,

    // Keyboard shortcuts & Updates
    FocusAddressBar,
    EscapePressed,
    ToggleAutoCheckUpdates,
    CheckForUpdatesManual,
    PeriodicUpdateTick,
    UpdateCheckCompleted {
        manual: bool,
        outcome: UpdateCheckOutcome,
        etag: Option<String>,
    },
    UpdateDownloadProgress(u8),
    OpenUpdateDownload,
    InstallVerifiedUpdate,
    UpdateInstallCompleted(Result<PathBuf, String>),
    DismissUpdateNotification,

    // v1.1.0 Zen + Chrome Features (Workspaces, Essentials, Groups, Split View, Glance, Compact, Bookmarks, Find, Site Info, Private)
    CompactEdgeHovered(bool),
    ToggleCompactMode,
    AdjustSidebarWidth(i16),
    ToggleBookmarksBar,
    OpenBookmarksPage,
    SelectBookmarkFolder(String),
    BookmarksSearchChanged(String),
    RemoveBookmarkUrl(String),
    CopyCurrentUrl,
    NewPrivateWindow,

    // Workspaces
    SwitchWorkspaceIndex(usize),
    CreateWorkspace,
    MoveTabToWorkspace(TabId, WorkspaceId),

    // Tab Context Menu & Tab Actions
    OpenTabContextMenu(TabId),
    CloseTabContextMenu,
    ReloadTab(TabId),
    DuplicateTab(TabId),
    TogglePinTab(TabId),
    ToggleEssentialTab(TabId),
    ToggleMuteTab(TabId),
    DiscardSpecificTab(TabId),
    CloseOtherTabs(TabId),
    CloseTabsToRight(TabId),

    // Tab Groups
    CreateGroupWithTab(TabId, TabGroupColor),
    AssignTabToGroup(TabId, TabGroupId),
    RemoveTabFromGroup(TabId),
    ToggleTabGroupCollapsed(TabGroupId),
    CloseTabGroup(TabGroupId),

    // Split View
    ToggleSplitView,
    OpenTabInSplitView(TabId),
    SetSplitOrientation(SplitOrientation),
    ToggleSplitOrientation,
    FocusSplitPane(SplitPane),
    SwapSplitPanes,
    AdjustSplitRatio(f32),
    CloseSplitView,

    // Zen Glance
    OpenGlance(String),
    PromoteGlanceToTab,
    CloseGlance,

    // In-Page Find (`Ctrl+F`)
    OpenFindBar,
    FindQueryChanged(String),
    FindNext,
    FindPrev,
    CloseFindBar,

    // Site Info & Adblock Popover
    ToggleSiteInfoPopover,
    ClearCurrentSiteData,

    // Debounced async palette history results (`Ctrl+K` / `Ctrl+Shift+A`)
    OpenTabSearch,
    PaletteHistoryLoaded {
        seq: u64,
        entries: Vec<HistoryEntry>,
    },

    // Incognito popover & privacy controls
    ToggleIncognitoPopover,
    ToggleIncognitoThirdPartyCookies,

    // Chrome Extensions (`velo://extensions`, CRX3/ZIP/Unpacked/Web Store, toolbar popup)
    OpenExtensionsPage,
    ToggleExtensionsPopover,
    ExtensionStoreInputChanged(String),
    InstallExtensionFromStore,
    InstallExtensionFromFile,
    InstallExtensionFromFolder,
    ExtensionPackagePrepared(Result<ExtensionRecord, String>),
    ConfirmPendingExtensionInstall,
    CancelPendingExtensionInstall,
    ToggleExtensionEnabled(String),
    ToggleExtensionPinned(String),
    ToggleExtensionIncognito(String),
    RemoveExtension(String),
    TriggerExtensionAction(String),
    CloseExtensionPopup,
}

pub struct BrowserApp {
    started_at: Instant,
    hardware: SystemHardwareProfile,
    in_private: bool,
    private_temp_dir: Option<PathBuf>,
    config: AppConfig,
    settings_section: SettingsSection,
    settings_search: String,
    storage: Option<StoragePaths>,
    db: Option<VeloDatabase>,
    db_writer: Option<AsyncDbWriter>,
    db_path_display: String,
    adblock: Arc<AdblockEngine>,
    adblock_ui_seq: u64,

    hwnd: Option<HWND>,
    window_width_logical: f32,
    is_fullscreen: bool,
    /// Web pages, whichever engine renders them. Created with the window, but no engine
    /// starts before the first web address.
    pool: Option<WebHost>,
    /// Tabs whose last navigation failed; they show an error page instead of web content.
    load_errors: HashMap<TabId, LoadError>,
    /// Web engine chosen for the next start.
    engine_choice: EngineBackendKind,
    active_surface: Rc<RefCell<Option<PageSurface>>>,
    secondary_surface: Rc<RefCell<Option<PageSurface>>>,
    glance_surface: Rc<RefCell<Option<PageSurface>>>,
    ext_popup_surface: Rc<RefCell<Option<PageSurface>>>,
    split_layout_shared: Rc<RefCell<Option<(SplitOrientation, f32)>>>,
    event_tx: UnboundedSender<TabEngineEvent>,
    edge_hover_tx: UnboundedSender<bool>,
    update_progress_tx: UnboundedSender<u8>,
    page_query_tx: UnboundedSender<PageQueryResult>,

    sidebar_collapsed: bool,
    compact_revealed: bool,
    menu_open: bool,
    site_info_open: bool,
    incognito_popover_open: bool,
    extensions_popover_open: bool,
    context_menu_tab: Option<TabId>,

    // Chrome Extensions state & pooled toolbar popup host
    extensions: Vec<ExtensionRecord>,
    ext_store_input: String,
    ext_install_in_progress: bool,
    ext_status_banner: Option<String>,
    pending_ext_install: Option<ExtensionRecord>,
    active_ext_popup: Option<(String, String, Option<String>)>,

    workspaces: Vec<Workspace>,
    active_workspace: WorkspaceId,
    next_workspace_id: u32,
    groups: Vec<TabGroup>,
    next_group_id: u32,
    split_view: Option<SplitViewState>,
    glance: GlanceState,

    find_open: bool,
    find_query: String,
    find_active_match: u32,
    find_total_matches: u32,

    tabs: Vec<TabMeta>,
    active_index: usize,
    hovered_tab_id: Option<TabId>,
    closed_stack: ClosedTabStack,

    downloads: Vec<DownloadItem>,
    downloads_open: bool,
    downloads_history_cache: Vec<(DownloadRecord, bool)>,
    downloads_search: String,
    downloads_query_seq: u64,
    downloads_visible_limit: usize,
    last_download_ui_emit: Instant,

    history_page_entries: Vec<HistoryEntry>,
    history_search: String,
    history_filter: HistoryFilter,
    history_query_seq: u64,
    history_visible_limit: usize,

    bookmarks_cache: Vec<Bookmark>,
    bookmark_folders_cache: Vec<String>,
    selected_bookmark_folder: String,
    bookmarks_search: String,
    bookmarks_visible_limit: usize,
    top_sites_cache: Vec<HistoryEntry>,
    palette_history: Vec<HistoryEntry>,
    palette_search_seq: u64,
    allowlisted_hosts_cache: Vec<String>,
    active_url_bookmarked: bool,

    memory: MemorySnapshot,
    address_input: String,
    address_focused: bool,
    newtab_query: String,
    homepage_draft: String,
    palette: PaletteState,
    anim: UiAnimations,

    // Chrome / Chromium Migration & Imported Accounts
    detected_profiles: Vec<DetectedBrowserProfile>,
    selected_profile_idx: usize,
    import_options: ImportOptions,
    import_in_progress: bool,
    last_import_report: Option<ImportReport>,
    import_status_banner: Option<String>,
    imported_emails_cache: Vec<ImportedEmail>,
    saved_accounts_cache: Vec<SavedAccount>,
    accounts_search: String,
    import_query_seq: u64,
    emails_visible_limit: usize,
    accounts_visible_limit: usize,

    // In-app lightweight GitHub Releases update checker
    update_cache: UpdateCache,
    update_checking: bool,
    update_installing: bool,
    update_download_percent: Option<u8>,
    update_status_text: Option<String>,
}

impl BrowserApp {
    pub fn boot() -> (Self, Task<Message>) {
        let launch_opts = LAUNCH_OPTIONS.get().cloned().unwrap_or_default();
        let hardware = SystemHardwareProfile::detect();
        let in_private = launch_opts.in_private;

        let (storage, private_temp_dir) = if in_private {
            let dir = std::env::temp_dir().join(format!("velo-private-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            (None, Some(dir))
        } else if let Some(custom_dir) = launch_opts.user_data_dir.clone() {
            let st = match StoragePaths::initialize_custom(custom_dir, launch_opts.reset_profile) {
                Ok(paths) => Some(paths),
                Err(err) => {
                    error!(?err, "Failed to initialize custom --user-data-dir profile");
                    None
                }
            };
            (st, None)
        } else {
            let st = match StoragePaths::initialize_with_options(
                launch_opts.portable,
                launch_opts.reset_profile,
            ) {
                Ok(paths) => Some(paths),
                Err(err) => {
                    error!(?err, "Failed to initialize Velo storage profile");
                    None
                }
            };
            (st, None)
        };

        let is_first_run = in_private || storage.as_ref().is_none_or(|p| p.is_first_run);
        let db_path_display = if in_private {
            String::from("InPrivate (ephemeral memory only)")
        } else {
            storage.as_ref().map_or_else(
                || String::from("in-memory"),
                |p| p.database_file.display().to_string(),
            )
        };

        let db = if in_private {
            None
        } else {
            storage
                .as_ref()
                .and_then(|paths| match VeloDatabase::open(&paths.database_file) {
                    Ok(db) => Some(db),
                    Err(err) => {
                        error!(?err, "Failed to open SQLite WAL database");
                        None
                    }
                })
        };

        let db_writer = if in_private {
            None
        } else {
            storage
                .as_ref()
                .map(|paths| AsyncDbWriter::spawn(paths.database_file.clone()))
        };

        // InPrivate windows inherit user UI preferences (`LayoutMode`, `Theme`, `PerformanceProfile`,
        // `Adblock`, `SearchEngine`) strictly read-only from the normal profile DB, then immediately
        // drop the read-only handle so zero history/session/cookies are ever written.
        let (mut config, allowlist, extensions) = if in_private {
            let ro_db = StoragePaths::existing_database_file(launch_opts.portable)
                .and_then(|p| VeloDatabase::open_read_only(&p).ok());
            let inherited = ro_db
                .as_ref()
                .and_then(|d| d.load_config().ok().flatten())
                .unwrap_or_default()
                .inherit_for_private();
            let list = ro_db
                .as_ref()
                .map(|d| d.load_adblock_allowlist().unwrap_or_default())
                .unwrap_or_default();
            let exts = ro_db
                .as_ref()
                .and_then(|d| d.load_extensions().ok())
                .unwrap_or_default();
            (inherited, list, exts)
        } else {
            let cfg = db
                .as_ref()
                .and_then(|d| d.load_config().ok().flatten())
                .unwrap_or_default();
            let list = db
                .as_ref()
                .map(|d| d.load_adblock_allowlist().unwrap_or_default())
                .unwrap_or_default();
            let exts = db
                .as_ref()
                .and_then(|d| d.load_extensions().ok())
                .unwrap_or_default();
            (cfg, list, exts)
        };
        if let Some(layout) = launch_opts.layout_override {
            config.layout = layout;
        }

        let custom_filters = storage.as_ref().map(|p| p.custom_filters_file.clone());
        let adblock_cache = storage.as_ref().map(|p| p.adblock_cache_file.clone());
        // Non-blocking background initialization so startup never stalls compiling EasyList rules.
        let adblock = AdblockEngine::initialize_async(
            config.adblock_enabled,
            custom_filters,
            adblock_cache,
            allowlist,
        );
        let allowlisted_hosts_cache = adblock.allowlisted_hosts();

        let ws_meta = db
            .as_ref()
            .and_then(|d| d.load_workspace_meta().ok().flatten());
        let (workspaces, active_workspace, groups) = match ws_meta {
            Some(meta)
                if !meta.workspaces.is_empty() && !in_private && !launch_opts.reset_profile =>
            {
                let active_ws = if meta
                    .workspaces
                    .iter()
                    .any(|w| w.id == meta.active_workspace)
                {
                    meta.active_workspace
                } else {
                    meta.workspaces[0].id
                };
                (meta.workspaces, active_ws, meta.groups)
            }
            _ => (
                vec![Workspace::default_personal()],
                WorkspaceId::DEFAULT,
                Vec::new(),
            ),
        };
        let next_workspace_id = workspaces.iter().map(|w| w.id.0).max().unwrap_or(1) + 1;
        let next_group_id = groups.iter().map(|g| g.id.0).max().unwrap_or(0) + 1;

        // Zero-leak startup policy:
        // - Fresh profile, InPrivate, `--fresh`, `--reset-profile`, or default `StartupBehavior::NewTab`
        //   ALWAYS boots with a single clean `velo://newtab` (never leaks dev tabs!).
        // - Only restores prior session when user explicitly enabled `StartupBehavior::RestoreSession`.
        let engine_choice = launch_engine();
        let search_engine = effective_search_engine(&config, engine_choice);
        let (tabs, active_index) = if !launch_opts.initial_urls.is_empty() {
            let cli_tabs: Vec<TabMeta> = launch_opts
                .initial_urls
                .iter()
                .map(|raw| {
                    let target = resolve_cli_url(raw, &search_engine);
                    let mut t = TabMeta::from_target(target);
                    t.workspace_id = active_workspace;
                    t
                })
                .collect();
            (cli_tabs, 0)
        } else if !is_first_run
            && !launch_opts.fresh
            && !launch_opts.reset_profile
            && config.startup_behavior == StartupBehavior::RestoreSession
        {
            if let Some((restored, idx)) = db
                .as_ref()
                .and_then(|d| d.load_session(&search_engine).ok().flatten())
            {
                (restored, idx)
            } else {
                let mut t = TabMeta::new_tab();
                t.workspace_id = active_workspace;
                (vec![t], 0)
            }
        } else {
            let mut t = TabMeta::new_tab();
            t.workspace_id = active_workspace;
            (vec![t], 0)
        };

        let bookmarks_cache = db
            .as_ref()
            .and_then(|d| d.list_bookmarks().ok())
            .unwrap_or_default();
        let bookmark_folders_cache = db
            .as_ref()
            .and_then(|d| d.list_bookmark_folders().ok())
            .unwrap_or_default();
        let top_sites_cache = db
            .as_ref()
            .and_then(|d| d.top_sites(6).ok())
            .unwrap_or_default();

        let active_url = tabs[active_index].display_url().to_owned();
        let active_url_bookmarked = db
            .as_ref()
            .and_then(|d| d.is_bookmarked(&active_url).ok())
            .unwrap_or(false);
        let update_cache = db
            .as_ref()
            .and_then(|d| d.load_update_cache().ok())
            .unwrap_or_default();
        // Always perform a lightweight startup check (using saved ETag / `304 Not Modified`)
        // 4 seconds after launch so users get updates automatically without manual clicks.
        let should_auto_check = !in_private && config.auto_check_updates;
        let startup_etag = update_cache.etag.clone();

        let (event_tx, event_rx) = mpsc::unbounded();
        let _ = ENGINE_EVENT_RX.set(Mutex::new(Some(event_rx)));
        let (edge_hover_tx, edge_hover_rx) = mpsc::unbounded();
        let _ = EDGE_HOVER_RX.set(Mutex::new(Some(edge_hover_rx)));
        let (update_progress_tx, update_progress_rx) = mpsc::unbounded();
        let _ = UPDATE_PROGRESS_RX.set(Mutex::new(Some(update_progress_rx)));
        let (page_query_tx, page_query_rx) = mpsc::unbounded();
        let _ = PAGE_QUERY_RX.set(Mutex::new(Some(page_query_rx)));

        let homepage_draft = config.homepage.clone();
        let eco_active = config.is_eco_active(hardware.is_low_spec);
        let mut anim = UiAnimations::default();
        anim.set_reduced_motion(eco_active);

        let app = Self {
            started_at: Instant::now(),
            hardware,
            in_private,
            private_temp_dir,
            config,
            settings_section: SettingsSection::default(),
            settings_search: String::new(),
            storage,
            db,
            db_writer,
            db_path_display,
            adblock,
            adblock_ui_seq: 0,
            hwnd: None,
            window_width_logical: 1340.0,
            is_fullscreen: false,
            pool: None,
            load_errors: HashMap::new(),
            engine_choice,
            active_surface: Rc::new(RefCell::new(None)),
            secondary_surface: Rc::new(RefCell::new(None)),
            glance_surface: Rc::new(RefCell::new(None)),
            ext_popup_surface: Rc::new(RefCell::new(None)),
            split_layout_shared: Rc::new(RefCell::new(None)),
            event_tx,
            edge_hover_tx,
            update_progress_tx,
            page_query_tx,
            sidebar_collapsed: false,
            compact_revealed: false,
            menu_open: false,
            site_info_open: false,
            incognito_popover_open: false,
            extensions_popover_open: false,
            context_menu_tab: None,
            extensions,
            ext_store_input: String::new(),
            ext_install_in_progress: false,
            ext_status_banner: None,
            pending_ext_install: None,
            active_ext_popup: None,
            workspaces,
            active_workspace,
            next_workspace_id,
            groups,
            next_group_id,
            split_view: None,
            glance: GlanceState::default(),
            find_open: false,
            find_query: String::new(),
            find_active_match: 0,
            find_total_matches: 0,
            tabs,
            active_index,
            hovered_tab_id: None,
            closed_stack: ClosedTabStack::default(),
            downloads: Vec::new(),
            downloads_open: false,
            downloads_history_cache: Vec::new(),
            downloads_search: String::new(),
            downloads_query_seq: 0,
            downloads_visible_limit: DOWNLOADS_PAGE_CHUNK,
            last_download_ui_emit: Instant::now(),
            history_page_entries: Vec::new(),
            history_search: String::new(),
            history_filter: HistoryFilter::default(),
            history_query_seq: 0,
            history_visible_limit: HISTORY_PAGE_CHUNK,
            bookmarks_cache,
            bookmark_folders_cache,
            selected_bookmark_folder: String::from("__ALL__"),
            bookmarks_search: String::new(),
            bookmarks_visible_limit: BOOKMARKS_PAGE_CHUNK,
            top_sites_cache,
            palette_history: Vec::new(),
            palette_search_seq: 0,
            allowlisted_hosts_cache,
            active_url_bookmarked,
            memory: MemorySnapshot::default(),
            address_input: active_url,
            address_focused: false,
            newtab_query: String::new(),
            homepage_draft,
            palette: PaletteState::default(),
            anim,
            detected_profiles: Vec::new(),
            selected_profile_idx: 0,
            import_options: ImportOptions::default(),
            import_in_progress: false,
            last_import_report: None,
            import_status_banner: None,
            imported_emails_cache: Vec::new(),
            saved_accounts_cache: Vec::new(),
            accounts_search: String::new(),
            import_query_seq: 0,
            emails_visible_limit: EMAILS_PAGE_CHUNK,
            accounts_visible_limit: ACCOUNTS_PAGE_CHUNK,
            update_cache,
            update_checking: false,
            update_installing: false,
            update_download_percent: None,
            update_status_text: None,
        };

        let mut startup_tasks = vec![
            window::oldest()
                .and_then(window::raw_id::<Message>)
                .map(|raw_id| Message::WindowReady(Some(raw_id))),
            sample_memory_async(None),
        ];
        if should_auto_check {
            startup_tasks.push(check_updates_async(
                false,
                Duration::from_secs(UPDATE_STARTUP_DELAY_SECS),
                startup_etag,
            ));
        }

        (app, Task::batch(startup_tasks))
    }

    pub fn title(&self) -> String {
        let active = self.active_tab();
        if self.in_private {
            format!("{} — Gizli · Velo", active.title)
        } else {
            format!("{} - Velo", active.title)
        }
    }

    pub fn theme(&self) -> Theme {
        GeistPalette::iced_theme_for(self.config.theme, self.in_private)
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = Vec::with_capacity(7);

        subs.push(keyboard::listen().filter_map(|event| {
            match event {
                keyboard::Event::KeyPressed {
                    key,
                    modifiers,
                    text,
                    ..
                } => map_iced_key_event(&key, modifiers)
                    .or_else(|| page_key_event(&key, modifiers, text.as_deref())),
                _ => None,
            }
        }));

        // A focused text field keeps Escape for itself; the palette has to close anyway.
        subs.push(iced::event::listen_with(|event, status, _window| {
            let escape = matches!(
                event,
                iced::Event::Keyboard(keyboard::Event::KeyPressed {
                    key: Key::Named(Named::Escape),
                    ..
                })
            );
            (escape && status == iced::event::Status::Captured).then_some(Message::EscapePressed)
        }));

        subs.push(window::resize_events().map(|(_id, size)| Message::WindowResized(size.width)));
        subs.push(Subscription::run(engine_event_stream).map(Message::EngineEvent));
        subs.push(Subscription::run(single_instance_stream).map(Message::SingleInstance));
        subs.push(Subscription::run(edge_hover_stream).map(Message::CompactEdgeHovered));
        subs.push(Subscription::run(update_progress_stream).map(Message::UpdateDownloadProgress));
        subs.push(Subscription::run(page_query_stream).map(Message::PageQueryLoaded));

        if !self.in_private && self.config.auto_check_updates {
            subs.push(
                time::every(Duration::from_secs(
                    DEFAULT_UPDATE_CHECK_INTERVAL_SECS as u64,
                ))
                .map(|_| Message::PeriodicUpdateTick),
            );
        }

        // Strictly on-demand frame ticks ONLY while a micro-animation is running (0% idle CPU/GPU!).
        if self.anim.is_active() {
            subs.push(window::frames().map(|_| Message::AnimFrame));
        }

        if self.config.show_metrics_badge && !self.is_fullscreen {
            let interval = if self.eco_active() {
                TELEMETRY_SAMPLE_SECS_ECO
            } else {
                TELEMETRY_SAMPLE_SECS_STANDARD
            };
            subs.push(time::every(Duration::from_secs(interval)).map(|_| Message::TelemetryTick));
        }

        let needs_maintenance = self.pool.as_ref().is_some_and(|p| p.live_count() > 0);
        if needs_maintenance {
            subs.push(
                time::every(Duration::from_secs(MAINTENANCE_INTERVAL_SECS))
                    .map(|_| Message::MaintenanceTick),
            );
        }

        Subscription::batch(subs)
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::WindowReady(Some(raw_hwnd)) => {
                self.attach_native_window_and_pool(raw_hwnd);
                if self.active_tab().target == PageTarget::Internal(InternalPage::NewTab) {
                    return operation::focus(Id::new(NEWTAB_INPUT_ID));
                }
            }
            Message::WindowReady(None) => {
                error!("Main window raw HWND was unavailable during startup");
            }
            Message::WindowResized(width) => {
                self.window_width_logical = width.max(720.0);
                self.sync_titlebar_hit_test();
                // Restore NORMAL memory target on the active tab after un-minimizing and
                // keep WebView2 bounds synced with exact physical client rect.
                if let Some(engine) = self
                    .pool
                    .as_ref()
                    .and_then(|p| p.page(self.active_tab().id))
                {
                    engine.set_low_memory_mode(false);
                }
                self.sync_active_webview_bounds_only();
            }

            Message::AnimFrame => {
                let now = Instant::now();
                self.anim.tick(now);
                if self.config.show_metrics_badge && !self.is_fullscreen {
                    self.anim.fps.record_frame(now);
                }
            }
            Message::TelemetryTick => {
                if self.config.show_metrics_badge {
                    if let Some(hwnd) = self.hwnd
                        && (is_window_minimized(hwnd)
                            || (self.eco_active() && !is_window_focused(hwnd)))
                    {
                        return Task::none();
                    }
                    if let Some(dwm) = sample_dwm_timing() {
                        self.anim.fps.record_dwm_sample(
                            dwm.total_frames,
                            dwm.dropped_frames,
                            dwm.refresh_hz,
                            Instant::now(),
                        );
                    }
                    return sample_memory_async(self.webview_pid());
                }
            }
            Message::EngineEvent(tab_event) => return self.handle_engine_event(tab_event),
            Message::SingleInstance(cmd) => {
                if let Some(hwnd) = self.hwnd {
                    bring_window_to_foreground(hwnd);
                }
                if let SingleInstanceCommand::OpenUrl(raw_url) = cmd {
                    let target = resolve_cli_url(&raw_url, &self.search_engine());
                    return self.open_new_tab(target);
                }
            }
            Message::MaintenanceTick => return self.on_maintenance_tick(),
            Message::MemorySampled(snapshot) => {
                if self.memory.differs_meaningfully(snapshot)
                    || self.memory.browser_working_set_bytes == 0
                {
                    self.memory = snapshot;
                }
            }

            Message::Minimize => {
                self.anim.fps.reset();
                if let Some(pool) = &self.pool {
                    pool.set_all_low_memory(true);
                }
                let task = self.trim_memory_async();
                if let Some(hwnd) = self.hwnd {
                    minimize_window(hwnd);
                }
                return task;
            }
            Message::ToggleMaximize => {
                if self.is_fullscreen {
                    self.set_fullscreen(false);
                } else if let Some(hwnd) = self.hwnd {
                    toggle_maximize_window(hwnd);
                }
            }
            Message::ToggleFullscreen => {
                self.set_fullscreen(!self.is_fullscreen);
            }
            Message::Close => {
                if !self.in_private {
                    if !self.is_fullscreen
                        && let Some(hwnd) = self.hwnd
                        && let Some((x, y, width, height, maximized)) = get_window_bounds(hwnd)
                    {
                        self.config.window_bounds = Some(WindowBoundsConfig {
                            x,
                            y,
                            width,
                            height,
                            maximized,
                        });
                        self.persist_config();
                    }
                    self.persist_session();
                    self.persist_workspace_meta();
                    if let Some(writer) = &mut self.db_writer {
                        writer.flush_and_stop();
                    }
                }
                WebView2Engine::clear_download_handles();
                if let Some(pool) = &mut self.pool {
                    pool.close_all();
                }
                *self.active_surface.borrow_mut() = None;
                *self.secondary_surface.borrow_mut() = None;
                *self.glance_surface.borrow_mut() = None;
                *self.ext_popup_surface.borrow_mut() = None;
                if let Some(tmp) = self.private_temp_dir.take() {
                    let _ = std::fs::remove_dir_all(tmp);
                }
                if let Some(hwnd) = self.hwnd {
                    close_window(hwnd);
                }
            }
            Message::ToggleSidebar => {
                if self.config.layout == LayoutMode::ZenSidebar {
                    self.sidebar_collapsed = !self.sidebar_collapsed;
                    self.unfocus_address_bar();
                    self.sync_titlebar_hit_test();
                    self.sync_active_webview();
                } else {
                    self.set_layout_mode(LayoutMode::ZenSidebar);
                }
            }
            Message::SetLayoutMode(mode) => {
                self.set_layout_mode(mode);
            }
            Message::ToggleAppMenu => {
                self.menu_open = !self.menu_open;
                if self.menu_open {
                    self.palette.close();
                    self.downloads_open = false;
                    self.unfocus_address_bar();
                    self.anim.trigger_panel_open(Instant::now());
                }
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }

            Message::NewTab => {
                return self.open_new_tab(PageTarget::Internal(InternalPage::NewTab));
            }
            Message::SelectTab(tab_id) => {
                if let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id) {
                    self.activate_tab_index(idx);
                }
            }
            Message::CloseTab(tab_id) => return self.close_tab(tab_id),
            Message::CloseActiveTab => {
                let id = self.active_tab().id;
                return self.close_tab(id);
            }
            Message::ReopenClosedTab => return self.reopen_last_closed_tab(),
            Message::NextTab => {
                if self.tabs.len() > 1 {
                    let next = (self.active_index + 1) % self.tabs.len();
                    self.activate_tab_index(next);
                }
            }
            Message::PrevTab => {
                if self.tabs.len() > 1 {
                    let prev = if self.active_index == 0 {
                        self.tabs.len() - 1
                    } else {
                        self.active_index - 1
                    };
                    self.activate_tab_index(prev);
                }
            }
            Message::JumpToTab(idx) => {
                if idx < self.tabs.len() {
                    self.activate_tab_index(idx);
                }
            }
            Message::JumpToLastTab => {
                if !self.tabs.is_empty() {
                    let last = self.tabs.len() - 1;
                    self.activate_tab_index(last);
                }
            }
            Message::TabHovered(tab_id) => {
                self.hovered_tab_id = tab_id;
                self.anim.set_tab_hovered(tab_id, Instant::now());
            }

            Message::SuspendInactiveTabs => {
                self.menu_open = false;
                self.suspend_all_inactive_tabs();
                self.sync_active_webview();
                return self.trim_memory_async();
            }
            Message::DiscardInactiveTabs => {
                self.menu_open = false;
                self.discard_all_inactive_tabs();
                self.sync_active_webview();
                return self.trim_memory_async();
            }
            Message::TrimMemoryNow => {
                self.menu_open = false;
                self.sync_active_webview();
                return self.trim_memory_async();
            }
            Message::ToggleRamBadge => {
                self.config.show_metrics_badge = !self.config.show_metrics_badge;
                if !self.config.show_metrics_badge {
                    self.anim.fps.reset();
                }
                self.persist_config();
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
                if self.config.show_metrics_badge {
                    return sample_memory_async(self.webview_pid());
                }
            }
            Message::SetSoftSuspendMins(mins) => {
                let secs = mins * 60;
                self.config.suspension.soft_suspend_after_secs = secs;
                if self.config.suspension.discard_after_secs < secs {
                    self.config.suspension.discard_after_secs = secs;
                }
                self.persist_config();
            }
            Message::SetDiscardMins(mins) => {
                let secs = mins * 60;
                self.config.suspension.discard_after_secs = secs;
                if self.config.suspension.soft_suspend_after_secs > secs {
                    self.config.suspension.soft_suspend_after_secs = secs;
                }
                self.persist_config();
            }
            Message::SetRendererProcessLimit(limit) => {
                self.config.renderer_process_limit = limit.clamp(1, 8);
                self.persist_config();
            }

            Message::ToggleAdblockGlobal => {
                self.config.adblock_enabled = !self.config.adblock_enabled;
                self.adblock.set_enabled(self.config.adblock_enabled);
                self.persist_config();
            }
            Message::ToggleAdblockForCurrentSite => {
                let active_url = self.active_tab().display_url().to_owned();
                if self.active_tab().target.is_web() {
                    if self.adblock.toggle_site_allowlist(&active_url).is_some() {
                        self.sync_adblock_allowlist_persistence();
                        self.reload_active_web_tab();
                    }
                } else {
                    self.config.adblock_enabled = !self.config.adblock_enabled;
                    self.adblock.set_enabled(self.config.adblock_enabled);
                    self.persist_config();
                }
            }
            Message::ToggleAdblockForHost(host) => {
                if self.adblock.toggle_site_allowlist(&host).is_some() {
                    self.sync_adblock_allowlist_persistence();
                }
            }
            Message::ToggleBookmarkActive => self.toggle_bookmark_active(),
            Message::ClearHistory => {
                if let Some(db) = &self.db
                    && let Err(err) = db.clear_history()
                {
                    warn!(?err, "Failed to clear browsing history");
                }
                self.top_sites_cache.clear();
                self.palette_history.clear();
                self.history_page_entries.clear();
            }

            Message::ToggleDownloadsPopover => {
                self.downloads_open = !self.downloads_open;
                if self.downloads_open {
                    self.palette.close();
                    self.menu_open = false;
                    self.unfocus_address_bar();
                    self.anim.trigger_panel_open(Instant::now());
                }
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::OpenDownloadsPage => {
                return self.open_or_focus_internal_page(InternalPage::Downloads);
            }
            Message::DownloadsSearchChanged(query) => {
                self.downloads_search = query;
                self.downloads_visible_limit = DOWNLOADS_PAGE_CHUNK;
                self.refresh_downloads_history_cache_debounced(PAGE_SEARCH_DEBOUNCE_MS);
            }
            Message::OpenDownloadsFolder => {
                if let Err(err) = open_downloads_folder() {
                    warn!(?err, "Failed to open Windows Downloads folder");
                }
            }
            Message::OpenDownloadedFile(path) => {
                if let Err(err) = open_path_default(&path) {
                    warn!(?err, ?path, "Failed to open downloaded file");
                }
            }
            Message::DeleteDownloadRecord(id) => {
                if let Some(db) = &self.db {
                    let _ = db.delete_download_record(id);
                }
                self.refresh_downloads_history_cache();
            }
            Message::ClearDownloadsHistory => {
                if let Some(db) = &self.db {
                    let _ = db.clear_downloads();
                }
                self.downloads
                    .retain(|d| d.status == DownloadStatus::InProgress);
                self.downloads_history_cache.clear();
            }
            Message::CancelDownload(download_id) => {
                let _ = WebView2Engine::cancel_download(download_id);
                let mut cancelled_snapshot = None;
                if let Some(item) = self.downloads.iter_mut().find(|d| d.id == download_id) {
                    item.status = DownloadStatus::Interrupted;
                    cancelled_snapshot = Some(item.clone());
                }
                if let (Some(db), Some(snap)) = (&self.db, cancelled_snapshot) {
                    let bytes = snap.total_bytes.unwrap_or(snap.received_bytes);
                    let _ = db.upsert_download_record(
                        &snap.url,
                        &snap.filename,
                        &snap.file_path,
                        bytes,
                        "interrupted",
                    );
                }
                self.refresh_downloads_history_cache();
            }
            Message::RevealDownloadInFolder(path) => {
                if let Err(err) = reveal_in_explorer(&path) {
                    warn!(?err, ?path, "Failed to reveal download in Explorer");
                }
            }
            Message::HistorySearchChanged(query) => {
                self.history_search = query;
                self.history_visible_limit = HISTORY_PAGE_CHUNK;
                self.refresh_history_page_cache_debounced(PAGE_SEARCH_DEBOUNCE_MS);
            }
            Message::SelectHistoryFilter(filter) => {
                self.history_filter = filter;
                self.history_visible_limit = HISTORY_PAGE_CHUNK;
                self.refresh_history_page_cache();
            }
            Message::DeleteHistoryEntry(id) => {
                if let Some(db) = &self.db {
                    let _ = db.delete_history_entry(id);
                }
                self.refresh_history_page_cache();
                self.refresh_newtab_caches();
            }
            Message::LoadMoreHistory => {
                self.history_visible_limit = self
                    .history_visible_limit
                    .saturating_add(HISTORY_PAGE_CHUNK);
            }
            Message::LoadMoreDownloads => {
                self.downloads_visible_limit = self
                    .downloads_visible_limit
                    .saturating_add(DOWNLOADS_PAGE_CHUNK);
            }
            Message::LoadMoreBookmarks => {
                self.bookmarks_visible_limit = self
                    .bookmarks_visible_limit
                    .saturating_add(BOOKMARKS_PAGE_CHUNK);
            }
            Message::LoadMoreEmails => {
                self.emails_visible_limit =
                    self.emails_visible_limit.saturating_add(EMAILS_PAGE_CHUNK);
            }
            Message::LoadMoreAccounts => {
                self.accounts_visible_limit = self
                    .accounts_visible_limit
                    .saturating_add(ACCOUNTS_PAGE_CHUNK);
            }
            Message::PageQueryLoaded(result) => match result {
                PageQueryResult::History { seq, entries } => {
                    if seq == self.history_query_seq
                        && self.active_tab().target == PageTarget::Internal(InternalPage::History)
                    {
                        self.history_page_entries = entries;
                    }
                }
                PageQueryResult::Downloads { seq, records } => {
                    if seq == self.downloads_query_seq
                        && self.active_tab().target == PageTarget::Internal(InternalPage::Downloads)
                    {
                        self.downloads_history_cache = records;
                    }
                }
                PageQueryResult::ImportProfiles { profiles, announce } => {
                    self.detected_profiles = profiles;
                    if self.selected_profile_idx >= self.detected_profiles.len() {
                        self.selected_profile_idx = 0;
                    }
                    if announce {
                        self.import_status_banner = Some(format!(
                            "Detected {} local browser profile(s).",
                            self.detected_profiles.len()
                        ));
                    }
                }
                PageQueryResult::ImportCaches {
                    seq,
                    emails,
                    accounts,
                } => {
                    if seq == self.import_query_seq
                        && self.active_tab().target == PageTarget::Internal(InternalPage::Settings)
                    {
                        self.imported_emails_cache = emails;
                        self.saved_accounts_cache = accounts;
                    }
                }
            },

            Message::GoBack => {
                let id = self.active_tab().id;
                if let Some(engine) = self.pool.as_ref().and_then(|p| p.page(id))
                    && let Err(err) = engine.go_back()
                {
                    warn!(?err, "go_back failed");
                }
            }
            Message::GoForward => {
                let id = self.active_tab().id;
                if let Some(engine) = self.pool.as_ref().and_then(|p| p.page(id))
                    && let Err(err) = engine.go_forward()
                {
                    warn!(?err, "go_forward failed");
                }
            }
            Message::GoHome => {
                let home = self.config.homepage.clone();
                let target = resolve_input(&home, &self.search_engine());
                return self.navigate_active_tab(target);
            }
            Message::Reload => self.reload_active_web_tab(),
            Message::RetryLoad(tab_id) => self.retry_failed_load(tab_id),
            Message::PageKey(key) => self.send_page_key(key),
            Message::PageText(input) => {
                if let Some(page) = self.focused_page() {
                    page.insert_text(input);
                }
            }
            Message::ReadClipboardForPage => {
                if self.focused_page().is_some() {
                    return clipboard::read()
                        .map(|input| Message::PageText(input.unwrap_or_default()));
                }
            }
            Message::HardReload => {
                let id = self.active_tab().id;
                if self.load_errors.contains_key(&id) {
                    self.retry_failed_load(id);
                } else if let Some(engine) = self.pool.as_ref().and_then(|p| p.page(id)) {
                    self.anim.loading.start(Instant::now());
                    if let Err(err) = engine.hard_reload() {
                        warn!(?err, "hard_reload failed");
                    }
                }
            }
            Message::ZoomIn => {
                self.adjust_active_zoom(Some(0.1));
            }
            Message::ZoomOut => {
                self.adjust_active_zoom(Some(-0.1));
            }
            Message::ZoomReset => {
                self.adjust_active_zoom(None);
            }
            Message::OpenDevTools => {
                self.menu_open = false;
                self.downloads_open = false;
                self.context_menu_tab = None;
                self.palette.close();
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
                let id = self
                    .split_view
                    .map_or_else(|| self.active_tab().id, |s| s.active_tab_id());
                return self.inspect_page(id);
            }
            Message::ViewPageSource => {
                self.menu_open = false;
                self.downloads_open = false;
                self.context_menu_tab = None;
                self.palette.close();
                let id = self
                    .split_view
                    .map_or_else(|| self.active_tab().id, |s| s.active_tab_id());
                if let Some(url) = self.tabs.iter().find(|t| t.id == id).and_then(|t| {
                    let u = t.display_url();
                    if u.starts_with("http://") || u.starts_with("https://") {
                        Some(format!("view-source:{u}"))
                    } else {
                        None
                    }
                }) {
                    return self.open_new_tab(PageTarget::Web(url));
                }
            }
            Message::InspectTab(tab_id) => {
                self.context_menu_tab = None;
                if let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id) {
                    self.activate_tab_index(idx);
                }
                return self.inspect_page(tab_id);
            }
            Message::ViewTabSource(tab_id) => {
                self.context_menu_tab = None;
                if let Some(url) = self.tabs.iter().find(|t| t.id == tab_id).and_then(|t| {
                    let u = t.display_url();
                    if u.starts_with("http://") || u.starts_with("https://") {
                        Some(format!("view-source:{u}"))
                    } else {
                        None
                    }
                }) {
                    return self.open_new_tab(PageTarget::Web(url));
                }
            }
            Message::OpenHistory => {
                return self.open_or_focus_internal_page(InternalPage::History);
            }

            Message::AddressChanged(value) => {
                self.address_input = value;
            }
            Message::AddressSubmitted => {
                self.unfocus_address_bar();
                let raw = self.address_input.clone();
                let target = resolve_input(&raw, &self.search_engine());
                return self.navigate_active_tab(target);
            }
            Message::NavigateCurrent(raw) => {
                self.menu_open = false;
                self.unfocus_address_bar();
                let target = resolve_input(&raw, &self.search_engine());
                return self.navigate_active_tab(target);
            }

            Message::NewTabQueryChanged(value) => {
                self.newtab_query = value;
            }
            Message::NewTabQuerySubmitted => {
                let raw = std::mem::take(&mut self.newtab_query);
                let target = resolve_input(&raw, &self.search_engine());
                return self.navigate_active_tab(target);
            }

            Message::TogglePalette => return self.toggle_palette(),
            Message::PaletteQueryChanged(query) => {
                self.palette.set_query(query);
                return self.schedule_async_palette_history_search();
            }
            Message::PaletteMoveUp => {
                if self.palette.is_open {
                    let count = self.current_palette_items().len();
                    self.palette.move_up(count);
                } else {
                    self.send_page_key("ArrowUp");
                }
            }
            Message::PaletteMoveDown => {
                if self.palette.is_open {
                    let count = self.current_palette_items().len();
                    self.palette.move_down(count);
                } else {
                    self.send_page_key("ArrowDown");
                }
            }
            Message::PaletteSubmit => {
                let idx = self.palette.selected_index;
                return self.execute_palette_index(idx);
            }
            Message::PaletteExecuteIndex(idx) => {
                return self.execute_palette_index(idx);
            }

            Message::SelectSettingsSection(section) => {
                if self.settings_section != section {
                    self.settings_section = section;
                    self.anim.trigger_settings_section(Instant::now());
                }
                if section == SettingsSection::Import {
                    self.emails_visible_limit = EMAILS_PAGE_CHUNK;
                    self.accounts_visible_limit = ACCOUNTS_PAGE_CHUNK;
                    if self.detected_profiles.is_empty() {
                        self.refresh_browser_profiles_async(false);
                    }
                    self.refresh_import_caches();
                }
            }
            Message::SelectEngine(engine) => {
                self.engine_choice = engine;
                if let Some(opts) = LAUNCH_OPTIONS.get() {
                    web::save_engine(opts, engine);
                }
            }
            Message::SettingsSearchChanged(query) => {
                self.settings_search = query;
            }
            Message::SetPerformanceProfile(profile) => {
                self.config.performance_profile = profile;
                let eco = self.eco_active();
                self.anim.set_reduced_motion(eco);
                if let Some(hwnd) = self.hwnd {
                    let _ = set_dwm_theme(hwnd, self.config.theme == ThemeMode::Dark, eco);
                }
                self.persist_config();
            }
            Message::SetStartupBehavior(behavior) => {
                self.config.startup_behavior = behavior;
                self.persist_config();
            }
            Message::SetTheme(mode) => {
                self.apply_theme(mode);
                self.persist_config();
            }
            Message::SetWebThemePreference(pref) => {
                self.config.web_theme = pref;
                if let Some(pool) = &self.pool {
                    pool.set_color_scheme_all(self.config.effective_web_color_scheme());
                }
                self.persist_config();
            }
            Message::SetSearchEngine(engine) => {
                self.config.search_engine = engine;
                self.persist_config();
            }
            Message::HomepageDraftChanged(value) => {
                self.homepage_draft = value;
            }
            Message::ApplyHomepage => {
                let trimmed = self.homepage_draft.trim();
                if !trimmed.is_empty() {
                    self.config.homepage = trimmed.to_owned();
                    self.persist_config();
                }
            }
            Message::ClearBrowsingData => {
                if let Some(writer) = &mut self.db_writer {
                    writer.flush_and_stop();
                }
                if let Some(db) = &mut self.db
                    && let Err(err) = db.clear_browsing_data()
                {
                    warn!(?err, "Failed to clear browsing data in SQLite");
                }
                if let Some(paths) = &self.storage {
                    self.db_writer = Some(AsyncDbWriter::spawn(paths.database_file.clone()));
                }
                if let Some(pool) = &self.pool {
                    pool.clear_browsing_data();
                }
                self.top_sites_cache.clear();
                self.palette_history.clear();
                self.history_page_entries.clear();
                self.downloads_history_cache.clear();
                self.downloads
                    .retain(|d| d.status == DownloadStatus::InProgress);
                self.closed_stack.clear();
            }
            Message::ResetBrowser => {
                if let Some(writer) = &mut self.db_writer {
                    writer.flush_and_stop();
                }
                WebView2Engine::clear_download_handles();
                if let Some(mut pool) = self.pool.take() {
                    pool.close_all();
                    pool.clear_browsing_data();
                }
                self.load_errors.clear();
                *self.active_surface.borrow_mut() = None;
                *self.secondary_surface.borrow_mut() = None;
                *self.glance_surface.borrow_mut() = None;
                *self.ext_popup_surface.borrow_mut() = None;
                *self.split_layout_shared.borrow_mut() = None;

                if let Some(db) = &mut self.db {
                    let _ = db.reset_all_tables();
                }
                self.db = None;
                if let Some(paths) = &self.storage {
                    paths.reset_profile_on_disk();
                    self.db = VeloDatabase::open(&paths.database_file).ok();
                    self.db_writer = Some(AsyncDbWriter::spawn(paths.database_file.clone()));
                }

                self.config = AppConfig::default();
                self.engine_choice = EngineBackendKind::VeloNative;
                let eco = self.eco_active();
                self.anim.set_reduced_motion(eco);
                self.homepage_draft = self.config.homepage.clone();
                self.adblock.set_enabled(self.config.adblock_enabled);
                self.allowlisted_hosts_cache.clear();
                self.bookmarks_cache.clear();
                self.bookmark_folders_cache.clear();
                self.top_sites_cache.clear();
                self.history_page_entries.clear();
                self.downloads.clear();
                self.downloads_history_cache.clear();
                self.imported_emails_cache.clear();
                self.saved_accounts_cache.clear();
                self.closed_stack.clear();
                self.workspaces = vec![Workspace::default_personal()];
                self.active_workspace = WorkspaceId::DEFAULT;
                self.next_workspace_id = 2;
                self.groups.clear();
                self.next_group_id = 1;
                self.split_view = None;
                self.glance.close_and_release();
                self.find_open = false;
                self.site_info_open = false;
                self.context_menu_tab = None;
                self.palette.close();
                self.menu_open = false;
                self.downloads_open = false;
                self.update_cache = UpdateCache::default();

                self.tabs = vec![TabMeta::new_tab()];
                self.active_index = 0;
                self.address_input = self.active_tab().display_url().to_owned();
                self.active_url_bookmarked = false;

                if let Some(hwnd) = self.hwnd {
                    let _ = set_dwm_theme(hwnd, self.config.theme == ThemeMode::Dark, eco);
                    self.pool = Some(self.create_web_host(hwnd));
                    focus_window(hwnd);
                }
                self.sync_titlebar_hit_test();
                return operation::focus(Id::new(NEWTAB_INPUT_ID));
            }
            Message::ReloadCrashedTab => {
                let tab_id = self.active_tab().id;
                if let PageTarget::Web(url) = self.active_tab().target.clone() {
                    self.active_tab_mut().crashed = false;
                    if let Some(pool) = &mut self.pool {
                        pool.discard(tab_id);
                    }
                    if let Some(bounds) = self.current_viewport_bounds() {
                        self.anim.loading.start(Instant::now());
                        self.load_page(tab_id, &url, bounds, false);
                    }
                    self.sync_active_webview();
                }
            }

            Message::OpenImportSettings => {
                self.menu_open = false;
                self.downloads_open = false;
                self.settings_section = SettingsSection::Import;
                self.emails_visible_limit = EMAILS_PAGE_CHUNK;
                self.accounts_visible_limit = ACCOUNTS_PAGE_CHUNK;
                self.refresh_browser_profiles_async(false);
                self.refresh_import_caches();
                return self.navigate_active_tab(PageTarget::Internal(InternalPage::Settings));
            }
            Message::RescanBrowserProfiles => {
                self.import_status_banner =
                    Some(String::from("Scanning local browser profiles..."));
                self.refresh_browser_profiles_async(true);
            }
            Message::SelectBrowserProfile(idx) => {
                if idx < self.detected_profiles.len() {
                    self.selected_profile_idx = idx;
                }
            }
            Message::ToggleImportHistory => {
                self.import_options.history = !self.import_options.history;
            }
            Message::ToggleImportBookmarks => {
                self.import_options.bookmarks = !self.import_options.bookmarks;
            }
            Message::ToggleImportEmailsAccounts => {
                self.import_options.emails_and_accounts = !self.import_options.emails_and_accounts;
            }
            Message::RunChromeProfileImport => {
                if self.import_in_progress {
                    return Task::none();
                }
                let Some(profile) = self
                    .detected_profiles
                    .get(self.selected_profile_idx)
                    .cloned()
                else {
                    self.import_status_banner =
                        Some(String::from("No Chrome profile selected to import."));
                    return Task::none();
                };
                let Some(db_path) = self.storage.as_ref().map(|s| s.database_file.clone()) else {
                    self.import_status_banner =
                        Some(String::from("Local SQLite database path is unavailable."));
                    return Task::none();
                };
                let options = self.import_options;
                self.import_in_progress = true;
                self.import_status_banner = None;
                return run_chrome_profile_import_async(db_path, profile, options);
            }
            Message::RunChromeImportAllProfiles => {
                if self.import_in_progress || self.detected_profiles.is_empty() {
                    return Task::none();
                }
                let Some(db_path) = self.storage.as_ref().map(|s| s.database_file.clone()) else {
                    self.import_status_banner =
                        Some(String::from("Local SQLite database path is unavailable."));
                    return Task::none();
                };
                let profiles = self.detected_profiles.clone();
                let options = self.import_options;
                self.import_in_progress = true;
                self.import_status_banner = None;
                return run_chrome_all_profiles_import_async(db_path, profiles, options);
            }
            Message::StartChromeCsvImport => {
                if self.import_in_progress {
                    return Task::none();
                }
                let Some(csv_path) = pick_csv_file(self.hwnd) else {
                    return Task::none();
                };
                let Some(db_path) = self.storage.as_ref().map(|s| s.database_file.clone()) else {
                    self.import_status_banner =
                        Some(String::from("Local SQLite database path is unavailable."));
                    return Task::none();
                };
                self.import_in_progress = true;
                self.import_status_banner = None;
                return run_chrome_csv_import_async(db_path, csv_path);
            }
            Message::ChromeImportCompleted(result) => {
                self.import_in_progress = false;
                match result {
                    Ok(report) => {
                        let summary = format!(
                            "{} bookmarks, {} history entries, {} emails, and {} accounts imported from {}.",
                            report.bookmarks_imported,
                            report.history_imported,
                            report.emails_imported,
                            report.accounts_imported,
                            report.source_label
                        );
                        self.last_import_report = Some(report);
                        self.import_status_banner = Some(summary);
                        self.refresh_newtab_caches();
                        self.refresh_import_caches();
                        self.refresh_history_page_cache();
                        self.refresh_active_bookmark_flag();
                    }
                    Err(err) => {
                        self.import_status_banner = Some(format!("Import failed: {err}"));
                    }
                }
            }
            Message::AccountsSearchChanged(query) => {
                self.accounts_search = query;
                self.accounts_visible_limit = ACCOUNTS_PAGE_CHUNK;
                self.refresh_import_caches_debounced(PAGE_SEARCH_DEBOUNCE_MS);
            }
            Message::CopyToClipboard { label, text } => {
                self.import_status_banner = Some(format!("Copied {label} to clipboard."));
                return clipboard::write(text);
            }
            Message::CopyAccountPassword(account_id) => {
                let blob = self
                    .db
                    .as_ref()
                    .and_then(|d| d.get_saved_account_password(account_id).ok())
                    .flatten();
                match blob {
                    Some(cipher) => match unprotect_secret(&cipher) {
                        Ok(plain_bytes) => match String::from_utf8(plain_bytes) {
                            Ok(secret) => {
                                self.import_status_banner =
                                    Some(String::from("Decrypted & copied password to clipboard."));
                                return clipboard::write(secret);
                            }
                            Err(_) => {
                                self.import_status_banner =
                                    Some(String::from("Stored password is not valid UTF-8."));
                            }
                        },
                        Err(err) => {
                            self.import_status_banner =
                                Some(format!("Windows DPAPI decrypt failed: {err}"));
                        }
                    },
                    None => {
                        self.import_status_banner = Some(String::from(
                            "No password stored for this account (import Chrome CSV to add passwords).",
                        ));
                    }
                }
            }
            Message::OpenUrlInNewTab(raw) => {
                let target = resolve_input(&raw, &self.search_engine());
                return self.open_new_tab(target);
            }
            Message::DeleteImportedEmail(id) => {
                if let Some(db) = &self.db {
                    let _ = db.delete_imported_email(id);
                }
                self.refresh_import_caches();
            }
            Message::DeleteSavedAccount(id) => {
                if let Some(db) = &self.db {
                    let _ = db.delete_saved_account(id);
                }
                self.refresh_import_caches();
            }
            Message::ClearImportedAccounts => {
                if let Some(db) = &self.db {
                    let _ = db.clear_imported_accounts();
                }
                self.imported_emails_cache.clear();
                self.saved_accounts_cache.clear();
                self.import_status_banner =
                    Some(String::from("Cleared imported emails and saved accounts."));
            }

            Message::FocusAddressBar => {
                self.downloads_open = false;
                self.menu_open = false;
                if self.is_fullscreen {
                    self.set_fullscreen(false);
                }
                if self.config.layout == LayoutMode::ZenSidebar && self.sidebar_collapsed {
                    self.sidebar_collapsed = false;
                    self.sync_titlebar_hit_test();
                    self.sync_active_webview();
                }
                if self.palette.is_open {
                    self.palette.close();
                    self.sync_active_webview();
                }
                self.address_focused = true;
                self.address_input = self.active_tab().display_url().to_owned();
                self.anim.set_address_focused(true, Instant::now());
                if let Some(hwnd) = self.hwnd {
                    focus_window(hwnd);
                }
                return Task::batch([
                    operation::focus(Id::new(ADDRESS_BAR_ID)),
                    operation::select_all(Id::new(ADDRESS_BAR_ID)),
                ]);
            }
            Message::EscapePressed => {
                if self.active_ext_popup.is_some() {
                    self.close_extension_popup();
                } else if self.glance.is_open() {
                    self.close_glance_and_release();
                } else if self.palette.is_open {
                    self.palette.close();
                    self.anim.close_palette(Instant::now());
                    self.sync_titlebar_hit_test();
                    self.sync_active_webview();
                } else if self.find_open {
                    self.close_find_bar();
                } else if self.context_menu_tab.is_some() {
                    self.context_menu_tab = None;
                    self.sync_titlebar_hit_test();
                    self.sync_active_webview();
                } else if self.site_info_open
                    || self.incognito_popover_open
                    || self.extensions_popover_open
                {
                    self.site_info_open = false;
                    self.incognito_popover_open = false;
                    self.extensions_popover_open = false;
                    self.sync_titlebar_hit_test();
                    self.sync_active_webview();
                } else if self.menu_open {
                    self.menu_open = false;
                    self.sync_titlebar_hit_test();
                    self.sync_active_webview();
                } else if self.downloads_open {
                    self.downloads_open = false;
                    self.sync_titlebar_hit_test();
                    self.sync_active_webview();
                } else if self.address_focused {
                    self.unfocus_address_bar();
                    self.address_input = self.active_tab().display_url().to_owned();
                    return operation::focus(Id::new(BLUR_TARGET_ID));
                } else if self.is_fullscreen {
                    self.set_fullscreen(false);
                } else {
                    self.send_page_key("Escape");
                }
            }
            Message::ToggleAutoCheckUpdates => {
                self.config.auto_check_updates = !self.config.auto_check_updates;
                self.persist_config();
            }
            Message::CheckForUpdatesManual => {
                if !self.update_checking {
                    self.update_checking = true;
                    self.update_status_text = Some(String::from("Checking GitHub Releases..."));
                    // Manual check sends `None` ETag so the user always sees fresh release details.
                    return check_updates_async(true, Duration::ZERO, None);
                }
            }
            Message::PeriodicUpdateTick => {
                if !self.in_private && self.config.auto_check_updates && !self.update_checking {
                    self.update_checking = true;
                    return check_updates_async(
                        false,
                        Duration::ZERO,
                        self.update_cache.etag.clone(),
                    );
                }
            }
            Message::UpdateDownloadProgress(pct) => {
                self.update_download_percent = Some(pct);
                if self.update_installing {
                    self.update_status_text = Some(if pct < 100 {
                        format!("Downloading update... {pct}%")
                    } else {
                        String::from("Verifying SHA-256 checksum...")
                    });
                }
            }
            Message::UpdateCheckCompleted {
                manual,
                outcome,
                etag,
            } => {
                self.update_checking = false;
                let now = unix_now();
                if let Some(tag) = etag {
                    self.update_cache.etag = Some(tag);
                }
                match outcome {
                    UpdateCheckOutcome::UpdateAvailable(info) => {
                        info!(version = %info.version, "New Velo release detected");
                        self.update_status_text =
                            Some(format!("Update available: v{}", info.version));
                        self.update_cache.last_checked_unix = now;
                        self.update_cache.latest_release = Some(info);
                        if manual {
                            self.update_cache.dismissed_version = None;
                        }
                        self.persist_update_cache();
                        self.sync_titlebar_hit_test();
                        self.sync_active_webview();
                    }
                    UpdateCheckOutcome::NotModified => {
                        debug!("GitHub Releases ETag matched (304 Not Modified; 0 quota used)");
                        self.update_cache.last_checked_unix = now;
                        self.persist_update_cache();
                        if manual {
                            self.update_status_text = Some(format!(
                                "You are up to date (v{})",
                                env!("CARGO_PKG_VERSION")
                            ));
                        }
                    }
                    UpdateCheckOutcome::UpToDate => {
                        self.update_cache.last_checked_unix = now;
                        self.update_cache.latest_release = None;
                        self.persist_update_cache();
                        if manual {
                            self.update_status_text = Some(format!(
                                "You are up to date (v{})",
                                env!("CARGO_PKG_VERSION")
                            ));
                        }
                    }
                    UpdateCheckOutcome::NoReleases => {
                        debug!("GitHub repository has no published releases yet (404)");
                        self.update_cache.last_checked_unix = now;
                        self.persist_update_cache();
                        if manual {
                            self.update_status_text =
                                Some(String::from("No published GitHub releases yet"));
                        }
                    }
                    UpdateCheckOutcome::RateLimited => {
                        debug!("GitHub API rate limit hit; deferring update check silently");
                        self.update_cache.last_checked_unix = now;
                        self.persist_update_cache();
                        if manual {
                            self.update_status_text =
                                Some(String::from("GitHub API rate limit reached; try later"));
                        }
                    }
                    UpdateCheckOutcome::Failed(reason) => {
                        debug!(%reason, "Background update check skipped cleanly");
                        if manual {
                            self.update_status_text =
                                Some(String::from("Could not reach GitHub (offline or timeout)"));
                        }
                    }
                }
            }
            Message::OpenUpdateDownload => {
                if let Some(rel) = self.active_update_release().cloned() {
                    let url = rel.release_page_url;
                    return self.open_new_tab(PageTarget::Web(url));
                }
            }
            Message::InstallVerifiedUpdate => {
                if self.update_installing {
                    return Task::none();
                }
                let Some(rel) = self.active_update_release().cloned() else {
                    return Task::none();
                };
                let is_portable = self.storage.as_ref().is_some_and(|s| s.is_portable);
                if is_portable
                    || !rel.is_installer
                    || rel.sha256sums_url.is_none()
                    || rel.asset_name.is_none()
                {
                    let url = rel.release_page_url;
                    return self.open_new_tab(PageTarget::Web(url));
                }
                self.update_installing = true;
                self.update_download_percent = Some(0);
                self.update_status_text =
                    Some(format!("Downloading v{} installer (0%)...", rel.version));
                return download_and_verify_update_async(rel, self.update_progress_tx.clone());
            }
            Message::UpdateInstallCompleted(result) => {
                self.update_installing = false;
                self.update_download_percent = None;
                match result {
                    Ok(installer_path) => {
                        info!(path = %installer_path.display(), "SHA-256 verified; launching silent installer");
                        match std::process::Command::new(&installer_path)
                            .args(["/SILENT", "/CLOSEAPPLICATIONS", "/RESTARTAPPLICATIONS"])
                            .spawn()
                        {
                            Ok(_) => return self.update(Message::Close),
                            Err(err) => {
                                self.update_status_text =
                                    Some(format!("Could not start installer: {err}"));
                            }
                        }
                    }
                    Err(reason) => {
                        warn!(%reason, "Verified update aborted safely");
                        self.update_status_text =
                            Some(format!("Update aborted (verification): {reason}"));
                    }
                }
            }
            Message::DismissUpdateNotification => {
                if let Some(rel) = self.active_update_release().cloned() {
                    self.update_cache.dismissed_version = Some(rel.version);
                    self.persist_update_cache();
                    self.sync_titlebar_hit_test();
                    self.sync_active_webview();
                }
            }

            // -----------------------------------------------------------------
            // v1.1.0 Zen + Chrome Features
            // -----------------------------------------------------------------
            Message::CompactEdgeHovered(revealed) => {
                if self.config.compact_mode && self.compact_revealed != revealed {
                    self.compact_revealed = revealed;
                    self.sync_titlebar_hit_test();
                    self.sync_active_webview();
                }
            }
            Message::ToggleCompactMode => {
                self.config.compact_mode = !self.config.compact_mode;
                self.compact_revealed = false;
                self.menu_open = false;
                self.persist_config();
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::AdjustSidebarWidth(delta) => {
                let next = (i32::from(self.config.sidebar_width) + i32::from(delta)).clamp(180, 360)
                    as u16;
                if self.config.sidebar_width != next {
                    self.config.sidebar_width = next;
                    self.persist_config();
                    self.sync_titlebar_hit_test();
                    self.sync_active_webview();
                }
            }
            Message::ToggleBookmarksBar => {
                self.config.show_bookmarks_bar = !self.config.show_bookmarks_bar;
                self.menu_open = false;
                self.persist_config();
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::OpenBookmarksPage => {
                return self.open_or_focus_internal_page(InternalPage::Bookmarks);
            }
            Message::SelectBookmarkFolder(folder) => {
                self.selected_bookmark_folder = folder;
                self.bookmarks_visible_limit = BOOKMARKS_PAGE_CHUNK;
            }
            Message::BookmarksSearchChanged(query) => {
                self.bookmarks_search = query;
                self.bookmarks_visible_limit = BOOKMARKS_PAGE_CHUNK;
            }
            Message::RemoveBookmarkUrl(url) => {
                if let Some(db) = &self.db {
                    let _ = db.remove_bookmark(&url);
                }
                self.refresh_newtab_caches();
                self.refresh_active_bookmark_flag();
            }
            Message::CopyCurrentUrl => {
                let url = self.active_tab().display_url().to_owned();
                return clipboard::write(url);
            }
            Message::NewPrivateWindow => {
                self.menu_open = false;
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
                // Synchronously persist latest config so the spawned InPrivate window inherits
                // the exact active LayoutMode (`ClassicTop` vs `ZenSidebar`) and Theme!
                if let Some(db) = &self.db {
                    let _ = db.save_config(&self.config);
                }
                if let Ok(exe) = std::env::current_exe() {
                    let mut cmd = std::process::Command::new(exe);
                    cmd.arg("--private");
                    cmd.arg("--layout").arg(match self.config.layout {
                        LayoutMode::ClassicTop => "classic",
                        LayoutMode::ZenSidebar => "zen",
                    });
                    if self.storage.as_ref().is_some_and(|s| s.is_portable) {
                        cmd.arg("--portable");
                    }
                    let _ = cmd.spawn();
                }
            }

            // Workspaces (`Alt+1..8`)
            Message::SwitchWorkspaceIndex(idx) => {
                if let Some(ws) = self.workspaces.get(idx) {
                    let ws_id = ws.id;
                    self.switch_to_workspace(ws_id);
                }
            }
            Message::CreateWorkspace => {
                if self.workspaces.len() < 8 {
                    let id = self.next_workspace_id;
                    self.next_workspace_id += 1;
                    let name = format!("Space {id}");
                    let ws = Workspace::new(id, name);
                    let ws_id = ws.id;
                    self.workspaces.push(ws);
                    self.persist_workspace_meta();
                    self.switch_to_workspace(ws_id);
                }
            }
            Message::MoveTabToWorkspace(tab_id, ws_id) => {
                self.context_menu_tab = None;
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.workspace_id = ws_id;
                    tab.essential = false;
                    tab.group_id = None;
                }
                if ws_id != self.active_workspace {
                    if let Some(pool) = &self.pool {
                        pool.demote_workspace_tabs(&[tab_id]);
                    }
                    if self.active_tab().id == tab_id {
                        self.switch_to_workspace(self.active_workspace);
                    }
                }
                self.persist_session();
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }

            // Tab Context Menu & Tab Actions
            Message::OpenTabContextMenu(tab_id) => {
                self.menu_open = false;
                self.downloads_open = false;
                self.site_info_open = false;
                self.palette.close();
                self.context_menu_tab = Some(tab_id);
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::CloseTabContextMenu => {
                self.context_menu_tab = None;
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::ReloadTab(tab_id) => {
                self.context_menu_tab = None;
                if self.load_errors.contains_key(&tab_id) {
                    self.retry_failed_load(tab_id);
                } else if let Some(engine) = self.pool.as_ref().and_then(|p| p.page(tab_id)) {
                    let _ = engine.reload();
                }
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::DuplicateTab(tab_id) => {
                self.context_menu_tab = None;
                if let Some(target) = self
                    .tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .map(|t| t.target.clone())
                {
                    return self.open_new_tab(target);
                }
            }
            Message::TogglePinTab(tab_id) => {
                self.context_menu_tab = None;
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.pinned = !tab.pinned;
                    if tab.pinned {
                        tab.group_id = None;
                    }
                }
                self.persist_session();
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::ToggleEssentialTab(tab_id) => {
                self.context_menu_tab = None;
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.essential = !tab.essential;
                    if tab.essential {
                        tab.pinned = false;
                        tab.group_id = None;
                    }
                }
                self.persist_session();
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::ToggleMuteTab(tab_id) => {
                self.context_menu_tab = None;
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.is_muted = !tab.is_muted;
                    let muted = tab.is_muted;
                    if let Some(engine) = self.pool.as_ref().and_then(|p| p.page(tab_id)) {
                        engine.set_muted(muted);
                    }
                }
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::DiscardSpecificTab(tab_id) => {
                self.context_menu_tab = None;
                if tab_id != self.active_tab().id {
                    self.apply_discard(tab_id);
                }
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::CloseOtherTabs(keep_id) => {
                self.context_menu_tab = None;
                let ws = self.active_workspace;
                let to_close: Vec<TabId> = self
                    .tabs
                    .iter()
                    .filter(|t| {
                        t.id != keep_id && !t.pinned && !t.essential && t.workspace_id == ws
                    })
                    .map(|t| t.id)
                    .collect();
                for id in to_close {
                    let _ = self.close_tab(id);
                }
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::CloseTabsToRight(anchor_id) => {
                self.context_menu_tab = None;
                if let Some(pos) = self.tabs.iter().position(|t| t.id == anchor_id) {
                    let ws = self.active_workspace;
                    let to_close: Vec<TabId> = self.tabs[(pos + 1)..]
                        .iter()
                        .filter(|t| !t.pinned && !t.essential && t.workspace_id == ws)
                        .map(|t| t.id)
                        .collect();
                    for id in to_close {
                        let _ = self.close_tab(id);
                    }
                }
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }

            // Tab Groups
            Message::CreateGroupWithTab(tab_id, color) => {
                self.context_menu_tab = None;
                let gid = self.next_group_id;
                self.next_group_id += 1;
                let chosen_color = TabGroupColor::ALL[(gid as usize) % TabGroupColor::ALL.len()];
                let final_color = if gid == 1 { color } else { chosen_color };
                let group = TabGroup::new(
                    gid,
                    self.active_workspace,
                    format!("Group {gid}"),
                    final_color,
                );
                let group_id = group.id;
                self.groups.push(group);
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.group_id = Some(group_id);
                    tab.pinned = false;
                    tab.essential = false;
                }
                self.persist_workspace_meta();
                self.persist_session();
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::AssignTabToGroup(tab_id, group_id) => {
                self.context_menu_tab = None;
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.group_id = Some(group_id);
                    tab.pinned = false;
                    tab.essential = false;
                }
                self.persist_session();
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::RemoveTabFromGroup(tab_id) => {
                self.context_menu_tab = None;
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.group_id = None;
                }
                self.prune_empty_groups();
                self.persist_workspace_meta();
                self.persist_session();
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::ToggleTabGroupCollapsed(group_id) => {
                if let Some(group) = self.groups.iter_mut().find(|g| g.id == group_id) {
                    group.collapsed = !group.collapsed;
                }
                self.persist_workspace_meta();
                self.sync_titlebar_hit_test();
            }
            Message::CloseTabGroup(group_id) => {
                if let Some(g_pos) = self.groups.iter().position(|g| g.id == group_id) {
                    let group = self.groups.remove(g_pos);
                    let mut closed_members = Vec::new();
                    let member_ids: Vec<TabId> = self
                        .tabs
                        .iter()
                        .filter(|t| t.group_id == Some(group_id))
                        .map(|t| t.id)
                        .collect();
                    for id in member_ids {
                        self.unload_page(id);
                        if let Some(pos) = self.tabs.iter().position(|t| t.id == id) {
                            closed_members.push(self.tabs.remove(pos));
                        }
                    }
                    self.closed_stack.push_group(group, closed_members);
                    if self.tabs.is_empty() {
                        let mut fresh = TabMeta::new_tab();
                        fresh.workspace_id = self.active_workspace;
                        self.tabs.push(fresh);
                    }
                    self.active_index = self.active_index.min(self.tabs.len() - 1);
                    self.activate_tab_index(self.active_index);
                    self.persist_workspace_meta();
                    self.persist_session();
                }
            }

            // Split View (`Ctrl+Alt+S`, `Ctrl+Alt+H`, `Ctrl+Alt+V`)
            Message::ToggleSplitView => {
                self.menu_open = false;
                if self.split_view.is_some() {
                    self.close_split_view();
                } else {
                    self.open_split_view_with(None, SplitOrientation::Horizontal);
                }
            }
            Message::OpenTabInSplitView(tab_id) => {
                self.context_menu_tab = None;
                self.open_split_view_with(Some(tab_id), SplitOrientation::Horizontal);
            }
            Message::SetSplitOrientation(orient) => {
                if let Some(split) = &mut self.split_view {
                    split.orientation = orient;
                    self.sync_active_webview();
                } else {
                    self.open_split_view_with(None, orient);
                }
            }
            Message::ToggleSplitOrientation => {
                if let Some(split) = &mut self.split_view {
                    split.toggle_orientation();
                    self.sync_active_webview();
                }
            }
            Message::FocusSplitPane(pane) => {
                if let Some(mut split) = self.split_view {
                    split.focused = pane;
                    self.split_view = Some(split);
                    let target_id = split.active_tab_id();
                    if let Some(idx) = self.tabs.iter().position(|t| t.id == target_id) {
                        self.active_index = idx;
                        self.address_input = self.active_tab().display_url().to_owned();
                        self.refresh_active_bookmark_flag();
                    }
                    self.sync_active_webview();
                }
            }
            Message::SwapSplitPanes => {
                if let Some(split) = &mut self.split_view {
                    split.swap_panes();
                    self.sync_active_webview();
                }
            }
            Message::AdjustSplitRatio(delta) => {
                if let Some(split) = &mut self.split_view {
                    split.set_ratio(split.ratio + delta);
                    self.sync_active_webview();
                }
            }
            Message::CloseSplitView => {
                self.close_split_view();
            }

            // Zen Glance (Single Pooled Controller)
            Message::OpenGlance(url) => {
                self.context_menu_tab = None;
                self.menu_open = false;
                self.downloads_open = false;
                self.site_info_open = false;
                self.open_glance_preview(&url);
            }
            Message::PromoteGlanceToTab => {
                if let Some(url) = self.glance.promote_to_tab() {
                    self.release_glance_page();
                    *self.glance_surface.borrow_mut() = None;
                    return self.open_new_tab(PageTarget::Web(url));
                }
            }
            Message::CloseGlance => {
                self.close_glance_and_release();
            }

            // In-Page Find (`Ctrl+F`)
            Message::OpenFindBar => {
                if self.active_tab().target.is_web() {
                    self.find_open = true;
                    self.sync_titlebar_hit_test();
                    self.sync_active_webview();
                    if let Some(hwnd) = self.hwnd {
                        focus_window(hwnd);
                    }
                    return Task::batch([
                        operation::focus(Id::new(FIND_INPUT_ID)),
                        operation::select_all(Id::new(FIND_INPUT_ID)),
                    ]);
                }
            }
            Message::FindQueryChanged(query) => {
                self.find_query = query;
                if self.find_query.trim().is_empty() {
                    self.find_active_match = 0;
                    self.find_total_matches = 0;
                }
                let id = self.active_tab().id;
                if let Some(engine) = self.pool.as_ref().and_then(|p| p.page(id)) {
                    engine.find_in_page(&self.find_query, true);
                }
            }
            Message::FindNext => {
                let id = self.active_tab().id;
                if let Some(engine) = self.pool.as_ref().and_then(|p| p.page(id)) {
                    engine.find_in_page(&self.find_query, true);
                }
            }
            Message::FindPrev => {
                let id = self.active_tab().id;
                if let Some(engine) = self.pool.as_ref().and_then(|p| p.page(id)) {
                    engine.find_in_page(&self.find_query, false);
                }
            }
            Message::CloseFindBar => {
                self.close_find_bar();
            }

            // Site Info & Adblock Popover
            Message::ToggleSiteInfoPopover => {
                self.site_info_open = !self.site_info_open;
                if self.site_info_open {
                    self.menu_open = false;
                    self.downloads_open = false;
                    self.context_menu_tab = None;
                    self.palette.close();
                }
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::ClearCurrentSiteData => {
                let id = self.active_tab().id;
                let url = self.active_tab().display_url().to_owned();
                if let Some(pool) = &self.pool {
                    pool.clear_site_data(id, &url);
                }
                self.reload_active_web_tab();
                self.site_info_open = false;
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }

            // Tab Search (`Ctrl+Shift+A`) & Debounced Async Palette History
            Message::OpenTabSearch => {
                self.downloads_open = false;
                self.menu_open = false;
                self.site_info_open = false;
                self.context_menu_tab = None;
                self.unfocus_address_bar();
                self.palette.open_with_prefix("@tabs ");
                self.anim.open_palette(Instant::now());
                self.sync_active_webview();
                if let Some(hwnd) = self.hwnd {
                    focus_window(hwnd);
                }
                return operation::focus(Id::new(PALETTE_INPUT_ID));
            }
            Message::PaletteHistoryLoaded { seq, entries } => {
                if seq == self.palette_search_seq {
                    self.palette_history = entries;
                }
            }

            // Incognito popover & third-party cookie toggle
            Message::ToggleIncognitoPopover => {
                self.incognito_popover_open = !self.incognito_popover_open;
                if self.incognito_popover_open {
                    self.menu_open = false;
                    self.downloads_open = false;
                    self.site_info_open = false;
                    self.extensions_popover_open = false;
                    self.context_menu_tab = None;
                    self.palette.close();
                }
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::ToggleIncognitoThirdPartyCookies => {
                self.config.block_third_party_cookies_in_private =
                    !self.config.block_third_party_cookies_in_private;
                if !self.in_private {
                    self.persist_config();
                }
            }

            // Chrome Extensions (`velo://extensions`, CRX3/ZIP/Unpacked/Web Store, toolbar popup)
            Message::OpenExtensionsPage => {
                self.extensions_popover_open = false;
                self.incognito_popover_open = false;
                return self.open_or_focus_internal_page(InternalPage::Extensions);
            }
            Message::ToggleExtensionsPopover => {
                self.extensions_popover_open = !self.extensions_popover_open;
                if self.extensions_popover_open {
                    self.menu_open = false;
                    self.downloads_open = false;
                    self.site_info_open = false;
                    self.incognito_popover_open = false;
                    self.context_menu_tab = None;
                    self.palette.close();
                }
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
            }
            Message::ExtensionStoreInputChanged(val) => {
                self.ext_store_input = val;
            }
            Message::InstallExtensionFromStore => {
                if self.ext_install_in_progress {
                    return Task::none();
                }
                let Some(store_id) = parse_chrome_web_store_id(&self.ext_store_input) else {
                    self.ext_status_banner = Some(String::from(
                        "Invalid Chrome Web Store URL or 32-character extension ID.",
                    ));
                    return Task::none();
                };
                let Some(ext_root) = self.storage.as_ref().map(|s| s.extensions_dir.clone()) else {
                    self.ext_status_banner = Some(String::from(
                        "Install extensions from a normal (non-private) Velo window.",
                    ));
                    return Task::none();
                };
                self.ext_install_in_progress = true;
                self.ext_status_banner = Some(format!(
                    "Downloading CRX3 package for {store_id} from Chrome Web Store..."
                ));
                return install_store_extension_async(store_id, ext_root);
            }
            Message::InstallExtensionFromFile => {
                if self.ext_install_in_progress {
                    return Task::none();
                }
                let Some(pkg_path) = pick_extension_package_file(self.hwnd) else {
                    return Task::none();
                };
                let Some(ext_root) = self.storage.as_ref().map(|s| s.extensions_dir.clone()) else {
                    self.ext_status_banner = Some(String::from(
                        "Install extensions from a normal (non-private) Velo window.",
                    ));
                    return Task::none();
                };
                self.ext_install_in_progress = true;
                self.ext_status_banner = Some(String::from("Extracting & validating package..."));
                return install_archive_extension_async(pkg_path, ext_root);
            }
            Message::InstallExtensionFromFolder => {
                if self.ext_install_in_progress {
                    return Task::none();
                }
                let Some(folder) = pick_extension_folder(self.hwnd) else {
                    return Task::none();
                };
                let Some(ext_root) = self.storage.as_ref().map(|s| s.extensions_dir.clone()) else {
                    self.ext_status_banner = Some(String::from(
                        "Install extensions from a normal (non-private) Velo window.",
                    ));
                    return Task::none();
                };
                self.ext_install_in_progress = true;
                self.ext_status_banner = Some(String::from("Validating unpacked manifest.json..."));
                return install_unpacked_extension_async(folder, ext_root);
            }
            Message::ExtensionPackagePrepared(result) => {
                self.ext_install_in_progress = false;
                match result {
                    Ok(record) => {
                        self.ext_store_input.clear();
                        self.ext_status_banner = Some(format!(
                            "Package ready: {} v{}. Review permissions below to finish installing.",
                            record.name, record.version
                        ));
                        self.pending_ext_install = Some(record);
                    }
                    Err(err) => {
                        self.ext_status_banner = Some(format!("Extension install failed: {err}"));
                    }
                }
            }
            Message::ConfirmPendingExtensionInstall => {
                if let Some(record) = self.pending_ext_install.take() {
                    let local_id = record.id.clone();
                    let dir = record.install_dir.clone();
                    let name = record.name.clone();
                    self.extensions.retain(|e| e.id != local_id);
                    self.extensions.push(record);
                    self.persist_extensions();
                    if let Some(pool) = &mut self.pool {
                        pool.load_extension(local_id, dir);
                    }
                    self.ext_status_banner = Some(format!("Installed and loaded `{name}`."));
                }
            }
            Message::CancelPendingExtensionInstall => {
                if let Some(pending) = self.pending_ext_install.take() {
                    let _ = std::fs::remove_dir_all(&pending.install_dir);
                    self.ext_status_banner =
                        Some(String::from("Extension installation cancelled."));
                }
            }
            Message::ToggleExtensionEnabled(ext_id) => {
                if let Some(ext) = self.extensions.iter_mut().find(|e| e.id == ext_id) {
                    ext.enabled = !ext.enabled;
                    let enabled = ext.enabled;
                    let rt_id = ext.runtime_id.clone();
                    let dir = ext.install_dir.clone();
                    if let Some(pool) = &mut self.pool {
                        if let Some(rid) = rt_id {
                            pool.set_extension_enabled(&rid, enabled);
                        } else if enabled {
                            pool.load_extension(ext_id, dir);
                        }
                    }
                    self.persist_extensions();
                }
            }
            Message::ToggleExtensionPinned(ext_id) => {
                if let Some(ext) = self.extensions.iter_mut().find(|e| e.id == ext_id) {
                    ext.pinned_to_toolbar = !ext.pinned_to_toolbar;
                    self.persist_extensions();
                }
            }
            Message::ToggleExtensionIncognito(ext_id) => {
                if let Some(ext) = self.extensions.iter_mut().find(|e| e.id == ext_id) {
                    ext.allow_in_incognito = !ext.allow_in_incognito;
                    self.persist_extensions();
                }
            }
            Message::RemoveExtension(ext_id) => {
                if let Some(pos) = self.extensions.iter().position(|e| e.id == ext_id) {
                    let removed = self.extensions.remove(pos);
                    if let (Some(pool), Some(rid)) = (&self.pool, removed.runtime_id.as_deref()) {
                        pool.remove_extension(rid);
                    }
                    let _ = std::fs::remove_dir_all(&removed.install_dir);
                    if self
                        .active_ext_popup
                        .as_ref()
                        .is_some_and(|(id, _, _)| id == &removed.id)
                    {
                        self.close_extension_popup();
                    }
                    self.persist_extensions();
                    self.ext_status_banner = Some(format!("Removed extension `{}`.", removed.name));
                }
            }
            Message::TriggerExtensionAction(ext_id) => {
                self.extensions_popover_open = false;
                if let Some(ext) = self.extensions.iter().find(|e| e.id == ext_id).cloned() {
                    if let Some(popup_url) = ext.popup_url() {
                        let options_url = ext.options_url();
                        self.open_extension_popup_for(ext.id, ext.name, &popup_url, options_url);
                    } else if let Some(opts_url) = ext.options_url() {
                        return self.open_new_tab(PageTarget::Web(opts_url));
                    } else {
                        self.ext_status_banner = Some(format!(
                            "`{}` runs in the background (no toolbar popup declared).",
                            ext.name
                        ));
                    }
                }
            }
            Message::CloseExtensionPopup => {
                self.close_extension_popup();
            }
        }

        Task::none()
    }

    /// What the browser draws for a tab. Web content itself covers this area with its own
    /// child window, so for a loaded page it stays empty.
    fn tab_content<'a>(&'a self, palette: GeistPalette, tab: &'a TabMeta) -> Element<'a, Message> {
        if let Some(error) = self.load_errors.get(&tab.id) {
            return pages::error::view(tab.id, error, self.in_private);
        }
        match tab.target {
            PageTarget::Internal(page) => {
                let live_webviews = self.pool.as_ref().map_or(0, WebHost::live_count);
                let ctx = InternalPageContext {
                    palette,
                    in_private: self.in_private,
                    config: &self.config,
                    settings_section: self.settings_section,
                    settings_search: &self.settings_search,
                    newtab_query: &self.newtab_query,
                    homepage_draft: &self.homepage_draft,
                    bookmarks: &self.bookmarks_cache,
                    bookmark_folders: &self.bookmark_folders_cache,
                    selected_bookmark_folder: &self.selected_bookmark_folder,
                    bookmarks_search: &self.bookmarks_search,
                    top_sites: &self.top_sites_cache,
                    history_entries: &self.history_page_entries,
                    history_search: &self.history_search,
                    history_filter: self.history_filter,
                    history_visible_limit: self.history_visible_limit,
                    active_downloads: &self.downloads,
                    saved_downloads: &self.downloads_history_cache,
                    downloads_search: &self.downloads_search,
                    downloads_visible_limit: self.downloads_visible_limit,
                    bookmarks_visible_limit: self.bookmarks_visible_limit,
                    allowlisted_hosts: &self.allowlisted_hosts_cache,
                    blocked_count: self.adblock.blocked_count(),
                    db_path_display: &self.db_path_display,
                    memory: self.memory,
                    live_webviews,
                    engine: self.running_engine(),
                    engine_choice: self.engine_choice,
                    total_tabs: self.tabs.len(),
                    detected_profiles: &self.detected_profiles,
                    selected_profile_idx: self.selected_profile_idx,
                    import_options: self.import_options,
                    import_in_progress: self.import_in_progress,
                    last_import_report: self.last_import_report.as_ref(),
                    import_status_banner: self.import_status_banner.as_deref(),
                    imported_emails: &self.imported_emails_cache,
                    saved_accounts: &self.saved_accounts_cache,
                    accounts_search: &self.accounts_search,
                    emails_visible_limit: self.emails_visible_limit,
                    accounts_visible_limit: self.accounts_visible_limit,
                    update_checking: self.update_checking,
                    update_installing: self.update_installing,
                    update_status_text: self.update_status_text.as_deref(),
                    available_update: self.update_cache.latest_release.as_ref().filter(|r| {
                        velo_core::SemVer::parse(&r.version)
                            > velo_core::SemVer::parse(env!("CARGO_PKG_VERSION"))
                    }),
                    hardware: self.hardware,
                    eco_active: self.eco_active(),
                    extensions: &self.extensions,
                    ext_store_input: &self.ext_store_input,
                    ext_install_in_progress: self.ext_install_in_progress,
                    ext_status_banner: self.ext_status_banner.as_deref(),
                    pending_ext_install: self.pending_ext_install.as_ref(),
                };
                pages::view(page, &ctx)
            }
            PageTarget::Web(ref url) if tab.crashed => crashed_tab_view(palette, url),
            PageTarget::Web(_) => Space::new().width(Length::Fill).height(Length::Fill).into(),
        }
    }

    /// Both panes at the same proportions `compute_split_rects` gives their web content.
    fn split_panes(&self, palette: GeistPalette, split: SplitViewState) -> Element<'_, Message> {
        let ratio = split.ratio.clamp(0.25, 0.75);
        let first = (ratio * 1000.0).round() as u16;
        let pane = |id: TabId| -> Element<'_, Message> {
            let Some(tab) = self.tab(id) else {
                return Space::new().into();
            };
            let content = self.tab_content(palette, tab);
            if id == split.active_tab_id() || self.shows_web_content(id) {
                return content;
            }
            // The first click on the other pane only selects it.
            stack![
                content,
                mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                    .on_press(Message::SelectTab(id))
            ]
            .into()
        };
        let (p, s) = (
            container(pane(split.primary)),
            container(pane(split.secondary)),
        );
        let (first, second) = (
            Length::FillPortion(first),
            Length::FillPortion(1000 - first),
        );
        match split.orientation {
            SplitOrientation::Horizontal => row![
                p.width(first).height(Length::Fill),
                s.width(second).height(Length::Fill)
            ]
            .spacing(2)
            .into(),
            SplitOrientation::Vertical => column![
                p.width(Length::Fill).height(first),
                s.width(Length::Fill).height(second)
            ]
            .spacing(2)
            .into(),
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let palette = GeistPalette::resolve(self.config.theme, self.in_private);
        let active = self.active_tab();
        let app_ram_mb = self.memory.browser_megabytes();

        let base_viewport: Element<'_, Message> = if self.palette.is_open {
            palette::view(
                &self.palette,
                palette,
                self.anim.palette.value(),
                &self.tabs,
                Some(active.id),
                &self.workspaces,
                &self.search_engine(),
                &self.bookmarks_cache,
                &self.palette_history,
            )
        } else if self.active_ext_popup.is_some() {
            Space::new().width(Length::Fill).height(Length::Fill).into()
        } else if self.glance.is_open() {
            match self.glance_error() {
                Some((id, error)) => pages::error::view(id, error, self.in_private),
                None => Space::new().width(Length::Fill).height(Length::Fill).into(),
            }
        } else if let Some(split) = self.split_view {
            self.split_panes(palette, split)
        } else {
            self.tab_content(palette, active)
        };

        // Compose top context bars above the live viewport (zero Z-order overlap with WebView2!).
        let mut viewport_col = column![].width(Length::Fill).height(Length::Fill);
        if !self.palette.is_open {
            if let Some(rel) = self.active_update_release() {
                let is_portable = self.storage.as_ref().is_some_and(|s| s.is_portable);
                let can_install = !is_portable
                    && rel.is_installer
                    && rel.sha256sums_url.is_some()
                    && rel.asset_name.is_some();
                viewport_col = viewport_col.push(overlays::update_banner(
                    palette,
                    &rel.version,
                    can_install,
                    self.update_installing,
                    self.update_download_percent,
                ));
            }
            if let Some((_, ext_name, opts_url)) = &self.active_ext_popup {
                viewport_col = viewport_col.push(overlays::extension_popup_header(
                    palette,
                    ext_name,
                    opts_url.clone(),
                ));
            } else if let Some(glance_url) = self.glance.active_url.as_deref() {
                viewport_col = viewport_col.push(overlays::glance_header(palette, glance_url));
            } else {
                if let Some(split) = self.split_view {
                    let p_title = self
                        .tabs
                        .iter()
                        .find(|t| t.id == split.primary)
                        .map_or("Pane 1", |t| t.title.as_str());
                    let s_title = self
                        .tabs
                        .iter()
                        .find(|t| t.id == split.secondary)
                        .map_or("Pane 2", |t| t.title.as_str());
                    viewport_col = viewport_col
                        .push(overlays::split_view_bar(palette, split, p_title, s_title));
                }
                if self.find_open {
                    viewport_col = viewport_col.push(overlays::find_bar(
                        palette,
                        &self.find_query,
                        self.find_active_match,
                        self.find_total_matches,
                    ));
                }
            }
        }
        viewport_col = viewport_col.push(base_viewport);
        let stacked_viewport: Element<'_, Message> = viewport_col.into();

        // Compose docked side panels beside the live viewport so WebView2 NEVER hides or overlaps them!
        let viewport_content: Element<'_, Message> = if self.palette.is_open {
            stacked_viewport
        } else if self.incognito_popover_open {
            let panel = overlays::incognito_popover_panel(palette, self.tabs.len());
            if self.config.layout == LayoutMode::ZenSidebar {
                row![panel, stacked_viewport]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            } else {
                row![stacked_viewport, panel]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            }
        } else if self.extensions_popover_open {
            let panel =
                overlays::extensions_popover_panel(palette, &self.extensions, self.in_private);
            if self.config.layout == LayoutMode::ZenSidebar {
                row![panel, stacked_viewport]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            } else {
                row![stacked_viewport, panel]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            }
        } else if let Some(ctx_tab_id) = self.context_menu_tab
            && let Some(ctx_tab) = self.tabs.iter().find(|t| t.id == ctx_tab_id)
        {
            let panel =
                overlays::tab_context_menu_panel(palette, ctx_tab, &self.workspaces, &self.groups);
            if self.config.layout == LayoutMode::ZenSidebar {
                row![panel, stacked_viewport]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            } else {
                row![stacked_viewport, panel]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            }
        } else if self.site_info_open {
            let panel = overlays::site_info_panel(
                palette,
                active.display_url(),
                self.adblock.is_enabled(),
                self.adblock.is_site_allowlisted(active.display_url()),
                self.active_site_zoom_percent(),
            );
            row![stacked_viewport, panel]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else if self.menu_open {
            let panel = menu::view_panel(
                palette,
                self.config.theme,
                self.config.layout,
                app_ram_mb,
                self.adblock.is_enabled(),
                self.anim.panel_open.value(),
            );
            if self.config.layout == LayoutMode::ZenSidebar {
                row![panel, stacked_viewport]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            } else {
                row![stacked_viewport, panel]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            }
        } else if self.downloads_open {
            let panel =
                downloads::view_panel(&self.downloads, palette, self.anim.panel_open.value());
            row![stacked_viewport, panel]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            stacked_viewport
        };

        // True borderless Fullscreen (`F11` / HTML5 Video) OR hidden Compact Mode (`Alt+C`):
        let compact_hidden = self.is_compact_chrome_hidden();
        if self.is_fullscreen || compact_hidden {
            return container(viewport_content)
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0))
                .into();
        }

        let active_downloads = self
            .downloads
            .iter()
            .filter(|d| d.status == DownloadStatus::InProgress)
            .count();
        let adblock_active_here =
            self.adblock.is_enabled() && !self.adblock.is_site_allowlisted(active.display_url());
        let zoom_percent = self.active_site_zoom_percent();
        let drm_active = self.pool.as_ref().is_some_and(|p| p.is_drm_tab(active.id));
        let progress = topbar::progress_bar(palette, &self.anim.loading);

        let main_shell: Element<'_, Message> = match self.config.layout {
            LayoutMode::ClassicTop => {
                let top_chrome = classic_bar::view(&ClassicBarProps {
                    palette,
                    window_width_logical: self.window_width_logical,
                    tabs: &self.tabs,
                    active_workspace: self.active_workspace,
                    groups: &self.groups,
                    active_tab_id: Some(active.id),
                    hovered_tab_id: self.hovered_tab_id,
                    address_value: &self.address_input,
                    address_focused: self.address_focused,
                    anim: &self.anim,
                    can_navigate_web: active.target.is_web(),
                    is_bookmarked: self.active_url_bookmarked,
                    adblock_active_here,
                    blocked_count: self.adblock.blocked_count(),
                    zoom_percent,
                    drm_active,
                    active_downloads,
                    menu_open: self.menu_open,
                    in_private: self.in_private,
                    extensions: &self.extensions,
                });

                let body = container(viewport_content)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0));

                let mut col = column![top_chrome];
                if self.config.show_bookmarks_bar {
                    col = col.push(overlays::bookmarks_bar(palette, &self.bookmarks_cache));
                }
                col.push(progress)
                    .push(body)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            }
            LayoutMode::ZenSidebar => {
                let left_sidebar = sidebar::view(&SidebarProps {
                    palette,
                    collapsed: self.sidebar_collapsed,
                    sidebar_width: self.config.sidebar_width,
                    tabs: &self.tabs,
                    workspaces: &self.workspaces,
                    active_workspace: self.active_workspace,
                    groups: &self.groups,
                    active_tab_id: Some(active.id),
                    hovered_tab_id: self.hovered_tab_id,
                    address_value: &self.address_input,
                    address_focused: self.address_focused,
                    anim: &self.anim,
                    can_navigate_web: active.target.is_web(),
                    is_bookmarked: self.active_url_bookmarked,
                    adblock_active_here,
                    blocked_count: self.adblock.blocked_count(),
                    zoom_percent,
                    drm_active,
                    active_downloads,
                    menu_open: self.menu_open,
                    in_private: self.in_private,
                    extensions: &self.extensions,
                });

                let top_strip = topbar::view_strip(palette);

                // Single clean Zen border frame around the right-side viewport (no double border).
                let framed_viewport = container(
                    container(viewport_content)
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .style(move |_| box_style(palette.bg_base, palette.border, 1.0, RADIUS_LG)),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(Padding {
                    top: 0.0,
                    right: FRAME_PADDING as f32,
                    bottom: FRAME_PADDING as f32,
                    left: FRAME_PADDING as f32,
                })
                .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0));

                let mut right_column = column![top_strip];
                if self.config.show_bookmarks_bar {
                    right_column =
                        right_column.push(overlays::bookmarks_bar(palette, &self.bookmarks_cache));
                }
                let right_column = right_column
                    .push(progress)
                    .push(framed_viewport)
                    .width(Length::Fill)
                    .height(Length::Fill);

                container(
                    row![left_sidebar, right_column]
                        .width(Length::Fill)
                        .height(Length::Fill),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0))
                .into()
            }
        };

        let active_update = self.active_update_release();
        let update_badge_ver = active_update.map(|r| r.version.as_str());
        let update_can_install =
            active_update.is_some_and(|r| r.is_installer && r.sha256sums_url.is_some());
        if self.config.show_metrics_badge || update_badge_ver.is_some() {
            let status = topbar::status_bar(
                palette,
                self.config.show_metrics_badge,
                self.memory.total_megabytes(),
                app_ram_mb,
                self.anim.fps.fps(),
                self.eco_active(),
                update_badge_ver,
                update_can_install,
                self.update_installing,
            );
            column![main_shell, status]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            main_shell
        }
    }

    const fn eco_active(&self) -> bool {
        self.config.is_eco_active(self.hardware.is_low_spec)
    }

    fn set_layout_mode(&mut self, mode: LayoutMode) {
        self.config.layout = mode;
        self.menu_open = false;
        self.unfocus_address_bar();
        self.persist_config();
        self.sync_titlebar_hit_test();
        self.sync_active_webview();
    }

    fn set_fullscreen(&mut self, fullscreen: bool) {
        if self.is_fullscreen == fullscreen {
            return;
        }
        self.is_fullscreen = fullscreen;
        if fullscreen {
            self.palette.close();
            self.menu_open = false;
            self.downloads_open = false;
            self.unfocus_address_bar();
        }
        self.sync_titlebar_hit_test();
        if let Some(hwnd) = self.hwnd {
            set_window_fullscreen(hwnd, fullscreen);
        }
        self.sync_active_webview();
    }

    fn elapsed_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    fn webview_pid(&self) -> Option<u32> {
        self.pool.as_ref().and_then(WebHost::webview2_process_id)
    }

    const fn is_compact_chrome_hidden(&self) -> bool {
        self.config.compact_mode
            && !self.compact_revealed
            && !self.palette.is_open
            && !self.menu_open
            && !self.downloads_open
            && !self.site_info_open
            && !self.incognito_popover_open
            && !self.extensions_popover_open
            && self.active_ext_popup.is_none()
            && self.context_menu_tab.is_none()
            && !self.address_focused
            && !self.find_open
    }

    fn current_metrics(&self) -> TitlebarMetrics {
        if self.is_fullscreen {
            return topbar::fullscreen_titlebar_metrics();
        }
        let mut metrics = if self.is_compact_chrome_hidden() {
            TitlebarMetrics {
                titlebar_height_logical: 0,
                viewport_top_logical: 0,
                sidebar_width_logical: 0,
                frame_padding_logical: 0,
                resize_border_logical: 6,
                control_button_width_logical: 0,
                control_button_count: 0,
                interactive_left_width_logical: 0,
                interactive_right_extra_logical: 0,
                panel_right_inset_logical: 0,
                panel_left_inset_logical: 0,
                status_bar_height_logical: 0,
                fullscreen: false,
            }
        } else {
            let mut m = match self.config.layout {
                LayoutMode::ZenSidebar => {
                    topbar::zen_titlebar_metrics(sidebar::sidebar_width_logical(
                        self.sidebar_collapsed,
                        self.config.sidebar_width,
                    ))
                }
                LayoutMode::ClassicTop => {
                    classic_bar::classic_titlebar_metrics(self.window_width_logical, &self.tabs)
                }
            };
            if self.config.show_bookmarks_bar {
                m.viewport_top_logical += BOOKMARKS_BAR_HEIGHT;
            }
            if self.config.show_metrics_badge || self.active_update_release().is_some() {
                m.status_bar_height_logical = STATUS_BAR_HEIGHT;
            }
            m
        };

        if !self.palette.is_open {
            if self.active_update_release().is_some() {
                metrics.viewport_top_logical += UPDATE_BANNER_HEIGHT;
            }
            if self.active_ext_popup.is_some() {
                metrics.viewport_top_logical += EXT_POPUP_BAR_HEIGHT;
            } else if self.glance.is_open() {
                metrics.viewport_top_logical += GLANCE_BAR_HEIGHT;
            } else {
                if self.split_view.is_some() {
                    metrics.viewport_top_logical += SPLIT_BAR_HEIGHT;
                }
                if self.find_open {
                    metrics.viewport_top_logical += FIND_BAR_HEIGHT;
                }
            }

            if self.incognito_popover_open {
                if self.config.layout == LayoutMode::ZenSidebar {
                    metrics.panel_left_inset_logical = INCOGNITO_PANEL_WIDTH;
                } else {
                    metrics.panel_right_inset_logical = INCOGNITO_PANEL_WIDTH;
                }
            } else if self.extensions_popover_open {
                if self.config.layout == LayoutMode::ZenSidebar {
                    metrics.panel_left_inset_logical = EXTENSIONS_PANEL_WIDTH;
                } else {
                    metrics.panel_right_inset_logical = EXTENSIONS_PANEL_WIDTH;
                }
            } else if self.context_menu_tab.is_some() {
                if self.config.layout == LayoutMode::ZenSidebar {
                    metrics.panel_left_inset_logical = CONTEXT_PANEL_WIDTH;
                } else {
                    metrics.panel_right_inset_logical = CONTEXT_PANEL_WIDTH;
                }
            } else if self.site_info_open {
                metrics.panel_right_inset_logical = SITE_INFO_PANEL_WIDTH;
            } else if self.menu_open {
                if self.config.layout == LayoutMode::ZenSidebar {
                    metrics.panel_left_inset_logical = MENU_PANEL_WIDTH;
                } else {
                    metrics.panel_right_inset_logical = MENU_PANEL_WIDTH;
                }
            } else if self.downloads_open {
                metrics.panel_right_inset_logical = DOWNLOADS_PANEL_WIDTH;
            }
        }
        metrics
    }

    fn active_update_release(&self) -> Option<&velo_core::UpdateReleaseInfo> {
        self.update_cache.active_update(env!("CARGO_PKG_VERSION"))
    }

    fn unfocus_address_bar(&mut self) {
        if self.address_focused {
            self.address_focused = false;
            self.anim.set_address_focused(false, Instant::now());
        }
    }

    fn active_tab(&self) -> &TabMeta {
        &self.tabs[self.active_index]
    }

    fn active_tab_mut(&mut self) -> &mut TabMeta {
        &mut self.tabs[self.active_index]
    }

    fn search_engine(&self) -> SearchEngine {
        effective_search_engine(&self.config, self.running_engine())
    }

    /// The engine this window draws pages with. A new choice in the settings applies to
    /// the next start.
    fn running_engine(&self) -> EngineBackendKind {
        self.pool
            .as_ref()
            .map_or(self.engine_choice, WebHost::engine)
    }

    fn current_palette_items(&self) -> Vec<PaletteItem> {
        self.palette.items(
            &self.tabs,
            Some(self.active_tab().id),
            &self.workspaces,
            &self.search_engine(),
            &self.bookmarks_cache,
            &self.palette_history,
        )
    }

    fn current_viewport_bounds(&self) -> Option<ViewportBounds> {
        let hwnd = self.hwnd?;
        let geom = client_geometry(hwnd, self.current_metrics()).ok()?;
        Some(bounds_of(geom.viewport_rect()))
    }

    fn sync_active_webview_bounds_only(&self) {
        let Some(hwnd) = self.hwnd else {
            return;
        };
        let Ok(geom) = client_geometry(hwnd, self.current_metrics()) else {
            return;
        };
        let rect = geom.viewport_rect();
        if self.active_ext_popup.is_some() {
            if let Some(ctrl) = self.ext_popup_surface.borrow().as_ref() {
                ctrl.set_rect(rect);
            }
            return;
        }
        if self.glance.is_open() {
            if let Some(ctrl) = self.glance_surface.borrow().as_ref() {
                ctrl.set_rect(rect);
            }
            return;
        }
        if let Some(split) = self.split_view {
            let (p_rect, s_rect) = compute_split_rects(rect, split.orientation, split.ratio);
            if let Some(ctrl) = self.active_surface.borrow().as_ref() {
                ctrl.set_rect(p_rect);
            }
            if let Some(ctrl) = self.secondary_surface.borrow().as_ref() {
                ctrl.set_rect(s_rect);
            }
        } else if let Some(ctrl) = self.active_surface.borrow().as_ref() {
            ctrl.set_rect(rect);
        }
    }

    fn persist_workspace_meta(&self) {
        if self.in_private {
            return;
        }
        let meta = WorkspaceSessionMeta {
            workspaces: self.workspaces.clone(),
            active_workspace: self.active_workspace,
            groups: self.groups.clone(),
        };
        if let Some(writer) = &self.db_writer {
            writer.send(DbWriteOp::SaveWorkspaceMeta(meta));
        } else if let Some(db) = &self.db {
            let _ = db.save_workspace_meta(&meta);
        }
    }

    fn persist_extensions(&self) {
        if self.in_private {
            return;
        }
        if let Some(writer) = &self.db_writer {
            writer.send(DbWriteOp::SaveExtensions(self.extensions.clone()));
        } else if let Some(db) = &self.db {
            let _ = db.save_extensions(&self.extensions);
        }
    }

    fn open_extension_popup_for(
        &mut self,
        ext_id: String,
        ext_name: String,
        popup_url: &str,
        options_url: Option<String>,
    ) {
        self.active_ext_popup = Some((ext_id, ext_name, options_url));
        self.sync_titlebar_hit_test();
        let bounds = self.current_viewport_bounds();
        let scheme = self.config.effective_web_color_scheme();
        if let (Some(pool), Some(bounds)) = (&mut self.pool, bounds) {
            pool.hide_all();
            match pool.open_extension_popup(popup_url, bounds, scheme) {
                Ok(ctrl) => {
                    *self.ext_popup_surface.borrow_mut() = Some(ctrl);
                    *self.active_surface.borrow_mut() = None;
                    *self.secondary_surface.borrow_mut() = None;
                }
                Err(err) => {
                    warn!(?err, %popup_url, "Extension popup failed to open");
                    self.active_ext_popup = None;
                    self.sync_active_webview();
                }
            }
        }
    }

    fn close_extension_popup(&mut self) {
        if self.active_ext_popup.take().is_some() {
            if let Some(pool) = &mut self.pool {
                pool.close_extension_popup();
            }
            *self.ext_popup_surface.borrow_mut() = None;
            self.sync_titlebar_hit_test();
            self.sync_active_webview();
        }
    }

    fn prune_empty_groups(&mut self) {
        self.groups
            .retain(|g| self.tabs.iter().any(|t| t.group_id == Some(g.id)));
    }

    fn active_site_zoom_percent(&self) -> u16 {
        let host = velo_adblock::extract_host(self.active_tab().display_url());
        if host.is_empty() {
            return 100;
        }
        self.config
            .site_zoom_percents
            .get(&host)
            .copied()
            .unwrap_or(100)
    }

    fn adjust_active_zoom(&mut self, delta: Option<f64>) {
        let id = self.active_tab().id;
        let host = velo_adblock::extract_host(self.active_tab().display_url());
        if let Some(engine) = self.pool.as_ref().and_then(|p| p.page(id))
            && let Ok(pct) = engine.adjust_zoom(delta)
            && !host.is_empty()
        {
            if pct == 100 {
                self.config.site_zoom_percents.remove(&host);
            } else {
                self.config.site_zoom_percents.insert(host, pct);
            }
            self.persist_config();
        }
    }

    fn apply_saved_site_zoom(&self, tab_id: TabId, url: &str) {
        let host = velo_adblock::extract_host(url);
        let saved = self.config.site_zoom_percents.get(&host).copied();
        let page = self.pool.as_ref().and_then(|p| p.page(tab_id));
        // WebView2 keeps zoom per site itself; velo-web keeps it per tab until told.
        match (saved.filter(|pct| *pct != 100), page) {
            (Some(pct), Some(page)) => page.set_zoom_factor(f64::from(pct) / 100.0),
            (None, Some(page @ web::Page::Native(_))) => page.set_zoom_factor(1.0),
            _ => {}
        }
    }

    fn switch_to_workspace(&mut self, ws_id: WorkspaceId) {
        if self.active_workspace == ws_id {
            return;
        }
        let demoted = tabs_to_demote_on_workspace_switch(&self.tabs, ws_id);
        if let Some(pool) = &self.pool {
            pool.demote_workspace_tabs(&demoted);
        }
        for id in demoted {
            self.apply_soft_suspend(id);
        }

        self.active_workspace = ws_id;
        self.split_view = None;
        self.context_menu_tab = None;

        if let Some(idx) = self
            .tabs
            .iter()
            .position(|t| !t.essential && t.workspace_id == ws_id)
        {
            self.activate_tab_index(idx);
        } else {
            let mut fresh = TabMeta::new_tab();
            fresh.workspace_id = ws_id;
            fresh.touch(self.elapsed_secs());
            self.tabs.push(fresh);
            let idx = self.tabs.len() - 1;
            self.activate_tab_index(idx);
        }
        self.persist_workspace_meta();
        self.sync_titlebar_hit_test();
    }

    fn open_split_view_with(&mut self, other_tab: Option<TabId>, orient: SplitOrientation) {
        let primary_id = self.active_tab().id;
        let secondary_id = if let Some(candidate) = other_tab
            && candidate != primary_id
        {
            candidate
        } else if let Some(neighbor) = self.tabs.iter().find(|t| {
            t.id != primary_id && (t.essential || t.workspace_id == self.active_workspace)
        }) {
            neighbor.id
        } else {
            let mut fresh = TabMeta::new_tab();
            fresh.workspace_id = self.active_workspace;
            let new_id = fresh.id;
            self.tabs.push(fresh);
            new_id
        };

        if let Some(split) = SplitViewState::new(primary_id, secondary_id, orient) {
            self.split_view = Some(split);
            self.ensure_split_tabs_loaded(split);
            self.sync_active_webview();
        }
    }

    fn ensure_split_tabs_loaded(&mut self, split: SplitViewState) {
        let Some(bounds) = self.current_viewport_bounds() else {
            return;
        };
        let (p_bounds, s_bounds) = split_bounds_pair(bounds, split.orientation, split.ratio);
        for (tab_id, pane_bounds) in [(split.primary, p_bounds), (split.secondary, s_bounds)] {
            if let Some(PageTarget::Web(url)) = self.tab(tab_id).map(|t| t.target.clone()) {
                self.load_page(tab_id, &url, pane_bounds, false);
            }
        }
    }

    fn close_split_view(&mut self) {
        if let Some(split) = self.split_view.take() {
            let inactive_id = split.inactive_tab_id();
            if let Some(pool) = &self.pool {
                pool.demote_workspace_tabs(&[inactive_id]);
            }
            *self.secondary_surface.borrow_mut() = None;
            *self.split_layout_shared.borrow_mut() = None;
            self.sync_titlebar_hit_test();
            self.sync_active_webview();
        }
    }

    fn open_glance_preview(&mut self, url: &str) {
        self.glance.open(url.to_owned());
        self.sync_titlebar_hit_test();
        let bounds = self.current_viewport_bounds();
        let scheme = self.config.effective_web_color_scheme();
        if let (Some(pool), Some(bounds)) = (&mut self.pool, bounds) {
            match pool.open_glance(url, bounds, scheme) {
                Ok(ctrl) => {
                    *self.glance_surface.borrow_mut() = Some(ctrl);
                    *self.active_surface.borrow_mut() = None;
                    *self.secondary_surface.borrow_mut() = None;
                }
                Err(err) => {
                    warn!(?err, "Glance preview failed; releasing state");
                    self.glance.close_and_release();
                    self.sync_active_webview();
                }
            }
        }
    }

    fn glance_error(&self) -> Option<(TabId, &LoadError)> {
        let id = self.pool.as_ref()?.glance_id()?;
        Some((id, self.load_errors.get(&id)?))
    }

    fn release_glance_page(&mut self) {
        if let Some(pool) = &mut self.pool {
            if let Some(id) = pool.glance_id() {
                self.load_errors.remove(&id);
            }
            pool.close_glance();
        }
    }

    fn close_glance_and_release(&mut self) {
        if self.glance.close_and_release() {
            self.release_glance_page();
            *self.glance_surface.borrow_mut() = None;
            self.sync_titlebar_hit_test();
            self.sync_active_webview();
        }
    }

    fn close_find_bar(&mut self) {
        if self.find_open {
            self.find_open = false;
            self.find_query.clear();
            self.find_active_match = 0;
            self.find_total_matches = 0;
            let id = self.active_tab().id;
            if let Some(engine) = self.pool.as_ref().and_then(|p| p.page(id)) {
                engine.clear_find();
            }
            self.sync_titlebar_hit_test();
            self.sync_active_webview();
        }
    }

    fn schedule_async_palette_history_search(&mut self) -> Task<Message> {
        let trimmed = self.palette.query.trim();
        if trimmed.starts_with('>')
            || trimmed.starts_with("@tabs")
            || trimmed.starts_with("@bookmarks")
            || trimmed.starts_with("@workspaces")
        {
            self.palette_history.clear();
            return Task::none();
        }
        let Some(db_path) = self.storage.as_ref().map(|s| s.database_file.clone()) else {
            return Task::none();
        };
        let raw_query = trimmed
            .strip_prefix("@history")
            .map_or(trimmed, str::trim)
            .to_owned();
        self.palette_search_seq = self.palette_search_seq.wrapping_add(1);
        let seq = self.palette_search_seq;

        Task::perform(
            async move {
                let (tx, rx) = oneshot::channel();
                std::thread::spawn(move || {
                    set_current_thread_below_normal();
                    std::thread::sleep(Duration::from_millis(PALETTE_HISTORY_DEBOUNCE_MS));
                    let entries = VeloDatabase::open(&db_path)
                        .and_then(|d| d.search_history(&raw_query, 30))
                        .unwrap_or_default();
                    let _ = tx.send(entries);
                });
                let entries = rx.await.unwrap_or_default();
                (seq, entries)
            },
            |(seq, entries)| Message::PaletteHistoryLoaded { seq, entries },
        )
    }

    fn persist_config(&self) {
        if let Some(writer) = &self.db_writer {
            writer.send(DbWriteOp::SaveConfig(Box::new(self.config.clone())));
        } else if let Some(db) = &self.db
            && let Err(err) = db.save_config(&self.config)
        {
            warn!(?err, "Failed to persist AppConfig to SQLite");
        }
    }

    fn persist_session(&mut self) {
        if let Some(writer) = &self.db_writer {
            writer.send(DbWriteOp::SaveSession {
                tabs: self.tabs.clone(),
                active_index: self.active_index,
            });
        } else if let Some(db) = &mut self.db
            && let Err(err) = db.save_session(&self.tabs, self.active_index)
        {
            warn!(?err, "Failed to persist session snapshot to SQLite");
        }
    }

    fn persist_update_cache(&self) {
        if let Some(writer) = &self.db_writer {
            writer.send(DbWriteOp::SaveUpdateCache(self.update_cache.clone()));
        } else if let Some(db) = &self.db {
            let _ = db.save_update_cache(&self.update_cache);
        }
    }

    fn sync_adblock_allowlist_persistence(&mut self) {
        self.allowlisted_hosts_cache = self.adblock.allowlisted_hosts();
        if let Some(writer) = &self.db_writer {
            writer.send(DbWriteOp::SaveAdblockAllowlist(
                self.allowlisted_hosts_cache.clone(),
            ));
        } else if let Some(db) = &self.db
            && let Err(err) = db.save_adblock_allowlist(&self.allowlisted_hosts_cache)
        {
            warn!(?err, "Failed to save adblock allowlist to SQLite");
        }
    }

    fn refresh_active_bookmark_flag(&mut self) {
        let url = self.active_tab().display_url().to_owned();
        self.active_url_bookmarked = self
            .db
            .as_ref()
            .and_then(|d| d.is_bookmarked(&url).ok())
            .unwrap_or(false);
    }

    fn refresh_newtab_caches(&mut self) {
        if let Some(db) = &self.db {
            if let Ok(bms) = db.list_bookmarks() {
                self.bookmarks_cache = bms;
            }
            if let Ok(folders) = db.list_bookmark_folders() {
                self.bookmark_folders_cache = folders;
            }
            if let Ok(top) = db.top_sites(6) {
                self.top_sites_cache = top;
            }
        }
    }

    fn evict_inactive_page_caches(&mut self, active_target: &PageTarget) {
        if *active_target != PageTarget::Internal(InternalPage::History)
            && !self.history_page_entries.is_empty()
        {
            self.history_page_entries.clear();
            self.history_page_entries.shrink_to_fit();
        }
        if *active_target != PageTarget::Internal(InternalPage::Downloads)
            && !self.downloads_history_cache.is_empty()
        {
            self.downloads_history_cache.clear();
            self.downloads_history_cache.shrink_to_fit();
        }
        if *active_target != PageTarget::Internal(InternalPage::Settings) {
            if !self.saved_accounts_cache.is_empty() {
                self.saved_accounts_cache.clear();
                self.saved_accounts_cache.shrink_to_fit();
            }
            if !self.imported_emails_cache.is_empty() {
                self.imported_emails_cache.clear();
                self.imported_emails_cache.shrink_to_fit();
            }
        }
    }

    fn refresh_browser_profiles_async(&self, announce: bool) {
        let tx = self.page_query_tx.clone();
        std::thread::spawn(move || {
            set_current_thread_below_normal();
            let profiles = discover_browser_profiles();
            let _ = tx.unbounded_send(PageQueryResult::ImportProfiles { profiles, announce });
        });
    }

    fn refresh_import_caches(&mut self) {
        self.refresh_import_caches_debounced(0);
    }

    fn refresh_import_caches_debounced(&mut self, debounce_ms: u64) {
        let Some(db_path) = self.storage.as_ref().map(|s| s.database_file.clone()) else {
            return;
        };
        self.import_query_seq = self.import_query_seq.wrapping_add(1);
        let seq = self.import_query_seq;
        let query = self.accounts_search.clone();
        let tx = self.page_query_tx.clone();

        std::thread::spawn(move || {
            set_current_thread_below_normal();
            if debounce_ms > 0 {
                std::thread::sleep(Duration::from_millis(debounce_ms));
            }
            let (emails, accounts) = VeloDatabase::open(&db_path)
                .map(|d| {
                    let emails = d.list_imported_emails().unwrap_or_default();
                    let accounts = d.search_saved_accounts(&query, 60).unwrap_or_default();
                    (emails, accounts)
                })
                .unwrap_or_default();
            let _ = tx.unbounded_send(PageQueryResult::ImportCaches {
                seq,
                emails,
                accounts,
            });
        });
    }

    fn refresh_history_page_cache(&mut self) {
        self.refresh_history_page_cache_debounced(0);
    }

    fn refresh_history_page_cache_debounced(&mut self, debounce_ms: u64) {
        let Some(db_path) = self.storage.as_ref().map(|s| s.database_file.clone()) else {
            return;
        };
        self.history_query_seq = self.history_query_seq.wrapping_add(1);
        let seq = self.history_query_seq;
        let query = self.history_search.clone();
        let since_unix = self.history_filter.since_unix();
        let sort_by_visits = self.history_filter.sort_by_visits();
        let tx = self.page_query_tx.clone();

        std::thread::spawn(move || {
            set_current_thread_below_normal();
            if debounce_ms > 0 {
                std::thread::sleep(Duration::from_millis(debounce_ms));
            }
            let entries = VeloDatabase::open(&db_path)
                .and_then(|d| d.query_history_filtered(&query, since_unix, sort_by_visits, 250))
                .unwrap_or_default();
            let _ = tx.unbounded_send(PageQueryResult::History { seq, entries });
        });
    }

    fn refresh_downloads_history_cache(&mut self) {
        self.refresh_downloads_history_cache_debounced(0);
    }

    fn refresh_downloads_history_cache_debounced(&mut self, debounce_ms: u64) {
        let Some(db_path) = self.storage.as_ref().map(|s| s.database_file.clone()) else {
            return;
        };
        self.downloads_query_seq = self.downloads_query_seq.wrapping_add(1);
        let seq = self.downloads_query_seq;
        let query = self.downloads_search.clone();
        let tx = self.page_query_tx.clone();

        std::thread::spawn(move || {
            set_current_thread_below_normal();
            if debounce_ms > 0 {
                std::thread::sleep(Duration::from_millis(debounce_ms));
            }
            let records = VeloDatabase::open(&db_path)
                .and_then(|d| d.search_downloads(&query, 150))
                .unwrap_or_default()
                .into_iter()
                .map(|rec| {
                    let exists = rec.file_path.exists();
                    (rec, exists)
                })
                .collect();
            let _ = tx.unbounded_send(PageQueryResult::Downloads { seq, records });
        });
    }

    fn open_or_focus_internal_page(&mut self, page: InternalPage) -> Task<Message> {
        self.menu_open = false;
        self.downloads_open = false;
        self.site_info_open = false;
        self.context_menu_tab = None;
        self.palette.close();
        match page {
            InternalPage::History => self.refresh_history_page_cache(),
            InternalPage::Downloads => self.refresh_downloads_history_cache(),
            InternalPage::NewTab | InternalPage::Bookmarks => self.refresh_newtab_caches(),
            InternalPage::Extensions | InternalPage::Settings | InternalPage::About => {}
        }

        if let Some(existing_idx) = self
            .tabs
            .iter()
            .position(|t| t.target == PageTarget::Internal(page))
        {
            self.activate_tab_index(existing_idx);
            Task::none()
        } else {
            self.open_new_tab(PageTarget::Internal(page))
        }
    }

    fn toggle_bookmark_active(&mut self) {
        if !self.active_tab().target.is_web() {
            return;
        }
        let url = self.active_tab().display_url().to_owned();
        let title = self.active_tab().title.clone();
        if let Some(db) = &self.db {
            let result = if self.active_url_bookmarked {
                db.remove_bookmark(&url)
            } else {
                db.add_bookmark(&url, &title)
            };
            if let Err(err) = result {
                warn!(?err, "Bookmark toggle failed");
            }
        }
        self.refresh_active_bookmark_flag();
        self.refresh_newtab_caches();
    }

    fn tab(&self, id: TabId) -> Option<&TabMeta> {
        self.tabs.iter().find(|t| t.id == id)
    }

    /// Whether a tab currently shows web content, rather than a page drawn by the browser
    /// (internal page, crash notice or load error).
    fn shows_web_content(&self, id: TabId) -> bool {
        self.tab(id)
            .is_some_and(|t| t.target.is_web() && !t.crashed)
            && !self.load_errors.contains_key(&id)
    }

    /// Opens the page of a web tab, or navigates it when `navigate` is set. If no engine
    /// can start, the tab shows an error page. Returns whether a new page was created.
    fn load_page(
        &mut self,
        tab_id: TabId,
        url: &str,
        bounds: ViewportBounds,
        navigate: bool,
    ) -> bool {
        let scheme = self.config.effective_web_color_scheme();
        let Some(pool) = &mut self.pool else {
            return false;
        };
        match pool.ensure_tab(tab_id, url, bounds, scheme, navigate) {
            Ok(created) => {
                if pool.native_page(tab_id).is_none() {
                    // velo-web reports its result; WebView2 draws its own error pages.
                    self.load_errors.remove(&tab_id);
                }
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.memory_state = TabMemoryState::Active;
                }
                created
            }
            Err(err) => {
                error!(?err, %url, "Failed to open web page");
                self.show_load_error(tab_id, url, Reason::WebView2Unavailable);
                false
            }
        }
    }

    /// Drops a tab's page and everything the browser remembers about it.
    fn unload_page(&mut self, tab_id: TabId) {
        self.load_errors.remove(&tab_id);
        if let Some(pool) = &mut self.pool {
            pool.discard(tab_id);
        }
    }

    fn show_load_error(&mut self, tab_id: TabId, url: &str, reason: Reason) {
        let error = LoadError {
            url: url.to_owned(),
            reason,
        };
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            if !tab.target.is_web() {
                return;
            }
            tab.set_target(PageTarget::Web(url.to_owned()));
            error.host().clone_into(&mut tab.title);
        } else if self.pool.as_ref().and_then(WebHost::glance_id) != Some(tab_id) {
            return;
        }
        self.load_errors.insert(tab_id, error);
        if tab_id == self.active_tab().id {
            self.anim.loading.finish(Instant::now());
            if !self.address_focused {
                url.clone_into(&mut self.address_input);
            }
        }
        self.sync_active_webview();
    }

    /// Loads the address of an error page again. The error stays until the page arrives.
    fn retry_failed_load(&mut self, tab_id: TabId) {
        let Some(url) = self.load_errors.get(&tab_id).map(|e| e.url.clone()) else {
            return;
        };
        if let Some(glance) = self
            .pool
            .as_ref()
            .filter(|p| p.glance_id() == Some(tab_id))
            .and_then(WebHost::glance_page)
        {
            glance.navigate(&url);
        } else if let Some(bounds) = self.current_viewport_bounds() {
            if tab_id == self.active_tab().id {
                self.anim.loading.start(Instant::now());
            }
            self.load_page(tab_id, &url, bounds, true);
            self.sync_active_webview();
        }
    }

    /// The velo-web page keyboard input belongs to, if any.
    fn focused_page(&self) -> Option<&web::NativeTab> {
        let pool = self.pool.as_ref()?;
        if self.palette.is_open || self.address_focused || self.active_ext_popup.is_some() {
            return None;
        }
        if self.glance.is_open() {
            return pool.glance_page();
        }
        let id = self.active_tab().id;
        pool.native_page(id).filter(|_| self.shows_web_content(id))
    }

    fn send_page_key(&self, key: &'static str) {
        if let Some(page) = self.focused_page() {
            page.key(key);
        }
    }

    /// Opens developer tools. velo-web has none, so its pages open their source instead.
    fn inspect_page(&mut self, tab_id: TabId) -> Task<Message> {
        match self.pool.as_ref().and_then(|p| p.page(tab_id)) {
            Some(web::Page::Native(_)) => self.update(Message::ViewTabSource(tab_id)),
            Some(page) => {
                if let Err(err) = page.open_devtools() {
                    warn!(?err, "open_devtools failed");
                }
                Task::none()
            }
            None => Task::none(),
        }
    }

    fn create_web_host(&self, hwnd: HWND) -> WebHost {
        let webview2_data = self
            .private_temp_dir
            .clone()
            .or_else(|| self.storage.as_ref().map(|p| p.webview2_data.clone()))
            .unwrap_or_else(std::env::temp_dir);
        let tx = self.event_tx.clone();
        let on_event = Arc::new(move |evt: TabEngineEvent| {
            let _ = tx.unbounded_send(evt);
        });
        let cookies = self
            .storage
            .as_ref()
            .filter(|_| !self.in_private)
            .and_then(|paths| {
                CookieJar::open_sqlite(&paths.root.join(COOKIES_FILE))
                    .inspect_err(|err| warn!(%err, "Cookies will not be saved"))
                    .ok()
            })
            .unwrap_or_else(CookieJar::in_memory);
        let pool = WebView2Pool::new(
            hwnd,
            webview2_data.clone(),
            true,
            self.config.effective_renderer_limit_for_hardware(
                self.hardware.total_ram_mb,
                self.hardware.logical_cores,
            ),
            self.eco_active(),
            self.in_private,
            Arc::clone(&self.adblock),
            Arc::clone(&on_event) as velo_engine::TabEventCallback,
        );
        WebHost::new(WebHostConfig {
            parent: hwnd,
            engine: launch_engine(),
            pool,
            adblock: Arc::clone(&self.adblock),
            cookies,
            download_dir: velo_win_platform::downloads_dir(),
            webview2_data,
            on_event,
        })
    }

    fn reload_active_web_tab(&mut self) {
        let id = self.active_tab().id;
        if self.load_errors.contains_key(&id) {
            self.retry_failed_load(id);
        } else if let Some(engine) = self.pool.as_ref().and_then(|p| p.page(id)) {
            self.anim.loading.start(Instant::now());
            if let Err(err) = engine.reload() {
                warn!(?err, "reload failed");
            }
        }
    }

    fn trim_memory_async(&self) -> Task<Message> {
        let wv_pid = self.webview_pid();
        Task::perform(
            async move {
                let (tx, rx) = oneshot::channel();
                std::thread::spawn(move || {
                    let trimmed = trim_working_set(wv_pid);
                    let snap = measure_browser_memory_tree(wv_pid);
                    info!(
                        trimmed_processes = trimmed,
                        app_ram_mb = snap.browser_megabytes(),
                        "Trimmed Windows Working Set off-thread"
                    );
                    let _ = tx.send(snap);
                });
                rx.await.unwrap_or_default()
            },
            Message::MemorySampled,
        )
    }

    fn on_maintenance_tick(&mut self) -> Task<Message> {
        let now = self.elapsed_secs();
        self.active_tab_mut().touch(now);

        let active_id = self.active_tab().id;
        let has_in_progress_dl = self
            .downloads
            .iter()
            .any(|d| d.status == DownloadStatus::InProgress);
        for tab in &mut self.tabs {
            tab.has_active_download = has_in_progress_dl && tab.id == active_id;
        }
        let effective_policy = self
            .config
            .effective_suspension_policy(self.hardware.is_low_spec);
        let visible_ids: Vec<TabId> = if let Some(split) = self.split_view {
            vec![split.primary, split.secondary]
        } else {
            vec![active_id]
        };
        let os_pressure = match self.memory.system_status.pressure {
            MemoryPressureLevel::Normal => MemoryPressure::Normal,
            MemoryPressureLevel::Moderate => MemoryPressure::Moderate,
            MemoryPressureLevel::Critical => MemoryPressure::Critical,
        };
        let actions = evaluate_dynamic_memory_pressure(
            &self.tabs,
            &visible_ids,
            now,
            effective_policy,
            os_pressure,
        );
        let mut freed_any = false;

        for action in actions {
            match action {
                SuspensionAction::SoftSuspend(tab_id) => {
                    self.apply_soft_suspend(tab_id);
                    freed_any = true;
                }
                SuspensionAction::Discard(tab_id) => {
                    self.apply_discard(tab_id);
                    freed_any = true;
                }
            }
        }

        // Smart Working-Set Trim: only trim when tabs were reclaimed OR OS RAM pressure is
        // Moderate/Critical (avoids page-fault thrashing during normal healthy usage!).
        if freed_any || os_pressure != MemoryPressure::Normal {
            self.trim_memory_async()
        } else if self.config.show_metrics_badge {
            sample_memory_async(self.webview_pid())
        } else {
            Task::none()
        }
    }

    fn apply_soft_suspend(&mut self, tab_id: TabId) {
        if let Some(pool) = &self.pool {
            match pool.soft_suspend(tab_id) {
                Ok(true) => {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.memory_state = TabMemoryState::SoftSleep;
                    }
                }
                Ok(false) => {}
                Err(err) => warn!(?err, tab = tab_id.raw(), "TrySuspend failed"),
            }
        }
    }

    fn apply_discard(&mut self, tab_id: TabId) {
        if let Some(pool) = &mut self.pool
            && pool.discard(tab_id)
            && let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id)
        {
            tab.memory_state = TabMemoryState::Discarded;
        }
    }

    fn suspend_all_inactive_tabs(&mut self) {
        let active_id = self.active_tab().id;
        let targets: Vec<TabId> = self
            .tabs
            .iter()
            .filter(|t| {
                t.id != active_id
                    && !t.pinned
                    && t.target.is_web()
                    && t.memory_state == TabMemoryState::Active
            })
            .map(|t| t.id)
            .collect();

        for id in targets {
            self.apply_soft_suspend(id);
        }
    }

    fn discard_all_inactive_tabs(&mut self) {
        let active_id = self.active_tab().id;
        let targets: Vec<TabId> = self
            .tabs
            .iter()
            .filter(|t| {
                t.id != active_id
                    && !t.pinned
                    && t.target.is_web()
                    && t.memory_state != TabMemoryState::Discarded
            })
            .map(|t| t.id)
            .collect();

        for id in targets {
            self.apply_discard(id);
        }
    }

    fn handle_download_update(&mut self, update: &DownloadUpdate) {
        let is_new = !self.downloads.iter().any(|d| d.id == update.download_id);
        let is_progress = update.status == DownloadStatus::InProgress;
        if !is_new && is_progress {
            let now = Instant::now();
            if now.duration_since(self.last_download_ui_emit).as_millis() < DOWNLOAD_UI_THROTTLE_MS
            {
                return;
            }
            self.last_download_ui_emit = now;
        } else {
            self.last_download_ui_emit = Instant::now();
        }

        let item_snapshot = if let Some(existing) = self
            .downloads
            .iter_mut()
            .find(|d| d.id == update.download_id)
        {
            existing.apply_update(update);
            existing.clone()
        } else {
            let item = DownloadItem::from_update(update);
            self.downloads.push(item.clone());
            item
        };

        if self.in_private {
            return;
        }

        let status_str = match item_snapshot.status {
            DownloadStatus::InProgress => "in_progress",
            DownloadStatus::Completed => "completed",
            DownloadStatus::Interrupted => "interrupted",
        };
        let bytes = item_snapshot
            .total_bytes
            .unwrap_or(item_snapshot.received_bytes);
        if let Some(writer) = &self.db_writer {
            writer.send(DbWriteOp::UpsertDownload {
                url: item_snapshot.url,
                filename: item_snapshot.filename,
                file_path: item_snapshot.file_path,
                total_bytes: bytes,
                status: status_str.to_owned(),
            });
        } else if let Some(db) = &self.db {
            let _ = db.upsert_download_record(
                &item_snapshot.url,
                &item_snapshot.filename,
                &item_snapshot.file_path,
                bytes,
                status_str,
            );
        }
        if self.active_tab().target == PageTarget::Internal(InternalPage::Downloads) {
            self.refresh_downloads_history_cache();
        }
    }

    fn handle_engine_event(&mut self, tab_event: TabEngineEvent) -> Task<Message> {
        let active_id = self.active_tab().id;
        match tab_event.event {
            EngineEvent::UrlChanged(url) => {
                let mut tab_title = url.clone();
                let mut changed = false;
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_event.tab_id)
                    && tab.target.is_web()
                {
                    changed = tab.display_url() != url;
                    if changed {
                        tab.target = PageTarget::Web(url.clone());
                    }
                    tab_title.clone_from(&tab.title);
                    if tab.id == active_id && !self.address_focused {
                        self.address_input.clone_from(&url);
                    }
                }
                if self.load_errors.remove(&tab_event.tab_id).is_some() {
                    self.sync_active_webview();
                }
                if changed {
                    self.apply_saved_site_zoom(tab_event.tab_id, &url);
                    if !self.in_private {
                        if let Some(writer) = &self.db_writer {
                            writer.send(DbWriteOp::RecordVisit {
                                url: url.clone(),
                                title: tab_title,
                            });
                        } else if let Some(db) = &self.db {
                            let _ = db.record_visit(&url, &tab_title);
                        }
                    }
                    self.refresh_active_bookmark_flag();
                    self.persist_session();
                }
            }
            EngineEvent::TitleChanged(title) => {
                if !title.trim().is_empty() {
                    let mut maybe_url = None;
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_event.tab_id)
                        && tab.target.is_web()
                        && tab.title != title
                    {
                        tab.title.clone_from(&title);
                        maybe_url = Some(tab.display_url().to_owned());
                    }
                    if let Some(url) = maybe_url
                        && !self.in_private
                    {
                        if let Some(writer) = &self.db_writer {
                            writer.send(DbWriteOp::UpdateHistoryTitle { url, title });
                        } else if let Some(db) = &self.db {
                            let _ = db.update_history_title(&url, &title);
                        }
                    }
                }
            }
            EngineEvent::LoadStarted => {
                if tab_event.tab_id == active_id {
                    self.anim.loading.start(Instant::now());
                }
            }
            EngineEvent::LoadFinished => {
                if tab_event.tab_id == active_id {
                    self.anim.loading.finish(Instant::now());
                }
            }
            EngineEvent::LoadFailed { url, kind, detail } => {
                warn!(%url, ?kind, %detail, "Page failed to load");
                self.show_load_error(tab_event.tab_id, &url, Reason::Network(kind));
            }
            EngineEvent::FullScreenChanged(is_fs) => {
                if tab_event.tab_id == active_id {
                    self.set_fullscreen(is_fs);
                }
            }
            EngineEvent::AudibleChanged(is_audible) => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_event.tab_id) {
                    tab.is_audible = is_audible;
                }
            }
            EngineEvent::ProcessFailed => {
                warn!(tab = tab_event.tab_id.raw(), "Page crashed; isolating tab");
                self.unload_page(tab_event.tab_id);
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_event.tab_id) {
                    tab.crashed = true;
                    tab.memory_state = TabMemoryState::Discarded;
                }
                if tab_event.tab_id == active_id {
                    self.anim.loading.reset();
                    self.sync_active_webview();
                }
            }
            EngineEvent::NewTabRequested { url, background } => {
                // Pages cannot open browser pages, and `about:blank` has nothing to load.
                let target = if is_internal_url(&url) {
                    PageTarget::Internal(InternalPage::NewTab)
                } else {
                    PageTarget::Web(url)
                };
                if background {
                    let now_secs = self.elapsed_secs();
                    let mut tab = TabMeta::from_target(target);
                    tab.workspace_id = self.active_workspace;
                    let new_id = tab.id;
                    tab.touch(now_secs);
                    self.tabs.push(tab);
                    self.anim.trigger_tab_enter(new_id, Instant::now());
                    self.sync_titlebar_hit_test();
                    self.persist_session();
                } else {
                    return self.open_new_tab(target);
                }
            }
            EngineEvent::GlanceRequested(url) => {
                self.open_glance_preview(&url);
            }
            EngineEvent::FindResult {
                active_match,
                total_matches,
            } => {
                if tab_event.tab_id == active_id {
                    self.find_active_match = active_match;
                    self.find_total_matches = total_matches;
                }
            }
            EngineEvent::AdBlocked => {
                self.adblock_ui_seq = self.adblock_ui_seq.wrapping_add(1);
            }
            EngineEvent::ExtensionLoaded {
                local_id,
                runtime_id,
                error,
            } => {
                if let Some(ext) = self.extensions.iter_mut().find(|e| e.id == local_id) {
                    if let Some(rid) = runtime_id {
                        ext.runtime_id = Some(rid);
                    }
                    ext.runtime_warning = error;
                    self.persist_extensions();
                }
            }
            EngineEvent::WebViewFocused => {
                if self.address_focused {
                    self.unfocus_address_bar();
                    self.address_input = self.active_tab().display_url().to_owned();
                }
                if let Some(mut split) = self.split_view
                    && split.focus_tab(tab_event.tab_id)
                {
                    self.split_view = Some(split);
                    if let Some(idx) = self.tabs.iter().position(|t| t.id == tab_event.tab_id) {
                        self.active_index = idx;
                        self.address_input = self.active_tab().display_url().to_owned();
                        self.refresh_active_bookmark_flag();
                    }
                }
                if self.menu_open
                    || self.downloads_open
                    || self.site_info_open
                    || self.incognito_popover_open
                    || self.extensions_popover_open
                    || self.context_menu_tab.is_some()
                {
                    self.menu_open = false;
                    self.downloads_open = false;
                    self.site_info_open = false;
                    self.incognito_popover_open = false;
                    self.extensions_popover_open = false;
                    self.context_menu_tab = None;
                    self.sync_titlebar_hit_test();
                    self.sync_active_webview();
                }
                // Typing now belongs to the page, not to the last used text field.
                return operation::focus(Id::new(BLUR_TARGET_ID));
            }
            EngineEvent::Download(update) => {
                self.handle_download_update(&update);
            }
            EngineEvent::DrmFallbackRequested {
                origin,
                url,
                key_system,
            } => {
                info!(%origin, %key_system, "Page needs DRM; moving the tab to WebView2");
                let tab_id = tab_event.tab_id;
                let scheme = self.config.effective_web_color_scheme();
                let bounds = self.current_viewport_bounds();
                if let (Some(pool), Some(bounds)) = (&mut self.pool, bounds) {
                    match pool.open_drm_fallback(tab_id, &origin, &url, &key_system, bounds, scheme)
                    {
                        Ok(()) => self.sync_active_webview(),
                        Err(err) => {
                            error!(?err, "DRM fallback failed");
                            self.show_load_error(tab_id, &url, Reason::WebView2Unavailable);
                        }
                    }
                }
            }
            // The preview has no toolbar of its own for shortcuts to act on.
            EngineEvent::Shortcut(_)
                if self.pool.as_ref().and_then(WebHost::glance_id) == Some(tab_event.tab_id) => {}
            EngineEvent::Shortcut(shortcut) => {
                let msg = match shortcut {
                    BrowserShortcut::FocusAddressBar => Message::FocusAddressBar,
                    BrowserShortcut::TogglePalette => Message::TogglePalette,
                    BrowserShortcut::NewTab => Message::NewTab,
                    BrowserShortcut::CloseTab => Message::CloseActiveTab,
                    BrowserShortcut::ReopenClosedTab => Message::ReopenClosedTab,
                    BrowserShortcut::NextTab => Message::NextTab,
                    BrowserShortcut::PrevTab => Message::PrevTab,
                    BrowserShortcut::JumpToTab(idx) => Message::JumpToTab(idx),
                    BrowserShortcut::JumpToLastTab => Message::JumpToLastTab,
                    BrowserShortcut::BookmarkPage => Message::ToggleBookmarkActive,
                    BrowserShortcut::OpenHistory => Message::OpenHistory,
                    BrowserShortcut::OpenBookmarks => Message::OpenBookmarksPage,
                    BrowserShortcut::OpenDownloads => Message::OpenDownloadsPage,
                    BrowserShortcut::OpenExtensions => Message::OpenExtensionsPage,
                    BrowserShortcut::OpenSettings => {
                        Message::NavigateCurrent(String::from("velo://settings"))
                    }
                    BrowserShortcut::ToggleSidebar => Message::ToggleSidebar,
                    BrowserShortcut::ToggleCompactMode => Message::ToggleCompactMode,
                    BrowserShortcut::ToggleBookmarksBar => Message::ToggleBookmarksBar,
                    BrowserShortcut::ToggleSplitView => Message::ToggleSplitView,
                    BrowserShortcut::SplitHorizontal => {
                        Message::SetSplitOrientation(SplitOrientation::Vertical)
                    }
                    BrowserShortcut::SplitVertical => {
                        Message::SetSplitOrientation(SplitOrientation::Horizontal)
                    }
                    BrowserShortcut::FindInPage => Message::OpenFindBar,
                    BrowserShortcut::TabSearch => Message::OpenTabSearch,
                    BrowserShortcut::NewPrivateWindow => Message::NewPrivateWindow,
                    BrowserShortcut::SwitchWorkspace(idx) => Message::SwitchWorkspaceIndex(idx),
                    BrowserShortcut::ToggleFullscreen => Message::ToggleFullscreen,
                    BrowserShortcut::GoBack => Message::GoBack,
                    BrowserShortcut::GoForward => Message::GoForward,
                    BrowserShortcut::GoHome => Message::GoHome,
                    BrowserShortcut::Reload => Message::Reload,
                    BrowserShortcut::HardReload => Message::HardReload,
                    BrowserShortcut::ZoomIn => Message::ZoomIn,
                    BrowserShortcut::ZoomOut => Message::ZoomOut,
                    BrowserShortcut::ZoomReset => Message::ZoomReset,
                    BrowserShortcut::OpenDevTools => Message::OpenDevTools,
                    BrowserShortcut::ViewPageSource => Message::ViewPageSource,
                    BrowserShortcut::QuitApp => Message::Close,
                };
                return self.update(msg);
            }
        }
        Task::none()
    }

    fn open_new_tab(&mut self, target: PageTarget) -> Task<Message> {
        let now_secs = self.elapsed_secs();
        self.palette.close();
        self.downloads_open = false;
        self.menu_open = false;
        self.site_info_open = false;
        self.context_menu_tab = None;
        self.unfocus_address_bar();

        let mut tab = TabMeta::from_target(target);
        tab.workspace_id = self.active_workspace;
        let new_id = tab.id;
        tab.touch(now_secs);
        self.tabs.push(tab);
        self.anim.trigger_tab_enter(new_id, Instant::now());

        let new_idx = self.tabs.len() - 1;
        self.activate_tab_index(new_idx);
        self.sync_titlebar_hit_test();
        self.persist_session();

        if self.active_tab().target == PageTarget::Internal(InternalPage::NewTab) {
            self.newtab_query.clear();
            self.refresh_newtab_caches();
            if let Some(hwnd) = self.hwnd {
                focus_window(hwnd);
            }
            return operation::focus(Id::new(NEWTAB_INPUT_ID));
        }

        Task::none()
    }

    fn close_tab(&mut self, tab_id: TabId) -> Task<Message> {
        let Some(pos) = self.tabs.iter().position(|t| t.id == tab_id) else {
            return Task::none();
        };

        if self.hovered_tab_id == Some(tab_id) {
            self.hovered_tab_id = None;
        }
        if self.context_menu_tab == Some(tab_id) {
            self.context_menu_tab = None;
        }
        if let Some(split) = self.split_view
            && split.contains(tab_id)
        {
            self.split_view = None;
            *self.secondary_surface.borrow_mut() = None;
            *self.split_layout_shared.borrow_mut() = None;
        }

        self.unload_page(tab_id);

        let mut closed = self.tabs[pos].clone();
        closed.memory_state = TabMemoryState::Discarded;
        closed.pinned = false;
        closed.essential = false;
        if closed.target != PageTarget::Internal(InternalPage::NewTab) {
            self.closed_stack.push_tab(closed);
        }

        if self.tabs.len() == 1 {
            let now = self.elapsed_secs();
            let mut fresh = TabMeta::new_tab();
            fresh.workspace_id = self.active_workspace;
            fresh.touch(now);
            self.tabs[0] = fresh;
            self.active_index = 0;
            self.prune_empty_groups();
            self.newtab_query.clear();
            self.unfocus_address_bar();
            self.anim.loading.reset();
            self.address_input = self.active_tab().display_url().to_owned();
            self.refresh_active_bookmark_flag();
            self.refresh_newtab_caches();
            self.sync_active_webview();
            self.sync_titlebar_hit_test();
            self.persist_session();
            if let Some(hwnd) = self.hwnd {
                focus_window(hwnd);
            }
            return operation::focus(Id::new(NEWTAB_INPUT_ID));
        }

        let was_active = pos == self.active_index;
        let removed_tab = self.tabs.remove(pos);
        self.prune_empty_groups();
        self.anim
            .trigger_tab_close(removed_tab, pos, Instant::now());
        if self.active_index >= self.tabs.len() {
            self.active_index = self.tabs.len() - 1;
        } else if pos < self.active_index {
            self.active_index -= 1;
        }

        if was_active {
            self.activate_tab_index(self.active_index);
        }
        self.sync_titlebar_hit_test();
        self.persist_session();
        Task::none()
    }

    fn reopen_last_closed_tab(&mut self) -> Task<Message> {
        let Some(entry) = self.closed_stack.pop() else {
            return Task::none();
        };

        self.palette.close();
        self.downloads_open = false;
        self.menu_open = false;
        self.site_info_open = false;
        self.context_menu_tab = None;
        self.unfocus_address_bar();
        let now = self.elapsed_secs();

        match entry {
            ClosedEntry::Tab(mut restored) => {
                restored.id = TabId::next();
                restored.memory_state = TabMemoryState::Discarded;
                restored.workspace_id = self.active_workspace;
                restored.touch(now);
                let new_id = restored.id;
                self.tabs.push(restored);
                self.anim.trigger_tab_enter(new_id, Instant::now());
            }
            ClosedEntry::Group { mut group, tabs } => {
                group.workspace_id = self.active_workspace;
                let gid = group.id;
                if !self.groups.iter().any(|g| g.id == gid) {
                    self.groups.push(group);
                }
                for mut restored in tabs {
                    restored.id = TabId::next();
                    restored.memory_state = TabMemoryState::Discarded;
                    restored.workspace_id = self.active_workspace;
                    restored.group_id = Some(gid);
                    restored.touch(now);
                    let new_id = restored.id;
                    self.tabs.push(restored);
                    self.anim.trigger_tab_enter(new_id, Instant::now());
                }
                self.persist_workspace_meta();
            }
        }

        let idx = self.tabs.len() - 1;
        self.activate_tab_index(idx);
        self.sync_titlebar_hit_test();
        self.persist_session();
        Task::none()
    }

    fn toggle_pin_active_tab(&mut self) {
        let active_id = self.active_tab().id;
        {
            let tab = self.active_tab_mut();
            tab.pinned = !tab.pinned;
        }

        if let Some(pos) = self.tabs.iter().position(|t| t.id == active_id) {
            let tab = self.tabs.remove(pos);
            let insert_at = self.tabs.iter().take_while(|t| t.pinned).count();
            self.tabs.insert(insert_at, tab);
            self.active_index = insert_at;
        }

        self.sync_titlebar_hit_test();
        self.persist_session();
    }

    fn activate_tab_index(&mut self, idx: usize) {
        let now = self.elapsed_secs();
        self.active_index = idx.min(self.tabs.len().saturating_sub(1));
        self.palette.close();
        self.downloads_open = false;
        self.menu_open = false;
        self.site_info_open = false;
        self.context_menu_tab = None;
        self.unfocus_address_bar();
        self.anim.loading.reset();
        self.active_tab_mut().touch(now);
        self.address_input = self.active_tab().display_url().to_owned();
        self.refresh_active_bookmark_flag();

        let tab_id = self.active_tab().id;
        if let Some(mut split) = self.split_view {
            if split.focus_tab(tab_id) {
                self.split_view = Some(split);
            } else {
                self.split_view = None;
                *self.secondary_surface.borrow_mut() = None;
                *self.split_layout_shared.borrow_mut() = None;
            }
        }
        self.anim.trigger_tab_activate(tab_id, Instant::now());
        let target = self.active_tab().target.clone();
        self.evict_inactive_page_caches(&target);

        match target {
            PageTarget::Web(url) => {
                if let Some(bounds) = self.current_viewport_bounds()
                    && self.load_page(tab_id, &url, bounds, false)
                {
                    self.anim.loading.start(Instant::now());
                    if self.active_tab().is_muted
                        && let Some(page) = self.pool.as_ref().and_then(|p| p.page(tab_id))
                    {
                        page.set_muted(true);
                    }
                }
            }
            PageTarget::Internal(page) => {
                match page {
                    InternalPage::NewTab | InternalPage::Bookmarks => self.refresh_newtab_caches(),
                    InternalPage::History => self.refresh_history_page_cache(),
                    InternalPage::Downloads => self.refresh_downloads_history_cache(),
                    InternalPage::Settings => {
                        if self.settings_section == SettingsSection::Import {
                            if self.detected_profiles.is_empty() {
                                self.refresh_browser_profiles_async(false);
                            }
                            self.refresh_import_caches();
                        }
                    }
                    InternalPage::Extensions | InternalPage::About => {}
                }
                if let Some(hwnd) = self.hwnd {
                    focus_window(hwnd);
                }
            }
        }

        self.sync_active_webview();
        self.persist_session();
    }

    fn navigate_active_tab(&mut self, target: PageTarget) -> Task<Message> {
        let now = self.elapsed_secs();
        self.palette.close();
        self.downloads_open = false;
        self.menu_open = false;
        self.unfocus_address_bar();
        let tab_id = self.active_tab().id;
        self.active_tab_mut().set_target(target.clone());
        self.active_tab_mut().touch(now);
        self.address_input = self.active_tab().display_url().to_owned();
        self.refresh_active_bookmark_flag();
        self.evict_inactive_page_caches(&target);

        match target {
            PageTarget::Web(url) => {
                self.anim.loading.start(Instant::now());
                self.load_errors.remove(&tab_id);
                if let Some(bounds) = self.current_viewport_bounds() {
                    self.load_page(tab_id, &url, bounds, true);
                }
                self.sync_active_webview();
                self.persist_session();
                operation::focus(Id::new(BLUR_TARGET_ID))
            }
            PageTarget::Internal(page) => {
                self.anim.loading.reset();
                self.unload_page(tab_id);
                self.active_tab_mut().memory_state = TabMemoryState::Discarded;
                self.sync_active_webview();
                self.persist_session();

                if let Some(hwnd) = self.hwnd {
                    focus_window(hwnd);
                }
                let focus_task = match page {
                    InternalPage::NewTab => {
                        self.newtab_query.clear();
                        self.refresh_newtab_caches();
                        operation::focus(Id::new(NEWTAB_INPUT_ID))
                    }
                    InternalPage::Bookmarks => {
                        self.refresh_newtab_caches();
                        operation::focus(Id::new(BLUR_TARGET_ID))
                    }
                    InternalPage::History => {
                        self.refresh_history_page_cache();
                        operation::focus(Id::new(BLUR_TARGET_ID))
                    }
                    InternalPage::Downloads => {
                        self.refresh_downloads_history_cache();
                        operation::focus(Id::new(BLUR_TARGET_ID))
                    }
                    InternalPage::Settings => {
                        if self.settings_section == SettingsSection::Import {
                            if self.detected_profiles.is_empty() {
                                self.refresh_browser_profiles_async(false);
                            }
                            self.refresh_import_caches();
                        }
                        operation::focus(Id::new(BLUR_TARGET_ID))
                    }
                    InternalPage::Extensions | InternalPage::About => {
                        operation::focus(Id::new(BLUR_TARGET_ID))
                    }
                };
                Task::batch([focus_task, self.trim_memory_async()])
            }
        }
    }

    fn toggle_palette(&mut self) -> Task<Message> {
        self.downloads_open = false;
        self.menu_open = false;
        self.site_info_open = false;
        self.context_menu_tab = None;
        self.unfocus_address_bar();
        if self.palette.is_open {
            self.palette.close();
            self.anim.close_palette(Instant::now());
            self.sync_active_webview();
            Task::none()
        } else {
            self.palette.open();
            self.anim.open_palette(Instant::now());
            self.sync_active_webview();
            if let Some(hwnd) = self.hwnd {
                focus_window(hwnd);
            }
            Task::batch([
                operation::focus(Id::new(PALETTE_INPUT_ID)),
                self.schedule_async_palette_history_search(),
            ])
        }
    }

    fn execute_palette_index(&mut self, index: usize) -> Task<Message> {
        let items = self.current_palette_items();
        let Some(item) = items.get(index).cloned() else {
            self.palette.close();
            self.sync_active_webview();
            return Task::none();
        };

        self.palette.close();

        match item {
            PaletteItem::Navigate { target, .. } => self.navigate_active_tab(target),
            PaletteItem::BookmarkHit { url, .. } | PaletteItem::HistoryHit { url, .. } => {
                self.navigate_active_tab(PageTarget::Web(url))
            }
            PaletteItem::SwitchTab { tab_id, .. } => {
                if let Some(pos) = self.tabs.iter().position(|t| t.id == tab_id) {
                    self.activate_tab_index(pos);
                }
                Task::none()
            }
            PaletteItem::SwitchWorkspace { workspace_id, .. } => {
                self.switch_to_workspace(workspace_id);
                Task::none()
            }
            PaletteItem::Command(cmd) => self.execute_command(cmd),
        }
    }

    fn execute_command(&mut self, cmd: PaletteCommand) -> Task<Message> {
        match cmd {
            PaletteCommand::TrimMemoryNow => {
                self.sync_active_webview();
                self.trim_memory_async()
            }
            PaletteCommand::SuspendInactiveTabs => {
                self.suspend_all_inactive_tabs();
                self.sync_active_webview();
                self.trim_memory_async()
            }
            PaletteCommand::DiscardInactiveTabs => {
                self.discard_all_inactive_tabs();
                self.sync_active_webview();
                self.trim_memory_async()
            }
            PaletteCommand::ToggleAdblockGlobal => {
                self.config.adblock_enabled = !self.config.adblock_enabled;
                self.adblock.set_enabled(self.config.adblock_enabled);
                self.persist_config();
                self.sync_active_webview();
                Task::none()
            }
            PaletteCommand::ToggleAdblockSite => {
                let url = self.active_tab().display_url().to_owned();
                if self.active_tab().target.is_web()
                    && self.adblock.toggle_site_allowlist(&url).is_some()
                {
                    self.sync_adblock_allowlist_persistence();
                    self.reload_active_web_tab();
                }
                self.sync_active_webview();
                Task::none()
            }
            PaletteCommand::BookmarkCurrentPage => {
                self.toggle_bookmark_active();
                self.sync_active_webview();
                Task::none()
            }
            PaletteCommand::OpenBookmarks => {
                self.open_or_focus_internal_page(InternalPage::Bookmarks)
            }
            PaletteCommand::ToggleBookmarksBar => {
                self.config.show_bookmarks_bar = !self.config.show_bookmarks_bar;
                self.persist_config();
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
                Task::none()
            }
            PaletteCommand::ToggleCompactMode => {
                self.config.compact_mode = !self.config.compact_mode;
                self.compact_revealed = false;
                self.persist_config();
                self.sync_titlebar_hit_test();
                self.sync_active_webview();
                Task::none()
            }
            PaletteCommand::ToggleSplitView => {
                if self.split_view.is_some() {
                    self.close_split_view();
                } else {
                    self.open_split_view_with(None, SplitOrientation::Horizontal);
                }
                Task::none()
            }
            PaletteCommand::NewPrivateWindow => self.update(Message::NewPrivateWindow),
            PaletteCommand::OpenDownloads => {
                self.open_or_focus_internal_page(InternalPage::Downloads)
            }
            PaletteCommand::OpenExtensions => {
                self.open_or_focus_internal_page(InternalPage::Extensions)
            }
            PaletteCommand::OpenDevTools => self.update(Message::OpenDevTools),
            PaletteCommand::ViewPageSource => self.update(Message::ViewPageSource),
            PaletteCommand::TogglePinCurrentTab => {
                self.toggle_pin_active_tab();
                self.sync_active_webview();
                Task::none()
            }
            PaletteCommand::ReopenClosedTab => self.reopen_last_closed_tab(),
            PaletteCommand::ToggleRamBadge => {
                self.config.show_metrics_badge = !self.config.show_metrics_badge;
                self.persist_config();
                self.sync_active_webview();
                Task::none()
            }
            PaletteCommand::ToggleLayoutMode => {
                let next = match self.config.layout {
                    LayoutMode::ZenSidebar => LayoutMode::ClassicTop,
                    LayoutMode::ClassicTop => LayoutMode::ZenSidebar,
                };
                self.set_layout_mode(next);
                Task::none()
            }
            PaletteCommand::ToggleTheme => {
                let next = match self.config.theme {
                    ThemeMode::Dark => ThemeMode::Light,
                    ThemeMode::Light => ThemeMode::Dark,
                };
                self.apply_theme(next);
                self.persist_config();
                self.sync_active_webview();
                Task::none()
            }
            PaletteCommand::ClearHistory => {
                if let Some(db) = &self.db {
                    let _ = db.clear_history();
                }
                self.top_sites_cache.clear();
                self.palette_history.clear();
                self.sync_active_webview();
                Task::none()
            }
            PaletteCommand::NewTab => self.open_new_tab(PageTarget::Internal(InternalPage::NewTab)),
            PaletteCommand::ImportFromChrome => {
                self.settings_section = SettingsSection::Import;
                self.emails_visible_limit = EMAILS_PAGE_CHUNK;
                self.accounts_visible_limit = ACCOUNTS_PAGE_CHUNK;
                self.refresh_browser_profiles_async(false);
                self.refresh_import_caches();
                self.navigate_active_tab(PageTarget::Internal(InternalPage::Settings))
            }
            PaletteCommand::OpenSettings => {
                self.navigate_active_tab(PageTarget::Internal(InternalPage::Settings))
            }
            PaletteCommand::OpenAbout => {
                self.navigate_active_tab(PageTarget::Internal(InternalPage::About))
            }
            PaletteCommand::CloseCurrentTab => {
                let id = self.active_tab().id;
                self.close_tab(id)
            }
            PaletteCommand::ReloadPage => {
                self.sync_active_webview();
                self.reload_active_web_tab();
                Task::none()
            }
        }
    }

    fn apply_theme(&mut self, mode: ThemeMode) {
        self.config.theme = mode;
        let is_dark = mode == ThemeMode::Dark;

        if let Some(hwnd) = self.hwnd
            && let Err(err) = set_dwm_theme(hwnd, is_dark, self.eco_active())
        {
            warn!(?err, "Failed to update Win32 DWM theme live");
        }

        if let Some(pool) = &self.pool {
            pool.set_color_scheme_all(self.config.effective_web_color_scheme());
        }
    }

    fn sync_active_webview(&mut self) {
        self.sync_titlebar_hit_test();
        if self.active_ext_popup.is_some() && !self.palette.is_open {
            if let Some(bounds) = self.current_viewport_bounds()
                && let Some(ctrl) = self.ext_popup_surface.borrow().as_ref()
            {
                ctrl.set_rect(rect_of(bounds));
            }
            return;
        }
        if self.glance.is_open() && !self.palette.is_open {
            if let (Some(pool), Some(bounds)) = (&self.pool, self.current_viewport_bounds()) {
                pool.show_glance(self.glance_error().is_none().then_some(bounds));
                if let Some(ctrl) = self.glance_surface.borrow().as_ref() {
                    ctrl.set_rect(rect_of(bounds));
                }
            }
            return;
        }

        if let Some(split) = self.split_view
            && !self.palette.is_open
        {
            if let (Some(pool), Some(bounds)) = (&self.pool, self.current_viewport_bounds()) {
                let (p_bounds, s_bounds) =
                    split_bounds_pair(bounds, split.orientation, split.ratio);
                let pane = |id, bounds| self.shows_web_content(id).then_some((id, bounds));
                let (p_ctrl, s_ctrl) = pool.show_split(
                    pane(split.primary, p_bounds),
                    pane(split.secondary, s_bounds),
                );
                *self.active_surface.borrow_mut() = p_ctrl;
                *self.secondary_surface.borrow_mut() = s_ctrl;
                *self.split_layout_shared.borrow_mut() = Some((split.orientation, split.ratio));
                return;
            }
        } else {
            *self.secondary_surface.borrow_mut() = None;
            *self.split_layout_shared.borrow_mut() = None;
        }

        // Web content stays visible while docked side panels are open. It is hidden for the
        // centered `Ctrl+K` Command Palette and for pages the browser draws itself.
        let active_id = self.active_tab().id;
        let show_web = !self.palette.is_open && self.shows_web_content(active_id);

        if !show_web {
            if let Some(pool) = &self.pool {
                pool.hide_all();
            }
            *self.active_surface.borrow_mut() = None;
            return;
        }

        if let (Some(pool), Some(bounds)) = (&self.pool, self.current_viewport_bounds()) {
            let controller = pool.show_only(active_id, bounds);
            if controller.is_some() {
                self.active_tab_mut().memory_state = TabMemoryState::Active;
            }
            *self.active_surface.borrow_mut() = controller;
        }
    }

    fn sync_titlebar_hit_test(&self) {
        web::set_edge_policy(EdgePolicy {
            fullscreen: self.is_fullscreen,
            compact_chrome_hidden: self.is_compact_chrome_hidden(),
        });
        update_titlebar_metrics(self.current_metrics());
    }

    fn attach_native_window_and_pool(&mut self, raw_hwnd: u64) {
        if self.hwnd.is_some() {
            return;
        }

        let hwnd = HWND(raw_hwnd as usize as *mut c_void);
        self.hwnd = Some(hwnd);

        let eco = self.eco_active();
        let dwm_theme = if self.in_private {
            DwmThemeConfig::geist_dark()
        } else {
            match self.config.theme {
                ThemeMode::Dark => DwmThemeConfig::geist_dark(),
                ThemeMode::Light => DwmThemeConfig::geist_light(),
            }
        }
        .with_eco_mode(eco);
        if let Err(err) = apply_dwm_styling(hwnd, dwm_theme) {
            error!(?err, "DWM styling failed");
        }

        if let Some(wb) = self.config.window_bounds {
            restore_window_bounds(hwnd, wb.x, wb.y, wb.width, wb.height, wb.maximized);
        }

        let metrics = self.current_metrics();
        if let Err(err) = install_frameless_subclass(hwnd, metrics, None) {
            error!(?err, "Failed to install Win32 frameless subclass");
        }

        let resize_ctrl = Rc::clone(&self.active_surface);
        let resize_sec = Rc::clone(&self.secondary_surface);
        let resize_glance = Rc::clone(&self.glance_surface);
        let resize_ext = Rc::clone(&self.ext_popup_surface);
        let resize_split = Rc::clone(&self.split_layout_shared);
        set_resize_callback(Box::new(move |new_geom| {
            let rect = new_geom.viewport_rect();
            if let Some(ctrl) = resize_ext.borrow().as_ref() {
                ctrl.set_rect(rect);
                return;
            }
            if let Some(ctrl) = resize_glance.borrow().as_ref() {
                ctrl.set_rect(rect);
                return;
            }
            if let Some((orient, ratio)) = *resize_split.borrow() {
                let (p_rect, s_rect) = compute_split_rects(rect, orient, ratio);
                if let Some(ctrl) = resize_ctrl.borrow().as_ref() {
                    ctrl.set_rect(p_rect);
                }
                if let Some(ctrl) = resize_sec.borrow().as_ref() {
                    ctrl.set_rect(s_rect);
                }
            } else if let Some(ctrl) = resize_ctrl.borrow().as_ref() {
                ctrl.set_rect(rect);
            }
        }));

        let move_ctrl = Rc::clone(&self.active_surface);
        let move_sec = Rc::clone(&self.secondary_surface);
        let move_glance = Rc::clone(&self.glance_surface);
        let move_ext = Rc::clone(&self.ext_popup_surface);
        set_move_callback(Box::new(move || {
            if let Some(ctrl) = move_ext.borrow().as_ref() {
                ctrl.parent_moved();
            }
            if let Some(ctrl) = move_glance.borrow().as_ref() {
                ctrl.parent_moved();
            }
            if let Some(ctrl) = move_ctrl.borrow().as_ref() {
                ctrl.parent_moved();
            }
            if let Some(ctrl) = move_sec.borrow().as_ref() {
                ctrl.parent_moved();
            }
        }));

        let edge_tx = self.edge_hover_tx.clone();
        set_edge_hover_callback(Box::new(move |hovered| {
            let _ = edge_tx.unbounded_send(hovered);
        }));

        let mut pool = self.create_web_host(hwnd);
        let startup_exts: Vec<(String, PathBuf)> =
            filter_extensions_for_mode(&self.extensions, self.in_private)
                .into_iter()
                .filter(|e| e.install_dir.is_dir())
                .map(|e| (e.id.clone(), e.install_dir.clone()))
                .collect();
        pool.set_startup_extensions(startup_exts);
        self.pool = Some(pool);

        info!(
            layout = ?self.config.layout,
            restored_tabs = self.tabs.len(),
            engine = ?launch_engine(),
            "Initialized Velo window; web engines start with the first web page"
        );

        let cli_multi_launch = LAUNCH_OPTIONS
            .get()
            .is_some_and(|o| o.initial_urls.len() > 1);
        if let Some(bounds) = self.current_viewport_bounds() {
            if cli_multi_launch {
                // When multiple URLs are explicitly passed on the CLI (e.g. multi-tab load or
                // benchmarks), load every tab so peak memory and real suspend / discard
                // reclamation are genuinely exercised.
                let active_idx = self.active_index;
                let targets: Vec<(usize, TabId, String)> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter_map(|(i, t)| match &t.target {
                        PageTarget::Web(url) => Some((i, t.id, url.clone())),
                        PageTarget::Internal(_) => None,
                    })
                    .collect();
                for (idx, tid, url) in targets {
                    let visible = idx == active_idx;
                    if visible {
                        self.anim.loading.start(Instant::now());
                    }
                    self.load_page(tid, &url, bounds, visible);
                }
                self.sync_active_webview();
            } else if let PageTarget::Web(url) = self.active_tab().target.clone() {
                let active_id = self.active_tab().id;
                self.anim.loading.start(Instant::now());
                self.load_page(active_id, &url, bounds, false);
                self.sync_active_webview();
            }
        }
    }
}

fn sample_memory_async(wv_pid: Option<u32>) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                set_current_thread_below_normal();
                let _ = tx.send(measure_browser_memory_tree(wv_pid));
            });
            rx.await.unwrap_or_default()
        },
        Message::MemorySampled,
    )
}

fn check_updates_async(
    manual: bool,
    initial_delay: Duration,
    etag: Option<String>,
) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                set_current_thread_below_normal();
                if !initial_delay.is_zero() {
                    std::thread::sleep(initial_delay);
                }
                let current_version = env!("CARGO_PKG_VERSION");
                let repo_url = env!("CARGO_PKG_REPOSITORY");
                let (outcome, new_etag) = match parse_github_owner_repo(repo_url) {
                    Some((owner, repo)) => {
                        let path = format!("/repos/{owner}/{repo}/releases/latest");
                        let ua = format!("Velo/{current_version}");
                        match https_get_json_with_etag(
                            "api.github.com",
                            &path,
                            &ua,
                            etag.as_deref(),
                            UPDATE_HTTP_TIMEOUT_MS,
                        ) {
                            Ok((status, body, resp_etag)) => (
                                parse_github_release_response(status, &body, current_version),
                                resp_etag,
                            ),
                            Err(err) => (UpdateCheckOutcome::Failed(err), None),
                        }
                    }
                    None => (
                        UpdateCheckOutcome::Failed(String::from(
                            "Invalid repository URL in Cargo.toml",
                        )),
                        None,
                    ),
                };
                let _ = tx.send((outcome, new_etag));
            });
            let (outcome, etag) = rx
                .await
                .unwrap_or_else(|_| (UpdateCheckOutcome::Failed(String::from("Cancelled")), None));
            (manual, outcome, etag)
        },
        |(manual, outcome, etag)| Message::UpdateCheckCompleted {
            manual,
            outcome,
            etag,
        },
    )
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn map_iced_key_event(key: &Key, modifiers: Modifiers) -> Option<Message> {
    if let Key::Named(named) = key {
        return match named {
            Named::Escape => Some(Message::EscapePressed),
            Named::F11 if !modifiers.control() && !modifiers.alt() => {
                Some(Message::ToggleFullscreen)
            }
            Named::F12 if !modifiers.control() && !modifiers.alt() && !modifiers.shift() => {
                Some(Message::OpenDevTools)
            }
            Named::F6 if !modifiers.control() && !modifiers.alt() && !modifiers.shift() => {
                Some(Message::FocusAddressBar)
            }
            Named::F4 if modifiers.control() && !modifiers.alt() && !modifiers.shift() => {
                Some(Message::CloseActiveTab)
            }
            Named::F5 if !modifiers.alt() => {
                if modifiers.control() || modifiers.shift() {
                    Some(Message::HardReload)
                } else {
                    Some(Message::Reload)
                }
            }
            Named::ArrowLeft if modifiers.alt() && !modifiers.control() => Some(Message::GoBack),
            Named::ArrowRight if modifiers.alt() && !modifiers.control() => {
                Some(Message::GoForward)
            }
            Named::Home if modifiers.alt() && !modifiers.control() => Some(Message::GoHome),
            Named::Tab if modifiers.control() && modifiers.shift() && !modifiers.alt() => {
                Some(Message::PrevTab)
            }
            Named::Tab if modifiers.control() && !modifiers.shift() && !modifiers.alt() => {
                Some(Message::NextTab)
            }
            Named::PageDown if modifiers.control() && !modifiers.alt() => Some(Message::NextTab),
            Named::PageUp if modifiers.control() && !modifiers.alt() => Some(Message::PrevTab),
            Named::ArrowUp => Some(Message::PaletteMoveUp),
            Named::ArrowDown => Some(Message::PaletteMoveDown),
            _ => None,
        };
    }

    if modifiers.alt()
        && !modifiers.control()
        && !modifiers.shift()
        && let Key::Character(ch) = key
    {
        return match ch.as_str().to_ascii_lowercase().as_str() {
            "d" => Some(Message::FocusAddressBar),
            "c" => Some(Message::ToggleCompactMode),
            "1" => Some(Message::SwitchWorkspaceIndex(0)),
            "2" => Some(Message::SwitchWorkspaceIndex(1)),
            "3" => Some(Message::SwitchWorkspaceIndex(2)),
            "4" => Some(Message::SwitchWorkspaceIndex(3)),
            "5" => Some(Message::SwitchWorkspaceIndex(4)),
            "6" => Some(Message::SwitchWorkspaceIndex(5)),
            "7" => Some(Message::SwitchWorkspaceIndex(6)),
            "8" => Some(Message::SwitchWorkspaceIndex(7)),
            _ => None,
        };
    }

    if modifiers.control()
        && modifiers.alt()
        && !modifiers.shift()
        && let Key::Character(ch) = key
    {
        return match ch.as_str().to_ascii_lowercase().as_str() {
            "s" => Some(Message::ToggleSplitView),
            "h" => Some(Message::SetSplitOrientation(SplitOrientation::Vertical)),
            "v" => Some(Message::SetSplitOrientation(SplitOrientation::Horizontal)),
            _ => None,
        };
    }

    if modifiers.control()
        && modifiers.shift()
        && !modifiers.alt()
        && let Key::Character(ch) = key
    {
        return match ch.as_str().to_ascii_lowercase().as_str() {
            "t" => Some(Message::ReopenClosedTab),
            "r" => Some(Message::HardReload),
            "i" | "j" | "c" => Some(Message::OpenDevTools),
            "o" => Some(Message::OpenBookmarksPage),
            "a" => Some(Message::OpenTabSearch),
            "b" => Some(Message::ToggleBookmarksBar),
            "n" => Some(Message::NewPrivateWindow),
            "e" => Some(Message::OpenExtensionsPage),
            "q" => Some(Message::Close),
            _ => None,
        };
    }

    if modifiers.control()
        && !modifiers.alt()
        && !modifiers.shift()
        && let Key::Character(ch) = key
    {
        return match ch.as_str().to_ascii_lowercase().as_str() {
            "l" => Some(Message::FocusAddressBar),
            "k" | "e" => Some(Message::TogglePalette),
            "f" => Some(Message::OpenFindBar),
            "b" => Some(Message::ToggleSidebar),
            "t" => Some(Message::NewTab),
            "w" => Some(Message::CloseActiveTab),
            "r" => Some(Message::Reload),
            "d" => Some(Message::ToggleBookmarkActive),
            "h" => Some(Message::OpenHistory),
            "j" => Some(Message::OpenDownloadsPage),
            "u" => Some(Message::ViewPageSource),
            "," => Some(Message::NavigateCurrent(String::from("velo://settings"))),
            "+" | "=" => Some(Message::ZoomIn),
            "-" | "_" => Some(Message::ZoomOut),
            "0" => Some(Message::ZoomReset),
            "1" => Some(Message::JumpToTab(0)),
            "2" => Some(Message::JumpToTab(1)),
            "3" => Some(Message::JumpToTab(2)),
            "4" => Some(Message::JumpToTab(3)),
            "5" => Some(Message::JumpToTab(4)),
            "6" => Some(Message::JumpToTab(5)),
            "7" => Some(Message::JumpToTab(6)),
            "8" => Some(Message::JumpToTab(7)),
            "9" => Some(Message::JumpToLastTab),
            _ => None,
        };
    }

    None
}

/// Input for the focused page: keys the browser itself has no use for.
fn page_key_event(key: &Key, modifiers: Modifiers, input: Option<&str>) -> Option<Message> {
    if modifiers.control() && !modifiers.alt() {
        let paste = matches!(key, Key::Character(ch) if ch.eq_ignore_ascii_case("v"));
        return paste.then_some(Message::ReadClipboardForPage);
    }
    // Ctrl+Alt is AltGr, which types characters such as `@` on many keyboards.
    if modifiers.alt() && !modifiers.control() {
        return None;
    }
    if let Some(input) = input
        && !input.is_empty()
        && !input.chars().any(char::is_control)
    {
        return Some(Message::PageText(input.to_owned()));
    }
    let Key::Named(named) = key else { return None };
    Some(Message::PageKey(match named {
        Named::ArrowLeft => "ArrowLeft",
        Named::ArrowRight => "ArrowRight",
        Named::PageUp => "PageUp",
        Named::PageDown => "PageDown",
        Named::Home => "Home",
        Named::End => "End",
        Named::Backspace => "Backspace",
        Named::Delete => "Delete",
        Named::Enter => "Enter",
        Named::Tab => "Tab",
        _ => return None,
    }))
}

fn compute_split_rects(rect: RECT, orientation: SplitOrientation, ratio: f32) -> (RECT, RECT) {
    let clamped = ratio.clamp(0.25, 0.75);
    let gap = 2;
    match orientation {
        SplitOrientation::Horizontal => {
            let total_w = (rect.right - rect.left).max(0);
            let split_x = rect.left + ((total_w as f32) * clamped).round() as i32;
            let p = RECT {
                left: rect.left,
                top: rect.top,
                right: (split_x - gap / 2).max(rect.left),
                bottom: rect.bottom,
            };
            let s = RECT {
                left: (split_x + gap / 2).min(rect.right),
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            };
            (p, s)
        }
        SplitOrientation::Vertical => {
            let total_h = (rect.bottom - rect.top).max(0);
            let split_y = rect.top + ((total_h as f32) * clamped).round() as i32;
            let p = RECT {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: (split_y - gap / 2).max(rect.top),
            };
            let s = RECT {
                left: rect.left,
                top: (split_y + gap / 2).min(rect.bottom),
                right: rect.right,
                bottom: rect.bottom,
            };
            (p, s)
        }
    }
}

fn split_bounds_pair(
    bounds: ViewportBounds,
    orientation: SplitOrientation,
    ratio: f32,
) -> (ViewportBounds, ViewportBounds) {
    let (p, s) = compute_split_rects(rect_of(bounds), orientation, ratio);
    (bounds_of(p), bounds_of(s))
}

fn update_progress_stream() -> impl Stream<Item = u8> {
    stream::channel(32, async |mut output| {
        let maybe_rx = UPDATE_PROGRESS_RX
            .get()
            .and_then(|lock| lock.lock().ok())
            .and_then(|mut guard| guard.take());

        if let Some(mut rx) = maybe_rx {
            while let Some(pct) = rx.next().await {
                if output.send(pct).await.is_err() {
                    break;
                }
            }
        } else {
            std::future::pending::<()>().await;
        }
    })
}

fn edge_hover_stream() -> impl Stream<Item = bool> {
    stream::channel(16, async |mut output| {
        let maybe_rx = EDGE_HOVER_RX
            .get()
            .and_then(|lock| lock.lock().ok())
            .and_then(|mut guard| guard.take());

        if let Some(mut rx) = maybe_rx {
            while let Some(hovered) = rx.next().await {
                if output.send(hovered).await.is_err() {
                    break;
                }
            }
        } else {
            std::future::pending::<()>().await;
        }
    })
}

fn page_query_stream() -> impl Stream<Item = PageQueryResult> {
    stream::channel(16, async |mut output| {
        let maybe_rx = PAGE_QUERY_RX
            .get()
            .and_then(|lock| lock.lock().ok())
            .and_then(|mut guard| guard.take());

        if let Some(mut rx) = maybe_rx {
            while let Some(res) = rx.next().await {
                if output.send(res).await.is_err() {
                    break;
                }
            }
        } else {
            std::future::pending::<()>().await;
        }
    })
}

fn engine_event_stream() -> impl Stream<Item = TabEngineEvent> {
    stream::channel(64, async |mut output| {
        let maybe_rx = ENGINE_EVENT_RX
            .get()
            .and_then(|lock| lock.lock().ok())
            .and_then(|mut guard| guard.take());

        if let Some(mut rx) = maybe_rx {
            while let Some(evt) = rx.next().await {
                if output.send(evt).await.is_err() {
                    break;
                }
            }
        } else {
            std::future::pending::<()>().await;
        }
    })
}

fn single_instance_stream() -> impl Stream<Item = SingleInstanceCommand> {
    stream::channel(16, async |mut output| {
        let maybe_rx = SINGLE_INSTANCE_RX
            .get()
            .and_then(|lock| lock.lock().ok())
            .and_then(|mut guard| guard.take());

        if let Some(mut rx) = maybe_rx {
            while let Some(cmd) = rx.next().await {
                if output.send(cmd).await.is_err() {
                    break;
                }
            }
        } else {
            std::future::pending::<()>().await;
        }
    })
}

fn resolve_cli_url(raw: &str, search_engine: &SearchEngine) -> PageTarget {
    let trimmed = raw.trim();
    let path = std::path::Path::new(trimmed);
    if path.exists() && path.is_file() {
        let normalized = trimmed.replace('\\', "/");
        return PageTarget::Web(format!("file:///{normalized}"));
    }
    resolve_input(trimmed, search_engine)
}

fn crashed_tab_view(palette: GeistPalette, url: &str) -> Element<'_, Message> {
    let card = container(
        column![
            text("This tab stopped unexpectedly")
                .size(18)
                .font(FONT_SANS)
                .color(palette.text_primary),
            text(url)
                .size(12)
                .font(FONT_MONO)
                .color(palette.text_secondary),
            Space::new().height(Length::Fixed(6.0)),
            row![
                button(text("Reload Tab").size(12.5).font(FONT_SANS))
                    .padding([8, 16])
                    .on_press(Message::ReloadCrashedTab)
                    .style(move |_, status| pill_button_style(palette, true, status)),
                button(text("Open New Tab").size(12.5).font(FONT_SANS))
                    .padding([8, 14])
                    .on_press(Message::NavigateCurrent(String::from("velo://newtab")))
                    .style(move |_, status| pill_button_style(palette, false, status)),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        ]
        .spacing(8)
        .align_x(Alignment::Center),
    )
    .padding([28, 36])
    .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, RADIUS_LG));

    container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0))
        .into()
}

fn download_and_verify_update_async(
    rel: UpdateReleaseInfo,
    progress_tx: UnboundedSender<u8>,
) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                let res = perform_verified_update_download(&rel, &progress_tx);
                let _ = tx.send(res);
            });
            rx.await
                .unwrap_or_else(|_| Err(String::from("Update worker cancelled")))
        },
        Message::UpdateInstallCompleted,
    )
}

fn perform_verified_update_download(
    rel: &UpdateReleaseInfo,
    progress_tx: &UnboundedSender<u8>,
) -> Result<PathBuf, String> {
    let sums_url = rel
        .sha256sums_url
        .as_deref()
        .ok_or_else(|| String::from("Release does not publish SHA256SUMS.txt"))?;
    let asset_name = rel
        .asset_name
        .as_deref()
        .ok_or_else(|| String::from("Missing installer asset filename"))?;
    let safe_name = velo_core::sanitize_download_filename(asset_name);
    let ua = format!("Velo/{}", env!("CARGO_PKG_VERSION"));

    // 1. Fetch SHA256SUMS.txt over HTTPS first.
    let (status, sums_text) = https_get_url_text(sums_url, &ua, UPDATE_HTTP_TIMEOUT_MS)?;
    if status != 200 {
        return Err(format!("SHA256SUMS.txt returned HTTP {status}"));
    }
    let expected_hash = parse_sha256_for_asset(&sums_text, asset_name)
        .ok_or_else(|| format!("Asset `{asset_name}` missing from SHA256SUMS.txt"))?;

    // 2. Download installer binary to isolated temp directory with live progress percentage.
    let update_dir = std::env::temp_dir().join("velo-update");
    std::fs::create_dir_all(&update_dir).map_err(|e| format!("create temp dir failed: {e}"))?;
    let dest_path = update_dir.join(safe_name);
    let _ = https_download_to_file_with_progress(
        &rel.download_url,
        &dest_path,
        &ua,
        UPDATE_DOWNLOAD_TIMEOUT_MS,
        |pct| {
            let _ = progress_tx.unbounded_send(pct);
        },
    )?;

    // 3. Strictly verify SHA-256 via Windows CNG BCrypt before ever executing.
    let actual_hash = sha256_file_hex(&dest_path)?;
    if !verify_sha256_hex(&actual_hash, &expected_hash) {
        let _ = std::fs::remove_file(&dest_path);
        return Err(String::from(
            "SHA-256 mismatch! Downloaded installer was deleted for safety.",
        ));
    }

    Ok(dest_path)
}

fn run_chrome_profile_import_async(
    db_path: PathBuf,
    profile: DetectedBrowserProfile,
    options: ImportOptions,
) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                set_current_thread_background();
                let res = import_chrome_profile_into_db(&db_path, &profile, options)
                    .map_err(|err| err.to_string());
                let _ = tx.send(res);
            });
            rx.await
                .unwrap_or_else(|_| Err(String::from("Import worker thread cancelled")))
        },
        Message::ChromeImportCompleted,
    )
}

fn run_chrome_all_profiles_import_async(
    db_path: PathBuf,
    profiles: Vec<DetectedBrowserProfile>,
    options: ImportOptions,
) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                let mut combined = ImportReport {
                    source_label: format!("All {} Browser Profiles", profiles.len()),
                    ..ImportReport::default()
                };
                for profile in &profiles {
                    match import_chrome_profile_into_db(&db_path, profile, options) {
                        Ok(rep) => {
                            combined.history_imported += rep.history_imported;
                            combined.bookmarks_imported += rep.bookmarks_imported;
                            combined.emails_imported += rep.emails_imported;
                            combined.accounts_imported += rep.accounts_imported;
                            combined.passwords_imported += rep.passwords_imported;
                            combined.warnings.extend(rep.warnings);
                        }
                        Err(err) => {
                            combined
                                .warnings
                                .push(format!("{}: {err}", profile.label()));
                        }
                    }
                }
                let _ = tx.send(Ok(combined));
            });
            rx.await
                .unwrap_or_else(|_| Err(String::from("Import worker thread cancelled")))
        },
        Message::ChromeImportCompleted,
    )
}

fn run_chrome_csv_import_async(db_path: PathBuf, csv_path: PathBuf) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                set_current_thread_background();
                let res = import_chrome_csv_into_db(&db_path, &csv_path, |plain| {
                    protect_secret(plain.as_bytes()).ok()
                })
                .map_err(|err| err.to_string());
                let _ = tx.send(res);
            });
            rx.await
                .unwrap_or_else(|_| Err(String::from("CSV import worker thread cancelled")))
        },
        Message::ChromeImportCompleted,
    )
}

fn install_store_extension_async(store_id: String, ext_root: PathBuf) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                set_current_thread_background();
                let url = chrome_web_store_crx_url(&store_id);
                let ua = format!(
                    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.6778.205 Safari/537.36 Velo/{}",
                    env!("CARGO_PKG_VERSION")
                );
                let res =
                    https_download_bytes(&url, &ua, UPDATE_DOWNLOAD_TIMEOUT_MS).and_then(|bytes| {
                        install_extension_from_archive_bytes(
                            &bytes,
                            &ext_root,
                            Some(&store_id),
                            ExtensionInstallSource::ChromeWebStore {
                                store_id: store_id.clone(),
                            },
                        )
                        .map_err(|e| e.to_string())
                    });
                let _ = tx.send(res);
            });
            rx.await
                .unwrap_or_else(|_| Err(String::from("Extension download cancelled")))
        },
        Message::ExtensionPackagePrepared,
    )
}

fn install_archive_extension_async(pkg_path: PathBuf, ext_root: PathBuf) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                set_current_thread_background();
                let source = if pkg_path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
                {
                    ExtensionInstallSource::ZipFile
                } else {
                    ExtensionInstallSource::CrxFile
                };
                let res = std::fs::read(&pkg_path)
                    .map_err(|e| format!("Failed reading package: {e}"))
                    .and_then(|bytes| {
                        install_extension_from_archive_bytes(&bytes, &ext_root, None, source)
                            .map_err(|e| e.to_string())
                    });
                let _ = tx.send(res);
            });
            rx.await
                .unwrap_or_else(|_| Err(String::from("Extension extraction cancelled")))
        },
        Message::ExtensionPackagePrepared,
    )
}

fn install_unpacked_extension_async(folder: PathBuf, ext_root: PathBuf) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                set_current_thread_background();
                let res = install_unpacked_extension(&folder, &ext_root).map_err(|e| e.to_string());
                let _ = tx.send(res);
            });
            rx.await
                .unwrap_or_else(|_| Err(String::from("Unpacked extension load cancelled")))
        },
        Message::ExtensionPackagePrepared,
    )
}
