//! Where a `SnapScroll` stands and how it moves, without GPUI.
//!
//! A place is a number of items: at 2.4, the area shows the end of the third item and the start of the fourth. Every
//! item is as high as the area, so no place depends on a height.

use std::f64::consts::PI;
use std::time::{Duration, Instant};

/// How long a slide takes that a key or the end of a gesture starts.
const STEP: Duration = Duration::from_millis(150);
/// How long a slide takes that a wheel notch or a chosen item starts, whatever the distance. After this time, the spring
/// has less than 0.1 % of the distance left.
const SPRING: Duration = Duration::from_millis(600);
/// The angular frequency of the spring, per second.
const SPRING_FREQUENCY: f64 = 16.0;
/// The time without an event that ends a gesture. On Wayland and X11, GPUI reports no other end.
const GESTURE_END: Duration = Duration::from_millis(150);
/// The part of the next item that a gesture must show for the area to go on to it.
const SHOWN_TO_GO_ON: f64 = 0.15;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Direction {
    Next,
    Previous,
}

/// What the system asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum MotionPreference {
    Full,
    Reduced,
}

/// The two movements of the prototype of the Inbox, as recorded in Firefox.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Curve {
    /// A sine that eases in and out.
    Step,
    /// A critically damped spring.
    Spring,
}

impl Curve {
    fn duration(self) -> Duration {
        match self {
            Self::Step => STEP,
            Self::Spring => SPRING,
        }
    }

    /// Returns the share of the distance covered after `elapsed`, from 0 to 1.
    fn share(self, elapsed: Duration) -> f64 {
        match self {
            Self::Step => (1.0 - (PI * elapsed.div_duration_f64(STEP).min(1.0)).cos()) / 2.0,
            Self::Spring => {
                let time = SPRING_FREQUENCY * elapsed.as_secs_f64();
                1.0 - (1.0 + time) * (-time).exp()
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Motion {
    Rest,
    Slide {
        from: f64,
        curve: Curve,
        /// The first frame of the slide, so that the first layout of an item costs no movement.
        start: Option<Instant>,
    },
    /// The area follows a gesture that began at the place `from`.
    Gesture {
        from: f64,
        direction: Direction,
        last: Instant,
    },
    /// A gesture or a burst of notches with reduced motion. `pulled` is how far it went, or `None` once it changed the
    /// item.
    StillGesture {
        pulled: Option<f64>,
        last: Instant,
    },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Position {
    last: usize,
    drawn: f64,
    to: usize,
    motion: Motion,
    preference: MotionPreference,
    turn: Option<Turn>,
    momentum: Option<Momentum>,
}

/// The events that macOS sends after the fingers have left the touchpad, as one gesture that slows down.
#[derive(Clone, Copy, Debug)]
struct Momentum {
    /// The direction of a swipe that was too short to go on by itself, until its momentum takes it there.
    flick: Option<Direction>,
    last: Instant,
}

/// The part of a line that a high-resolution wheel has turned since its last notch.
#[derive(Clone, Copy, Debug)]
struct Turn {
    lines: f64,
    last: Instant,
}

impl Position {
    /// Rests on the first of `count` items.
    pub(super) fn new(count: usize) -> Self {
        Self {
            last: count.saturating_sub(1),
            drawn: 0.0,
            to: 0,
            motion: Motion::Rest,
            preference: MotionPreference::Full,
            turn: None,
            momentum: None,
        }
    }

    pub(super) fn drawn(&self) -> f64 {
        self.drawn
    }

    /// Returns the item in the middle of the area.
    pub(super) fn at(&self) -> usize {
        (0..self.last).find(|item| place(*item) + 0.5 > self.drawn).unwrap_or(self.last)
    }

    /// Returns the item that the area comes to rest on. During a gesture, that is the item it began on.
    pub(super) fn to(&self) -> usize {
        self.to
    }

    pub(super) fn shows(&self, item: usize) -> bool {
        (place(item) - self.drawn).abs() < 1.0
    }

    /// Whether `item` can be on screen next.
    pub(super) fn is_near(&self, item: usize) -> bool {
        [self.at(), self.to].iter().any(|shown| shown.abs_diff(item) <= 1)
    }

    pub(super) fn is_moving(&self) -> bool {
        matches!(self.motion, Motion::Slide { .. } | Motion::Gesture { .. })
    }

    /// Whether the next event of a gesture belongs to the one that the area has taken.
    pub(super) fn follows_gesture(&self, now: Instant) -> bool {
        if self.momentum(now).is_some() {
            return true;
        }
        match self.motion {
            Motion::Gesture { last, .. } | Motion::StillGesture { last, .. } => is_same_gesture(last, now),
            Motion::Rest | Motion::Slide { .. } => false,
        }
    }

    fn momentum(&self, now: Instant) -> Option<Momentum> {
        self.momentum.filter(|momentum| is_same_gesture(momentum.last, now))
    }

    /// Begins a gesture. An event of it belongs to no gesture before.
    pub(super) fn begin(&mut self) {
        self.momentum = None;
        if matches!(self.motion, Motion::StillGesture { .. }) {
            self.motion = Motion::Rest;
        }
    }

    /// Sets what the system asks for. Reduced motion ends a movement at once.
    pub(super) fn prefer(&mut self, preference: MotionPreference) {
        self.preference = preference;
        if preference == MotionPreference::Reduced {
            self.release();
            if self.is_moving() {
                self.rest_on(self.to);
            }
        }
    }

    /// Slides one item on, counted from the destination. Returns the new destination, or `None` at the end.
    pub(super) fn step(&mut self, direction: Direction) -> Option<usize> {
        let next = self.next(direction)?;
        self.slide(next, Curve::Step);
        Some(next)
    }

    fn next(&self, direction: Direction) -> Option<usize> {
        match direction {
            Direction::Next => self.to.checked_add(1).filter(|next| *next <= self.last),
            Direction::Previous => self.to.checked_sub(1),
        }
    }

    /// Slides one item on for a wheel notch. Returns whether the notch moved the area or belongs to a slide.
    ///
    /// As in the prototype, a slide takes the notches that follow in its direction, so that a burst goes one item on.
    /// A notch against the slide turns it back.
    pub(super) fn notch(&mut self, direction: Direction, now: Instant) -> bool {
        if self.preference == MotionPreference::Reduced {
            if self.takes_notches(now) || self.step(direction).is_some() {
                self.motion = Motion::StillGesture { pulled: None, last: now };
                return true;
            }
            return false;
        }
        let (above, below) = self.shown();
        let next = match (self.motion, direction) {
            (Motion::Slide { .. }, _) if self.heading() == direction => return true,
            (Motion::Slide { .. }, Direction::Next) => below,
            (Motion::Slide { .. }, Direction::Previous) => above,
            _ => self.next(direction).unwrap_or(self.to),
        };
        self.slide(next, Curve::Spring);
        self.is_moving()
    }

    /// Adds up the parts of a line that a high-resolution wheel sends, and counts each whole line as a notch. `lines` is
    /// negative towards the first item. Returns whether the area took them.
    pub(super) fn turn(&mut self, lines: f64, now: Instant) -> bool {
        let before = self.turn.take().filter(|turn| is_same_gesture(turn.last, now) && turn.lines * lines > 0.0);
        let turned = before.map_or(0.0, |turn| turn.lines) + lines;
        if turned.abs() >= 1.0 {
            return self.notch(direction_of(turned), now);
        }
        self.turn = Some(Turn { lines: turned, last: now });
        self.takes_notches(now)
    }

    /// Whether a notch belongs to a movement that began before it.
    pub(super) fn takes_notches(&self, now: Instant) -> bool {
        match self.motion {
            Motion::Slide { .. } => true,
            Motion::StillGesture { pulled: None, last } => is_same_gesture(last, now),
            Motion::StillGesture { .. } | Motion::Gesture { .. } | Motion::Rest => false,
        }
    }

    fn heading(&self) -> Direction {
        if place(self.to) < self.drawn { Direction::Previous } else { Direction::Next }
    }

    /// Slides to `item`, over the items between.
    pub(super) fn jump(&mut self, item: usize) {
        self.slide(item.min(self.last), Curve::Spring);
    }

    pub(super) fn rest_on(&mut self, item: usize) {
        self.to = item.min(self.last);
        self.drawn = place(self.to);
        self.motion = Motion::Rest;
    }

    fn slide(&mut self, to: usize, curve: Curve) {
        if self.preference == MotionPreference::Reduced || place(to) == self.drawn {
            return self.rest_on(to);
        }
        self.to = to;
        self.motion = Motion::Slide { from: self.drawn, curve, start: None };
    }

    /// Follows a gesture that moves by `items`, which is negative towards the first item.
    ///
    /// A gesture that comes back to the item it began on rests there, so that the item can scroll with the rest of it.
    pub(super) fn pull(&mut self, items: f64, now: Instant) {
        let direction = direction_of(items);
        if let Some(momentum) = self.momentum(now) {
            return self.take_momentum(momentum, direction, now);
        }
        match self.preference {
            MotionPreference::Full => {
                let from_start = self.drawn - place(self.to);
                if matches!(self.motion, Motion::Gesture { .. }) && from_start * (from_start + items) < 0.0 {
                    return self.rest_on(self.to);
                }
                let drawn = (self.drawn + items).clamp(0.0, place(self.last));
                // A gesture past an end moves nothing, so it must not count as a movement.
                if drawn != self.drawn || self.is_moving() {
                    let from = if let Motion::Gesture { from, .. } = self.motion { from } else { self.drawn };
                    self.drawn = drawn;
                    self.motion = Motion::Gesture { from, direction, last: now };
                }
            }
            MotionPreference::Reduced => self.pull_still(items, direction, now),
        }
    }

    fn pull_still(&mut self, items: f64, direction: Direction, now: Instant) {
        let before = match self.motion {
            Motion::StillGesture { pulled, last } if is_same_gesture(last, now) => pulled,
            _ => Some(0.0),
        };
        let has_come_back = before.is_some_and(|before| before * items < 0.0 && before.abs() <= items.abs());
        // A gesture past an end moves nothing, so the area must not take the rest of it.
        if has_come_back || before.is_some() && self.next(direction).is_none() {
            self.motion = Motion::Rest;
            return;
        }
        let mut pulled = before.map(|before| before + items);
        if pulled.is_some_and(|pulled| pulled.abs() >= SHOWN_TO_GO_ON) {
            self.step(direction);
            pulled = None;
        }
        self.motion = Motion::StillGesture { pulled, last: now };
    }

    /// Follows no momentum, so that one swipe goes at most one item on. Only a flick takes its step from it.
    fn take_momentum(&mut self, momentum: Momentum, direction: Direction, now: Instant) {
        if momentum.flick == Some(direction) {
            self.step(direction);
        }
        self.momentum = Some(Momentum { flick: None, last: now });
    }

    /// Ends a gesture whose fingers have left the touchpad. Its momentum can follow.
    pub(super) fn lift(&mut self, now: Instant) {
        // The momentum of a swipe that was pulled back goes against the way it went, and must not go on to the item on
        // the other side.
        let flick = match self.motion {
            Motion::Gesture { from, .. } => {
                let (began_on, went) = (self.to, direction_of(self.drawn - from));
                self.release();
                (self.to == began_on).then_some(went)
            }
            Motion::StillGesture { pulled, .. } => pulled.map(direction_of),
            Motion::Rest | Motion::Slide { .. } => return,
        };
        self.momentum = Some(Momentum { flick, last: now });
    }

    /// Ends a gesture: slides on in its last direction if enough of the next item shows, or else back.
    fn release(&mut self) {
        let Motion::Gesture { direction, .. } = self.motion else { return };
        let (above, below) = self.shown();
        let to = match direction {
            Direction::Next if self.drawn - place(above) >= SHOWN_TO_GO_ON => below,
            Direction::Next => above,
            Direction::Previous if place(below) - self.drawn >= SHOWN_TO_GO_ON => above,
            Direction::Previous => below,
        };
        self.slide(to, Curve::Step);
    }

    /// Ends a gesture that the system took back: slides back to the item that it began on.
    pub(super) fn cancel(&mut self) {
        if matches!(self.motion, Motion::Gesture { .. }) {
            self.slide(self.to, Curve::Step);
        }
    }

    /// Moves to where the area stands at `now`.
    pub(super) fn advance(&mut self, now: Instant) {
        if let Motion::Gesture { last, .. } = self.motion
            && !is_same_gesture(last, now)
        {
            self.release();
        }
        let Motion::Slide { from, curve, start } = self.motion else { return };
        let start = start.unwrap_or(now);
        let elapsed = now.saturating_duration_since(start);
        if elapsed >= curve.duration() {
            return self.rest_on(self.to);
        }
        self.drawn = from + (place(self.to) - from) * curve.share(elapsed);
        self.motion = Motion::Slide { from, curve, start: Some(start) };
    }

    /// Takes a new list of `count` items. `moved` returns where an item of the list before is now.
    ///
    /// Without the destination, the area rests on the item that has its index. A movement goes on only while the items
    /// from the drawn place to the destination keep their order.
    pub(super) fn relist(&mut self, count: usize, moved: impl Fn(usize) -> Option<usize>) {
        let before = self.to;
        let (above, below) = self.shown();
        self.last = count.saturating_sub(1);
        let Some(to) = moved(before) else { return self.rest_on(before) };
        let mut passed = above.min(before)..=below.max(before);
        if !self.is_moving() || !passed.all(|item| moved(item).is_some_and(|new| new + before == item + to)) {
            return self.rest_on(to);
        }
        let shift = place(to) - place(before);
        self.to = to;
        self.drawn += shift;
        if let Motion::Slide { from, .. } | Motion::Gesture { from, .. } = &mut self.motion {
            *from += shift;
        }
    }

    /// Returns the items on screen. Both are the same one at rest.
    fn shown(&self) -> (usize, usize) {
        let below = (0..self.last).find(|item| place(*item) >= self.drawn).unwrap_or(self.last);
        let above = if place(below) > self.drawn { below.saturating_sub(1) } else { below };
        (above, below)
    }
}

fn direction_of(delta: f64) -> Direction {
    if delta < 0.0 { Direction::Previous } else { Direction::Next }
}

fn is_same_gesture(last: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last) < GESTURE_END
}

/// Returns the place at which `item` fills the area.
pub(super) fn place(item: usize) -> f64 {
    u32::try_from(item).map_or(f64::from(u32::MAX), f64::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const FRAME: Duration = Duration::from_millis(16);

    #[derive(Clone, Debug)]
    enum Input {
        Step(Direction),
        Notch(Direction),
        Turn(f64),
        Jump(usize),
        RestOn(usize),
        Pull(f64),
        Begin,
        Lift,
        Release,
        Cancel,
        Wait(u64),
        /// The items of the list before that a new list keeps, by index, in their new order.
        Relist(Vec<usize>),
    }

    fn direction() -> impl Strategy<Value = Direction> {
        prop_oneof![Just(Direction::Next), Just(Direction::Previous)]
    }

    fn input() -> impl Strategy<Value = Input> {
        prop_oneof![
            direction().prop_map(Input::Step),
            direction().prop_map(Input::Notch),
            (-0.99..0.99).prop_map(Input::Turn),
            (0..8usize).prop_map(Input::Jump),
            (0..8usize).prop_map(Input::RestOn),
            (-3.0..3.0).prop_map(Input::Pull),
            Just(Input::Begin),
            Just(Input::Lift),
            Just(Input::Release),
            Just(Input::Cancel),
            (0..400u64).prop_map(Input::Wait),
            Just((0..8usize).collect::<Vec<_>>())
                .prop_shuffle()
                .prop_flat_map(|items| (Just(items), 1..=8usize))
                .prop_map(|(items, count)| Input::Relist(items.into_iter().take(count).collect())),
        ]
    }

    /// Applies `input` to a position, and draws a frame.
    fn apply(position: &mut Position, input: Input, now: &mut Instant) {
        match input {
            Input::Step(direction) => {
                position.step(direction);
            }
            Input::Notch(direction) => {
                position.notch(direction, *now);
            }
            Input::Turn(lines) => {
                position.turn(lines, *now);
            }
            Input::Jump(item) => position.jump(item),
            Input::RestOn(item) => position.rest_on(item),
            Input::Pull(items) => position.pull(items, *now),
            Input::Begin => position.begin(),
            Input::Lift => position.lift(*now),
            Input::Release => position.release(),
            Input::Cancel => position.cancel(),
            Input::Wait(ms) => *now += Duration::from_millis(ms),
            Input::Relist(kept) => position.relist(kept.len(), |item| kept.iter().position(|kept| *kept == item)),
        }
        position.advance(*now);
    }

    /// Draws frames until the longest movement is over.
    fn let_rest(position: &mut Position, now: &mut Instant) {
        for _ in 0..50 {
            *now += FRAME;
            position.advance(*now);
        }
    }

    fn is_on_an_item(position: &Position) -> bool {
        (0..=position.last).any(|item| place(item) == position.drawn)
    }

    proptest! {
        #[test]
        fn after_any_input_the_position_comes_to_rest_on_a_whole_item_of_the_list(
            count in 1..=8usize,
            inputs in prop::collection::vec(input(), 0..24),
        ) {
            // Setup
            let (mut position, mut now) = (Position::new(count), Instant::now());

            // Execute
            for input in inputs {
                apply(&mut position, input, &mut now);
                prop_assert!((0.0..=place(position.last)).contains(&position.drawn), "{position:?}");
            }
            let_rest(&mut position, &mut now);

            // Assert
            prop_assert!(!position.is_moving());
            prop_assert_eq!(position.drawn, place(position.to));
            prop_assert_eq!(position.at(), position.to());
            prop_assert!(position.to <= position.last);
        }

        #[test]
        fn a_swipe_and_its_momentum_go_at_most_one_item_on(
            start in 0..8usize,
            swipe in prop::collection::vec(0.0..0.3f64, 1..4),
            momentum in prop::collection::vec((0.0..1.0f64, 0..149u64), 0..40),
            direction in direction(),
            preference in prop_oneof![Just(MotionPreference::Full), Just(MotionPreference::Reduced)],
        ) {
            // Setup
            let (mut position, mut now) = (Position::new(8), Instant::now());
            position.rest_on(start);
            position.prefer(preference);
            let towards = |items: f64| if direction == Direction::Next { items } else { -items };

            // Execute
            position.begin();
            for items in swipe {
                apply(&mut position, Input::Pull(towards(items)), &mut now);
            }
            position.lift(now);
            for (items, ms) in momentum {
                now += Duration::from_millis(ms);
                apply(&mut position, Input::Pull(towards(items)), &mut now);
            }
            let_rest(&mut position, &mut now);

            // Assert
            prop_assert!(position.to().abs_diff(start) <= 1, "{position:?}");
        }

        #[test]
        fn a_swipe_that_is_pulled_back_never_goes_to_the_item_on_the_other_side(
            start in 1..7usize,
            out in 0.01..0.9f64,
            kept in 0.05..1.0f64,
            momentum in prop::collection::vec((0.0..1.0f64, 0..149u64), 0..40),
            direction in direction(),
            preference in prop_oneof![Just(MotionPreference::Full), Just(MotionPreference::Reduced)],
        ) {
            // Setup
            let (mut position, mut now) = (Position::new(8), Instant::now());
            position.rest_on(start);
            position.prefer(preference);
            let sign = if direction == Direction::Next { 1.0 } else { -1.0 };

            // Execute
            position.begin();
            position.pull(sign * out, now);
            position.pull(-sign * out * (1.0 - kept), now);
            position.lift(now);
            for (items, ms) in momentum {
                now += Duration::from_millis(ms);
                apply(&mut position, Input::Pull(-sign * items), &mut now);
            }
            let_rest(&mut position, &mut now);

            // Assert
            let went = place(position.to()) - place(start);
            prop_assert!(went == 0.0 || went == sign, "{position:?}");
        }

        #[test]
        fn a_slide_never_turns_back_or_passes_its_destination(
            start in 0.0..7.0f64,
            to in 0..8usize,
            curve in prop_oneof![Just(Curve::Step), Just(Curve::Spring)],
            frames in prop::collection::vec(0..60u64, 1..40),
        ) {
            // Setup
            let (mut position, mut now) = (Position::new(8), Instant::now());
            position.drawn = start;
            position.slide(to, curve);
            position.advance(now);
            let mut left = (place(to) - start).abs();
            let side = (place(to) - start).signum();

            // Execute and Assert
            for ms in frames {
                now += Duration::from_millis(ms);
                position.advance(now);
                let still_left = place(to) - position.drawn;
                prop_assert!(still_left.abs() <= left, "{position:?}");
                prop_assert!(still_left == 0.0 || still_left.signum() == side, "{position:?}");
                left = still_left.abs();
            }
        }

        #[test]
        fn with_reduced_motion_no_input_stops_between_two_items(
            count in 1..=8usize,
            before in prop::collection::vec(input(), 0..8),
            inputs in prop::collection::vec(input(), 0..24),
        ) {
            // Setup: the setting can turn on during any movement.
            let (mut position, mut now) = (Position::new(count), Instant::now());
            for input in before {
                apply(&mut position, input, &mut now);
            }

            // Execute and Assert
            position.prefer(MotionPreference::Reduced);
            prop_assert!(is_on_an_item(&position) && !position.is_moving(), "{position:?}");
            for input in inputs {
                apply(&mut position, input, &mut now);
                prop_assert!(is_on_an_item(&position) && !position.is_moving(), "{position:?}");
            }
        }
    }

    #[test]
    fn the_two_curves_cover_the_shares_that_were_measured_in_the_prototype() {
        for (curve, ms, measured) in [
            (Curve::Step, 50, 0.29),
            (Curve::Step, 100, 0.76),
            (Curve::Spring, 50, 0.19),
            (Curve::Spring, 100, 0.48),
            (Curve::Spring, 200, 0.83),
            (Curve::Spring, 300, 0.95),
            (Curve::Spring, 450, 0.994),
        ] {
            let share = curve.share(Duration::from_millis(ms));
            assert!((share - measured).abs() < 0.05, "{curve:?} covers {share} after {ms} ms, not {measured}");
        }
    }

    /// Returns where an area of 3 items rests after a gesture of `pulls` from the second one, ended by `end`.
    fn rests_after(pulls: &[f64], end: fn(&mut Position)) -> usize {
        let (mut position, mut now) = (Position::new(3), Instant::now());
        position.rest_on(1);
        for items in pulls {
            position.pull(*items, now);
        }
        end(&mut position);
        let_rest(&mut position, &mut now);
        position.to()
    }

    #[test]
    fn a_gesture_goes_on_only_when_it_shows_enough_of_the_next_item_and_a_cancelled_one_goes_back() {
        let let_time_out: fn(&mut Position) = |_| {};
        for (pulls, end, wanted) in [
            (&[0.1, 0.04][..], Position::release as fn(&mut Position), 1),
            (&[0.1, 0.06], Position::release, 2),
            (&[-0.14], Position::release, 1),
            (&[-0.16], Position::release, 0),
            (&[0.16], let_time_out, 2),
            (&[0.5, -0.2], Position::release, 1),
            (&[0.9], Position::cancel, 1),
        ] {
            assert_eq!(rests_after(pulls, end), wanted, "after {pulls:?}");
        }
    }

    #[test]
    fn a_short_flick_goes_on_with_its_momentum_and_the_next_swipe_does_not_wait_for_its_end() {
        for preference in [MotionPreference::Full, MotionPreference::Reduced] {
            // Setup
            let (mut position, mut now) = (Position::new(5), Instant::now());
            position.prefer(preference);
            let swipe = |position: &mut Position, now: &mut Instant| {
                position.begin();
                position.pull(0.05, *now);
                position.lift(*now);
                for items in [0.2, 0.4, 0.2] {
                    *now += FRAME;
                    position.pull(items, *now);
                    position.advance(*now);
                }
            };

            // Execute
            swipe(&mut position, &mut now);
            let after_one = position.to();
            swipe(&mut position, &mut now);
            let after_two = position.to();
            position.lift(now);
            let_rest(&mut position, &mut now);

            // Assert
            assert_eq!((after_one, after_two, position.to()), (1, 2, 2), "{preference:?}");
        }
    }

    #[test]
    fn steps_during_a_slide_count_from_its_destination() {
        // Setup
        let mut position = Position::new(5);
        position.advance(Instant::now());

        // Execute
        let steps = [Direction::Next, Direction::Next, Direction::Next].map(|direction| position.step(direction));

        // Assert
        assert_eq!((steps, position.at()), ([Some(1), Some(2), Some(3)], 0));
        assert_eq!(Position::new(1).step(Direction::Next), None);
        assert_eq!(Position::new(1).step(Direction::Previous), None);
    }

    #[test]
    fn a_slide_takes_the_notches_in_its_direction_and_a_notch_against_it_turns_it_back() {
        // Setup
        let (mut position, mut now) = (Position::new(5), Instant::now());
        let part_way = |position: &mut Position, now: &mut Instant| {
            position.advance(*now);
            *now += Duration::from_millis(80);
            position.advance(*now);
        };

        // Execute
        let taken = [Direction::Next; 3].map(|direction| position.notch(direction, now));
        part_way(&mut position, &mut now);
        let after_a_burst = position.to();
        position.notch(Direction::Previous, now);
        let turned_back = position.to();
        let_rest(&mut position, &mut now);
        let past_the_end = position.notch(Direction::Previous, now);

        // Assert
        assert_eq!((taken, after_a_burst, turned_back, past_the_end), ([true; 3], 1, 0, false));
    }

    #[test]
    fn a_gesture_that_comes_back_to_its_item_or_pushes_past_an_end_leaves_the_rest_to_the_item() {
        for preference in [MotionPreference::Full, MotionPreference::Reduced] {
            for (start, pulls) in [(0, &[-0.1][..]), (1, &[-0.1, 0.2]), (1, &[0.1, -0.2])] {
                // Setup
                let (mut position, now) = (Position::new(3), Instant::now());
                position.rest_on(start);
                position.prefer(preference);

                // Execute
                for items in pulls {
                    position.pull(*items, now);
                }

                // Assert
                assert!(!position.follows_gesture(now) && !position.is_moving(), "{preference:?} {position:?}");
                assert_eq!((position.to(), position.drawn()), (start, place(start)), "{preference:?} {pulls:?}");
            }
        }
    }

    #[test]
    fn the_parts_of_one_detent_of_a_high_resolution_wheel_go_one_item_on() {
        for preference in [MotionPreference::Full, MotionPreference::Reduced] {
            // Setup
            let (mut position, mut now) = (Position::new(5), Instant::now());
            position.prefer(preference);

            // Execute
            for _ in 0..8 {
                position.turn(0.375, now);
                now += Duration::from_millis(10);
                position.advance(now);
            }
            let_rest(&mut position, &mut now);
            let after_a_detent = position.to();
            position.turn(0.375, now);
            let_rest(&mut position, &mut now);

            // Assert
            assert_eq!((after_a_detent, position.to()), (1, 1), "{preference:?}");
        }
    }

    #[test]
    fn with_reduced_motion_a_burst_of_notches_changes_one_item() {
        // Setup
        let (mut position, mut now) = (Position::new(5), Instant::now());
        position.prefer(MotionPreference::Reduced);

        // Execute
        for _ in 0..4 {
            position.notch(Direction::Next, now);
            now += GESTURE_END / 2;
        }
        let after_a_burst = position.to();
        position.notch(Direction::Next, now + GESTURE_END);

        // Assert
        assert_eq!((after_a_burst, position.to()), (1, 2));
    }

    #[test]
    fn with_reduced_motion_one_gesture_changes_one_item() {
        // Setup
        let (mut position, now) = (Position::new(5), Instant::now());
        position.prefer(MotionPreference::Reduced);

        // Execute
        position.pull(0.1, now);
        let below_the_threshold = position.to();
        for _ in 0..5 {
            position.pull(0.5, now);
        }
        position.release();
        position.pull(0.5, now + GESTURE_END / 2);
        let after_one = position.to();
        position.pull(0.5, now + GESTURE_END * 2);

        // Assert
        assert_eq!((below_the_threshold, after_one, position.to()), (0, 1, 2));
    }

    #[test]
    fn a_slide_goes_on_when_an_item_is_added_before_it_and_ends_when_the_items_it_passes_change() {
        // Setup
        let half_way = || {
            let (mut position, now) = (Position::new(4), Instant::now());
            position.rest_on(1);
            position.step(Direction::Next);
            position.advance(now);
            position.advance(now + STEP / 2);
            position
        };
        let (mut shifted, mut reordered, mut gone) = (half_way(), half_way(), half_way());

        // Execute
        shifted.relist(5, |item| Some(item + 1));
        reordered.relist(4, |item| [Some(0), Some(3), Some(2), Some(1)][item]);
        gone.relist(2, |item| (item < 2).then_some(item));

        // Assert
        assert!((shifted.drawn() - 2.5).abs() < 1e-9 && shifted.is_moving() && shifted.to() == 3, "{shifted:?}");
        assert!(reordered.drawn() == 2.0 && !reordered.is_moving(), "{reordered:?}");
        assert!(gone.drawn() == 1.0 && !gone.is_moving(), "{gone:?}");
    }
}
