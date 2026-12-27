//! Engine-agnostic `RenderEngine` abstraction so the browser core can swap
//! WebView2 for another embedded engine in the future without touching UI logic.

use std::path::PathBuf;
use std::sync::Arc;
use thiserror::Error;
use velo_adblock::AdblockEngine;
use velo_core::WebColorScheme;

/// Browser-level keyboard shortcuts intercepted even when WebView2 owns Win32 focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserShortcut {
    FocusAddressBar,
    TogglePalette,
    NewTab,
    CloseTab,
    ReopenClosedTab,
    NextTab,
    PrevTab,
    JumpToTab(usize),
    JumpToLastTab,
    BookmarkPage,
    OpenHistory,
    OpenBookmarks,
    OpenDownloads,
    OpenExtensions,
    OpenSettings,
    ToggleSidebar,
    ToggleCompactMode,
    ToggleBookmarksBar,
    ToggleSplitView,
    SplitHorizontal,
    SplitVertical,
    FindInPage,
    TabSearch,
    NewPrivateWindow,
    SwitchWorkspace(usize),
    ToggleFullscreen,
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
    QuitApp,
}

/// Lifecycle state of an active or completed file download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStatus {
    InProgress,
    Completed,
    Interrupted,
}

/// Real-time download progress event streamed from WebView2 `ICoreWebView2DownloadOperation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadUpdate {
    pub download_id: u64,
    pub url: String,
    pub file_path: PathBuf,
    pub received_bytes: u64,
    pub total_bytes: Option<u64>,
    pub status: DownloadStatus,
}

/// Why a main document could not be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadErrorKind {
    HostNotFound,
    Offline,
    ConnectionFailed,
    Timeout,
    Tls,
    Blocked,
    InvalidUrl,
    RedirectLoop,
    UnsupportedContent,
    Other,
}

/// Asynchronous notifications pushed from a render engine viewport back to the UI shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    UrlChanged(String),
    TitleChanged(String),
    LoadStarted,
    LoadFinished,
    FullScreenChanged(bool),
    AudibleChanged(bool),
    ProcessFailed,
    NewTabRequested {
        url: String,
        background: bool,
    },
    GlanceRequested(String),
    FindResult {
        active_match: u32,
        total_matches: u32,
    },
    AdBlocked,
    ExtensionLoaded {
        local_id: String,
        runtime_id: Option<String>,
        error: Option<String>,
    },
    WebViewFocused,
    Shortcut(BrowserShortcut),
    Download(DownloadUpdate),
    /// A main-document load failed. The shell shows its error page instead of the viewport.
    LoadFailed {
        url: String,
        kind: LoadErrorKind,
        detail: String,
    },
    /// Emitted when a page requests an external proprietary DRM key system
    /// (e.g. `com.widevine.alpha` or `com.microsoft.playready`) that is not handled locally.
    DrmFallbackRequested {
        origin: String,
        url: String,
        key_system: String,
    },
}

/// Callback invoked on engine navigation, title updates, downloads, and accelerators.
pub type EngineEventCallback = Arc<dyn Fn(EngineEvent) + Send + Sync>;

/// Physical pixel bounds of a web viewport relative to its parent `HWND` client area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewportBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl ViewportBounds {
    #[must_use]
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// Initialization parameters for creating a new engine viewport instance.
#[derive(Clone)]
pub struct EngineConfig {
    pub initial_url: String,
    pub user_data_dir: PathBuf,
    pub bounds: ViewportBounds,
    pub color_scheme: WebColorScheme,
    pub devtools_enabled: bool,
    pub initially_visible: bool,
    pub renderer_process_limit: u32,
    pub eco_mode: bool,
    pub in_private: bool,
    pub adblock: Option<Arc<AdblockEngine>>,
    pub on_event: Option<EngineEventCallback>,
}

/// Errors produced by a `RenderEngine` backend (platform- and backend-agnostic).
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("parent window HWND is invalid or null")]
    InvalidParentHwnd,
    #[error("engine initialization failed: {0}")]
    InitFailed(String),
    #[error("navigation to `{url}` failed: {reason}")]
    NavigationFailed { url: String, reason: String },
    #[error("bounds update failed: {0}")]
    BoundsFailed(String),
    #[error("theme update failed: {0}")]
    ThemeFailed(String),
    #[error("network transport error: {0}")]
    Transport(String),
    #[error("render pipeline error: {0}")]
    Render(String),
    #[error("backend operation `{operation}` failed: {message}")]
    Backend {
        operation: &'static str,
        message: String,
    },
}

impl EngineError {
    /// Constructs a backend-agnostic operation error from any displayable error value.
    #[must_use]
    pub fn backend(operation: &'static str, err: impl std::fmt::Display) -> Self {
        Self::Backend {
            operation,
            message: err.to_string(),
        }
    }
}

pub type EngineResult<T> = Result<T, EngineError>;

/// Pointer button identifier for `EngineInputSink`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Primary,
    Secondary,
    Middle,
}

/// Optional input routing contract for native engines receiving pointer/wheel/keyboard events.
pub trait EngineInputSink {
    fn on_pointer_move(&self, x: f32, y: f32) -> EngineResult<()>;
    fn on_pointer_down(&self, x: f32, y: f32, button: MouseButton) -> EngineResult<()>;
    fn on_pointer_up(&self, x: f32, y: f32, button: MouseButton) -> EngineResult<()>;
    fn on_wheel(&self, delta_x: f32, delta_y: f32) -> EngineResult<()>;
    fn on_key(&self, key: &str, pressed: bool) -> EngineResult<()>;
}

/// Lightweight serializable tab state preserved across zero-RAM hard discard & lazy restore.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TabRestoreSnapshot {
    pub url: String,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub controls: Vec<RestoreControl>,
    pub media_time_secs: Option<f64>,
    pub history_urls: Vec<String>,
    pub history_index: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RestoreControl {
    pub tag: String,
    pub index: usize,
    pub id: String,
    pub name: String,
    pub kind: String,
    pub value: Option<String>,
    pub checked: Option<bool>,
    pub selected: Option<usize>,
}

/// Optional state-preservation contract for hard-discard and lazy-restore cycles.
pub trait EngineStateSnapshot {
    fn capture_snapshot(&self) -> EngineResult<TabRestoreSnapshot>;
    fn restore_snapshot(&self, snapshot: &TabRestoreSnapshot) -> EngineResult<()>;
}

/// Lightweight trait abstracting a single web viewport instance.
pub trait RenderEngine {
    /// Navigates the viewport to the given URL.
    fn navigate(&self, url: &str) -> EngineResult<()>;

    /// Reloads the current document.
    fn reload(&self) -> EngineResult<()>;

    /// Navigates back in session history if available.
    fn go_back(&self) -> EngineResult<()>;

    /// Navigates forward in session history if available.
    fn go_forward(&self) -> EngineResult<()>;

    /// Updates the child viewport rectangle in physical pixels.
    fn set_bounds(&self, bounds: ViewportBounds) -> EngineResult<()>;

    /// Shows or hides the child viewport (used for Internal pages and modal airspace).
    fn set_visible(&self, visible: bool) -> EngineResult<()>;

    /// Updates the engine color scheme (`prefers-color-scheme`) dynamically.
    fn set_color_scheme(&self, scheme: WebColorScheme) -> EngineResult<()>;

    /// Hints the engine to aggressively shrink memory caches (`low_memory = true` for background tabs).
    fn set_low_memory_mode(&self, low_memory: bool) -> EngineResult<()>;

    /// Stage 1 Hybrid Suspension: suspends script timers & reduces memory while keeping DOM.
    fn try_suspend(&self) -> EngineResult<()>;

    /// Resumes a soft-suspended viewport immediately.
    fn resume(&self) -> EngineResult<()>;

    /// Returns the OS process ID of the backing browser/renderer host if available.
    fn browser_process_id(&self) -> Option<u32>;

    /// Returns the currently loaded URL if available.
    fn current_url(&self) -> Option<String>;
}
