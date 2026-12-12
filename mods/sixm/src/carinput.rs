//! Direct read/write of a Road or Bike vehicle's control-input component
//! (`steering`, `throttle`, `brake`, `handbrake`).
//!
//! Portions ported from GotTwoApples (https://github.com/TideOPL/GotTwoApples),
//! crates/gottwoapples-game/src/vehicle/{read,apply}.rs & docs/research/carinput/NOTES.md,
//! by TideOPL and contributors, GPL-3.0-or-later.
//!
//! ## Title offsets and confidence (1.0.2.1 build only)
//!
//! Every RVA below is gated by [`crate::pool::title`] and a 16-byte entry-code
//! check via [`crate::pool::matches_code`] against the 1.0.2.1 title image. On
//! any other build [`available`] returns `false` and SixM falls back cleanly to
//! its legacy `SET_VEHICLE_STEER_BIAS` / `SET_VEHICLE_HANDBRAKE` path.
//!
//! - **High confidence** (statically verified on 1.0.2.1 and live-tested in
//!   GotTwoApples): control component lookup (`0x04EC2D10`, slot `0x0C`),
//!   getters (`0x054943E0`, `0x04EC2D60`, `0x04EC2F00`, `0x04FCF9D0`),
//!   generic fetch (`0x04EC2DA0`), key-def lookup (`0x04EC2F60`), per-frame
//!   setter `veh_ci_store` (`0x01631990`) with 16-byte-aligned [`CiValue`] and
//!   `CI_FORCED` (`0x20000`, beats AI/player/modifier/script writers), and
//!   key-enable helper `veh_set_ci_enabled_h` (`0x03826C90`).
//! - **Per-frame lifetime & neutral release:** writes live one frame until the
//!   component resolves; a clean component does not resolve, so stopping needs
//!   one neutral write on release.
//! - **Strict Road/Bike gate:** both the caller's model check and the live
//!   entity's `CVehicleModelInfo+0x1DC` (`veh_type`) + `CVehicle+0xFA`
//!   (`class_byte <= 6`) must classify as [`VehicleClass::Road`] or
//!   [`VehicleClass::Bike`]. Aircraft, boats, bicycles, trains and unreadable
//!   entities never receive `carinput` writes or the 60-frame enable fallback.
//! - **Medium confidence (check in game on SixM copies):** physics response on
//!   a copy whose engine/driver state is managed by SixM's `steer_vehicle` loop
//!   (confirmed live in GotTwoApples; verify wheels, steering wheel, revs,
//!   brake/reverse lights, bike lean, and release behavior in SixM).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};

use larp_mod_api::{Args, Guid, Mod, natives as n};
use larp_net::DriverInputs;

use crate::pool;

// ---- Verified 1.0.2.1 title RVAs & 16-byte entry prologues ----

/// `resolve_guid(&GuidWords) -> CEntity*` (same resolver used by `paint_factory.rs`).
const RESOLVE_GUID: (usize, [u8; 16]) = (
    0x00D3_5050,
    [
        0x56, 0x48, 0x83, 0xEC, 0x20, 0xE8, 0x76, 0x22, 0x70, 0xFF, 0x48, 0x85, 0xC0, 0x74, 0x1E,
        0x48,
    ],
);
/// `veh_steer_comp(u32 vehicle_entity_id) -> Comp*` (ECS slot `0x0C`).
const VEH_STEER_COMP: (usize, [u8; 16]) = (
    0x04EC_2D10,
    [
        0x89, 0xC8, 0x25, 0x00, 0x00, 0x3E, 0x00, 0x3D, 0x00, 0x00, 0x04, 0x00, 0x75, 0x3A, 0x81,
        0xE1,
    ],
);
/// `veh_get_steering_from_comp(Comp*) -> f32` (-1..1, fraction of full lock).
const VEH_GET_STEERING: (usize, [u8; 16]) = (
    0x0549_43E0,
    [
        0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0x48, 0x89, 0xCF, 0x8B, 0x49, 0x1C, 0x48, 0xBE,
        0x00,
    ],
);
/// `veh_get_throttle_from_comp(Comp*) -> f32`.
const VEH_GET_THROTTLE: (usize, [u8; 16]) = (
    0x04EC_2D60,
    [
        0x48, 0x83, 0xEC, 0x28, 0x48, 0x8D, 0x54, 0x24, 0x20, 0x49, 0xB8, 0x00, 0x00, 0x00, 0x00,
        0xDC,
    ],
);
/// `veh_get_brake_from_comp(Comp*) -> f32`.
const VEH_GET_BRAKE: (usize, [u8; 16]) = (
    0x04EC_2F00,
    [
        0x48, 0x83, 0xEC, 0x28, 0x48, 0x8D, 0x54, 0x24, 0x20, 0x49, 0xB8, 0x00, 0x00, 0x00, 0x00,
        0x3C,
    ],
);
/// `veh_get_handbrake_from_comp(Comp*) -> u8` (bool: value > 0).
const VEH_GET_HANDBRAKE: (usize, [u8; 16]) = (
    0x04FC_F9D0,
    [
        0x56, 0x48, 0x83, 0xEC, 0x30, 0x48, 0x8D, 0x74, 0x24, 0x28, 0x49, 0xB8, 0x00, 0x00, 0x00,
        0x00,
    ],
);
/// `veh_ci_store(u32 vehicle_id, u64 key64, const CiValue* /*16-aligned*/, u32 flags)`.
const VEH_CI_STORE: (usize, [u8; 16]) = (
    0x0163_1990,
    [
        0x56, 0x57, 0x48, 0x83, 0xEC, 0x58, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x40, 0xC4, 0xC1, 0x78,
        0x28,
    ],
);
/// `veh_ci_fetch(Comp*, CiValue* out8, u64 key64) -> CiValue*`.
const VEH_CI_FETCH: (usize, [u8; 16]) = (
    0x04EC_2DA0,
    [
        0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xD6, 0x4C, 0x89, 0xC2,
        0x4C,
    ],
);
/// `veh_ci_def_of(Comp*, u64 key64) -> KeyDef*` (`+8` min f32, `+0xC` max f32).
const VEH_CI_DEF_OF: (usize, [u8; 16]) = (
    0x04EC_2F60,
    [
        0x41, 0x56, 0x56, 0x57, 0x53, 0x8B, 0x41, 0x28, 0x49, 0x89, 0xD0, 0x49, 0xC1, 0xE8, 0x20,
        0x85,
    ],
);
/// `veh_set_ci_enabled_h(const GuidWords*, u64 hash, u8 enabled)` (Road/Bike ONLY).
const VEH_SET_CI_ENABLED_H: (usize, [u8; 16]) = (
    0x0382_6C90,
    [
        0x56, 0x53, 0x48, 0x83, 0xEC, 0x38, 0x48, 0x8B, 0x01, 0x48, 0x8B, 0x49, 0x08, 0x48, 0x89,
        0x44,
    ],
);

// ---- Struct offsets (verified on 1.0.2.1) ----

const OFF_ENTITY_MODEL_INFO: usize = 0x20;
const OFF_ENTITY_TYPE: usize = 0x30;
const ENTITY_TYPE_VEHICLE: u8 = 2;
const OFF_ENTITY_ID: usize = 0x9C;
const VEH_ID_KIND_MASK: u32 = 0x003E_0000;
const VEH_ID_KIND_VEHICLE: u32 = 0x0004_0000;
const OFF_VEH_CLASS_BYTE: usize = 0xFA;
const OFF_MODEL_INFO_VEH_TYPE: usize = 0x1DC;
const OFF_CI_VALUES_COUNT: usize = 0x1C;
const OFF_CI_VALUES_PTR: usize = 0x20;

// ---- Control-input constants ----

/// Forced write priority flag: wins over AI, player, modifier and script writers.
pub const CI_FORCED: u32 = 0x2_0000;
/// Road control-input JOAAT keys (`carinput/NOTES.md` §2).
pub const CI_KEY_STEERING: u32 = 0x74D5_E091;
pub const CI_KEY_THROTTLE: u32 = 0xEA01_51DC;
pub const CI_KEY_BRAKE: u32 = 0x0E83_633C;
pub const CI_KEY_HANDBRAKE: u32 = 0x281E_61A5;

pub const ROAD_CI_KEYS: [u32; 4] = [
    CI_KEY_STEERING,
    CI_KEY_THROTTLE,
    CI_KEY_BRAKE,
    CI_KEY_HANDBRAKE,
];

/// Read-back tolerance for `carinput` write confirmation (`carinput/NOTES.md` §11.3).
pub const CI_READBACK_TOLERANCE: f32 = 0.01;
/// Consecutive checked frames with `won == 0` before running `veh_set_ci_enabled_h`.
pub const CI_ENABLE_FALLBACK_FRAMES: u32 = 60;

/// Encodes a 32-bit JOAAT key into the 64-bit `hash << 32` format expected by
/// `veh_ci_store`, `veh_ci_fetch`, and `veh_ci_def_of`.
#[inline]
pub const fn ci_key64(hash: u32) -> u64 {
    (hash as u64) << 32
}

/// 16-byte-aligned control-input value (`{f32, u32 type}`, `type 0 = float`),
/// required because `veh_ci_store` (`0x01631990`) loads it with `vmovaps`.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CiValue {
    pub v: f32,
    pub ty: u32,
    pub _pad: [u32; 2],
}

impl CiValue {
    #[inline]
    pub const fn float(v: f32) -> Self {
        Self {
            v,
            ty: 0,
            _pad: [0; 2],
        }
    }
}

#[repr(C, align(16))]
struct GuidWords([u64; 2]);

/// High-level vehicle locomotion class with safe default [`VehicleClass::Other`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VehicleClass {
    /// Motorized 4-wheeled road/offroad vehicles (`Car = 0`, `Quad = 2`, class byte `<= 6`).
    Road,
    /// Motorized motorcycles (`Bike = 7`, class byte `<= 6`).
    Bike,
    /// Watercraft (`Boat/Jetski = 9`, `Canoe = 10`, `RowingBoat = 11`).
    Boat,
    /// Helicopters (`Heli = 5`).
    Heli,
    /// Fixed-wing aircraft & airships (`Plane = 1`, `Blimp = 6`).
    Plane,
    /// Bicycles (`8`), trains (`12..=14`), draft/mounted (`3..=4`), or unreadable/unknown.
    #[default]
    Other,
}

impl VehicleClass {
    /// True ONLY for motorized wheeled road vehicles (`Road` or `Bike`).
    #[inline]
    pub const fn is_road_or_bike(self) -> bool {
        matches!(self, Self::Road | Self::Bike)
    }
}

/// Pure classification table mapping `(CVehicleModelInfo + 0x1DC veh_type,
/// CVehicle + 0xFA class_byte)` into [`VehicleClass`].
pub const fn classify_raw(veh_type: Option<u8>, class_byte: Option<u8>) -> VehicleClass {
    let class_is_road = matches!(class_byte, Some(0..=6));
    match veh_type {
        Some(0 | 2) => {
            if class_is_road {
                VehicleClass::Road
            } else {
                VehicleClass::Other
            }
        }
        Some(7) => {
            if class_is_road {
                VehicleClass::Bike
            } else {
                VehicleClass::Other
            }
        }
        Some(1 | 6) => VehicleClass::Plane,
        Some(5) => VehicleClass::Heli,
        Some(9..=11) => VehicleClass::Boat,
        _ => VehicleClass::Other,
    }
}

/// Per-copy road `carinput` tracking state (never active on aircraft/boats).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CarInputState {
    pub active: bool,
    pub engine_primed: bool,
    pub defs_probed: bool,
    pub enable_tried: bool,
    pub ranges: [Option<(f32, f32)>; 4],
    pub last_written: Option<[f32; 4]>,
    pub checked_frames: u32,
    pub won_frames: u32,
}

impl CarInputState {
    /// Checks last frame's write against `got` readback (each key clamped to its
    /// `KeyDef` range) and updates `checked_frames` / `won_frames`.
    pub fn record_readback(&mut self, got: Option<[f32; 4]>) {
        let (Some(got), Some(want)) = (got, self.last_written) else {
            return;
        };
        self.checked_frames = self.checked_frames.saturating_add(1);
        let matched = want
            .iter()
            .zip(got.iter())
            .zip(self.ranges.iter())
            .all(|((&w, &g), r)| {
                let expected = r.map_or(w, |(lo, hi)| if lo <= hi { w.clamp(lo, hi) } else { w });
                (expected - g).abs() <= CI_READBACK_TOLERANCE
            });
        if matched {
            self.won_frames = self.won_frames.saturating_add(1);
        }
    }
}

/// Pure gate deciding whether the 60-frame readback / `veh_set_ci_enabled_h`
/// fallback may run. **Never** returns `true` for aircraft, boats, or `Other`.
#[inline]
pub const fn should_run_ci_readback_enable(
    live_class: VehicleClass,
    checked_frames: u32,
    won_frames: u32,
    enable_tried: bool,
) -> bool {
    live_class.is_road_or_bike()
        && !enable_tried
        && checked_frames >= CI_ENABLE_FALLBACK_FRAMES
        && won_frames == 0
}

fn sanitize(v: f32, lo: f32, hi: f32) -> f32 {
    if v.is_finite() { v.clamp(lo, hi) } else { 0.0 }
}

fn clamp_inputs(inputs: DriverInputs) -> [f32; 4] {
    [
        sanitize(inputs.steer, -1.0, 1.0),
        sanitize(inputs.throttle, -1.0, 1.0),
        sanitize(inputs.brake, 0.0, 1.0),
        if inputs.handbrake { 1.0 } else { 0.0 },
    ]
}

/// Whether all required 1.0.2.1 entry bytes match the loaded title image.
pub fn available() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        [
            RESOLVE_GUID,
            VEH_STEER_COMP,
            VEH_GET_STEERING,
            VEH_GET_THROTTLE,
            VEH_GET_BRAKE,
            VEH_GET_HANDBRAKE,
            VEH_CI_STORE,
            VEH_CI_FETCH,
            VEH_CI_DEF_OF,
            VEH_SET_CI_ENABLED_H,
        ]
        .iter()
        .all(|(rva, bytes)| pool::matches_code(*rva, bytes))
    })
}

static STATES: Mutex<Option<HashMap<Guid, CarInputState>>> = Mutex::new(None);

fn state_of(veh: Guid) -> CarInputState {
    STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|m| m.get(&veh).copied())
        .unwrap_or_default()
}

fn put_state(veh: Guid, st: CarInputState) {
    STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(HashMap::new)
        .insert(veh, st);
}

enum CompLookup {
    /// Live Road/Bike vehicle with a readable control-input component.
    Ready(VehicleClass, u32, usize),
    /// Handle is confirmed absent (null lookup, non-vehicle, or non-Road/Bike).
    Gone,
    /// Transient lookup failure (unreadable entity/model_info or unresolved component).
    Unavailable,
}

/// Resolves a vehicle `Guid` under the native lock and verifies it is a live
/// Road or Bike `CVehicle` with a valid control-input component.
///
/// # Safety
/// Caller must hold the title's native lock (`pool::with_native_lock`) and have
/// verified [`available()`].
unsafe fn resolve_road_comp(base: usize, veh: Guid) -> CompLookup {
    let words = GuidWords([veh.low, veh.high]);
    let resolve: extern "system" fn(*const GuidWords) -> usize =
        unsafe { std::mem::transmute(base + RESOLVE_GUID.0) };
    let entity = resolve(&words);
    if entity == 0 {
        return CompLookup::Gone;
    }
    if !pool::readable(entity, 0x100) {
        return CompLookup::Unavailable;
    }
    if unsafe { *((entity + OFF_ENTITY_TYPE) as *const u8) } != ENTITY_TYPE_VEHICLE {
        return CompLookup::Gone;
    }
    let model_info = unsafe { *((entity + OFF_ENTITY_MODEL_INFO) as *const usize) };
    if !pool::readable(model_info, OFF_MODEL_INFO_VEH_TYPE + 1) {
        return CompLookup::Unavailable;
    }
    let veh_type = unsafe { *((model_info + OFF_MODEL_INFO_VEH_TYPE) as *const u8) };
    let class_byte = unsafe { *((entity + OFF_VEH_CLASS_BYTE) as *const u8) };
    let class = classify_raw(Some(veh_type), Some(class_byte));
    if !class.is_road_or_bike() {
        return CompLookup::Gone;
    }
    let entity_id = unsafe { *((entity + OFF_ENTITY_ID) as *const u32) };
    if (entity_id & VEH_ID_KIND_MASK) != VEH_ID_KIND_VEHICLE {
        return CompLookup::Unavailable;
    }
    let steer_comp: extern "system" fn(u32) -> usize =
        unsafe { std::mem::transmute(base + VEH_STEER_COMP.0) };
    let comp = steer_comp(entity_id);
    if !pool::readable(comp, 0x30) {
        return CompLookup::Unavailable;
    }
    CompLookup::Ready(class, entity_id, comp)
}

/// Fetches one float value from `comp` via `veh_ci_fetch` (`0x04EC2DA0`).
///
/// # Safety
/// Caller must hold the native lock, have verified [`available()`], and pass a
/// live control-input component pointer.
unsafe fn fetch_ci_float(base: usize, comp: usize, hash: u32) -> Option<f32> {
    let f: extern "system" fn(usize, *mut CiValue, u64) -> usize =
        unsafe { std::mem::transmute(base + VEH_CI_FETCH.0) };
    let mut out = CiValue::float(0.0);
    let ptr = f(comp, &mut out, ci_key64(hash));
    let (v, ty) = if ptr == (&raw const out) as usize {
        (out.v, out.ty & 0xFF)
    } else if pool::readable(ptr, 8) {
        let v = unsafe { *(ptr as *const f32) };
        let ty = u32::from(unsafe { *((ptr + 4) as *const u8) });
        (v, ty)
    } else {
        return None;
    };
    (ty == 0 && v.is_finite()).then_some(v)
}

/// Probes one key's `(min, max)` range and live `enabled` byte from `comp`.
///
/// # Safety
/// Caller must hold the native lock, have verified [`available()`], and pass a
/// live control-input component pointer.
unsafe fn probe_key_def(base: usize, comp: usize, hash: u32) -> (Option<(f32, f32)>, Option<u8>) {
    let def_fn: extern "system" fn(usize, u64) -> usize =
        unsafe { std::mem::transmute(base + VEH_CI_DEF_OF.0) };
    let def = def_fn(comp, ci_key64(hash));
    let range = if pool::readable(def, 0x18) {
        let min = unsafe { *((def + 0x08) as *const f32) };
        let max = unsafe { *((def + 0x0C) as *const f32) };
        (min.is_finite() && max.is_finite() && min <= max).then_some((min, max))
    } else {
        None
    };

    let mut enabled = None;
    let count = (unsafe { *((comp + OFF_CI_VALUES_COUNT) as *const u32) }).min(64) as usize;
    let entries = unsafe { *((comp + OFF_CI_VALUES_PTR) as *const usize) };
    if count > 0 && pool::readable(entries, count * 16) {
        for k in 0..count {
            let e = entries + k * 16;
            if unsafe { *((e + 4) as *const u32) } == hash {
                enabled = Some(unsafe { *((e + 8 + 5) as *const u8) });
                break;
            }
        }
    }
    (range, enabled)
}

/// Calls `veh_set_ci_enabled_h(&GuidWords, hash, 1)` for each key in `keys`.
///
/// # Safety
/// Caller must hold the native lock, have verified [`available()`], and have
/// confirmed `veh` is a live Road/Bike vehicle.
unsafe fn enable_road_keys(base: usize, veh: Guid, keys: &[u32]) {
    let words = GuidWords([veh.low, veh.high]);
    let f: extern "system" fn(*const GuidWords, u64, u8) =
        unsafe { std::mem::transmute(base + VEH_SET_CI_ENABLED_H.0) };
    for &hash in keys {
        f(&words, u64::from(hash), 1);
    }
}

/// Writes all four Road/Bike control keys with `CI_FORCED` (`0x20000`).
///
/// # Safety
/// Caller must hold the native lock, have verified [`available()`], and pass a
/// validated Road/Bike `entity_id`.
unsafe fn write_four(base: usize, entity_id: u32, vals: [f32; 4]) {
    let f: extern "system" fn(u32, u64, *const CiValue, u32) =
        unsafe { std::mem::transmute(base + VEH_CI_STORE.0) };
    for (hash, v) in ROAD_CI_KEYS.into_iter().zip(vals) {
        let val = CiValue::float(v);
        f(entity_id, ci_key64(hash), &val, CI_FORCED);
    }
}

/// Reads the resolved `(steering, throttle, brake, handbrake)` inputs from our
/// own Road/Bike vehicle's control component. Returns `None` for non-road
/// vehicles or unsupported builds.
pub fn read_inputs(veh: Guid) -> Option<DriverInputs> {
    if !veh.is_some() || !available() {
        return None;
    }
    pool::with_native_lock(|base| {
        // SAFETY: `available()` verified all entry bytes and `with_native_lock`
        // holds the title's native lock; `resolve_road_comp` checks readability
        // and enforces `Road | Bike`.
        unsafe {
            let CompLookup::Ready(_class, _id, comp) = resolve_road_comp(base, veh) else {
                return None;
            };
            let fn_steer: extern "system" fn(usize) -> f32 =
                std::mem::transmute(base + VEH_GET_STEERING.0);
            let fn_thr: extern "system" fn(usize) -> f32 =
                std::mem::transmute(base + VEH_GET_THROTTLE.0);
            let fn_brk: extern "system" fn(usize) -> f32 =
                std::mem::transmute(base + VEH_GET_BRAKE.0);
            let fn_hb: extern "system" fn(usize) -> u8 =
                std::mem::transmute(base + VEH_GET_HANDBRAKE.0);
            let steer = fn_steer(comp);
            let throttle = fn_thr(comp);
            let brake = fn_brk(comp);
            if !steer.is_finite() || !throttle.is_finite() || !brake.is_finite() {
                return None;
            }
            Some(DriverInputs {
                steer: steer.clamp(-1.0, 1.0),
                throttle: throttle.clamp(-1.0, 1.0),
                brake: brake.clamp(0.0, 1.0),
                handbrake: (fn_hb(comp) & 1) != 0,
            })
        }
    })
    .flatten()
}

/// Applies remote [`DriverInputs`] to a Road/Bike copy every frame with
/// `CI_FORCED` (`0x20000`), including key-def probing, 60-frame readback enable
/// fallback, and one-time `SET_VEHICLE_KEEP_ENGINE_ON_WHEN_ABANDONED`.
///
/// Returns `true` when the control component accepted the write (so the caller
/// skips `SET_VEHICLE_STEER_BIAS` and `SET_VEHICLE_HANDBRAKE`). Returns `false`
/// on aircraft, boats, non-road classes, or unsupported builds.
pub fn apply(m: &Mod, veh: Guid, inputs: DriverInputs) -> bool {
    if !veh.is_some() || !available() {
        return false;
    }
    let mut st = state_of(veh);
    let vals = clamp_inputs(inputs);
    let applied = pool::with_native_lock(|base| {
        // SAFETY: `available()` verified all entry bytes; `with_native_lock`
        // holds the native lock; no logging, allocation, or `m.call` occurs
        // inside this closure.
        unsafe {
            let CompLookup::Ready(class, entity_id, comp) = resolve_road_comp(base, veh) else {
                return false;
            };
            if !st.defs_probed {
                st.defs_probed = true;
                let mut disabled = [0u32; 4];
                let mut disabled_n = 0usize;
                for (idx, hash) in ROAD_CI_KEYS.into_iter().enumerate() {
                    let (range, enabled) = probe_key_def(base, comp, hash);
                    if let Some(r) = range {
                        st.ranges[idx] = Some(r);
                    }
                    if enabled == Some(0) {
                        disabled[disabled_n] = hash;
                        disabled_n += 1;
                    }
                }
                if disabled_n > 0 {
                    st.enable_tried = true;
                    enable_road_keys(base, veh, &disabled[..disabled_n]);
                }
            }

            let got = (|| {
                Some([
                    fetch_ci_float(base, comp, CI_KEY_STEERING)?,
                    fetch_ci_float(base, comp, CI_KEY_THROTTLE)?,
                    fetch_ci_float(base, comp, CI_KEY_BRAKE)?,
                    fetch_ci_float(base, comp, CI_KEY_HANDBRAKE)?,
                ])
            })();
            st.record_readback(got);

            if should_run_ci_readback_enable(
                class,
                st.checked_frames,
                st.won_frames,
                st.enable_tried,
            ) {
                st.enable_tried = true;
                enable_road_keys(base, veh, &ROAD_CI_KEYS);
            }

            write_four(base, entity_id, vals);
            st.active = true;
            st.last_written = Some(vals);
            true
        }
    })
    .unwrap_or(false);

    if applied {
        if !st.engine_primed {
            st.engine_primed = true;
            // Outside the native lock: `m.call` acquires the lock itself.
            m.call(
                n::SET_VEHICLE_KEEP_ENGINE_ON_WHEN_ABANDONED,
                &Args::new().guid(veh).bool(true),
            );
        }
        put_state(veh, st);
    }
    applied
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReleaseOutcome {
    /// Neutral write ran on the live control component.
    Written,
    /// Entity is confirmed absent (or no longer a Road/Bike vehicle).
    EntityGone,
    /// Transient failure acquiring native context or resolving the component.
    Retry,
}

#[inline]
const fn neutral_vals(leave_parked: bool) -> [f32; 4] {
    [0.0, 0.0, 0.0, if leave_parked { 1.0 } else { 0.0 }]
}

fn try_release_live(veh: Guid, vals: [f32; 4]) -> ReleaseOutcome {
    if !veh.is_some() {
        return ReleaseOutcome::EntityGone;
    }
    if !available() {
        return ReleaseOutcome::Retry;
    }
    pool::with_native_lock(|base| {
        // SAFETY: `available()` verified all entry bytes; `resolve_road_comp`
        // re-checks that `veh` is still a live Road/Bike entity before writing.
        unsafe {
            match resolve_road_comp(base, veh) {
                CompLookup::Ready(_class, entity_id, _comp) => {
                    write_four(base, entity_id, vals);
                    ReleaseOutcome::Written
                }
                CompLookup::Gone => ReleaseOutcome::EntityGone,
                CompLookup::Unavailable => ReleaseOutcome::Retry,
            }
        }
    })
    .unwrap_or(ReleaseOutcome::Retry)
}

fn needs_release(map: &mut HashMap<Guid, CarInputState>, veh: Guid, remove: bool) -> bool {
    match map.get(&veh) {
        Some(st) if st.active => true,
        Some(_) => {
            if remove {
                map.remove(&veh);
            }
            false
        }
        None => false,
    }
}

fn finish_release(
    map: &mut HashMap<Guid, CarInputState>,
    veh: Guid,
    remove: bool,
    outcome: ReleaseOutcome,
) {
    match outcome {
        ReleaseOutcome::Written | ReleaseOutcome::EntityGone => {
            if remove {
                map.remove(&veh);
            } else if let Some(st) = map.get_mut(&veh) {
                st.active = false;
                st.last_written = None;
            }
        }
        ReleaseOutcome::Retry => {
            if let Some(st) = map.get_mut(&veh) {
                st.last_written = None;
            }
        }
    }
}

fn release_with(
    states: &Mutex<Option<HashMap<Guid, CarInputState>>>,
    veh: Guid,
    leave_parked: bool,
    remove: bool,
    attempt: impl FnOnce(Guid, [f32; 4]) -> ReleaseOutcome,
) -> bool {
    let pending = {
        let mut guard = states.lock().unwrap_or_else(PoisonError::into_inner);
        guard.as_mut().is_some_and(|map| needs_release(map, veh, remove))
    };
    if !pending {
        return false;
    }
    let outcome = attempt(veh, neutral_vals(leave_parked));
    let mut guard = states.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(map) = guard.as_mut() {
        finish_release(map, veh, remove, outcome);
    }
    outcome != ReleaseOutcome::Retry
}

/// If `veh` was actively driven via `carinput`, writes neutral inputs once
/// (`steer=0, throttle=0, brake=0, handbrake=leave_parked`) so `ci_resolve`
/// clears stale/latched values. Retains the pending release on transient
/// failure until a neutral write succeeds or the entity is confirmed gone.
pub fn release(veh: Guid, leave_parked: bool, remove: bool) {
    let _ = release_with(&STATES, veh, leave_parked, remove, try_release_live);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ci_value_is_16_byte_aligned_for_vmovaps() {
        assert_eq!(std::mem::align_of::<CiValue>(), 16);
        assert_eq!(std::mem::size_of::<CiValue>(), 16);
        let v = CiValue::float(0.75);
        assert_eq!(v.v, 0.75);
        assert_eq!(v.ty, 0);
        assert_eq!(ci_key64(CI_KEY_STEERING), 0x74D5_E091_0000_0000);
        assert_eq!(ci_key64(CI_KEY_THROTTLE), 0xEA01_51DC_0000_0000);
        assert_eq!(ci_key64(CI_KEY_BRAKE), 0x0E83_633C_0000_0000);
        assert_eq!(ci_key64(CI_KEY_HANDBRAKE), 0x281E_61A5_0000_0000);
    }

    #[test]
    fn classify_gates_carinput_strictly_to_road_and_bike() {
        for class_byte in 0..=6 {
            assert_eq!(classify_raw(Some(0), Some(class_byte)), VehicleClass::Road);
            assert_eq!(classify_raw(Some(2), Some(class_byte)), VehicleClass::Road);
            assert_eq!(classify_raw(Some(7), Some(class_byte)), VehicleClass::Bike);
            assert!(classify_raw(Some(0), Some(class_byte)).is_road_or_bike());
            assert!(classify_raw(Some(7), Some(class_byte)).is_road_or_bike());
        }
        // Class byte >= 7 or missing disqualifies Road/Bike.
        assert_eq!(classify_raw(Some(0), Some(7)), VehicleClass::Other);
        assert_eq!(classify_raw(Some(7), None), VehicleClass::Other);
        // Aircraft, boats, bicycles, trains, draft, unknown never pass.
        for (vt, expected) in [
            (Some(1), VehicleClass::Plane),
            (Some(6), VehicleClass::Plane),
            (Some(5), VehicleClass::Heli),
            (Some(9), VehicleClass::Boat),
            (Some(10), VehicleClass::Boat),
            (Some(11), VehicleClass::Boat),
            (Some(8), VehicleClass::Other),
            (Some(12), VehicleClass::Other),
            (Some(3), VehicleClass::Other),
            (None, VehicleClass::Other),
        ] {
            let c = classify_raw(vt, Some(0));
            assert_eq!(c, expected);
            assert!(!c.is_road_or_bike());
        }
    }

    #[test]
    fn readback_enable_fallback_fires_at_60_frames_only_on_road_and_bike() {
        assert!(!should_run_ci_readback_enable(
            VehicleClass::Road,
            59,
            0,
            false
        ));
        assert!(should_run_ci_readback_enable(
            VehicleClass::Road,
            60,
            0,
            false
        ));
        assert!(should_run_ci_readback_enable(
            VehicleClass::Bike,
            60,
            0,
            false
        ));
        // Any won frame or prior enable attempt suppresses fallback.
        assert!(!should_run_ci_readback_enable(
            VehicleClass::Road,
            60,
            1,
            false
        ));
        assert!(!should_run_ci_readback_enable(
            VehicleClass::Road,
            60,
            0,
            true
        ));
        // Never fires on aircraft, boats, or other.
        for cls in [
            VehicleClass::Heli,
            VehicleClass::Plane,
            VehicleClass::Boat,
            VehicleClass::Other,
        ] {
            assert!(!should_run_ci_readback_enable(cls, 120, 0, false));
        }
    }

    #[test]
    fn readback_tracks_wins_within_tolerance_and_key_def_ranges() {
        let mut st = CarInputState {
            ranges: [
                Some((-1.0, 1.0)),
                Some((0.0, 1.0)),
                Some((0.0, 1.0)),
                Some((0.0, 1.0)),
            ],
            last_written: Some([0.5, -0.4, 0.25, 1.0]),
            ..Default::default()
        };
        // Throttle clamped by KeyDef [0.0, 1.0] reads back as 0.0 -> counts as a win.
        st.record_readback(Some([0.505, 0.0, 0.25, 1.0]));
        assert_eq!((st.checked_frames, st.won_frames), (1, 1));
        // Value outside tolerance does not win.
        st.record_readback(Some([0.0, 0.0, 0.0, 0.0]));
        assert_eq!((st.checked_frames, st.won_frames), (2, 1));
        // Missing readback does not advance checked_frames.
        st.record_readback(None);
        assert_eq!((st.checked_frames, st.won_frames), (2, 1));
    }

    #[test]
    fn clamp_inputs_sanitizes_non_finite_and_bounds() {
        let vals = clamp_inputs(DriverInputs {
            steer: f32::NAN,
            throttle: 2.5,
            brake: -0.5,
            handbrake: true,
        });
        assert_eq!(vals, [0.0, 1.0, 0.0, 1.0]);
    }

    #[test]
    fn failed_release_retains_pending_state_until_retry_succeeds_or_entity_gone() {
        let veh = Guid { low: 42, high: 7 };
        let initial = CarInputState {
            active: true,
            engine_primed: true,
            defs_probed: true,
            last_written: Some([0.5, 0.8, 0.0, 0.0]),
            ..Default::default()
        };

        // Fallback release (`remove = false`): transient failure keeps `active = true`,
        // then retry succeeds and clears `active` while preserving probed metadata.
        let states = Mutex::new(Some(HashMap::from([(veh, initial)])));
        let mut attempts = Vec::new();
        assert!(!release_with(&states, veh, true, false, |v, vals| {
            attempts.push((v, vals));
            ReleaseOutcome::Retry
        }));
        {
            let guard = states.lock().unwrap();
            let st = guard.as_ref().unwrap().get(&veh).unwrap();
            assert!(st.active);
            assert_eq!(st.last_written, None);
            assert!(st.engine_primed);
        }
        assert!(release_with(&states, veh, false, false, |v, vals| {
            attempts.push((v, vals));
            ReleaseOutcome::Written
        }));
        assert_eq!(
            attempts,
            vec![(veh, [0.0, 0.0, 0.0, 1.0]), (veh, [0.0, 0.0, 0.0, 0.0])]
        );
        {
            let guard = states.lock().unwrap();
            let st = guard.as_ref().unwrap().get(&veh).unwrap();
            assert!(!st.active);
            assert!(st.engine_primed);
            assert!(st.defs_probed);
        }
        // Once cleared, a further release is a no-op.
        assert!(!release_with(&states, veh, false, false, |_, _| {
            panic!("already released")
        }));

        // Takeover / retire release (`remove = true`): failed attempt keeps the handle
        // tracked until retry writes neutral inputs or confirms the entity is gone.
        let states = Mutex::new(Some(HashMap::from([(veh, initial)])));
        assert!(!release_with(&states, veh, false, true, |_, _| {
            ReleaseOutcome::Retry
        }));
        assert!(states.lock().unwrap().as_ref().unwrap().get(&veh).unwrap().active);
        assert!(release_with(&states, veh, false, true, |v, vals| {
            assert_eq!(v, veh);
            assert_eq!(vals, [0.0, 0.0, 0.0, 0.0]);
            ReleaseOutcome::Written
        }));
        assert!(!states.lock().unwrap().as_ref().unwrap().contains_key(&veh));
        assert!(!release_with(&states, veh, false, true, |_, _| {
            panic!("removed after successful release")
        }));

        // Confirmed gone also clears the pending release and drops the handle when `remove = true`.
        let states = Mutex::new(Some(HashMap::from([(veh, initial)])));
        assert!(!release_with(&states, veh, false, true, |_, _| {
            ReleaseOutcome::Retry
        }));
        assert!(release_with(&states, veh, false, true, |_, _| {
            ReleaseOutcome::EntityGone
        }));
        assert!(!states.lock().unwrap().as_ref().unwrap().contains_key(&veh));

        // Inactive entry with `remove = true` is cleaned up without writing.
        let inactive = CarInputState { active: false, engine_primed: true, ..Default::default() };
        let states = Mutex::new(Some(HashMap::from([(veh, inactive)])));
        assert!(!release_with(&states, veh, false, true, |_, _| {
            panic!("inactive vehicle must not write neutral inputs")
        }));
        assert!(!states.lock().unwrap().as_ref().unwrap().contains_key(&veh));
    }
}
