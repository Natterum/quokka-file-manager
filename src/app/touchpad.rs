//! Smooth touchpad scrolling on Windows.
//!
//! Windows hands a precision touchpad's two-finger scroll to the window as ordinary
//! mouse-wheel messages in fractions of a notch (winit reports them as `LineDelta`),
//! and nothing more once the fingers lift. egui treats line deltas as wheel notches:
//! it spreads each one over the next frames (so the list lags behind the fingers)
//! and, getting no events after the lift, stops dead with a jolt.
//!
//! [`Touchpad::filter`] runs on the raw input of every frame. Fractional wheel
//! deltas — and any delta arriving in the middle of such a stream — are passed on
//! as exact point deltas inside a touch phase, so egui applies them at once; when
//! the stream ends with the fingers still moving, the content coasts on and slows
//! down the way it does in the rest of Windows. A real wheel notch, a click, a key
//! or a scroll with a modifier (Ctrl+wheel zoom, Shift+wheel) stops the coasting.

use eframe::egui::{Event, Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase, Vec2};
use std::collections::VecDeque;

/// No touchpad event for this long: the fingers have lifted (or stopped).
const STREAM_GAP: f64 = 0.06;
/// The speed at the lift is measured over this much of the end of the stream.
const VELOCITY_WINDOW: f64 = 0.1;
/// The coasting speed drops by a factor `e` every this many seconds; the coast
/// distance is `speed × DECAY`.
const DECAY: f32 = 0.3;
/// Slower than this (points per second) at the lift: stop where the fingers left it.
const MIN_COAST_SPEED: f32 = 120.0;
/// Fast flicks are limited to this (points per second).
const MAX_COAST_SPEED: f32 = 8000.0;
/// Stop coasting once less than this many points are left to go.
const STOP_DISTANCE: f32 = 0.5;

pub(super) struct Touchpad {
    /// Point deltas of the current stream with their times, oldest first.
    samples: VecDeque<(f64, Vec2)>,
    /// Time of the latest touchpad event; `None` when no stream is going on.
    last_event: Option<f64>,
    /// Coasting after the lift: speed in points per second and the time it was taken.
    coast: Option<(Vec2, f64)>,
    /// egui was told a touch phase started and has not been told it ended.
    in_touch: bool,
}

impl Default for Touchpad {
    fn default() -> Self {
        Touchpad { samples: VecDeque::new(), last_event: None, coast: None, in_touch: false }
    }
}

/// A wheel delta that is not a whole number of notches comes from a touchpad (or a
/// free-spinning high-resolution wheel, which scrolls just as well this way).
fn is_fractional(delta: Vec2) -> bool {
    let notch = |v: f32| {
        let units = (v * 120.0).round() as i32;
        units % 120 != 0
    };
    notch(delta.x) || notch(delta.y)
}

impl Touchpad {
    /// Rewrite this frame's wheel events; `now` in seconds, `line` = points per notch.
    /// Returns how soon egui must run again to finish the stream or the coasting.
    pub(super) fn filter(&mut self, events: &mut Vec<Event>, now: f64, line: f32) -> Option<f64> {
        let mut out = Vec::with_capacity(events.len() + 2);
        let mut touched = false;
        for event in events.drain(..) {
            match event {
                Event::MouseWheel { unit: MouseWheelUnit::Line, delta, phase: TouchPhase::Move, modifiers, .. }
                    if modifiers.is_none() && (is_fractional(delta) || self.streaming(now)) =>
                {
                    // egui ends a touch phase by itself after 0.15 s without events
                    if !self.in_touch || self.last_event.is_none_or(|t| now - t > 0.1) {
                        out.push(touch(TouchPhase::Start));
                        self.in_touch = true;
                    }
                    let delta = delta * line;
                    self.coast = None;
                    self.last_event = Some(now);
                    self.samples.push_back((now, delta));
                    touched = true;
                    out.push(wheel(delta, TouchPhase::Move));
                }
                Event::MouseWheel { .. }
                | Event::PointerButton { pressed: true, .. }
                | Event::Key { pressed: true, .. }
                | Event::Zoom(_) => {
                    self.stop(&mut out);
                    out.push(event);
                }
                other => out.push(other),
            }
        }
        while self.samples.front().is_some_and(|(t, _)| now - t > VELOCITY_WINDOW * 2.0) {
            self.samples.pop_front();
        }

        // the stream ended: coast on at the speed the fingers had
        if !touched && self.last_event.is_some_and(|t| now - t > STREAM_GAP) {
            let velocity = self.release_velocity();
            self.last_event = None;
            self.samples.clear();
            if velocity.length() >= MIN_COAST_SPEED {
                let speed = velocity.length().min(MAX_COAST_SPEED);
                self.coast = Some((velocity.normalized() * speed, now));
            } else {
                self.stop(&mut out);
            }
        }

        let mut wake = None;
        if let Some((velocity, since)) = self.coast {
            let dt = (now - since).clamp(0.0, 0.1) as f32;
            let slower = velocity * (-dt / DECAY).exp();
            // the exact distance covered while slowing from `velocity` to `slower`
            out.push(wheel((velocity - slower) * DECAY, TouchPhase::Move));
            if slower.length() * DECAY < STOP_DISTANCE {
                self.stop(&mut out);
            } else {
                self.coast = Some((slower, now));
                wake = Some(0.0);
            }
        } else if self.last_event.is_some() {
            wake = Some(STREAM_GAP);
        }
        *events = out;
        wake
    }

    fn streaming(&self, now: f64) -> bool {
        self.last_event.is_some_and(|t| now - t <= STREAM_GAP)
    }

    /// Speed over the last [`VELOCITY_WINDOW`] of the stream, in points per second.
    fn release_velocity(&self) -> Vec2 {
        let Some(&(last, _)) = self.samples.back() else { return Vec2::ZERO };
        let recent: Vec<&(f64, Vec2)> = self.samples.iter().filter(|(t, _)| last - t <= VELOCITY_WINDOW).collect();
        if recent.len() < 2 {
            return Vec2::ZERO;
        }
        // n events cover n intervals: the span between the first and last plus one more
        let span = (last - recent[0].0) as f32;
        let interval = span / (recent.len() - 1) as f32;
        let total = recent.iter().fold(Vec2::ZERO, |sum, (_, d)| sum + *d);
        total / (span + interval).max(1.0 / 120.0)
    }

    fn stop(&mut self, out: &mut Vec<Event>) {
        self.coast = None;
        self.last_event = None;
        self.samples.clear();
        if std::mem::take(&mut self.in_touch) {
            out.push(touch(TouchPhase::End));
        }
    }
}

fn wheel(delta: Vec2, phase: TouchPhase) -> Event {
    Event::MouseWheel {
        unit: MouseWheelUnit::Point,
        delta,
        phase,
        source: MouseWheelSource::Unknown,
        modifiers: Modifiers::NONE,
    }
}

/// Start / end of a touch phase: inside one, egui applies point deltas at once
/// instead of smoothing them like wheel notches.
fn touch(phase: TouchPhase) -> Event {
    wheel(Vec2::ZERO, phase)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(y: f32) -> Event {
        Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: Vec2::new(0.0, y),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Unknown,
            modifiers: Modifiers::NONE,
        }
    }

    fn moved(events: &[Event]) -> f32 {
        events
            .iter()
            .map(|e| match e {
                Event::MouseWheel { unit: MouseWheelUnit::Point, delta, .. } => delta.y,
                _ => 0.0,
            })
            .sum()
    }

    #[test]
    fn mouse_wheel_notches_pass_unchanged() {
        let mut t = Touchpad::default();
        let mut ev = vec![line(-1.0)];
        assert_eq!(t.filter(&mut ev, 0.0, 40.0), None);
        assert!(matches!(ev[..], [Event::MouseWheel { unit: MouseWheelUnit::Line, .. }]));
    }

    #[test]
    fn touchpad_flick_coasts_and_stops() {
        let mut t = Touchpad::default();
        let mut time = 0.0;
        let mut fingers = 0.0;
        // 10 events of a fast swipe, 8 ms apart
        for _ in 0..10 {
            let mut ev = vec![line(-0.25)];
            t.filter(&mut ev, time, 40.0);
            assert!(matches!(ev[0], Event::MouseWheel { phase: TouchPhase::Start, .. } | Event::MouseWheel { unit: MouseWheelUnit::Point, .. }));
            fingers += moved(&ev);
            time += 0.008;
        }
        assert!((fingers - -100.0).abs() < 1e-3, "{fingers}");
        // after the lift the list keeps going the same way, then stops
        let mut coasted = 0.0;
        let mut ended = false;
        for _ in 0..400 {
            time += 1.0 / 60.0;
            let mut ev = Vec::new();
            t.filter(&mut ev, time, 40.0);
            coasted += moved(&ev);
            if ev.iter().any(|e| matches!(e, Event::MouseWheel { phase: TouchPhase::End, .. })) {
                ended = true;
                break;
            }
        }
        assert!(ended);
        // speed 10 pt per 8 ms = 1250 pt/s, coasting about 1250 × 0.3 s
        assert!(coasted < -300.0 && coasted > -400.0, "{coasted}");
    }

    #[test]
    fn slow_stop_does_not_coast_and_click_cancels() {
        let mut t = Touchpad::default();
        for i in 0..5 {
            let mut ev = vec![line(-0.01)];
            t.filter(&mut ev, i as f64 * 0.016, 40.0);
        }
        let mut ev = Vec::new();
        t.filter(&mut ev, 1.0, 40.0);
        assert_eq!(moved(&ev), 0.0);
        assert!(t.coast.is_none() && !t.in_touch);

        let mut t = Touchpad::default();
        for i in 0..10 {
            let mut ev = vec![line(-0.3)];
            t.filter(&mut ev, i as f64 * 0.008, 40.0);
        }
        let mut ev = Vec::new();
        t.filter(&mut ev, 0.2, 40.0);
        assert!(t.coast.is_some());
        let mut ev = vec![Event::PointerButton {
            pos: eframe::egui::pos2(0.0, 0.0),
            button: eframe::egui::PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        }];
        t.filter(&mut ev, 0.21, 40.0);
        assert!(t.coast.is_none());
        assert_eq!(moved(&ev), 0.0);
    }
}
