//! Motion tokens: the durations and easing curves every animation in rgitui
//! uses, so motion reads as one product rather than one number per screen.
//!
//! The values follow Zed (`crates/ui/src/styles/animation.rs`): short, eased
//! out, no bounce, and no exit animations that would keep a dismissed surface
//! over the content the user is reaching for. Motion is only for showing where
//! something came from or that a state changed; hover and press feedback is
//! instant (a style change in the same frame), and nothing animates on every
//! keypress or scroll.
//!
//! Every helper builds a [`gpui::Animation`], and gpui's `AnimationExt`
//! renders the end state without scheduling frames while
//! [`gpui::App::reduce_motion`] is set, which `rgitui_settings` keeps in step
//! with the user's "Reduce motion" setting.

use std::time::Duration;

use gpui::Animation;

/// How long a transition runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MotionDuration {
    /// 100ms. Small things near the pointer: menus, tooltips, a chevron
    /// turning, a toggle's state change.
    Fast,
    /// 150ms. Surfaces that enter: popovers, dialogs, toasts, the palette.
    /// Zed's `AnimationDuration::Fast`.
    Standard,
    /// 200ms. Something that travels across a surface: an indicator moving
    /// between tabs, a panel opening. The ceiling for anything a user waits on.
    Slow,
}

impl MotionDuration {
    pub const fn millis(self) -> u64 {
        match self {
            MotionDuration::Fast => 100,
            MotionDuration::Standard => 150,
            MotionDuration::Slow => 200,
        }
    }

    pub const fn duration(self) -> Duration {
        Duration::from_millis(self.millis())
    }
}

impl From<MotionDuration> for Duration {
    fn from(value: MotionDuration) -> Self {
        value.duration()
    }
}

/// The shape of a transition over its duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MotionEasing {
    /// Fast start, gentle stop (quintic ease-out). For anything appearing or
    /// arriving: it responds at once and settles without overshoot.
    Enter,
    /// Gentle start, fast finish (cubic ease-in). For the rare exit that is
    /// not user-initiated, such as a toast timing out.
    Exit,
    /// Symmetric (cubic ease-in-out). For something moving from one place to
    /// another while staying on screen: an indicator, a chevron turning.
    Move,
}

impl MotionEasing {
    /// Maps linear progress `t` in `0..=1` to eased progress in `0..=1`.
    pub fn apply(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            MotionEasing::Enter => 1.0 - (1.0 - t).powi(5),
            MotionEasing::Exit => t * t * t,
            MotionEasing::Move => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
                }
            }
        }
    }
}

/// A one-shot animation with a token duration and easing.
pub fn animation(duration: MotionDuration, easing: MotionEasing) -> Animation {
    Animation::new(duration.duration()).with_easing(move |t| easing.apply(t))
}

/// Linear interpolation between `from` and `to` at eased progress `delta`.
pub fn lerp(from: f32, to: f32, delta: f32) -> f32 {
    from + (to - from) * delta
}

/// How long a number takes to count from one value to the next. Longer than
/// the surface durations: nobody waits on it, and a count that lands within a
/// few frames reads as a jump rather than as counting.
pub const COUNT_DURATION: Duration = Duration::from_millis(400);

/// How far an entering surface travels while it fades in, in pixels. Enough
/// to say which edge it came from, too little to read as movement.
pub const ENTER_DISTANCE: f32 = 4.0;

/// How long a loading indicator waits before it appears, so an operation that
/// finishes quickly never flashes a spinner.
pub const LOADING_DELAY: Duration = Duration::from_millis(300);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_stay_in_the_short_range() {
        for duration in [
            MotionDuration::Fast,
            MotionDuration::Standard,
            MotionDuration::Slow,
        ] {
            assert!((100..=200).contains(&duration.millis()), "{duration:?}");
        }
        assert!(MotionDuration::Fast.millis() < MotionDuration::Standard.millis());
        assert!(MotionDuration::Standard.millis() < MotionDuration::Slow.millis());
    }

    #[test]
    fn every_easing_starts_at_zero_ends_at_one_and_never_overshoots() {
        for easing in [MotionEasing::Enter, MotionEasing::Exit, MotionEasing::Move] {
            assert_eq!(easing.apply(0.0), 0.0, "{easing:?}");
            assert!((easing.apply(1.0) - 1.0).abs() < 1e-6, "{easing:?}");
            let mut previous = 0.0;
            for step in 1..=100 {
                let value = easing.apply(step as f32 / 100.0);
                assert!((0.0..=1.0).contains(&value), "{easing:?} at {step}");
                assert!(value >= previous, "{easing:?} is not monotonic at {step}");
                previous = value;
            }
        }
    }

    #[test]
    fn enter_front_loads_and_exit_back_loads() {
        assert!(MotionEasing::Enter.apply(0.5) > 0.9);
        assert!(MotionEasing::Exit.apply(0.5) < 0.2);
        assert!((MotionEasing::Move.apply(0.5) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn progress_outside_the_unit_range_is_clamped() {
        assert_eq!(MotionEasing::Enter.apply(-1.0), 0.0);
        assert_eq!(MotionEasing::Move.apply(2.0), 1.0);
    }

    #[test]
    fn lerp_hits_both_ends() {
        assert_eq!(lerp(4.0, 0.0, 0.0), 4.0);
        assert_eq!(lerp(4.0, 0.0, 1.0), 0.0);
        assert_eq!(lerp(0.0, 90.0, 0.5), 45.0);
    }
}
