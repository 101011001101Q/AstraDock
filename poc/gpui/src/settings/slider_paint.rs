//! First-frame-safe slider painting.
//!
//! gpui-component 0.5.1's `Slider` derives the filled track and the thumb
//! position from `SliderState::bounds`, which is written by a `canvas`
//! prepaint pass inside the bar (`slider.rs:507+` in the crate source). On the
//! first frame that field is `Bounds::default()` (zero), so `bar_size == 0`,
//! `bar_start == 0` and `bar_end == 0`: the fill is laid out with
//! `left(0).right(0)` (full width) and the thumb sits at the left edge. The
//! next frame corrects it, which is the visible "track is full, then snaps"
//! flash after switching pages.
//!
//! This module paints track, fill and thumb from the current value with
//! percentage layout (`relative(fraction)`). Taffy resolves those fractions
//! against the parent width in the same layout pass, so the first frame and
//! any later width change are both correct without reading previous-frame
//! bounds.
//!
//! The real `Slider` stays in the tree as a fully transparent overlay. It
//! keeps the existing mouse-down, drag, keyboard and `SliderEvent` behaviour
//! exactly as before; only its pixels are hidden.

use gpui::{
    div, prelude::FluentBuilder as _, px, relative, App, Entity, Hsla, IntoElement,
    ParentElement as _, Styled as _,
};
use gpui_component::{
    slider::{Slider, SliderState, SliderValue},
    ActiveTheme as _,
};

/// Paint a slider without depending on the previous frame's bounds.
///
/// `min`/`max` must be the same bounds the `SliderState` was built with
/// (`SliderState::new().min(..).max(..)`); they are only used to turn the
/// value into a 0..=1 fraction, never to change the value or its range.
///
/// The returned element fills its parent width, so it works both inside the
/// fixed 220 px parameter column and in the full-width sound row. `cx` is
/// required because the value is read from `state.read(cx).value()` and the
/// colors come from `ActiveTheme`.
pub fn render_slider(
    state: &Entity<SliderState>,
    min: f32,
    max: f32,
    cx: &mut App,
) -> impl IntoElement {
    let value = state.read(cx).value();
    let (start, end, is_range) = fill_fractions(value, min, max);
    let theme = cx.theme();
    let bar = theme.slider_bar;
    let thumb = theme.slider_thumb;
    let shadow = theme.shadow;

    let track = div()
        .relative()
        .w_full()
        .h(px(6.))
        .rounded_full()
        .bg(bar.opacity(0.2))
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(start))
                .w(relative((end - start).max(0.0)))
                .rounded_full()
                .bg(bar),
        )
        .when(is_range, |track| {
            track.child(thumb_at(bar, thumb, start, shadow))
        })
        .child(thumb_at(bar, thumb, end, shadow));

    div()
        .relative()
        .w_full()
        .h(px(24.))
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .child(track),
        )
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                // Opacity is paint-only: the hitbox, drag handles and the
                // SliderState event wiring below stay fully interactive.
                .opacity(0.)
                .child(Slider::new(state).w_full()),
        )
}

fn thumb_at(bar: Hsla, thumb: Hsla, fraction: f32, shadow: bool) -> impl IntoElement {
    div()
        .absolute()
        .top(px(-5.))
        .left(relative(fraction))
        .ml(px(-8.))
        .size(px(16.))
        .rounded_full()
        .bg(bar.opacity(0.5))
        .when(shadow, |thumb| thumb.shadow_md())
        .p(px(1.))
        .child(div().size_full().rounded_full().bg(thumb))
}

/// Fraction of `value` inside `min..=max`, clamped to `0..=1`.
///
/// A degenerate or non-finite range paints at zero instead of dividing by
/// zero; a NaN value is treated as the minimum.
fn fraction(value: f32, min: f32, max: f32) -> f32 {
    let span = max - min;
    if !span.is_finite() || span <= 0.0 {
        return 0.0;
    }
    let fraction = (value - min) / span;
    if fraction.is_nan() {
        0.0
    } else {
        fraction.clamp(0.0, 1.0)
    }
}

/// Start/end fractions for a value, plus whether it is a range.
///
/// Single values fill from the left edge; ranges fill between their two
/// handles. Reversed ranges are normalized so the width is never negative.
fn fill_fractions(value: SliderValue, min: f32, max: f32) -> (f32, f32, bool) {
    match value {
        SliderValue::Single(value) => (0.0, fraction(value, min, max), false),
        SliderValue::Range(a, b) => {
            let (start, end) = if a <= b { (a, b) } else { (b, a) };
            (fraction(start, min, max), fraction(end, min, max), true)
        }
    }
}

/// Pixel span for a fraction. Kept as a test-only helper so the width-change
/// math is pinned without starting a window.
#[cfg(test)]
fn pixel_span(fraction: f32, width: f32) -> f32 {
    let fraction = if fraction.is_nan() {
        0.0
    } else {
        fraction.clamp(0.0, 1.0)
    };
    width.max(0.0) * fraction
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fraction_is_clamped_and_safe_for_degenerate_ranges() {
        assert_eq!(fraction(25.0, 0.0, 100.0), 0.25);
        assert_eq!(fraction(-1.0, 0.0, 100.0), 0.0);
        assert_eq!(fraction(101.0, 0.0, 100.0), 1.0);
        assert_eq!(fraction(5.0, 10.0, 10.0), 0.0);
        assert_eq!(fraction(5.0, 10.0, 0.0), 0.0);
        assert_eq!(fraction(f32::NAN, 0.0, 100.0), 0.0);
        assert_eq!(fraction(f32::INFINITY, 0.0, 100.0), 1.0);
        assert_eq!(fraction(f32::NEG_INFINITY, 0.0, 100.0), 0.0);
    }

    #[test]
    fn single_values_fill_from_the_left_edge() {
        assert_eq!(
            fill_fractions(SliderValue::Single(0.0), 0.0, 100.0),
            (0.0, 0.0, false)
        );
        assert_eq!(
            fill_fractions(SliderValue::Single(50.0), 0.0, 100.0),
            (0.0, 0.5, false)
        );
        assert_eq!(
            fill_fractions(SliderValue::Single(100.0), 0.0, 100.0),
            (0.0, 1.0, false)
        );
    }

    #[test]
    fn ranges_are_normalized_and_never_negative() {
        assert_eq!(
            fill_fractions(SliderValue::Range(30.0, 70.0), 0.0, 100.0),
            (0.3, 0.7, true)
        );
        assert_eq!(
            fill_fractions(SliderValue::Range(70.0, 30.0), 0.0, 100.0),
            (0.3, 0.7, true)
        );
        assert_eq!(
            fill_fractions(SliderValue::Range(-10.0, 150.0), 0.0, 100.0),
            (0.0, 1.0, true)
        );
    }

    #[test]
    fn pixel_span_tracks_width_changes() {
        // The same 25% value must occupy 55 px in the 220 px column and
        // 120 px in a 480 px row.
        assert_eq!(pixel_span(0.25, 220.0), 55.0);
        assert_eq!(pixel_span(0.25, 480.0), 120.0);
        assert_eq!(pixel_span(1.0, 220.0), 220.0);
        assert_eq!(pixel_span(0.0, 220.0), 0.0);
        assert_eq!(pixel_span(f32::NAN, 220.0), 0.0);
        assert_eq!(pixel_span(1.5, 220.0), 220.0);
        assert_eq!(pixel_span(0.5, 0.0), 0.0);
    }
}
