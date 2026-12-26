//! Multi-tab `WebView2Pool` with lazy initialization, shared `ICoreWebView2Environment`,
//! automatic `ICoreWebView2_19::SetMemoryUsageTargetLevel(LOW)` for background tabs,
//! `adblock-rust` `WebResourceRequested` wiring, and two-stage hybrid suspension.

use crate::traits::{EngineConfig, EngineEvent, EngineResult, RenderEngine, ViewportBounds};
use crate::webview2::WebView2Engine;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::{debug, info, warn};
use velo_adblock::AdblockEngine;
use velo_core::{TabId, WebColorScheme};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2Controller, ICoreWebView2Environment,
};
use windows::Win32::Foundation::HWND;

/// Engine notification tagged with its owning `TabId` so background tab updates
/// never leak into the wrong tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabEngineEvent {
    pub tab_id: TabId,
    pub event: EngineEvent,
}

pub type TabEventCallback = Arc<dyn Fn(TabEngineEvent) + Send + Sync>;

/// Manages per-tab `WebView2Engine` instances sharing one `ICoreWebView2Environment`.
pub struct WebView2Pool {
    parent_hwnd: HWND,
    user_data_dir: PathBuf,
    devtools_enabled: bool,
    renderer_process_limit: u32,
    eco_mode: bool,
    shared_env: Option<ICoreWebView2Environment>,
    browser_pid: Option<u32>,
    instances: HashMap<TabId, WebView2Engine>,
    adblock: Arc<AdblockEngine>,
    on_event: TabEventCallback,
}

impl WebView2Pool {
    #[must_use]
    pub fn new(
        parent_hwnd: HWND,
        user_data_dir: PathBuf,
        devtools_enabled: bool,
        renderer_process_limit: u32,
        eco_mode: bool,
        adblock: Arc<AdblockEngine>,
        on_event: TabEventCallback,
    ) -> Self {
        Self {
            parent_hwnd,
            user_data_dir,
            devtools_enabled,
            renderer_process_limit,
            eco_mode,
            shared_env: None,
            browser_pid: None,
            instances: HashMap::new(),
            adblock,
            on_event,
        }
    }

    /// Ensures a live WebView2 instance exists for `tab_id`.
    /// Returns `true` if a new instance was created lazily.
    pub fn ensure_tab(
        &mut self,
        tab_id: TabId,
        url: &str,
        bounds: ViewportBounds,
        color_scheme: WebColorScheme,
        navigate_if_existing: bool,
    ) -> EngineResult<bool> {
        if let Some(existing) = self.instances.get(&tab_id) {
            if navigate_if_existing {
                existing.navigate(url)?;
            }
            return Ok(false);
        }

        let callback = Arc::clone(&self.on_event);
        let tab_cb = Arc::new(move |event: EngineEvent| {
            callback(TabEngineEvent { tab_id, event });
        });

        let config = EngineConfig {
            initial_url: url.to_owned(),
            user_data_dir: self.user_data_dir.clone(),
            bounds,
            color_scheme,
            devtools_enabled: self.devtools_enabled,
            initially_visible: true,
            renderer_process_limit: self.renderer_process_limit,
            eco_mode: self.eco_mode,
            adblock: Some(Arc::clone(&self.adblock)),
            on_event: Some(tab_cb),
        };

        let engine =
            WebView2Engine::attach_child(self.parent_hwnd, &config, self.shared_env.clone())?;

        if self.shared_env.is_none() {
            self.shared_env = Some(engine.environment());
        }
        if self.browser_pid.is_none() {
            self.browser_pid = engine.browser_process_id();
        }

        info!(
            tab = tab_id.raw(),
            live_instances = self.instances.len() + 1,
            browser_pid = ?self.browser_pid,
            "Spawned lazy low-RAM WebView2 instance for tab"
        );

        self.instances.insert(tab_id, engine);
        Ok(true)
    }

    /// Shows ONLY `active_tab_id` at exact physical `bounds` (resuming and switching to
    /// NORMAL memory target), while hiding all background tabs and immediately hinting
    /// `ICoreWebView2_19::SetMemoryUsageTargetLevel(LOW)` on them.
    pub fn show_only(
        &self,
        active_tab_id: Option<TabId>,
        bounds: ViewportBounds,
    ) -> Option<ICoreWebView2Controller> {
        let mut active_controller = None;

        for (&id, engine) in &self.instances {
            if Some(id) == active_tab_id {
                let _ = engine.resume();
                if let Err(err) = engine.show_at_bounds(bounds) {
                    warn!(?err, tab = id.raw(), "Failed to show active WebView2 tab");
                }
                active_controller = Some(engine.controller());
            } else {
                if let Err(err) = engine.set_visible(false) {
                    debug!(
                        ?err,
                        tab = id.raw(),
                        "Failed to hide background WebView2 tab"
                    );
                }
                // Immediately shrink Blink/V8/image caches on background tabs!
                let _ = engine.set_low_memory_mode(true);
            }
        }

        active_controller
    }

    /// Hides all live WebView2 instances (used when modals or `InternalPage` views are open).
    pub fn hide_all(&self) {
        for (&id, engine) in &self.instances {
            if let Err(err) = engine.set_visible(false) {
                debug!(?err, tab = id.raw(), "Failed to hide WebView2 tab");
            }
        }
    }

    /// Sets `MemoryUsageTargetLevel` (`LOW` / `NORMAL`) across all live WebView2 tabs
    /// (used to drop all tabs to `LOW` when the browser window is minimized).
    pub fn set_all_low_memory(&self, low_memory: bool) {
        for engine in self.instances.values() {
            let _ = engine.set_low_memory_mode(low_memory);
        }
    }

    /// Stage 1 Hybrid Suspension: hides the tab and invokes `TrySuspend` + low-memory target.
    pub fn soft_suspend(&self, tab_id: TabId) -> EngineResult<bool> {
        let Some(engine) = self.instances.get(&tab_id) else {
            return Ok(false);
        };
        let _ = engine.set_visible(false);
        engine.try_suspend()?;
        info!(
            tab = tab_id.raw(),
            "Stage 1 soft-suspended tab via TrySuspend"
        );
        Ok(true)
    }

    /// Stage 2 Hybrid Suspension (Deep Sleep / Discard): drops the tab's WebView2 instance
    /// completely from memory; only metadata remains in `TabMeta`.
    pub fn discard(&mut self, tab_id: TabId) -> bool {
        if let Some(engine) = self.instances.remove(&tab_id) {
            let _ = engine.set_visible(false);
            drop(engine);
            info!(
                tab = tab_id.raw(),
                remaining_instances = self.instances.len(),
                "Stage 2 discarded WebView2 instance from RAM"
            );
            true
        } else {
            false
        }
    }

    /// Closes and drops a tab's WebView2 instance if present.
    pub fn close(&mut self, tab_id: TabId) {
        let _ = self.discard(tab_id);
    }

    /// Cleanly hides and drops every live WebView2 instance on application exit so
    /// no background WebView2 processes linger after Velo closes.
    pub fn close_all(&mut self) {
        for engine in self.instances.values() {
            let _ = engine.set_visible(false);
        }
        self.instances.clear();
        self.shared_env = None;
    }

    /// Clears WebView2 profile cookies, cache, and DOM storage on the shared environment.
    pub fn clear_browsing_data_all(&self) {
        if let Some(engine) = self.instances.values().next() {
            engine.clear_browsing_data_all();
        }
    }

    /// Returns a reference to a tab's live engine if currently resident in RAM.
    #[must_use]
    pub fn get(&self, tab_id: TabId) -> Option<&WebView2Engine> {
        self.instances.get(&tab_id)
    }

    /// Applies the resolved web content color scheme to every currently live WebView2 instance.
    pub fn set_color_scheme_all(&self, scheme: WebColorScheme) {
        for (&id, engine) in &self.instances {
            if let Err(err) = engine.set_color_scheme(scheme) {
                warn!(
                    ?err,
                    tab = id.raw(),
                    "Failed to update WebView2 tab color scheme"
                );
            }
        }
    }

    /// Returns the OS process ID of the shared Edge WebView2 browser host process.
    #[must_use]
    pub const fn browser_process_id(&self) -> Option<u32> {
        self.browser_pid
    }

    /// Number of live (non-discarded) WebView2 instances currently in memory.
    #[must_use]
    pub fn live_count(&self) -> usize {
        self.instances.len()
    }
}
