//! The driver's own inputs, so a copy of their car turns its wheels as they
//! do (even standing still) instead of as guessed from its path.
//!
//! Portions ported from GotTwoApples (https://github.com/TideOPL/GotTwoApples),
//! crates/gottwoapples-game/src/vehicle/{read,apply}.rs & docs/research/carinput/NOTES.md,
//! by TideOPL and contributors, GPL-3.0-or-later.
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

/// (steering, -1 left to 1 right, handbrake/braking) from a state that has them.
/// Prefers real [`PlayerState::driver_inputs`] when present (unaffected by
/// drive-by aiming), falling back to legacy `aim[1]`.
pub fn unpack(s: &PlayerState) -> Option<(f32, bool)> {
    if let Some(d) = s.driver_inputs {
        let steer = if d.steer.is_finite() { (-d.steer).clamp(-1.0, 1.0) } else { 0.0 };
        let brake = if d.brake.is_finite() { d.brake } else { 0.0 };
        return Some((steer, d.handbrake || brake > 0.5));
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
/// No engine write on transfer to the local driver or retirement.
pub fn forget_brake(car:Guid) {
    if let Some(b)=BRAKES.lock().unwrap_or_else(PoisonError::into_inner).as_mut(){b.remove(&car);}
}

/// Applies driver controls to a remote vehicle copy.
///
/// Uses the vehicle's control-input component (`CI_FORCED`) on Road/Bike
/// copies when the sender sent [`PlayerState::driver_inputs`]; falls back to
/// SixM's `SET_VEHICLE_STEER_BIAS` + `SET_VEHICLE_HANDBRAKE` path otherwise
/// (and always for aircraft and boats), releasing any stale `carinput` hold.
pub fn apply_controls(m: &Mod, veh: Guid, s: &PlayerState, guessed: f32, heading_dead_band: f32) {
    let road_model = !crate::flight::flies(m, s.vehicle) && !crate::flight::floats(m, s.vehicle);
    if road_model && let Some(inputs) = s.driver_inputs && crate::carinput::apply(m, veh, inputs) {
        forget_brake(veh);
        return;
    }
    let leave_parked = s.flags & flags::ENGINE == 0 && s.speed <= 1.0;
    crate::carinput::release(veh, leave_parked, false);

    // Fallback: steer bias + edge-tracked handbrake.
    let angle = match unpack(s) {
        Some((steer, handbrake)) => {
            apply_brake(m, veh, Some(handbrake));
            angle(steer, s.speed)
        }
        None => {
            apply_brake(m, veh, None);
            guessed
        }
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

/// Stops driving `car` as a remote copy: forgets legacy handbrake tracking and,
/// if `carinput` was active on `car`, writes neutral inputs once so stale
/// controls do not remain latched.
pub fn release(car: Guid, leave_parked: bool) {
    forget_brake(car);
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

        // Service brake > 0.5 also counts as braking for cabin/traffic guards.
        let braking = PlayerState {
            driver_inputs: Some(DriverInputs { steer: 0.0, throttle: 0.0, brake: 0.8, handbrake: false }),
            ..PlayerState::default()
        };
        assert_eq!(unpack(&braking), Some((0.0, true)));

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
}
