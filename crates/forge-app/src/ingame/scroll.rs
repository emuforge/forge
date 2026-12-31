//! **Mobile kinetic scrolling and elastic overscroll** shared by [`crate::ingame::MiniMenu`]
//! across desktop, Android, iOS, and WebAssembly (`wasmemu-ui.wasm`).
//!
//! Matches the frontend's touch scroll feel: 1:1 finger tracking, velocity ring-buffer estimation
//! with chained flick boost, exponential inertial coasting, and rubber-band edge spring-back.

use std::time::Duration;

use crate::clock::Instant;

/// Frame interval for ~60 fps rubber-band spring-back and inertial fling animations.
pub const ANIM_FRAME: Duration = Duration::from_millis(16);

/// Number of recent drag delta samples tracked for fling velocity estimation.
const VEL_HISTORY: usize = 6;
/// Sliding window of drag samples averaged on release to compute fling velocity.
const VEL_WINDOW: Duration = Duration::from_millis(95);
/// If the finger rests for longer than this before lifting, release cleanly with zero fling.
const PAUSE_CUTOFF: Duration = Duration::from_millis(85);
/// Window during which a quick follow-up flick in the same direction stacks onto the prior coast.
const CHAIN_WINDOW: Duration = Duration::from_millis(240);
/// Exponential deceleration rate (1/s) while coasting (~1.0-1.4 s natural mobile glide).
const FLING_FRICTION: f32 = 2.8;

/// Rubber-band overscroll and inertial fling state for a 1D scrollable list or grid.
///
/// Renderers offset content by `scroll_pos + overscroll.offset`.
#[derive(Clone, Debug)]
pub struct Overscroll {
    /// Current elastic displacement in pixels (negative at top, positive at bottom).
    pub offset: f32,
    /// Active inertial coasting velocity in pixels per second.
    pub velocity: f32,
    /// Velocity caught when a finger touches down mid-coast, used to boost chained flings.
    carried_velocity: f32,
    /// Timestamp when `carried_velocity` was captured.
    carried_at: Option<Instant>,
    /// Last `max_pull` passed to [`Self::apply`], used to scale velocity thresholds with DPI.
    max_pull: f32,
    /// True while a finger is actively dragging.
    pulling: bool,
    /// Last animation tick timestamp.
    last: Option<Instant>,
    /// Ring buffer of recent `(timestamp, delta_px)` drag samples.
    samples: [(Option<Instant>, f32); VEL_HISTORY],
    /// Next write index into `samples`.
    sample_next: usize,
}

impl Default for Overscroll {
    fn default() -> Self {
        Self {
            offset: 0.0,
            velocity: 0.0,
            carried_velocity: 0.0,
            carried_at: None,
            max_pull: 64.0,
            pulling: false,
            last: None,
            samples: [(None, 0.0); VEL_HISTORY],
            sample_next: 0,
        }
    }
}

impl Overscroll {
    /// Catches any active inertial coast on touch-down, briefly preserving velocity for chained
    /// flicks in the same direction.
    pub fn touch_down(&mut self) {
        self.touch_down_at(Instant::now());
    }

    /// Deterministic version of [`Self::touch_down`].
    pub fn touch_down_at(&mut self, now: Instant) {
        if self.velocity != 0.0 {
            self.carried_velocity = self.velocity;
            self.carried_at = Some(now);
            self.velocity = 0.0;
            if self.offset == 0.0 {
                self.last = None;
            }
        }
    }

    /// Immediately stops inertial coasting without snapping active rubber-band spring-back.
    pub fn stop_fling(&mut self) {
        self.velocity = 0.0;
        self.carried_velocity = 0.0;
        self.carried_at = None;
        if self.offset == 0.0 {
            self.last = None;
        }
    }

    /// Applies a raw scroll delta `by` (pixels; positive scrolls downward) to `pos` in `0.0..=max`.
    pub fn apply(&mut self, pos: &mut f32, max: f32, by: f32, max_pull: f32) {
        self.apply_at(pos, max, by, max_pull, Instant::now());
    }

    /// Deterministic version of [`Self::apply`].
    pub fn apply_at(&mut self, pos: &mut f32, max: f32, by: f32, max_pull: f32, now: Instant) {
        if !by.is_finite() || by == 0.0 {
            return;
        }
        let max = max.max(0.0);
        let max_pull = max_pull.max(12.0);
        self.max_pull = max_pull;
        if !self.pulling {
            if self.velocity != 0.0 {
                self.carried_velocity = self.velocity;
                self.carried_at = Some(now);
                self.velocity = 0.0;
            }
            if self.carried_at.is_some_and(|at| now.saturating_duration_since(at) > CHAIN_WINDOW) {
                self.carried_velocity = 0.0;
                self.carried_at = None;
            }
            self.samples = [(None, 0.0); VEL_HISTORY];
            self.sample_next = 0;
        }
        if self.carried_velocity != 0.0 && self.carried_velocity.signum() != by.signum() {
            self.carried_velocity = 0.0;
            self.carried_at = None;
        }
        self.samples[self.sample_next] = (Some(now), by);
        self.sample_next = (self.sample_next + 1) % VEL_HISTORY;
        self.pulling = true;
        self.last = None;

        let mut rem = by;
        if self.offset != 0.0 && self.offset.signum() != rem.signum() {
            let next = self.offset + rem;
            if next.signum() == self.offset.signum() {
                self.offset = next;
                return;
            }
            rem = next;
            self.offset = 0.0;
        }

        let target = *pos + rem;
        if target < 0.0 {
            let over = target;
            *pos = 0.0;
            let resist = 1.0 / (1.0 + (self.offset.abs() / max_pull) * 2.4);
            self.offset = (self.offset + over * resist * 0.55).clamp(-max_pull, max_pull);
        } else if target > max {
            let over = target - max;
            *pos = max;
            let resist = 1.0 / (1.0 + (self.offset.abs() / max_pull) * 2.4);
            self.offset = (self.offset + over * resist * 0.55).clamp(-max_pull, max_pull);
        } else {
            *pos = target;
        }
    }

    /// Releases an active touch drag so overscroll springs back and fast flicks coast with inertia.
    pub fn release(&mut self) {
        self.release_at(Instant::now());
    }

    /// Deterministic version of [`Self::release`].
    pub fn release_at(&mut self, now: Instant) {
        let was_pulling = self.pulling;
        self.pulling = false;
        if was_pulling && self.offset == 0.0 {
            let mut sum = 0.0_f32;
            let mut oldest: Option<Instant> = None;
            let mut newest: Option<Instant> = None;
            let mut count = 0usize;
            for (ts, delta) in self.samples {
                let Some(ts) = ts else { continue };
                if now.saturating_duration_since(ts) <= VEL_WINDOW {
                    sum += delta;
                    count += 1;
                    oldest = Some(oldest.map_or(ts, |o| o.min(ts)));
                    newest = Some(newest.map_or(ts, |n| n.max(ts)));
                }
            }
            if let (Some(o), Some(n)) = (oldest, newest)
                && now.saturating_duration_since(n) <= PAUSE_CUTOFF
            {
                let span = if count >= 2 {
                    n.saturating_duration_since(o).as_secs_f32().max(0.016)
                } else {
                    0.028
                };
                let raw_vel = sum / span;
                let min_vel = (self.max_pull * 2.2).max(140.0);
                let max_vel = (self.max_pull * 150.0).max(4000.0);
                if raw_vel.abs() >= min_vel {
                    let boost = if self.carried_velocity != 0.0
                        && self.carried_velocity.signum() == raw_vel.signum()
                        && self
                            .carried_at
                            .is_none_or(|at| now.saturating_duration_since(at) <= CHAIN_WINDOW)
                    {
                        self.carried_velocity * 0.72
                    } else {
                        0.0
                    };
                    self.velocity = (raw_vel + boost).clamp(-max_vel, max_vel);
                }
            }
        }
        self.samples = [(None, 0.0); VEL_HISTORY];
        self.sample_next = 0;
        self.carried_velocity = 0.0;
        self.carried_at = None;
        if self.offset != 0.0 || self.velocity != 0.0 {
            self.last = Some(now);
        }
    }

    /// Cancels all elastic displacement and inertial coasting (e.g. on page change).
    pub fn reset(&mut self) {
        self.offset = 0.0;
        self.velocity = 0.0;
        self.carried_velocity = 0.0;
        self.carried_at = None;
        self.pulling = false;
        self.last = None;
        self.samples = [(None, 0.0); VEL_HISTORY];
        self.sample_next = 0;
    }

    /// Whether spring-back or inertial coasting is currently animating.
    #[must_use]
    pub fn is_animating(&self) -> bool {
        !self.pulling && (self.offset != 0.0 || self.velocity != 0.0)
    }

    /// Next animation wake deadline.
    #[must_use]
    pub fn next_frame(&self) -> Option<Instant> {
        if !self.is_animating() {
            return None;
        }
        Some(self.last.map_or_else(Instant::now, |prev| prev + ANIM_FRAME))
    }

    /// Advances inertial coasting and rubber-band spring-back to `now`.
    pub fn tick_pos(&mut self, pos: &mut f32, max: f32, now: Instant) -> bool {
        if self.pulling || (self.offset == 0.0 && self.velocity == 0.0) {
            return false;
        }
        let dt = self
            .last
            .map_or(0.016, |prev| now.saturating_duration_since(prev).as_secs_f32())
            .clamp(0.001, 0.05);
        self.last = Some(now);

        let max = max.max(0.0);
        if self.velocity != 0.0 {
            let next = *pos + self.velocity * dt;
            if next < 0.0 || next > max {
                *pos = next.clamp(0.0, max);
                let bounce_cap = self.max_pull * 0.55;
                let impulse = (self.velocity * 0.045).clamp(-bounce_cap, bounce_cap);
                self.offset = (self.offset + impulse).clamp(-bounce_cap, bounce_cap);
                self.velocity = 0.0;
            } else {
                *pos = next;
                self.velocity *= (-FLING_FRICTION * dt).exp();
                let stop_vel = (self.max_pull * 0.25).max(16.0);
                if self.velocity.abs() < stop_vel {
                    self.velocity = 0.0;
                }
            }
        }
        if self.offset != 0.0 && self.velocity == 0.0 {
            self.offset *= (-16.0 * dt).exp();
            if self.offset.abs() < 0.45 {
                self.offset = 0.0;
            }
        }
        if self.offset == 0.0 && self.velocity == 0.0 {
            self.last = None;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flick_coasts_with_inertia_and_bounces_at_bounds() {
        let mut over = Overscroll::default();
        let mut pos = 0.0_f32;
        let max = 600.0_f32;
        let t0 = Instant::now();
        over.apply_at(&mut pos, max, 40.0, 64.0, t0);
        over.apply_at(&mut pos, max, 45.0, 64.0, t0 + Duration::from_millis(16));
        over.apply_at(&mut pos, max, 50.0, 64.0, t0 + Duration::from_millis(32));
        over.release_at(t0 + Duration::from_millis(40));
        assert!(over.is_animating());
        assert!(over.velocity > 500.0);

        let before = pos;
        let mut t = t0 + Duration::from_millis(40);
        for _ in 0..80 {
            t += Duration::from_millis(16);
            if !over.tick_pos(&mut pos, max, t) {
                break;
            }
        }
        assert!(pos > before);
        assert!(pos <= max);
    }

    #[test]
    fn overscroll_springs_back_to_zero() {
        let mut over = Overscroll::default();
        let mut pos = 0.0_f32;
        let t0 = Instant::now();
        over.apply_at(&mut pos, 200.0, -80.0, 64.0, t0);
        assert!(over.offset < 0.0);
        over.release_at(t0 + Duration::from_millis(10));
        let mut t = t0 + Duration::from_millis(10);
        for _ in 0..60 {
            t += Duration::from_millis(16);
            if !over.tick_pos(&mut pos, 200.0, t) {
                break;
            }
        }
        assert_eq!(over.offset, 0.0);
        assert!(!over.is_animating());
    }
}
