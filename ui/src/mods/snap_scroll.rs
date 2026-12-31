//! `SnapScroll` of the `egregore` module, which shows one child at a time and slides between its children.
//!
//! A mod's script does not run for each frame of a slide. The element moves the children itself, and the copies that
//! read `snapPosition` draw again when what it returns changes.

mod position;

use super::{LiveReads, REVISIONS, Request, checking, from_host, request, to_host};
use gpui::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, DispatchPhase, Element, ElementId, EntityId, GlobalElementId,
    Hitbox, HitboxBehavior, InspectorElementId, InteractiveElement as _, IntoElement, LayoutId, ParentElement as _,
    Pixels, ScrollDelta, ScrollEvent, SharedString, Style, Styled as _, TouchPhase, Window, div, point, relative, size,
};
use herdr_shell::{ComponentArgs, HostArguments, HostError, HostModule, HostResult, HostValue};
use position::{Direction, MotionPreference, Position, place};
use serde_json::json;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::Instant;

/// The revision key of `snapPosition()`.
const SNAP_POSITION: &str = "snapPosition";

/// A copy, and the id of its element.
type AreaKey = (u64, String);

thread_local! {
    /// The areas that the loaded copies have drawn. They stay while a tab hides them, so that a page keeps its item.
    static AREAS: RefCell<BTreeMap<AreaKey, Area>> = const { RefCell::new(BTreeMap::new()) };
    /// The items that `snapTo` was given for areas that were never drawn.
    static FIRST_ITEMS: RefCell<BTreeMap<AreaKey, String>> = const { RefCell::new(BTreeMap::new()) };
}

struct Area {
    items: Vec<String>,
    position: Position,
    /// The view that draws it.
    view: EntityId,
}

/// What `snapPosition` returns.
#[derive(Default, PartialEq, serde::Serialize)]
struct SnapPosition {
    at: Option<String>,
    to: Option<String>,
    moving: bool,
}

impl Area {
    fn new(items: Vec<String>, view: EntityId) -> Self {
        Self { position: Position::new(items.len()), items, view }
    }

    fn index_of(&self, item: &str) -> Option<usize> {
        self.items.iter().position(|listed| listed == item)
    }

    fn snap_position(&self) -> SnapPosition {
        SnapPosition {
            at: self.items.get(self.position.at()).cloned(),
            to: self.items.get(self.position.to()).cloned(),
            moving: self.position.is_moving(),
        }
    }

    /// Has the window draw the area, and the copies that read it, when `change` moves it.
    fn change<R>(&mut self, change: impl FnOnce(&mut Self) -> R) -> R {
        let before = self.snap_position();
        let changed = change(self);
        if self.snap_position() != before {
            announce(self.view);
        }
        changed
    }

    fn step(&mut self, direction: Direction) -> Option<String> {
        self.position.step(direction).and_then(|item| self.items.get(item).cloned())
    }

    fn relist(&mut self, items: &[String]) {
        if self.items == items {
            return;
        }
        let before = std::mem::replace(&mut self.items, items.to_vec());
        let moved = |item: usize| items.iter().position(|listed| Some(listed) == before.get(item));
        self.position.relist(items.len(), moved);
    }
}

/// Changes an area that was drawn before.
fn change_area<R>(key: &AreaKey, change: impl FnOnce(&mut Area) -> R) -> Option<R> {
    AREAS.with_borrow_mut(|areas| areas.get_mut(key).map(|area| area.change(change)))
}

fn announce(view: EntityId) {
    REVISIONS.with_borrow_mut(|revisions| *revisions.entry(SNAP_POSITION).or_default() += 1);
    request(Request::AreaMoved(view));
}

fn motion_preference(cx: &App) -> MotionPreference {
    if cx.reduce_motion() { MotionPreference::Reduced } else { MotionPreference::Full }
}

/// Adds `SnapScroll` and the functions that move and read it to the module of the copy.
pub(super) fn with_snap_scroll(module: HostModule, copy: u64, reads: Rc<RefCell<LiveReads>>) -> HostModule {
    module
        .component("SnapScroll", snap_scroll_component(copy))
        .function("snapBy", move |args| snap_by(copy, args))
        .function("snapTo", move |args| snap_to(copy, args))
        .function("snapPosition", move |args| {
            REVISIONS.with_borrow(|revisions| reads.borrow_mut().record(SNAP_POSITION, revisions));
            Ok(to_host(&json!(snap_position(&(copy, args.string(0)?.to_owned())))))
        })
}

fn snap_by(copy: u64, args: &HostArguments) -> HostResult {
    let key = (copy, args.string(0)?.to_owned());
    let direction = match from_host(args.value(1)?).as_i64() {
        Some(1) => Direction::Next,
        Some(-1) => Direction::Previous,
        _ => return Err(HostError::new("a direction is 1 or -1")),
    };
    let to = change_area(&key, |area| area.step(direction)).flatten();
    Ok(to.map_or(HostValue::Null, HostValue::Str))
}

fn snap_to(copy: u64, args: &HostArguments) -> HostResult {
    let key = (copy, args.string(0)?.to_owned());
    let item = args.string(1)?;
    let snap: fn(&mut Position, usize) = match args.string(2)? {
        "smooth" => Position::jump,
        "instant" => Position::rest_on,
        other => return Err(HostError::new(format!("a behavior is \"smooth\" or \"instant\", not {other:?}"))),
    };
    let is_listed =
        change_area(&key, |area| area.index_of(item).map(|index| snap(&mut area.position, index)).is_some());
    match is_listed {
        Some(true) => {}
        Some(false) => return Err(HostError::new(format!("the area {:?} has no item {item:?}", key.1))),
        None => FIRST_ITEMS.with_borrow_mut(|items| {
            items.insert(key, item.to_owned());
        }),
    }
    Ok(HostValue::Null)
}

fn snap_position(key: &AreaKey) -> SnapPosition {
    AREAS.with_borrow(|areas| areas.get(key).map(Area::snap_position)).unwrap_or_default()
}

/// Drops the areas of an unloaded copy.
pub(super) fn forget_areas(copy: u64) {
    AREAS.with_borrow_mut(|areas| areas.retain(|(owner, _), _| *owner != copy));
    FIRST_ITEMS.with_borrow_mut(|items| items.retain(|(owner, _), _| *owner != copy));
}

/// Builds the `SnapScroll` component of the copy, or a text that says why its `items` and children do not match.
fn snap_scroll_component(
    copy: u64,
) -> impl for<'a> Fn(ComponentArgs<'a>, &mut Window, &mut App) -> AnyElement + 'static {
    move |mut args, _, _| {
        let children = args.take_children();
        if checking() {
            return div().size_full().children(children.into_iter().next()).into_any_element();
        }
        match keys_of(args.props(), children.len()) {
            Ok(items) => SnapArea { key: (copy, args.id().to_owned()), items, children }.into_any_element(),
            Err(refusal) => {
                let refusal = format!("SnapScroll {:?}: {refusal}", args.id());
                tracing::warn!("{refusal}");
                div()
                    .id("snap-scroll-refused")
                    .debug_selector(|| "snap-scroll-refused".into())
                    .child(refusal)
                    .into_any_element()
            }
        }
    }
}

fn keys_of(props: &HostValue, children: usize) -> Result<Vec<String>, String> {
    let items: Vec<String> = props
        .get("items")
        .and_then(|items| serde_json::from_value(from_host(items)).ok())
        .ok_or("`items` is a list of strings")?;
    if items.len() != children {
        return Err(format!("`items` has {} keys for {children} children", items.len()));
    }
    if items.iter().collect::<BTreeSet<_>>().len() != items.len() {
        return Err("`items` has the same key twice".into());
    }
    Ok(items)
}

struct SnapArea {
    key: AreaKey,
    items: Vec<String>,
    children: Vec<AnyElement>,
}

struct DrawnArea {
    hitbox: Hitbox,
    shown: Vec<AnyElement>,
}

impl SnapArea {
    /// Moves the area to where it stands now.
    fn advance(&self, window: &Window, cx: &App) -> Position {
        let (view, now) = (window.current_view(), cx.background_executor().now());
        AREAS.with_borrow_mut(|areas| {
            let area = areas.entry(self.key.clone()).or_insert_with(|| {
                announce(view);
                self.first_area(view)
            });
            area.change(|area| {
                area.view = view;
                area.position.prefer(motion_preference(cx));
                area.relist(&self.items);
                area.position.advance(now);
                area.position
            })
        })
    }

    fn first_area(&self, view: EntityId) -> Area {
        let mut area = Area::new(self.items.clone(), view);
        if let Some(first) = FIRST_ITEMS.with_borrow_mut(|items| items.remove(&self.key)) {
            match area.index_of(&first) {
                Some(index) => area.position.rest_on(index),
                None => tracing::warn!("the area {:?} has no item {first:?}", self.key.1),
            }
        }
        area
    }
}

impl Element for SnapArea {
    type RequestLayoutState = ();
    type PrepaintState = DrawnArea;

    fn id(&self) -> Option<ElementId> {
        Some(SharedString::from(self.key.1.clone()).into())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style { size: size(relative(1.0).into(), relative(1.0).into()), ..Default::default() };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> DrawnArea {
        let position = self.advance(window, cx);
        if position.is_moving() {
            window.request_animation_frame();
        }
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let room = bounds.size.map(AvailableSpace::Definite);
        let mut shown = Vec::new();
        for (index, (item, child)) in self.items.iter().zip(self.children.drain(..)).enumerate() {
            if !position.shows(index) && !position.is_near(index) {
                continue;
            }
            // The key as an id keeps the ids inside two items apart.
            let page = div().id(SharedString::from(item)).w(bounds.size.width).h(bounds.size.height);
            let mut page = page.overflow_hidden().child(child).into_any_element();
            // Lay out the next items too: `TextView` parses a long text in the background from its first layout on.
            // Without a prepaint they have no hitbox and no tab stop.
            page.layout_as_root(room, window, cx);
            if position.shows(index) {
                let top = Pixels::from((place(index) - position.drawn()) * f64::from(bounds.size.height));
                let top = (top * window.scale_factor()).round() / window.scale_factor();
                let mask = ContentMask { bounds };
                window.with_content_mask(Some(mask), |window| {
                    page.prepaint_at(bounds.origin + point(Pixels::ZERO, top), window, cx);
                });
                shown.push(page);
            }
        }
        DrawnArea { hitbox, shown }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        DrawnArea { hitbox, shown }: &mut DrawnArea,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (key, hitbox, height) = (self.key.clone(), hitbox.clone(), bounds.size.height);
        // Bubbling events reach the listeners in reverse, so the ones inside the items come first.
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if hitbox.should_handle_scroll(window) && follow_wheel(&key, event, phase, height, window, cx) {
                cx.stop_propagation();
            }
        });
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for page in shown {
                page.paint(window, cx);
            }
        });
    }
}

/// What one event of a wheel or a touchpad asks of the area.
#[derive(Clone, Copy)]
enum WheelMove {
    Notch(Direction),
    /// A part of a line, from a high-resolution wheel.
    Turn(f64),
    /// In items.
    Pull(f64),
}

/// Returns nothing for a sideways scroll.
fn wheel_move(event: &ScrollEvent, height: Pixels, line_height: Pixels) -> Option<WheelMove> {
    let delta = event.delta.pixel_delta(line_height);
    if delta.x.abs() > delta.y.abs() || height <= Pixels::ZERO {
        return None;
    }
    match event.delta {
        ScrollDelta::Lines(lines) if lines.y <= -1.0 => Some(WheelMove::Notch(Direction::Next)),
        ScrollDelta::Lines(lines) if lines.y >= 1.0 => Some(WheelMove::Notch(Direction::Previous)),
        ScrollDelta::Lines(lines) => Some(WheelMove::Turn(-f64::from(lines.y))),
        ScrollDelta::Pixels(_) => Some(WheelMove::Pull(-f64::from(delta.y) / f64::from(height))),
    }
}

/// Moves the area with a scroll event. Returns whether the area took it.
///
/// The notches during a slide and the events that follow in a gesture come to the area before they reach a scroll area
/// inside an item, which would scroll at the same time.
fn follow_wheel(
    key: &AreaKey,
    event: &ScrollEvent,
    phase: DispatchPhase,
    height: Pixels,
    window: &Window,
    cx: &App,
) -> bool {
    if event.touch_phase == TouchPhase::Started {
        change_area(key, |area| area.position.begin());
    }
    let Some(wheel) = wheel_move(event, height, window.line_height()) else { return false };
    let (preference, now) = (motion_preference(cx), cx.background_executor().now());
    let taken = change_area(key, |area| {
        let position = &mut area.position;
        position.prefer(preference);
        match (phase, wheel) {
            (DispatchPhase::Capture, WheelMove::Pull(items)) if position.follows_gesture(now) => {
                follow_gesture(position, items, event.touch_phase, now);
                true
            }
            (DispatchPhase::Capture, WheelMove::Pull(_)) => false,
            (DispatchPhase::Capture, _) if !position.takes_notches(now) => false,
            (_, WheelMove::Notch(direction)) => position.notch(direction, now),
            (_, WheelMove::Turn(lines)) => position.turn(lines, now),
            (DispatchPhase::Bubble, WheelMove::Pull(items)) => {
                follow_gesture(position, items, event.touch_phase, now);
                position.is_moving()
            }
        }
    });
    taken.unwrap_or(false)
}

fn follow_gesture(position: &mut Position, items: f64, phase: TouchPhase, now: Instant) {
    if items != 0.0 {
        position.pull(items, now);
    }
    match phase {
        TouchPhase::Started | TouchPhase::Moved => {}
        TouchPhase::Ended => position.lift(now),
        TouchPhase::Cancelled => position.cancel(),
    }
}
