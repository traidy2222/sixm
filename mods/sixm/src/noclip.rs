//! Noclip, for staff: a server script turns it on, and the player (or the car
//! they drive) flies where the camera looks, passing through everything. The
//! keys in W, A, S and D's places move (Z, Q, S, D on a French keyboard),
//! Space and Ctrl go up and down, Shift goes faster. A passenger flies
//! nothing: the car is its driver's. It belongs to the resource that turned
//! it on, and goes off when that resource ends.
//!
//! Made safer after #562 (the game crashed on the walk key, and some tens of
//! metres into a straight flight):
//! - while it holds the body, the game's own walking, jumping, getting in and
//!   out and attacks are kept from it every frame
//!   ([`crate::control_actions::STILL_ON_FOOT`]): this ended the walk-key
//!   crash in the reporter's tests;
//! - a flight goes the way a teleport's moves go ([`crate::tp`]): collision is
//!   asked for where the body goes and its speed is set to none before each
//!   move, a step is at most [`MAX_STEP`], and a step waits while the world
//!   around the body is not loaded yet, so the body does not outrun what the
//!   game streams in around it. That the flight crash came from outrunning
//!   the streaming is a guess, not seen; whether this ends it is for the game
//!   to show;
//! - nothing is moved or turned in a frame that asks for no change.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Guid, Mod, Vector3, game, natives as n, script::entity, vk};

use crate::world;

/// The body noclip holds, and how it was before, to put back.
#[derive(Clone, Copy)]
struct Held {
    body: Guid,
    frozen: bool,
    collision: bool,
}

struct State {
    on: Option<String>,
    held: Option<Held>,
    last: Option<Instant>,
    /// Since when a step has waited for the world around the body to load;
    /// cleared once it reads loaded.
    waiting: Option<Instant>,
    /// Whether the wait ran out (said once in the log until it loads again).
    went_on: bool,
    /// The heading last given the body, in degrees.
    heading: Option<f32>,
}

static STATE: Mutex<State> =
    Mutex::new(State { on: None, held: None, last: None, waiting: None, went_on: false, heading: None });

/// Metres a second, and the factor Shift multiplies it by (it was 6: 72 m/s).
const SPEED: f32 = 12.0;
const FAST: f32 = 3.0;
/// The longest one frame's step (m): at 60 frames a second, 60 m/s.
const MAX_STEP: f32 = 1.0;
/// How long a step waits for the world around the body to load before it
/// goes on anyway (the game may never read it loaded around a body without
/// collision: then noclip still flies, as before, only with the requests).
const WAIT_LONGEST: Duration = Duration::from_secs(3);
/// A turn smaller than this (degrees) is not given to the body.
const TURN: f32 = 0.5;

pub fn set(owner: &str, on: bool) {
    let mut s = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    s.on = on.then(|| owner.to_owned());
}

pub fn on() -> bool {
    STATE.lock().unwrap_or_else(PoisonError::into_inner).on.is_some()
}

/// The resource ended: noclip it turned on goes off (the next tick puts the
/// body back).
pub fn release(owner: &str) {
    let mut s = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if s.on.as_deref() == Some(owner) {
        s.on = None;
    }
}

/// `g` is free again as far as another part of sixm is concerned (`ped.hide`
/// let go of it). Whether noclip has it: then it stays as noclip wants it, and
/// goes back free, not as it was when noclip took it.
pub(crate) fn let_go_later(g: Guid) -> bool {
    free_after(&mut STATE.lock().unwrap_or_else(PoisonError::into_inner).held, g)
}

fn free_after(held: &mut Option<Held>, g: Guid) -> bool {
    let Some(h) = held.as_mut().filter(|h| h.body == g) else { return false };
    (h.frozen, h.collision) = (false, true);
    true
}

/// The mod is going, with no tick to come: the body is put back now.
pub fn stop(m: &Mod) {
    let mut s = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    s.on = None;
    s.last = None;
    s.waiting = None;
    s.heading = None;
    if let Some(h) = s.held.take() {
        let _ = (0..3).any(|_| put_back(m, &h));
    }
}

/// What noclip should hold.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Want {
    /// Something could not be read: nothing changes, nothing moves.
    Unsure,
    Nothing,
    Body(Guid),
}

/// The player's ped on foot, or the car they drive; nothing for a passenger.
/// `in_car` and `driver` are `None` when unreadable, and then it waits.
fn pick(ped: Guid, in_car: Option<bool>, car: Option<Guid>, driver: Option<Option<Guid>>) -> Want {
    match (in_car, car, driver) {
        (Some(false), _, _) => Want::Body(ped),
        (Some(true), Some(car), Some(driver)) if driver == Some(ped) => Want::Body(car),
        (Some(true), Some(_), Some(_)) => Want::Nothing,
        _ => Want::Unsure,
    }
}

fn want(m: &Mod, on: bool) -> Want {
    if !on {
        return Want::Nothing;
    }
    let Some(ped) = game::player_ped(m) else { return Want::Unsure };
    let in_car = game::in_any_vehicle(m, ped);
    let car = (in_car == Some(true))
        .then(|| m.call(n::GET_VEHICLE_PED_IS_USING, &Args::new().guid(ped).int(0)).map(|r| r.guid()))
        .flatten()
        .filter(|g| g.is_some());
    let driver = car.and_then(|car| world::seat_occupant(m, car, -1));
    pick(ped, in_car, car, driver)
}

/// Freezes `g` and turns its collision off, after reading how it was; `None`
/// when that can't be read, to try again.
fn take(m: &Mod, g: Guid) -> Option<Held> {
    let frozen = entity::is_entity_frozen(m, g)?;
    let off = m.call(n::GET_ENTITY_COLLISION_DISABLED, &Args::new().guid(g))?.bool();
    m.call(n::FREEZE_ENTITY_POSITION, &Args::new().guid(g).bool(true));
    m.call(n::SET_ENTITY_COLLISION, &Args::new().guid(g).bool(false).bool(false));
    Some(Held { body: g, frozen, collision: !off })
}

/// Puts the freeze and collision back as they were; `false` if a call failed,
/// to try again. A body that is gone needs nothing.
fn put_back(m: &Mod, h: &Held) -> bool {
    if world::existence(m, h.body) == Some(false) {
        return true;
    }
    let frozen = m.call(n::FREEZE_ENTITY_POSITION, &Args::new().guid(h.body).bool(h.frozen)).is_some();
    let collision = m.call(n::SET_ENTITY_COLLISION, &Args::new().guid(h.body).bool(h.collision).bool(false)).is_some();
    frozen && collision
}

/// The way the camera faces and its right-hand side, from its rotation in
/// radians (x pitch, z heading; heading 0 faces north, `(-sin h, cos h)`).
fn axes(pitch: f32, heading: f32) -> (Vector3, Vector3) {
    let ahead = Vector3::new(-heading.sin() * pitch.cos(), heading.cos() * pitch.cos(), pitch.sin());
    (ahead, Vector3::new(heading.cos(), heading.sin(), 0.))
}

fn axis(plus: bool, minus: bool) -> f32 {
    f32::from(u8::from(plus)) - f32::from(u8::from(minus))
}

/// Forward and sideways (right is +1) as the keys ask, read by their place
/// on the keyboard: `down` says whether a virtual key is down, `vk_at` gives
/// the player's layout's key at a scan code (0 when it can't tell).
fn asked(down: impl Fn(u32) -> bool, vk_at: impl Fn(u32) -> u32) -> (f32, f32) {
    let [w, a, s, d] = crate::anim::WASD.map(|k| down(crate::anim::key_at(k, &vk_at)));
    (axis(w, s), axis(d, a))
}

/// What one frame does with the body.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    /// Nothing asked: it stays, and nothing is called.
    Stay,
    /// The world around it is not loaded (or unread): it waits for it.
    Wait,
    Go(Vector3),
}

/// The step from `at` the way `wish` points (any length), at `speed` m/s
/// over `dt` s: at most [`MAX_STEP`], and only once the world around reads
/// `loaded`, or it has waited [`WAIT_LONGEST`] for that.
fn next(at: Vector3, wish: Vector3, speed: f32, dt: f32, loaded: Option<bool>, waited: Duration) -> Step {
    let len = (wish.x * wish.x + wish.y * wish.y + wish.z * wish.z).sqrt();
    let step = (speed * dt).min(MAX_STEP);
    if !(len > 1e-4 && len.is_finite() && step > 0.) {
        return Step::Stay;
    }
    if loaded != Some(true) && waited < WAIT_LONGEST {
        return Step::Wait;
    }
    let k = step / len;
    Step::Go(Vector3::new(at.x + wish.x * k, at.y + wish.y * k, at.z + wish.z * k))
}

/// The smallest turn from `a` to `b`, degrees.
fn turn(a: f32, b: f32) -> f32 {
    ((b - a + 540.).rem_euclid(360.) - 180.).abs()
}

pub fn tick(m: &Mod) {
    let mut s = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if s.on.is_none() && s.held.is_none() {
        s.last = None;
        return;
    }
    let target = match want(m, s.on.is_some()) {
        Want::Unsure => return,
        Want::Nothing => None,
        Want::Body(g) => Some(g),
    };
    if s.held.map(|h| h.body) != target {
        if let Some(h) = s.held {
            if !put_back(m, &h) {
                return;
            }
            s.held = None;
        }
        s.held = target.and_then(|g| take(m, g));
        (s.waiting, s.went_on, s.heading) = (None, false, None);
    }
    let now = Instant::now();
    let dt = s.last.map_or(0., |t| now.duration_since(t).as_secs_f32().min(0.1));
    s.last = Some(now);
    let Some(g) = s.held.map(|h| h.body) else { return };
    // The game's own moves stay off while the body is held, menus open or not.
    let on_foot = game::player_ped(m) == Some(g);
    crate::control_actions::keep(
        m,
        if on_foot { crate::control_actions::STILL_ON_FOOT } else { crate::control_actions::STILL_IN_CAR },
    );
    if crate::console::is_open() || crate::menu::is_open() || crate::nui::captures_game_input() { return; }
    let (Some(at), Some(rot)) = (
        game::coords(m, g),
        m.call(n::GET_FINAL_RENDERED_CAM_ROT, &Args::new().int(2)).map(|r| r.vector()),
    ) else { return };
    let (ahead, right) = axes(rot.x, rot.z);
    let (fwd, side) = asked(|k| m.key_down(k), crate::anim::vk_at);
    let up = axis(m.key_down(vk::SPACE), m.key_down(vk::CTRL));
    let wish = Vector3::new(
        ahead.x * fwd + right.x * side,
        ahead.y * fwd + right.y * side,
        ahead.z * fwd + up,
    );
    let speed = SPEED * if m.key_down(vk::SHIFT) { FAST } else { 1. };
    let asks = wish.x != 0. || wish.y != 0. || wish.z != 0.;
    let loaded = if asks { entity::has_collision_loaded_around_entity(m, g) } else { None };
    if loaded == Some(true) {
        (s.waiting, s.went_on) = (None, false);
    }
    let waited = s.waiting.map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
    match next(at, wish, speed, dt, loaded, waited) {
        Step::Stay => {}
        Step::Wait => {
            s.waiting.get_or_insert(now);
            m.call(n::REQUEST_COLLISION_AT_COORD, &Args::new().vector(at));
        }
        Step::Go(to) => {
            if loaded != Some(true) && !s.went_on {
                s.went_on = true;
                m.log(&format!("noclip: the world around did not read loaded ({loaded:?}) for {} ms; flying on", waited.as_millis()));
            }
            // As a teleport's move: collision asked for there, no speed kept.
            m.call(n::REQUEST_COLLISION_AT_COORD, &Args::new().vector(to));
            world::set_velocity(m, g, Vector3::default());
            let _ = world::set_coords_no_offset(m, g, to);
        }
    }
    let heading = rot.z.to_degrees();
    if s.heading.is_none_or(|h| turn(h, heading) >= TURN) && world::set_heading(m, g, heading).is_some() {
        s.heading = Some(heading);
    }
}

#[cfg(test)]
mod tests {
    use larp_mod_api::Guid;

    use super::{Want, axes, on, pick, release, set};

    #[test]
    fn a_body_let_go_meanwhile_is_put_back_free() {
        let (me, car) = (Guid { low: 1, high: 1 }, Guid { low: 2, high: 1 });
        // Taken while it was hidden: held still, nothing runs into it.
        let mut held = Some(super::Held { body: me, frozen: true, collision: false });
        assert!(!super::free_after(&mut held, car), "another body is not noclip's");
        assert!(held.is_some_and(|h| h.frozen && !h.collision));
        assert!(super::free_after(&mut held, me));
        assert!(held.is_some_and(|h| !h.frozen && h.collision));
        assert!(!super::free_after(&mut None, me));
    }

    #[test]
    fn noclip_holds_only_what_it_is_sure_of() {
        let g = |low| Guid { low, high: 0 };
        let (ped, car, other) = (g(1), g(2), g(3));
        assert_eq!(pick(ped, Some(false), None, None), Want::Body(ped));
        assert_eq!(pick(ped, Some(true), Some(car), Some(Some(ped))), Want::Body(car), "the driver's car");
        assert_eq!(pick(ped, Some(true), Some(car), Some(Some(other))), Want::Nothing, "a passenger");
        assert_eq!(pick(ped, Some(true), Some(car), Some(None)), Want::Nothing, "no driver");
        assert_eq!(pick(ped, None, None, None), Want::Unsure, "in a car or not, unread");
        assert_eq!(pick(ped, Some(true), None, None), Want::Unsure, "the car unread");
        assert_eq!(pick(ped, Some(true), Some(car), None), Want::Unsure, "the driver's seat unread");
    }

    #[test]
    fn noclip_goes_off_with_the_resource_that_turned_it_on() {
        set("staff", true);
        release("other");
        assert!(on(), "another resource ending leaves it on");
        release("staff");
        assert!(!on());
        set("staff", true);
        set("staff", false);
        assert!(!on());
    }

    /// On a French keyboard the key in W's place is Z: it flies forward, and
    /// W (in Z's place) does nothing; the game's walk key and noclip's are one.
    #[test]
    fn the_keys_fly_by_their_place_on_the_keyboard() {
        let french = |scan: u32| match scan { 0x11 => 0x5A, 0x1E => 0x51, 0x1F => 0x53, 0x20 => 0x44, _ => 0 };
        let only = |vk: u32| move |k: u32| k == vk;
        assert_eq!(super::asked(only(0x5A), french), (1., 0.), "Z in W's place: forward");
        assert_eq!(super::asked(only(0x57), french), (0., 0.), "the letter W: nothing");
        assert_eq!(super::asked(only(0x51), french), (0., -1.), "Q in A's place: left");
        assert_eq!(super::asked(only(0x57), |_| 0), (1., 0.), "the letters where nothing tells");
        assert_eq!(super::asked(|k| k == 0x53 || k == 0x44, |_| 0), (-1., 1.));
    }

    #[test]
    fn one_step_never_outruns_the_world() {
        use super::{MAX_STEP, Step, WAIT_LONGEST, next};
        use larp_mod_api::Vector3;
        use std::time::Duration;
        let at = Vector3::new(10., 20., 30.);
        let north = Vector3::new(0., 1., 0.);
        let none = Duration::ZERO;
        assert_eq!(next(at, Vector3::default(), 12., 0.016, Some(true), none), Step::Stay, "nothing asked: no move");
        // A long frame at full speed still goes one short step.
        let Step::Go(to) = next(at, north, 72., 0.1, Some(true), none) else { panic!("moves") };
        assert!((to.distance(at) - MAX_STEP).abs() < 1e-4 && to.y > at.y);
        // Diagonals are no faster than straight on.
        let Step::Go(to) = next(at, Vector3::new(1., 1., 1.), 12., 0.05, Some(true), none) else { panic!("moves") };
        assert!((to.distance(at) - 0.6).abs() < 1e-4);
        // Around us not loaded (or unread): wait for it, up to a while.
        assert_eq!(next(at, north, 12., 0.016, Some(false), none), Step::Wait);
        assert_eq!(next(at, north, 12., 0.016, None, Duration::from_millis(500)), Step::Wait);
        assert!(matches!(next(at, north, 12., 0.016, Some(false), WAIT_LONGEST), Step::Go(_)), "never stuck for good");
        assert_eq!(next(at, Vector3::new(f32::NAN, 0., 0.), 12., 0.016, Some(true), none), Step::Stay);
    }

    #[test]
    fn a_turn_is_the_short_way_round() {
        assert!((super::turn(359.5, 0.2) - 0.7).abs() < 1e-3);
        assert!((super::turn(10., 350.) - 20.).abs() < 1e-3);
        assert!(super::turn(-90., 270.) < 1e-3, "the same heading written two ways");
    }

    #[test]
    fn the_camera_axes_follow_the_game_heading() {
        let (ahead, right) = axes(0., 0.);
        assert!(ahead.x.abs() < 1e-6 && (ahead.y - 1.).abs() < 1e-6, "heading 0 faces north");
        assert!((right.x - 1.).abs() < 1e-6 && right.y.abs() < 1e-6, "with east on the right");
        let (ahead, _) = axes(std::f32::consts::FRAC_PI_2, 0.);
        assert!((ahead.z - 1.).abs() < 1e-6, "looking up flies up");
        let (ahead, _) = axes(0., std::f32::consts::FRAC_PI_2);
        assert!((ahead.x + 1.).abs() < 1e-6, "heading 90 faces west");
    }
}
