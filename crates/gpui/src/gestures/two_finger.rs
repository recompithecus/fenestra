//! Two touches at once: their midpoint pans, their spread pinches and the line
//! between them turns, all from the same two fingers, as on Android and iOS.
//! The pan flows out as [`ScrollEvent`](crate::ScrollEvent)s, and the pinch and
//! the turn as [`PinchEvent`]s.

use gpui_scheduler::Instant;
use smallvec::SmallVec;

use super::{RecognizedTouchGesture, VelocityTracker, scroll_event};
use crate::{Modifiers, PinchEvent, Pixels, Point, TouchEvent, TouchId, TouchPhase, point, px};

struct Finger {
    id: TouchId,
    position: Point<Pixels>,
    /// Moved since the pan was last sampled for velocity.
    moved: bool,
}

/// One two-finger gesture, from the second finger down until the last
/// finger up. One finger may lift and land again inside it: while one is
/// down, it pans on its own.
pub(super) struct TwoFinger {
    fingers: SmallVec<[Finger; 2]>,
    /// Where the scroll stream hit-tests, fixed for the whole gesture, as a
    /// one-finger pan keeps its start position.
    origin: Point<Pixels>,
    /// The midpoint of the fingers down, as last seen.
    midpoint: Point<Pixels>,
    /// How far the midpoint has travelled in all, across lifts and landings.
    pan: Point<Pixels>,
    /// The fingers' spread when the pinch's slop began, and as last emitted.
    span_start: Pixels,
    span: Pixels,
    /// The direction from one finger to the other when the turn's slop began,
    /// and as last emitted, in degrees.
    angle_start: f32,
    angle: f32,
    scrolling: bool,
    /// The spread has left its slop, so the events carry a zoom.
    pinching: bool,
    /// The spread or the turn has left its slop, and [`PinchEvent`]s flow.
    pinch_events: bool,
    /// Samples `pan`, which stays continuous when a finger lifts.
    velocity_tracker: VelocityTracker,
}

/// What lifting a finger left.
pub(super) enum Lifted {
    /// A finger is still down; the gesture goes on.
    Continues(TwoFinger),
    /// The last finger lifted. The pan, if it started, ends at `origin`,
    /// and `velocity_tracker` gives its fling.
    Done {
        origin: Point<Pixels>,
        scrolling: bool,
        velocity_tracker: VelocityTracker,
    },
}

impl TwoFinger {
    /// A second finger joined `first`. `scrolling` is where `first`'s pan
    /// started, when it was already panning: its scroll stream goes on.
    pub(super) fn new(
        first: (TouchId, Point<Pixels>),
        second: &TouchEvent,
        scrolling: Option<Point<Pixels>>,
        now: Instant,
    ) -> Self {
        let fingers: SmallVec<[Finger; 2]> = SmallVec::from_buf([
            Finger {
                id: first.0,
                position: first.1,
                moved: false,
            },
            Finger {
                id: second.id,
                position: second.position,
                moved: false,
            },
        ]);
        let midpoint = midpoint(&fingers);
        let span = spread(&fingers);
        let angle = direction(&fingers);
        let mut velocity_tracker = VelocityTracker::default();
        velocity_tracker.push(now, Point::default());
        Self {
            origin: scrolling.unwrap_or(midpoint),
            fingers,
            midpoint,
            pan: Point::default(),
            span_start: span,
            span,
            angle_start: angle,
            angle,
            scrolling: scrolling.is_some(),
            pinching: false,
            pinch_events: false,
            velocity_tracker,
        }
    }

    pub(super) fn holds(&self, id: TouchId) -> bool {
        self.fingers.iter().any(|finger| finger.id == id)
    }

    /// A finger landed. With one finger down it joins the gesture; a third
    /// finger is ignored.
    pub(super) fn land(&mut self, event: &TouchEvent) {
        if self.fingers.len() >= 2 || self.holds(event.id) {
            return;
        }
        self.fingers.push(Finger {
            id: event.id,
            position: event.position,
            moved: false,
        });
        self.rebase();
    }

    /// A finger moved: the pan, the pinch and the turn follow it.
    pub(super) fn moved(
        &mut self,
        event: &TouchEvent,
        now: Instant,
        slop: Pixels,
        recognized: &mut SmallVec<[RecognizedTouchGesture; 2]>,
    ) {
        let Some(finger) = self.fingers.iter_mut().find(|finger| finger.id == event.id) else {
            return;
        };
        finger.position = event.position;
        finger.moved = true;
        let midpoint = midpoint(&self.fingers);
        let step = midpoint - self.midpoint;
        self.midpoint = midpoint;
        self.pan = self.pan + step;
        // Each finger reports on its own, so the midpoint zigzags between
        // the two fingers' reports. Sample it once both have reported: the
        // zigzag would read as a sideways velocity and bend the fling.
        if self.fingers.iter().all(|finger| finger.moved) {
            self.velocity_tracker.push(now, self.pan);
            self.fingers
                .iter_mut()
                .for_each(|finger| finger.moved = false);
        }
        let span = spread(&self.fingers);
        let pinch_starts =
            self.fingers.len() == 2 && !self.pinching && (span - self.span_start).abs() > slop;
        if self.scrolling {
            if step != Point::default() {
                recognized.push(RecognizedTouchGesture::Scroll(scroll_event(
                    self.origin,
                    step,
                    TouchPhase::Moved,
                )));
            }
        } else if pinch_starts || self.pan.magnitude() > f64::from(slop) {
            // The first step carries the whole travel so far, as a one-finger
            // pan's does. A pinch starts the pan too, even within its slop:
            // a pinch zooms about where the fingers are, so the content must
            // already have followed them there.
            self.scrolling = true;
            recognized.push(RecognizedTouchGesture::Scroll(scroll_event(
                self.origin,
                self.pan,
                TouchPhase::Started,
            )));
        }
        if self.fingers.len() < 2 {
            return;
        }
        self.pinching |= pinch_starts;
        let angle = direction(&self.fingers);
        if !self.pinch_events && (self.pinching || self.turn_starts(angle, span, slop)) {
            self.pinch_events = true;
            recognized.push(self.pinch(TouchPhase::Started, 0., 0.));
        }
        if !self.pinch_events {
            return;
        }
        // A turn alone does not zoom: the spread keeps its own slop.
        let zooms = self.pinching && self.span > px(0.) && span != self.span;
        let delta = if zooms { span / self.span - 1. } else { 0. };
        if zooms {
            self.span = span;
        }
        // Fingers this close have no direction to speak of: it jumps about.
        let rotation = if span > slop {
            shortest_turn(self.angle, angle)
        } else {
            0.
        };
        self.angle = angle;
        if zooms || rotation != 0. {
            recognized.push(self.pinch(TouchPhase::Moved, delta, rotation));
        }
    }

    /// Whether the fingers have turned past the slop, which each of them
    /// covers on the circle around their midpoint.
    fn turn_starts(&self, angle: f32, span: Pixels, slop: Pixels) -> bool {
        let turned = shortest_turn(self.angle_start, angle).to_radians().abs();
        span > slop && span * (turned / 2.) > slop
    }

    /// A finger lifted at `position`: the pinch and the turn end, and the pan goes on
    /// with the finger left, if any.
    pub(super) fn lift(
        mut self,
        id: TouchId,
        position: Point<Pixels>,
        recognized: &mut SmallVec<[RecognizedTouchGesture; 2]>,
    ) -> Lifted {
        if let Some(finger) = self.fingers.iter_mut().find(|finger| finger.id == id) {
            finger.position = position;
        }
        if self.pinch_events {
            recognized.push(self.pinch(TouchPhase::Ended, 0., 0.));
            self.pinch_events = false;
            self.pinching = false;
        }
        self.fingers.retain(|finger| finger.id != id);
        if self.fingers.is_empty() {
            return Lifted::Done {
                origin: self.origin,
                scrolling: self.scrolling,
                velocity_tracker: self.velocity_tracker,
            };
        }
        self.rebase();
        Lifted::Continues(self)
    }

    /// The system took the touches: the pinch and the pan are cancelled.
    pub(super) fn cancel(self, recognized: &mut SmallVec<[RecognizedTouchGesture; 2]>) {
        if self.pinch_events {
            recognized.push(self.pinch(TouchPhase::Cancelled, 0., 0.));
        }
        if self.scrolling {
            recognized.push(RecognizedTouchGesture::Scroll(scroll_event(
                self.origin,
                Point::default(),
                TouchPhase::Cancelled,
            )));
        }
    }

    /// The fingers down changed, so their midpoint, spread and direction jump:
    /// measure from the new ones, so nothing pans, zooms or turns by the jump.
    fn rebase(&mut self) {
        self.midpoint = midpoint(&self.fingers);
        self.span = spread(&self.fingers);
        self.span_start = self.span;
        self.angle = direction(&self.fingers);
        self.angle_start = self.angle;
    }

    fn pinch(&self, phase: TouchPhase, delta: f32, rotation: f32) -> RecognizedTouchGesture {
        RecognizedTouchGesture::Pinch(PinchEvent {
            position: self.midpoint,
            delta,
            rotation,
            modifiers: Modifiers::default(),
            phase,
        })
    }
}

fn midpoint(fingers: &[Finger]) -> Point<Pixels> {
    let count = fingers.len().max(1) as f32;
    let (x, y) = fingers.iter().fold((0., 0.), |(x, y), finger| {
        (
            x + f32::from(finger.position.x),
            y + f32::from(finger.position.y),
        )
    });
    point(px(x / count), px(y / count))
}

fn spread(fingers: &[Finger]) -> Pixels {
    match fingers {
        [a, b] => px((a.position - b.position).magnitude() as f32),
        _ => px(0.),
    }
}

/// Where the second finger lies from the first, in degrees clockwise from the
/// right. Zero for one finger.
fn direction(fingers: &[Finger]) -> f32 {
    match fingers {
        [a, b] => {
            let way = b.position - a.position;
            f32::from(way.y).atan2(f32::from(way.x)).to_degrees()
        }
        _ => 0.,
    }
}

/// The turn from one direction to another the short way round, in degrees.
fn shortest_turn(from: f32, to: f32) -> f32 {
    (to - from + 180.).rem_euclid(360.) - 180.
}

#[cfg(test)]
#[path = "two_finger_tests.rs"]
mod tests;
