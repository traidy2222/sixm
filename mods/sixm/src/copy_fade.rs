//! Client-side alpha on newly bound and retiring replicas.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Guid, Mod, game, natives as n};

use crate::world;

const MAX_FADES: usize = 16;
const MAX_RIDERS: usize = 8;
const RANGE: f32 = 150.0;
const IN: Duration = Duration::from_millis(500);
const OUT: Duration = Duration::from_millis(400);
const LOG_EVERY: Duration = Duration::from_secs(30);
static ENABLED: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static FADES: Mutex<Fades> = Mutex::new(Fades {
    entries: Vec::new(),
    started_in: 0,
    started_out: 0,
    interrupted: 0,
    restored: 0,
    last_log: None,
});

struct Fades {
    entries: Vec<Fade>,
    started_in: u64,
    started_out: u64,
    interrupted: u64,
    restored: u64,
    last_log: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Entity {
    guid: Guid,
    model: u64,
}

impl Entity {
    fn read(m: &Mod, guid: Guid) -> Option<Self> {
        Some(Self { guid, model: world::model_of(m, guid).filter(|&model| model != 0)? })
    }

    fn live(self, m: &Mod) -> Option<bool> {
        match world::existence(m, self.guid) {
            Some(true) => world::model_of(m, self.guid).map(|model| model == self.model),
            known => known,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction { In, Out }

struct Fade {
    entity: Entity,
    car: bool,
    direction: Direction,
    since: Instant,
    from: i32,
    alpha: i32,
    riders: Vec<Entity>,
}

#[derive(Debug, PartialEq, Eq)]
enum Step { Hold, Alpha(i32), Complete, Interrupt, Gone }

fn step(direction: Direction, elapsed: Duration, from: i32, previous: i32, live: Option<bool>, protected: bool) -> Step {
    match live {
        Some(false) => return Step::Gone,
        None => return Step::Hold,
        Some(true) => {}
    }
    if protected {
        return Step::Interrupt;
    }
    let duration = match direction { Direction::In => IN, Direction::Out => OUT };
    if elapsed >= duration {
        return Step::Complete;
    }
    let eighths = (elapsed.as_millis() * 8 / duration.as_millis()) as i32;
    let to = match direction { Direction::In => 255, Direction::Out => 0 };
    let alpha = from + (to - from) * eighths / 8;
    if alpha == previous { Step::Hold } else { Step::Alpha(alpha) }
}

fn fades() -> std::sync::MutexGuard<'static, Fades> {
    FADES.lock().unwrap_or_else(|err| err.into_inner())
}

fn protected(guid: Guid, local: Option<Guid>) -> bool {
    Some(guid) == local || crate::is_ours(guid) || crate::skin::is_own(guid)
}

fn local_cars(m: &Mod, ped: Guid) -> Option<(Option<Guid>, Guid)> {
    let using = if game::in_any_vehicle(m, ped)? { Some(world::vehicle_of(m, ped)?) } else { None };
    let entering = m.call(n::GET_VEHICLE_PED_IS_ENTERING, &Args::new().guid(ped).int(0))?.guid();
    Some((using, entering))
}

fn car_protected(m: &Mod, car: Guid, local: Option<Guid>) -> bool {
    crate::objects::is_owned_by_us(car)
        || local.and_then(|ped| local_cars(m, ped)).is_none_or(|(using, entering)| {
            using == Some(car) || entering == car
        })
}

fn alpha(m: &Mod, guid: Guid, value: i32) {
    m.call(n::SET_ENTITY_ALPHA, &Args::new().guid(guid).int(value).bool(false));
}

fn restore(m: &Mod, entity: Entity) -> u64 {
    u64::from(entity.live(m) == Some(true)
        && m.call(n::RESET_ENTITY_ALPHA, &Args::new().guid(entity.guid)).is_some())
}

fn finish(m: &Mod, fade: Fade, hide: bool) -> u64 {
    if hide && fade.direction == Direction::Out && fade.entity.live(m) == Some(true) {
        m.call(n::SET_ENTITY_VISIBLE, &Args::new().guid(fade.entity.guid).bool(false).bool(false));
    }
    restore(m, fade.entity) + fade.riders.into_iter().map(|ped| restore(m, ped)).sum::<u64>()
}

fn start(m: &Mod, guid: Guid, car: bool, direction: Direction, riders: &[Guid]) -> bool {
    if !ENABLED.load(Relaxed) || world::existence(m, guid) != Some(true) {
        return false;
    }
    let Some(entity) = Entity::read(m, guid) else { return false };
    let local = game::player_ped(m);
    if protected(guid, local) || (car && car_protected(m, guid, local))
        || (direction == Direction::In && crate::puppets::retired(guid))
    {
        return false;
    }
    if direction == Direction::Out {
        let nearby = local.and_then(|ped| game::coords(m, ped)).zip(game::coords(m, guid))
            .is_some_and(|(a, b)| a.distance(b) <= RANGE);
        if !nearby || m.call(n::IS_ENTITY_ON_SCREEN, &Args::new().guid(guid)).is_none_or(|r| !r.bool()) {
            return false;
        }
        // The usual retirement detaches occupants immediately. Let that path
        // handle a car with any occupants, or one whose seats cannot be read.
        if car && seats(m, guid).is_none_or(|occupants| !occupants.is_empty()) {
            return false;
        }
    }

    let mut state = fades();
    let prior = state.entries.iter().position(|fade| fade.entity == entity);
    if !ENABLED.load(Relaxed) || (prior.is_none() && state.entries.len() >= MAX_FADES) {
        return false;
    }
    if let Some(index) = prior && state.entries[index].direction == direction {
        return false;
    }
    let from = if let Some(index) = prior {
        let old = state.entries.swap_remove(index);
        state.interrupted += 1;
        state.restored += old.riders.into_iter().map(|ped| restore(m, ped)).sum::<u64>();
        old.alpha
    } else if direction == Direction::In { 0 } else { 255 };
    let mut fade = Fade {
        entity, car, direction, since: Instant::now(), from, alpha: from, riders: Vec::new(),
    };
    for &ped in riders.iter().take(MAX_RIDERS) {
        if let Some(index) = state.entries.iter().position(|other| {
            other.entity.guid == ped && other.direction == Direction::In && !other.car
        }) {
            state.entries.swap_remove(index);
            state.interrupted += 1;
        }
    }
    let restored = sync_riders(m, &state.entries, &mut fade, riders, local, from);
    state.restored += restored;
    alpha(m, guid, from);
    state.entries.push(fade);
    ACTIVE.store(true, Relaxed);
    match direction {
        Direction::In => state.started_in += 1,
        Direction::Out => state.started_out += 1,
    }
    true
}

fn seats(m: &Mod, car: Guid) -> Option<Vec<Guid>> {
    let count = m.call(n::GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS, &Args::new().guid(car))?.int();
    let count = world::capped_passengers(count)?;
    let mut occupants = Vec::new();
    for seat in -1..count {
        if let Some(ped) = world::seat_occupant(m, car, seat)? {
            occupants.push(ped);
        }
    }
    Some(occupants)
}

fn sync_riders(
    m: &Mod, entries: &[Fade], fade: &mut Fade, riders: &[Guid], local: Option<Guid>, value: i32,
) -> u64 {
    let mut restored = 0;
    fade.riders.retain(|rider| {
        if riders.contains(&rider.guid) && !protected(rider.guid, local) && rider.live(m) == Some(true) {
            return true;
        }
        restored += restore(m, *rider);
        false
    });
    for &ped in riders.iter().take(MAX_RIDERS) {
        if fade.riders.len() == MAX_RIDERS || protected(ped, local)
            || fade.riders.iter().any(|rider| rider.guid == ped)
            || entries.iter().any(|other| other.entity.guid == ped
                || other.riders.iter().any(|rider| rider.guid == ped))
        {
            continue;
        }
        if let Some(entity) = Entity::read(m, ped) {
            alpha(m, ped, value);
            fade.riders.push(entity);
        }
    }
    restored
}

pub(crate) fn fade_in_car(m: &Mod, car: Guid, riders: &[Guid]) {
    if !ENABLED.load(Relaxed) {
        return;
    }
    let attached: Vec<_> = riders.iter().copied()
        .filter(|&ped| world::vehicle_of(m, ped) == Some(car)).collect();
    start(m, car, true, Direction::In, &attached);
}

pub(crate) fn fade_in_ped(m: &Mod, ped: Guid) {
    start(m, ped, false, Direction::In, &[]);
}

pub(crate) fn begin_fade_out(m: &Mod, guid: Guid, car: bool) -> bool {
    start(m, guid, car, Direction::Out, &[])
}

pub(crate) fn is_fading_out(guid: Guid) -> bool {
    ACTIVE.load(Relaxed) && fades().entries.iter().any(|fade| {
        fade.entity.guid == guid && fade.direction == Direction::Out && fade.since.elapsed() < OUT
    })
}

pub(crate) fn reset_now(m: &Mod, guid: Guid) {
    if !ACTIVE.load(Relaxed) {
        return;
    }
    let mut state = fades();
    if let Some(index) = state.entries.iter().position(|fade| fade.entity.guid == guid) {
        let fade = state.entries.swap_remove(index);
        state.interrupted += 1;
        state.restored += finish(m, fade, true);
    }
    for fade in &mut state.entries {
        if let Some(index) = fade.riders.iter().position(|ped| ped.guid == guid) {
            let restored = restore(m, fade.riders.swap_remove(index));
            state.restored += restored;
            break;
        }
    }
    ACTIVE.store(!state.entries.is_empty(), Relaxed);
}

pub(crate) fn clear_and_reset(m: &Mod) {
    if !ACTIVE.load(Relaxed) {
        return;
    }
    let mut state = fades();
    for fade in std::mem::take(&mut state.entries) {
        state.interrupted += 1;
        state.restored += finish(m, fade, true);
    }
    ACTIVE.store(false, Relaxed);
}

pub(crate) fn tick(m: &Mod) {
    if !ENABLED.load(Relaxed) && !ACTIVE.load(Relaxed) {
        return;
    }
    let now = Instant::now();
    let mut state = fades();
    if ENABLED.load(Relaxed) && state.last_log.is_none_or(|last| now.duration_since(last) >= LOG_EVERY) {
        state.last_log = Some(now);
        m.log(&format!("ev=copy_fade {}", counts(&state)));
    }
    if state.entries.is_empty() {
        return;
    }

    let local = game::player_ped(m);
    let cars = local.and_then(|ped| local_cars(m, ped));
    let mut index = 0;
    while index < state.entries.len() {
        let mut fade = state.entries.remove(index);
        let guid = fade.entity.guid;
        let protected = protected(guid, local) || (fade.car && (
            crate::objects::is_owned_by_us(guid)
            || cars.is_none_or(|(using, entering)| using == Some(guid) || entering == guid)
        ));
        let elapsed = now.saturating_duration_since(fade.since);
        let live = fade.entity.live(m);
        match step(fade.direction, elapsed, fade.from, fade.alpha, live, protected) {
            Step::Gone | Step::Interrupt | Step::Complete => {
                state.interrupted += u64::from(protected || live == Some(false));
                state.restored += finish(m, fade, !protected);
            }
            action => {
                if fade.car && fade.direction == Direction::In && live == Some(true)
                    && let Some(occupants) = seats(m, guid)
                {
                    let riders: Vec<_> = occupants.into_iter()
                        .filter(|ped| crate::puppets::is_puppet(*ped) && !crate::puppets::retired(*ped))
                        .collect();
                    let value = fade.alpha;
                    state.restored += sync_riders(m, &state.entries, &mut fade, &riders, local, value);
                }
                if let Step::Alpha(value) = action {
                    alpha(m, guid, value);
                    for rider in &fade.riders {
                        if rider.live(m) == Some(true) {
                            alpha(m, rider.guid, value);
                        }
                    }
                    fade.alpha = value;
                }
                state.entries.insert(index, fade);
                index += 1;
            }
        }
    }
    ACTIVE.store(!state.entries.is_empty(), Relaxed);
}

fn counts(state: &Fades) -> String {
    format!("started_in={} started_out={} interrupted={} alpha_restored={} active={}",
        state.started_in, state.started_out, state.interrupted, state.restored, state.entries.len())
}

pub(crate) fn command(m: &Mod, arg: Option<&str>) -> Result<String, String> {
    match arg {
        Some("on") => ENABLED.store(true, Relaxed),
        Some("off") => {
            ENABLED.store(false, Relaxed);
            clear_and_reset(m);
        }
        None | Some("status") => {}
        Some(_) => return Err("copyfade [on|off]".into()),
    }
    Ok(format!("copyfade: {} | {}", if ENABLED.load(Relaxed) { "on" } else { "off" }, counts(&fades())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_off() {
        assert!(!ENABLED.load(Relaxed));
    }

    #[test]
    fn fades_in_with_quantized_steps() {
        assert_eq!(step(Direction::In, Duration::ZERO, 0, 0, Some(true), false), Step::Hold);
        assert_eq!(step(Direction::In, IN / 2, 0, 0, Some(true), false), Step::Alpha(127));
        assert_eq!(step(Direction::In, IN, 0, 127, Some(true), false), Step::Complete);
    }

    #[test]
    fn fade_out_can_start_from_a_partial_fade_in() {
        assert_eq!(step(Direction::Out, OUT / 2, 127, 127, Some(true), false), Step::Alpha(64));
        assert_eq!(step(Direction::Out, OUT, 127, 64, Some(true), false), Step::Complete);
    }

    #[test]
    fn loss_and_takeover_preempt_completion() {
        assert_eq!(step(Direction::Out, OUT, 255, 100, Some(false), false), Step::Gone);
        assert_eq!(step(Direction::Out, OUT, 255, 100, Some(true), true), Step::Interrupt);
        assert_eq!(step(Direction::In, IN, 0, 100, Some(true), true), Step::Interrupt);
        assert_eq!(step(Direction::In, IN, 0, 100, None, false), Step::Hold);
    }
}
