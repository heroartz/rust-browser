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
    in_private: bool,
    shared_env: Option<ICoreWebView2Environment>,
    browser_pid: Option<u32>,
    instances: HashMap<TabId, WebView2Engine>,
    /// Single pooled controller for Zen Glance previews (reuses `shared_env`, freed on close).
    glance_instance: Option<WebView2Engine>,
    /// Single pooled controller for Chrome Extension toolbar popups (reuses `shared_env`, freed on close).
    extension_popup: Option<WebView2Engine>,
    startup_extensions: Vec<(String, PathBuf)>,
    extensions_bootstrapped: bool,
    adblock: Arc<AdblockEngine>,
    on_event: TabEventCallback,
}

impl WebView2Pool {
    pub fn open_with_cookies(
        &mut self,
        id: TabId,
        url: &str,
        bounds: ViewportBounds,
        scheme: WebColorScheme,
        cookies: &[crate::TransferredCookie],
    ) -> EngineResult<()> {
        let new_tab = self.ensure_tab(id, "about:blank", bounds, scheme, false)?;
        let result = self
            .get(id)
            .ok_or(crate::EngineError::InvalidParentHwnd)
            .and_then(|engine| {
                engine
                    .import_cookies(cookies)
                    .map_err(|e| crate::EngineError::backend("import DRM cookies", e))?;
                engine.navigate(url)
            });
        if result.is_err() && new_tab {
            self.discard(id);
            self.release_environment_if_idle();
        }
        result
    }

    #[must_use]
    pub fn new(
        parent_hwnd: HWND,
        user_data_dir: PathBuf,
        devtools_enabled: bool,
        renderer_process_limit: u32,
        eco_mode: bool,
        in_private: bool,
        adblock: Arc<AdblockEngine>,
        on_event: TabEventCallback,
    ) -> Self {
        Self {
            parent_hwnd,
            user_data_dir,
            devtools_enabled,
            renderer_process_limit,
            eco_mode,
            in_private,
            shared_env: None,
            browser_pid: None,
            instances: HashMap::new(),
            glance_instance: None,
            extension_popup: None,
            startup_extensions: Vec::new(),
            extensions_bootstrapped: false,
            adblock,
            on_event,
        }
    }

    /// Registers enabled extension directories to load into the shared WebView2 profile
    /// as soon as the first WebView2 controller initializes.
    pub fn set_startup_extensions(&mut self, exts: Vec<(String, PathBuf)>) {
        self.startup_extensions = exts;
        if !self.extensions_bootstrapped && !self.instances.is_empty() {
            self.bootstrap_extensions_on_first_engine();
        }
    }

    fn bootstrap_extensions_on_first_engine(&mut self) {
        if self.extensions_bootstrapped || self.startup_extensions.is_empty() {
            return;
        }
        let Some((&any_tab_id, engine)) = self.instances.iter().next() else {
            return;
        };
        self.extensions_bootstrapped = true;
        let to_load = self.startup_extensions.clone();
        for (local_id, dir) in to_load {
            let cb = Arc::clone(&self.on_event);
            let wrapped = Arc::new(move |event: EngineEvent| {
                cb(TabEngineEvent {
                    tab_id: any_tab_id,
                    event,
                });
            });
            engine.add_browser_extension(local_id, &dir, Some(wrapped));
        }
    }

    /// Loads a newly installed extension into the live WebView2 profile (or queues it for first tab).
    pub fn load_extension(&mut self, local_id: String, dir: PathBuf) {
        if let Some((&any_tab_id, engine)) = self.instances.iter().next() {
            let cb = Arc::clone(&self.on_event);
            let wrapped = Arc::new(move |event: EngineEvent| {
                cb(TabEngineEvent {
                    tab_id: any_tab_id,
                    event,
                });
            });
            engine.add_browser_extension(local_id, &dir, Some(wrapped));
        } else {
            self.startup_extensions.push((local_id, dir));
        }
    }

    /// Enables or disables a loaded extension in the live WebView2 profile.
    pub fn set_extension_enabled(&self, runtime_id: &str, enabled: bool) {
        if let Some(engine) = self.instances.values().next() {
            engine.set_browser_extension_enabled(runtime_id, enabled);
        }
    }

    /// Removes a loaded extension from the live WebView2 profile.
    pub fn remove_extension(&self, runtime_id: &str) {
        if let Some(engine) = self.instances.values().next() {
            engine.remove_browser_extension(runtime_id);
        }
    }

    /// Opens a Chrome Extension `action.default_popup` URL inside a single pooled WebView2
    /// controller reusing `shared_env` (zero extra Environment overhead).
    pub fn open_extension_popup(
        &mut self,
        popup_url: &str,
        bounds: ViewportBounds,
        color_scheme: WebColorScheme,
    ) -> EngineResult<ICoreWebView2Controller> {
        if let Some(existing) = &self.extension_popup {
            existing.navigate(popup_url)?;
            existing.show_at_bounds(bounds)?;
            return Ok(existing.controller());
        }

        let config = EngineConfig {
            initial_url: popup_url.to_owned(),
            user_data_dir: self.user_data_dir.clone(),
            bounds,
            color_scheme,
            devtools_enabled: self.devtools_enabled,
            initially_visible: true,
            renderer_process_limit: self.renderer_process_limit,
            eco_mode: self.eco_mode,
            in_private: self.in_private,
            adblock: None,
            on_event: None,
        };
        let engine =
            WebView2Engine::attach_child(self.parent_hwnd, &config, self.shared_env.clone())?;
        if self.shared_env.is_none() {
            self.shared_env = Some(engine.environment());
        }
        if self.browser_pid.is_none() {
            self.browser_pid = engine.browser_process_id();
        }
        let ctrl = engine.controller();
        let _ = engine.show_at_bounds(bounds);
        self.extension_popup = Some(engine);
        Ok(ctrl)
    }

    /// Closes and frees the pooled Extension Popup controller immediately so 0 MB lingers.
    pub fn close_extension_popup(&mut self) {
        if let Some(popup) = self.extension_popup.take() {
            popup.close_and_release();
            drop(popup);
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
            in_private: self.in_private,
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
        self.bootstrap_extensions_on_first_engine();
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

    /// Shows TWO Split View panes simultaneously at their exact physical bounds while hiding
    /// every other tab and hinting `MemoryUsageTargetLevel::LOW` on all background tabs.
    pub fn show_split(
        &self,
        primary: Option<(TabId, ViewportBounds)>,
        secondary: Option<(TabId, ViewportBounds)>,
    ) -> (
        Option<ICoreWebView2Controller>,
        Option<ICoreWebView2Controller>,
    ) {
        let p_id = primary.map(|(id, _)| id);
        let s_id = secondary.map(|(id, _)| id);
        let mut p_ctrl = None;
        let mut s_ctrl = None;

        for (&id, engine) in &self.instances {
            if Some(id) == p_id
                && let Some((_, bounds)) = primary
            {
                let _ = engine.resume();
                let _ = engine.show_at_bounds(bounds);
                p_ctrl = Some(engine.controller());
            } else if Some(id) == s_id
                && let Some((_, bounds)) = secondary
            {
                let _ = engine.resume();
                let _ = engine.show_at_bounds(bounds);
                s_ctrl = Some(engine.controller());
            } else {
                let _ = engine.set_visible(false);
                let _ = engine.set_low_memory_mode(true);
            }
        }
        if let Some(glance) = &self.glance_instance {
            let _ = glance.set_visible(false);
        }

        (p_ctrl, s_ctrl)
    }

    /// Immediately hides and switches departed Workspace tabs to `LOW` memory target.
    pub fn demote_workspace_tabs(&self, tab_ids: &[TabId]) {
        for id in tab_ids {
            if let Some(engine) = self.instances.get(id) {
                let _ = engine.set_visible(false);
                let _ = engine.set_low_memory_mode(true);
            }
        }
    }

    /// Opens or navigates the SINGLE pooled Glance preview controller reusing `shared_env`
    /// (zero extra WebView2 Environments). Hides background tab controllers cleanly.
    pub fn open_glance(
        &mut self,
        url: &str,
        bounds: ViewportBounds,
        color_scheme: WebColorScheme,
    ) -> EngineResult<ICoreWebView2Controller> {
        self.hide_all();
        if let Some(existing) = &self.glance_instance {
            existing.navigate(url)?;
            existing.show_at_bounds(bounds)?;
            return Ok(existing.controller());
        }

        let config = EngineConfig {
            initial_url: url.to_owned(),
            user_data_dir: self.user_data_dir.clone(),
            bounds,
            color_scheme,
            devtools_enabled: self.devtools_enabled,
            initially_visible: true,
            renderer_process_limit: self.renderer_process_limit,
            eco_mode: self.eco_mode,
            in_private: self.in_private,
            adblock: Some(Arc::clone(&self.adblock)),
            on_event: None,
        };
        let engine =
            WebView2Engine::attach_child(self.parent_hwnd, &config, self.shared_env.clone())?;
        if self.shared_env.is_none() {
            self.shared_env = Some(engine.environment());
        }
        if self.browser_pid.is_none() {
            self.browser_pid = engine.browser_process_id();
        }
        let ctrl = engine.controller();
        let _ = engine.show_at_bounds(bounds);
        self.glance_instance = Some(engine);
        Ok(ctrl)
    }

    /// Shows the open Glance preview again, for example after a panel covered it.
    pub fn show_glance(&self, bounds: ViewportBounds) {
        if let Some(glance) = &self.glance_instance {
            let _ = glance.show_at_bounds(bounds);
        }
    }

    /// Immediately closes and frees the pooled Glance controller so zero hidden previews linger.
    pub fn close_glance(&mut self) {
        if let Some(glance) = self.glance_instance.take() {
            glance.close_and_release();
            drop(glance);
        }
    }

    /// Hides all live WebView2 instances (used when modals or `InternalPage` views are open).
    pub fn hide_all(&self) {
        for (&id, engine) in &self.instances {
            if let Err(err) = engine.set_visible(false) {
                debug!(?err, tab = id.raw(), "Failed to hide WebView2 tab");
            }
        }
        if let Some(glance) = &self.glance_instance {
            let _ = glance.set_visible(false);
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

    /// Stage 3 Hard Discard: explicitly invokes `ICoreWebView2Controller::Close()` and drops
    /// the tab's WebView2 instance completely from RAM; only lightweight metadata remains in `TabMeta`.
    pub fn discard(&mut self, tab_id: TabId) -> bool {
        if let Some(engine) = self.instances.remove(&tab_id) {
            engine.close_and_release();
            drop(engine);
            info!(
                tab = tab_id.raw(),
                remaining_instances = self.instances.len(),
                "Hard-discarded WebView2 controller from RAM (0 MB footprint)"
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

    /// Cleanly hides, closes, and drops every live WebView2 instance on application exit so
    /// no background WebView2 processes linger after Velo closes.
    pub fn close_all(&mut self) {
        self.close_glance();
        self.close_extension_popup();
        for engine in self.instances.values() {
            engine.close_and_release();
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

    /// Returns `true` if a shared `ICoreWebView2Environment` is currently resident in memory.
    #[must_use]
    pub const fn has_shared_environment(&self) -> bool {
        self.shared_env.is_some()
    }

    /// Releases the shared `ICoreWebView2Environment` reference and browser PID when zero
    /// WebView2 controllers (tabs, glance, extension popups) remain open — guaranteeing
    /// zero residual WebView2 RAM/process overhead after the last DRM tab exits.
    pub fn release_environment_if_idle(&mut self) -> bool {
        if self.instances.is_empty()
            && self.glance_instance.is_none()
            && self.extension_popup.is_none()
            && self.shared_env.is_some()
        {
            self.shared_env = None;
            self.browser_pid = None;
            self.extensions_bootstrapped = false;
            info!("Released idle ICoreWebView2Environment (zero residual WebView2 footprint)");
            true
        } else {
            false
        }
    }
}
