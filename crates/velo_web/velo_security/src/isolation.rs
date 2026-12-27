//! Site Isolation Manager & Broker-side `OriginLock` enforcement:
//! assigns dedicated renderer processes per Site/Origin isolation boundary and blocks
//! cross-origin storage/DOM/cookie spoofing from compromised renderers.

use crate::policy::{
    CoepPolicy, CoopPolicy, PolicyViolation, SecurityOrigin, SiteKey,
    evaluate_coop_coep_navigation, is_cross_origin_isolated,
};
use std::collections::HashMap;
use std::fmt;

/// Unique broker-assigned identifier for an isolated renderer process slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RendererProcessId(pub u64);

/// Broker-enforced security lock bound permanently to a renderer process.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OriginLock {
    /// Standard Site Isolation: locked to a single `scheme://eTLD+1` site.
    Site(SiteKey),
    /// Strict Origin Isolation (COOP+COEP cross-origin isolated or origin-keyed agent cluster).
    ExactOrigin(SecurityOrigin),
    /// Unique opaque principal (sandboxed iframe / opaque context).
    Opaque(u64),
}

impl OriginLock {
    /// Derives the appropriate `OriginLock` for `(origin, coop, coep)`.
    #[must_use]
    pub fn for_navigation(origin: &SecurityOrigin, coop: CoopPolicy, coep: CoepPolicy) -> Self {
        match origin {
            SecurityOrigin::Opaque(nonce) => Self::Opaque(*nonce),
            SecurityOrigin::Tuple(_) => {
                if is_cross_origin_isolated(coop, coep) || coop == CoopPolicy::SameOrigin {
                    Self::ExactOrigin(origin.clone())
                } else {
                    Self::Site(origin.site_key())
                }
            }
        }
    }

    /// Returns `true` if `origin` is permitted to execute or commit inside a renderer holding this lock.
    #[must_use]
    pub fn allows_origin(&self, origin: &SecurityOrigin) -> bool {
        match self {
            Self::Site(site_key) => origin.site_key() == *site_key,
            Self::ExactOrigin(locked) => locked.is_same_origin(origin),
            Self::Opaque(nonce) => matches!(origin, SecurityOrigin::Opaque(n) if n == nonce),
        }
    }
}

impl fmt::Display for OriginLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Site(site) => write!(f, "site({site})"),
            Self::ExactOrigin(origin) => write!(f, "origin({})", origin.serialize()),
            Self::Opaque(nonce) => write!(f, "opaque({nonce})"),
        }
    }
}

/// Live metadata tracked by the Broker for an isolated renderer process.
#[derive(Debug, Clone)]
pub struct RendererSlot {
    pub id: RendererProcessId,
    pub lock: OriginLock,
    pub coop: CoopPolicy,
    pub coep: CoepPolicy,
    pub cross_origin_isolated: bool,
    pub alive: bool,
    pub termination_reason: Option<String>,
}

/// Outcome of routing a navigation through `SiteIsolationManager`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendererAssignment {
    pub renderer_id: RendererProcessId,
    pub lock: OriginLock,
    pub spawned_new_process: bool,
    pub swap_browsing_context_group: bool,
    pub clear_opener: bool,
    pub cross_origin_isolated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ProcessPoolKey {
    lock: OriginLock,
    cross_origin_isolated: bool,
    coop: CoopPolicy,
}

/// Broker-side Site Isolation process allocator and `OriginLock` verifier.
#[derive(Debug, Default)]
pub struct SiteIsolationManager {
    next_id: u64,
    slots: HashMap<RendererProcessId, RendererSlot>,
    pool: HashMap<ProcessPoolKey, RendererProcessId>,
}

impl SiteIsolationManager {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Assigns an isolated renderer process for navigating to `(target_origin, target_coop, target_coep)`.
    ///
    /// Guarantees:
    /// - Cross-site navigations ALWAYS land in a distinct renderer locked to the target site.
    /// - COOP/COEP isolation mismatches trigger a Browsing Context Group swap + `opener` severing
    ///   and allocate a separate renderer process even for same-origin targets.
    pub fn assign_for_navigation(
        &mut self,
        current_renderer: Option<RendererProcessId>,
        current_origin: Option<&SecurityOrigin>,
        target_origin: &SecurityOrigin,
        target_coop: CoopPolicy,
        target_coep: CoepPolicy,
    ) -> RendererAssignment {
        let target_coi = is_cross_origin_isolated(target_coop, target_coep);
        let lock = OriginLock::for_navigation(target_origin, target_coop, target_coep);

        let (swap_group, clear_opener) = if let (Some(cur_id), Some(cur_orig)) =
            (current_renderer, current_origin)
            && let Some(cur_slot) = self.slots.get(&cur_id)
        {
            let dec = evaluate_coop_coep_navigation(
                cur_orig,
                cur_slot.coop,
                cur_slot.coep,
                target_origin,
                target_coop,
                target_coep,
            );
            (dec.swap_browsing_context_group, dec.clear_opener)
        } else {
            (false, false)
        };

        let pool_key = ProcessPoolKey {
            lock: lock.clone(),
            cross_origin_isolated: target_coi,
            coop: target_coop,
        };

        if let Some(&existing_id) = self.pool.get(&pool_key)
            && self.slots.get(&existing_id).is_some_and(|s| s.alive)
            && (!swap_group || Some(existing_id) != current_renderer)
        {
            return RendererAssignment {
                renderer_id: existing_id,
                lock,
                spawned_new_process: false,
                swap_browsing_context_group: swap_group,
                clear_opener,
                cross_origin_isolated: target_coi,
            };
        }

        self.next_id += 1;
        let new_id = RendererProcessId(self.next_id);
        let slot = RendererSlot {
            id: new_id,
            lock: lock.clone(),
            coop: target_coop,
            coep: target_coep,
            cross_origin_isolated: target_coi,
            alive: true,
            termination_reason: None,
        };
        self.slots.insert(new_id, slot);
        self.pool.insert(pool_key, new_id);

        RendererAssignment {
            renderer_id: new_id,
            lock,
            spawned_new_process: true,
            swap_browsing_context_group: swap_group,
            clear_opener,
            cross_origin_isolated: target_coi,
        }
    }

    /// Verifies in the Broker whether `renderer_id` is authorized to access/commit `claimed_origin`
    /// (cookies, IndexedDB, localStorage, DOM commit). Never trusts renderer-supplied origin headers.
    pub fn verify_renderer_access(
        &self,
        renderer_id: RendererProcessId,
        claimed_origin: &SecurityOrigin,
    ) -> Result<(), PolicyViolation> {
        let Some(slot) = self.slots.get(&renderer_id) else {
            return Err(PolicyViolation::OriginLockViolation {
                renderer_id: renderer_id.0,
                locked: String::from("<unknown-renderer>"),
                attempted: claimed_origin.serialize(),
            });
        };
        if !slot.alive {
            return Err(PolicyViolation::OriginLockViolation {
                renderer_id: renderer_id.0,
                locked: format!("{}(terminated)", slot.lock),
                attempted: claimed_origin.serialize(),
            });
        }
        if slot.lock.allows_origin(claimed_origin) {
            Ok(())
        } else {
            Err(PolicyViolation::OriginLockViolation {
                renderer_id: renderer_id.0,
                locked: slot.lock.to_string(),
                attempted: claimed_origin.serialize(),
            })
        }
    }

    /// Marks `renderer_id` terminated (e.g. crash or invalid IPC / OriginLock kill policy)
    /// and removes it from the active reuse pool.
    pub fn terminate_renderer(
        &mut self,
        renderer_id: RendererProcessId,
        reason: impl Into<String>,
    ) -> bool {
        let Some(slot) = self.slots.get_mut(&renderer_id) else {
            return false;
        };
        slot.alive = false;
        slot.termination_reason = Some(reason.into());
        self.pool.retain(|_, &mut pid| pid != renderer_id);
        true
    }

    #[must_use]
    pub fn get(&self, renderer_id: RendererProcessId) -> Option<&RendererSlot> {
        self.slots.get(&renderer_id)
    }

    #[must_use]
    pub fn active_renderer_count(&self) -> usize {
        self.slots.values().filter(|s| s.alive).count()
    }
}
