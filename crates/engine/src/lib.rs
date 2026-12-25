//! Render engine abstraction (`RenderEngine`), single-tab Microsoft Edge WebView2
//! implementation (`WebView2Engine`), and multi-tab lazy/shared-environment pool
//! (`WebView2Pool`) with `adblock-rust` `WebResourceRequested`, live downloads, and
//! low-RAM hybrid suspension.

pub mod pool;
pub mod traits;
pub mod webview2;

pub use pool::{TabEngineEvent, TabEventCallback, WebView2Pool};
pub use traits::{
    BrowserShortcut, DownloadStatus, DownloadUpdate, EngineConfig, EngineError, EngineEvent,
    EngineEventCallback, EngineResult, RenderEngine, ViewportBounds,
};
pub use webview2::{HwndWindowHandle, WebView2Engine};
pub use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller as WebView2Controller;
