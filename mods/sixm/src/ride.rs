// Portions ported from GotTwoApples (https://github.com/TideOPL/GotTwoApples), mp/src/sync/vehicles.rs & crates/gottwoapples-game/src/vehicle/spawn.rs, by TideOPL and contributors, GPL-3.0-or-later.

//! The ride key (H, or pad RB + d-pad right): into a passenger seat of the
//! nearest car that is another player's here.
//!
//! Protects actively-driven remote vehicles against carjacking via
//! `SET_VEHICLE_EXCLUSIVE_DRIVER` (`CVehicleSeatManager::SetExclusiveDriver`)
//! and the `PLAYER` relationship group, widens reach for aircraft, falls back
//! to a direct scripted passenger warp when non-story models or aircraft cannot
//! use native climb-in animations, verifies seating over 4 ticks with driver-seat
//! rescue, and guards against overlapping same-model copies within 2 m.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use larp_mod_api::{Guid, Mod, Vector3, game};
use larp_net::{View, flags};

use crate::{flight, keys, net, objects, puppets, world};

/// How near a ground or water vehicle has to be (m).
pub const REACH_GROUND: f32 = 5.5;
/// How near an aircraft (plane or helicopter) has to be (m; covers large airliners).
pub const REACH_AIRCRAFT: f32 = 12.0;
/// Same-model overlap radius (m) within which a vehicle is treated as an
/// actively-driven remote copy rather than enrolled as a separate local car.
pub const OVERLAP_RADIUS_M: f32 = 2.0;
/// Maximum ticks to verify and retry a scripted passenger warp.
pub const WARP_RETRY_TICKS: u8 = 4;
/// Minimum interval between driver-seat (`-1`) rescue warps.
pub const SEAT0_RESCUE_COOLDOWN: Duration = Duration::from_millis(250);
/// Minimum gap before a second ride press counts as an intentional double-press.
pub const DOUBLE_PRESS_MIN_GAP: Duration = Duration::from_millis(200);
/// Window in which a second ride press escalates native entry to direct warp.
pub const DOUBLE_PRESS_WINDOW: Duration = Duration::from_millis(1_500);
/// How often exclusive-driver protection is re-asserted while a remote driver sits in seat -1.
const EXCL_REASSERT_EVERY: Duration = Duration::from_secs(2);

/// Story protagonist 64-bit model hashes (Lucia and Jason).
pub const PROTAG_LUCIA: u64 = 0x6b13_b6b4_3f95_9856;
pub const PROTAG_JASON: u64 = 0xfbf1_dae4_1545_b75d;

/// How passenger entry should seat the local ped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryMode {
    /// Standard walk-to-door climb-in (`TASK_ENTER_VEHICLE`).
    NativeEnter,
    /// Immediate scripted passenger warp (`CLEAR_PED_TASKS` + `SET_PED_INTO_VEHICLE`).
    DirectWarp,
}

/// Entry reach (m) by vehicle kind: 5.5 m on the ground/water, 12 m for aircraft.
pub const fn reach_for(kind: flight::Kind) -> f32 {
    match kind {
        flight::Kind::Heli | flight::Kind::Plane => REACH_AIRCRAFT,
        flight::Kind::Ground | flight::Kind::Boat => REACH_GROUND,
    }
}

/// Whether `model` is one of the two story protagonists (or unknown `0`).
pub const fn is_story_protagonist(model: u64) -> bool {
    model == 0 || model == PROTAG_LUCIA || model == PROTAG_JASON
}

/// Whether pressing ride again on `car` at `now` is an intentional double-press
/// within `[DOUBLE_PRESS_MIN_GAP, DOUBLE_PRESS_WINDOW]`.
pub fn is_double_press(prev: Option<(Guid, Instant)>, car: Guid, now: Instant) -> bool {
    prev.is_some_and(|(prev_car, at)| {
        if prev_car != car {
            return false;
        }
        let dt = now.saturating_duration_since(at);
        dt >= DOUBLE_PRESS_MIN_GAP && dt <= DOUBLE_PRESS_WINDOW
    })
}

/// Chooses direct passenger warp when either ped uses a non-story model whose
/// native enter clipset can fail, when boarding aircraft, or on a double-press;
/// preserves native climb-in for story-to-story ground/water vehicles on first press.
pub const fn decide_entry_mode(
    local_story: bool,
    driver_story: bool,
    kind: flight::Kind,
    double_press: bool,
) -> EntryMode {
    if !local_story
        || !driver_story
        || matches!(kind, flight::Kind::Heli | flight::Kind::Plane)
        || double_press
    {
        EntryMode::DirectWarp
    } else {
        EntryMode::NativeEnter
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingWarp {
    car: Guid,
    seat: i32,
    driver: Option<Guid>,
    retries_left: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WarpStep {
    Confirmed(i8),
    RescueDriverSeat(i32),
    RetryWarp(i32),
    WaitSettle,
    Cancel,
}

/// One tick of the 4-tick post-warp readback state machine.
fn plan_warp_step(
    pw: &PendingWarp,
    in_veh: Option<Guid>,
    readback: Option<i8>,
    car_exists: bool,
) -> WarpStep {
    if !car_exists || pw.seat < 0 {
        return WarpStep::Cancel;
    }
    if let Some(seat) = readback {
        if seat >= 0 {
            return WarpStep::Confirmed(seat);
        }
        if seat == -1 {
            return WarpStep::RescueDriverSeat(pw.seat);
        }
    }
    if in_veh.is_some_and(|v| v != pw.car) {
        return WarpStep::Cancel;
    }
    if pw.retries_left == 0 {
        return WarpStep::Cancel;
    }
    if in_veh == Some(pw.car) {
        WarpStep::WaitSettle
    } else {
        WarpStep::RetryWarp(pw.seat)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExclAction {
    None,
    Set(Guid),
    Clear(Guid),
    Swap { old: Guid, new: Guid },
}

/// Tracks which vehicle each remote player ped currently holds exclusive-driver
/// protection on, so protection is cleared as soon as the remote driver leaves,
/// switches vehicles, dies, or despawns.
#[derive(Default)]
struct ExclusiveDrivers {
    by_ped: HashMap<Guid, (Guid, Instant)>,
}

impl ExclusiveDrivers {
    fn update(&mut self, ped: Guid, driving_veh: Option<Guid>, now: Instant) -> ExclAction {
        match driving_veh {
            Some(veh) => match self.by_ped.get_mut(&ped) {
                Some((old, at)) if *old == veh => {
                    if now.saturating_duration_since(*at) >= EXCL_REASSERT_EVERY {
                        *at = now;
                        ExclAction::Set(veh)
                    } else {
                        ExclAction::None
                    }
                }
                Some((old, at)) => {
                    let prev = *old;
                    *old = veh;
                    *at = now;
                    ExclAction::Swap {
                        old: prev,
                        new: veh,
                    }
                }
                None => {
                    self.by_ped.insert(ped, (veh, now));
                    ExclAction::Set(veh)
                }
            },
            None => self
                .by_ped
                .remove(&ped)
                .map_or(ExclAction::None, |(old, _)| ExclAction::Clear(old)),
        }
    }

    fn release(&mut self, ped: Guid) -> Option<Guid> {
        self.by_ped.remove(&ped).map(|(veh, _)| veh)
    }

    fn clear_all(&mut self) -> Vec<Guid> {
        let mut out: Vec<Guid> = self.by_ped.drain().map(|(_, (veh, _))| veh).collect();
        out.sort_unstable_by_key(|g| (g.high, g.low));
        out.dedup();
        out
    }

    fn is_protected(&self, veh: Guid) -> bool {
        self.by_ped.values().any(|&(v, _)| v == veh)
    }
}

/// A live remote vehicle candidate for the 2 m overlap and active-driver guards.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RemoteCandidate {
    pub car: Guid,
    pub model: u64,
    pub pos: Vector3,
    pub object_id: Option<u32>,
    pub driver_active: bool,
}

/// Result of checking a local vehicle against actively-driven remote copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemoteMatch {
    None,
    Exact {
        car: Guid,
        object_id: Option<u32>,
    },
    Overlapping {
        remote_car: Guid,
        object_id: Option<u32>,
    },
}

impl RemoteMatch {
    pub(crate) fn is_active(self) -> bool {
        !matches!(self, RemoteMatch::None)
    }

    pub(crate) fn object_id(self) -> Option<u32> {
        match self {
            RemoteMatch::None => None,
            RemoteMatch::Exact { object_id, .. } | RemoteMatch::Overlapping { object_id, .. } => {
                object_id
            }
        }
    }
}

/// Matches `car` against actively-driven remote copies by exact handle first,
/// then by identical `model` within [`OVERLAP_RADIUS_M`] (2 m).
pub(crate) fn match_active_remote(
    car: Guid,
    model: u64,
    pos: Vector3,
    remotes: &[RemoteCandidate],
) -> RemoteMatch {
    if let Some(exact) = remotes.iter().find(|r| r.driver_active && r.car == car) {
        return RemoteMatch::Exact {
            car: exact.car,
            object_id: exact.object_id,
        };
    }
    if model == 0 || !pos.x.is_finite() || !pos.y.is_finite() || !pos.z.is_finite() {
        return RemoteMatch::None;
    }
    remotes
        .iter()
        .filter(|r| {
            r.driver_active
                && r.car != car
                && r.model == model
                && r.pos.x.is_finite()
                && r.pos.y.is_finite()
                && r.pos.z.is_finite()
        })
        .filter_map(|r| {
            let d = pos.distance(r.pos);
            (d.is_finite() && d <= OVERLAP_RADIUS_M).then_some((d, r))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map_or(RemoteMatch::None, |(_, r)| RemoteMatch::Overlapping {
            remote_car: r.car,
            object_id: r.object_id,
        })
}

/// Pure seat-protection helper: when the local player sits in an actively-driven
/// remote copy (or an overlapping same-model vehicle within 2 m), never report
/// driver seat `-1` and preserve the remote shared-object parent if known.
pub(crate) fn clamp_protected_seat(
    matched: RemoteMatch,
    sampled_seat: i8,
    seat_parent: u32,
    remembered_passenger_seat: Option<i8>,
) -> (i8, u32, bool) {
    if !matched.is_active() {
        return (sampled_seat, seat_parent, false);
    }
    let seat = if sampled_seat >= 0 {
        sampled_seat
    } else {
        remembered_passenger_seat.filter(|&s| s >= 0).unwrap_or(0)
    };
    let parent = if seat_parent != 0 {
        seat_parent
    } else {
        matched.object_id().unwrap_or(0)
    };
    (seat, parent, true)
}

#[derive(Default)]
struct RideState {
    pending: Option<PendingWarp>,
    last_press: Option<(Guid, Instant)>,
    last_passenger: Option<(Guid, i8, Instant)>,
    last_rescue: Option<Instant>,
    exclusive: ExclusiveDrivers,
}

static RIDE: LazyLock<Mutex<RideState>> = LazyLock::new(Default::default);

fn ride_state() -> std::sync::MutexGuard<'static, RideState> {
    RIDE.lock().unwrap_or_else(|e| e.into_inner())
}

// Bridge a brief passenger seat-query gap (five 20 Hz snapshots), never a
// vehicle change or a driver guess. Do not refresh the deadline on a miss.
#[derive(Default)]
pub(super) struct SeatMemory(Option<(Guid, Guid, i8, std::time::Instant)>);
impl SeatMemory {
    pub(super) fn sample(
        &mut self,
        ped: Guid,
        car: Guid,
        observed: Option<i8>,
        now: std::time::Instant,
    ) -> Option<i8> {
        if let Some(seat) = observed {
            self.0 = (seat >= 0).then_some((ped, car, seat, now));
            return Some(seat);
        }
        if let Some((p, c, seat, at)) = self.0 {
            if p == ped
                && c == car
                && now.saturating_duration_since(at) <= std::time::Duration::from_millis(250)
            {
                return Some(seat);
            }
        }
        self.0 = None;
        None
    }
}
pub(super) fn may_board<T>(observed: Option<Option<T>>) -> bool {
    matches!(observed, Some(None))
}

/// Keeps `CVehicleSeatManager::SetExclusiveDriver` synced with whether remote
/// player puppet `ped` is actively driving a vehicle copy.
pub(crate) fn sync_driver(m: &Mod, ped: Guid, driving_veh: Option<Guid>) {
    let action = ride_state()
        .exclusive
        .update(ped, driving_veh, Instant::now());
    match action {
        ExclAction::None => {}
        ExclAction::Set(veh) => {
            world::make_liked(m, ped);
            world::set_exclusive_driver(m, veh, ped);
        }
        ExclAction::Clear(old) => {
            if world::exists(m, old) {
                world::clear_exclusive_drivers(m, old);
            }
        }
        ExclAction::Swap { old, new } => {
            if world::exists(m, old) {
                world::clear_exclusive_drivers(m, old);
            }
            world::make_liked(m, ped);
            world::set_exclusive_driver(m, new, ped);
        }
    }
}

/// Clears exclusive-driver protection when a remote driver ped dies or is removed.
pub(crate) fn release_driver(m: &Mod, ped: Guid) {
    if let Some(old) = ride_state().exclusive.release(ped)
        && world::exists(m, old)
    {
        world::clear_exclusive_drivers(m, old);
    }
}

/// Clears in-flight warp state on disconnect (when no `&Mod` is available).
pub(crate) fn clear_pending() {
    let mut s = ride_state();
    s.pending = None;
    s.last_press = None;
    s.last_passenger = None;
    s.last_rescue = None;
}

/// Clears pending warps and releases all tracked exclusive-driver locks.
pub(crate) fn reset(m: &Mod) {
    let vehicles = {
        let mut s = ride_state();
        s.pending = None;
        s.last_press = None;
        s.last_passenger = None;
        s.last_rescue = None;
        s.exclusive.clear_all()
    };
    for veh in vehicles {
        if world::exists(m, veh) {
            world::clear_exclusive_drivers(m, veh);
        }
    }
}

/// Whether any other player is currently driving `veh` (by live driver ped,
/// exclusive-driver tracker, or peer `PlayerState`).
pub(crate) fn is_remotely_driven(m: &Mod, view: &View, veh: Guid, object_id: Option<u32>) -> bool {
    let me = game::player_ped(m);
    if ride_state().exclusive.is_protected(veh) {
        return true;
    }
    if world::ped_in_seat(m, veh, -1).is_some_and(|drv| Some(drv) != me) {
        return true;
    }
    if let Some(oid) = object_id
        && oid != 0
    {
        let remote_driver = view.states.iter().any(|(&pid, (st, _))| {
            Some(pid) != view.id
                && st.flags & flags::IN_VEHICLE != 0
                && (st.flags & flags::DRIVER != 0 || st.seat == -1)
                && st.seat_parent == oid
        });
        if remote_driver {
            return true;
        }
    }
    false
}

fn active_remote_candidates(m: &Mod, view: &View, me: Option<Guid>) -> Vec<RemoteCandidate> {
    let mut out = Vec::new();
    let mut push_unique = |cand: RemoteCandidate| {
        if let Some(existing) = out
            .iter_mut()
            .find(|c: &&mut RemoteCandidate| c.car == cand.car)
        {
            existing.driver_active |= cand.driver_active;
            if existing.object_id.is_none() {
                existing.object_id = cand.object_id;
            }
            if existing.model == 0 {
                existing.model = cand.model;
            }
        } else {
            out.push(cand);
        }
    };

    for (owner_id, car) in puppets::player_vehicles() {
        let Some(pos) = game::coords(m, car) else {
            continue;
        };
        let model = world::model_of(m, car).unwrap_or(0);
        let owner_driving = view.states.get(&owner_id).is_some_and(|(st, _)| {
            st.flags & flags::IN_VEHICLE != 0 && (st.flags & flags::DRIVER != 0 || st.seat == -1)
        });
        let seat_driver = world::ped_in_seat(m, car, -1).is_some_and(|d| Some(d) != me);
        let driver_active =
            owner_driving || seat_driver || ride_state().exclusive.is_protected(car);
        push_unique(RemoteCandidate {
            car,
            model,
            pos,
            object_id: None,
            driver_active,
        });
    }

    for (owner_id, car, model) in objects::vehicles(view) {
        let Some(pos) = game::coords(m, car) else {
            continue;
        };
        let oid = objects::object_id_for_vehicle(car);
        let other_owner = Some(owner_id) != view.id;
        let driver_active = is_remotely_driven(m, view, car, oid)
            || (other_owner && world::ped_in_seat(m, car, -1).is_some_and(|d| Some(d) != me));
        push_unique(RemoteCandidate {
            car,
            model,
            pos,
            object_id: oid,
            driver_active,
        });
    }
    out
}

/// Protects local state reporting when the local player is inside (or overlapping
/// within 2 m of) an actively-driven remote vehicle copy.
pub(crate) fn protect_local_seat(
    m: &Mod,
    view: Option<&View>,
    me: Guid,
    car: Guid,
    model: u64,
    pos: Vector3,
    sampled_seat: i8,
    seat_parent: u32,
) -> (i8, u32, bool) {
    let Some(view) = view else {
        return (sampled_seat, seat_parent, false);
    };
    let remotes = active_remote_candidates(m, view, Some(me));
    let matched = match_active_remote(car, model, pos, &remotes);
    let remembered = ride_state()
        .last_passenger
        .filter(|(c, _, _)| *c == car)
        .map(|(_, s, _)| s);
    clamp_protected_seat(matched, sampled_seat, seat_parent, remembered)
}

/// Direct scripted passenger warp preserving exclusive-driver protection.
/// Never warps into driver seat `-1`.
fn warp_passenger(m: &Mod, me: Guid, car: Guid, seat: i32, driver: Option<Guid>) -> bool {
    if seat < 0 {
        return false;
    }
    if let Some(drv) = driver
        && drv != me
    {
        world::make_liked(m, drv);
        world::set_exclusive_driver(m, car, drv);
    }
    world::end_tasks(m, me);
    world::put_in(m, me, car, seat)
}

fn free_seat(m: &Mod, car: Guid) -> Option<i32> {
    (0..world::passenger_seats(m, car)).find(|&s| world::seat_occupant(m, car, s) == Some(None))
}

/// Rescues `me` out of driver seat `-1` into a free passenger seat on `car`.
fn rescue_from_driver_seat(
    m: &Mod,
    me: Guid,
    car: Guid,
    preferred_seat: Option<i32>,
    driver: Option<Guid>,
) -> Option<i8> {
    let target_seat = preferred_seat
        .filter(|&s| s >= 0 && world::seat_occupant(m, car, s) == Some(None))
        .or_else(|| free_seat(m, car))?;
    warp_passenger(m, me, car, target_seat, driver);
    let after = world::seat_of(m, me, car);
    let recorded = after.filter(|&s| s >= 0).unwrap_or(target_seat as i8);
    ride_state().last_passenger = Some((car, recorded, Instant::now()));
    after
}

fn advance_pending_warp(m: &Mod) {
    let Some(mut pw) = ride_state().pending else {
        return;
    };
    let Some(me) = game::player_ped(m) else {
        ride_state().pending = None;
        return;
    };
    let car_exists = world::exists(m, pw.car);
    let in_veh = world::vehicle_of(m, me);
    let readback = car_exists.then(|| world::seat_of(m, me, pw.car)).flatten();

    match plan_warp_step(&pw, in_veh, readback, car_exists) {
        WarpStep::Confirmed(seat) => {
            let mut s = ride_state();
            s.last_passenger = Some((pw.car, seat, Instant::now()));
            s.pending = None;
        }
        WarpStep::RescueDriverSeat(seat) => {
            let after = rescue_from_driver_seat(m, me, pw.car, Some(seat), pw.driver);
            pw.retries_left = pw.retries_left.saturating_sub(1);
            ride_state().pending = if after.is_some_and(|s| s >= 0) || pw.retries_left == 0 {
                None
            } else {
                Some(pw)
            };
        }
        WarpStep::WaitSettle => {
            pw.retries_left = pw.retries_left.saturating_sub(1);
            ride_state().pending = (pw.retries_left > 0).then_some(pw);
        }
        WarpStep::RetryWarp(seat) => {
            let target = if world::seat_occupant(m, pw.car, seat) == Some(None) {
                seat
            } else {
                free_seat(m, pw.car).unwrap_or(seat)
            };
            pw.seat = target;
            warp_passenger(m, me, pw.car, target, pw.driver);
            let after = world::seat_of(m, me, pw.car);
            pw.retries_left = pw.retries_left.saturating_sub(1);
            let mut s = ride_state();
            if let Some(confirmed) = after.filter(|&seat| seat >= 0) {
                s.last_passenger = Some((pw.car, confirmed, Instant::now()));
                s.pending = None;
            } else {
                s.pending = (pw.retries_left > 0).then_some(pw);
            }
        }
        WarpStep::Cancel => {
            ride_state().pending = None;
        }
    }
}

/// Guards against ever remaining in seat `-1` of an actively-driven remote copy
/// (exact handle or 2 m same-model overlap), rescuing to a free passenger seat.
fn guard_driver_seat(m: &Mod) {
    let Some(view) = net::view() else { return };
    let Some(me) = game::player_ped(m) else {
        return;
    };
    let Some(car) = world::vehicle_of(m, me) else {
        return;
    };
    if world::seat_of(m, me, car) != Some(-1) {
        return;
    }
    let Some(pos) = game::coords(m, car) else {
        return;
    };
    let model = world::model_of(m, car).unwrap_or(0);
    let remotes = active_remote_candidates(m, &view, Some(me));
    let matched = match_active_remote(car, model, pos, &remotes);
    if !matched.is_active() {
        return;
    }
    let now = Instant::now();
    let due = ride_state()
        .last_rescue
        .is_none_or(|at| now.saturating_duration_since(at) >= SEAT0_RESCUE_COOLDOWN);
    if !due {
        return;
    }
    ride_state().last_rescue = Some(now);
    let target_car = match matched {
        RemoteMatch::Exact { car, .. } => car,
        RemoteMatch::Overlapping { remote_car, .. } => remote_car,
        RemoteMatch::None => return,
    };
    let driver = world::ped_in_seat(m, target_car, -1).filter(|&d| d != me);
    let _ = rescue_from_driver_seat(m, me, target_car, None, driver);
}

pub fn tick(m: &Mod) {
    advance_pending_warp(m);
    guard_driver_seat(m);
    if keys::pressed(m, keys::Action::Ride) && !crate::resources::holding_input() {
        match get_in(m) {
            Ok(done) => m.notify(&done, 2000),
            Err(e) => m.notify(&e, 3000),
        }
    }
}

/// The nearest vehicle of another player within its class reach
/// (`REACH_GROUND` 5.5 m, `REACH_AIRCRAFT` 12 m) of `me`.
fn beside(m: &Mod, me: Guid) -> Option<(Guid, flight::Kind)> {
    let view = net::view()?;
    let here = game::coords(m, me)?;
    let mut cars = puppets::vehicles();
    cars.extend(
        objects::vehicles(&view)
            .into_iter()
            .filter(|c| Some(c.0) != view.id)
            .map(|c| c.1),
    );
    cars.sort_unstable_by_key(|g| (g.high, g.low));
    cars.dedup();
    cars.into_iter()
        .filter_map(|g| {
            let at = game::coords(m, g)?;
            let d = at.distance(here);
            let kind = world::model_of(m, g).map_or(flight::Kind::Ground, |mo| flight::kind(m, mo));
            (d.is_finite() && d <= reach_for(kind)).then_some((d, g, kind))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, g, kind)| (g, kind))
}

/// `ride`.
pub fn get_in(m: &Mod) -> Result<String, String> {
    net::view().ok_or("not connected")?;
    let me = game::player_ped(m).ok_or("no player")?;
    if world::vehicle_of(m, me).is_some() {
        return Err("you are in a car already".into());
    }
    let (car, kind) = beside(m, me).ok_or("no other player's car beside you")?;
    let driver = world::ped_in_seat(m, car, -1).filter(|&d| d != me);
    if let Some(drv) = driver {
        world::make_liked(m, drv);
        world::set_exclusive_driver(m, car, drv);
    }
    let Some(seat) = free_seat(m, car) else {
        if driver.is_some() {
            world::end_tasks(m, me);
        }
        return Err("no free seat".into());
    };
    let local_story = is_story_protagonist(world::model_of(m, me).unwrap_or(0));
    let driver_story = driver.map_or(true, |d| {
        is_story_protagonist(world::model_of(m, d).unwrap_or(0))
    });
    let now = Instant::now();
    let double_press = is_double_press(ride_state().last_press, car, now);

    match decide_entry_mode(local_story, driver_story, kind, double_press) {
        EntryMode::DirectWarp => {
            ride_state().last_press = None;
            let ok = warp_passenger(m, me, car, seat, driver);
            let readback = world::seat_of(m, me, car);
            if let Some(confirmed) = readback.filter(|&s| s >= 0) {
                let mut s = ride_state();
                s.last_passenger = Some((car, confirmed, now));
                s.pending = None;
            } else if readback == Some(-1) {
                let after = rescue_from_driver_seat(m, me, car, Some(seat), driver);
                ride_state().pending = if after.is_some_and(|s| s >= 0) {
                    None
                } else {
                    Some(PendingWarp {
                        car,
                        seat,
                        driver,
                        retries_left: WARP_RETRY_TICKS,
                    })
                };
            } else if ok {
                ride_state().pending = Some(PendingWarp {
                    car,
                    seat,
                    driver,
                    retries_left: WARP_RETRY_TICKS,
                });
            }
        }
        EntryMode::NativeEnter => {
            ride_state().last_press = Some((car, now));
            world::board(m, me, car, seat);
        }
    }
    Ok("riding along".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_mod_api::{
        Api, CommandFn, RawPad, RawRow, ScriptStartFn, TickFn, VERSION, natives as n,
    };
    use std::cell::RefCell;
    use std::ffi::{c_char, c_void};

    #[test]
    fn passenger_grace_never_leaks_to_a_driver_another_car_or_a_later_trip() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let p = Guid { low: 1, high: 0 };
        let c = Guid { low: 2, high: 0 };
        let other = Guid { low: 3, high: 0 };
        let mut m = SeatMemory::default();
        assert_eq!(m.sample(p, c, None, now), None);
        assert_eq!(m.sample(p, c, Some(1), now), Some(1));
        assert_eq!(
            m.sample(p, c, None, now + Duration::from_millis(249)),
            Some(1)
        );
        assert_eq!(m.sample(p, c, None, now + Duration::from_millis(251)), None);
        m.sample(p, c, Some(2), now);
        assert_eq!(m.sample(p, other, None, now), None);
        assert_eq!(m.sample(p, c, None, now), None);
        assert_eq!(m.sample(p, c, Some(-1), now), Some(-1));
        assert_eq!(m.sample(p, c, None, now), None);
    }

    #[test]
    fn remote_seat_assignment_never_displaces_an_occupant() {
        assert!(!may_board(Some(Some(42))));
        assert!(!may_board::<i32>(None));
        assert!(may_board::<i32>(Some(None)));
    }

    #[test]
    fn reach_scales_for_ground_boats_and_aircraft() {
        assert_eq!(reach_for(flight::Kind::Ground), 5.5);
        assert_eq!(reach_for(flight::Kind::Boat), 5.5);
        assert_eq!(reach_for(flight::Kind::Heli), 12.0);
        assert_eq!(reach_for(flight::Kind::Plane), 12.0);
    }

    #[test]
    fn entry_mode_uses_direct_warp_for_non_story_aircraft_and_double_press() {
        assert!(is_story_protagonist(0));
        assert!(is_story_protagonist(PROTAG_LUCIA));
        assert!(is_story_protagonist(PROTAG_JASON));
        assert!(!is_story_protagonist(0x9546_0bfd_b390_7738));

        // Story-to-story ground/boat keeps native climb-in on first press.
        assert_eq!(
            decide_entry_mode(true, true, flight::Kind::Ground, false),
            EntryMode::NativeEnter
        );
        assert_eq!(
            decide_entry_mode(true, true, flight::Kind::Boat, false),
            EntryMode::NativeEnter
        );
        // Non-story local or driver, aircraft, or double-press escalates to direct warp.
        assert_eq!(
            decide_entry_mode(false, true, flight::Kind::Ground, false),
            EntryMode::DirectWarp
        );
        assert_eq!(
            decide_entry_mode(true, false, flight::Kind::Ground, false),
            EntryMode::DirectWarp
        );
        assert_eq!(
            decide_entry_mode(true, true, flight::Kind::Plane, false),
            EntryMode::DirectWarp
        );
        assert_eq!(
            decide_entry_mode(true, true, flight::Kind::Heli, false),
            EntryMode::DirectWarp
        );
        assert_eq!(
            decide_entry_mode(true, true, flight::Kind::Ground, true),
            EntryMode::DirectWarp
        );

        // Double-press window rejects < 200 ms bounces and > 1500 ms stale presses.
        let t0 = Instant::now();
        let a = Guid { low: 10, high: 1 };
        let b = Guid { low: 11, high: 1 };
        assert!(!is_double_press(None, a, t0));
        assert!(!is_double_press(
            Some((a, t0)),
            a,
            t0 + Duration::from_millis(199)
        ));
        assert!(is_double_press(
            Some((a, t0)),
            a,
            t0 + Duration::from_millis(200)
        ));
        assert!(is_double_press(
            Some((a, t0)),
            a,
            t0 + Duration::from_millis(1500)
        ));
        assert!(!is_double_press(
            Some((a, t0)),
            a,
            t0 + Duration::from_millis(1501)
        ));
        assert!(!is_double_press(
            Some((a, t0)),
            b,
            t0 + Duration::from_millis(400)
        ));
    }

    #[test]
    fn exclusive_driver_tracker_sets_reasserts_swaps_and_clears() {
        let mut t = ExclusiveDrivers::default();
        let ped = Guid { low: 1, high: 1 };
        let car1 = Guid { low: 10, high: 2 };
        let car2 = Guid { low: 20, high: 2 };
        let t0 = Instant::now();

        assert_eq!(t.update(ped, Some(car1), t0), ExclAction::Set(car1));
        assert!(t.is_protected(car1));
        assert_eq!(
            t.update(ped, Some(car1), t0 + Duration::from_secs(1)),
            ExclAction::None
        );
        assert_eq!(
            t.update(ped, Some(car1), t0 + EXCL_REASSERT_EVERY),
            ExclAction::Set(car1)
        );
        assert_eq!(
            t.update(ped, Some(car2), t0 + Duration::from_secs(3)),
            ExclAction::Swap {
                old: car1,
                new: car2
            }
        );
        assert!(!t.is_protected(car1));
        assert!(t.is_protected(car2));
        assert_eq!(
            t.update(ped, None, t0 + Duration::from_secs(4)),
            ExclAction::Clear(car2)
        );
        assert!(!t.is_protected(car2));
        assert_eq!(
            t.update(ped, None, t0 + Duration::from_secs(5)),
            ExclAction::None
        );

        assert_eq!(
            t.update(ped, Some(car1), t0 + Duration::from_secs(6)),
            ExclAction::Set(car1)
        );
        assert_eq!(t.release(ped), Some(car1));
        assert_eq!(t.release(ped), None);

        let ped2 = Guid { low: 2, high: 1 };
        t.update(ped, Some(car1), t0);
        t.update(ped2, Some(car2), t0);
        let cleared = t.clear_all();
        assert_eq!(cleared.len(), 2);
        assert!(!t.is_protected(car1) && !t.is_protected(car2));
    }

    #[test]
    fn pending_warp_readback_confirms_retries_four_ticks_and_rescues_driver_seat() {
        let car = Guid { low: 5, high: 1 };
        let other = Guid { low: 6, high: 1 };
        let pw = PendingWarp {
            car,
            seat: 0,
            driver: None,
            retries_left: WARP_RETRY_TICKS,
        };

        // Confirmed passenger seat.
        assert_eq!(
            plan_warp_step(&pw, Some(car), Some(0), true),
            WarpStep::Confirmed(0)
        );
        assert_eq!(
            plan_warp_step(&pw, Some(car), Some(3), true),
            WarpStep::Confirmed(3)
        );
        // Accidental driver seat (-1) triggers immediate rescue to passenger seat.
        assert_eq!(
            plan_warp_step(&pw, Some(car), Some(-1), true),
            WarpStep::RescueDriverSeat(0)
        );
        // Inside target vehicle while seat readback settles: wait, do not re-clear tasks.
        assert_eq!(
            plan_warp_step(&pw, Some(car), None, true),
            WarpStep::WaitSettle
        );
        // Still outside car with retries left: retry warp.
        assert_eq!(
            plan_warp_step(&pw, None, None, true),
            WarpStep::RetryWarp(0)
        );
        // Entered another car or target gone or retries exhausted: cancel.
        assert_eq!(
            plan_warp_step(&pw, Some(other), None, true),
            WarpStep::Cancel
        );
        assert_eq!(plan_warp_step(&pw, None, None, false), WarpStep::Cancel);
        let exhausted = PendingWarp {
            retries_left: 0,
            ..pw
        };
        assert_eq!(
            plan_warp_step(&exhausted, None, None, true),
            WarpStep::Cancel
        );
        assert_eq!(
            plan_warp_step(&exhausted, Some(car), None, true),
            WarpStep::Cancel
        );
    }

    #[test]
    fn overlap_guard_matches_exact_or_same_model_within_two_meters_only_while_driven() {
        let remote_car = Guid { low: 100, high: 1 };
        let local_car = Guid { low: 200, high: 1 };
        let parked_remote = Guid { low: 300, high: 1 };
        let model = 0x65a4_6d35_b8a9_cfad;
        let other_model = 0x1111_2222_3333_4444;

        let remotes = [
            RemoteCandidate {
                car: remote_car,
                model,
                pos: Vector3::new(10.0, 20.0, 5.0),
                object_id: Some(77),
                driver_active: true,
            },
            RemoteCandidate {
                car: parked_remote,
                model,
                pos: Vector3::new(50.0, 50.0, 5.0),
                object_id: Some(88),
                driver_active: false,
            },
        ];

        // Exact handle match on actively-driven remote copy.
        assert_eq!(
            match_active_remote(remote_car, model, Vector3::new(999.0, 0.0, 0.0), &remotes),
            RemoteMatch::Exact {
                car: remote_car,
                object_id: Some(77)
            }
        );
        // Same model within 2.0 m of actively-driven remote copy.
        assert_eq!(
            match_active_remote(local_car, model, Vector3::new(11.9, 20.0, 5.0), &remotes),
            RemoteMatch::Overlapping {
                remote_car,
                object_id: Some(77)
            }
        );
        // Same model beyond 2.0 m is a separate local car and allowed normally.
        assert_eq!(
            match_active_remote(local_car, model, Vector3::new(12.1, 20.0, 5.0), &remotes),
            RemoteMatch::None
        );
        // Different model even at 0.5 m is not matched.
        assert_eq!(
            match_active_remote(
                local_car,
                other_model,
                Vector3::new(10.5, 20.0, 5.0),
                &remotes
            ),
            RemoteMatch::None
        );
        // Empty/parked remote copy (driver_active = false) is never blocked, even at 0 m.
        assert_eq!(
            match_active_remote(
                parked_remote,
                model,
                Vector3::new(50.0, 50.0, 5.0),
                &remotes
            ),
            RemoteMatch::None
        );
        assert_eq!(
            match_active_remote(local_car, model, Vector3::new(50.2, 50.0, 5.0), &remotes),
            RemoteMatch::None
        );
        // Non-finite coords never spuriously match.
        assert_eq!(
            match_active_remote(
                local_car,
                model,
                Vector3::new(f32::NAN, 20.0, 5.0),
                &remotes
            ),
            RemoteMatch::None
        );
    }

    #[test]
    fn clamp_protected_seat_never_reports_driver_on_active_remote_copy() {
        let m_exact = RemoteMatch::Exact {
            car: Guid { low: 1, high: 1 },
            object_id: Some(42),
        };
        let m_overlap = RemoteMatch::Overlapping {
            remote_car: Guid { low: 1, high: 1 },
            object_id: Some(42),
        };
        assert_eq!(
            clamp_protected_seat(RemoteMatch::None, -1, 0, None),
            (-1, 0, false)
        );
        assert_eq!(clamp_protected_seat(m_exact, -1, 0, None), (0, 42, true));
        assert_eq!(clamp_protected_seat(m_exact, -1, 0, Some(2)), (2, 42, true));
        assert_eq!(clamp_protected_seat(m_overlap, -1, 99, None), (0, 99, true));
        assert_eq!(clamp_protected_seat(m_exact, 1, 0, None), (1, 42, true));
    }

    // ---- mock-host native call tests ----
    struct MockHost {
        passengers: Option<i32>,
        model_seats: Option<i32>,
        occupants: HashMap<i32, Guid>,
        clear_excl_supported: bool,
        calls: Vec<(u64, Vec<u64>)>,
    }
    impl Default for MockHost {
        fn default() -> Self {
            Self {
                passengers: Some(15),
                model_seats: Some(16),
                occupants: HashMap::new(),
                clear_excl_supported: true,
                calls: Vec::new(),
            }
        }
    }
    thread_local! { static MOCK: RefCell<MockHost> = RefCell::new(MockHost::default()); }

    extern "C" fn mock_invoke(hash: u64, args: *const u64, count: u32, out: *mut u64) -> bool {
        MOCK.with_borrow_mut(|h| {
            let slice = unsafe { std::slice::from_raw_parts(args, count as usize) };
            h.calls.push((hash, slice.to_vec()));
            unsafe {
                std::ptr::write_bytes(out, 0, 4);
            }
            match hash {
                n::DOES_ENTITY_EXIST => unsafe {
                    out.write(1);
                },
                n::IS_ENTITY_DEAD | n::IS_PED_RAGDOLL => unsafe {
                    out.write(0);
                },
                n::GET_ENTITY_MODEL => unsafe {
                    out.write(0x1234_5678_9abc_def0);
                },
                n::GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS => {
                    let Some(p) = h.passengers else { return false };
                    unsafe {
                        out.write(p as u64);
                    }
                }
                n::GET_VEHICLE_MODEL_NUMBER_OF_SEATS => {
                    let Some(s) = h.model_seats else { return false };
                    unsafe {
                        out.write(s as u64);
                    }
                }
                n::GET_PED_IN_VEHICLE_SEAT => {
                    let seat = slice[2] as i32;
                    if let Some(&ped) = h.occupants.get(&seat) {
                        unsafe {
                            out.write(ped.low);
                            out.add(1).write(ped.high);
                        }
                    }
                }
                n::SET_PED_INTO_VEHICLE => {
                    let ped = Guid {
                        low: slice[0],
                        high: slice[1],
                    };
                    let seat = slice[4] as i32;
                    h.occupants.retain(|_, p| *p != ped);
                    h.occupants.insert(seat, ped);
                }
                n::CLEAR_VEHICLE_EXCLUSIVE_DRIVERS => {
                    return h.clear_excl_supported;
                }
                n::SET_VEHICLE_EXCLUSIVE_DRIVER
                | n::SET_PED_RELATIONSHIP_GROUP_HASH
                | n::SET_PED_CONFIG_FLAG
                | n::CLEAR_PED_TASKS => {}
                _ => return false,
            }
            true
        })
    }

    macro_rules! unused_cb {
        ($name:ident($($arg:ident: $ty:ty),*) -> $result:ty) => {
            extern "C" fn $name($($arg: $ty),*) -> $result { unreachable!("unexpected host callback") }
        };
    }
    unused_cb!(m_log(_m: *const c_char, _t: *const c_char) -> ());
    unused_cb!(m_reg(_t: TickFn, _u: *mut c_void) -> ());
    unused_cb!(m_key(_k: u32) -> bool);
    unused_cb!(m_native(_h: u64) -> bool);
    unused_cb!(m_ticks() -> u64);
    unused_cb!(m_cmd(_n: *const c_char, _c: CommandFn, _u: *mut c_void) -> ());
    unused_cb!(m_reply(_t: *const c_char) -> ());
    unused_cb!(m_panel(_s: u32, _c: u16, _r: *const RawRow, _n: u32) -> bool);
    unused_cb!(m_hide(_s: u32) -> ());
    unused_cb!(m_notify(_t: *const c_char, _ms: u32) -> ());
    unused_cb!(m_toggle(_on: bool) -> ());
    unused_cb!(m_pad(_o: *mut RawPad) -> bool);
    unused_cb!(m_data() -> *const c_char);
    unused_cb!(m_secs() -> f64);
    unused_cb!(m_script(_f: ScriptStartFn, _u: *mut c_void) -> ());
    unused_cb!(m_typed(_o: *mut u32, _m: u32) -> u32);
    static MOCK_API: Api = Api {
        size: std::mem::size_of::<Api>() as u32,
        version: VERSION,
        log: m_log,
        on_tick: m_reg,
        invoke: mock_invoke,
        key_pressed: m_key,
        key_down: m_key,
        native_exists: m_native,
        tick_count: m_ticks,
        on_command: m_cmd,
        reply: m_reply,
        show_panel: m_panel,
        hide_panel: m_hide,
        notify: m_notify,
        capture_input: m_toggle,
        pad: m_pad,
        pad_pressed: m_key,
        data_dir: m_data,
        on_unload: m_reg,
        seconds: m_secs,
        on_script_start: m_script,
        bare_content: m_toggle,
        want_text: m_toggle,
        typed: m_typed,
    };

    #[test]
    fn warp_and_anti_carjack_preserve_exclusive_driver_and_support_sixteen_seats() {
        let m = Mod::new(&MOCK_API, "ride-test").unwrap();
        let me = Guid { low: 10, high: 1 };
        let friend = Guid { low: 20, high: 1 };
        let bus = Guid { low: 30, high: 2 };

        // 16-seat vehicle (15 passenger seats, indices 0..15): seats 0..14 occupied -> picks seat 14.
        MOCK.with_borrow_mut(|h| {
            *h = MockHost::default();
            h.occupants.insert(-1, friend);
            for s in 0..14 {
                h.occupants.insert(
                    s,
                    Guid {
                        low: 100 + s as u64,
                        high: 1,
                    },
                );
            }
        });
        assert_eq!(world::passenger_seats(&m, bus), 15);
        assert_eq!(free_seat(&m, bus), Some(14));

        // Warp passenger refuses driver seat -1 outright.
        assert!(!warp_passenger(&m, me, bus, -1, Some(friend)));

        // Valid passenger warp sets PLAYER rel group, sets exclusive driver, clears tasks,
        // warps into seat 14, and NEVER clears exclusive drivers.
        MOCK.with_borrow_mut(|h| h.calls.clear());
        assert!(warp_passenger(&m, me, bus, 14, Some(friend)));
        assert_eq!(world::seat_of(&m, me, bus), Some(14));
        MOCK.with_borrow(|h| {
            assert!(h.calls.iter().any(|(hash, args)| {
                *hash == n::SET_PED_RELATIONSHIP_GROUP_HASH
                    && args[2] as u32 == world::REL_GROUP_PLAYER
            }));
            assert!(h.calls.iter().any(|(hash, args)| {
                *hash == n::SET_VEHICLE_EXCLUSIVE_DRIVER && args[2] == friend.low && args[4] == 0
            }));
            assert!(h.calls.iter().any(|(hash, _)| *hash == n::CLEAR_PED_TASKS));
            assert!(
                h.calls.iter().any(|(hash, args)| {
                    *hash == n::SET_PED_INTO_VEHICLE && args[4] as i32 == 14
                })
            );
            assert!(
                !h.calls
                    .iter()
                    .any(|(hash, _)| *hash == n::CLEAR_VEHICLE_EXCLUSIVE_DRIVERS)
            );
        });

        // Seat-0 (driver-seat) rescue moves local ped out of -1 into a free passenger seat.
        MOCK.with_borrow_mut(|h| {
            h.occupants.clear();
            h.occupants.insert(-1, me);
        });
        assert_eq!(
            rescue_from_driver_seat(&m, me, bus, None, Some(friend)),
            Some(0)
        );
        assert_eq!(world::seat_of(&m, me, bus), Some(0));

        // Clear exclusive drivers falls back to slot 0/1 null writes if direct clear fails.
        MOCK.with_borrow_mut(|h| {
            h.clear_excl_supported = false;
            h.calls.clear();
        });
        assert!(world::clear_exclusive_drivers(&m, bus));
        MOCK.with_borrow(|h| {
            let slot_clears = h
                .calls
                .iter()
                .filter(|(hash, args)| {
                    *hash == n::SET_VEHICLE_EXCLUSIVE_DRIVER && args[2] == 0 && args[3] == 0
                })
                .count();
            assert_eq!(slot_clears, 2);
        });

        // Model-info fallback when GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS fails.
        MOCK.with_borrow_mut(|h| {
            h.passengers = None;
            h.model_seats = Some(8);
        });
        assert_eq!(
            world::total_seats(&m, bus),
            (8, world::SeatCountSource::ModelInfo)
        );
        assert_eq!(world::passenger_seats(&m, bus), 7);
    }
}
