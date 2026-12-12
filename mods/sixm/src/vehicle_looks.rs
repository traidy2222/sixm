// Portions ported from GotTwoApples (https://github.com/TideOPL/GotTwoApples), crates/gottwoapples-game/src/vehicle/read.rs, crates/gottwoapples-game/src/vehicle/apply.rs, and mp/src/sync/vehicles.rs, by TideOPL and contributors, GPL-3.0-or-later.
//! Full vehicle appearance synchronization: mod kit, factory preset, and up to
//! 64 fitted `(slot_hash, item_hash)` mod items (paint, liveries, lightbars,
//! and body mods) across manually spawned, street-enrolled, parked, and moving
//! traffic vehicles.
//!
//! All mutating calls go through SixM's native invoker (`Mod::call`) guarded by
//! `Mod::native_exists` and a verified non-null `CVehicleModComp` read on the
//! same tick, strictly gated on road/bike classes so aircraft and boats never
//! touch road-only mod components.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use larp_mod_api::natives as n;
use larp_mod_api::{Args, Guid, Mod};
use larp_net::{Client, VehicleLooks};

// Verified 1.0.2.1 (`game_scarlett_master.exe`) vehicle mod and siren native hashes.
// Confidence: high — statically verified handler -> inner chains on 1.0.2.1:
// - `0x6641A3E95C5A9BCF`: `VEHICLE::_APPLY_VEHICLE_PRESET_BY_HASH` (handler 0x04A7E950 -> inner 0x04ABD8E0)
// - `0xF8D9720AB9633C40`: `VEHICLE::_ADD_MOD_ITEM_TO_VEHICLE` (handler 0x04A7E390 -> inner 0x04ABE000)
// - `0xBAF45734DD937C4E`: `VEHICLE::_REMOVE_MOD_ITEM_FROM_VEHICLE` (handler 0x04A8CF40 -> inner 0x04AA5360)
// - `0x2BD8340A7E0612F6`: `VEHICLE::IS_VEHICLE_SIREN_ON` (handler 0x04A8A7E0 -> inner 0x04AA6E70)
// - `0xBF8DB1700AE93DC1`: `VEHICLE::SET_VEHICLE_SIREN` (handler 0x04A94660 -> inner 0x04A9C510)
// - `0x23E82748BCEE97B8`: `VEHICLE::_SET_EMERGENCY_VEHICLE_SIREN_STATE` (handler 0x04A8F360 -> inner 0x04AA26A0)
const APPLY_PRESET: u64 = 0x6641_A3E9_5C5A_9BCF;
const ADD_MOD_ITEM: u64 = 0xF8D9_720A_B963_3C40;
const REMOVE_MOD_ITEM: u64 = 0xBAF4_5734_DD93_7C4E;
const IS_VEHICLE_SIREN_ON: u64 = 0x2BD8_340A_7E06_12F6;
const SET_VEHICLE_SIREN: u64 = 0xBF8D_B170_0AE9_3DC1;
const SET_EMERGENCY_SIREN_STATE: u64 = 0x23E8_2748_BCEE_97B8;

/// Poll interval while actively driving an owned vehicle.
pub const VEHICLE_LOOKS_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Slower poll interval for stationary/background owned vehicles once sent.
pub const VEHICLE_LOOKS_IDLE_POLL_INTERVAL: Duration = Duration::from_millis(2500);
/// Stability debounce window before emitting mid-drive mod/paint revisions.
pub const VEHICLE_LOOKS_DEBOUNCE: Duration = Duration::from_millis(400);
/// Coalescing window before re-sending the active vehicle's looks to newcomers.
pub const VEHICLE_LOOKS_NEWCOMER_RESEND_COALESCE: Duration = Duration::from_millis(250);
/// Retry interval while a remote copy's model, draw handler, or mod component streams in.
pub const VEHICLE_LOOKS_NOT_READY_RETRY: Duration = Duration::from_millis(250);
/// Maximum readiness checks before giving up on a copy's current looks version.
pub const VEHICLE_LOOKS_MAX_NOT_READY_TRIES: u8 = 40;
/// Retry interval after a partial/unconverged apply pass.
pub const VEHICLE_LOOKS_RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// Maximum apply passes per looks version on a live copy before logging once.
pub const VEHICLE_LOOKS_MAX_APPLY_TRIES: u8 = 5;

const MAX_LOCAL_VERSION_CACHE: usize = 256;
const MAX_APPLIES_PER_FRAME: u8 = 2;
const MAX_BACKGROUND_APPLIES_PER_FRAME: u8 = 1;

static FRAME_APPLIES: AtomicU8 = AtomicU8::new(0);
static FRAME_BG_APPLIES: AtomicU8 = AtomicU8::new(0);
static NEWCOMER_EPOCH: AtomicU64 = AtomicU64::new(0);
static NEWCOMER_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Resets the per-frame apply cap at the start of each game tick.
pub(crate) fn begin_frame() {
    FRAME_APPLIES.store(0, Ordering::Relaxed);
    FRAME_BG_APPLIES.store(0, Ordering::Relaxed);
}

/// Records that another player joined so active owned vehicles schedule a
/// coalesced newcomer resend without bumping their looks version.
pub(crate) fn note_newcomer_joined() {
    *NEWCOMER_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    NEWCOMER_EPOCH.fetch_add(1, Ordering::Release);
}

/// Clears session-scoped newcomer markers on connect/disconnect.
pub(crate) fn reset_session() {
    begin_frame();
    *NEWCOMER_AT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn current_newcomer() -> (u64, Option<Instant>) {
    let epoch = NEWCOMER_EPOCH.load(Ordering::Acquire);
    let at = *NEWCOMER_AT.lock().unwrap_or_else(|e| e.into_inner());
    (epoch, at)
}

fn take_frame_budget(priority: bool) -> bool {
    let total = FRAME_APPLIES.load(Ordering::Relaxed);
    if total >= MAX_APPLIES_PER_FRAME {
        return false;
    }
    if !priority && FRAME_BG_APPLIES.load(Ordering::Relaxed) >= MAX_BACKGROUND_APPLIES_PER_FRAME {
        return false;
    }
    FRAME_APPLIES.store(total + 1, Ordering::Relaxed);
    if !priority {
        FRAME_BG_APPLIES.fetch_add(1, Ordering::Relaxed);
    }
    true
}

/// Ordered preset/add/remove diff computed by [`plan_vehicle_looks_fit`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VehicleLooksFitPlan {
    pub preset: Option<u32>,
    pub add: Vec<u32>,
    pub remove: Vec<u32>,
}

impl VehicleLooksFitPlan {
    #[inline]
    pub fn is_done(&self) -> bool {
        self.preset.is_none() && self.add.is_empty() && self.remove.is_empty()
    }
}

/// Computes the exact preset/add/remove diff needed to make `have` match `want`.
///
/// - `add` preserves `want.parts` order (paint & livery first) and skips zero or
///   already-fitted items.
/// - `remove` only removes items when `!keep_extra && want.parts_complete` and
///   skips items whose non-zero slot will already be overwritten by an item in
///   `want.parts`.
/// - `preset` is scheduled when `want.preset != 0 && want.preset != have.preset`
///   and either parts differ, `want.parts` is empty, or the kit differs
///   (`want.kit != 0 && want.kit != have.kit`).
pub fn plan_vehicle_looks_fit(
    want: &VehicleLooks,
    have: &VehicleLooks,
    keep_extra: bool,
) -> VehicleLooksFitPlan {
    let mut add = Vec::new();
    for &(_, item) in &want.parts {
        if item != 0 && !have.parts.iter().any(|&(_, i)| i == item) && !add.contains(&item) {
            add.push(item);
        }
    }
    let mut remove = Vec::new();
    if !keep_extra && want.parts_complete {
        for &(slot, item) in &have.parts {
            let wanted = want
                .parts
                .iter()
                .any(|&(s, i)| i == item || (slot != 0 && s == slot));
            if item != 0 && !wanted && !remove.contains(&item) {
                remove.push(item);
            }
        }
    }
    let kit_differs = want.kit != 0 && want.kit != have.kit;
    let preset = if want.preset != 0
        && want.preset != have.preset
        && (!add.is_empty() || !remove.is_empty() || want.parts.is_empty() || kit_differs)
    {
        Some(want.preset)
    } else {
        None
    };
    VehicleLooksFitPlan {
        preset,
        add,
        remove,
    }
}

/// Detailed result of one [`apply_detailed`] pass on a live road/bike vehicle copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VehicleLooksApplyReport {
    pub comp: usize,
    pub kit_before: u32,
    pub kit_after: u32,
    pub preset_before: u32,
    pub preset_after: u32,
    pub preset_applied: bool,
    pub preset_native_missing: bool,
    pub items_added: usize,
    pub items_add_failed: usize,
    pub items_removed: usize,
    pub items_remove_failed: usize,
    pub remove_native_missing: bool,
    pub dirt_applied: bool,
    pub siren_reasserted: bool,
    pub remaining_missing: usize,
    pub remaining_extra: usize,
    pub converged: bool,
}

/// Outcome returned by [`apply_detailed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VehicleLooksApplyOutcome {
    /// Terminal skip (non-road class, invalid entity, or required natives unavailable).
    Skipped(&'static str),
    /// Copy is not ready yet (model streaming, draw handler missing, or mod component null).
    NotReady {
        model_loaded: bool,
        has_draw_handler: bool,
        has_mod_comp: bool,
    },
    /// Attempted apply (or confirmed already converged) against the live mod component.
    Applied(VehicleLooksApplyReport),
}

/// Reads a live road/bike vehicle's kit, preset, and fitted `(slot, item)` parts.
pub(crate) fn read(m: &Mod, car: Guid, model: u64) -> Option<VehicleLooks> {
    if !car.is_some() || model == 0 {
        return None;
    }
    if crate::flight::kind(m, model) != crate::flight::Kind::Ground {
        return None;
    }
    if crate::world::existence(m, car) != Some(true)
        || crate::world::model_of(m, car) != Some(model)
    {
        return None;
    }
    let snap = crate::paint_factory::inspect_mod_comp(car)?;
    if !snap.road_or_bike || snap.comp == 0 {
        return None;
    }
    let looks = VehicleLooks {
        version: 0,
        model,
        kit: snap.kit,
        preset: snap.preset,
        parts: snap.parts,
        parts_complete: snap.parts_complete,
        extras_mask: None,
        dirt_level: None,
    }
    .canonicalized();
    (!looks.is_empty()).then_some(looks)
}

fn snapshot_to_looks(model: u64, snap: &crate::paint_factory::ModCompSnapshot) -> VehicleLooks {
    VehicleLooks {
        version: 0,
        model,
        kit: snap.kit,
        preset: snap.preset,
        parts: snap.parts.clone(),
        parts_complete: snap.parts_complete,
        extras_mask: None,
        dirt_level: None,
    }
    .canonicalized()
}

/// Re-asserts an emergency vehicle's siren after a preset or lightbar mod item
/// mutates the vehicle's mod kit.
fn reassert_siren(m: &Mod, car: Guid, level: u32) -> bool {
    let mut called = false;
    if m.native_exists(SET_EMERGENCY_SIREN_STATE) {
        if m.call(
            SET_EMERGENCY_SIREN_STATE,
            &Args::new().guid(car).uint(level).uint(0).uint(0),
        )
        .is_some()
        {
            called = true;
        }
    }
    if m.native_exists(SET_VEHICLE_SIREN) {
        if m.call(SET_VEHICLE_SIREN, &Args::new().guid(car).bool(true))
            .is_some()
        {
            called = true;
        }
    }
    if m.native_exists(n::SET_SIREN_WITH_NO_DRIVER) {
        let _ = m.call(
            n::SET_SIREN_WITH_NO_DRIVER,
            &Args::new().guid(car).bool(true),
        );
    }
    called
}

/// Applies mod-kit preset, fitted parts (paint, livery, lightbar, body mods),
/// and optional dirt level to a live road/bike vehicle copy once its model,
/// draw handler, and mod component have loaded.
pub(crate) fn apply_detailed(
    m: &Mod,
    car: Guid,
    model: u64,
    want: &VehicleLooks,
    keep_extra: bool,
) -> VehicleLooksApplyOutcome {
    if !car.is_some() || model == 0 {
        return VehicleLooksApplyOutcome::Skipped("invalid vehicle handle or model");
    }
    if want.model != 0 && want.model != model {
        return VehicleLooksApplyOutcome::Skipped("looks model mismatch");
    }
    if crate::flight::kind(m, model) != crate::flight::Kind::Ground {
        return VehicleLooksApplyOutcome::Skipped("non-road vehicle class");
    }
    if !crate::paint_factory::looks_supported() {
        return VehicleLooksApplyOutcome::Skipped("mod component reader unavailable on this build");
    }
    if !m.native_exists(ADD_MOD_ITEM) {
        return VehicleLooksApplyOutcome::Skipped("add mod item native unavailable");
    }
    if crate::world::existence(m, car) != Some(true)
        || crate::world::model_of(m, car) != Some(model)
    {
        return VehicleLooksApplyOutcome::NotReady {
            model_loaded: false,
            has_draw_handler: false,
            has_mod_comp: false,
        };
    }

    let model_loaded = !m.native_exists(n::HAS_MODEL_LOADED)
        || m.call(n::HAS_MODEL_LOADED, &Args::new().u64(model))
            .is_some_and(|r| r.bool());
    let snap = crate::paint_factory::inspect_mod_comp(car);
    if let Some(ref s) = snap
        && !s.road_or_bike
    {
        return VehicleLooksApplyOutcome::Skipped("non-road vehicle class");
    }
    let has_draw_handler = snap.as_ref().is_some_and(|s| s.has_draw_handler);
    let has_mod_comp = snap.as_ref().is_some_and(|s| s.comp != 0);
    if !model_loaded || !has_draw_handler || !has_mod_comp {
        return VehicleLooksApplyOutcome::NotReady {
            model_loaded,
            has_draw_handler,
            has_mod_comp,
        };
    }
    let snap = snap.expect("checked has_mod_comp");
    let mut have = snapshot_to_looks(model, &snap);

    let mut report = VehicleLooksApplyReport {
        comp: snap.comp,
        kit_before: have.kit,
        kit_after: have.kit,
        preset_before: have.preset,
        preset_after: have.preset,
        ..VehicleLooksApplyReport::default()
    };

    let mut plan = plan_vehicle_looks_fit(want, &have, keep_extra);
    if plan.is_done() && want.dirt_level.is_none() {
        report.converged = true;
        return VehicleLooksApplyOutcome::Applied(report);
    }

    let siren_was_on = m.native_exists(IS_VEHICLE_SIREN_ON)
        && m.call(IS_VEHICLE_SIREN_ON, &Args::new().guid(car))
            .is_some_and(|r| r.bool());

    // 1. Preset first: sets kit (+0x2E0), preset (+0x2E4), kit tags (incl. "police"),
    //    removes non-preset items, and fits preset items (e.g. lightbar + livery).
    if let Some(preset) = plan.preset {
        if !m.native_exists(APPLY_PRESET) {
            report.preset_native_missing = true;
        } else {
            let _ = m.call(APPLY_PRESET, &Args::new().guid(car).uint(preset));
            report.preset_applied = true;

            // Re-check component and re-read fitted items after the preset changed them.
            let Some(updated_snap) = crate::paint_factory::inspect_mod_comp(car)
                .filter(|s| s.road_or_bike && s.comp != 0)
            else {
                return VehicleLooksApplyOutcome::NotReady {
                    model_loaded,
                    has_draw_handler,
                    has_mod_comp: false,
                };
            };
            have = snapshot_to_looks(model, &updated_snap);
            report.kit_after = have.kit;
            report.preset_after = have.preset;
            plan = plan_vehicle_looks_fit(want, &have, keep_extra);
        }
    }

    // 2. Fit missing mod items (each replaces whatever was previously in its slot).
    for &item in &plan.add {
        if m.call(ADD_MOD_ITEM, &Args::new().guid(car).uint(item))
            .is_some_and(|r| r.bool())
        {
            report.items_added += 1;
        } else {
            report.items_add_failed += 1;
        }
    }

    // 3. Remove extra mod items the owner's car does not have (only when `!keep_extra && complete`).
    if !plan.remove.is_empty() {
        if !m.native_exists(REMOVE_MOD_ITEM) {
            report.remove_native_missing = true;
        } else {
            for &item in &plan.remove {
                if m.call(REMOVE_MOD_ITEM, &Args::new().guid(car).uint(item))
                    .is_some_and(|r| r.bool())
                {
                    report.items_removed += 1;
                } else {
                    report.items_remove_failed += 1;
                }
            }
        }
    }

    // 4. Optional dirt level (`0..=255` -> `0.0..=1.0`) when supplied.
    if let Some(dirt_u8) = want.dirt_level
        && m.native_exists(n::SET_VEHICLE_DIRT_LEVEL)
        && m.call(
            n::SET_VEHICLE_DIRT_LEVEL,
            &Args::new()
                .guid(car)
                .float((f32::from(dirt_u8) / 255.0).clamp(0.0, 1.0)),
        )
        .is_some()
    {
        report.dirt_applied = true;
    }

    // 5. Re-assert siren after a preset or lightbar item mutation.
    if (report.preset_applied || report.items_added > 0) && siren_was_on {
        report.siren_reasserted = reassert_siren(m, car, 1);
    }

    // 6. Post-apply readback to verify convergence and report any remaining gaps.
    if let Some(after_snap) =
        crate::paint_factory::inspect_mod_comp(car).filter(|s| s.road_or_bike && s.comp != 0)
    {
        let after = snapshot_to_looks(model, &after_snap);
        report.kit_after = after.kit;
        report.preset_after = after.preset;
        let rem_plan = plan_vehicle_looks_fit(want, &after, keep_extra);
        report.remaining_missing = rem_plan.add.len();
        report.remaining_extra = rem_plan.remove.len();
        report.converged = rem_plan.add.is_empty() && rem_plan.remove.is_empty();
    } else {
        report.remaining_missing = plan.add.len();
        report.remaining_extra = plan.remove.len();
        report.converged = false;
    }

    VehicleLooksApplyOutcome::Applied(report)
}

/// Pure local vehicle looks poller, debounced change detector, and newcomer re-sender.
///
/// Emits immediately on first non-empty reading for a vehicle, debounces rapid
/// mod/paint edits while driving, never sends unchanged looks on the fast state
/// path, and maintains a monotonic per-object version counter across brief
/// exits/re-entries and ownership handoffs.
#[derive(Clone, Debug)]
pub struct LocalVehicleLooksTracker {
    poll_interval: Duration,
    debounce: Duration,
    active_object_id: Option<u32>,
    active_model: u64,
    next_poll_at: Option<Instant>,
    versions: HashMap<u32, u32>,
    last_sent_canon: Option<VehicleLooks>,
    last_sent_wire: Option<VehicleLooks>,
    pending_change: Option<(VehicleLooks, Instant)>,
    newcomer_resend_at: Option<Instant>,
}

impl Default for LocalVehicleLooksTracker {
    fn default() -> Self {
        Self::new(VEHICLE_LOOKS_POLL_INTERVAL, VEHICLE_LOOKS_DEBOUNCE)
    }
}

impl LocalVehicleLooksTracker {
    pub fn new(poll_interval: Duration, debounce: Duration) -> Self {
        Self {
            poll_interval,
            debounce,
            active_object_id: None,
            active_model: 0,
            next_poll_at: None,
            versions: HashMap::new(),
            last_sent_canon: None,
            last_sent_wire: None,
            pending_change: None,
            newcomer_resend_at: None,
        }
    }

    /// Updates polling interval (e.g. faster while locally driven, slower when parked/idle).
    pub fn set_poll_interval(&mut self, interval: Duration) {
        self.poll_interval = interval;
    }

    /// Seeds version tracking from the server's retained `NetObject::looks` baseline
    /// so ownership handoffs never regress `version` or re-send unchanged looks.
    pub fn sync_baseline(&mut self, object_id: u32, baseline: Option<&VehicleLooks>) {
        let Some(base) = baseline else { return };
        let entry = self.versions.entry(object_id).or_insert(0);
        if base.version > *entry {
            *entry = base.version;
        }
        if self.active_object_id != Some(object_id) && self.last_sent_canon.is_none() {
            let mut canon = base.canonicalized();
            canon.version = 0;
            self.active_object_id = Some(object_id);
            self.active_model = base.model;
            self.last_sent_canon = Some(canon);
            self.last_sent_wire = Some(base.clone());
        }
    }

    /// Clears active-vehicle polling state when the local player leaves the driver
    /// seat while preserving per-object monotonic version numbers.
    pub fn on_leave_driver_seat(&mut self) {
        self.active_object_id = None;
        self.active_model = 0;
        self.next_poll_at = None;
        self.last_sent_canon = None;
        self.last_sent_wire = None;
        self.pending_change = None;
        self.newcomer_resend_at = None;
    }

    /// Latest transmitted looks snapshot for the currently tracked vehicle, if any.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub fn last_sent(&self) -> Option<&VehicleLooks> {
        self.last_sent_wire.as_ref()
    }

    /// Returns `true` when it is time to poll the local vehicle's mod component.
    #[inline]
    pub fn poll_due(&self, object_id: Option<u32>, now: Instant) -> bool {
        if object_id.is_some() && self.active_object_id != object_id {
            return true;
        }
        self.next_poll_at.is_none_or(|t| now >= t)
    }

    /// Schedules a coalesced re-send (same version) when a newcomer joins the session.
    pub fn on_newcomer_joined(&mut self, now: Instant) {
        if self.last_sent_wire.is_some() && self.newcomer_resend_at.is_none() {
            self.newcomer_resend_at = Some(now + VEHICLE_LOOKS_NEWCOMER_RESEND_COALESCE);
        }
    }

    /// Returns a due newcomer re-send payload without bumping `version`.
    pub fn take_newcomer_resend(&mut self, now: Instant) -> Option<VehicleLooks> {
        let due = self.newcomer_resend_at?;
        if now < due {
            return None;
        }
        self.newcomer_resend_at = None;
        self.last_sent_wire.clone()
    }

    fn next_version(&mut self, object_id: u32) -> u32 {
        if self.versions.len() >= MAX_LOCAL_VERSION_CACHE && !self.versions.contains_key(&object_id)
        {
            self.versions.clear();
        }
        let slot = self.versions.entry(object_id).or_insert(0);
        *slot = slot.wrapping_add(1).max(1);
        *slot
    }

    /// Feeds one live [`VehicleLooks`] reading for `(object_id, model)` at `now`.
    ///
    /// - First non-empty reading for a vehicle emits immediately.
    /// - Subsequent changes emit once after remaining stable for [`Self::debounce`].
    /// - Unchanged or transient all-empty readings return `None`.
    pub fn observe(
        &mut self,
        object_id: u32,
        model: u64,
        reading: &VehicleLooks,
        now: Instant,
    ) -> Option<VehicleLooks> {
        self.next_poll_at = Some(now + self.poll_interval);
        if object_id == 0 || model == 0 {
            return None;
        }
        let mut canon = reading.canonicalized();
        canon.version = 0;
        canon.model = model;
        if canon.is_empty() {
            return None;
        }

        let switched_vehicle =
            self.active_object_id != Some(object_id) || self.active_model != model;
        if switched_vehicle || self.last_sent_canon.is_none() {
            let ver = self.next_version(object_id);
            let mut wire = canon.clone();
            wire.version = ver;
            self.active_object_id = Some(object_id);
            self.active_model = model;
            self.last_sent_canon = Some(canon);
            self.last_sent_wire = Some(wire.clone());
            self.pending_change = None;
            self.newcomer_resend_at = None;
            return Some(wire);
        }

        if self.last_sent_canon.as_ref() == Some(&canon) {
            self.pending_change = None;
            return None;
        }

        match &self.pending_change {
            Some((prev_pending, since)) if prev_pending == &canon => {
                if now.saturating_duration_since(*since) >= self.debounce {
                    let ver = self.next_version(object_id);
                    let mut wire = canon.clone();
                    wire.version = ver;
                    self.last_sent_canon = Some(canon);
                    self.last_sent_wire = Some(wire.clone());
                    self.pending_change = None;
                    self.newcomer_resend_at = None;
                    Some(wire)
                } else {
                    None
                }
            }
            _ => {
                if self.debounce.is_zero() {
                    let ver = self.next_version(object_id);
                    let mut wire = canon.clone();
                    wire.version = ver;
                    self.last_sent_canon = Some(canon);
                    self.last_sent_wire = Some(wire.clone());
                    self.pending_change = None;
                    self.newcomer_resend_at = None;
                    Some(wire)
                } else {
                    self.pending_change = Some((canon, now));
                    None
                }
            }
        }
    }
}

/// Result of recording one [`VehicleLooksApplyOutcome`] on a [`RemoteVehicleLooksState`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteLooksStepResult {
    /// `true` when preset/items were fitted and siren state should re-assert immediately
    /// (police lightbars must be fitted before `_SET_EMERGENCY_VEHICLE_SIREN_STATE` takes).
    pub reset_siren: bool,
    /// Single diagnostic log line emitted on convergence, terminal failure, or skip
    /// (`None` during normal retries so logs never spam).
    pub log_line: Option<String>,
    pub counted_applied: bool,
    pub counted_failed: bool,
}

/// Per-copy receiver/apply controller for remote [`VehicleLooks`] snapshots.
#[derive(Clone, Debug, Default)]
pub struct RemoteVehicleLooksState {
    bound_guid: Option<Guid>,
    desired: Option<VehicleLooks>,
    desired_owner: u32,
    applied_version: Option<u32>,
    apply_tries: u8,
    not_ready_tries: u8,
    next_try_at: Option<Instant>,
    done: bool,
    logged_terminal: bool,
}

impl RemoteVehicleLooksState {
    #[inline]
    pub fn desired(&self) -> Option<&VehicleLooks> {
        self.desired.as_ref()
    }

    #[inline]
    pub const fn applied_version(&self) -> Option<u32> {
        self.applied_version
    }

    #[inline]
    pub const fn is_done(&self) -> bool {
        self.done
    }

    /// Resets apply progress automatically whenever the local copy handle changes
    /// (spawn, respawn, or vehicle replacement).
    pub fn sync_entity(&mut self, car: Guid) {
        if self.bound_guid != Some(car) {
            self.bound_guid = Some(car);
            self.reset_for_spawn();
        }
    }

    /// Ingests an incoming [`VehicleLooks`] from `owner_id`. Returns `true` if the
    /// look is newer (or from a new owner / model) and arms application on the copy.
    pub fn accept(&mut self, owner_id: u32, looks: VehicleLooks) -> bool {
        if looks.version == 0 || looks.model == 0 {
            return false;
        }
        let is_newer = match &self.desired {
            None => true,
            Some(prev) => {
                owner_id != self.desired_owner
                    || looks.model != prev.model
                    || looks.version > prev.version
            }
        };
        if !is_newer {
            return false;
        }
        self.desired = Some(looks);
        self.desired_owner = owner_id;
        self.apply_tries = 0;
        self.not_ready_tries = 0;
        self.next_try_at = None;
        self.done = false;
        self.logged_terminal = false;
        true
    }

    /// Resets apply progress after a spawn, respawn, or replacement while keeping
    /// `desired` so the newly materialized copy immediately receives its looks.
    pub fn reset_for_spawn(&mut self) {
        self.applied_version = None;
        self.apply_tries = 0;
        self.not_ready_tries = 0;
        self.next_try_at = None;
        self.done = false;
        self.logged_terminal = false;
    }

    /// Returns `true` when an apply pass is due for a live copy of `copy_model` at `now`.
    pub fn is_due(&self, copy_model: u64, now: Instant) -> bool {
        if self.done {
            return false;
        }
        let Some(ref want) = self.desired else {
            return false;
        };
        if want.model != 0 && copy_model != 0 && want.model != copy_model {
            return false;
        }
        self.next_try_at.is_none_or(|t| now >= t)
    }

    /// Processes the outcome of one [`apply_detailed`] pass and updates retry/log state.
    pub fn record_outcome(
        &mut self,
        object_id: u32,
        outcome: VehicleLooksApplyOutcome,
        now: Instant,
    ) -> RemoteLooksStepResult {
        let mut res = RemoteLooksStepResult::default();
        let (ver, want_summary) = match &self.desired {
            Some(w) => {
                let [p1, p2, p3, trim, livery] = w.paint_and_livery();
                (
                    w.version,
                    format!(
                        "v={} kit={:#x} preset={:#x} parts={} paint={p1:#x}/{p2:#x}/{p3:#x} trim={trim:#x} livery={livery:#x}",
                        w.version,
                        w.kit,
                        w.preset,
                        w.parts.len(),
                    ),
                )
            }
            None => (0, "none".to_owned()),
        };

        match outcome {
            VehicleLooksApplyOutcome::Skipped(reason) => {
                self.done = true;
                if !self.logged_terminal {
                    self.logged_terminal = true;
                    res.counted_failed = true;
                    res.log_line = Some(format!(
                        "vehicle_looks: object {object_id} skipped ({want_summary}): {reason}"
                    ));
                }
            }
            VehicleLooksApplyOutcome::NotReady {
                model_loaded,
                has_draw_handler,
                has_mod_comp,
            } => {
                self.not_ready_tries = self.not_ready_tries.saturating_add(1);
                if self.not_ready_tries >= VEHICLE_LOOKS_MAX_NOT_READY_TRIES {
                    self.done = true;
                    if !self.logged_terminal {
                        self.logged_terminal = true;
                        res.counted_failed = true;
                        res.log_line = Some(format!(
                            "vehicle_looks: object {object_id} failed ({want_summary}): copy never became ready after {} checks (model_loaded={model_loaded} draw_handler={has_draw_handler} mod_comp={has_mod_comp})",
                            self.not_ready_tries
                        ));
                    }
                } else {
                    self.next_try_at = Some(now + VEHICLE_LOOKS_NOT_READY_RETRY);
                }
            }
            VehicleLooksApplyOutcome::Applied(report) => {
                self.apply_tries = self.apply_tries.saturating_add(1);
                res.reset_siren = report.preset_applied || report.items_added > 0;
                if report.converged {
                    self.done = true;
                    self.applied_version = Some(ver);
                    if !self.logged_terminal {
                        self.logged_terminal = true;
                        res.counted_applied = true;
                        let mut fail_notes = Vec::new();
                        if report.preset_native_missing {
                            fail_notes.push("preset_native_missing".to_owned());
                        }
                        if report.remove_native_missing {
                            fail_notes.push("remove_native_missing".to_owned());
                        }
                        if report.items_add_failed > 0 {
                            fail_notes.push(format!("add_failed={}", report.items_add_failed));
                        }
                        if report.items_remove_failed > 0 {
                            fail_notes.push(format!("rem_failed={}", report.items_remove_failed));
                        }
                        let fail_suffix = if fail_notes.is_empty() {
                            String::new()
                        } else {
                            format!(" failed=[{}]", fail_notes.join(", "))
                        };
                        res.log_line = Some(format!(
                            "vehicle_looks: object {object_id} applied ({want_summary}): kit={:#x}->{:#x} preset={:#x}->{:#x} (applied={}) added={} removed={} dirt={} siren_reasserted={} tries={}{fail_suffix}",
                            report.kit_before,
                            report.kit_after,
                            report.preset_before,
                            report.preset_after,
                            u8::from(report.preset_applied),
                            report.items_added,
                            report.items_removed,
                            u8::from(report.dirt_applied),
                            u8::from(report.siren_reasserted),
                            self.apply_tries,
                        ));
                    }
                } else if self.apply_tries >= VEHICLE_LOOKS_MAX_APPLY_TRIES {
                    self.done = true;
                    if !self.logged_terminal {
                        self.logged_terminal = true;
                        res.counted_failed = true;
                        res.log_line = Some(format!(
                            "vehicle_looks: object {object_id} partial/failed ({want_summary}): kit={:#x}->{:#x} preset={:#x}->{:#x} (applied={} native_missing={}) added={} add_failed={} removed={} rem_failed={} rem_native_missing={} remaining_missing={} remaining_extra={} after {} tries",
                            report.kit_before,
                            report.kit_after,
                            report.preset_before,
                            report.preset_after,
                            u8::from(report.preset_applied),
                            u8::from(report.preset_native_missing),
                            report.items_added,
                            report.items_add_failed,
                            report.items_removed,
                            report.items_remove_failed,
                            u8::from(report.remove_native_missing),
                            report.remaining_missing,
                            report.remaining_extra,
                            self.apply_tries,
                        ));
                    }
                } else {
                    self.next_try_at = Some(now + VEHICLE_LOOKS_RETRY_INTERVAL);
                }
            }
        }
        res
    }
}

/// Polls an owned vehicle's looks (with debounced mid-drive change detection and
/// coalesced newcomer resends) and sends updates over `client`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn drive_local(
    m: &Mod,
    client: &Client,
    tracker: &mut LocalVehicleLooksTracker,
    newcomer_seen: &mut u64,
    object_id: u32,
    car: Guid,
    model: u64,
    baseline: Option<&VehicleLooks>,
    active_driver: bool,
) {
    let now = Instant::now();
    tracker.sync_baseline(object_id, baseline);
    tracker.set_poll_interval(if active_driver || baseline.is_none() {
        VEHICLE_LOOKS_POLL_INTERVAL
    } else {
        VEHICLE_LOOKS_IDLE_POLL_INTERVAL
    });

    if active_driver || baseline.is_none() {
        let (epoch, at) = current_newcomer();
        if epoch != *newcomer_seen {
            *newcomer_seen = epoch;
            if let Some(joined_at) = at {
                tracker.on_newcomer_joined(joined_at);
            }
        }
        if let Some(resend) = tracker.take_newcomer_resend(now) {
            client.vehicle_looks(object_id, resend);
        }
    }

    if tracker.poll_due(Some(object_id), now)
        && let Some(reading) = read(m, car, model)
        && let Some(wire) = tracker.observe(object_id, model, &reading, now)
    {
        client.vehicle_looks(object_id, wire);
    }
}

/// Drives remote looks application on a live vehicle copy (manual, street, parked,
/// or moving traffic) with readiness retries, readback convergence, and per-frame
/// apply throttling.
#[allow(clippy::too_many_arguments)]
pub(crate) fn drive_remote(
    m: &Mod,
    state: &mut RemoteVehicleLooksState,
    object_id: u32,
    owner_id: u32,
    car: Guid,
    model: u64,
    looks: &VehicleLooks,
    priority: bool,
) -> RemoteLooksStepResult {
    let now = Instant::now();
    state.sync_entity(car);
    state.accept(owner_id, looks.clone());
    if !state.is_due(model, now) || !take_frame_budget(priority) {
        return RemoteLooksStepResult::default();
    }
    let Some(want) = state.desired().cloned() else {
        return RemoteLooksStepResult::default();
    };
    let outcome = apply_detailed(m, car, model, &want, false);
    let step = state.record_outcome(object_id, outcome, now);
    if let Some(ref line) = step.log_line {
        m.log(line);
    }
    step
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_net::{
        VEHICLE_LOOKS_SLOT_LIVERY, VEHICLE_LOOKS_SLOT_PAINT_PRIMARY,
        VEHICLE_LOOKS_SLOT_PAINT_SECONDARY,
    };

    fn make_looks(kit: u32, preset: u32, parts: Vec<(u32, u32)>) -> VehicleLooks {
        VehicleLooks {
            version: 0,
            model: 0x1234,
            kit,
            preset,
            parts,
            parts_complete: true,
            extras_mask: None,
            dirt_level: None,
        }
        .canonicalized()
    }

    #[test]
    fn plan_fit_applies_preset_first_adds_missing_and_removes_unwanted_extras() {
        let want = make_looks(
            0x100,
            0x200,
            vec![
                (VEHICLE_LOOKS_SLOT_PAINT_PRIMARY, 0xA1),
                (VEHICLE_LOOKS_SLOT_LIVERY, 0xB1),
                (0x8cb8_1681, 0xC1),
            ],
        );
        let have = make_looks(
            0x100,
            0x199,
            vec![
                (VEHICLE_LOOKS_SLOT_PAINT_PRIMARY, 0xA0), // overwritten by 0xA1 -> not removed
                (0x9999, 0xD9),                           // extra slot -> removed
            ],
        );
        let plan = plan_vehicle_looks_fit(&want, &have, false);
        assert_eq!(plan.preset, Some(0x200));
        assert_eq!(plan.add, vec![0xA1, 0xB1, 0xC1]);
        assert_eq!(plan.remove, vec![0xD9]);
        assert!(!plan.is_done());

        // `keep_extra = true` or `parts_complete = false` suppresses removals.
        let keep_plan = plan_vehicle_looks_fit(&want, &have, true);
        assert!(keep_plan.remove.is_empty());
        let mut partial_want = want.clone();
        partial_want.parts_complete = false;
        assert!(
            plan_vehicle_looks_fit(&partial_want, &have, false)
                .remove
                .is_empty()
        );

        // Identical looks converge cleanly with no preset/add/remove work.
        let done = plan_vehicle_looks_fit(&want, &want, false);
        assert!(done.is_done());
    }

    #[test]
    fn plan_fit_triggers_preset_when_kit_differs_even_with_same_parts() {
        let want = make_looks(0x200, 0x555, vec![(VEHICLE_LOOKS_SLOT_LIVERY, 0xB1)]);
        let have = make_looks(0x100, 0x444, vec![(VEHICLE_LOOKS_SLOT_LIVERY, 0xB1)]);
        let plan = plan_vehicle_looks_fit(&want, &have, false);
        assert_eq!(plan.preset, Some(0x555));
        assert!(plan.add.is_empty());
        assert!(plan.remove.is_empty());
    }

    #[test]
    fn local_tracker_debounces_mid_drive_changes_resends_to_newcomers_and_keeps_monotonic_versions()
    {
        let t0 = Instant::now();
        let mut tracker = LocalVehicleLooksTracker::default();
        let id = 42;
        let model = 0x3d45_e1e6_9ec0_9232;

        let stock = make_looks(0x10, 0x20, vec![(VEHICLE_LOOKS_SLOT_PAINT_PRIMARY, 0x1001)]);
        let repainted_a = make_looks(0x10, 0x20, vec![(VEHICLE_LOOKS_SLOT_PAINT_PRIMARY, 0x1002)]);
        let repainted_b = make_looks(
            0x10,
            0x20,
            vec![
                (VEHICLE_LOOKS_SLOT_PAINT_PRIMARY, 0x1002),
                (VEHICLE_LOOKS_SLOT_PAINT_SECONDARY, 0x2002),
            ],
        );

        // 1. First non-empty reading emits immediately as v1.
        assert!(tracker.poll_due(Some(id), t0));
        let v1 = tracker
            .observe(id, model, &stock, t0)
            .expect("first look emits");
        assert_eq!(v1.version, 1);
        assert!(!tracker.poll_due(Some(id), t0 + Duration::from_millis(100)));
        assert!(tracker.poll_due(Some(id), t0 + VEHICLE_LOOKS_POLL_INTERVAL));

        // 2. Unchanged reading emits nothing.
        assert!(
            tracker
                .observe(id, model, &stock, t0 + Duration::from_millis(500))
                .is_none()
        );

        // 3. Rapid mid-drive change starts debounce, flickering resets debounce timer.
        let t1 = t0 + Duration::from_millis(1000);
        assert!(tracker.observe(id, model, &repainted_a, t1).is_none());
        let t2 = t1 + Duration::from_millis(200);
        assert!(tracker.observe(id, model, &repainted_b, t2).is_none());
        // Not stable for full debounce yet.
        assert!(
            tracker
                .observe(id, model, &repainted_b, t2 + Duration::from_millis(300))
                .is_none()
        );
        // Stable for >= 400 ms -> emits v2.
        let v2 = tracker
            .observe(id, model, &repainted_b, t2 + VEHICLE_LOOKS_DEBOUNCE)
            .expect("debounced change emits");
        assert_eq!(v2.version, 2);
        assert_eq!(v2.parts, repainted_b.parts);
        assert_eq!(tracker.last_sent(), Some(&v2));

        // 4. Newcomer join schedules coalesced resend with SAME version (v2).
        let join_at = t0 + Duration::from_secs(3);
        tracker.on_newcomer_joined(join_at);
        assert!(
            tracker
                .take_newcomer_resend(join_at + Duration::from_millis(100))
                .is_none()
        );
        let resend = tracker
            .take_newcomer_resend(join_at + VEHICLE_LOOKS_NEWCOMER_RESEND_COALESCE)
            .expect("coalesced newcomer resend fires");
        assert_eq!(resend, v2);
        assert!(
            tracker
                .take_newcomer_resend(join_at + Duration::from_secs(1))
                .is_none()
        );

        // 5. Leaving and re-entering preserves monotonic version (v3).
        tracker.on_leave_driver_seat();
        let v3 = tracker
            .observe(id, model, &repainted_b, t0 + Duration::from_secs(5))
            .expect("re-entry emits v3");
        assert_eq!(v3.version, 3);

        // 6. Ownership handoff baseline seeding keeps versions monotonic on a fresh tracker.
        let mut new_owner = LocalVehicleLooksTracker::default();
        new_owner.sync_baseline(id, Some(&v3));
        assert!(
            new_owner
                .observe(id, model, &repainted_b, t0 + Duration::from_secs(6))
                .is_none()
        );
        assert!(
            new_owner
                .observe(id, model, &stock, t0 + Duration::from_secs(7))
                .is_none()
        );
        let v4 = new_owner
            .observe(
                id,
                model,
                &stock,
                t0 + Duration::from_secs(7) + VEHICLE_LOOKS_DEBOUNCE,
            )
            .expect("handoff owner revision emits v4");
        assert_eq!(v4.version, 4);
    }

    #[test]
    fn remote_state_handles_readiness_retries_convergence_siren_reset_and_respawn() {
        let t0 = Instant::now();
        let mut remote = RemoteVehicleLooksState::default();
        let cop_model = 0xC09_0001;
        let car1 = Guid { low: 1, high: 100 };
        let car2 = Guid { low: 1, high: 200 };
        let mut want = make_looks(0x77, 0x88, vec![(VEHICLE_LOOKS_SLOT_LIVERY, 0xAAAA_0002)]);
        want.version = 1;
        want.model = cop_model;

        remote.sync_entity(car1);
        assert!(remote.accept(2, want.clone()));
        // Duplicate same version from same owner is ignored.
        assert!(!remote.accept(2, want.clone()));
        assert!(remote.is_due(cop_model, t0));

        // 1. NotReady schedules 250 ms retry without logging or resetting siren.
        let nr = remote.record_outcome(
            9,
            VehicleLooksApplyOutcome::NotReady {
                model_loaded: false,
                has_draw_handler: false,
                has_mod_comp: false,
            },
            t0,
        );
        assert!(nr.log_line.is_none());
        assert!(!nr.reset_siren);
        assert!(!remote.is_done());
        assert!(!remote.is_due(cop_model, t0 + Duration::from_millis(100)));
        assert!(remote.is_due(cop_model, t0 + VEHICLE_LOOKS_NOT_READY_RETRY));

        // 2. Converged preset apply marks done, triggers siren reset, and logs once.
        let report = VehicleLooksApplyReport {
            comp: 0x1000_0000,
            kit_before: 0,
            kit_after: 0x77,
            preset_before: 0,
            preset_after: 0x88,
            preset_applied: true,
            items_added: 1,
            siren_reasserted: true,
            converged: true,
            ..VehicleLooksApplyReport::default()
        };
        let step = remote.record_outcome(
            9,
            VehicleLooksApplyOutcome::Applied(report),
            t0 + VEHICLE_LOOKS_NOT_READY_RETRY,
        );
        assert!(step.reset_siren);
        assert!(step.counted_applied);
        assert!(!step.counted_failed);
        assert_eq!(remote.applied_version(), Some(1));
        assert!(remote.is_done());
        let line = step.log_line.expect("logs applied summary");
        assert!(
            line.contains("applied") && line.contains("siren_reasserted=1"),
            "{line}"
        );

        // 3. Respawning the copy (new Guid) re-arms apply for the retained desired looks.
        remote.sync_entity(car2);
        assert!(!remote.is_done());
        assert!(remote.is_due(cop_model, t0 + Duration::from_secs(1)));

        // 4. Exhausted partial retries log exactly once and stop retrying.
        let mut fail_state = RemoteVehicleLooksState::default();
        fail_state.accept(2, want);
        let partial = VehicleLooksApplyReport {
            items_add_failed: 1,
            remaining_missing: 1,
            converged: false,
            ..VehicleLooksApplyReport::default()
        };
        let mut t = t0;
        for idx in 0..VEHICLE_LOOKS_MAX_APPLY_TRIES {
            let s = fail_state.record_outcome(9, VehicleLooksApplyOutcome::Applied(partial), t);
            if idx + 1 < VEHICLE_LOOKS_MAX_APPLY_TRIES {
                assert!(!fail_state.is_done());
                assert!(s.log_line.is_none());
            } else {
                assert!(fail_state.is_done());
                assert!(s.counted_failed);
                assert!(s.log_line.is_some());
            }
            t += VEHICLE_LOOKS_RETRY_INTERVAL;
        }
        // No double-logging on subsequent terminal outcome.
        assert!(
            fail_state
                .record_outcome(9, VehicleLooksApplyOutcome::Skipped("non-road"), t)
                .log_line
                .is_none()
        );
    }

    #[test]
    fn frame_budget_caps_background_and_total_applies_per_frame() {
        begin_frame();
        assert!(take_frame_budget(false));
        // Second background apply in the same frame is deferred, while a priority car still fits.
        assert!(!take_frame_budget(false));
        assert!(take_frame_budget(true));
        // Total per-frame cap reached.
        assert!(!take_frame_budget(true));
        begin_frame();
        assert!(take_frame_budget(true));
        assert!(take_frame_budget(true));
        assert!(!take_frame_budget(false));
    }
}
