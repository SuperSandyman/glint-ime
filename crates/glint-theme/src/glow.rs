//! Glint glow parameters, low-intensity animation state machine and UI
//! fallback policy.
//!
//! The animation never blocks input handling: triggering only records a start
//! timestamp and frame queries are pure O(1). When the animation is disabled,
//! suppressed by motion reduction, or finished, `next_deadline_ms()` returns
//! `None`, which tells the UI to stop its redraw timer while idle.

use crate::color::Color;
use crate::spec::{GlowSpec, MAX_GLOW_INTENSITY, MAX_GLOW_DURATION_MS, MIN_GLOW_DURATION_MS};
use serde::{Deserialize, Serialize};

/// Resolved glow parameters handed to the addon/UI layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlowParams {
    pub duration_ms: u16,
    pub intensity: f32,
    pub enabled: bool,
    /// Theme-level motion reduction request (`reduce_motion` in ThemeSpec).
    pub reduce_motion: bool,
    /// Low-luminance overlay color derived from the resolved accent/highlight.
    pub color_hex: String,
    /// Opaque overlay color (kept separately for tests/UI blending).
    #[serde(skip)]
    pub color: Color,
}

impl GlowParams {
    pub fn new(spec: &GlowSpec, reduce_motion: bool, color: Color) -> Self {
        Self {
            duration_ms: spec.duration_ms,
            intensity: spec.intensity,
            enabled: spec.enabled,
            reduce_motion,
            color_hex: color.to_hex(),
            color,
        }
    }

    /// True only when the glow is enabled, the theme does not request reduced
    /// motion, the system did not request reduced motion, and the parameters
    /// are inside the low-intensity 120..=180 ms envelope.
    pub fn can_animate(&self, motion_reduced: bool) -> bool {
        self.enabled
            && !self.reduce_motion
            && !motion_reduced
            && (MIN_GLOW_DURATION_MS..=MAX_GLOW_DURATION_MS).contains(&self.duration_ms)
            && self.intensity.is_finite()
            && self.intensity > 0.0
            && self.intensity <= MAX_GLOW_INTENSITY
    }

    /// Alpha envelope in `[0, intensity]`; decays smoothly to zero by
    /// `duration_ms`. Before start/after end it is zero.
    pub fn alpha_at(&self, elapsed_ms: u64) -> f32 {
        if self.intensity <= 0.0 || elapsed_ms >= self.duration_ms as u64 {
            return 0.0;
        }
        let t = elapsed_ms as f32 / self.duration_ms as f32;
        let remaining = (1.0 - t).clamp(0.0, 1.0);
        self.intensity * remaining * remaining
    }
}

/// Presentation choice for the candidate UI.
///
/// `StandardClassicUi` is the fallback: static themed classicui rendering with
/// no Glint overlay animation and no redraw timer.
#[derive(Debug, Clone, PartialEq)]
pub enum PresentationMode {
    GlintGlow(GlowParams),
    StandardClassicUi,
}

/// One animation frame.
#[derive(Debug, Clone, PartialEq)]
pub struct GlowFrame {
    pub alpha: f32,
    pub color: Color,
    pub elapsed_ms: u64,
    pub duration_ms: u16,
}

/// Non-blocking animation controller for selection/commit highlights.
#[derive(Debug, Clone, Default)]
pub struct GlintAnimation {
    active: bool,
    start_ms: u64,
    params: Option<GlowParams>,
    started_count: u64,
    completed_count: u64,
    canceled_count: u64,
}

impl GlintAnimation {
    pub fn new() -> Self {
        Self::default()
    }

    /// Trigger on candidate selection or commit. Returns `false` (and leaves
    /// the controller idle) when animation is disabled or motion reduction is
    /// requested. This call never sleeps or waits for a frame.
    pub fn trigger(&mut self, params: &GlowParams, now_ms: u64, motion_reduced: bool) -> bool {
        if !params.can_animate(motion_reduced) {
            if self.active {
                self.cancel();
            }
            self.params = None;
            return false;
        }
        self.active = true;
        self.start_ms = now_ms;
        self.params = Some(params.clone());
        self.started_count = self.started_count.saturating_add(1);
        true
    }

    /// Query the frame at `now_ms`. Returns `None` when idle or finished; the
    /// controller transitions to idle automatically at the end of the glow.
    pub fn frame(&mut self, now_ms: u64) -> Option<GlowFrame> {
        if !self.active {
            return None;
        }
        let params = self.params.as_ref()?;
        let elapsed = now_ms.saturating_sub(self.start_ms);
        if elapsed >= params.duration_ms as u64 {
            self.active = false;
            self.params = None;
            self.completed_count = self.completed_count.saturating_add(1);
            return None;
        }
        Some(GlowFrame {
            alpha: params.alpha_at(elapsed),
            color: params.color,
            elapsed_ms: elapsed,
            duration_ms: params.duration_ms,
        })
    }

    /// Whether a redraw timer should be scheduled at `now_ms`.
    pub fn wants_timer(&self, now_ms: u64) -> bool {
        if !self.active {
            return false;
        }
        match &self.params {
            Some(p) => now_ms < self.start_ms.saturating_add(p.duration_ms as u64),
            None => false,
        }
    }

    /// Absolute deadline for the next timer wake-up, or `None` when idle (so
    /// the caller stops drawing timers entirely).
    pub fn next_deadline_ms(&self) -> Option<u64> {
        if !self.active {
            return None;
        }
        self.params
            .as_ref()
            .map(|p| self.start_ms.saturating_add(p.duration_ms as u64))
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn is_idle(&self) -> bool {
        !self.active
    }

    /// Cancel an active animation. Returns true if something was active.
    pub fn cancel(&mut self) -> bool {
        let was_active = self.active;
        if was_active {
            self.canceled_count = self.canceled_count.saturating_add(1);
        }
        self.active = false;
        self.params = None;
        was_active
    }

    pub fn started_count(&self) -> u64 {
        self.started_count
    }

    pub fn completed_count(&self) -> u64 {
        self.completed_count
    }

    pub fn canceled_count(&self) -> u64 {
        self.canceled_count
    }
}
