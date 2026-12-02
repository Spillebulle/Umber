//! What a hand turning the view means: the two-finger gesture and the drag.
//!
//! No events in here and no drawing, for the reason [`crate::camera`] has
//! none: when a twist begins, where it sticks and what stays under the fingers
//! are rules, and a rule can be tested without a tablet. The pointer layer
//! supplies two points and this moves the camera.
//!
//! ## Why a twist has a dead angle
//!
//! Two fingers spreading never keep their angle. An ordinary pinch turns the
//! line between them by a few degrees, so a camera that followed every degree
//! would leave the page crooked after every zoom. [`DEAD_ANGLE`] of net turn
//! has to build up before the first degree is taken, while the fingers are far
//! enough apart to mean it, and the degrees spent getting there are **not** then
//! paid out in one go: the view starts turning from where it was.
//!
//! The angle that counts is the net one made while the fingers are that far
//! apart, so a hand that wobbles either way for a minute does not add up to a
//! twist. Once past, it stays past until a finger lifts.
//!
//! ## Why the right angles stick
//!
//! Turning back to exactly upright by hand is otherwise impossible, and almost
//! upright is the one angle nobody wants. Within [`hold`] of a right angle the
//! view stays on it, and over the same distance again it catches up, so the
//! view never jumps and beyond that it follows degree for degree.
//! Upright holds twice as wide as the other three, because it is the one people
//! are nearly always trying to get back to.

use crate::camera::{Camera, Turn};
use glam::Vec2;

/// How far two fingers turn, net, before the view turns at all. Degrees.
///
/// Drawpile's figure is three. It was going to be eight here, which is a hand
/// that has plainly decided to turn the page watching nothing happen.
pub const DEAD_ANGLE: f32 = 4.0;

/// How far either side of a right angle the view stays on it. Degrees.
pub fn hold(quarter: f32) -> f32 {
    if quarter.rem_euclid(360.0) == 0.0 {
        5.0
    } else {
        2.5
    }
}

/// How far apart two fingers have to be for a twist to begin, in points: about
/// the width of two fingertips side by side. Nearer than that, what a pinch
/// closing on itself does to the angle is not something anybody meant.
pub const WELL_APART: f32 = 80.0;

/// How far apart they have to be for the line between them to be worth an angle
/// at all, in points. Once a twist has begun this is the only test, so
/// closing the hand in the middle of one does not stop it.
const LEAST_SPREAD: f32 = 24.0;

/// How far from the middle of the view the pointer has to stay for a drag round
/// it to be worth an angle, in points, for the same reason.
const LEAST_ARM: f32 = 8.0;

/// What the view shows for a hand that has asked for `raw` degrees.
///
/// Continuous and never backwards: flat over the hold, then twice the hand's
/// speed until it has caught up.
fn stick(raw: f32) -> f32 {
    let quarter = (raw / 90.0).round() * 90.0;
    let off = raw - quarter;
    let hold = hold(quarter);
    let shown = if off.abs() <= hold {
        0.0
    } else if off.abs() < 2.0 * hold {
        2.0 * (off.abs() - hold) * off.signum()
    } else {
        off
    };
    quarter + shown
}

/// What the hand must have asked for, for `shown` to be what is on screen:
/// [`stick`] undone.
///
/// Every angle in the hold answers for a right angle, so `towards` settles it
/// on the side the hand is about to leave by. Starting in the middle instead
/// would put a second dead angle under the first one.
fn unstick(shown: f32, towards: f32) -> f32 {
    let quarter = (shown / 90.0).round() * 90.0;
    let off = shown - quarter;
    let hold = hold(quarter);
    if off == 0.0 {
        quarter + hold * towards.signum()
    } else if off.abs() < 2.0 * hold {
        quarter + (hold + off.abs() * 0.5) * off.signum()
    } else {
        shown
    }
}

/// The signed angle from `from` to `to` in degrees, clockwise positive on a
/// y-down screen, which is [`Turn`]'s own sense.
fn angle_between(from: Vec2, to: Vec2) -> f32 {
    from.perp_dot(to).atan2(from.dot(to)).to_degrees()
}

/// A hand on the view's angle, remembering where it is inside a hold.
///
/// What the view shows cannot say that on its own, since the whole hold shows
/// one angle.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Grip {
    /// The angle asked for, and the one it put on screen.
    held: Option<(f32, Turn)>,
}

impl Grip {
    /// The turn to show once the hand has moved on by `degrees` from a view now
    /// at `now`.
    ///
    /// If the view is not where this hand left it, something else turned it (a
    /// key in mid-drag), and the hand takes hold again from there. Going on
    /// from its own figure would undo that in one jump.
    pub fn turn(&mut self, now: Turn, degrees: f32) -> Turn {
        if degrees == 0.0 || !degrees.is_finite() {
            return now;
        }
        let raw = match self.held {
            Some((raw, shown)) if shown == now => raw,
            _ => unstick(now.degrees(), degrees),
        } + degrees;
        let shown = Turn::from_degrees(stick(raw));
        self.held = Some((raw, shown));
        shown
    }
}

/// Two fingers on the glass: pan, zoom and twist together about the point
/// between them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pinch {
    a: Vec2,
    b: Vec2,
    /// The net turn since the fingers landed, until it is a twist.
    twist: f32,
    twisting: bool,
    per_point: f32,
    grip: Grip,
}

impl Pinch {
    /// Two fingers landing, on a screen of `per_point` pixels to the point.
    /// Nothing moves until one of them does.
    pub fn new(a: Vec2, b: Vec2, per_point: f32) -> Self {
        Self {
            a,
            b,
            twist: 0.0,
            twisting: false,
            per_point,
            grip: Grip::default(),
        }
    }

    /// Whether the dead angle has been passed. It stays passed until a finger
    /// lifts, so a hand turning back does not fall into it a second time.
    pub fn twisting(&self) -> bool {
        self.twisting
    }

    /// The fingers have moved to `a` and `b`, the same way round as before.
    pub fn moved(&mut self, a: Vec2, b: Vec2, camera: &mut Camera, pivot: Vec2) {
        let (was, now) = (self.b - self.a, b - a);
        let mid = (a + b) * 0.5;
        camera.pan_by_screen(mid - (self.a + self.b) * 0.5);

        let (spread_was, spread) = (was.length(), now.length());
        if spread_was > 1.0 && spread > 1.0 {
            camera.zoom_at(mid, spread / spread_was, pivot);
        }
        let least = if self.twisting {
            LEAST_SPREAD
        } else {
            WELL_APART
        } * self.per_point;
        if spread_was > least && spread > least {
            let by = self.past_the_dead_angle(angle_between(was, now));
            if by != 0.0 {
                let to = self.grip.turn(camera.turn, by);
                camera.turn_to(mid, to, pivot);
            }
        }
        (self.a, self.b) = (a, b);
    }

    /// How much of a turn by `degrees` the view is to follow.
    fn past_the_dead_angle(&mut self, degrees: f32) -> f32 {
        if self.twisting {
            return degrees;
        }
        self.twist += degrees;
        if self.twist.abs() < DEAD_ANGLE {
            return 0.0;
        }
        self.twisting = true;
        self.twist - DEAD_ANGLE * self.twist.signum()
    }
}

/// A drag that turns the view about its own middle, the pointer having gone
/// from `from` to `to`.
///
/// There is no dead angle, because nobody makes this drag by accident: it is
/// asked for by name with two keys held.
///
/// **It is the line between the two samples that has to clear the middle, and
/// not only its ends.** A quick drag straight across steps over the middle
/// between one sample and the next, and the angle between those two is half a
/// turn: the page upside down in one event.
pub fn turn_by_drag(
    grip: &mut Grip,
    camera: &mut Camera,
    from: Vec2,
    to: Vec2,
    pivot: Vec2,
    per_point: f32,
) {
    let (from, to) = (from - pivot, to - pivot);
    let step = to - from;
    let along = (-from.dot(step) / step.length_squared().max(f32::MIN_POSITIVE)).clamp(0.0, 1.0);
    if (from + step * along).length() < LEAST_ARM * per_point {
        return;
    }
    let to = grip.turn(camera.turn, angle_between(from, to));
    camera.turn_to(pivot, to, pivot);
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::vec2;

    const PIVOT: Vec2 = Vec2::new(500.0, 360.0);

    fn camera(degrees: f32) -> Camera {
        Camera {
            center: vec2(310.0, 95.0),
            zoom: 1.4,
            turn: Turn::from_degrees(degrees),
        }
    }

    /// The two fingers `spread` apart about `mid`, at `degrees`.
    fn fingers(mid: Vec2, spread: f32, degrees: f32) -> (Vec2, Vec2) {
        let arm = Vec2::from_angle(degrees.to_radians()) * spread * 0.5;
        (mid - arm, mid + arm)
    }

    /// Twist two fingers in place from 20° by `by`, a degree at a time.
    fn twist(cam: &mut Camera, by: f32) -> Vec<f32> {
        let mid = vec2(420.0, 300.0);
        let (a, b) = fingers(mid, 300.0, 20.0);
        let mut pinch = Pinch::new(a, b, 1.0);
        let mut seen = Vec::new();
        for step in 1..=by.abs() as i32 {
            let (a, b) = fingers(mid, 300.0, 20.0 + step as f32 * by.signum());
            pinch.moved(a, b, cam, PIVOT);
            seen.push(cam.turn.degrees());
        }
        seen
    }

    #[test]
    fn an_ordinary_pinch_does_not_tilt_the_page() {
        // A spread that doubles while the hand turns under it, both ways.
        let mid = vec2(420.0, 300.0);
        let (a, b) = fingers(mid, 200.0, 40.0);
        let mut cam = camera(0.0);
        let mut pinch = Pinch::new(a, b, 1.0);
        for step in 0..60 {
            let t = step as f32 / 59.0;
            let wobble = 40.0 + 3.7 * (t * 20.0).sin();
            let (a, b) = fingers(mid, 200.0 + 200.0 * t, wobble);
            pinch.moved(a, b, &mut cam, PIVOT);
            assert!(cam.turn.is_none(), "tilted to {:?}", cam.turn);
        }
        assert!(!pinch.twisting());
        assert!((cam.zoom - 2.8).abs() < 1e-2, "{}", cam.zoom);
    }

    #[test]
    fn a_twist_begins_past_the_dead_angle_and_without_a_jump() {
        for by in [60.0, -60.0] {
            let mut cam = camera(0.0);
            let seen = twist(&mut cam, by);
            assert!(seen[..DEAD_ANGLE as usize - 1].iter().all(|&d| d == 0.0));
            let mut last = 0.0;
            for &at in &seen {
                // Never backwards, and never more than the hold's own doubled
                // speed in one degree of hand.
                let moved = (at - last) * by.signum();
                assert!((-1e-3..2.01).contains(&moved), "{last} to {at}");
                last = at;
            }
            // It is following: once clear of upright's hold, degree for degree
            // and behind the hand by the dead angle less the edge of the hold
            // it was let go from.
            let clear = seen[40] - seen[30];
            assert!((clear.abs() - 10.0).abs() < 0.05, "{clear}");
            assert!((last.abs() - (60.0 - DEAD_ANGLE + hold(0.0))).abs() < 0.05);
        }
    }

    #[test]
    fn a_twist_from_a_tilted_page_starts_from_that_tilt() {
        let mut cam = camera(30.0);
        let seen = twist(&mut cam, 20.0);
        assert_eq!(seen[2], 30.0);
        assert!((cam.turn.degrees() - 46.0).abs() < 0.05, "{:?}", cam.turn);
    }

    #[test]
    fn the_point_between_the_fingers_stays_under_them() {
        let mut cam = camera(17.0);
        let mid = vec2(420.0, 300.0);
        let (a, b) = fingers(mid, 220.0, 10.0);
        let under = cam.screen_to_doc(mid, PIVOT);
        let mut pinch = Pinch::new(a, b, 1.0);
        for step in 1..=80 {
            let t = step as f32;
            // Pan, zoom and twist at once.
            let mid = mid + vec2(1.5, -0.8) * t;
            let (a, b) = fingers(mid, 220.0 + t * 2.0, 10.0 + t);
            pinch.moved(a, b, &mut cam, PIVOT);
            let drift = (cam.screen_to_doc(mid, PIVOT) - under).length();
            assert!(drift < 0.05, "drifted {drift} at step {step}");
        }
        assert!(pinch.twisting());
        assert!(cam.turn.degrees() > 80.0);
        assert!((cam.zoom - 1.4 * 380.0 / 220.0).abs() < 1e-2);
    }

    /// With both fingers really followed, each keeps its own point of the page
    /// and not only the one between them: the whole of what a twist should feel
    /// like, and what a sign error in the angle breaks first.
    #[test]
    fn once_twisting_each_finger_keeps_its_own_point() {
        let mut cam = camera(30.0);
        let mid = vec2(420.0, 300.0);
        let (a, b) = fingers(mid, 220.0, 10.0);
        let mut pinch = Pinch::new(a, b, 1.0);
        let (a, b) = fingers(mid, 220.0, 25.0);
        pinch.moved(a, b, &mut cam, PIVOT);
        assert!(pinch.twisting());
        let under = (cam.screen_to_doc(a, PIVOT), cam.screen_to_doc(b, PIVOT));
        // 41° to 71°, which no hold reaches into.
        for step in 1..=30 {
            let (a, b) = fingers(mid, 220.0 + step as f32, 25.0 + step as f32);
            pinch.moved(a, b, &mut cam, PIVOT);
            assert!((cam.screen_to_doc(a, PIVOT) - under.0).length() < 0.05);
            assert!((cam.screen_to_doc(b, PIVOT) - under.1).length() < 0.05);
        }
    }

    #[test]
    fn every_right_angle_holds_and_lets_go_again() {
        for quarter in [-180.0, -90.0, 0.0, 90.0, 180.0, 270.0] {
            let hold = hold(quarter);
            assert_eq!(stick(quarter - hold), quarter);
            assert_eq!(stick(quarter + hold), quarter);
            assert_eq!(stick(quarter + 2.0 * hold), quarter + 2.0 * hold);
            assert_eq!(stick(quarter - 2.0 * hold), quarter - 2.0 * hold);
            assert!(stick(quarter + hold + 0.5) > quarter);
        }
        // Upright is the one that holds wider, whichever turn it is met on.
        assert_eq!(stick(4.5), 0.0);
        assert_eq!(stick(364.5), 360.0);
        assert!(stick(94.5) > 91.0);
        assert_eq!(stick(45.0), 45.0);
        // Continuous and never backwards across a whole turn.
        let mut last = stick(-200.0);
        for step in 1..=8000 {
            let now = stick(-200.0 + step as f32 * 0.05);
            assert!((-1e-3..0.11).contains(&(now - last)), "{last} to {now}");
            last = now;
        }
    }

    #[test]
    fn letting_go_of_the_view_and_taking_hold_again_does_not_move_it() {
        for tenth in -1800..=1800 {
            let shown = tenth as f32 * 0.1;
            for towards in [1.0, -1.0] {
                let back = stick(unstick(shown, towards));
                assert!((back - shown).abs() < 1e-3, "{shown} came back {back}");
            }
        }
    }

    /// Landing *exactly* upright, which is what makes it worth sticking: the
    /// exact identity is the fast path and the one angle that draws crisp.
    #[test]
    fn turning_back_lands_exactly_upright() {
        let mut cam = camera(33.0);
        let seen = twist(&mut cam, -42.0);
        assert!(cam.turn.is_none(), "{seen:?}");
        // And a hand that goes on leaves it on the other side.
        let mut cam = camera(33.0);
        twist(&mut cam, -60.0);
        assert!(cam.turn.degrees() < -5.0, "{:?}", cam.turn);
    }

    /// A hand that closes in the middle of a twist is still twisting.
    #[test]
    fn a_twist_begins_only_with_the_fingers_apart_and_then_stays() {
        let mid = vec2(420.0, 300.0);
        // Close together, twisting hard, on a screen of two pixels to a point.
        let mut cam = camera(30.0);
        let (a, b) = fingers(mid, 150.0, 0.0);
        let mut pinch = Pinch::new(a, b, 2.0);
        for step in 1..=20 {
            let (a, b) = fingers(mid, 150.0, step as f32);
            pinch.moved(a, b, &mut cam, PIVOT);
        }
        assert_eq!(cam.turn, camera(30.0).turn);

        // Apart, and then closing.
        let (a, b) = fingers(mid, 300.0, 0.0);
        let mut pinch = Pinch::new(a, b, 2.0);
        for step in 1..=20 {
            let (a, b) = fingers(mid, 300.0 - step as f32 * 10.0, step as f32);
            pinch.moved(a, b, &mut cam, PIVOT);
        }
        assert!((cam.turn.degrees() - 46.0).abs() < 0.05, "{:?}", cam.turn);
    }

    #[test]
    fn fingers_nearly_touching_do_not_spin_the_page() {
        let mid = vec2(420.0, 300.0);
        let (a, b) = fingers(mid, 10.0, 0.0);
        let mut cam = camera(0.0);
        let mut pinch = Pinch::new(a, b, 1.0);
        for step in 1..20 {
            let (a, b) = fingers(mid, 10.0, step as f32 * 40.0);
            pinch.moved(a, b, &mut cam, PIVOT);
        }
        assert!(cam.turn.is_none());
    }

    /// What a closing hand may come down to is a size too, and on a screen of
    /// three pixels to the point 60 of them are two fingertips touching.
    #[test]
    fn a_hand_closed_in_the_middle_of_a_twist_stops_turning_on_a_dense_screen() {
        let mid = vec2(420.0, 300.0);
        for (per_point, turns) in [(1.0, true), (3.0, false)] {
            let mut cam = camera(30.0);
            let (a, b) = fingers(mid, 400.0, 0.0);
            let mut pinch = Pinch::new(a, b, per_point);
            let (a, b) = fingers(mid, 400.0, 10.0);
            pinch.moved(a, b, &mut cam, PIVOT);
            assert!(pinch.twisting());
            let (a, b) = fingers(mid, 60.0, 10.0);
            pinch.moved(a, b, &mut cam, PIVOT);
            let before = cam.turn;
            let (a, b) = fingers(mid, 60.0, 30.0);
            pinch.moved(a, b, &mut cam, PIVOT);
            assert_eq!(cam.turn != before, turns, "at {per_point}");
        }
    }

    #[test]
    fn a_view_turned_by_something_else_is_taken_hold_of_where_it_is() {
        let mut grip = Grip::default();
        let first = grip.turn(Turn::from_degrees(30.0), 5.0);
        assert!((first.degrees() - 35.0).abs() < 1e-3);
        // A key puts it at 120° in mid-drag.
        let next = grip.turn(Turn::from_degrees(120.0), 1.0);
        assert!((next.degrees() - 121.0).abs() < 1e-3, "{next:?}");
    }

    #[test]
    fn a_drag_round_the_middle_turns_by_the_angle_it_swept() {
        let mut cam = camera(20.0);
        let centre = cam.center;
        let mut grip = Grip::default();
        let mut from = PIVOT + vec2(200.0, 0.0);
        for step in 1..=30 {
            // Clockwise on screen, and not at a constant distance.
            let at = Vec2::from_angle((step as f32).to_radians()) * (200.0 + step as f32);
            turn_by_drag(&mut grip, &mut cam, from, PIVOT + at, PIVOT, 1.0);
            from = PIVOT + at;
        }
        assert!((cam.turn.degrees() - 50.0).abs() < 0.05, "{:?}", cam.turn);
        assert_eq!(cam.center, centre);
        // It starts at once from upright, dead angle or no.
        let mut cam = camera(0.0);
        let to = PIVOT + Vec2::from_angle(1f32.to_radians()) * 200.0;
        turn_by_drag(
            &mut Grip::default(),
            &mut cam,
            PIVOT + vec2(200.0, 0.0),
            to,
            PIVOT,
            1.0,
        );
        assert!(cam.turn.degrees() > 0.5);
    }

    #[test]
    fn a_drag_through_the_very_middle_does_not_spin_the_page() {
        let mut cam = camera(20.0);
        let mut grip = Grip::default();
        let mut drag = |from: Vec2, to: Vec2, per_point: f32| {
            let (from, to) = (PIVOT + from, PIVOT + to);
            turn_by_drag(&mut grip, &mut cam, from, to, PIVOT, per_point);
            cam.turn.degrees()
        };
        // Into the middle, out of it, and clean over it in one step, which is
        // the one neither end can see.
        let near = vec2(2.0, 1.0);
        assert_eq!(drag(near, vec2(-90.0, 0.0), 1.0), 20.0);
        assert_eq!(drag(vec2(90.0, 0.0), near, 1.0), 20.0);
        assert_eq!(drag(vec2(-60.0, 3.0), vec2(70.0, -2.0), 1.0), 20.0);
        assert_eq!(drag(Vec2::ZERO, Vec2::ZERO, 1.0), 20.0);
        // The margin is in points: twelve pixels clears it on one screen and is
        // inside it on another.
        assert_eq!(drag(vec2(-5.0, 12.0), vec2(5.0, 12.0), 2.0), 20.0);
        assert!(drag(vec2(-5.0, 12.0), vec2(5.0, 12.0), 1.0) < 0.0);
    }
}
