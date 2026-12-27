//! Multi-process Browser / Network / GPU / Site-Isolated Renderer orchestrator
//! backed by `velo-security`'s `SiteIsolationManager`, `RendererSandbox` (Windows Job Object
//! and Restricted Token), validated `SharedMemRingBuffer` / `NamedPipeEndpoint` IPC, `bfcache`,
//! and one-click crashed-renderer tab recovery.

use std::collections::{HashMap, HashSet};
use velo_core::TabId;
use velo_engine::{EngineError, EngineResult};
use velo_security::{
    CoepPolicy, CoopPolicy, DEFAULT_MAX_IPC_PAYLOAD_BYTES, IpcBrokerAction, IpcFrame,
    IpcMessageType, OriginLock, RendererProcessId, RendererSandbox, SandboxLimits, SecurityOrigin,
    SharedMemRingBuffer, SiteIsolationManager, encode_ipc_frame, validate_broker_packet,
};

/// Logical process role in Velo's multi-process architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProcessRole {
    Broker,
    Network,
    GpuCompositor,
    SiteRenderer(RendererProcessId),
}

/// Live health state of a browser service or renderer process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessHealth {
    Running,
    Crashed { reason: String },
}

/// Cached page state kept in `bfcache` for instant back/forward restoration without re-fetch.
#[derive(Debug, Clone, PartialEq)]
pub struct BfCacheEntry {
    pub url: String,
    pub origin: SecurityOrigin,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub renderer_id: RendererProcessId,
    pub browsing_context_group_id: u64,
}

/// Navigation outcome returned by `MultiProcessOrchestrator`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabNavigationOutcome {
    pub tab_id: TabId,
    pub renderer_id: RendererProcessId,
    pub lock: OriginLock,
    pub browsing_context_group_id: u64,
    pub swapped_process: bool,
    pub clear_opener: bool,
    pub restored_from_bfcache: bool,
}

/// Per-tab crash / live status tracked by the Broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabProcessStatus {
    Running {
        renderer_id: RendererProcessId,
        url: String,
    },
    Crashed {
        last_url: String,
        reason: String,
    },
}

struct RendererRuntime {
    id: RendererProcessId,
    lock: OriginLock,
    sandbox: RendererSandbox,
    ipc_ring: SharedMemRingBuffer,
    health: ProcessHealth,
    tabs: HashSet<TabId>,
    #[cfg(windows)]
    child_process: Option<std::process::Child>,
}

struct TabSlot {
    current_url: String,
    current_origin: SecurityOrigin,
    current_renderer: RendererProcessId,
    browsing_context_group_id: u64,
    scroll_x: f32,
    scroll_y: f32,
    history: Vec<String>,
    history_index: usize,
    bfcache: Vec<BfCacheEntry>,
    status: TabProcessStatus,
}

/// Coordinates Broker, Network, GPU/Compositor, and Site-Isolated Renderer processes.
pub struct MultiProcessOrchestrator {
    isolation: SiteIsolationManager,
    broker_health: ProcessHealth,
    network_health: ProcessHealth,
    gpu_health: ProcessHealth,
    renderers: HashMap<RendererProcessId, RendererRuntime>,
    tabs: HashMap<TabId, TabSlot>,
    next_bcg_id: u64,
    max_bfcache_per_tab: usize,
    sandbox_limits: SandboxLimits,
    ipc_max_payload: usize,
}

impl Default for MultiProcessOrchestrator {
    fn default() -> Self {
        Self::new(SandboxLimits::default())
    }
}

impl MultiProcessOrchestrator {
    #[must_use]
    pub fn new(sandbox_limits: SandboxLimits) -> Self {
        Self {
            isolation: SiteIsolationManager::new(),
            broker_health: ProcessHealth::Running,
            network_health: ProcessHealth::Running,
            gpu_health: ProcessHealth::Running,
            renderers: HashMap::new(),
            tabs: HashMap::new(),
            next_bcg_id: 1,
            max_bfcache_per_tab: 4,
            sandbox_limits,
            ipc_max_payload: DEFAULT_MAX_IPC_PAYLOAD_BYTES,
        }
    }

    #[must_use]
    pub fn service_health(&self, role: ProcessRole) -> ProcessHealth {
        match role {
            ProcessRole::Broker => self.broker_health.clone(),
            ProcessRole::Network => self.network_health.clone(),
            ProcessRole::GpuCompositor => self.gpu_health.clone(),
            ProcessRole::SiteRenderer(rid) => self.renderers.get(&rid).map_or_else(
                || ProcessHealth::Crashed {
                    reason: String::from("renderer not found"),
                },
                |r| r.health.clone(),
            ),
        }
    }

    #[must_use]
    pub fn tab_status(&self, tab_id: TabId) -> Option<TabProcessStatus> {
        self.tabs.get(&tab_id).map(|t| t.status.clone())
    }

    #[must_use]
    pub fn active_renderer_count(&self) -> usize {
        self.isolation.active_renderer_count()
    }

    #[must_use]
    pub fn renderer_lock(&self, renderer_id: RendererProcessId) -> Option<&OriginLock> {
        self.renderers.get(&renderer_id).map(|r| &r.lock)
    }

    /// Updates recorded scroll offset for `tab_id` (preserved inside `bfcache`).
    pub fn set_tab_scroll(&mut self, tab_id: TabId, scroll_x: f32, scroll_y: f32) {
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.scroll_x = scroll_x;
            tab.scroll_y = scroll_y;
        }
    }

    /// Navigates `tab_id` to `url` with `(coop, coep)` headers, routing through
    /// `SiteIsolationManager`, pushing a validated IPC `Navigate` frame, and populating `bfcache`.
    pub fn navigate_tab(
        &mut self,
        tab_id: TabId,
        url: &str,
        coop: CoopPolicy,
        coep: CoepPolicy,
    ) -> EngineResult<TabNavigationOutcome> {
        let target_origin =
            SecurityOrigin::from_url_str(url).map_err(|e| EngineError::NavigationFailed {
                url: url.to_owned(),
                reason: e.to_string(),
            })?;

        let (prev_renderer, prev_origin, prev_bcg) =
            self.tabs.get(&tab_id).map_or((None, None, None), |t| {
                (
                    Some(t.current_renderer),
                    Some(t.current_origin.clone()),
                    Some(t.browsing_context_group_id),
                )
            });

        let assignment = self.isolation.assign_for_navigation(
            prev_renderer,
            prev_origin.as_ref(),
            &target_origin,
            coop,
            coep,
        );
        let new_rid = assignment.renderer_id;

        if !self.renderers.contains_key(&new_rid) {
            let sandbox =
                RendererSandbox::with_limits(&target_origin.serialize(), self.sandbox_limits)
                    .map_err(|e| EngineError::InitFailed(e.to_string()))?;
            let ipc_ring = SharedMemRingBuffer::new_in_memory(64 * 1024, self.ipc_max_payload);
            self.renderers.insert(
                new_rid,
                RendererRuntime {
                    id: new_rid,
                    lock: assignment.lock.clone(),
                    sandbox,
                    ipc_ring,
                    health: ProcessHealth::Running,
                    tabs: HashSet::new(),
                    #[cfg(windows)]
                    child_process: None,
                },
            );
        }

        // Send and validate the navigation IPC frame through the renderer's ring buffer
        let nav_frame = IpcFrame {
            msg_type: IpcMessageType::Navigate,
            sender_renderer_id: new_rid.0 as u32,
            payload: url.as_bytes().to_vec(),
        };
        if let Some(rt) = self.renderers.get_mut(&new_rid) {
            rt.ipc_ring
                .push_frame(&nav_frame)
                .map_err(|e| EngineError::Render(e.to_string()))?;
            let echoed = rt
                .ipc_ring
                .pop_frame()
                .map_err(|e| EngineError::Render(e.to_string()))?
                .ok_or_else(|| EngineError::Render(String::from("missing echoed IPC frame")))?;
            let wire = encode_ipc_frame(&echoed, self.ipc_max_payload)
                .map_err(|e| EngineError::Render(e.to_string()))?;
            match validate_broker_packet(
                &mut self.isolation,
                new_rid,
                &wire,
                self.ipc_max_payload,
                Some(&target_origin),
            ) {
                IpcBrokerAction::Accept(_) => {}
                IpcBrokerAction::TerminateRenderer { reason, .. } => {
                    return Err(EngineError::Render(format!("IPC rejected: {reason}")));
                }
            }
        }

        // Detach from old renderer if process swapped
        if let Some(old_rid) = prev_renderer
            && old_rid != new_rid
            && let Some(old_rt) = self.renderers.get_mut(&old_rid)
        {
            old_rt.tabs.remove(&tab_id);
        }
        if let Some(new_rt) = self.renderers.get_mut(&new_rid) {
            new_rt.tabs.insert(tab_id);
        }

        let bcg_id = if assignment.swap_browsing_context_group || prev_bcg.is_none() {
            let id = self.next_bcg_id;
            self.next_bcg_id += 1;
            id
        } else {
            prev_bcg.unwrap_or(1)
        };

        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            // Save outgoing page into `bfcache` when its renderer is healthy and not swapping BCG
            let prev_alive = self
                .renderers
                .get(&tab.current_renderer)
                .is_some_and(|r| r.health == ProcessHealth::Running);
            if prev_alive && !assignment.swap_browsing_context_group {
                let entry = BfCacheEntry {
                    url: tab.current_url.clone(),
                    origin: tab.current_origin.clone(),
                    scroll_x: tab.scroll_x,
                    scroll_y: tab.scroll_y,
                    renderer_id: tab.current_renderer,
                    browsing_context_group_id: tab.browsing_context_group_id,
                };
                tab.bfcache.push(entry);
                if tab.bfcache.len() > self.max_bfcache_per_tab {
                    let _ = tab.bfcache.remove(0);
                }
            }
            let keep = tab.history_index + 1;
            if keep < tab.history.len() {
                tab.history.truncate(keep);
            }
            tab.history.push(url.to_owned());
            tab.history_index = tab.history.len().saturating_sub(1);
            url.clone_into(&mut tab.current_url);
            tab.current_origin = target_origin;
            tab.current_renderer = new_rid;
            tab.browsing_context_group_id = bcg_id;
            tab.scroll_x = 0.0;
            tab.scroll_y = 0.0;
            tab.status = TabProcessStatus::Running {
                renderer_id: new_rid,
                url: url.to_owned(),
            };
        } else {
            self.tabs.insert(
                tab_id,
                TabSlot {
                    current_url: url.to_owned(),
                    current_origin: target_origin,
                    current_renderer: new_rid,
                    browsing_context_group_id: bcg_id,
                    scroll_x: 0.0,
                    scroll_y: 0.0,
                    history: vec![url.to_owned()],
                    history_index: 0,
                    bfcache: Vec::new(),
                    status: TabProcessStatus::Running {
                        renderer_id: new_rid,
                        url: url.to_owned(),
                    },
                },
            );
        }

        Ok(TabNavigationOutcome {
            tab_id,
            renderer_id: new_rid,
            lock: assignment.lock,
            browsing_context_group_id: bcg_id,
            swapped_process: prev_renderer.is_some_and(|old| old != new_rid),
            clear_opener: assignment.clear_opener,
            restored_from_bfcache: false,
        })
    }

    /// Navigates `tab_id` backward, restoring instantaneously from `bfcache` (including scroll
    /// position) when the cached entry's renderer is still alive.
    pub fn go_back(&mut self, tab_id: TabId) -> EngineResult<Option<TabNavigationOutcome>> {
        let target_url = {
            let Some(tab) = self.tabs.get_mut(&tab_id) else {
                return Ok(None);
            };
            if tab.history_index == 0 {
                return Ok(None);
            }
            tab.history_index -= 1;
            tab.history[tab.history_index].clone()
        };

        let cached_pos = self.tabs.get(&tab_id).and_then(|t| {
            t.bfcache.iter().rposition(|e| {
                e.url == target_url
                    && self
                        .renderers
                        .get(&e.renderer_id)
                        .is_some_and(|r| r.health == ProcessHealth::Running)
            })
        });

        if let Some(idx) = cached_pos
            && let Some(tab) = self.tabs.get_mut(&tab_id)
        {
            let entry = tab.bfcache.remove(idx);
            let old_rid = tab.current_renderer;
            let restored_rid = entry.renderer_id;
            tab.current_url = entry.url.clone();
            tab.current_origin = entry.origin;
            tab.current_renderer = restored_rid;
            tab.browsing_context_group_id = entry.browsing_context_group_id;
            tab.scroll_x = entry.scroll_x;
            tab.scroll_y = entry.scroll_y;
            tab.status = TabProcessStatus::Running {
                renderer_id: restored_rid,
                url: entry.url,
            };
            if old_rid != restored_rid
                && let Some(old_rt) = self.renderers.get_mut(&old_rid)
            {
                old_rt.tabs.remove(&tab_id);
            }
            let lock = self.renderers.get_mut(&restored_rid).map_or_else(
                || OriginLock::Opaque(0),
                |rt| {
                    rt.tabs.insert(tab_id);
                    rt.lock.clone()
                },
            );
            return Ok(Some(TabNavigationOutcome {
                tab_id,
                renderer_id: restored_rid,
                lock,
                browsing_context_group_id: entry.browsing_context_group_id,
                swapped_process: old_rid != restored_rid,
                clear_opener: false,
                restored_from_bfcache: true,
            }));
        }

        let outcome = self.navigate_tab(
            tab_id,
            &target_url,
            CoopPolicy::UnsafeNone,
            CoepPolicy::UnsafeNone,
        )?;
        Ok(Some(outcome))
    }

    /// Returns the restored `(scroll_x, scroll_y)` of `tab_id`.
    #[must_use]
    pub fn tab_scroll(&self, tab_id: TabId) -> Option<(f32, f32)> {
        self.tabs.get(&tab_id).map(|t| (t.scroll_x, t.scroll_y))
    }

    /// Validates an incoming raw IPC packet from `renderer_id` and terminates ONLY that renderer
    /// if the packet is malformed, oversized, or attempts an `OriginLock` violation.
    pub fn handle_renderer_ipc(
        &mut self,
        renderer_id: RendererProcessId,
        raw_packet: &[u8],
        claimed_origin: Option<&SecurityOrigin>,
    ) -> IpcBrokerAction {
        let action = validate_broker_packet(
            &mut self.isolation,
            renderer_id,
            raw_packet,
            self.ipc_max_payload,
            claimed_origin,
        );
        if let IpcBrokerAction::TerminateRenderer { ref reason, .. } = action {
            self.crash_renderer_internal(renderer_id, reason);
        }
        action
    }

    /// Spawns a real OS child process inside `renderer_id`'s Windows Job Object sandbox.
    #[cfg(windows)]
    pub fn attach_real_sandboxed_child(
        &mut self,
        renderer_id: RendererProcessId,
        program: &str,
        args: &[&str],
    ) -> EngineResult<()> {
        let rt = self
            .renderers
            .get_mut(&renderer_id)
            .ok_or_else(|| EngineError::Render(String::from("unknown renderer")))?;
        let child = rt
            .sandbox
            .spawn_child_in_job(program, args)
            .map_err(|e| EngineError::InitFailed(e.to_string()))?;
        rt.child_process = Some(child);
        Ok(())
    }

    /// Simulates (or handles) a renderer crash: kills ONLY that renderer's Job Object sandbox,
    /// marks ONLY its tabs as `Crashed`, and leaves Broker, Network, GPU, and sibling site tabs intact.
    pub fn simulate_renderer_crash(
        &mut self,
        renderer_id: RendererProcessId,
        reason: impl Into<String>,
    ) -> Vec<TabId> {
        let reason_s = reason.into();
        let _ = self
            .isolation
            .terminate_renderer(renderer_id, reason_s.clone());
        self.crash_renderer_internal(renderer_id, &reason_s)
    }

    fn crash_renderer_internal(
        &mut self,
        renderer_id: RendererProcessId,
        reason: &str,
    ) -> Vec<TabId> {
        let affected_tabs: Vec<TabId> = if let Some(rt) = self.renderers.get_mut(&renderer_id) {
            rt.health = ProcessHealth::Crashed {
                reason: reason.to_owned(),
            };
            #[cfg(windows)]
            {
                let _ = rt.sandbox.terminate_all(0xC000_0005);
                if let Some(mut child) = rt.child_process.take() {
                    let _ = child.wait();
                }
            }
            rt.tabs.iter().copied().collect()
        } else {
            Vec::new()
        };

        for &tid in &affected_tabs {
            if let Some(tab) = self.tabs.get_mut(&tid) {
                tab.bfcache.retain(|e| e.renderer_id != renderer_id);
                tab.status = TabProcessStatus::Crashed {
                    last_url: tab.current_url.clone(),
                    reason: reason.to_owned(),
                };
            }
        }
        affected_tabs
    }

    /// One-click recovery for a crashed tab: allocates a fresh sandboxed isolated renderer
    /// and reloads the tab's last URL without disturbing any sibling tabs.
    pub fn recover_crashed_tab(&mut self, tab_id: TabId) -> EngineResult<TabNavigationOutcome> {
        let last_url = match self.tabs.get(&tab_id).map(|t| &t.status) {
            Some(TabProcessStatus::Crashed { last_url, .. }) => last_url.clone(),
            Some(TabProcessStatus::Running { url, .. }) => url.clone(),
            None => {
                return Err(EngineError::Render(format!(
                    "cannot recover unknown tab {}",
                    tab_id.raw()
                )));
            }
        };
        self.navigate_tab(
            tab_id,
            &last_url,
            CoopPolicy::UnsafeNone,
            CoepPolicy::UnsafeNone,
        )
    }

    /// Returns the `RendererProcessId` currently hosting `tab_id`.
    #[must_use]
    pub fn tab_renderer(&self, tab_id: TabId) -> Option<RendererProcessId> {
        self.tabs.get(&tab_id).map(|t| t.current_renderer)
    }

    /// Exposes the sandbox handle for `renderer_id` (for diagnostics/tests).
    #[must_use]
    pub fn renderer_sandbox(&self, renderer_id: RendererProcessId) -> Option<&RendererSandbox> {
        self.renderers.get(&renderer_id).map(|r| &r.sandbox)
    }

    #[must_use]
    pub const fn renderer_id_of(rt_id: u64) -> RendererProcessId {
        RendererProcessId(rt_id)
    }
}

impl Drop for MultiProcessOrchestrator {
    fn drop(&mut self) {
        for rt in self.renderers.values_mut() {
            let _ = rt.id;
            #[cfg(windows)]
            {
                let _ = rt.sandbox.terminate_all(0);
                if let Some(mut child) = rt.child_process.take() {
                    let _ = child.wait();
                }
            }
        }
    }
}
