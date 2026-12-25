//! Zero-RAM, on-demand micro-animation primitives (`f32` + Cubic-Out easing).
//!
//! No extra textures, no background threads, and zero idle CPU:
//! `BrowserApp::subscription()` attaches `window::frames()` ONLY while
//! `UiAnimations::is_active()` returns `true`.

use iced::Color;
use std::time::Instant;
use velo_core::TabId;

/// Cubic-Out easing curve: `1 - (1 - t)^3`.
#[inline]
#[must_use]
pub fn cubic_out(t: f32) -> f32 {
    let clamped = t.clamp(0.0, 1.0);
    let inv = 1.0 - clamped;
    1.0 - (inv * inv * inv)
}

/// Linearly interpolates between `a` and `b` by factor `t`.
#[inline]
#[must_use]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Smoothly interpolates RGBA color channels by factor `t`.
#[inline]
#[must_use]
pub fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color {
        r: lerp(a.r, b.r, t),
        g: lerp(a.g, b.g, t),
        b: lerp(a.b, b.b, t),
        a: lerp(a.a, b.a, t),
    }
}

/// Lightweight scalar tween (~24 bytes, zero heap allocation).
#[derive(Debug, Clone, Copy)]
pub struct Tween {
    from: f32,
    to: f32,
    value: f32,
    started_at: Instant,
    duration_secs: f32,
    active: bool,
}

impl Tween {
    #[must_use]
    pub fn settled(initial: f32) -> Self {
        Self {
            from: initial,
            to: initial,
            value: initial,
            started_at: Instant::now(),
            duration_secs: 0.0,
            active: false,
        }
    }

    pub fn animate_to(&mut self, target: f32, duration_ms: u16, now: Instant) {
        if (self.to - target).abs() < 0.001 && (self.value - target).abs() < 0.001 {
            self.active = false;
            self.value = target;
            return;
        }
        self.from = self.value;
        self.to = target;
        self.started_at = now;
        self.duration_secs = f32::from(duration_ms) / 1000.0;
        self.active = duration_ms > 0;
        if !self.active {
            self.value = target;
        }
    }

    #[must_use]
    pub const fn value(&self) -> f32 {
        self.value
    }

    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Advances the tween using Cubic-Out easing. Returns `true` on the frame it settles.
    pub fn tick(&mut self, now: Instant) -> bool {
        if !self.active {
            return false;
        }
        let elapsed = now.saturating_duration_since(self.started_at).as_secs_f32();
        if elapsed >= self.duration_secs || self.duration_secs <= 0.0 {
            self.value = self.to;
            self.active = false;
            return true;
        }
        let eased = cubic_out(elapsed / self.duration_secs);
        self.value = lerp(self.from, self.to, eased);
        false
    }
}

/// 2px Vercel-style top loading progress bar state machine.
#[derive(Debug, Clone, Copy)]
pub struct LoadingBarState {
    pub progress: f32,
    pub opacity: f32,
    phase: LoadingPhase,
    last_tick: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoadingPhase {
    Idle,
    Loading,
    Finishing,
    FadingOut,
}

impl Default for LoadingBarState {
    fn default() -> Self {
        Self {
            progress: 0.0,
            opacity: 0.0,
            phase: LoadingPhase::Idle,
            last_tick: Instant::now(),
        }
    }
}

impl LoadingBarState {
    pub fn start(&mut self, now: Instant) {
        self.progress = 0.08;
        self.opacity = 1.0;
        self.phase = LoadingPhase::Loading;
        self.last_tick = now;
    }

    pub fn finish(&mut self, now: Instant) {
        if self.phase != LoadingPhase::Idle {
            self.phase = LoadingPhase::Finishing;
            self.last_tick = now;
        }
    }

    pub fn reset(&mut self) {
        self.progress = 0.0;
        self.opacity = 0.0;
        self.phase = LoadingPhase::Idle;
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.phase != LoadingPhase::Idle
    }

    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.opacity > 0.01 && self.progress > 0.0
    }

    pub fn tick(&mut self, now: Instant) {
        if self.phase == LoadingPhase::Idle {
            return;
        }
        let dt = now
            .saturating_duration_since(self.last_tick)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.last_tick = now;

        match self.phase {
            LoadingPhase::Idle => {}
            LoadingPhase::Loading => {
                // Smooth asymptotic climb toward 88% while awaiting page load completion.
                let remaining = (0.88 - self.progress).max(0.0);
                self.progress += remaining * (2.6 * dt).min(0.25);
                self.opacity = 1.0;
            }
            LoadingPhase::Finishing => {
                self.progress = (self.progress + 5.5 * dt).min(1.0);
                if self.progress >= 0.999 {
                    self.progress = 1.0;
                    self.phase = LoadingPhase::FadingOut;
                }
            }
            LoadingPhase::FadingOut => {
                self.opacity = (self.opacity - 4.8 * dt).max(0.0);
                if self.opacity <= 0.005 {
                    self.reset();
                }
            }
        }
    }
}

/// Consolidated micro-animation controller for the entire Velo chrome.
#[derive(Debug)]
pub struct UiAnimations {
    /// Command palette (`Ctrl+K`) open/close 140ms fade + vertical `-8px -> 0px` slide.
    pub palette: Tween,
    /// Address bar focus 100ms border/surface highlight.
    pub address_focus: Tween,
    /// Newly opened tab 120ms width/opacity entrance.
    pub tab_enter: Option<(TabId, Tween)>,
    /// 2px Vercel progress bar beneath the 38px topbar.
    pub loading: LoadingBarState,
}

impl Default for UiAnimations {
    fn default() -> Self {
        Self {
            palette: Tween::settled(0.0),
            address_focus: Tween::settled(0.0),
            tab_enter: None,
            loading: LoadingBarState::default(),
        }
    }
}

impl UiAnimations {
    /// Returns `true` ONLY when at least one micro-animation requires frame ticks.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.palette.is_active()
            || self.address_focus.is_active()
            || self.tab_enter.as_ref().is_some_and(|(_, t)| t.is_active())
            || self.loading.is_active()
    }

    pub fn open_palette(&mut self, now: Instant) {
        self.palette = Tween::settled(0.0);
        self.palette.animate_to(1.0, 140, now);
    }

    pub fn close_palette(&mut self, now: Instant) {
        self.palette.animate_to(0.0, 110, now);
    }

    pub fn set_address_focused(&mut self, focused: bool, now: Instant) {
        self.address_focus
            .animate_to(if focused { 1.0 } else { 0.0 }, 100, now);
    }

    pub fn trigger_tab_enter(&mut self, tab_id: TabId, now: Instant) {
        let mut tween = Tween::settled(0.0);
        tween.animate_to(1.0, 120, now);
        self.tab_enter = Some((tab_id, tween));
    }

    #[must_use]
    pub fn tab_width_factor(&self, tab_id: TabId) -> f32 {
        match &self.tab_enter {
            Some((id, tween)) if *id == tab_id => lerp(0.55, 1.0, tween.value()),
            _ => 1.0,
        }
    }

    /// Advances all active micro-animations.
    pub fn tick(&mut self, now: Instant) {
        let _ = self.palette.tick(now);
        let _ = self.address_focus.tick(now);
        if let Some((_, tween)) = &mut self.tab_enter
            && tween.tick(now)
        {
            self.tab_enter = None;
        }
        self.loading.tick(now);
    }
}
