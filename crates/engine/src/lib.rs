//! Render engine abstraction (`RenderEngine`), single-tab Microsoft Edge WebView2
//! implementation (`WebView2Engine`), and multi-tab lazy/shared-environment pool
//! (`WebView2Pool`) with `adblock-rust` `WebResourceRequested`, live downloads, and
//! low-RAM hybrid suspension.

pub mod drm_fallback;
pub mod pool;
pub mod traits;
pub mod webview2;

pub use drm_fallback::{
    DrmEnvironmentBackend, DrmOriginCache, EngineBackendKind, NavigationRoute, TransferredCookie,
    WebView2PoolDrmAdapter, ZeroResidueDrmManager, extract_origin_from_url,
};
pub use pool::{TabEngineEvent, TabEventCallback, WebView2Pool};
pub use traits::{
    BrowserShortcut, DownloadStatus, DownloadUpdate, EngineConfig, EngineError, EngineEvent,
    EngineEventCallback, EngineInputSink, EngineResult, EngineStateSnapshot, LoadErrorKind,
    MouseButton, RenderEngine, TabRestoreSnapshot, ViewportBounds,
};
pub use webview2::{HwndWindowHandle, WebView2Engine};
pub use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller as WebView2Controller;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabPressure {
    Normal,
    Low,
    HardDiscard,
}

#[must_use]
pub fn tab_pressure(
    pressure: velo_core::MemoryPressure,
    foreground: bool,
    busy: bool,
    idle: std::time::Duration,
) -> TabPressure {
    use velo_core::MemoryPressure;
    if foreground || busy || pressure == MemoryPressure::Normal {
        return TabPressure::Normal;
    }
    if pressure == MemoryPressure::Critical && idle.as_secs() >= 60 {
        TabPressure::HardDiscard
    } else {
        TabPressure::Low
    }
}

#[test]
fn pressure_protects_foreground_and_playback() {
    use velo_core::MemoryPressure::{Critical, Moderate};
    let idle = std::time::Duration::from_secs(60);
    assert_eq!(tab_pressure(Moderate, false, false, idle), TabPressure::Low);
    assert_eq!(
        tab_pressure(Critical, true, false, idle),
        TabPressure::Normal
    );
    assert_eq!(
        tab_pressure(Critical, false, true, idle),
        TabPressure::Normal
    );
    assert_eq!(
        tab_pressure(Critical, false, false, idle),
        TabPressure::HardDiscard
    );
}
