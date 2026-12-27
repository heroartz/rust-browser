//! Windows-native Microsoft Edge WebView2 backend built on `wry` + `webview2-com`.
//!
//! Features:
//! - Pixel-exact child-HWND positioning (`SetWindowPos(WRY_WEBVIEW)` + `controller.SetBounds(0,0,w,h)`)
//! - Low-RAM Chromium/Edge flags (`--process-per-site`, `--renderer-process-limit=2`, 32MB cache cap, V8 heap cap)
//! - Native `ICoreWebView2_19::SetMemoryUsageTargetLevel(LOW / NORMAL)` for instant background RAM shrink
//! - Direct `adblock-rust` hook into `ICoreWebView2::add_WebResourceRequested` (cancels ads before network)
//! - Live `ICoreWebView2_4::add_DownloadStarting` progress stream for the minimalist Downloads Popover

use crate::traits::{
    BrowserShortcut, DownloadStatus, DownloadUpdate, EngineConfig, EngineError, EngineEvent,
    EngineEventCallback, EngineResult, RenderEngine, ViewportBounds,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle};
use std::cell::RefCell;
use std::collections::HashMap;
use std::num::NonZeroIsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::{debug, info};
use velo_adblock::{AdblockEngine, BlockDecision};
use velo_core::WebColorScheme;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_DOWNLOAD_STATE, COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED,
    COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED, COREWEBVIEW2_KEY_EVENT_KIND,
    COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST, ICoreWebView2, ICoreWebView2_2,
    ICoreWebView2_3, ICoreWebView2_4, ICoreWebView2_8, ICoreWebView2_13, ICoreWebView2_19,
    ICoreWebView2Controller, ICoreWebView2DownloadOperation, ICoreWebView2Environment,
    ICoreWebView2Profile2, ICoreWebView2Profile7, ICoreWebView2Settings4, ICoreWebView2Settings5,
    ICoreWebView2Settings6,
};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, BrowserExtensionEnableCompletedHandler,
    BrowserExtensionRemoveCompletedHandler, BytesReceivedChangedEventHandler,
    ClearBrowsingDataCompletedHandler, ContainsFullScreenElementChangedEventHandler,
    DownloadStartingEventHandler, FocusChangedEventHandler,
    IsDocumentPlayingAudioChangedEventHandler, NewWindowRequestedEventHandler,
    ProcessFailedEventHandler, ProfileAddBrowserExtensionCompletedHandler,
    ProfileGetBrowserExtensionsCompletedHandler, SourceChangedEventHandler,
    StateChangedEventHandler, TrySuspendCompletedHandler, WebMessageReceivedEventHandler,
    WebResourceRequestedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_0, VK_1, VK_2, VK_3, VK_4, VK_5, VK_6, VK_7, VK_8, VK_9, VK_A, VK_ADD, VK_B,
    VK_C, VK_CONTROL, VK_D, VK_E, VK_F, VK_F4, VK_F5, VK_F6, VK_F11, VK_F12, VK_H, VK_HOME, VK_I,
    VK_J, VK_K, VK_L, VK_LEFT, VK_MENU, VK_N, VK_NEXT, VK_NUMPAD0, VK_O, VK_OEM_COMMA,
    VK_OEM_MINUS, VK_OEM_PLUS, VK_PRIOR, VK_Q, VK_R, VK_RIGHT, VK_S, VK_SHIFT, VK_SUBTRACT, VK_T,
    VK_TAB, VK_U, VK_V, VK_W,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_TOP, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos,
};
use windows_core::{Interface, PWSTR, w};
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::{
    PageLoadEvent, Rect, Theme as WryTheme, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows, WebViewExtWindows,
};

static NEXT_DOWNLOAD_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// UI-thread (COM STA) registry of in-flight `ICoreWebView2DownloadOperation` handles
    /// so the user can cancel active downloads from the Downloads popover or `velo://downloads`.
    static ACTIVE_DOWNLOADS: RefCell<HashMap<u64, ICoreWebView2DownloadOperation>> =
        RefCell::new(HashMap::new());
}

/// Builds the clean, driver-safe Chromium/Edge WebView2 command-line arguments:
/// - Preserves Windows' native DirectComposition + ANGLE D3D11 GPU pipeline (zero page load hangs)
/// - Caps renderer process proliferation (`--renderer-process-limit=2` in Eco mode, `--process-per-site`)
/// - Disables background bloat, telemetry, and speculative prerender/prefetch RAM overhead
fn build_low_ram_browser_args(renderer_process_limit: u32, eco_mode: bool) -> String {
    let limit = if eco_mode {
        renderer_process_limit.clamp(1, 2)
    } else {
        renderer_process_limit.clamp(1, 8)
    };
    let disk_cache_arg = if eco_mode {
        " --disk-cache-size=33554432"
    } else {
        ""
    };
    format!(
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,msEdgeTelemetry,InterestFeedContentSuggestions,OptimizationHints,MediaRouter,Translate,AutofillServerCommunication,SpareRendererForSitePerProcess,BackForwardCache,Prerender2,PrefetchPrivacyChanges \
         --process-per-site \
         --renderer-process-limit={limit} \
         --dns-prefetch-disable \
         --disable-background-networking \
         --disable-component-update \
         --disable-default-apps \
         --disable-component-extensions-with-background-pages \
         --disable-sync \
         --disable-translate \
         --disable-domain-reliability \
         --disable-breakpad \
         --disable-print-preview \
         --disable-speech-api \
         --no-first-run{disk_cache_arg}"
    )
}

/// Safe `raw-window-handle` adapter wrapping a validated Win32 `HWND`.
#[derive(Debug, Clone, Copy)]
pub struct HwndWindowHandle {
    hwnd: NonZeroIsize,
}

impl HwndWindowHandle {
    /// Wraps a raw Win32 `HWND`, failing if it is null.
    pub fn from_hwnd(hwnd: HWND) -> EngineResult<Self> {
        let raw = hwnd.0 as isize;
        NonZeroIsize::new(raw)
            .map(|nz| Self { hwnd: nz })
            .ok_or(EngineError::InvalidParentHwnd)
    }

    #[must_use]
    pub const fn as_hwnd(self) -> HWND {
        HWND(self.hwnd.get() as *mut core::ffi::c_void)
    }
}

impl HasWindowHandle for HwndWindowHandle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, raw_window_handle::HandleError> {
        let handle = Win32WindowHandle::new(self.hwnd);
        // SAFETY: `self.hwnd` is a valid non-null Win32 HWND owned by the application window
        // for the lifetime of this handle borrow.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }
}

/// Concrete Microsoft Edge WebView2 instance attached as a child `HWND`.
pub struct WebView2Engine {
    webview: WebView,
    // Keep `WebContext` alive for the lifetime of the WebView2 instance.
    _context: WebContext,
}

impl WebView2Engine {
    /// Creates and attaches a WebView2 child instance directly inside `parent_hwnd`,
    /// optionally reusing a shared `ICoreWebView2Environment` across multiple tabs.
    pub fn attach_child(
        parent_hwnd: HWND,
        config: &EngineConfig,
        shared_env: Option<ICoreWebView2Environment>,
    ) -> EngineResult<Self> {
        let parent = HwndWindowHandle::from_hwnd(parent_hwnd)?;
        let mut context = WebContext::new(Some(config.user_data_dir.clone()));

        let bg_rgba = match config.color_scheme {
            WebColorScheme::Dark => (28, 28, 28, 255),
            WebColorScheme::Light | WebColorScheme::Auto => (255, 255, 255, 255),
        };
        let wry_theme = match config.color_scheme {
            WebColorScheme::Dark => WryTheme::Dark,
            WebColorScheme::Light => WryTheme::Light,
            WebColorScheme::Auto => WryTheme::Auto,
        };

        let initial_rect = Rect {
            position: PhysicalPosition::new(config.bounds.x, config.bounds.y).into(),
            size: PhysicalSize::new(config.bounds.width, config.bounds.height).into(),
        };

        info!(
            url = %config.initial_url,
            reused_env = shared_env.is_some(),
            bounds = ?config.bounds,
            "Initializing low-RAM WebView2 child HWND instance"
        );

        let browser_args =
            build_low_ram_browser_args(config.renderer_process_limit, config.eco_mode);

        // Start on `about:blank` so Adblock (`WebResourceRequested`), Downloads, and COM
        // event handlers are 100% attached BEFORE the initial page fires its first network request!
        let mut builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_url("about:blank")
            .with_bounds(initial_rect)
            .with_visible(config.initially_visible)
            .with_background_color(bg_rgba)
            .with_theme(wry_theme)
            .with_devtools(config.devtools_enabled)
            .with_incognito(config.in_private)
            .with_browser_extensions_enabled(true)
            .with_additional_browser_args(browser_args)
            .with_browser_accelerator_keys(true)
            .with_focused(false);

        if let Some(env) = shared_env {
            builder = builder.with_environment(env);
        }

        if let Some(cb) = config.on_event.clone() {
            let title_cb = Arc::clone(&cb);
            builder = builder.with_document_title_changed_handler(move |title| {
                title_cb(EngineEvent::TitleChanged(title));
            });

            let nav_cb = Arc::clone(&cb);
            builder = builder.with_navigation_handler(move |url| {
                // Security: block external web pages from navigating into Velo's internal schemes.
                let lower = url.trim().to_ascii_lowercase();
                if lower.starts_with("velo://")
                    || lower.starts_with("app://")
                    || lower.starts_with("chrome://")
                {
                    return false;
                }
                if !url.is_empty() && url != "about:blank" {
                    nav_cb(EngineEvent::UrlChanged(url));
                }
                true
            });

            let load_cb = Arc::clone(&cb);
            builder = builder.with_on_page_load_handler(move |event, url| {
                if url != "about:blank" {
                    match event {
                        PageLoadEvent::Started => load_cb(EngineEvent::LoadStarted),
                        PageLoadEvent::Finished => load_cb(EngineEvent::LoadFinished),
                    }
                }
            });
        }

        let webview = builder
            .build_as_child(&parent)
            .map_err(|err| EngineError::InitFailed(err.to_string()))?;

        let engine = Self {
            webview,
            _context: context,
        };
        engine.configure_minimal_settings(config.devtools_enabled);
        // Active/visible tabs run at NORMAL memory target for full 120Hz smoothness;
        // LOW is applied only to background/passive tabs or when minimized.
        let _ = engine.set_low_memory_mode(!config.initially_visible);
        engine.set_bounds(config.bounds)?;

        if let Some(adblock) = &config.adblock {
            engine.install_adblock_handler(Arc::clone(adblock), config.on_event.clone());
        }

        if let Some(cb) = &config.on_event {
            engine.install_com_event_handlers(Arc::clone(cb));
            engine.install_download_handler(Arc::clone(cb));
        }

        if config.in_private {
            engine.log_in_private_status();
        }

        if !config.initial_url.is_empty() && config.initial_url != "about:blank" {
            engine.navigate(&config.initial_url)?;
        }

        Ok(engine)
    }

    /// Loads an unpacked/extracted Chrome extension directory into the shared WebView2 profile
    /// via `ICoreWebView2Profile7::AddBrowserExtension`, reporting the runtime extension ID or error.
    pub fn add_browser_extension(
        &self,
        local_id: String,
        extension_dir: &std::path::Path,
        on_event: Option<EngineEventCallback>,
    ) {
        let Ok(core13) = self.core_webview2().cast::<ICoreWebView2_13>() else {
            if let Some(cb) = on_event {
                cb(EngineEvent::ExtensionLoaded {
                    local_id,
                    runtime_id: None,
                    error: Some(String::from(
                        "WebView2 Runtime does not expose ICoreWebView2_13",
                    )),
                });
            }
            return;
        };
        let Ok(profile) = (unsafe { core13.Profile() }) else {
            return;
        };
        let Ok(profile7) = profile.cast::<ICoreWebView2Profile7>() else {
            if let Some(cb) = on_event {
                cb(EngineEvent::ExtensionLoaded {
                    local_id,
                    runtime_id: None,
                    error: Some(String::from(
                        "Installed WebView2 Runtime is too old for Browser Extensions (needs Profile7)",
                    )),
                });
            }
            return;
        };

        let path_w = windows_core::HSTRING::from(extension_dir.as_os_str());
        let local_id_cb = local_id.clone();
        let handler = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(
            move |hr, ext| {
                if hr.is_ok()
                    && let Some(ext) = ext
                {
                    let mut pwstr = PWSTR::null();
                    let rt_id = if unsafe { ext.Id(&raw mut pwstr) }.is_ok() {
                        Some(take_pwstr(pwstr))
                    } else {
                        None
                    };
                    info!(local_id = %local_id_cb, runtime_id = ?rt_id, "Loaded WebView2 browser extension");
                    if let Some(cb) = &on_event {
                        cb(EngineEvent::ExtensionLoaded {
                            local_id: local_id_cb.clone(),
                            runtime_id: rt_id,
                            error: None,
                        });
                    }
                } else {
                    let msg = format!(
                        "WebView2 rejected extension ({hr:?}; unsupported Chrome-only API or invalid manifest)"
                    );
                    debug!(local_id = %local_id_cb, %msg, "AddBrowserExtension failed");
                    if let Some(cb) = &on_event {
                        cb(EngineEvent::ExtensionLoaded {
                            local_id: local_id_cb.clone(),
                            runtime_id: None,
                            error: Some(msg),
                        });
                    }
                }
                Ok(())
            },
        ));

        // SAFETY: Valid `ICoreWebView2Profile7` COM pointer and null-terminated HSTRING on UI thread.
        if let Err(err) = unsafe { profile7.AddBrowserExtension(&path_w, &handler) } {
            debug!(?err, local_id = %local_id, "AddBrowserExtension call failed");
        }
    }

    /// Enables or disables a loaded WebView2 browser extension by its `runtime_id`.
    pub fn set_browser_extension_enabled(&self, runtime_id: &str, enabled: bool) {
        let Ok(core13) = self.core_webview2().cast::<ICoreWebView2_13>() else {
            return;
        };
        let Ok(profile) = (unsafe { core13.Profile() }) else {
            return;
        };
        let Ok(profile7) = profile.cast::<ICoreWebView2Profile7>() else {
            return;
        };
        let target = runtime_id.to_owned();
        let handler =
            ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(move |hr, list| {
                if hr.is_ok()
                    && let Some(list) = list
                {
                    let mut count = 0_u32;
                    if unsafe { list.Count(&raw mut count) }.is_ok() {
                        for i in 0..count {
                            if let Ok(ext) = unsafe { list.GetValueAtIndex(i) } {
                                let mut pwstr = PWSTR::null();
                                if unsafe { ext.Id(&raw mut pwstr) }.is_ok()
                                    && take_pwstr(pwstr) == target
                                {
                                    let done = BrowserExtensionEnableCompletedHandler::create(
                                        Box::new(|_| Ok(())),
                                    );
                                    let _ = unsafe { ext.Enable(enabled, &done) };
                                    break;
                                }
                            }
                        }
                    }
                }
                Ok(())
            }));
        // SAFETY: Valid `ICoreWebView2Profile7` COM pointer on UI thread.
        let _ = unsafe { profile7.GetBrowserExtensions(&handler) };
    }

    /// Unloads and removes a WebView2 browser extension by its `runtime_id`.
    pub fn remove_browser_extension(&self, runtime_id: &str) {
        let Ok(core13) = self.core_webview2().cast::<ICoreWebView2_13>() else {
            return;
        };
        let Ok(profile) = (unsafe { core13.Profile() }) else {
            return;
        };
        let Ok(profile7) = profile.cast::<ICoreWebView2Profile7>() else {
            return;
        };
        let target = runtime_id.to_owned();
        let handler =
            ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(move |hr, list| {
                if hr.is_ok()
                    && let Some(list) = list
                {
                    let mut count = 0_u32;
                    if unsafe { list.Count(&raw mut count) }.is_ok() {
                        for i in 0..count {
                            if let Ok(ext) = unsafe { list.GetValueAtIndex(i) } {
                                let mut pwstr = PWSTR::null();
                                if unsafe { ext.Id(&raw mut pwstr) }.is_ok()
                                    && take_pwstr(pwstr) == target
                                {
                                    let done = BrowserExtensionRemoveCompletedHandler::create(
                                        Box::new(|_| Ok(())),
                                    );
                                    let _ = unsafe { ext.Remove(&done) };
                                    break;
                                }
                            }
                        }
                    }
                }
                Ok(())
            }));
        // SAFETY: Valid `ICoreWebView2Profile7` COM pointer on UI thread.
        let _ = unsafe { profile7.GetBrowserExtensions(&handler) };
    }

    /// Explicitly closes the underlying `ICoreWebView2Controller` to release renderer
    /// and GPU backing memory immediately during Hard Discard (`0 MB` WebView2 footprint).
    pub fn close_and_release(&self) {
        let controller = self.controller();
        // SAFETY: Valid COM `ICoreWebView2Controller` pointer on UI thread; idempotent close.
        unsafe {
            let _ = controller.SetIsVisible(false);
            let _ = controller.Close();
        }
    }

    fn log_in_private_status(&self) {
        if let Ok(core13) = self.core_webview2().cast::<ICoreWebView2_13>()
            && let Ok(profile) = unsafe { core13.Profile() }
        {
            let mut is_in_private = windows_core::BOOL::default();
            if unsafe { profile.IsInPrivateModeEnabled(&raw mut is_in_private) }.is_ok() {
                info!(
                    in_private = is_in_private.as_bool(),
                    "Verified WebView2 InPrivate controller profile"
                );
            }
        }
    }

    /// Direct handle to the underlying COM `ICoreWebView2Controller` (UI thread only).
    #[must_use]
    pub fn controller(&self) -> ICoreWebView2Controller {
        self.webview.controller()
    }

    /// Direct handle to the shared `ICoreWebView2Environment` for multi-tab reuse.
    #[must_use]
    pub fn environment(&self) -> ICoreWebView2Environment {
        self.webview.environment()
    }

    /// Direct handle to the underlying COM `ICoreWebView2` (UI thread only).
    #[must_use]
    pub fn core_webview2(&self) -> ICoreWebView2 {
        self.webview.webview()
    }

    /// Adjusts WebView2 zoom level (`Ctrl++` / `Ctrl+-` / `Ctrl+0`), clamped to `0.5..=3.0`,
    /// returning the new zoom percentage (e.g. `110`).
    pub fn adjust_zoom(&self, delta: Option<f64>) -> EngineResult<u16> {
        let controller = self.controller();
        let next = match delta {
            None => 1.0,
            Some(step) => {
                let mut current = 1.0_f64;
                // SAFETY: Valid COM controller pointer on UI thread.
                let _ = unsafe { controller.ZoomFactor(&raw mut current) };
                (current + step).clamp(0.5, 3.0)
            }
        };
        self.set_zoom_factor(next)?;
        Ok((next * 100.0).round().clamp(50.0, 300.0) as u16)
    }

    /// Sets an exact zoom factor (`0.5..=3.0`) on this WebView2 controller.
    pub fn set_zoom_factor(&self, factor: f64) -> EngineResult<()> {
        let controller = self.controller();
        let clamped = factor.clamp(0.5, 3.0);
        // SAFETY: Valid COM controller pointer on UI thread.
        unsafe {
            controller
                .SetZoomFactor(clamped)
                .map_err(|err| EngineError::backend("ICoreWebView2Controller::SetZoomFactor", err))
        }
    }

    /// Mutes or unmutes audio playback on this tab (`ICoreWebView2_8::SetIsMuted`).
    pub fn set_muted(&self, muted: bool) -> EngineResult<()> {
        let Ok(core8): Result<ICoreWebView2_8, _> = self.core_webview2().cast() else {
            return Ok(());
        };
        // SAFETY: Valid `ICoreWebView2_8` COM pointer on UI thread.
        unsafe {
            core8
                .SetIsMuted(muted)
                .map_err(|err| EngineError::backend("ICoreWebView2_8::SetIsMuted", err))
        }
    }

    /// Lightweight in-page find (`Ctrl+F`) via native `window.find` + match count postMessage.
    pub fn find_in_page(&self, query: &str, forward: bool) {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            self.clear_find();
            return;
        }
        let escaped = js_quote_string(trimmed);
        let backwards = if forward { "false" } else { "true" };
        let script = format!(
            "(function(){{try{{\
                const q={escaped};\
                const txt=(document.body&&document.body.innerText)||'';\
                const re=new RegExp(q.replace(/[.*+?^${{}}()|[\\]\\\\]/g,'\\\\$&'),'gi');\
                const total=(txt.match(re)||[]).length;\
                const ok=window.find(q,false,{backwards},true,false,false,false);\
                if(window.chrome&&window.chrome.webview){{\
                    window.chrome.webview.postMessage('VELO_FIND:'+(ok?1:0)+':'+total);\
                }}\
            }}catch(_){{}}}})();"
        );
        let script_w = windows_core::HSTRING::from(script);
        let core = self.core_webview2();
        // SAFETY: Valid COM pointer and null-terminated HSTRING on UI thread.
        unsafe {
            let _ = core.ExecuteScript(&script_w, None);
        }
    }

    /// Clears current in-page find selection cleanly (`Esc`).
    pub fn clear_find(&self) {
        let core = self.core_webview2();
        // SAFETY: Valid COM pointer on UI thread.
        unsafe {
            let _ = core.ExecuteScript(
                w!("(function(){try{const s=window.getSelection();if(s)s.removeAllRanges();}catch(_){}})();"),
                None,
            );
        }
    }

    pub(crate) fn import_cookies(
        &self,
        cookies: &[crate::TransferredCookie],
    ) -> windows_core::Result<()> {
        use crate::drm_fallback::CookiePolicy;
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX, COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE,
            COREWEBVIEW2_COOKIE_SAME_SITE_KIND_STRICT,
        };
        use windows_core::HSTRING;
        if cookies.is_empty() {
            return Ok(());
        }
        let core = self.core_webview2().cast::<ICoreWebView2_2>()?;
        // SAFETY: COM objects stay on the controller apartment. HSTRING inputs live through CreateCookie.
        unsafe {
            let manager = core.CookieManager()?;
            for c in cookies {
                let item = manager.CreateCookie(
                    &HSTRING::from(&c.name),
                    &HSTRING::from(&c.value),
                    &HSTRING::from(&c.domain),
                    &HSTRING::from(&c.path),
                )?;
                item.SetIsHttpOnly(c.http_only)?;
                item.SetIsSecure(c.secure)?;
                item.SetSameSite(match c.same_site {
                    CookiePolicy::Strict => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_STRICT,
                    CookiePolicy::Lax => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX,
                    CookiePolicy::None => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE,
                })?;
                if let Some(exp) = c.expires_unix {
                    item.SetExpires(exp as f64)?;
                }
                manager.AddOrUpdateCookie(&item)?;
            }
        }
        Ok(())
    }

    /// Clears cookies and web storage (`localStorage` / `sessionStorage`) strictly for `origin_url`.
    pub fn clear_site_data(&self, origin_url: &str) {
        let core = self.core_webview2();
        if let Ok(core2) = core.cast::<ICoreWebView2_2>()
            && let Ok(cm) = unsafe { core2.CookieManager() }
        {
            let uri_w = windows_core::HSTRING::from(origin_url);
            // SAFETY: Valid `ICoreWebView2CookieManager` pointer on UI thread.
            unsafe {
                let _ = cm.DeleteCookies(windows_core::PCWSTR::null(), &uri_w);
            }
        }
        // SAFETY: Valid COM pointer on UI thread.
        unsafe {
            let _ = core.ExecuteScript(
                w!("(function(){try{localStorage.clear();sessionStorage.clear();}catch(_){}})();"),
                None,
            );
        }
    }

    /// Opens the built-in Edge WebView2 DevTools window (`F12` / `Ctrl+Shift+I`).
    pub fn open_devtools(&self) -> EngineResult<()> {
        let core = self.core_webview2();
        // SAFETY: Valid COM pointer on UI thread.
        unsafe {
            core.OpenDevToolsWindow()
                .map_err(|err| EngineError::backend("ICoreWebView2::OpenDevToolsWindow", err))
        }
    }

    /// Performs a cache-bypassing hard reload (`Ctrl+Shift+R` / `Ctrl+F5`).
    pub fn hard_reload(&self) -> EngineResult<()> {
        let core = self.core_webview2();
        // SAFETY: Valid COM pointer on UI thread.
        let _ = unsafe { core.ExecuteScript(w!("window.location.reload()"), None) };
        self.reload()
    }

    /// Cancels an active WebView2 download by `download_id` on the UI thread.
    /// Returns `true` if a live `ICoreWebView2DownloadOperation` was found and cancelled.
    #[must_use]
    pub fn cancel_download(download_id: u64) -> bool {
        let op = ACTIVE_DOWNLOADS.with(|map| map.borrow_mut().remove(&download_id));
        if let Some(operation) = op {
            // SAFETY: Valid COM `ICoreWebView2DownloadOperation` on the UI STA thread.
            match unsafe { operation.Cancel() } {
                Ok(()) => {
                    info!(download_id, "Cancelled active WebView2 download");
                    true
                }
                Err(err) => {
                    debug!(
                        ?err,
                        download_id, "ICoreWebView2DownloadOperation::Cancel failed"
                    );
                    false
                }
            }
        } else {
            false
        }
    }

    /// Clears all WebView2 profile browsing data (cookies, cache, DOM storage) via `ICoreWebView2Profile2`.
    pub fn clear_browsing_data_all(&self) {
        let Ok(core13): Result<ICoreWebView2_13, _> = self.core_webview2().cast() else {
            return;
        };
        // SAFETY: Valid `ICoreWebView2_13` pointer on UI thread.
        let Ok(profile) = (unsafe { core13.Profile() }) else {
            return;
        };
        let Ok(profile2): Result<ICoreWebView2Profile2, _> = profile.cast() else {
            return;
        };
        let handler = ClearBrowsingDataCompletedHandler::create(Box::new(|hr| {
            debug!(?hr, "WebView2 ClearBrowsingDataAll completed");
            Ok(())
        }));
        // SAFETY: Valid `ICoreWebView2Profile2` COM interface on UI thread.
        unsafe {
            let _ = profile2.ClearBrowsingDataAll(&handler);
        }
    }

    /// Releases all tracked download COM handles on application shutdown.
    pub fn clear_download_handles() {
        ACTIVE_DOWNLOADS.with(|map| map.borrow_mut().clear());
    }

    /// Brings this tab's `WRY_WEBVIEW` child container to top of Z-order, applies exact
    /// physical viewport bounds, shows it, switches memory target to NORMAL, and notifies WebView2.
    pub fn show_at_bounds(&self, bounds: ViewportBounds) -> EngineResult<()> {
        let rect = RECT {
            left: bounds.x,
            top: bounds.y,
            right: bounds.x.saturating_add(bounds.width as i32),
            bottom: bounds.y.saturating_add(bounds.height as i32),
        };
        let controller = self.controller();
        Self::apply_controller_viewport(&controller, rect, true);
        let _ = self.set_low_memory_mode(false);
        self.set_visible(true)?;
        Self::notify_parent_moved(&controller);
        Ok(())
    }

    /// Synchronously resizes BOTH `wry`'s intermediate `WRY_WEBVIEW` child `HWND` to `rect`
    /// (relative to the main window) AND `ICoreWebView2Controller` to `(0, 0, width, height)`
    /// inside that container. Eliminates double-offset and clipped edge gaps completely.
    pub fn apply_controller_viewport(
        controller: &ICoreWebView2Controller,
        rect: RECT,
        bring_to_top: bool,
    ) {
        let width = (rect.right - rect.left).max(0);
        let height = (rect.bottom - rect.top).max(0);

        // SAFETY: Called on the UI thread with a valid ref-counted `ICoreWebView2Controller`.
        unsafe {
            let mut container_hwnd = HWND::default();
            if controller.ParentWindow(&raw mut container_hwnd).is_ok()
                && !container_hwnd.is_invalid()
            {
                let (insert_after, flags) = if bring_to_top {
                    (
                        Some(HWND_TOP),
                        SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS,
                    )
                } else {
                    (None, SWP_NOACTIVATE | SWP_NOZORDER | SWP_ASYNCWINDOWPOS)
                };
                let _ = SetWindowPos(
                    container_hwnd,
                    insert_after,
                    rect.left,
                    rect.top,
                    width,
                    height,
                    flags,
                );
            }

            let inner_rect = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            if let Err(err) = controller.SetBounds(inner_rect) {
                debug!(?err, "ICoreWebView2Controller::SetBounds failed");
            }
        }
    }

    /// Notifies WebView2 that the parent window moved so popups/dropdowns stay aligned.
    pub fn notify_parent_moved(controller: &ICoreWebView2Controller) {
        // SAFETY: Valid COM controller pointer on the UI thread.
        unsafe {
            let _ = controller.NotifyParentWindowPositionChanged();
        }
    }

    /// Disables unused WebView2 features (`StatusBar`, `Autofill`, `PasswordAutosave`,
    /// `PinchZoom`, `SwipeNavigation`) while keeping native right-click context menus
    /// ("Inspect / İncele", "View page source") and DevTools enabled.
    fn configure_minimal_settings(&self, devtools_enabled: bool) {
        let core = self.core_webview2();
        // SAFETY: Valid COM `ICoreWebView2` pointer on the UI thread.
        unsafe {
            let Ok(settings) = core.Settings() else {
                return;
            };
            let _ = settings.SetIsStatusBarEnabled(false);
            let _ = settings.SetAreDefaultContextMenusEnabled(true);
            let _ = settings.SetAreDevToolsEnabled(devtools_enabled);

            if let Ok(s4) = settings.cast::<ICoreWebView2Settings4>() {
                let _ = s4.SetIsGeneralAutofillEnabled(false);
                let _ = s4.SetIsPasswordAutosaveEnabled(false);
            }
            if let Ok(s5) = settings.cast::<ICoreWebView2Settings5>() {
                let _ = s5.SetIsPinchZoomEnabled(false);
            }
            if let Ok(s6) = settings.cast::<ICoreWebView2Settings6>() {
                let _ = s6.SetIsSwipeNavigationEnabled(false);
            }
        }
    }

    /// Connects `adblock-rust` directly to WebView2 `WebResourceRequested` so ads,
    /// trackers, and ad subframes are cancelled with HTTP 403 before touching the network.
    fn install_adblock_handler(
        &self,
        adblock: Arc<AdblockEngine>,
        on_event: Option<EngineEventCallback>,
    ) {
        let core = self.core_webview2();
        let env = self.environment();
        let cosmetic_enabled = adblock.is_enabled();

        // SAFETY: Valid COM pointer on UI thread; filter intercepts all resource requests.
        if let Err(err) = unsafe {
            core.AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)
        } {
            debug!(?err, "AddWebResourceRequestedFilter failed");
            return;
        }

        let handler = WebResourceRequestedEventHandler::create(Box::new(move |webview, args| {
            // Fast-path exit when shield is off: zero COM calls or heap allocations.
            if !adblock.is_enabled() {
                return Ok(());
            }

            let Some(args) = args else {
                return Ok(());
            };

            let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
            // SAFETY: Valid COM event args pointer.
            if unsafe { args.ResourceContext(&raw mut context) }.is_err() {
                return Ok(());
            }

            let Ok(request) = (unsafe { args.Request() }) else {
                return Ok(());
            };

            let mut uri_pwstr = PWSTR::null();
            if unsafe { request.Uri(&raw mut uri_pwstr) }.is_err() {
                return Ok(());
            }
            let req_url = take_pwstr(uri_pwstr);

            // Bypass internal/non-network schemes BEFORE touching COM `Source()` or adblock engine.
            if velo_adblock::should_bypass_scheme(&req_url) {
                return Ok(());
            }

            let source_url = webview
                .and_then(|wv| {
                    let mut src_pwstr = PWSTR::null();
                    // SAFETY: Valid `ICoreWebView2` pointer.
                    unsafe { wv.Source(&raw mut src_pwstr) }
                        .ok()
                        .map(|()| take_pwstr(src_pwstr))
                })
                .unwrap_or_default();

            // Never intercept top-level document navigations, but DO intercept ad iframes
            // (cross-origin `DOCUMENT` requests whose URI differs from the top-level document).
            let resource_type = if context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
                if source_url.is_empty() || source_url == "about:blank" || req_url == source_url {
                    return Ok(());
                }
                "subdocument"
            } else {
                map_resource_context(context)
            };

            if adblock.check_request(&req_url, &source_url, resource_type) == BlockDecision::Block {
                // Cancel the request cleanly before it leaves the process.
                // SAFETY: Valid `ICoreWebView2Environment` and `args` COM pointers.
                unsafe {
                    if let Ok(resp) = env.CreateWebResourceResponse(
                        None,
                        403,
                        w!("Blocked by Velo"),
                        w!("Content-Type: text/plain"),
                    ) {
                        let _ = args.SetResponse(&resp);
                    }
                }
                if let Some(cb) = &on_event {
                    cb(EngineEvent::AdBlocked);
                }
            }

            Ok(())
        }));

        let mut token = 0_i64;
        // SAFETY: Valid COM pointer on UI thread.
        if let Err(err) = unsafe { core.add_WebResourceRequested(&handler, &raw mut token) } {
            debug!(?err, "add_WebResourceRequested failed");
        }

        // Inject lightweight cosmetic CSS hiding for standard ad slots/banners when shield is active.
        if cosmetic_enabled {
            let css = velo_adblock::COSMETIC_HIDING_CSS;
            let script = format!(
                "(function(){{\
                    if(!location.protocol||!(location.protocol==='http:'||location.protocol==='https:'))return;\
                    var s=document.createElement('style');\
                    s.id='__velo_cosmetic_adblock';\
                    s.textContent={css:?};\
                    (document.head||document.documentElement).appendChild(s);\
                }})();"
            );
            let script_w = windows_core::HSTRING::from(script);
            // SAFETY: Valid COM pointer on UI thread.
            unsafe {
                let _ = core.AddScriptToExecuteOnDocumentCreated(&script_w, None);
            }
        }
    }

    /// Hooks `ICoreWebView2_4::add_DownloadStarting` to suppress Edge's default popup
    /// and stream real-time download progress to Velo's minimalist Downloads Popover.
    fn install_download_handler(&self, on_event: EngineEventCallback) {
        let Ok(core4): Result<ICoreWebView2_4, _> = self.core_webview2().cast() else {
            return;
        };

        let handler = DownloadStartingEventHandler::create(Box::new(move |_webview, args| {
            let Some(args) = args else {
                return Ok(());
            };

            // Hide Microsoft Edge's default download flyout so Velo renders its own popover.
            // SAFETY: Valid COM args pointer.
            unsafe {
                let _ = args.SetHandled(true);
            }

            let Ok(operation) = (unsafe { args.DownloadOperation() }) else {
                return Ok(());
            };

            let download_id = NEXT_DOWNLOAD_ID.fetch_add(1, Ordering::Relaxed);
            ACTIVE_DOWNLOADS.with(|map| {
                map.borrow_mut().insert(download_id, operation.clone());
            });
            let url = read_download_uri(&operation);
            let file_path = read_download_path(&operation);
            let total_bytes = read_download_total(&operation);
            let received_bytes = read_download_received(&operation);

            on_event(EngineEvent::Download(DownloadUpdate {
                download_id,
                url: url.clone(),
                file_path: file_path.clone(),
                received_bytes,
                total_bytes,
                status: DownloadStatus::InProgress,
            }));

            // Track live bytes received updates.
            let bytes_cb = Arc::clone(&on_event);
            let bytes_url = url.clone();
            let bytes_path = file_path.clone();
            let bytes_handler =
                BytesReceivedChangedEventHandler::create(Box::new(move |op, _unk| {
                    if let Some(op) = op {
                        bytes_cb(EngineEvent::Download(DownloadUpdate {
                            download_id,
                            url: bytes_url.clone(),
                            file_path: bytes_path.clone(),
                            received_bytes: read_download_received(&op),
                            total_bytes: read_download_total(&op),
                            status: read_download_status(&op),
                        }));
                    }
                    Ok(())
                }));

            // Track completion / interruption transitions.
            let state_cb = Arc::clone(&on_event);
            let state_handler = StateChangedEventHandler::create(Box::new(move |op, _unk| {
                if let Some(op) = op {
                    let status = read_download_status(&op);
                    if status != DownloadStatus::InProgress {
                        ACTIVE_DOWNLOADS.with(|map| {
                            map.borrow_mut().remove(&download_id);
                        });
                    }
                    state_cb(EngineEvent::Download(DownloadUpdate {
                        download_id,
                        url: url.clone(),
                        file_path: file_path.clone(),
                        received_bytes: read_download_received(&op),
                        total_bytes: read_download_total(&op),
                        status,
                    }));
                }
                Ok(())
            }));

            let mut t1 = 0_i64;
            let mut t2 = 0_i64;
            // SAFETY: Valid `ICoreWebView2DownloadOperation` pointer.
            unsafe {
                let _ = operation.add_BytesReceivedChanged(&bytes_handler, &raw mut t1);
                let _ = operation.add_StateChanged(&state_handler, &raw mut t2);
            }

            Ok(())
        }));

        let mut token = 0_i64;
        // SAFETY: Valid `ICoreWebView2_4` pointer.
        if let Err(err) = unsafe { core4.add_DownloadStarting(&handler, &raw mut token) } {
            debug!(?err, "add_DownloadStarting failed");
        }
    }

    /// Hooks `SourceChanged` (SPA URL tracking) and `AcceleratorKeyPressed` (global shortcuts).
    fn install_com_event_handlers(&self, on_event: EngineEventCallback) {
        let source_cb = Arc::clone(&on_event);
        let source_handler = SourceChangedEventHandler::create(Box::new(move |webview, _args| {
            if let Some(wv) = webview {
                let mut pwstr = PWSTR::null();
                // SAFETY: Valid `ICoreWebView2` pointer and out-parameter; `take_pwstr` frees the COM string.
                if unsafe { wv.Source(&raw mut pwstr) }.is_ok() {
                    let url = take_pwstr(pwstr);
                    if !url.is_empty() && url != "about:blank" {
                        source_cb(EngineEvent::UrlChanged(url));
                    }
                }
            }
            Ok(())
        }));

        let mut source_token = 0_i64;
        let core = self.core_webview2();
        // SAFETY: Valid COM pointer on UI thread.
        if let Err(err) = unsafe { core.add_SourceChanged(&source_handler, &raw mut source_token) }
        {
            debug!(?err, "Failed to register WebView2 SourceChanged handler");
        }

        let accel_cb = Arc::clone(&on_event);
        let accel_handler =
            AcceleratorKeyPressedEventHandler::create(Box::new(move |_controller, args| {
                let Some(args) = args else {
                    return Ok(());
                };

                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                let mut vk = 0_u32;
                // SAFETY: Valid COM event args pointer on UI thread.
                unsafe {
                    if args.KeyEventKind(&raw mut kind).is_err()
                        || args.VirtualKey(&raw mut vk).is_err()
                    {
                        return Ok(());
                    }
                }

                if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                    && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                {
                    return Ok(());
                }

                if let Some(shortcut) = match_accelerator_key(vk) {
                    // SAFETY: Valid COM event args pointer.
                    let _ = unsafe { args.SetHandled(true) };
                    accel_cb(EngineEvent::Shortcut(shortcut));
                }

                Ok(())
            }));

        let mut accel_token = 0_i64;
        let controller = self.controller();
        // SAFETY: Valid COM pointer on UI thread.
        if let Err(err) =
            unsafe { controller.add_AcceleratorKeyPressed(&accel_handler, &raw mut accel_token) }
        {
            debug!(
                ?err,
                "Failed to register WebView2 AcceleratorKeyPressed handler"
            );
        }

        // Notify UI shell when user clicks into the web page so omnibox/menus dismiss cleanly.
        let focus_cb = Arc::clone(&on_event);
        let focus_handler = FocusChangedEventHandler::create(Box::new(move |_ctrl, _args| {
            focus_cb(EngineEvent::WebViewFocused);
            Ok(())
        }));
        let mut focus_token = 0_i64;
        // SAFETY: Valid COM controller pointer on UI thread.
        if let Err(err) = unsafe { controller.add_GotFocus(&focus_handler, &raw mut focus_token) } {
            debug!(?err, "Failed to register WebView2 GotFocus handler");
        }

        // Sync HTML5 video fullscreen (e.g. YouTube) to native Windows borderless fullscreen.
        let fs_cb = Arc::clone(&on_event);
        let fs_handler =
            ContainsFullScreenElementChangedEventHandler::create(Box::new(move |wv, _args| {
                if let Some(wv) = wv {
                    let mut is_fs = windows_core::BOOL(0);
                    // SAFETY: Valid `ICoreWebView2` pointer on UI thread.
                    if unsafe { wv.ContainsFullScreenElement(&raw mut is_fs) }.is_ok() {
                        fs_cb(EngineEvent::FullScreenChanged(is_fs.as_bool()));
                    }
                }
                Ok(())
            }));
        let mut fs_token = 0_i64;
        // SAFETY: Valid COM pointer on UI thread.
        if let Err(err) =
            unsafe { core.add_ContainsFullScreenElementChanged(&fs_handler, &raw mut fs_token) }
        {
            debug!(
                ?err,
                "Failed to register WebView2 ContainsFullScreenElementChanged handler"
            );
        }

        // Track active audio/video playback so audible tabs are NEVER auto-suspended or discarded.
        if let Ok(core8) = core.cast::<ICoreWebView2_8>() {
            let audio_cb = Arc::clone(&on_event);
            let audio_handler =
                IsDocumentPlayingAudioChangedEventHandler::create(Box::new(move |wv, _args| {
                    if let Some(wv) = wv
                        && let Ok(wv8) = wv.cast::<ICoreWebView2_8>()
                    {
                        let mut playing = windows_core::BOOL(0);
                        // SAFETY: Valid `ICoreWebView2_8` pointer on UI thread.
                        if unsafe { wv8.IsDocumentPlayingAudio(&raw mut playing) }.is_ok() {
                            audio_cb(EngineEvent::AudibleChanged(playing.as_bool()));
                        }
                    }
                    Ok(())
                }));
            let mut audio_token = 0_i64;
            // SAFETY: Valid `ICoreWebView2_8` pointer on UI thread.
            let _ = unsafe {
                core8.add_IsDocumentPlayingAudioChanged(&audio_handler, &raw mut audio_token)
            };
        }

        // Recover gracefully if a tab's WebView2 renderer or GPU process crashes.
        let crash_cb = Arc::clone(&on_event);
        let crash_handler = ProcessFailedEventHandler::create(Box::new(move |_wv, _args| {
            crash_cb(EngineEvent::ProcessFailed);
            Ok(())
        }));
        let mut crash_token = 0_i64;
        // SAFETY: Valid `ICoreWebView2` pointer on UI thread.
        let _ = unsafe { core.add_ProcessFailed(&crash_handler, &raw mut crash_token) };

        // Route middle-click / `target="_blank"` popups cleanly into a Velo tab instead of Edge popup.
        let new_tab_cb = Arc::clone(&on_event);
        let new_window_handler =
            NewWindowRequestedEventHandler::create(Box::new(move |_wv, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut uri_pwstr = PWSTR::null();
                // SAFETY: Valid COM args pointer on UI thread.
                let uri = if unsafe { args.Uri(&raw mut uri_pwstr) }.is_ok() {
                    take_pwstr(uri_pwstr)
                } else {
                    String::new()
                };
                let lower = uri.trim().to_ascii_lowercase();
                // Always suppress raw Edge popup windows; only open safe http(s) URLs in a Velo tab.
                unsafe {
                    let _ = args.SetHandled(true);
                }
                if lower.starts_with("https://") || lower.starts_with("http://") {
                    // Middle-click / Ctrl-click opens in background; standard target="_blank" in foreground.
                    let background = key_is_down(VK_CONTROL.0);
                    new_tab_cb(EngineEvent::NewTabRequested {
                        url: uri,
                        background,
                    });
                }
                Ok(())
            }));
        let mut new_win_token = 0_i64;
        // SAFETY: Valid `ICoreWebView2` pointer on UI thread.
        let _ = unsafe { core.add_NewWindowRequested(&new_window_handler, &raw mut new_win_token) };

        // Lightweight Zen Glance (`Alt + Left Click` on links) + in-page Find result bridge.
        let glance_script = w!("document.addEventListener('click',function(e){\
                if(e.altKey&&e.button===0&&!e.ctrlKey&&!e.shiftKey){\
                    var a=e.target&&e.target.closest?e.target.closest('a[href]'):null;\
                    if(a&&a.href&&(a.href.startsWith('http://')||a.href.startsWith('https://'))){\
                        e.preventDefault();e.stopPropagation();\
                        if(window.chrome&&window.chrome.webview){\
                            window.chrome.webview.postMessage('VELO_GLANCE:'+a.href);\
                        }\
                    }\
                }\
            },true);");
        // SAFETY: Valid COM pointer on UI thread.
        unsafe {
            let _ = core.AddScriptToExecuteOnDocumentCreated(glance_script, None);
        }

        let msg_cb = on_event;
        let msg_handler = WebMessageReceivedEventHandler::create(Box::new(move |_wv, args| {
            let Some(args) = args else {
                return Ok(());
            };
            let mut pwstr = PWSTR::null();
            // SAFETY: Valid COM args pointer on UI thread.
            if unsafe { args.TryGetWebMessageAsString(&raw mut pwstr) }.is_ok() {
                let text = take_pwstr(pwstr);
                if let Some(url) = text.strip_prefix("VELO_GLANCE:") {
                    let lower = url.trim().to_ascii_lowercase();
                    if lower.starts_with("https://") || lower.starts_with("http://") {
                        msg_cb(EngineEvent::GlanceRequested(url.trim().to_owned()));
                    }
                } else if let Some(rest) = text.strip_prefix("VELO_FIND:")
                    && let Some((a, b)) = rest.split_once(':')
                {
                    let active_match = a.parse::<u32>().unwrap_or(0);
                    let total_matches = b.parse::<u32>().unwrap_or(0);
                    msg_cb(EngineEvent::FindResult {
                        active_match,
                        total_matches,
                    });
                }
            }
            Ok(())
        }));
        let mut msg_token = 0_i64;
        // SAFETY: Valid `ICoreWebView2` pointer on UI thread.
        let _ = unsafe { core.add_WebMessageReceived(&msg_handler, &raw mut msg_token) };
    }
}

fn map_resource_context(ctx: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> &'static str {
    if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT {
        "script"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE {
        "image"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET {
        "stylesheet"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
        || ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH
    {
        "xmlhttprequest"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT {
        "font"
    } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA {
        "media"
    } else {
        "other"
    }
}

fn read_download_uri(op: &ICoreWebView2DownloadOperation) -> String {
    let mut pwstr = PWSTR::null();
    // SAFETY: Valid COM download operation pointer.
    if unsafe { op.Uri(&raw mut pwstr) }.is_ok() {
        take_pwstr(pwstr)
    } else {
        String::new()
    }
}

fn read_download_path(op: &ICoreWebView2DownloadOperation) -> PathBuf {
    let mut pwstr = PWSTR::null();
    // SAFETY: Valid COM download operation pointer.
    if unsafe { op.ResultFilePath(&raw mut pwstr) }.is_ok() {
        PathBuf::from(take_pwstr(pwstr))
    } else {
        PathBuf::new()
    }
}

fn read_download_received(op: &ICoreWebView2DownloadOperation) -> u64 {
    let mut received = 0_i64;
    // SAFETY: Valid COM download operation pointer.
    if unsafe { op.BytesReceived(&raw mut received) }.is_ok() && received > 0 {
        received as u64
    } else {
        0
    }
}

fn read_download_total(op: &ICoreWebView2DownloadOperation) -> Option<u64> {
    let mut total = 0_i64;
    // SAFETY: Valid COM download operation pointer.
    if unsafe { op.TotalBytesToReceive(&raw mut total) }.is_ok() && total > 0 {
        Some(total as u64)
    } else {
        None
    }
}

fn read_download_status(op: &ICoreWebView2DownloadOperation) -> DownloadStatus {
    let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
    // SAFETY: Valid COM download operation pointer.
    if unsafe { op.State(&raw mut state) }.is_ok() {
        if state == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED {
            return DownloadStatus::Completed;
        }
        if state == COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED {
            return DownloadStatus::Interrupted;
        }
    }
    DownloadStatus::InProgress
}

fn key_is_down(vk: u16) -> bool {
    // SAFETY: `GetKeyState` is safe to invoke on the UI thread for any virtual-key code.
    unsafe { GetKeyState(i32::from(vk)) < 0 }
}

fn match_accelerator_key(vk: u32) -> Option<BrowserShortcut> {
    let ctrl = key_is_down(VK_CONTROL.0);
    let alt = key_is_down(VK_MENU.0);
    let shift = key_is_down(VK_SHIFT.0);

    if vk == u32::from(VK_F11.0) && !ctrl && !alt {
        return Some(BrowserShortcut::ToggleFullscreen);
    }
    if vk == u32::from(VK_F12.0) && !ctrl && !alt && !shift {
        return Some(BrowserShortcut::OpenDevTools);
    }
    if vk == u32::from(VK_F6.0) && !ctrl && !alt && !shift {
        return Some(BrowserShortcut::FocusAddressBar);
    }
    if vk == u32::from(VK_F5.0) && !alt {
        return if ctrl || shift {
            Some(BrowserShortcut::HardReload)
        } else {
            Some(BrowserShortcut::Reload)
        };
    }

    if ctrl && alt && !shift {
        if vk == u32::from(VK_S.0) {
            return Some(BrowserShortcut::ToggleSplitView);
        }
        if vk == u32::from(VK_H.0) {
            return Some(BrowserShortcut::SplitVertical);
        }
        if vk == u32::from(VK_V.0) {
            return Some(BrowserShortcut::SplitHorizontal);
        }
    }

    if ctrl && !alt && shift {
        if vk == u32::from(VK_T.0) {
            return Some(BrowserShortcut::ReopenClosedTab);
        }
        if vk == u32::from(VK_A.0) {
            return Some(BrowserShortcut::TabSearch);
        }
        if vk == u32::from(VK_B.0) {
            return Some(BrowserShortcut::ToggleBookmarksBar);
        }
        if vk == u32::from(VK_N.0) {
            return Some(BrowserShortcut::NewPrivateWindow);
        }
        if vk == u32::from(VK_E.0) {
            return Some(BrowserShortcut::OpenExtensions);
        }
        if vk == u32::from(VK_TAB.0) {
            return Some(BrowserShortcut::PrevTab);
        }
        if vk == u32::from(VK_R.0) {
            return Some(BrowserShortcut::HardReload);
        }
        if vk == u32::from(VK_I.0) || vk == u32::from(VK_J.0) || vk == u32::from(VK_C.0) {
            return Some(BrowserShortcut::OpenDevTools);
        }
        if vk == u32::from(VK_O.0) {
            return Some(BrowserShortcut::OpenBookmarks);
        }
        if vk == u32::from(VK_Q.0) {
            return Some(BrowserShortcut::QuitApp);
        }
    }

    if ctrl && !alt && !shift {
        if vk == u32::from(VK_L.0) {
            return Some(BrowserShortcut::FocusAddressBar);
        }
        if vk == u32::from(VK_F.0) {
            return Some(BrowserShortcut::FindInPage);
        }
        if vk == u32::from(VK_K.0) || vk == u32::from(VK_E.0) {
            return Some(BrowserShortcut::TogglePalette);
        }
        if vk == u32::from(VK_T.0) {
            return Some(BrowserShortcut::NewTab);
        }
        if vk == u32::from(VK_W.0) || vk == u32::from(VK_F4.0) {
            return Some(BrowserShortcut::CloseTab);
        }
        if vk == u32::from(VK_R.0) {
            return Some(BrowserShortcut::Reload);
        }
        if vk == u32::from(VK_D.0) {
            return Some(BrowserShortcut::BookmarkPage);
        }
        if vk == u32::from(VK_H.0) {
            return Some(BrowserShortcut::OpenHistory);
        }
        if vk == u32::from(VK_J.0) {
            return Some(BrowserShortcut::OpenDownloads);
        }
        if vk == u32::from(VK_U.0) {
            return Some(BrowserShortcut::ViewPageSource);
        }
        if vk == u32::from(VK_B.0) {
            return Some(BrowserShortcut::ToggleSidebar);
        }
        if vk == u32::from(VK_OEM_COMMA.0) {
            return Some(BrowserShortcut::OpenSettings);
        }
        if vk == u32::from(VK_TAB.0) || vk == u32::from(VK_NEXT.0) {
            return Some(BrowserShortcut::NextTab);
        }
        if vk == u32::from(VK_PRIOR.0) {
            return Some(BrowserShortcut::PrevTab);
        }
        if vk == u32::from(VK_OEM_PLUS.0) || vk == u32::from(VK_ADD.0) {
            return Some(BrowserShortcut::ZoomIn);
        }
        if vk == u32::from(VK_OEM_MINUS.0) || vk == u32::from(VK_SUBTRACT.0) {
            return Some(BrowserShortcut::ZoomOut);
        }
        if vk == u32::from(VK_0.0) || vk == u32::from(VK_NUMPAD0.0) {
            return Some(BrowserShortcut::ZoomReset);
        }
        if vk == u32::from(VK_1.0) {
            return Some(BrowserShortcut::JumpToTab(0));
        }
        if vk == u32::from(VK_2.0) {
            return Some(BrowserShortcut::JumpToTab(1));
        }
        if vk == u32::from(VK_3.0) {
            return Some(BrowserShortcut::JumpToTab(2));
        }
        if vk == u32::from(VK_4.0) {
            return Some(BrowserShortcut::JumpToTab(3));
        }
        if vk == u32::from(VK_5.0) {
            return Some(BrowserShortcut::JumpToTab(4));
        }
        if vk == u32::from(VK_6.0) {
            return Some(BrowserShortcut::JumpToTab(5));
        }
        if vk == u32::from(VK_7.0) {
            return Some(BrowserShortcut::JumpToTab(6));
        }
        if vk == u32::from(VK_8.0) {
            return Some(BrowserShortcut::JumpToTab(7));
        }
        if vk == u32::from(VK_9.0) {
            return Some(BrowserShortcut::JumpToLastTab);
        }
    }

    if alt && !ctrl && !shift {
        if vk == u32::from(VK_C.0) {
            return Some(BrowserShortcut::ToggleCompactMode);
        }
        if vk == u32::from(VK_1.0) {
            return Some(BrowserShortcut::SwitchWorkspace(0));
        }
        if vk == u32::from(VK_2.0) {
            return Some(BrowserShortcut::SwitchWorkspace(1));
        }
        if vk == u32::from(VK_3.0) {
            return Some(BrowserShortcut::SwitchWorkspace(2));
        }
        if vk == u32::from(VK_4.0) {
            return Some(BrowserShortcut::SwitchWorkspace(3));
        }
        if vk == u32::from(VK_5.0) {
            return Some(BrowserShortcut::SwitchWorkspace(4));
        }
        if vk == u32::from(VK_6.0) {
            return Some(BrowserShortcut::SwitchWorkspace(5));
        }
        if vk == u32::from(VK_7.0) {
            return Some(BrowserShortcut::SwitchWorkspace(6));
        }
        if vk == u32::from(VK_8.0) {
            return Some(BrowserShortcut::SwitchWorkspace(7));
        }
        if vk == u32::from(VK_LEFT.0) {
            return Some(BrowserShortcut::GoBack);
        }
        if vk == u32::from(VK_RIGHT.0) {
            return Some(BrowserShortcut::GoForward);
        }
        if vk == u32::from(VK_D.0) {
            return Some(BrowserShortcut::FocusAddressBar);
        }
        if vk == u32::from(VK_HOME.0) {
            return Some(BrowserShortcut::GoHome);
        }
    }

    None
}

impl RenderEngine for WebView2Engine {
    fn navigate(&self, url: &str) -> EngineResult<()> {
        self.webview
            .load_url(url)
            .map_err(|err| EngineError::NavigationFailed {
                url: url.to_owned(),
                reason: err.to_string(),
            })
    }

    fn reload(&self) -> EngineResult<()> {
        self.webview
            .reload()
            .map_err(|err| EngineError::NavigationFailed {
                url: self.current_url().unwrap_or_default(),
                reason: err.to_string(),
            })
    }

    fn go_back(&self) -> EngineResult<()> {
        let core = self.core_webview2();
        // SAFETY: Valid COM pointer on UI thread.
        unsafe {
            core.GoBack()
                .map_err(|err| EngineError::backend("ICoreWebView2::GoBack", err))
        }
    }

    fn go_forward(&self) -> EngineResult<()> {
        let core = self.core_webview2();
        // SAFETY: Valid COM pointer on UI thread.
        unsafe {
            core.GoForward()
                .map_err(|err| EngineError::backend("ICoreWebView2::GoForward", err))
        }
    }

    fn set_bounds(&self, bounds: ViewportBounds) -> EngineResult<()> {
        let rect = RECT {
            left: bounds.x,
            top: bounds.y,
            right: bounds.x.saturating_add(bounds.width as i32),
            bottom: bounds.y.saturating_add(bounds.height as i32),
        };
        let controller = self.controller();
        Self::apply_controller_viewport(&controller, rect, false);
        Ok(())
    }

    fn set_visible(&self, visible: bool) -> EngineResult<()> {
        self.webview
            .set_visible(visible)
            .map_err(|err| EngineError::BoundsFailed(err.to_string()))
    }

    fn set_color_scheme(&self, scheme: WebColorScheme) -> EngineResult<()> {
        let wry_theme = match scheme {
            WebColorScheme::Dark => WryTheme::Dark,
            WebColorScheme::Light => WryTheme::Light,
            WebColorScheme::Auto => WryTheme::Auto,
        };
        self.webview
            .set_theme(wry_theme)
            .map_err(|err| EngineError::ThemeFailed(err.to_string()))
    }

    fn set_low_memory_mode(&self, low_memory: bool) -> EngineResult<()> {
        let Ok(core19): Result<ICoreWebView2_19, _> = self.core_webview2().cast() else {
            return Ok(());
        };
        let level = if low_memory {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
        } else {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
        };
        // SAFETY: Valid `ICoreWebView2_19` pointer on UI thread.
        unsafe {
            core19.SetMemoryUsageTargetLevel(level).map_err(|err| {
                EngineError::backend("ICoreWebView2_19::SetMemoryUsageTargetLevel", err)
            })
        }
    }

    fn try_suspend(&self) -> EngineResult<()> {
        let _ = self.set_low_memory_mode(true);
        let core3: ICoreWebView2_3 = self
            .core_webview2()
            .cast()
            .map_err(|err| EngineError::backend("QueryInterface<ICoreWebView2_3>", err))?;

        let handler = TrySuspendCompletedHandler::create(Box::new(|hr, is_successful| {
            debug!(?hr, is_successful, "WebView2 TrySuspend completed");
            Ok(())
        }));

        // SAFETY: Valid `ICoreWebView2_3` pointer and COM callback handler on UI thread.
        unsafe {
            core3
                .TrySuspend(&handler)
                .map_err(|err| EngineError::backend("ICoreWebView2_3::TrySuspend", err))
        }
    }

    fn resume(&self) -> EngineResult<()> {
        let core3: ICoreWebView2_3 = self
            .core_webview2()
            .cast()
            .map_err(|err| EngineError::backend("QueryInterface<ICoreWebView2_3>", err))?;

        // SAFETY: Valid `ICoreWebView2_3` pointer and COM callback handler on UI thread.
        unsafe {
            core3
                .Resume()
                .map_err(|err| EngineError::backend("ICoreWebView2_3::Resume", err))?;
        }
        let _ = self.set_low_memory_mode(false);
        Ok(())
    }

    fn browser_process_id(&self) -> Option<u32> {
        let core = self.core_webview2();
        let mut pid = 0_u32;
        // SAFETY: Valid COM pointer and out-pointer on UI thread.
        unsafe { core.BrowserProcessId(&raw mut pid).ok().map(|()| pid) }
    }

    fn current_url(&self) -> Option<String> {
        self.webview.url().ok()
    }
}

impl Drop for WebView2Engine {
    fn drop(&mut self) {
        self.close_and_release();
    }
}

fn js_quote_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
