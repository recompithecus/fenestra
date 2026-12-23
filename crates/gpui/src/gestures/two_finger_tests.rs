use std::time::Duration;

use gpui_scheduler::Instant;
use smallvec::SmallVec;

use super::super::{GestureTuning, RecognizedTouchGesture, TouchGestureRecognizer};
use crate::{PinchEvent, ScrollEvent, TouchEvent, TouchId, TouchPhase, point, px};

const A: TouchId = TouchId(1);
const B: TouchId = TouchId(2);

fn touch(id: TouchId, phase: TouchPhase, x: f32, y: f32) -> TouchEvent {
    TouchEvent {
        id,
        phase,
        position: point(px(x), px(y)),
        predicted_position: None,
        force: None,
    }
}

fn at(now: Instant, millis: u64) -> Instant {
    now + Duration::from_millis(millis)
}

fn scrolls(recognized: &[RecognizedTouchGesture]) -> Vec<&ScrollEvent> {
    recognized
        .iter()
        .filter_map(|gesture| match gesture {
            RecognizedTouchGesture::Scroll(scroll) => Some(scroll),
            _ => None,
        })
        .collect()
}

fn pinches(recognized: &[RecognizedTouchGesture]) -> Vec<&PinchEvent> {
    recognized
        .iter()
        .filter_map(|gesture| match gesture {
            RecognizedTouchGesture::Pinch(pinch) => Some(pinch),
            _ => None,
        })
        .collect()
}

fn no_taps(recognized: &[RecognizedTouchGesture]) -> bool {
    !recognized
        .iter()
        .any(|gesture| matches!(gesture, RecognizedTouchGesture::Tap { .. }))
}

/// Two fingers down on an undecided touch: A at (100, 100), B at (200, 100).
fn two_fingers(now: Instant) -> TouchGestureRecognizer {
    let mut recognizer = TouchGestureRecognizer::new(GestureTuning::default());
    recognizer.handle_event_at(&touch(A, TouchPhase::Started, 100., 100.), now);
    let landed =
        recognizer.handle_event_at(&touch(B, TouchPhase::Started, 200., 100.), at(now, 30));
    assert!(
        landed.is_empty(),
        "a landing finger emits nothing: {landed:?}"
    );
    recognizer
}

/// A touch an element claimed as a drag, moved to `(x, 100)` at `millis`.
fn claimed_drag(now: Instant, x: f32, millis: u64) -> TouchGestureRecognizer {
    let mut recognizer = TouchGestureRecognizer::new(GestureTuning::default());
    recognizer.handle_event_at(&touch(A, TouchPhase::Started, 100., 100.), now);
    assert!(recognizer.offer_touch_drag(A).is_some());
    recognizer.resolve_touch_drag(true);
    recognizer.handle_event_at(&touch(A, TouchPhase::Moved, x, 100.), at(now, millis));
    recognizer
}

#[test]
fn the_midpoint_pans_and_the_spread_pinches_at_once() {
    let now = Instant::now();
    let mut recognizer = two_fingers(now);
    // B moves out by 40: the midpoint moves 20 right, the spread grows 1.4×.
    let moved = recognizer.handle_event_at(&touch(B, TouchPhase::Moved, 240., 100.), at(now, 40));
    let [scroll] = scrolls(&moved)[..] else {
        panic!("expected one scroll, got {moved:?}");
    };
    assert_eq!(scroll.touch_phase, TouchPhase::Started);
    assert_eq!(scroll.delta.pixel_delta(px(16.)), point(px(20.), px(0.)));
    assert_eq!(
        scroll.position,
        point(px(150.), px(100.)),
        "hit-tests where the fingers began"
    );
    let [started, step] = pinches(&moved)[..] else {
        panic!("expected a pinch start and a step, got {moved:?}");
    };
    assert_eq!((started.phase, started.delta), (TouchPhase::Started, 0.));
    assert_eq!(step.phase, TouchPhase::Moved);
    assert!((step.delta - 0.4).abs() < 1e-5, "zoom step {}", step.delta);
    assert_eq!(
        step.position,
        point(px(170.), px(100.)),
        "zooms about the fingers"
    );
    // The scroll comes first: an app pans, then zooms about the new midpoint.
    assert!(matches!(moved[0], RecognizedTouchGesture::Scroll(_)));

    let lifted = recognizer.handle_event_at(&touch(B, TouchPhase::Ended, 240., 100.), at(now, 300));
    let [ended] = pinches(&lifted)[..] else {
        panic!("expected the pinch to end, got {lifted:?}");
    };
    assert_eq!(ended.phase, TouchPhase::Ended);
    assert!(scrolls(&lifted).is_empty(), "the pan goes on with A");
    let lifted = recognizer.handle_event_at(&touch(A, TouchPhase::Ended, 100., 100.), at(now, 310));
    let [ended] = scrolls(&lifted)[..] else {
        panic!("expected the pan to end, got {lifted:?}");
    };
    assert_eq!(ended.touch_phase, TouchPhase::Ended);
    assert!(no_taps(&lifted));
    assert!(!recognizer.has_momentum(), "still fingers do not fling");
}

#[test]
fn a_pinch_about_a_still_midpoint_does_not_pan() {
    let now = Instant::now();
    let mut recognizer = two_fingers(now);
    let mut recognized: SmallVec<[RecognizedTouchGesture; 2]> = SmallVec::new();
    for step in 1..=5 {
        let spread = step as f32 * 4.;
        recognized.extend(recognizer.handle_event_at(
            &touch(A, TouchPhase::Moved, 100. - spread, 100.),
            at(now, 30 + step * 16),
        ));
        recognized.extend(recognizer.handle_event_at(
            &touch(B, TouchPhase::Moved, 200. + spread, 100.),
            at(now, 38 + step * 16),
        ));
    }
    let pan = scrolls(&recognized)
        .iter()
        .fold(point(px(0.), px(0.)), |sum, scroll| {
            sum + scroll.delta.pixel_delta(px(16.))
        });
    assert_eq!(pan, point(px(0.), px(0.)), "no pan in all: {recognized:?}");
    let zoom: f32 = pinches(&recognized)
        .iter()
        .map(|pinch| 1. + pinch.delta)
        .product();
    assert!(
        (zoom - 1.4).abs() < 1e-4,
        "the steps multiply to the spread's ratio: {zoom}"
    );
}

#[test]
fn a_pinch_starts_the_pan_so_it_zooms_about_the_fingers() {
    let now = Instant::now();
    let mut recognizer = two_fingers(now);
    // The midpoint moves 6, within the slop; the spread grows 12, past it.
    let moved = recognizer.handle_event_at(&touch(B, TouchPhase::Moved, 212., 100.), at(now, 40));
    let [
        RecognizedTouchGesture::Scroll(scroll),
        RecognizedTouchGesture::Pinch(started),
        RecognizedTouchGesture::Pinch(step),
    ] = moved.as_slice()
    else {
        panic!("expected the pan, then the pinch, got {moved:?}");
    };
    assert_eq!(scroll.touch_phase, TouchPhase::Started);
    assert_eq!(scroll.delta.pixel_delta(px(16.)), point(px(6.), px(0.)));
    assert_eq!(started.phase, TouchPhase::Started);
    assert!((step.delta - 0.12).abs() < 1e-5, "zoom step {}", step.delta);
}

#[test]
fn two_fingers_released_at_speed_fling_freely() {
    let now = Instant::now();
    let mut recognizer = two_fingers(now);
    for step in 1..=6 {
        let (dx, dy) = (step as f32 * 12., step as f32 * 16.);
        recognizer.handle_event_at(
            &touch(A, TouchPhase::Moved, 100. + dx, 100. + dy),
            at(now, 30 + step * 16),
        );
        recognizer.handle_event_at(
            &touch(B, TouchPhase::Moved, 200. + dx, 100. + dy),
            at(now, 32 + step * 16),
        );
    }
    recognizer.handle_event_at(&touch(A, TouchPhase::Ended, 172., 196.), at(now, 130));
    let lifted = recognizer.handle_event_at(&touch(B, TouchPhase::Ended, 272., 196.), at(now, 134));
    assert!(matches!(
        scrolls(&lifted)[..],
        [ScrollEvent {
            touch_phase: TouchPhase::Ended,
            ..
        }]
    ));
    assert!(recognizer.has_momentum());
    let Some(RecognizedTouchGesture::Scroll(step)) = recognizer.tick_momentum_at(at(now, 150))
    else {
        panic!("expected a fling step");
    };
    let delta = step.delta.pixel_delta(px(16.));
    assert!(
        delta.x > px(0.) && delta.y > px(0.),
        "not locked to an axis: {delta:?}"
    );
}

#[test]
fn a_finger_left_pans_on_without_a_jump() {
    let now = Instant::now();
    let mut recognizer = two_fingers(now);
    recognizer.handle_event_at(&touch(A, TouchPhase::Moved, 100., 130.), at(now, 40));
    recognizer.handle_event_at(&touch(B, TouchPhase::Moved, 200., 130.), at(now, 50));
    // B lifts: the midpoint jumps from (150, 130) to A, and nothing scrolls by it.
    let lifted = recognizer.handle_event_at(&touch(B, TouchPhase::Ended, 200., 130.), at(now, 60));
    assert!(scrolls(&lifted).is_empty(), "{lifted:?}");
    let moved = recognizer.handle_event_at(&touch(A, TouchPhase::Moved, 100., 140.), at(now, 70));
    let [scroll] = scrolls(&moved)[..] else {
        panic!("expected a scroll, got {moved:?}");
    };
    assert_eq!(scroll.touch_phase, TouchPhase::Moved);
    assert_eq!(scroll.delta.pixel_delta(px(16.)), point(px(0.), px(10.)));
    // B lands again: no jump either, and the fingers pinch again.
    let landed =
        recognizer.handle_event_at(&touch(B, TouchPhase::Started, 300., 140.), at(now, 80));
    assert!(landed.is_empty(), "{landed:?}");
    let moved = recognizer.handle_event_at(&touch(B, TouchPhase::Moved, 320., 140.), at(now, 90));
    assert_eq!(
        scrolls(&moved)[0].delta.pixel_delta(px(16.)),
        point(px(10.), px(0.))
    );
    assert!(
        pinches(&moved)
            .iter()
            .any(|pinch| pinch.phase == TouchPhase::Started)
    );
}

#[test]
fn a_young_touch_drag_yields_to_a_second_finger() {
    let now = Instant::now();
    // Within the slop, or past it but within the window: both yield.
    for (x, millis) in [(104., 300), (140., 60)] {
        let mut recognizer = claimed_drag(now, x, millis);
        let landed = recognizer.handle_event_at(
            &touch(B, TouchPhase::Started, 200., 100.),
            at(now, millis + 10),
        );
        let [RecognizedTouchGesture::TouchDrag(cancelled)] = landed.as_slice() else {
            panic!("expected the drag cancelled, got {landed:?}");
        };
        assert_eq!(cancelled.phase, TouchPhase::Cancelled);
        assert_eq!(cancelled.position, point(px(x), px(100.)));
        let moved = recognizer.handle_event_at(
            &touch(B, TouchPhase::Moved, 200., 140.),
            at(now, millis + 20),
        );
        assert!(
            moved
                .iter()
                .all(|gesture| !matches!(gesture, RecognizedTouchGesture::TouchDrag(_))),
            "{moved:?}"
        );
        assert_eq!(scrolls(&moved)[0].touch_phase, TouchPhase::Started);
        let lifted =
            recognizer.handle_event_at(&touch(A, TouchPhase::Ended, x, 100.), at(now, millis + 30));
        assert!(no_taps(&lifted));
    }
}

#[test]
fn an_older_touch_drag_ignores_a_second_finger() {
    let now = Instant::now();
    let mut recognizer = claimed_drag(now, 140., 200);
    let landed =
        recognizer.handle_event_at(&touch(B, TouchPhase::Started, 200., 100.), at(now, 210));
    assert!(landed.is_empty(), "{landed:?}");
    let moved = recognizer.handle_event_at(&touch(B, TouchPhase::Moved, 200., 160.), at(now, 220));
    assert!(moved.is_empty(), "{moved:?}");
    let moved = recognizer.handle_event_at(&touch(A, TouchPhase::Moved, 150., 100.), at(now, 230));
    assert!(matches!(
        moved.as_slice(),
        [RecognizedTouchGesture::TouchDrag(drag)] if drag.phase == TouchPhase::Moved
    ));
}

#[test]
fn a_second_finger_continues_a_pan_already_scrolling() {
    let now = Instant::now();
    let mut recognizer = TouchGestureRecognizer::new(GestureTuning::default());
    recognizer.handle_event_at(&touch(A, TouchPhase::Started, 100., 100.), now);
    let moved = recognizer.handle_event_at(&touch(A, TouchPhase::Moved, 100., 130.), at(now, 20));
    assert_eq!(scrolls(&moved)[0].touch_phase, TouchPhase::Started);
    recognizer.handle_event_at(&touch(B, TouchPhase::Started, 200., 130.), at(now, 30));
    let moved = recognizer.handle_event_at(&touch(B, TouchPhase::Moved, 200., 150.), at(now, 40));
    let [scroll] = scrolls(&moved)[..] else {
        panic!("expected a scroll, got {moved:?}");
    };
    assert_eq!(
        scroll.touch_phase,
        TouchPhase::Moved,
        "the same stream goes on"
    );
    assert_eq!(
        scroll.position,
        point(px(100.), px(100.)),
        "where the pan began"
    );
    assert_eq!(scroll.delta.pixel_delta(px(16.)), point(px(0.), px(10.)));
}

#[test]
fn cancelling_a_finger_cancels_the_pinch_and_the_pan() {
    let now = Instant::now();
    let mut recognizer = two_fingers(now);
    recognizer.handle_event_at(&touch(B, TouchPhase::Moved, 240., 100.), at(now, 40));
    let cancelled =
        recognizer.handle_event_at(&touch(A, TouchPhase::Cancelled, 100., 100.), at(now, 50));
    assert!(matches!(
        pinches(&cancelled)[..],
        [PinchEvent {
            phase: TouchPhase::Cancelled,
            ..
        }]
    ));
    assert!(matches!(
        scrolls(&cancelled)[..],
        [ScrollEvent {
            touch_phase: TouchPhase::Cancelled,
            ..
        }]
    ));
    let after =
        recognizer.handle_event_at(&touch(B, TouchPhase::Cancelled, 240., 100.), at(now, 50));
    assert!(after.is_empty(), "{after:?}");
}

#[test]
fn a_third_finger_is_ignored() {
    let now = Instant::now();
    let mut recognizer = two_fingers(now);
    let third = TouchId(3);
    assert!(
        recognizer
            .handle_event_at(&touch(third, TouchPhase::Started, 300., 300.), at(now, 40))
            .is_empty()
    );
    assert!(
        recognizer
            .handle_event_at(&touch(third, TouchPhase::Moved, 300., 400.), at(now, 50))
            .is_empty()
    );
    assert!(
        recognizer
            .handle_event_at(&touch(third, TouchPhase::Ended, 300., 400.), at(now, 60))
            .is_empty()
    );
}

#[test]
fn two_fingers_tapping_do_not_tap() {
    let now = Instant::now();
    let mut recognizer = two_fingers(now);
    let lifted = recognizer.handle_event_at(&touch(A, TouchPhase::Ended, 100., 100.), at(now, 60));
    assert!(lifted.is_empty(), "{lifted:?}");
    let lifted = recognizer.handle_event_at(&touch(B, TouchPhase::Ended, 200., 100.), at(now, 70));
    assert!(lifted.is_empty(), "{lifted:?}");
}

/// Where a finger is after it went `degrees` clockwise around (150, 100), from
/// `reach` to the right of it.
fn on_circle(degrees: f32, reach: f32) -> (f32, f32) {
    let (sin, cos) = degrees.to_radians().sin_cos();
    (150. + reach * cos, 100. + reach * sin)
}

/// The fingers of [`two_fingers`] go around their midpoint in steps, one after
/// the other as a screen reports them: A from `from` + 180 degrees and B from
/// `from`, to `to`. Their distance goes from 100 to `spread`.
fn turn(
    recognizer: &mut TouchGestureRecognizer,
    now: Instant,
    (from, to): (f32, f32),
    spread: f32,
) -> Vec<RecognizedTouchGesture> {
    let mut recognized = Vec::new();
    for step in 1..=20 {
        let share = step as f32 / 20.;
        let degrees = from + (to - from) * share;
        let reach = (100. + (spread - 100.) * share) / 2.;
        for (id, degrees) in [(A, degrees + 180.), (B, degrees)] {
            let (x, y) = on_circle(degrees, reach);
            let moved = touch(id, TouchPhase::Moved, x, y);
            recognized.extend(recognizer.handle_event_at(&moved, at(now, 30 + step * 16)));
        }
    }
    recognized
}

fn turned(recognized: &[RecognizedTouchGesture]) -> f32 {
    let steps = pinches(recognized);
    steps.iter().map(|pinch| pinch.rotation).sum()
}

fn zoomed(recognized: &[RecognizedTouchGesture]) -> f32 {
    let steps = pinches(recognized);
    steps.iter().map(|pinch| 1. + pinch.delta).product()
}

#[test]
fn turning_fingers_report_their_degrees_and_nothing_else() {
    for degrees in [35., -35., 200.] {
        let now = Instant::now();
        let mut recognizer = two_fingers(now);
        let recognized = turn(&mut recognizer, now, (0., degrees), 100.);
        assert!((turned(&recognized) - degrees).abs() < 0.01, "{degrees}");
        // Who does not look at the turn sees no zoom and no pan.
        let steps = pinches(&recognized);
        assert!(steps.iter().all(|pinch| pinch.delta == 0.), "{steps:?}");
        assert!(scrolls(&recognized).is_empty(), "{recognized:?}");
        assert_eq!(steps[0].phase, TouchPhase::Started);
        assert_eq!(steps[0].rotation, 0.);
        assert!(
            steps[1..]
                .iter()
                .all(|pinch| pinch.phase == TouchPhase::Moved)
        );

        let (x, y) = on_circle(degrees, 50.);
        let lifted = recognizer.handle_event_at(&touch(B, TouchPhase::Ended, x, y), at(now, 400));
        let [ended] = pinches(&lifted)[..] else {
            panic!("expected the turn to end, got {lifted:?}");
        };
        assert_eq!((ended.phase, ended.rotation), (TouchPhase::Ended, 0.));
    }
}

#[test]
fn a_turn_within_the_slop_is_silent() {
    let now = Instant::now();
    let mut recognizer = two_fingers(now);
    // At 50 from the middle, 8 along the circle are 9.2 degrees.
    let recognized = turn(&mut recognizer, now, (0., 8.), 100.);
    assert!(recognized.is_empty(), "{recognized:?}");
}

#[test]
fn a_pinch_that_also_turns_reports_both_in_full() {
    let now = Instant::now();
    let mut recognizer = two_fingers(now);
    let recognized = turn(&mut recognizer, now, (0., 25.), 180.);
    assert!((zoomed(&recognized) - 1.8).abs() < 1e-3);
    assert!((turned(&recognized) - 25.).abs() < 0.01);
    let starts = pinches(&recognized)
        .iter()
        .filter(|pinch| pinch.phase == TouchPhase::Started)
        .count();
    assert_eq!(starts, 1, "one gesture");
}

#[test]
fn a_spread_after_a_turn_keeps_its_own_slop() {
    let now = Instant::now();
    let mut recognizer = two_fingers(now);
    turn(&mut recognizer, now, (0., 90.), 100.);
    // B is below A now. Seven further down is within the slop: no zoom yet.
    let moved = recognizer.handle_event_at(&touch(B, TouchPhase::Moved, 150., 157.), at(now, 400));
    assert_eq!(zoomed(&moved), 1., "{moved:?}");
    let moved = recognizer.handle_event_at(&touch(B, TouchPhase::Moved, 150., 190.), at(now, 416));
    assert!(
        (zoomed(&moved) - 1.4).abs() < 1e-4,
        "the first step carries the whole spread: {moved:?}"
    );
}

#[test]
fn a_finger_that_lands_again_does_not_turn_by_the_jump() {
    let now = Instant::now();
    let mut recognizer = two_fingers(now);
    turn(&mut recognizer, now, (0., 40.), 100.);
    let (x, y) = on_circle(40., 50.);
    recognizer.handle_event_at(&touch(B, TouchPhase::Ended, x, y), at(now, 400));
    // From the lower right to the upper right of A.
    let landed =
        recognizer.handle_event_at(&touch(B, TouchPhase::Started, 240., 20.), at(now, 410));
    assert_eq!(turned(&landed), 0.);
    let moved = recognizer.handle_event_at(&touch(B, TouchPhase::Moved, 241., 21.), at(now, 426));
    assert_eq!(turned(&moved), 0., "{moved:?}");
}
