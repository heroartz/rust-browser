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
use crate::pages::history::HistoryFilter;
use crate::pages::settings::SettingsSection;
use crate::pages::{self, InternalPageContext, newtab::NEWTAB_INPUT_ID};
use crate::palette::{self, PALETTE_INPUT_ID, PaletteCommand, PaletteItem, PaletteState};
use crate::sidebar::{self, SidebarProps};
use crate::theme::{FONT_MONO, FONT_SANS, GeistPalette, RADIUS_LG, box_style, pill_button_style};
use crate::topbar::{self, ADDRESS_BAR_ID, FRAME_PADDING, STATUS_BAR_HEIGHT};
use iced::futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use iced::futures::channel::oneshot;
use iced::futures::{SinkExt, Stream, StreamExt};
use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::widget::{Id, Space, button, column, container, operation, row, text};
use iced::{
    Alignment, Color, Element, Length, Padding, Subscription, Task, Theme, clipboard, stream, time,
    window,
};
use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, error, info, warn};
use velo_adblock::AdblockEngine;
use velo_core::{
    AppConfig, Bookmark, DEFAULT_UPDATE_CHECK_INTERVAL_SECS, DetectedBrowserProfile,
    DownloadRecord, HistoryEntry, ImportOptions, ImportReport, ImportedEmail, InternalPage,
    LayoutMode, PageTarget, PerformanceProfile, SavedAccount, SearchEngine, StartupBehavior,
    SuspensionAction, TabId, TabMemoryState, TabMeta, ThemeMode, UpdateCache, UpdateCheckOutcome,
    UpdateReleaseInfo, WebThemePreference, WindowBoundsConfig, evaluate_suspension_with_pressure,
    parse_github_owner_repo, parse_github_release_response, parse_sha256_for_asset, resolve_input,
    verify_sha256_hex,
};
use velo_engine::{
    BrowserShortcut, DownloadStatus, DownloadUpdate, EngineEvent, RenderEngine, TabEngineEvent,
    ViewportBounds, WebView2Controller, WebView2Engine, WebView2Pool,
};
use velo_storage::chrome_import::{
    discover_browser_profiles, import_chrome_csv_into_db, import_chrome_profile_into_db,
};
use velo_storage::{AsyncDbWriter, DbWriteOp, StoragePaths, VeloDatabase};
use velo_win_platform::dialog::pick_csv_file;
use velo_win_platform::dwm::{DwmThemeConfig, apply_dwm_styling, sample_dwm_timing, set_dwm_theme};
use velo_win_platform::frameless::{
    TitlebarMetrics, bring_window_to_foreground, client_geometry, close_window, focus_window,
    get_window_bounds, install_frameless_subclass, is_window_focused, is_window_minimized,
    minimize_window, restore_window_bounds, set_move_callback, set_resize_callback,
    set_window_fullscreen, toggle_maximize_window, update_titlebar_metrics,
};
use velo_win_platform::http::{https_download_to_file, https_get_json, https_get_url_text};
use velo_win_platform::memory::{MemorySnapshot, measure_browser_memory_tree, trim_working_set};
use velo_win_platform::single_instance::SingleInstanceCommand;
use velo_win_platform::system::{SystemHardwareProfile, sha256_file_hex};
use velo_win_platform::vault::{protect_secret, unprotect_secret};
use velo_win_platform::{open_downloads_folder, open_path_default, reveal_in_explorer};
use windows::Win32::Foundation::HWND;

const BLUR_TARGET_ID: &str = "__velo_blur_sink";
const MAX_CLOSED_TAB_HISTORY: usize = 25;
const MAINTENANCE_INTERVAL_SECS: u64 = 30;
const TELEMETRY_SAMPLE_SECS_STANDARD: u64 = 3;
const TELEMETRY_SAMPLE_SECS_ECO: u64 = 8;
const UPDATE_STARTUP_DELAY_SECS: u64 = 4;
const UPDATE_HTTP_TIMEOUT_MS: i32 = 6_500;
const UPDATE_DOWNLOAD_TIMEOUT_MS: i32 = 30_000;

/// CLI flags passed from `main()` into `BrowserApp::boot()`.
#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    pub portable: bool,
    pub fresh: bool,
    pub reset_profile: bool,
    pub initial_url: Option<String>,
}

static LAUNCH_OPTIONS: OnceLock<LaunchOptions> = OnceLock::new();
static ENGINE_EVENT_RX: OnceLock<Mutex<Option<UnboundedReceiver<TabEngineEvent>>>> =
    OnceLock::new();
static SINGLE_INSTANCE_RX: OnceLock<Mutex<Option<UnboundedReceiver<SingleInstanceCommand>>>> =
    OnceLock::new();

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
    UpdateCheckCompleted {
        manual: bool,
        outcome: UpdateCheckOutcome,
    },
    OpenUpdateDownload,
    InstallVerifiedUpdate,
    UpdateInstallCompleted(Result<PathBuf, String>),
    DismissUpdateNotification,
}

pub struct BrowserApp {
    started_at: Instant,
    hardware: SystemHardwareProfile,
    config: AppConfig,
    settings_section: SettingsSection,
    settings_search: String,
    storage: Option<StoragePaths>,
    db: Option<VeloDatabase>,
    db_writer: Option<AsyncDbWriter>,
    db_path_display: String,
    adblock: Arc<AdblockEngine>,

    hwnd: Option<HWND>,
    window_width_logical: f32,
    is_fullscreen: bool,
    pool: Option<WebView2Pool>,
    active_controller: Rc<RefCell<Option<WebView2Controller>>>,
    event_tx: UnboundedSender<TabEngineEvent>,

    sidebar_collapsed: bool,
    menu_open: bool,

    tabs: Vec<TabMeta>,
    active_index: usize,
    hovered_tab_id: Option<TabId>,
    closed_tabs: Vec<TabMeta>,

    downloads: Vec<DownloadItem>,
    downloads_open: bool,
    downloads_history_cache: Vec<DownloadRecord>,
    downloads_search: String,

    history_page_entries: Vec<HistoryEntry>,
    history_search: String,
    history_filter: HistoryFilter,

    bookmarks_cache: Vec<Bookmark>,
    top_sites_cache: Vec<HistoryEntry>,
    palette_bookmarks: Vec<Bookmark>,
    palette_history: Vec<HistoryEntry>,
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

    // In-app lightweight GitHub Releases update checker
    update_cache: UpdateCache,
    update_checking: bool,
    update_installing: bool,
    update_status_text: Option<String>,
}

impl BrowserApp {
    pub fn boot() -> (Self, Task<Message>) {
        let launch_opts = LAUNCH_OPTIONS.get().cloned().unwrap_or_default();
        let hardware = SystemHardwareProfile::detect();

        let storage = match StoragePaths::initialize_with_options(
            launch_opts.portable,
            launch_opts.reset_profile,
        ) {
            Ok(paths) => Some(paths),
            Err(err) => {
                error!(?err, "Failed to initialize Velo storage profile");
                None
            }
        };

        let is_first_run = storage.as_ref().is_none_or(|p| p.is_first_run);
        let db_path_display = storage.as_ref().map_or_else(
            || String::from("in-memory"),
            |p| p.database_file.display().to_string(),
        );

        let db =
            storage
                .as_ref()
                .and_then(|paths| match VeloDatabase::open(&paths.database_file) {
                    Ok(db) => Some(db),
                    Err(err) => {
                        error!(?err, "Failed to open SQLite WAL database");
                        None
                    }
                });

        let db_writer = storage
            .as_ref()
            .map(|paths| AsyncDbWriter::spawn(paths.database_file.clone()));

        let config = db
            .as_ref()
            .and_then(|d| d.load_config().ok().flatten())
            .unwrap_or_default();

        let allowlist = db
            .as_ref()
            .map(|d| d.load_adblock_allowlist().unwrap_or_default())
            .unwrap_or_default();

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

        // Zero-leak startup policy:
        // - Fresh profile, `--fresh`, `--reset-profile`, or default `StartupBehavior::NewTab`
        //   ALWAYS boots with a single clean `velo://newtab` (never leaks dev tabs!).
        // - Only restores prior session when user explicitly enabled `StartupBehavior::RestoreSession`.
        let (tabs, active_index) = if let Some(raw_cli_url) = launch_opts.initial_url.as_deref() {
            let target = resolve_cli_url(raw_cli_url, &config.search_engine);
            (vec![TabMeta::from_target(target)], 0)
        } else if !is_first_run
            && !launch_opts.fresh
            && !launch_opts.reset_profile
            && config.startup_behavior == StartupBehavior::RestoreSession
        {
            match db
                .as_ref()
                .and_then(|d| d.load_session(&config.search_engine).ok().flatten())
            {
                Some((restored, idx)) => (restored, idx),
                None => (vec![TabMeta::new_tab()], 0),
            }
        } else {
            (vec![TabMeta::new_tab()], 0)
        };

        let bookmarks_cache = db
            .as_ref()
            .and_then(|d| d.list_bookmarks().ok())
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
        let should_auto_check = config.auto_check_updates
            && update_cache.is_stale(unix_now(), DEFAULT_UPDATE_CHECK_INTERVAL_SECS);

        let (event_tx, event_rx) = mpsc::unbounded();
        let _ = ENGINE_EVENT_RX.set(Mutex::new(Some(event_rx)));

        let homepage_draft = config.homepage.clone();
        let eco_active = config.is_eco_active(hardware.is_low_spec);
        let mut anim = UiAnimations::default();
        anim.set_reduced_motion(eco_active);

        let app = Self {
            started_at: Instant::now(),
            hardware,
            config,
            settings_section: SettingsSection::default(),
            settings_search: String::new(),
            storage,
            db,
            db_writer,
            db_path_display,
            adblock,
            hwnd: None,
            window_width_logical: 1340.0,
            is_fullscreen: false,
            pool: None,
            active_controller: Rc::new(RefCell::new(None)),
            event_tx,
            sidebar_collapsed: false,
            menu_open: false,
            tabs,
            active_index,
            hovered_tab_id: None,
            closed_tabs: Vec::new(),
            downloads: Vec::new(),
            downloads_open: false,
            downloads_history_cache: Vec::new(),
            downloads_search: String::new(),
            history_page_entries: Vec::new(),
            history_search: String::new(),
            history_filter: HistoryFilter::default(),
            bookmarks_cache,
            top_sites_cache,
            palette_bookmarks: Vec::new(),
            palette_history: Vec::new(),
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
            update_cache,
            update_checking: false,
            update_installing: false,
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
            ));
        }

        (app, Task::batch(startup_tasks))
    }

    pub fn title(&self) -> String {
        let active = self.active_tab();
        format!("{} - Velo", active.title)
    }

    pub fn theme(&self) -> Theme {
        GeistPalette::iced_theme(self.config.theme)
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = Vec::with_capacity(6);

        subs.push(keyboard::listen().filter_map(|event| match event {
            keyboard::Event::KeyPressed { key, modifiers, .. } => {
                map_iced_key_event(&key, modifiers)
            }
            _ => None,
        }));

        subs.push(window::resize_events().map(|(_id, size)| Message::WindowResized(size.width)));
        subs.push(Subscription::run(engine_event_stream).map(Message::EngineEvent));
        subs.push(Subscription::run(single_instance_stream).map(Message::SingleInstance));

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
                if let Some(engine) = self.pool.as_ref().and_then(|p| p.get(self.active_tab().id)) {
                    let _ = engine.set_low_memory_mode(false);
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
                    let target = resolve_cli_url(&raw_url, &self.config.search_engine);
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
                if let Some(writer) = &mut self.db_writer {
                    writer.flush_and_stop();
                }
                WebView2Engine::clear_download_handles();
                if let Some(pool) = &mut self.pool {
                    pool.close_all();
                }
                *self.active_controller.borrow_mut() = None;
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
                self.refresh_downloads_history_cache();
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
                self.refresh_history_page_cache();
            }
            Message::SelectHistoryFilter(filter) => {
                self.history_filter = filter;
                self.refresh_history_page_cache();
            }
            Message::DeleteHistoryEntry(id) => {
                if let Some(db) = &self.db {
                    let _ = db.delete_history_entry(id);
                }
                self.refresh_history_page_cache();
                self.refresh_newtab_caches();
            }

            Message::GoBack => {
                let id = self.active_tab().id;
                if let Some(engine) = self.pool.as_ref().and_then(|p| p.get(id))
                    && let Err(err) = engine.go_back()
                {
                    warn!(?err, "WebView2 go_back failed");
                }
            }
            Message::GoForward => {
                let id = self.active_tab().id;
                if let Some(engine) = self.pool.as_ref().and_then(|p| p.get(id))
                    && let Err(err) = engine.go_forward()
                {
                    warn!(?err, "WebView2 go_forward failed");
                }
            }
            Message::GoHome => {
                let home = self.config.homepage.clone();
                let target = resolve_input(&home, &self.config.search_engine);
                return self.navigate_active_tab(target);
            }
            Message::Reload => self.reload_active_web_tab(),
            Message::HardReload => {
                let id = self.active_tab().id;
                if let Some(engine) = self.pool.as_ref().and_then(|p| p.get(id)) {
                    self.anim.loading.start(Instant::now());
                    if let Err(err) = engine.hard_reload() {
                        warn!(?err, "WebView2 hard_reload failed");
                    }
                }
            }
            Message::ZoomIn => {
                let id = self.active_tab().id;
                if let Some(engine) = self.pool.as_ref().and_then(|p| p.get(id)) {
                    let _ = engine.adjust_zoom(Some(0.1));
                }
            }
            Message::ZoomOut => {
                let id = self.active_tab().id;
                if let Some(engine) = self.pool.as_ref().and_then(|p| p.get(id)) {
                    let _ = engine.adjust_zoom(Some(-0.1));
                }
            }
            Message::ZoomReset => {
                let id = self.active_tab().id;
                if let Some(engine) = self.pool.as_ref().and_then(|p| p.get(id)) {
                    let _ = engine.adjust_zoom(None);
                }
            }
            Message::OpenDevTools => {
                let id = self.active_tab().id;
                if let Some(engine) = self.pool.as_ref().and_then(|p| p.get(id))
                    && let Err(err) = engine.open_devtools()
                {
                    warn!(?err, "WebView2 open_devtools failed");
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
                let target = resolve_input(&raw, &self.config.search_engine);
                return self.navigate_active_tab(target);
            }
            Message::NavigateCurrent(raw) => {
                self.menu_open = false;
                self.unfocus_address_bar();
                let target = resolve_input(&raw, &self.config.search_engine);
                return self.navigate_active_tab(target);
            }

            Message::NewTabQueryChanged(value) => {
                self.newtab_query = value;
            }
            Message::NewTabQuerySubmitted => {
                let raw = std::mem::take(&mut self.newtab_query);
                let target = resolve_input(&raw, &self.config.search_engine);
                return self.navigate_active_tab(target);
            }

            Message::TogglePalette => return self.toggle_palette(),
            Message::PaletteQueryChanged(query) => {
                self.palette.set_query(query);
                self.refresh_palette_db_hits();
            }
            Message::PaletteMoveUp => {
                if self.palette.is_open {
                    let count = self.current_palette_items().len();
                    self.palette.move_up(count);
                }
            }
            Message::PaletteMoveDown => {
                if self.palette.is_open {
                    let count = self.current_palette_items().len();
                    self.palette.move_down(count);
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
                    if self.detected_profiles.is_empty() {
                        self.detected_profiles = discover_browser_profiles();
                        self.selected_profile_idx = 0;
                    }
                    self.refresh_import_caches();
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
                    pool.clear_browsing_data_all();
                }
                self.top_sites_cache.clear();
                self.palette_history.clear();
                self.history_page_entries.clear();
                self.downloads_history_cache.clear();
                self.downloads
                    .retain(|d| d.status == DownloadStatus::InProgress);
                self.closed_tabs.clear();
            }
            Message::ResetBrowser => {
                if let Some(writer) = &mut self.db_writer {
                    writer.flush_and_stop();
                }
                WebView2Engine::clear_download_handles();
                if let Some(pool) = &mut self.pool {
                    pool.close_all();
                }
                *self.active_controller.borrow_mut() = None;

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
                let eco = self.eco_active();
                self.anim.set_reduced_motion(eco);
                self.homepage_draft = self.config.homepage.clone();
                self.adblock.set_enabled(self.config.adblock_enabled);
                self.allowlisted_hosts_cache.clear();
                self.bookmarks_cache.clear();
                self.top_sites_cache.clear();
                self.history_page_entries.clear();
                self.downloads.clear();
                self.downloads_history_cache.clear();
                self.imported_emails_cache.clear();
                self.saved_accounts_cache.clear();
                self.closed_tabs.clear();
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
                    let user_data_dir = self
                        .storage
                        .as_ref()
                        .map_or_else(std::env::temp_dir, |p| p.webview2_data.clone());
                    let tx = self.event_tx.clone();
                    let on_event = Arc::new(move |evt: TabEngineEvent| {
                        let _ = tx.unbounded_send(evt);
                    });
                    self.pool = Some(WebView2Pool::new(
                        hwnd,
                        user_data_dir,
                        cfg!(debug_assertions),
                        self.config
                            .effective_renderer_limit(self.hardware.is_low_spec),
                        eco,
                        Arc::clone(&self.adblock),
                        on_event,
                    ));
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
                    if let (Some(bounds), Some(pool)) =
                        (self.current_viewport_bounds(), &mut self.pool)
                    {
                        self.anim.loading.start(Instant::now());
                        if pool
                            .ensure_tab(
                                tab_id,
                                &url,
                                bounds,
                                self.config.effective_web_color_scheme(),
                                false,
                            )
                            .is_ok()
                        {
                            self.active_tab_mut().memory_state = TabMemoryState::Active;
                        }
                    }
                    self.sync_active_webview();
                }
            }

            Message::OpenImportSettings => {
                self.menu_open = false;
                self.downloads_open = false;
                self.settings_section = SettingsSection::Import;
                self.detected_profiles = discover_browser_profiles();
                if self.selected_profile_idx >= self.detected_profiles.len() {
                    self.selected_profile_idx = 0;
                }
                self.refresh_import_caches();
                return self.navigate_active_tab(PageTarget::Internal(InternalPage::Settings));
            }
            Message::RescanBrowserProfiles => {
                self.detected_profiles = discover_browser_profiles();
                self.selected_profile_idx = 0;
                self.import_status_banner = Some(format!(
                    "Detected {} local browser profile(s).",
                    self.detected_profiles.len()
                ));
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
                        self.last_import_report = Some(report);
                        self.import_status_banner = None;
                        self.refresh_newtab_caches();
                        self.refresh_import_caches();
                        self.refresh_history_page_cache();
                        self.refresh_palette_db_hits();
                        self.refresh_active_bookmark_flag();
                    }
                    Err(err) => {
                        self.import_status_banner = Some(format!("Import failed: {err}"));
                    }
                }
            }
            Message::AccountsSearchChanged(query) => {
                self.accounts_search = query;
                self.refresh_import_caches();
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
                let target = resolve_input(&raw, &self.config.search_engine);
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
                if self.palette.is_open {
                    self.palette.close();
                    self.anim.close_palette(Instant::now());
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
                    return check_updates_async(true, Duration::ZERO);
                }
            }
            Message::UpdateCheckCompleted { manual, outcome } => {
                self.update_checking = false;
                let now = unix_now();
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
                        if let Some(db) = &self.db {
                            let _ = db.save_update_cache(&self.update_cache);
                        }
                        self.sync_titlebar_hit_test();
                        self.sync_active_webview();
                    }
                    UpdateCheckOutcome::UpToDate => {
                        self.update_cache.last_checked_unix = now;
                        self.update_cache.latest_release = None;
                        if let Some(db) = &self.db {
                            let _ = db.save_update_cache(&self.update_cache);
                        }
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
                        if let Some(db) = &self.db {
                            let _ = db.save_update_cache(&self.update_cache);
                        }
                        if manual {
                            self.update_status_text =
                                Some(String::from("No published GitHub releases yet"));
                        }
                    }
                    UpdateCheckOutcome::RateLimited => {
                        debug!("GitHub API rate limit hit; deferring update check silently");
                        self.update_cache.last_checked_unix = now;
                        if let Some(db) = &self.db {
                            let _ = db.save_update_cache(&self.update_cache);
                        }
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
                if !rel.is_installer || rel.sha256sums_url.is_none() || rel.asset_name.is_none() {
                    let url = rel.release_page_url;
                    return self.open_new_tab(PageTarget::Web(url));
                }
                self.update_installing = true;
                self.update_status_text = Some(format!(
                    "Downloading & verifying SHA-256 for v{}...",
                    rel.version
                ));
                return download_and_verify_update_async(rel);
            }
            Message::UpdateInstallCompleted(result) => {
                self.update_installing = false;
                match result {
                    Ok(installer_path) => {
                        info!(path = %installer_path.display(), "SHA-256 verified; launching silent installer");
                        match std::process::Command::new(&installer_path)
                            .args(["/SILENT", "/CLOSEAPPLICATIONS", "/NORESTART"])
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
        }

        Task::none()
    }

    pub fn view(&self) -> Element<'_, Message> {
        let palette = GeistPalette::from_mode(self.config.theme);
        let active = self.active_tab();
        let app_ram_mb = self.memory.browser_megabytes();

        let base_viewport: Element<'_, Message> = if self.palette.is_open {
            palette::view(
                &self.palette,
                palette,
                self.anim.palette.value(),
                &self.tabs,
                Some(active.id),
                &self.config.search_engine,
                &self.palette_bookmarks,
                &self.palette_history,
            )
        } else {
            match active.target {
                PageTarget::Internal(page) => {
                    let live_webviews = self.pool.as_ref().map_or(0, WebView2Pool::live_count);
                    let ctx = InternalPageContext {
                        palette,
                        config: &self.config,
                        settings_section: self.settings_section,
                        settings_search: &self.settings_search,
                        newtab_query: &self.newtab_query,
                        homepage_draft: &self.homepage_draft,
                        bookmarks: &self.bookmarks_cache,
                        top_sites: &self.top_sites_cache,
                        history_entries: &self.history_page_entries,
                        history_search: &self.history_search,
                        history_filter: self.history_filter,
                        active_downloads: &self.downloads,
                        saved_downloads: &self.downloads_history_cache,
                        downloads_search: &self.downloads_search,
                        allowlisted_hosts: &self.allowlisted_hosts_cache,
                        blocked_count: self.adblock.blocked_count(),
                        db_path_display: &self.db_path_display,
                        memory: self.memory,
                        live_webviews,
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
                        settings_transition_t: self.anim.settings_section.value(),
                        update_checking: self.update_checking,
                        update_installing: self.update_installing,
                        update_status_text: self.update_status_text.as_deref(),
                        available_update: self.update_cache.latest_release.as_ref().filter(|r| {
                            velo_core::SemVer::parse(&r.version)
                                > velo_core::SemVer::parse(env!("CARGO_PKG_VERSION"))
                        }),
                        hardware: self.hardware,
                        eco_active: self.eco_active(),
                    };
                    pages::view(page, &ctx)
                }
                PageTarget::Web(ref url) if active.crashed => crashed_tab_view(palette, url),
                PageTarget::Web(_) => Space::new().width(Length::Fill).height(Length::Fill).into(),
            }
        };

        // Compose docked `[•••]` Menu or Downloads side panel beside the live viewport
        // so the active webpage stays 100% visible and never blanks out!
        let viewport_content: Element<'_, Message> = if self.palette.is_open {
            base_viewport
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
                row![panel, base_viewport]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            } else {
                row![base_viewport, panel]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            }
        } else if self.downloads_open {
            let panel =
                downloads::view_panel(&self.downloads, palette, self.anim.panel_open.value());
            row![base_viewport, panel]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            base_viewport
        };

        // True borderless Fullscreen (`F11` / HTML5 Video): zero chrome, 100% viewport.
        if self.is_fullscreen {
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
        let progress = topbar::progress_bar(palette, &self.anim.loading);

        let main_shell: Element<'_, Message> = match self.config.layout {
            LayoutMode::ClassicTop => {
                let top_chrome = classic_bar::view(&ClassicBarProps {
                    palette,
                    window_width_logical: self.window_width_logical,
                    tabs: &self.tabs,
                    active_tab_id: Some(active.id),
                    hovered_tab_id: self.hovered_tab_id,
                    address_value: &self.address_input,
                    address_focused: self.address_focused,
                    anim: &self.anim,
                    can_navigate_web: active.target.is_web(),
                    is_bookmarked: self.active_url_bookmarked,
                    adblock_active_here,
                    blocked_count: self.adblock.blocked_count(),
                    active_downloads,
                    menu_open: self.menu_open,
                });

                let body = container(viewport_content)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0));

                column![top_chrome, progress, body]
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            }
            LayoutMode::ZenSidebar => {
                let left_sidebar = sidebar::view(&SidebarProps {
                    palette,
                    collapsed: self.sidebar_collapsed,
                    tabs: &self.tabs,
                    active_tab_id: Some(active.id),
                    hovered_tab_id: self.hovered_tab_id,
                    address_value: &self.address_input,
                    address_focused: self.address_focused,
                    anim: &self.anim,
                    can_navigate_web: active.target.is_web(),
                    is_bookmarked: self.active_url_bookmarked,
                    adblock_active_here,
                    blocked_count: self.adblock.blocked_count(),
                    active_downloads,
                    menu_open: self.menu_open,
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

                let right_column = column![top_strip, progress, framed_viewport]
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
        self.pool
            .as_ref()
            .and_then(WebView2Pool::browser_process_id)
    }

    fn current_metrics(&self) -> TitlebarMetrics {
        if self.is_fullscreen {
            return topbar::fullscreen_titlebar_metrics();
        }
        let mut metrics = match self.config.layout {
            LayoutMode::ZenSidebar => {
                topbar::zen_titlebar_metrics(sidebar::sidebar_width_logical(self.sidebar_collapsed))
            }
            LayoutMode::ClassicTop => {
                classic_bar::classic_titlebar_metrics(self.window_width_logical, &self.tabs)
            }
        };
        if !self.palette.is_open {
            if self.menu_open {
                if self.config.layout == LayoutMode::ZenSidebar {
                    metrics.panel_left_inset_logical = MENU_PANEL_WIDTH;
                } else {
                    metrics.panel_right_inset_logical = MENU_PANEL_WIDTH;
                }
            } else if self.downloads_open {
                metrics.panel_right_inset_logical = DOWNLOADS_PANEL_WIDTH;
            }
        }
        if self.config.show_metrics_badge || self.active_update_release().is_some() {
            metrics.status_bar_height_logical = STATUS_BAR_HEIGHT;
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

    fn current_palette_items(&self) -> Vec<PaletteItem> {
        self.palette.items(
            &self.tabs,
            Some(self.active_tab().id),
            &self.config.search_engine,
            &self.palette_bookmarks,
            &self.palette_history,
        )
    }

    fn current_viewport_bounds(&self) -> Option<ViewportBounds> {
        let hwnd = self.hwnd?;
        let geom = client_geometry(hwnd, self.current_metrics()).ok()?;
        let rect = geom.viewport_rect();
        Some(ViewportBounds::new(
            rect.left,
            rect.top,
            (rect.right - rect.left).max(0) as u32,
            (rect.bottom - rect.top).max(0) as u32,
        ))
    }

    fn sync_active_webview_bounds_only(&self) {
        if let (Some(ctrl), Some(hwnd)) = (self.active_controller.borrow().as_ref(), self.hwnd)
            && let Ok(geom) = client_geometry(hwnd, self.current_metrics())
        {
            WebView2Engine::apply_controller_viewport(ctrl, geom.viewport_rect(), false);
        }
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

    fn refresh_import_caches(&mut self) {
        if let Some(db) = &self.db {
            if let Ok(emails) = db.list_imported_emails() {
                self.imported_emails_cache = emails;
            }
            if let Ok(accounts) = db.search_saved_accounts(&self.accounts_search, 60) {
                self.saved_accounts_cache = accounts;
            }
        }
    }

    fn refresh_history_page_cache(&mut self) {
        if let Some(db) = &self.db
            && let Ok(entries) = db.query_history_filtered(
                &self.history_search,
                self.history_filter.since_unix(),
                self.history_filter.sort_by_visits(),
                250,
            )
        {
            self.history_page_entries = entries;
        }
    }

    fn refresh_downloads_history_cache(&mut self) {
        if let Some(db) = &self.db
            && let Ok(records) = db.search_downloads(&self.downloads_search, 150)
        {
            self.downloads_history_cache = records;
        }
    }

    fn open_or_focus_internal_page(&mut self, page: InternalPage) -> Task<Message> {
        self.menu_open = false;
        self.downloads_open = false;
        self.palette.close();
        match page {
            InternalPage::History => self.refresh_history_page_cache(),
            InternalPage::Downloads => self.refresh_downloads_history_cache(),
            InternalPage::NewTab => self.refresh_newtab_caches(),
            InternalPage::Settings | InternalPage::About => {}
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

    fn refresh_palette_db_hits(&mut self) {
        if self.palette.query.trim().starts_with('>') {
            self.palette_bookmarks.clear();
            self.palette_history.clear();
            return;
        }
        if let Some(db) = &self.db {
            self.palette_bookmarks = db
                .search_bookmarks(&self.palette.query, 4)
                .unwrap_or_default();
            self.palette_history = db
                .search_history(&self.palette.query, 4)
                .unwrap_or_default();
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

    fn reload_active_web_tab(&mut self) {
        let id = self.active_tab().id;
        if let Some(engine) = self.pool.as_ref().and_then(|p| p.get(id)) {
            self.anim.loading.start(Instant::now());
            if let Err(err) = engine.reload() {
                warn!(?err, "WebView2 reload failed");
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
        let actions = evaluate_suspension_with_pressure(
            &self.tabs,
            Some(active_id),
            now,
            effective_policy,
            self.memory.total_megabytes(),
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

        if freed_any {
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
                if changed {
                    if let Some(writer) = &self.db_writer {
                        writer.send(DbWriteOp::RecordVisit {
                            url: url.clone(),
                            title: tab_title,
                        });
                    } else if let Some(db) = &self.db {
                        let _ = db.record_visit(&url, &tab_title);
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
                    if let Some(url) = maybe_url {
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
                warn!(
                    tab = tab_event.tab_id.raw(),
                    "WebView2 process crashed; isolating tab"
                );
                if let Some(pool) = &mut self.pool {
                    pool.discard(tab_event.tab_id);
                }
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
                if background {
                    let now_secs = self.elapsed_secs();
                    let mut tab = TabMeta::from_target(PageTarget::Web(url));
                    let new_id = tab.id;
                    tab.touch(now_secs);
                    self.tabs.push(tab);
                    self.anim.trigger_tab_enter(new_id, Instant::now());
                    self.sync_titlebar_hit_test();
                    self.persist_session();
                } else {
                    return self.open_new_tab(PageTarget::Web(url));
                }
            }
            EngineEvent::WebViewFocused => {
                if self.address_focused {
                    self.unfocus_address_bar();
                    self.address_input = self.active_tab().display_url().to_owned();
                }
                if self.menu_open || self.downloads_open {
                    self.menu_open = false;
                    self.downloads_open = false;
                    self.sync_titlebar_hit_test();
                    self.sync_active_webview();
                }
            }
            EngineEvent::Download(update) => {
                self.handle_download_update(&update);
            }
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
                    BrowserShortcut::OpenBookmarks => {
                        Message::NavigateCurrent(String::from("velo://newtab"))
                    }
                    BrowserShortcut::OpenDownloads => Message::OpenDownloadsPage,
                    BrowserShortcut::OpenSettings => {
                        Message::NavigateCurrent(String::from("velo://settings"))
                    }
                    BrowserShortcut::ToggleSidebar => Message::ToggleSidebar,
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
        self.unfocus_address_bar();

        let mut tab = TabMeta::from_target(target);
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

        if let Some(pool) = &mut self.pool {
            pool.close(tab_id);
        }

        let mut closed = self.tabs[pos].clone();
        closed.memory_state = TabMemoryState::Discarded;
        closed.pinned = false;
        if closed.target != PageTarget::Internal(InternalPage::NewTab) {
            self.closed_tabs.push(closed);
            if self.closed_tabs.len() > MAX_CLOSED_TAB_HISTORY {
                self.closed_tabs.remove(0);
            }
        }

        if self.tabs.len() == 1 {
            let now = self.elapsed_secs();
            let mut fresh = TabMeta::new_tab();
            fresh.touch(now);
            self.tabs[0] = fresh;
            self.active_index = 0;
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
        let Some(mut restored) = self.closed_tabs.pop() else {
            return Task::none();
        };
        restored.id = TabId::next();
        restored.memory_state = TabMemoryState::Discarded;
        restored.touch(self.elapsed_secs());
        let new_id = restored.id;

        self.palette.close();
        self.downloads_open = false;
        self.menu_open = false;
        self.unfocus_address_bar();
        self.tabs.push(restored);
        self.anim.trigger_tab_enter(new_id, Instant::now());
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
        self.unfocus_address_bar();
        self.anim.loading.reset();
        self.active_tab_mut().touch(now);
        self.address_input = self.active_tab().display_url().to_owned();
        self.refresh_active_bookmark_flag();

        let tab_id = self.active_tab().id;
        self.anim.trigger_tab_activate(tab_id, Instant::now());
        let target = self.active_tab().target.clone();
        self.evict_inactive_page_caches(&target);

        match target {
            PageTarget::Web(url) => {
                if let Some(bounds) = self.current_viewport_bounds()
                    && let Some(pool) = &mut self.pool
                {
                    match pool.ensure_tab(
                        tab_id,
                        &url,
                        bounds,
                        self.config.effective_web_color_scheme(),
                        false,
                    ) {
                        Ok(spawned_new) => {
                            if spawned_new {
                                self.anim.loading.start(Instant::now());
                            }
                            self.active_tab_mut().memory_state = TabMemoryState::Active;
                        }
                        Err(err) => {
                            error!(?err, %url, "Failed to lazily restore WebView2 tab");
                        }
                    }
                }
            }
            PageTarget::Internal(page) => {
                match page {
                    InternalPage::NewTab => self.refresh_newtab_caches(),
                    InternalPage::History => self.refresh_history_page_cache(),
                    InternalPage::Downloads => self.refresh_downloads_history_cache(),
                    InternalPage::Settings => {
                        if self.settings_section == SettingsSection::Import {
                            if self.detected_profiles.is_empty() {
                                self.detected_profiles = discover_browser_profiles();
                                self.selected_profile_idx = 0;
                            }
                            self.refresh_import_caches();
                        }
                    }
                    InternalPage::About => {}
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
                if let Some(bounds) = self.current_viewport_bounds()
                    && let Some(pool) = &mut self.pool
                {
                    match pool.ensure_tab(
                        tab_id,
                        &url,
                        bounds,
                        self.config.effective_web_color_scheme(),
                        true,
                    ) {
                        Ok(_) => {
                            self.active_tab_mut().memory_state = TabMemoryState::Active;
                        }
                        Err(err) => {
                            error!(?err, %url, "Failed to navigate WebView2 tab");
                        }
                    }
                }
                self.sync_active_webview();
                self.persist_session();
                operation::focus(Id::new(BLUR_TARGET_ID))
            }
            PageTarget::Internal(page) => {
                self.anim.loading.reset();
                if let Some(pool) = &mut self.pool {
                    pool.discard(tab_id);
                }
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
                                self.detected_profiles = discover_browser_profiles();
                                self.selected_profile_idx = 0;
                            }
                            self.refresh_import_caches();
                        }
                        operation::focus(Id::new(BLUR_TARGET_ID))
                    }
                    InternalPage::About => operation::focus(Id::new(BLUR_TARGET_ID)),
                };
                Task::batch([focus_task, self.trim_memory_async()])
            }
        }
    }

    fn toggle_palette(&mut self) -> Task<Message> {
        self.downloads_open = false;
        self.menu_open = false;
        self.unfocus_address_bar();
        if self.palette.is_open {
            self.palette.close();
            self.anim.close_palette(Instant::now());
            self.sync_active_webview();
            Task::none()
        } else {
            self.palette.open();
            self.anim.open_palette(Instant::now());
            self.refresh_palette_db_hits();
            self.sync_active_webview();
            if let Some(hwnd) = self.hwnd {
                focus_window(hwnd);
            }
            operation::focus(Id::new(PALETTE_INPUT_ID))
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
            PaletteCommand::OpenDownloads => {
                self.open_or_focus_internal_page(InternalPage::Downloads)
            }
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
                self.detected_profiles = discover_browser_profiles();
                if self.selected_profile_idx >= self.detected_profiles.len() {
                    self.selected_profile_idx = 0;
                }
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
        // Keep WebView2 LIVE and visible while `[•••]` Menu or Downloads panel is docked!
        // Hide WebView2 for the centered `Ctrl+K` Command Palette, Internal pages, or crashed tab recovery.
        let show_web = !self.palette.is_open
            && self.active_tab().target.is_web()
            && !self.active_tab().crashed;
        let active_id = self.active_tab().id;

        if !show_web {
            if let Some(pool) = &self.pool {
                pool.hide_all();
            }
            *self.active_controller.borrow_mut() = None;
            return;
        }

        if let (Some(pool), Some(bounds)) = (&self.pool, self.current_viewport_bounds()) {
            let controller = pool.show_only(Some(active_id), bounds);
            if controller.is_some() {
                self.active_tab_mut().memory_state = TabMemoryState::Active;
            }
            *self.active_controller.borrow_mut() = controller;
        }
    }

    fn sync_titlebar_hit_test(&self) {
        update_titlebar_metrics(self.current_metrics());
    }

    fn attach_native_window_and_pool(&mut self, raw_hwnd: u64) {
        if self.hwnd.is_some() {
            return;
        }

        let hwnd = HWND(raw_hwnd as usize as *mut c_void);
        self.hwnd = Some(hwnd);

        let eco = self.eco_active();
        let dwm_theme = match self.config.theme {
            ThemeMode::Dark => DwmThemeConfig::geist_dark(),
            ThemeMode::Light => DwmThemeConfig::geist_light(),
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

        let resize_ctrl = Rc::clone(&self.active_controller);
        set_resize_callback(Box::new(move |new_geom| {
            if let Some(ctrl) = resize_ctrl.borrow().as_ref() {
                WebView2Engine::apply_controller_viewport(ctrl, new_geom.viewport_rect(), false);
            }
        }));

        let move_ctrl = Rc::clone(&self.active_controller);
        set_move_callback(Box::new(move || {
            if let Some(ctrl) = move_ctrl.borrow().as_ref() {
                WebView2Engine::notify_parent_moved(ctrl);
            }
        }));

        let user_data_dir = self
            .storage
            .as_ref()
            .map_or_else(std::env::temp_dir, |p| p.webview2_data.clone());

        let tx = self.event_tx.clone();
        let on_event = Arc::new(move |evt: TabEngineEvent| {
            let _ = tx.unbounded_send(evt);
        });

        self.pool = Some(WebView2Pool::new(
            hwnd,
            user_data_dir,
            cfg!(debug_assertions),
            self.config
                .effective_renderer_limit(self.hardware.is_low_spec),
            eco,
            Arc::clone(&self.adblock),
            on_event,
        ));

        info!(
            layout = ?self.config.layout,
            restored_tabs = self.tabs.len(),
            "Initialized Velo with dual layout, SQLite WAL, AdblockEngine, and lazy WebView2Pool"
        );

        if let PageTarget::Web(url) = self.active_tab().target.clone() {
            let active_id = self.active_tab().id;
            if let (Some(bounds), Some(pool)) = (self.current_viewport_bounds(), &mut self.pool) {
                self.anim.loading.start(Instant::now());
                match pool.ensure_tab(
                    active_id,
                    &url,
                    bounds,
                    self.config.effective_web_color_scheme(),
                    false,
                ) {
                    Ok(_) => {
                        self.active_tab_mut().memory_state = TabMemoryState::Active;
                    }
                    Err(err) => {
                        error!(?err, %url, "Failed to initialize startup WebView2 tab");
                    }
                }
            }
            self.sync_active_webview();
        }
    }
}

fn sample_memory_async(wv_pid: Option<u32>) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                let _ = tx.send(measure_browser_memory_tree(wv_pid));
            });
            rx.await.unwrap_or_default()
        },
        Message::MemorySampled,
    )
}

fn check_updates_async(manual: bool, initial_delay: Duration) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                if !initial_delay.is_zero() {
                    std::thread::sleep(initial_delay);
                }
                let current_version = env!("CARGO_PKG_VERSION");
                let repo_url = env!("CARGO_PKG_REPOSITORY");
                let outcome = match parse_github_owner_repo(repo_url) {
                    Some((owner, repo)) => {
                        let path = format!("/repos/{owner}/{repo}/releases/latest");
                        let ua = format!("Velo/{current_version}");
                        match https_get_json("api.github.com", &path, &ua, UPDATE_HTTP_TIMEOUT_MS) {
                            Ok((status, body)) => {
                                parse_github_release_response(status, &body, current_version)
                            }
                            Err(err) => UpdateCheckOutcome::Failed(err),
                        }
                    }
                    None => UpdateCheckOutcome::Failed(String::from(
                        "Invalid repository URL in Cargo.toml",
                    )),
                };
                let _ = tx.send(outcome);
            });
            let outcome = rx
                .await
                .unwrap_or_else(|_| UpdateCheckOutcome::Failed(String::from("Cancelled")));
            (manual, outcome)
        },
        |(manual, outcome)| Message::UpdateCheckCompleted { manual, outcome },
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
        && ch.eq_ignore_ascii_case("d")
    {
        return Some(Message::FocusAddressBar);
    }

    if modifiers.control()
        && modifiers.shift()
        && !modifiers.alt()
        && let Key::Character(ch) = key
    {
        return match ch.as_str().to_ascii_lowercase().as_str() {
            "t" => Some(Message::ReopenClosedTab),
            "r" => Some(Message::HardReload),
            "i" => Some(Message::OpenDevTools),
            "o" => Some(Message::NavigateCurrent(String::from("velo://newtab"))),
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
            "b" => Some(Message::ToggleSidebar),
            "t" => Some(Message::NewTab),
            "w" => Some(Message::CloseActiveTab),
            "r" => Some(Message::Reload),
            "d" => Some(Message::ToggleBookmarkActive),
            "h" => Some(Message::OpenHistory),
            "j" => Some(Message::OpenDownloadsPage),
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

fn download_and_verify_update_async(rel: UpdateReleaseInfo) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                let res = perform_verified_update_download(&rel);
                let _ = tx.send(res);
            });
            rx.await
                .unwrap_or_else(|_| Err(String::from("Update worker cancelled")))
        },
        Message::UpdateInstallCompleted,
    )
}

fn perform_verified_update_download(rel: &UpdateReleaseInfo) -> Result<PathBuf, String> {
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

    // 2. Download installer binary to isolated temp directory.
    let update_dir = std::env::temp_dir().join("velo-update");
    std::fs::create_dir_all(&update_dir).map_err(|e| format!("create temp dir failed: {e}"))?;
    let dest_path = update_dir.join(safe_name);
    let _ = https_download_to_file(
        &rel.download_url,
        &dest_path,
        &ua,
        UPDATE_DOWNLOAD_TIMEOUT_MS,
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
