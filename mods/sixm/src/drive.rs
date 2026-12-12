//! The driver's own inputs, so a copy of their car turns its wheels as they
//! do (even standing still) instead of as guessed from its path.
//!
//! Portions ported from GotTwoApples (https://github.com/TideOPL/GotTwoApples),
//! crates/gottwoapples-game/src/vehicle/{read,apply}.rs & docs/research/carinput/NOTES.md,
//! by TideOPL, GPL-3.0-or-later.
//!
//! Newer builds read the four resolved controls (`steering`, `throttle`,
//! `brake`, `handbrake`) from a Road/Bike vehicle's control-input component
//! ([`crate::carinput`]) and send them in [`PlayerState::driver_inputs`],
//! writing all four back on remote Road/Bike copies every frame with
//! `CI_FORCED` (`0x20000`) instead of `SET_VEHICLE_STEER_BIAS`.
//!
//! Legacy steering + handbrake are still packed into `PlayerState::aim[1]`
//! alongside damage (`crate::damage` has the other two) so old and new builds
//! still drive together, and as the fallback for aircraft, boats, and builds
//! where the control-input offsets are unavailable.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use larp_mod_api::{Args, Guid, Mod, natives as n, pad, vk};
use larp_net::{DriverInputs, PlayerState, flags};

const SENT: u32 = 1;
const HANDBRAKE: u32 = 1 << 9;
/// The front wheels' most (radians) standing still.
const LOCK: f32 = 0.6;
/// A stick this near the middle is let go.
const DEAD: f32 = 0.12;

fn pack(steer: f32, handbrake: bool) -> f32 {
    let steer = (steer.clamp(-1.0, 1.0) * 127.0).round() as i32 + 128;
    (SENT | (steer as u32) << 1 | if handbrake { HANDBRAKE } else { 0 }) as f32
}

/// (steering, -1 left to 1 right, handbrake) from a state that has them.
/// Prefers real [`PlayerState::driver_inputs`] when present (unaffected by
/// drive-by aiming), falling back to legacy `aim[1]`.
pub fn unpack(s: &PlayerState) -> Option<(f32, bool)> {
    if let Some(d) = s.driver_inputs {
        let steer = if d.steer.is_finite() { (-d.steer).clamp(-1.0, 1.0) } else { 0.0 };
        return Some((steer, d.handbrake));
    }
    let v = s.aim[1];
    let aiming = s.flags & (flags::AIMING | flags::SHOOTING) != 0;
    if aiming || v.fract() != 0.0 || !(1.0..1024.0).contains(&v) || v as u32 & SENT == 0 {
        return None;
    }
    let v = v as u32;
    let steer = ((v >> 1 & 0xFF) as i32 - 128) as f32 / 127.0;
    Some((steer.clamp(-1.0, 1.0), v & HANDBRAKE != 0))
}

/// Whether the driver is actively braking (handbrake, or service brake > 0.5
/// when [`PlayerState::driver_inputs`] is present). Returns `None` when the
/// state carries no driver input.
pub fn braking(s: &PlayerState) -> Option<bool> {
    if let Some(d) = s.driver_inputs {
        let brake = if d.brake.is_finite() { d.brake } else { 0.0 };
        return Some(d.handbrake || brake > 0.5);
    }
    unpack(s).map(|(_, handbrake)| handbrake)
}

/// Reads real driver controls from our Road/Bike vehicle's control component;
/// returns `None` for aircraft, boats, non-road classes, or unsupported builds.
pub fn read_inputs(m: &Mod, veh: Guid, model: u64) -> Option<DriverInputs> {
    if crate::flight::flies(m, model) || crate::flight::floats(m, model) {
        return None;
    }
    crate::carinput::read_inputs(veh)
}

/// Interpolates continuous `steer`, `throttle`, and `brake` between two
/// sampled states; `handbrake` comes from the nearer sample.
pub fn blend(a: Option<DriverInputs>, b: Option<DriverInputs>, k: f32) -> Option<DriverInputs> {
    match (a, b) {
        (Some(a), Some(b)) => {
            let t = if k.is_finite() { k.clamp(0.0, 1.0) } else { 0.0 };
            let lerp = |x: f32, y: f32| x + (y - x) * t;
            Some(DriverInputs {
                steer: lerp(a.steer, b.steer).clamp(-1.0, 1.0),
                throttle: lerp(a.throttle, b.throttle).clamp(-1.0, 1.0),
                brake: lerp(a.brake, b.brake).clamp(0.0, 1.0),
                handbrake: if t < 0.5 { a.handbrake } else { b.handbrake },
            })
        }
        (Some(a), None) if k < 0.5 => Some(a),
        (None, Some(b)) if k >= 0.5 => Some(b),
        _ => None,
    }
}

/// What we are pressing, for our car's state while we drive it.
pub fn read(m: &Mod) -> f32 {
    // Host pad/key snapshots retain physical keys during UI capture so the menus
    // can use them; those inputs are not delivered to the driving game.
    if !crate::controller::foreground() || crate::resources::holding_input() || crate::console::is_open()
        || crate::menu::is_open() || crate::nui::captures_game_input() { return 0.0; }
    let frame=m.pad();
    let stick = frame.map_or(0.0, |p| p.left_x);
    let keys = f32::from(u8::from(m.key_down(vk::key('D')))) - f32::from(u8::from(m.key_down(vk::key('A'))));
    let steer = if keys != 0.0 { keys } else if stick.abs() > DEAD { stick } else { 0.0 };
    pack(steer, m.key_down(vk::SPACE) || frame.is_some_and(|p|p.buttons & pad::RIGHT_SHOULDER != 0))
}

/// The front wheels' angle (radians, left positive) for `steer` at `speed`:
/// the game turns them less the faster the car goes.
pub fn angle(steer: f32, speed: f32) -> f32 {
    -steer * LOCK / (1.0 + speed.abs() / 20.0)
}

/// Last *successfully dispatched* command per replica. None input can only undo
/// a SixM-applied hold: it is not a new drive command and must not affect an unknown car.
static BRAKES: Mutex<Option<HashMap<Guid,bool>>> = Mutex::new(None);

fn brake_change(last:Option<bool>, desired:Option<bool>) -> Option<bool> {
    match desired {
        Some(next) if last!=Some(next)=>Some(next),
        None if last==Some(true)=>Some(false),
        _=>None
    }
}
fn sync_brake(last:&mut HashMap<Guid,bool>, car:Guid, desired:Option<bool>, write:impl FnOnce(bool)->bool) {
    if let Some(next)=brake_change(last.get(&car).copied(),desired) {
        if write(next) {last.insert(car,next);}
    }
}
pub fn apply_brake(m:&Mod, car:Guid, requested:Option<bool>) {
    let mut guard=BRAKES.lock().unwrap_or_else(PoisonError::into_inner);
    sync_brake(guard.get_or_insert_with(HashMap::new),car,requested,|on|
        m.call(n::SET_VEHICLE_HANDBRAKE,&Args::new().guid(car).bool(on)).is_some());
}
fn release_brake(last: &mut HashMap<Guid, bool>, car: Guid, write: impl FnOnce(bool) -> bool) {
    sync_brake(last, car, None, write);
    last.remove(&car);
}
/// Drops the cached handbrake edge without writing to the engine.
pub fn forget_brake(car:Guid) {
    if let Some(b)=BRAKES.lock().unwrap_or_else(PoisonError::into_inner).as_mut(){b.remove(&car);}
}

fn dispatch_controls(
    road_model: bool,
    s: &PlayerState,
    guessed: f32,
    apply_component: impl FnOnce(DriverInputs) -> bool,
    release_component: impl FnOnce(bool),
    apply_legacy_brake: impl FnOnce(Option<bool>),
) -> Option<f32> {
    if road_model && let Some(inputs) = s.driver_inputs && apply_component(inputs) {
        // Release any legacy native handbrake SixM previously engaged on this car
        // before handing full control to the control component.
        apply_legacy_brake(None);
        return None;
    }
    let leave_parked = s.flags & flags::ENGINE == 0 && s.speed <= 1.0;
    release_component(leave_parked);

    // Fallback: steer bias + edge-tracked handbrake (real handbrake bit only).
    Some(match unpack(s) {
        Some((steer, handbrake)) => {
            apply_legacy_brake(Some(handbrake));
            angle(steer, s.speed)
        }
        None => {
            apply_legacy_brake(None);
            guessed
        }
    })
}

/// Applies driver controls to a remote vehicle copy.
///
/// Uses the vehicle's control-input component (`CI_FORCED`) on Road/Bike
/// copies when the sender sent [`PlayerState::driver_inputs`]; falls back to
/// SixM's `SET_VEHICLE_STEER_BIAS` + `SET_VEHICLE_HANDBRAKE` path otherwise
/// (and always for aircraft and boats), releasing any stale `carinput` hold.
pub fn apply_controls(m: &Mod, veh: Guid, s: &PlayerState, guessed: f32, heading_dead_band: f32) {
    let road_model = !crate::flight::flies(m, s.vehicle) && !crate::flight::floats(m, s.vehicle);
    let Some(angle) = dispatch_controls(
        road_model,
        s,
        guessed,
        |inputs| crate::carinput::apply(m, veh, inputs),
        |leave_parked| crate::carinput::release(veh, leave_parked, false),
        |requested| apply_brake(m, veh, requested),
    ) else {
        return;
    };
    // A small heading error is left to the wheels: a car that is moving is
    // turned by its steering, and only a larger one by writing its rotation.
    let moving_fast = s.speed > 3.0;
    let off = crate::world::heading(m, veh).map_or(0.0, |h| ((s.heading - h + 540.0) % 360.0) - 180.0);
    let angle = if moving_fast && off.abs() <= heading_dead_band {
        (angle + off.to_radians() * 0.5).clamp(-0.6, 0.6)
    } else {
        angle
    };
    crate::world::steer(m, veh, angle);
}

/// Stops driving `car` as a remote copy: releases any legacy native handbrake
/// SixM previously engaged before forgetting its cache entry, and if `carinput`
/// was active on `car`, writes neutral inputs once (with bounded game-thread
/// retries on transient failure) so stale controls do not remain latched.
pub fn release(m: &Mod, car: Guid, leave_parked: bool) {
    {
        let mut guard = BRAKES.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(last) = guard.as_mut() {
            release_brake(last, car, |on| {
                m.call(n::SET_VEHICLE_HANDBRAKE, &Args::new().guid(car).bool(on)).is_some()
            });
        }
    }
    crate::carinput::release(car, leave_parked, true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_is_not_a_command_and_failed_edges_retry() {
        let car=Guid{low:2,high:5};let mut cache=HashMap::new();
        sync_brake(&mut cache,car,None,|_|panic!("unknown must not affect untracked cars"));
        sync_brake(&mut cache,car,Some(false),|on|{assert!(!on);true});
        sync_brake(&mut cache,car,Some(false),|_|panic!("duplicate successful off"));
        sync_brake(&mut cache,car,Some(true),|on|{assert!(on);false});
        assert_eq!(cache.get(&car),Some(&false));
        sync_brake(&mut cache,car,Some(true),|on|{assert!(on);true});
        sync_brake(&mut cache,car,None,|on|{assert!(!on);false});
        assert_eq!(cache.get(&car),Some(&true));
        sync_brake(&mut cache,car,None,|on|{assert!(!on);true});
        sync_brake(&mut cache,car,None,|_|panic!("unknown must not keep overriding local controls"));
    }
    #[test]
    fn inputs_ride_in_a_cars_state() {
        for (steer, hand) in [(0.0, false), (1.0, true), (-1.0, false)] {
            let s = PlayerState { aim: [1.0, pack(steer, hand), 65536.0], ..PlayerState::default() };
            assert_eq!(unpack(&s), Some((steer, hand)));
        }
        // A game that sends none, or a place aimed at.
        assert_eq!(unpack(&PlayerState::default()), None);
        let s = PlayerState { aim: [1.0, pack(0.5, false), 3.0], flags: flags::AIMING, ..PlayerState::default() };
        assert_eq!(unpack(&s), None);
    }

    #[test]
    fn real_driver_inputs_do_not_collide_with_aiming_and_blend_cleanly() {
        // Real inputs survive AIMING/SHOOTING and convert native left-positive steer.
        let s = PlayerState {
            aim: [10.0, 20.0, 30.0],
            flags: flags::AIMING | flags::SHOOTING | flags::IN_VEHICLE | flags::DRIVER,
            driver_inputs: Some(DriverInputs { steer: 0.5, throttle: 0.8, brake: 0.0, handbrake: true }),
            ..PlayerState::default()
        };
        assert_eq!(unpack(&s), Some((-0.5, true)));

        // Service brake > 0.5 reports braking() without setting the handbrake bit.
        let service_braking = PlayerState {
            driver_inputs: Some(DriverInputs { steer: 0.0, throttle: 0.0, brake: 0.8, handbrake: false }),
            ..PlayerState::default()
        };
        assert_eq!(unpack(&service_braking), Some((0.0, false)));
        assert_eq!(braking(&service_braking), Some(true));
        let light_brake = PlayerState {
            driver_inputs: Some(DriverInputs { steer: 0.0, throttle: 0.0, brake: 0.5, handbrake: false }),
            ..PlayerState::default()
        };
        assert_eq!(braking(&light_brake), Some(false));
        assert_eq!(braking(&PlayerState::default()), None);
        let legacy_hb = PlayerState { aim: [0.0, pack(0.0, true), 0.0], ..PlayerState::default() };
        assert_eq!(braking(&legacy_hb), Some(true));

        // Blend interpolates continuous channels and takes handbrake from nearer sample.
        let a = DriverInputs { steer: -1.0, throttle: 0.0, brake: 0.25, handbrake: false };
        let b = DriverInputs { steer: 1.0, throttle: 1.0, brake: 0.75, handbrake: true };
        assert_eq!(
            blend(Some(a), Some(b), 0.25),
            Some(DriverInputs { steer: -0.5, throttle: 0.25, brake: 0.375, handbrake: false }),
        );
        assert_eq!(
            blend(Some(a), Some(b), 0.75),
            Some(DriverInputs { steer: 0.5, throttle: 0.75, brake: 0.625, handbrake: true }),
        );
        // Extrapolation past 1.0 clamps instead of overshooting.
        assert_eq!(blend(Some(a), Some(b), 2.0), Some(b));
        assert_eq!(blend(Some(a), None, 0.2), Some(a));
        assert_eq!(blend(Some(a), None, 0.8), None);
        assert_eq!(blend(None, Some(b), 0.8), Some(b));
    }

    #[test]
    fn service_brake_only_fallback_does_not_engage_handbrake() {
        let car = Guid { low: 7, high: 11 };
        let mut cache = HashMap::new();
        let s = PlayerState {
            speed: 10.0,
            flags: flags::ENGINE,
            driver_inputs: Some(DriverInputs { steer: 0.5, throttle: 0.0, brake: 0.9, handbrake: false }),
            ..PlayerState::default()
        };
        assert_eq!(braking(&s), Some(true));

        // Fallback on an ordinary stop must pass handbrake=false, never true.
        let mut writes = Vec::new();
        let mut released = None;
        let out = dispatch_controls(
            true,
            &s,
            0.0,
            |_| false,
            |parked| released = Some(parked),
            |req| sync_brake(&mut cache, car, req, |on| { writes.push(on); true }),
        );
        assert_eq!(out, Some(angle(-0.5, 10.0)));
        assert_eq!(released, Some(false));
        assert_eq!(writes, vec![false]);
        assert_eq!(cache.get(&car), Some(&false));

        // If a prior frame engaged the handbrake, service-brake-only fallback releases it.
        cache.insert(car, true);
        writes.clear();
        let out = dispatch_controls(
            false,
            &s,
            0.0,
            |_| panic!("non-road fallback must not invoke component writer"),
            |_| {},
            |req| sync_brake(&mut cache, car, req, |on| { writes.push(on); true }),
        );
        assert_eq!(out, Some(angle(-0.5, 10.0)));
        assert_eq!(writes, vec![false]);
        assert_eq!(cache.get(&car), Some(&false));
    }

    #[test]
    fn legacy_to_component_handoff_releases_applied_handbrake() {
        let car = Guid { low: 9, high: 13 };
        let mut cache = HashMap::new();

        // 1. Legacy path engages the native handbrake on `car`.
        let legacy = PlayerState {
            speed: 4.0,
            flags: flags::ENGINE,
            aim: [0.0, pack(0.25, true), 0.0],
            ..PlayerState::default()
        };
        let mut writes = Vec::new();
        let out = dispatch_controls(
            true,
            &legacy,
            0.0,
            |_| panic!("legacy state has no driver_inputs"),
            |_| {},
            |req| sync_brake(&mut cache, car, req, |on| { writes.push(on); true }),
        );
        assert!(out.is_some());
        assert_eq!(writes, vec![true]);
        assert_eq!(cache.get(&car), Some(&true));

        // 2. First component write attempts to release the legacy handbrake; a failed
        //    native write retains the record so the next tick retries.
        let modern = PlayerState {
            speed: 6.0,
            flags: flags::ENGINE,
            driver_inputs: Some(DriverInputs { steer: 0.2, throttle: 0.7, brake: 0.0, handbrake: false }),
            ..PlayerState::default()
        };
        writes.clear();
        let out = dispatch_controls(
            true,
            &modern,
            0.0,
            |_| true,
            |_| panic!("component handled frame"),
            |req| sync_brake(&mut cache, car, req, |on| { writes.push(on); false }),
        );
        assert_eq!(out, None);
        assert_eq!(writes, vec![false]);
        assert_eq!(cache.get(&car), Some(&true));

        // 3. Next component write retries and clears the legacy native handbrake.
        writes.clear();
        let out = dispatch_controls(
            true,
            &modern,
            0.0,
            |_| true,
            |_| panic!("component handled frame"),
            |req| sync_brake(&mut cache, car, req, |on| { writes.push(on); true }),
        );
        assert_eq!(out, None);
        assert_eq!(writes, vec![false]);
        assert_eq!(cache.get(&car), Some(&false));

        // 4. Subsequent component frames issue no further legacy handbrake calls.
        let out = dispatch_controls(
            true,
            &modern,
            0.0,
            |_| true,
            |_| panic!("component handled frame"),
            |req| sync_brake(&mut cache, car, req, |_| panic!("already released")),
        );
        assert_eq!(out, None);

        // An untracked car going straight to component never touches the legacy native.
        let fresh = Guid { low: 10, high: 14 };
        let out = dispatch_controls(
            true,
            &modern,
            0.0,
            |_| true,
            |_| panic!("component handled frame"),
            |req| sync_brake(&mut cache, fresh, req, |_| panic!("untracked car must not write")),
        );
        assert_eq!(out, None);
        assert!(!cache.contains_key(&fresh));
    }

    #[test]
    fn release_clears_engaged_legacy_handbrake_before_forgetting() {
        let car = Guid { low: 21, high: 34 };
        let mut cache = HashMap::new();
        let mut writes = Vec::new();

        // Untracked car: release does not call SET_VEHICLE_HANDBRAKE.
        release_brake(&mut cache, car, |_| panic!("untracked car must not write"));
        assert!(!cache.contains_key(&car));

        // Engaged via legacy path -> release writes false before removing the cache entry.
        let legacy = PlayerState {
            speed: 5.0,
            flags: flags::ENGINE,
            aim: [0.0, pack(0.0, true), 0.0],
            ..PlayerState::default()
        };
        let out = dispatch_controls(
            false,
            &legacy,
            0.0,
            |_| panic!("non-road fallback"),
            |_| {},
            |req| sync_brake(&mut cache, car, req, |on| { writes.push(on); true }),
        );
        assert!(out.is_some());
        assert_eq!(writes, vec![true]);
        assert_eq!(cache.get(&car), Some(&true));

        writes.clear();
        release_brake(&mut cache, car, |on| { writes.push(on); true });
        assert_eq!(writes, vec![false]);
        assert!(!cache.contains_key(&car));

        // Subsequent release or unknown input is a no-op once forgotten.
        release_brake(&mut cache, car, |_| panic!("already released and forgotten"));
        sync_brake(&mut cache, car, None, |_| panic!("must not touch forgotten car"));

        // Already-released entry (`Some(false)`) is forgotten without a redundant write.
        cache.insert(car, false);
        release_brake(&mut cache, car, |_| panic!("already off must not write"));
        assert!(!cache.contains_key(&car));
    }

    #[test]
    fn failed_carinput_recovery_falls_back_to_legacy_steer_and_handbrake() {
        use crate::carinput::{
            CI_ENABLE_FALLBACK_FRAMES, CI_RECOVERY_FAIL_FRAMES, CarInputState, VehicleClass,
            should_fallback_to_legacy, should_run_ci_readback_enable,
        };

        struct Sim {
            car: Guid,
            cache: HashMap<Guid, bool>,
            ci: CarInputState,
            enable_runs: u32,
            releases: Vec<bool>,
            legacy_brakes: Vec<bool>,
        }
        impl Sim {
            fn tick(&mut self, s: &PlayerState) -> Option<f32> {
                let ci = &mut self.ci;
                let enable_runs = &mut self.enable_runs;
                let releases = &mut self.releases;
                let cache = &mut self.cache;
                let legacy_brakes = &mut self.legacy_brakes;
                let car = self.car;
                let applied = s.driver_inputs.is_some_and(|inputs| {
                    if ci.fallback {
                        return false;
                    }
                    if ci.last_written.is_some() {
                        // Broken writer: readback always returns neutral zeros.
                        ci.record_readback(Some([0.0, 0.0, 0.0, 0.0]));
                    }
                    if should_run_ci_readback_enable(
                        VehicleClass::Road,
                        ci.consecutive_misses,
                        ci.enable_tried,
                    ) {
                        ci.enable_tried = true;
                        ci.consecutive_misses = 0;
                        *enable_runs += 1;
                    }
                    if should_fallback_to_legacy(
                        ci.consecutive_misses,
                        ci.unavailable_reads,
                        ci.enable_tried,
                    ) {
                        ci.fallback = true;
                        ci.last_written = None;
                        return false;
                    }
                    ci.active = true;
                    ci.last_written = Some([
                        inputs.steer,
                        inputs.throttle,
                        inputs.brake,
                        if inputs.handbrake { 1.0 } else { 0.0 },
                    ]);
                    true
                });
                dispatch_controls(
                    true,
                    s,
                    0.0,
                    |_| applied,
                    |leave_parked| {
                        if ci.active {
                            releases.push(leave_parked);
                            ci.active = false;
                            ci.last_written = None;
                        }
                    },
                    |req| sync_brake(cache, car, req, |on| { legacy_brakes.push(on); true }),
                )
            }
        }

        let car = Guid { low: 55, high: 89 };
        let mut sim = Sim {
            car,
            cache: HashMap::new(),
            ci: CarInputState::default(),
            enable_runs: 0,
            releases: Vec::new(),
            legacy_brakes: Vec::new(),
        };

        // Neutral frames first do not switch off recovery.
        let neutral = PlayerState {
            speed: 0.0,
            flags: flags::ENGINE,
            driver_inputs: Some(DriverInputs::default()),
            ..PlayerState::default()
        };
        for _ in 0..3 {
            assert_eq!(sim.tick(&neutral), None);
        }
        assert_eq!(sim.enable_runs, 0);

        // 60 missed turns trigger enable recovery once; component still owns the frame until recovery fails.
        let turn = PlayerState {
            speed: 8.0,
            flags: flags::ENGINE,
            driver_inputs: Some(DriverInputs {
                steer: 0.5,
                throttle: 0.4,
                brake: 0.0,
                handbrake: true,
            }),
            ..PlayerState::default()
        };
        // First turn writes `[0.5, ...]`; next 60 frames observe 60 missed readbacks -> enable fires.
        for _ in 0..=CI_ENABLE_FALLBACK_FRAMES {
            assert_eq!(sim.tick(&turn), None);
        }
        assert_eq!(sim.enable_runs, 1);
        assert!(sim.legacy_brakes.is_empty());

        // Post-enable sustained misses fail recovery -> fallback to legacy steer bias + handbrake.
        for _ in 0..(CI_RECOVERY_FAIL_FRAMES - 1) {
            assert_eq!(sim.tick(&turn), None);
        }
        let fallback_angle = sim.tick(&turn);
        assert_eq!(fallback_angle, Some(angle(-0.5, 8.0)));
        assert_eq!(sim.releases, vec![false]);
        assert_eq!(sim.legacy_brakes, vec![true]);
        assert_eq!(sim.cache.get(&car), Some(&true));

        // Subsequent frames stay on legacy fallback without re-releasing carinput.
        assert_eq!(sim.tick(&turn), Some(angle(-0.5, 8.0)));
        assert_eq!(sim.releases, vec![false]);
    }
}
