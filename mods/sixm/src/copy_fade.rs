//! Gentle alpha fade-in and fade-out for vehicle copies and their occupants.
//!
//! Controlled by `mod sixm copyfade [on|off]`, default OFF and in-memory only.
//! While OFF and empty, no entity alpha natives are called and every creation
//! and retirement runs unchanged.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use larp_mod_api::natives as n;
use larp_mod_api::{Args, Guid, Mod, game};

use crate::world;

/// How long a new copy fades from alpha 0 to full opacity.
pub(crate) const FADE_IN_DURATION: Duration = Duration::from_millis(500);
/// How long a retiring copy fades from full opacity to alpha 0 before hiding.
pub(crate) const FADE_OUT_DURATION: Duration = Duration::from_millis(400);
/// Only fade out copies within this distance (m) of the local player.
pub(crate) const FADE_OUT_RANGE_M: f32 = 150.0;
/// Maximum number of concurrently tracked fading entities.
pub(crate) const MAX_TRACKED: usize = 64;
/// Discrete alpha steps across a full fade (avoids calling natives every frame).
const STEPS: u8 = 8;
/// How far past its duration a tracked fade may linger before the audit resets it.
pub(crate) const OVERDUE_SLACK: Duration = Duration::from_millis(1000);
/// How often counters are logged while enabled.
const LOG_EVERY: Duration = Duration::from_secs(30);
/// Maximum occupant ped handles recorded with a single vehicle fade.
const MAX_OCCUPANTS: usize = 8;

static ENABLED: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dir {
    In,
    Out,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Active,
    /// Fade-out reached alpha 0; waiting for `puppets::bury` to run `hide_car`.
    ReadyToHide,
}

#[derive(Clone, Debug)]
struct Entry {
    entity: Guid,
    dir: Dir,
    phase: Phase,
    start: Instant,
    duration: Duration,
    start_alpha: i32,
    last_alpha: Option<i32>,
    occupants: Vec<Guid>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counters {
    pub faded_in: u64,
    pub faded_out: u64,
    pub skipped_full: u64,
    pub skipped_unseen: u64,
    pub interrupted: u64,
    pub audit_resets: u64,
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    counters: Counters,
    last_log: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State {
    entries: Vec::new(),
    counters: Counters {
        faded_in: 0,
        faded_out: 0,
        skipped_full: 0,
        skipped_unseen: 0,
        interrupted: 0,
        audit_resets: 0,
    },
    last_log: None,
});

fn lock() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

fn sync_active(len: usize) {
    ACTIVE.store(len, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FadeInCtx {
    pub enabled: bool,
    pub is_local_or_owned: bool,
    pub player_in_or_entering: bool,
    pub active_count: usize,
    pub cap: usize,
    pub already_tracked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FadeInDecision {
    Off,
    RefusedProtected,
    SkipFull,
    AlreadyTracked,
    Start,
}

pub(crate) fn should_fade_in(ctx: FadeInCtx) -> FadeInDecision {
    if !ctx.enabled {
        return FadeInDecision::Off;
    }
    if ctx.is_local_or_owned || ctx.player_in_or_entering {
        return FadeInDecision::RefusedProtected;
    }
    if ctx.already_tracked {
        return FadeInDecision::AlreadyTracked;
    }
    if ctx.active_count >= ctx.cap {
        return FadeInDecision::SkipFull;
    }
    FadeInDecision::Start
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FadeOutCtx {
    pub enabled: bool,
    pub urgent: bool,
    pub is_local_or_owned: bool,
    pub player_in_or_entering: bool,
    pub distance_m: Option<f32>,
    pub on_screen: Option<bool>,
    pub active_count: usize,
    pub cap: usize,
    pub already_fading_out: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FadeOutDecision {
    Off,
    Immediate,
    SkipUnseen,
    SkipFull,
    AlreadyFading,
    Start,
}

pub(crate) fn should_fade_out(ctx: FadeOutCtx) -> FadeOutDecision {
    if !ctx.enabled {
        return FadeOutDecision::Off;
    }
    if ctx.urgent || ctx.is_local_or_owned || ctx.player_in_or_entering {
        return FadeOutDecision::Immediate;
    }
    if ctx.already_fading_out {
        return FadeOutDecision::AlreadyFading;
    }
    if ctx.distance_m.is_none_or(|d| !d.is_finite() || d > FADE_OUT_RANGE_M)
        || ctx.on_screen != Some(true)
    {
        return FadeOutDecision::SkipUnseen;
    }
    if ctx.active_count >= ctx.cap {
        return FadeOutDecision::SkipFull;
    }
    FadeOutDecision::Start
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TickAction {
    DropGone,
    InterruptReset,
    AuditReset,
    FinishIn,
    MarkReadyToHide,
    Step(i32),
    Wait,
}

/// Computes the quantized alpha (0..=255) and whether the fade duration has elapsed.
pub(crate) fn stepped_alpha(dir: Dir, start_alpha: i32, elapsed: Duration, duration: Duration) -> (i32, bool) {
    if elapsed >= duration || duration.is_zero() {
        return match dir {
            Dir::In => (255, true),
            Dir::Out => (0, true),
        };
    }
    let frac = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    let step = (frac * f32::from(STEPS)).round().clamp(0.0, f32::from(STEPS)) as i32;
    let steps = i32::from(STEPS);
    let from = start_alpha.clamp(0, 255);
    let alpha = match dir {
        Dir::In => from + (255 - from) * step / steps,
        Dir::Out => from * (steps - step) / steps,
    };
    (alpha, false)
}

pub(crate) fn tick_action(
    dir: Dir,
    ready_to_hide: bool,
    start_alpha: i32,
    elapsed: Duration,
    duration: Duration,
    exists: Option<bool>,
    protected: bool,
) -> TickAction {
    if exists == Some(false) {
        return TickAction::DropGone;
    }
    if protected {
        return TickAction::InterruptReset;
    }
    if elapsed >= duration.saturating_add(OVERDUE_SLACK) {
        return TickAction::AuditReset;
    }
    if exists.is_none() {
        return TickAction::Wait;
    }
    if ready_to_hide {
        return TickAction::Wait;
    }
    let (alpha, done) = stepped_alpha(dir, start_alpha, elapsed, duration);
    if done {
        match dir {
            Dir::In => TickAction::FinishIn,
            Dir::Out => TickAction::MarkReadyToHide,
        }
    } else {
        TickAction::Step(alpha)
    }
}

/// Reads the local player ped, the vehicle they are in/using, and the vehicle
/// they are entering. `GET_VEHICLE_PED_IS_ENTERING` is only ever called on the
/// local player ped (safe on this title; calling it on other peds can fault).
fn local_context(m: &Mod) -> (Option<Guid>, Option<Guid>, Option<Guid>) {
    let me = game::player_ped(m);
    let using = me.and_then(|p| world::vehicle_of(m, p));
    let entering = me
        .and_then(|p| {
            m.call(n::GET_VEHICLE_PED_IS_ENTERING, &Args::new().guid(p).int(0))
                .map(|r| r.guid())
        })
        .filter(|g| g.is_some());
    (me, using, entering)
}

fn is_protected_entity(
    g: Guid,
    me: Option<Guid>,
    using: Option<Guid>,
    entering: Option<Guid>,
) -> bool {
    Some(g) == me
        || Some(g) == using
        || Some(g) == entering
        || crate::is_ours(g)
        || crate::skin::is_own(g)
        || crate::objects::is_owned_by_us(g)
}

fn set_alpha_if_exists(m: &Mod, g: Guid, alpha: i32) {
    if world::existence(m, g) == Some(true) {
        let _ = m.call(n::SET_ENTITY_ALPHA, &Args::new().guid(g).int(alpha).bool(false));
    }
}

fn reset_alpha_if_exists(m: &Mod, g: Guid) {
    if world::existence(m, g) == Some(true) {
        let _ = m.call(n::RESET_ENTITY_ALPHA, &Args::new().guid(g));
    }
}

fn reset_entry_alphas(m: &Mod, entity: Guid, occupants: &[Guid], me: Option<Guid>) {
    if Some(entity) != me {
        reset_alpha_if_exists(m, entity);
    }
    for &ped in occupants {
        if Some(ped) != me {
            reset_alpha_if_exists(m, ped);
        }
    }
}

fn set_entry_alphas(m: &Mod, entity: Guid, occupants: &[Guid], alpha: i32, me: Option<Guid>) {
    if Some(entity) != me {
        set_alpha_if_exists(m, entity, alpha);
    }
    for &ped in occupants {
        if Some(ped) != me {
            set_alpha_if_exists(m, ped, alpha);
        }
    }
}

/// Collects non-local seated occupants of `car` (driver and passengers).
fn read_occupants(m: &Mod, car: Guid, me: Option<Guid>, extra: Option<Guid>) -> Vec<Guid> {
    let mut out = Vec::new();
    if let Some(seats) = m
        .call(n::GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS, &Args::new().guid(car))
        .and_then(|v| world::capped_passengers(v.int()))
    {
        for seat in -1..seats {
            if out.len() >= MAX_OCCUPANTS {
                break;
            }
            if let Some(Some(ped)) = world::seat_occupant(m, car, seat)
                && Some(ped) != me
                && !crate::skin::is_own(ped)
                && world::combat_read(m, ped) != Some(true)
                && !out.contains(&ped)
            {
                out.push(ped);
            }
        }
    }
    if let Some(ped) = extra
        && out.len() < MAX_OCCUPANTS
        && Some(ped) != me
        && !crate::skin::is_own(ped)
        && world::combat_read(m, ped) != Some(true)
        && !out.contains(&ped)
        && world::existence(m, ped) == Some(true)
    {
        out.push(ped);
    }
    out
}

/// Starts a fade-in on a newly created copy vehicle (and optional occupant peds).
pub(crate) fn fade_in_car(m: &Mod, car: Guid, extra_occupants: &[Guid]) {
    if !enabled() {
        return;
    }
    if world::existence(m, car) != Some(true) {
        return;
    }
    let (me, using, entering) = local_context(m);
    let owned_or_local =
        Some(car) == me || crate::is_ours(car) || crate::objects::is_owned_by_us(car);
    let player_in_or_entering = Some(car) == using || Some(car) == entering;
    let occupants = {
        let mut occ = Vec::new();
        for &ped in extra_occupants {
            if occ.len() >= MAX_OCCUPANTS {
                break;
            }
            if Some(ped) != me
                && !crate::skin::is_own(ped)
                && !occ.contains(&ped)
                && world::existence(m, ped) == Some(true)
            {
                occ.push(ped);
            }
        }
        occ
    };
    let decision = {
        let mut s = lock();
        let already = s.entries.iter().any(|e| e.entity == car);
        let d = should_fade_in(FadeInCtx {
            enabled: enabled(),
            is_local_or_owned: owned_or_local,
            player_in_or_entering,
            active_count: s.entries.len(),
            cap: MAX_TRACKED,
            already_tracked: already,
        });
        if d == FadeInDecision::SkipFull {
            s.counters.skipped_full += 1;
        } else if d == FadeInDecision::Start {
            // Merge any separate ped fade entry into this vehicle's occupants so
            // one ped is never driven by two entries at once.
            for &ped in &occupants {
                if let Some(pos) = s.entries.iter().position(|e| e.entity == ped) {
                    s.entries.swap_remove(pos);
                }
            }
            s.entries.push(Entry {
                entity: car,
                dir: Dir::In,
                phase: Phase::Active,
                start: Instant::now(),
                duration: FADE_IN_DURATION,
                start_alpha: 0,
                last_alpha: Some(0),
                occupants: occupants.clone(),
            });
            sync_active(s.entries.len());
        }
        d
    };
    match decision {
        FadeInDecision::RefusedProtected => reset_now(m, car),
        FadeInDecision::Start => set_entry_alphas(m, car, &occupants, 0, me),
        FadeInDecision::Off | FadeInDecision::SkipFull | FadeInDecision::AlreadyTracked => {}
    }
}

/// Starts a fade-in on a newly created NPC ped copy.
pub(crate) fn fade_in_ped(m: &Mod, ped: Guid) {
    if !enabled() {
        return;
    }
    if world::existence(m, ped) != Some(true) {
        return;
    }
    let (me, _, _) = local_context(m);
    let protected = Some(ped) == me || crate::is_ours(ped) || crate::skin::is_own(ped);
    let decision = {
        let mut s = lock();
        let already = s
            .entries
            .iter()
            .any(|e| e.entity == ped || e.occupants.contains(&ped));
        let d = should_fade_in(FadeInCtx {
            enabled: enabled(),
            is_local_or_owned: protected,
            player_in_or_entering: false,
            active_count: s.entries.len(),
            cap: MAX_TRACKED,
            already_tracked: already,
        });
        if d == FadeInDecision::SkipFull {
            s.counters.skipped_full += 1;
        } else if d == FadeInDecision::Start {
            s.entries.push(Entry {
                entity: ped,
                dir: Dir::In,
                phase: Phase::Active,
                start: Instant::now(),
                duration: FADE_IN_DURATION,
                start_alpha: 0,
                last_alpha: Some(0),
                occupants: Vec::new(),
            });
            sync_active(s.entries.len());
        }
        d
    };
    match decision {
        FadeInDecision::RefusedProtected => reset_now(m, ped),
        FadeInDecision::Start => set_alpha_if_exists(m, ped, 0),
        FadeInDecision::Off | FadeInDecision::SkipFull | FadeInDecision::AlreadyTracked => {}
    }
}

/// Attempts to start a fade-out before `hide_car` runs on a retiring copy.
/// Returns `true` if a fade-out is now active (caller must defer `hide_car`
/// until [`is_fading_out`] becomes `false`). Returns `false` if the caller
/// should run `hide_car` immediately.
pub(crate) fn begin_fade_out(m: &Mod, car: Guid, extra_ped: Option<Guid>) -> bool {
    if !enabled() {
        return false;
    }
    if world::existence(m, car) != Some(true) {
        return false;
    }
    let (me, using, entering) = local_context(m);
    let owned_or_local =
        Some(car) == me || crate::is_ours(car) || crate::objects::is_owned_by_us(car);
    let player_in_or_entering = Some(car) == using || Some(car) == entering;
    let distance_m = me
        .and_then(|p| game::coords(m, p))
        .zip(game::coords(m, car))
        .map(|(a, b)| a.distance(b));
    let on_screen = if distance_m.is_some_and(|d| d.is_finite() && d <= FADE_OUT_RANGE_M) {
        m.call(n::IS_ENTITY_ON_SCREEN, &Args::new().guid(car))
            .map(|r| r.bool())
    } else {
        None
    };

    // Read occupants before locking; never hold state lock across native calls.
    let occupants = if !owned_or_local
        && !player_in_or_entering
        && distance_m.is_some_and(|d| d.is_finite() && d <= FADE_OUT_RANGE_M)
        && on_screen == Some(true)
    {
        read_occupants(m, car, me, extra_ped)
    } else {
        Vec::new()
    };

    let (decision, start_alpha, interrupted_occ) = {
        let mut s = lock();
        let existing_idx = s.entries.iter().position(|e| e.entity == car);
        let already_out = existing_idx.is_some_and(|i| s.entries[i].dir == Dir::Out);
        let d = should_fade_out(FadeOutCtx {
            enabled: enabled(),
            urgent: false,
            is_local_or_owned: owned_or_local,
            player_in_or_entering,
            distance_m,
            on_screen,
            active_count: s.entries.len(),
            cap: MAX_TRACKED,
            already_fading_out: already_out,
        });
        let mut start_alpha = 255;
        let mut interrupted_occ = Vec::new();
        match d {
            FadeOutDecision::SkipUnseen => s.counters.skipped_unseen += 1,
            FadeOutDecision::SkipFull => s.counters.skipped_full += 1,
            FadeOutDecision::Start => {
                // Remove any separate ped entries that are now fading with this vehicle.
                for &ped in &occupants {
                    if let Some(pos) = s.entries.iter().position(|e| e.entity == ped) {
                        s.entries.swap_remove(pos);
                        s.counters.interrupted += 1;
                    }
                }
                if let Some(pos) = s.entries.iter().position(|e| e.entity == car) {
                    let old = s.entries.swap_remove(pos);
                    start_alpha = old.last_alpha.unwrap_or(255);
                    interrupted_occ = old.occupants;
                    s.counters.interrupted += 1;
                }
                s.entries.push(Entry {
                    entity: car,
                    dir: Dir::Out,
                    phase: Phase::Active,
                    start: Instant::now(),
                    duration: FADE_OUT_DURATION,
                    start_alpha,
                    last_alpha: Some(start_alpha),
                    occupants: occupants.clone(),
                });
                sync_active(s.entries.len());
            }
            FadeOutDecision::Off | FadeOutDecision::Immediate | FadeOutDecision::AlreadyFading => {}
        }
        (d, start_alpha, interrupted_occ)
    };

    for ped in interrupted_occ {
        if !occupants.contains(&ped) && Some(ped) != me {
            reset_alpha_if_exists(m, ped);
        }
    }

    match decision {
        FadeOutDecision::Start => {
            set_entry_alphas(m, car, &occupants, start_alpha, me);
            true
        }
        FadeOutDecision::AlreadyFading => true,
        FadeOutDecision::Immediate => {
            reset_now(m, car);
            false
        }
        FadeOutDecision::Off | FadeOutDecision::SkipUnseen | FadeOutDecision::SkipFull => false,
    }
}

/// True only while `car` is actively fading out (not yet ready to be hidden).
pub(crate) fn is_fading_out(car: Guid) -> bool {
    if ACTIVE.load(Ordering::Relaxed) == 0 {
        return false;
    }
    lock()
        .entries
        .iter()
        .any(|e| e.entity == car && e.dir == Dir::Out && e.phase == Phase::Active)
}

/// Called right after `hide_car` hides a vehicle so any completed fade-out
/// entry is removed and alpha is reset on the entity and its occupants.
pub(crate) fn after_hidden(m: &Mod, car: Guid) {
    if ACTIVE.load(Ordering::Relaxed) == 0 {
        return;
    }
    let removed = {
        let mut s = lock();
        if let Some(pos) = s.entries.iter().position(|e| e.entity == car) {
            let entry = s.entries.swap_remove(pos);
            if entry.dir == Dir::Out {
                s.counters.faded_out += 1;
            } else {
                s.counters.interrupted += 1;
            }
            sync_active(s.entries.len());
            Some(entry)
        } else {
            None
        }
    };
    if let Some(entry) = removed {
        let me = game::player_ped(m);
        reset_entry_alphas(m, entry.entity, &entry.occupants, me);
    }
}

/// Immediately cancels any active fade on `entity` (whether it is the primary
/// entity or a tracked occupant) and resets alpha to full.
pub(crate) fn reset_now(m: &Mod, entity: Guid) {
    if ACTIVE.load(Ordering::Relaxed) == 0 {
        return;
    }
    let removed: Vec<Entry> = {
        let mut s = lock();
        let mut out = Vec::new();
        let mut i = 0;
        while i < s.entries.len() {
            if s.entries[i].entity == entity || s.entries[i].occupants.contains(&entity) {
                s.counters.interrupted += 1;
                out.push(s.entries.swap_remove(i));
            } else {
                i += 1;
            }
        }
        sync_active(s.entries.len());
        out
    };
    if removed.is_empty() {
        return;
    }
    let me = game::player_ped(m);
    for entry in removed {
        reset_entry_alphas(m, entry.entity, &entry.occupants, me);
    }
}

/// Resets alpha on every tracked entity and clears the table (session end,
/// unload, disconnect, or turning the switch off).
pub(crate) fn clear_and_reset(m: &Mod) {
    if ACTIVE.load(Ordering::Relaxed) == 0 {
        return;
    }
    let drained = {
        let mut s = lock();
        let d = std::mem::take(&mut s.entries);
        sync_active(0);
        d
    };
    if drained.is_empty() {
        return;
    }
    let me = game::player_ped(m);
    for entry in drained {
        reset_entry_alphas(m, entry.entity, &entry.occupants, me);
    }
}

/// Drops all tracked entries without calling game natives (when no `&Mod` is
/// available, e.g. `puppets::forget_session`).
pub(crate) fn forget_session() {
    let mut s = lock();
    s.entries.clear();
    sync_active(0);
}

/// Advances active fades once per frame, runs the periodic overdue audit, and
/// emits the rate-limited status line while enabled.
pub(crate) fn tick(m: &Mod) {
    let is_on = enabled();
    let active = ACTIVE.load(Ordering::Relaxed);
    if !is_on && active == 0 {
        return;
    }
    let now = Instant::now();
    if is_on {
        let log_line = {
            let mut s = lock();
            if s.last_log.is_none_or(|t| now.saturating_duration_since(t) >= LOG_EVERY) {
                s.last_log = Some(now);
                Some(format!(
                    "ev=copy_fade in={} out={} skipped_full={} skipped_unseen={} interrupted={} audit_resets={} active={}",
                    s.counters.faded_in,
                    s.counters.faded_out,
                    s.counters.skipped_full,
                    s.counters.skipped_unseen,
                    s.counters.interrupted,
                    s.counters.audit_resets,
                    s.entries.len(),
                ))
            } else {
                None
            }
        };
        if let Some(line) = log_line {
            m.log(&line);
        }
    }
    if active == 0 {
        return;
    }

    let (me, using, entering) = local_context(m);
    let snapshot: Vec<Entry> = lock().entries.clone();

    enum Outcome {
        DropGone(Guid),
        InterruptReset(Guid, Vec<Guid>),
        AuditReset(Guid, Vec<Guid>),
        FinishIn(Guid, Vec<Guid>),
        MarkReadyToHide(Guid, Vec<Guid>, bool),
        Step(Guid, Vec<Guid>, i32),
    }

    let mut outcomes = Vec::new();
    for entry in snapshot {
        let exists = world::existence(m, entry.entity);
        let protected = is_protected_entity(entry.entity, me, using, entering)
            || entry
                .occupants
                .iter()
                .any(|&p| is_protected_entity(p, me, using, entering));
        let elapsed = now.saturating_duration_since(entry.start);
        match tick_action(
            entry.dir,
            entry.phase == Phase::ReadyToHide,
            entry.start_alpha,
            elapsed,
            entry.duration,
            exists,
            protected,
        ) {
            TickAction::DropGone => outcomes.push(Outcome::DropGone(entry.entity)),
            TickAction::InterruptReset => {
                outcomes.push(Outcome::InterruptReset(entry.entity, entry.occupants));
            }
            TickAction::AuditReset => {
                outcomes.push(Outcome::AuditReset(entry.entity, entry.occupants));
            }
            TickAction::FinishIn => {
                outcomes.push(Outcome::FinishIn(entry.entity, entry.occupants));
            }
            TickAction::MarkReadyToHide => {
                let needs_zero = entry.last_alpha != Some(0);
                outcomes.push(Outcome::MarkReadyToHide(
                    entry.entity,
                    entry.occupants,
                    needs_zero,
                ));
            }
            TickAction::Step(alpha) => {
                if entry.last_alpha != Some(alpha) {
                    outcomes.push(Outcome::Step(entry.entity, entry.occupants, alpha));
                }
            }
            TickAction::Wait => {}
        }
    }

    if outcomes.is_empty() {
        return;
    }

    // Apply state updates under the lock, then run entity natives outside the lock.
    let mut to_reset: Vec<(Guid, Vec<Guid>)> = Vec::new();
    let mut to_set: Vec<(Guid, Vec<Guid>, i32)> = Vec::new();
    {
        let mut s = lock();
        for outcome in outcomes {
            match outcome {
                Outcome::DropGone(g) => {
                    if let Some(pos) = s.entries.iter().position(|e| e.entity == g) {
                        s.entries.swap_remove(pos);
                    }
                }
                Outcome::InterruptReset(g, occ) => {
                    if let Some(pos) = s.entries.iter().position(|e| e.entity == g) {
                        s.entries.swap_remove(pos);
                        s.counters.interrupted += 1;
                        to_reset.push((g, occ));
                    }
                }
                Outcome::AuditReset(g, occ) => {
                    if let Some(pos) = s.entries.iter().position(|e| e.entity == g) {
                        s.entries.swap_remove(pos);
                        s.counters.audit_resets += 1;
                        to_reset.push((g, occ));
                    }
                }
                Outcome::FinishIn(g, occ) => {
                    if let Some(pos) = s.entries.iter().position(|e| e.entity == g) {
                        s.entries.swap_remove(pos);
                        s.counters.faded_in += 1;
                        to_reset.push((g, occ));
                    }
                }
                Outcome::MarkReadyToHide(g, occ, needs_zero) => {
                    if let Some(e) = s.entries.iter_mut().find(|e| e.entity == g) {
                        e.phase = Phase::ReadyToHide;
                        e.last_alpha = Some(0);
                        if needs_zero {
                            to_set.push((g, occ, 0));
                        }
                    }
                }
                Outcome::Step(g, occ, alpha) => {
                    if let Some(e) = s.entries.iter_mut().find(|e| e.entity == g) {
                        e.last_alpha = Some(alpha);
                        to_set.push((g, occ, alpha));
                    }
                }
            }
        }
        sync_active(s.entries.len());
    }

    for (g, occ, alpha) in to_set {
        set_entry_alphas(m, g, &occ, alpha, me);
    }
    for (g, occ) in to_reset {
        reset_entry_alphas(m, g, &occ, me);
    }
}

pub(crate) fn status() -> String {
    let s = lock();
    format!(
        "copyfade: {} | in={}ms out={}ms range={:.0}m cap={} | active={} in={} out={} skipped_full={} skipped_unseen={} interrupted={} audit_resets={}",
        if enabled() { "on" } else { "off" },
        FADE_IN_DURATION.as_millis(),
        FADE_OUT_DURATION.as_millis(),
        FADE_OUT_RANGE_M,
        MAX_TRACKED,
        s.entries.len(),
        s.counters.faded_in,
        s.counters.faded_out,
        s.counters.skipped_full,
        s.counters.skipped_unseen,
        s.counters.interrupted,
        s.counters.audit_resets,
    )
}

pub(crate) fn command(m: &Mod, arg: Option<&str>) -> Result<String, String> {
    match arg {
        None | Some("status") => Ok(status()),
        Some("on") => {
            ENABLED.store(true, Ordering::Relaxed);
            lock().last_log = None;
            Ok(status())
        }
        Some("off") => {
            ENABLED.store(false, Ordering::Relaxed);
            clear_and_reset(m);
            Ok(status())
        }
        Some(_) => Err("copyfade [on|off]".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fade_in_ctx() -> FadeInCtx {
        FadeInCtx {
            enabled: true,
            is_local_or_owned: false,
            player_in_or_entering: false,
            active_count: 0,
            cap: MAX_TRACKED,
            already_tracked: false,
        }
    }

    fn fade_out_ctx() -> FadeOutCtx {
        FadeOutCtx {
            enabled: true,
            urgent: false,
            is_local_or_owned: false,
            player_in_or_entering: false,
            distance_m: Some(50.0),
            on_screen: Some(true),
            active_count: 0,
            cap: MAX_TRACKED,
            already_fading_out: false,
        }
    }

    #[test]
    fn off_never_fades_in_or_out() {
        assert_eq!(
            should_fade_in(FadeInCtx {
                enabled: false,
                ..fade_in_ctx()
            }),
            FadeInDecision::Off
        );
        assert_eq!(
            should_fade_out(FadeOutCtx {
                enabled: false,
                ..fade_out_ctx()
            }),
            FadeOutDecision::Off
        );
        assert!(!enabled());
    }

    #[test]
    fn protected_local_and_owned_entities_never_fade() {
        assert_eq!(
            should_fade_in(FadeInCtx {
                is_local_or_owned: true,
                ..fade_in_ctx()
            }),
            FadeInDecision::RefusedProtected
        );
        assert_eq!(
            should_fade_in(FadeInCtx {
                player_in_or_entering: true,
                ..fade_in_ctx()
            }),
            FadeInDecision::RefusedProtected
        );
        assert_eq!(
            should_fade_out(FadeOutCtx {
                is_local_or_owned: true,
                ..fade_out_ctx()
            }),
            FadeOutDecision::Immediate
        );
        assert_eq!(
            should_fade_out(FadeOutCtx {
                player_in_or_entering: true,
                ..fade_out_ctx()
            }),
            FadeOutDecision::Immediate
        );
    }

    #[test]
    fn urgent_fade_out_never_delays_retirement() {
        assert_eq!(
            should_fade_out(FadeOutCtx {
                urgent: true,
                ..fade_out_ctx()
            }),
            FadeOutDecision::Immediate
        );
    }

    #[test]
    fn unseen_or_far_copies_skip_fade_out() {
        assert_eq!(
            should_fade_out(FadeOutCtx {
                on_screen: Some(false),
                ..fade_out_ctx()
            }),
            FadeOutDecision::SkipUnseen
        );
        assert_eq!(
            should_fade_out(FadeOutCtx {
                on_screen: None,
                ..fade_out_ctx()
            }),
            FadeOutDecision::SkipUnseen
        );
        assert_eq!(
            should_fade_out(FadeOutCtx {
                distance_m: Some(FADE_OUT_RANGE_M + 0.1),
                ..fade_out_ctx()
            }),
            FadeOutDecision::SkipUnseen
        );
        assert_eq!(
            should_fade_out(FadeOutCtx {
                distance_m: None,
                ..fade_out_ctx()
            }),
            FadeOutDecision::SkipUnseen
        );
        assert_eq!(
            should_fade_out(FadeOutCtx {
                distance_m: Some(f32::NAN),
                ..fade_out_ctx()
            }),
            FadeOutDecision::SkipUnseen
        );
        assert_eq!(should_fade_out(fade_out_ctx()), FadeOutDecision::Start);
    }

    #[test]
    fn full_table_skips_fade() {
        assert_eq!(
            should_fade_in(FadeInCtx {
                active_count: MAX_TRACKED,
                ..fade_in_ctx()
            }),
            FadeInDecision::SkipFull
        );
        assert_eq!(
            should_fade_out(FadeOutCtx {
                active_count: MAX_TRACKED,
                ..fade_out_ctx()
            }),
            FadeOutDecision::SkipFull
        );
    }

    #[test]
    fn stepped_alpha_ramps_monotonically_and_finishes_at_bounds() {
        assert_eq!(stepped_alpha(Dir::In, 0, Duration::ZERO, FADE_IN_DURATION), (0, false));
        let (mid_in, done_in) = stepped_alpha(Dir::In, 0, FADE_IN_DURATION / 2, FADE_IN_DURATION);
        assert!(!done_in && (100..=160).contains(&mid_in));
        assert_eq!(stepped_alpha(Dir::In, 0, FADE_IN_DURATION, FADE_IN_DURATION), (255, true));

        assert_eq!(stepped_alpha(Dir::Out, 255, Duration::ZERO, FADE_OUT_DURATION), (255, false));
        let (mid_out, done_out) = stepped_alpha(Dir::Out, 255, FADE_OUT_DURATION / 2, FADE_OUT_DURATION);
        assert!(!done_out && (100..=160).contains(&mid_out));
        assert_eq!(stepped_alpha(Dir::Out, 255, FADE_OUT_DURATION, FADE_OUT_DURATION), (0, true));

        // Interrupted fade-in transitions smoothly downward from its current alpha.
        assert_eq!(stepped_alpha(Dir::Out, 127, Duration::ZERO, FADE_OUT_DURATION), (127, false));
        let (mid_int, _) = stepped_alpha(Dir::Out, 127, FADE_OUT_DURATION / 2, FADE_OUT_DURATION);
        assert!((55..=70).contains(&mid_int));
    }

    #[test]
    fn tick_action_enforces_missing_protected_and_overdue_rules() {
        assert_eq!(
            tick_action(
                Dir::Out,
                false,
                255,
                Duration::from_millis(100),
                FADE_OUT_DURATION,
                Some(false),
                false,
            ),
            TickAction::DropGone
        );
        assert_eq!(
            tick_action(
                Dir::Out,
                false,
                255,
                Duration::from_millis(100),
                FADE_OUT_DURATION,
                Some(true),
                true,
            ),
            TickAction::InterruptReset
        );
        assert_eq!(
            tick_action(
                Dir::In,
                false,
                0,
                FADE_IN_DURATION + OVERDUE_SLACK,
                FADE_IN_DURATION,
                Some(true),
                false,
            ),
            TickAction::AuditReset
        );
        assert_eq!(
            tick_action(
                Dir::Out,
                true,
                255,
                FADE_OUT_DURATION + OVERDUE_SLACK,
                FADE_OUT_DURATION,
                Some(true),
                false,
            ),
            TickAction::AuditReset
        );
        assert_eq!(
            tick_action(
                Dir::Out,
                true,
                255,
                FADE_OUT_DURATION,
                FADE_OUT_DURATION,
                Some(true),
                false,
            ),
            TickAction::Wait
        );
        assert_eq!(
            tick_action(
                Dir::In,
                false,
                0,
                FADE_IN_DURATION,
                FADE_IN_DURATION,
                Some(true),
                false,
            ),
            TickAction::FinishIn
        );
        assert_eq!(
            tick_action(
                Dir::Out,
                false,
                255,
                FADE_OUT_DURATION,
                FADE_OUT_DURATION,
                Some(true),
                false,
            ),
            TickAction::MarkReadyToHide
        );
        assert_eq!(
            tick_action(
                Dir::Out,
                false,
                255,
                Duration::from_millis(50),
                FADE_OUT_DURATION,
                None,
                false,
            ),
            TickAction::Wait
        );
    }

    #[test]
    fn already_fading_out_stays_fading_and_forget_session_clears() {
        assert_eq!(
            should_fade_out(FadeOutCtx {
                already_fading_out: true,
                ..fade_out_ctx()
            }),
            FadeOutDecision::AlreadyFading
        );
        assert_eq!(
            should_fade_in(FadeInCtx {
                already_tracked: true,
                ..fade_in_ctx()
            }),
            FadeInDecision::AlreadyTracked
        );
        {
            let mut s = lock();
            s.entries.push(Entry {
                entity: Guid { low: 1, high: 2 },
                dir: Dir::Out,
                phase: Phase::Active,
                start: Instant::now(),
                duration: FADE_OUT_DURATION,
                start_alpha: 255,
                last_alpha: Some(255),
                occupants: Vec::new(),
            });
            sync_active(s.entries.len());
        }
        assert!(is_fading_out(Guid { low: 1, high: 2 }));
        forget_session();
        assert!(!is_fading_out(Guid { low: 1, high: 2 }));
        assert_eq!(ACTIVE.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn log_line_stays_under_400_chars() {
        let line = format!(
            "ev=copy_fade in={} out={} skipped_full={} skipped_unseen={} interrupted={} audit_resets={} active={}",
            u64::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX, MAX_TRACKED
        );
        assert!(line.len() < 400);
    }
}
