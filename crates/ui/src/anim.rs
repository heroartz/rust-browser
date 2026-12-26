//! Zero-RAM, on-demand micro-animation primitives (`f32` + Cubic-Out easing).
//!
//! No extra textures, no background threads, and zero idle CPU:
//! `BrowserApp::subscription()` attaches `window::frames()` ONLY while
//! `UiAnimations::is_active()` returns `true`.

use iced::Color;
use std::time::Instant;
use velo_core::{TabId, TabMeta};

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

/// Scales the alpha channel of `color` by `factor`.
#[inline]
#[must_use]
pub fn with_alpha(color: Color, factor: f32) -> Color {
    Color {
        a: (color.a * factor).clamp(0.0, 1.0),
        ..color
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

/// Ghost metadata for a tab smoothly collapsing out of the strip/sidebar (`135ms`).
#[derive(Debug, Clone)]
pub struct ClosingTab {
    pub tab: TabMeta,
    pub index: usize,
    pub tween: Tween,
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

/// Zero-allocation live FPS meter using an exponential moving average over real
/// DX12 swapchain frame intervals (`window::frames()`), publishing smoothly every 250ms.
#[derive(Debug, Clone, Copy)]
pub struct FpsMeter {
    last_frame: Option<Instant>,
    last_dwm: Option<(Instant, u64, u64)>,
    ema_frame_secs: f32,
    last_publish: Instant,
    displayed_fps: u32,
}

impl Default for FpsMeter {
    fn default() -> Self {
        Self {
            last_frame: None,
            last_dwm: None,
            ema_frame_secs: 0.0,
            last_publish: Instant::now(),
            displayed_fps: 0,
        }
    }
}

impl FpsMeter {
    /// Records an actual presented frame timestamp and refreshes `displayed_fps` every 250ms.
    pub fn record_frame(&mut self, now: Instant) {
        if let Some(prev) = self.last_frame {
            let dt = now.saturating_duration_since(prev).as_secs_f32();
            // Ignore idle pauses (> 80ms) or duplicate same-millisecond timestamps so an idle gap
            // between interactions is never misreported as a 5 FPS drop.
            if (0.001..=0.08).contains(&dt) {
                if self.ema_frame_secs <= 0.0 {
                    self.ema_frame_secs = dt;
                } else {
                    self.ema_frame_secs = lerp(self.ema_frame_secs, dt, 0.14);
                }
            }
        }
        self.last_frame = Some(now);

        if self.ema_frame_secs > 0.0
            && (self.displayed_fps == 0
                || now.saturating_duration_since(self.last_publish).as_millis() >= 250)
        {
            let fps = (1.0 / self.ema_frame_secs).round().clamp(1.0, 999.0) as u32;
            self.displayed_fps = fps;
            self.last_publish = now;
        }
    }

    /// Clears the previous frame timestamp when animations go idle so the next
    /// interaction starts fresh instead of measuring the idle gap as a slow frame.
    pub fn on_idle(&mut self) {
        self.last_frame = None;
    }

    /// Updates live FPS from a Windows DWM composition timing snapshot (zero extra GPU frames).
    pub fn record_dwm_sample(
        &mut self,
        total_frames: u64,
        dropped_frames: u64,
        refresh_hz: u32,
        now: Instant,
    ) {
        if let Some((prev_time, prev_total, prev_dropped)) = self.last_dwm {
            let elapsed = now.saturating_duration_since(prev_time).as_secs_f64();
            if elapsed >= 0.25 {
                let d_total = total_frames.saturating_sub(prev_total);
                let d_dropped = dropped_frames.saturating_sub(prev_dropped);
                let delivered = d_total.saturating_sub(d_dropped);
                let measured = (delivered as f64 / elapsed)
                    .round()
                    .clamp(0.0, f64::from(refresh_hz)) as u32;
                self.displayed_fps = if measured == 0 { refresh_hz } else { measured };
                self.last_dwm = Some((now, total_frames, dropped_frames));
                self.last_publish = now;
            }
        } else {
            self.last_dwm = Some((now, total_frames, dropped_frames));
            if self.displayed_fps == 0 {
                self.displayed_fps = refresh_hz;
            }
        }
    }

    /// Resets frame delta tracking (e.g. when telemetry badge is toggled off or minimized).
    pub fn reset(&mut self) {
        self.last_frame = None;
        self.last_dwm = None;
        self.ema_frame_secs = 0.0;
        self.displayed_fps = 0;
    }

    #[must_use]
    pub const fn fps(&self) -> u32 {
        self.displayed_fps
    }
}

/// Consolidated micro-animation controller for the entire Velo chrome.
#[derive(Debug)]
pub struct UiAnimations {
    /// When `true` (Eco / Low-Hardware mode), transitions snap immediately (0 `window::frames()`).
    pub reduced_motion: bool,
    /// Command palette (`Ctrl+K`) open/close 140ms fade + vertical `-8px -> 0px` slide.
    pub palette: Tween,
    /// Address bar focus 100ms border/surface highlight.
    pub address_focus: Tween,
    /// Newly opened tab 145ms width/height + opacity entrance.
    pub tab_enter: Option<(TabId, Tween)>,
    /// Smooth active-tab indicator illumination (`130ms`).
    pub tab_activate: Option<(TabId, Tween)>,
    /// Smooth liquid hover fade-in (`95ms`) and trail fade-out (`155ms`) per tab.
    pub tab_hovers: Vec<(TabId, Tween)>,
    /// Tabs currently playing a `120ms` collapse + fade-out exit animation.
    pub closing_tabs: Vec<ClosingTab>,
    /// Subtle `125ms` entrance settle for docked `[•••]` Menu & Downloads side panels.
    pub panel_open: Tween,
    /// Subtle `115ms` vertical settle when switching `velo://settings` sections.
    pub settings_section: Tween,
    /// 2px Vercel progress bar beneath the topbar.
    pub loading: LoadingBarState,
    /// Live real DX12 frame-rate telemetry meter.
    pub fps: FpsMeter,
}

impl Default for UiAnimations {
    fn default() -> Self {
        Self {
            reduced_motion: false,
            palette: Tween::settled(0.0),
            address_focus: Tween::settled(0.0),
            tab_enter: None,
            tab_activate: None,
            tab_hovers: Vec::new(),
            closing_tabs: Vec::new(),
            panel_open: Tween::settled(1.0),
            settings_section: Tween::settled(1.0),
            loading: LoadingBarState::default(),
            fps: FpsMeter::default(),
        }
    }
}

impl UiAnimations {
    /// Enables or disables reduced-motion (Eco mode). When enabled, all running tweens settle immediately.
    pub fn set_reduced_motion(&mut self, reduced: bool) {
        self.reduced_motion = reduced;
        if reduced {
            self.palette = Tween::settled(self.palette.to);
            self.address_focus = Tween::settled(self.address_focus.to);
            self.tab_enter = None;
            self.tab_activate = None;
            self.tab_hovers.clear();
            self.closing_tabs.clear();
            self.panel_open = Tween::settled(1.0);
            self.settings_section = Tween::settled(1.0);
        }
    }

    /// Returns `true` ONLY when at least one micro-animation requires frame ticks.
    #[must_use]
    pub fn is_active(&self) -> bool {
        if self.reduced_motion {
            return false;
        }
        self.palette.is_active()
            || self.address_focus.is_active()
            || self.tab_enter.as_ref().is_some_and(|(_, t)| t.is_active())
            || self
                .tab_activate
                .as_ref()
                .is_some_and(|(_, t)| t.is_active())
            || self.tab_hovers.iter().any(|(_, t)| t.is_active())
            || !self.closing_tabs.is_empty()
            || self.panel_open.is_active()
            || self.settings_section.is_active()
            || self.loading.is_active()
    }

    pub fn open_palette(&mut self, now: Instant) {
        if self.reduced_motion {
            self.palette = Tween::settled(1.0);
            return;
        }
        self.palette = Tween::settled(0.0);
        self.palette.animate_to(1.0, 95, now);
    }

    pub fn close_palette(&mut self, now: Instant) {
        if self.reduced_motion {
            self.palette = Tween::settled(0.0);
            return;
        }
        self.palette.animate_to(0.0, 80, now);
    }

    pub fn set_address_focused(&mut self, focused: bool, now: Instant) {
        let target = if focused { 1.0 } else { 0.0 };
        if self.reduced_motion {
            self.address_focus = Tween::settled(target);
            return;
        }
        self.address_focus.animate_to(target, 100, now);
    }

    pub fn trigger_tab_enter(&mut self, tab_id: TabId, now: Instant) {
        if self.reduced_motion {
            self.tab_enter = None;
            return;
        }
        let mut tween = Tween::settled(0.0);
        tween.animate_to(1.0, 135, now);
        self.tab_enter = Some((tab_id, tween));
    }

    pub fn trigger_tab_activate(&mut self, tab_id: TabId, now: Instant) {
        if self.reduced_motion {
            self.tab_activate = None;
            return;
        }
        let mut tween = Tween::settled(0.0);
        tween.animate_to(1.0, 120, now);
        self.tab_activate = Some((tab_id, tween));
    }

    pub fn trigger_panel_open(&mut self, _now: Instant) {
        // Snap panels open in a single GPU frame (<0.3ms) to keep menus instantaneous
        // and guarantee 100% static SVG atlas cache hits.
        self.panel_open = Tween::settled(1.0);
    }

    pub fn trigger_settings_section(&mut self, _now: Instant) {
        // Snap Settings section switches in a single frame with zero layout jitter.
        self.settings_section = Tween::settled(1.0);
    }

    pub fn set_tab_hovered(&mut self, next: Option<TabId>, now: Instant) {
        if self.reduced_motion {
            self.tab_hovers.clear();
            if let Some(id) = next {
                self.tab_hovers.push((id, Tween::settled(1.0)));
            }
            return;
        }
        for (id, tween) in &mut self.tab_hovers {
            if Some(*id) == next {
                tween.animate_to(1.0, 95, now);
            } else {
                tween.animate_to(0.0, 155, now);
            }
        }
        if let Some(target_id) = next
            && !self.tab_hovers.iter().any(|(id, _)| *id == target_id)
        {
            let mut tween = Tween::settled(0.0);
            tween.animate_to(1.0, 95, now);
            self.tab_hovers.push((target_id, tween));
        }
    }

    pub fn trigger_tab_close(&mut self, tab: TabMeta, index: usize, now: Instant) {
        if self.reduced_motion {
            self.closing_tabs.clear();
            return;
        }
        let closed_id = tab.id;
        if self
            .tab_enter
            .as_ref()
            .is_some_and(|(id, _)| *id == closed_id)
        {
            self.tab_enter = None;
        }
        self.tab_hovers.retain(|(id, _)| *id != closed_id);

        // Adjust indices of any already-closing ghosts after `index`.
        for ghost in &mut self.closing_tabs {
            if ghost.index > index {
                ghost.index -= 1;
            }
        }

        let mut tween = Tween::settled(1.0);
        tween.animate_to(0.0, 120, now);
        self.closing_tabs.push(ClosingTab { tab, index, tween });
    }

    /// Returns `0.0..=1.0` entrance factor for `tab_id` (`1.0` when settled).
    #[must_use]
    pub fn tab_enter_factor(&self, tab_id: TabId) -> f32 {
        match &self.tab_enter {
            Some((id, tween)) if *id == tab_id => tween.value(),
            _ => 1.0,
        }
    }

    /// Returns `0.0..=1.0` active-highlight factor for `tab_id` (`1.0` when settled).
    #[must_use]
    pub fn tab_activate_factor(&self, tab_id: TabId) -> f32 {
        match &self.tab_activate {
            Some((id, tween)) if *id == tab_id => tween.value(),
            _ => 1.0,
        }
    }

    /// Returns `0.0..=1.0` smooth hover glow factor for `tab_id`.
    #[must_use]
    pub fn tab_hover_factor(&self, tab_id: TabId) -> f32 {
        self.tab_hovers
            .iter()
            .find(|(id, _)| *id == tab_id)
            .map_or(0.0, |(_, tween)| tween.value())
    }

    /// Advances all active micro-animations and prunes settled entries.
    pub fn tick(&mut self, now: Instant) {
        let _ = self.palette.tick(now);
        let _ = self.address_focus.tick(now);
        if let Some((_, tween)) = &mut self.tab_enter
            && tween.tick(now)
        {
            self.tab_enter = None;
        }
        if let Some((_, tween)) = &mut self.tab_activate
            && tween.tick(now)
        {
            self.tab_activate = None;
        }
        for (_, tween) in &mut self.tab_hovers {
            let _ = tween.tick(now);
        }
        self.tab_hovers
            .retain(|(_, tween)| tween.is_active() || tween.value() > 0.005);

        for ghost in &mut self.closing_tabs {
            let _ = ghost.tween.tick(now);
        }
        self.closing_tabs
            .retain(|ghost| ghost.tween.is_active() && ghost.tween.value() > 0.01);

        let _ = self.panel_open.tick(now);
        let _ = self.settings_section.tick(now);
        self.loading.tick(now);
        if !self.is_active() {
            self.fps.on_idle();
        }
    }
}
