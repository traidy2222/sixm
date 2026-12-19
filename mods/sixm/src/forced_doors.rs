//! A door of the game's own that a player forced open is open for everyone.
//!
//! Each game keeps its own doors, so one player broke a shop's back door and
//! walked in while the other saw it shut and had to break it too.
//! Now the game whose player is at the door says so ([`larp_net::doors`]), and
//! the others take the lock off theirs and swing it open. The server ends it
//! once everyone has left, and what was changed here is taken back.
//!
//! In the game a forced door loses its lock and opens, both in one look; a
//! pushed one only opens. One that opens as its other flags change counts too,
//! which was not seen yet. The log says what each door at our player does.
//! An empty world's doors are the resources' own ([`crate::door_probe`]).

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use larp_mod_api::{Mod, Vector3, game};
use larp_net::doors::{Door, EVENT, force, heard};
use larp_net::{Client, View};

use crate::door_probe::{self, Handle};
use crate::world;

/// How often the doors near our player are found again, and how often read.
const FIND_EVERY: Duration = Duration::from_secs(1);
const READ_EVERY: Duration = Duration::from_millis(250);
/// Doors within this (m) of our player are watched; at this, forced by them.
const WATCHED: f32 = 8.0;
const AT: f32 = 2.5;
/// Others' forced doors are opened within this.
const OPENED: f32 = 60.0;
/// The server says them every second: not heard of this long, they are over.
const FORGET: Duration = Duration::from_secs(5);
/// Tries at swinging one open, each the other way round.
const SWINGS: u8 = 4;
const SWING_EVERY: Duration = Duration::from_secs(1);
/// Lines in the log about doors, for each server joined.
const LINES: u32 = 200;

/// What a door reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Reading {
    pub locked: bool,
    pub flags: u32,
    /// None: the game didn't say.
    pub closed: Option<bool>,
}

struct Watched {
    door: Handle,
    was: Reading,
}

/// A door another player forced, as we changed it here.
#[derive(Default)]
struct Opened {
    undo: Option<door_probe::Undo>,
    swings: u8,
    last: Option<Instant>,
    done: bool,
}

#[derive(Default)]
struct State {
    found: Option<Instant>,
    read: Option<Instant>,
    /// Doors to watch, and those told of near enough to open.
    near: Vec<(Handle, Vector3)>,
    watched: HashMap<u64, Watched>,
    told: Vec<Door>,
    heard: Option<Instant>,
    opened: HashMap<u64, Opened>,
    /// What we said was forced: not said twice.
    said: HashSet<u64>,
    lines: u32,
    failed: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn lock() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a door with our player at it was forced between two looks.
fn was_forced(was: Reading, is: Reading) -> bool {
    let opened = was.closed == Some(true) && is.closed == Some(false);
    was.locked && (!is.locked || opened) || opened && was.flags != is.flags
}

/// The next way to swing a door that is still shut, if any.
fn swing(tries: u8) -> Option<f32> {
    (tries < SWINGS).then(|| if tries % 2 == 0 { 1.0 } else { -1.0 })
}

impl State {
    fn line(&mut self, m: &Mod, text: &str) {
        self.lines += 1;
        if self.lines <= LINES {
            m.log(&format!("forced doors: {text}"));
        }
    }
}

/// A server event; whether it was about forced doors.
pub(crate) fn event(m: &Mod, name: &str, args: &[serde_json::Value]) {
    if name != EVENT {
        return;
    }
    let Some(told) = heard(args) else { return };
    let mut g = lock();
    let s = g.get_or_insert_with(State::default);
    for d in &told {
        if !s.told.iter().any(|t| t.id == d.id) {
            let ours = if s.said.contains(&d.id) {
                ", by us"
            } else {
                ""
            };
            let [x, y, z] = d.at;
            let text = format!(
                "{:016x} at {x:.1} {y:.1} {z:.1} is open for all{ours}",
                d.id
            );
            s.line(m, &text);
            s.found = None;
        }
    }
    s.told = told;
    s.heard = Some(Instant::now());
}

pub(crate) fn tick(m: &Mod, client: &Client, view: &View) {
    if !crate::story::free(m) || crate::net::empty_world(view) {
        return clear(m);
    }
    let now = Instant::now();
    let mut g = lock();
    let s = g.get_or_insert_with(State::default);
    if s.read
        .is_some_and(|at| now.saturating_duration_since(at) < READ_EVERY)
    {
        return;
    }
    s.read = Some(now);
    if s.heard
        .is_some_and(|at| now.saturating_duration_since(at) >= FORGET)
    {
        (s.heard, s.told) = (None, Vec::new());
    }
    let Some(player) = game::player_ped(m) else {
        return;
    };
    let Some(here) = game::coords(m, player) else {
        return;
    };
    if s.found
        .is_none_or(|at| now.saturating_duration_since(at) >= FIND_EVERY)
    {
        s.found = Some(now);
        let told = &s.told;
        let wanted = |id, at: Vector3| {
            let far = here.distance(at);
            far <= WATCHED || far <= OPENED && told.iter().any(|d| d.id == id)
        };
        match door_probe::find(wanted) {
            Ok(near) => (s.near, s.failed) = (near, false),
            Err(why) => {
                s.near.clear();
                if !std::mem::replace(&mut s.failed, true) {
                    s.line(m, &format!("not shared: {why}"));
                }
            }
        }
        let near: HashSet<u64> = s.near.iter().map(|(h, _)| h.id).collect();
        s.watched.retain(|id, _| near.contains(id));
    }
    let able = !world::is_dead(m, player) && game::in_any_vehicle(m, player) == Some(false);
    for (door, at) in s.near.clone() {
        let Some(is) = door_probe::reading(m, door) else {
            s.watched.remove(&door.id);
            continue;
        };
        if s.told.iter().any(|d| d.id == door.id) && !s.said.contains(&door.id) {
            s.watched.remove(&door.id);
            open(m, s, door, is, now);
            continue;
        }
        // Ours to watch, but for one we still hold open.
        if here.distance(at) > WATCHED || s.opened.contains_key(&door.id) {
            continue;
        }
        let was = s.watched.insert(door.id, Watched { door, was: is });
        let Some(was) = was.filter(|w| w.door == door).map(|w| w.was) else {
            continue;
        };
        if was == is {
            continue;
        }
        let far = here.distance(at);
        let ours = able && far <= AT && was_forced(was, is);
        let text = format!(
            "{:016x} {far:.1} m away: {was:x?} -> {is:x?}, forced by us {ours}",
            door.id
        );
        s.line(m, &text);
        if ours && s.said.insert(door.id) {
            let at = [at.x, at.y, at.z];
            client.emit(EVENT, force(Door { id: door.id, at }));
        }
    }
    // Over: as the game has them again. Those said are ours to say anew.
    let told: HashSet<u64> = s.told.iter().map(|d| d.id).collect();
    let over: Vec<u64> = s
        .opened
        .keys()
        .filter(|id| !told.contains(id))
        .copied()
        .collect();
    for id in over {
        if let Some(undo) = s.opened.remove(&id).and_then(|o| o.undo) {
            let done = door_probe::undo(m, undo);
            s.line(m, &format!("{id:016x} is over, given back {done}"));
        }
    }
    if s.heard.is_none() && !s.watched.keys().any(|id| s.said.contains(id)) {
        s.said.clear();
    }
}

/// Another player's forced door, open here too.
fn open(m: &Mod, s: &mut State, door: Handle, is: Reading, now: Instant) {
    let mut o = s.opened.remove(&door.id).unwrap_or_default();
    // Streamed out and in again: a new one, shut as at first.
    if o.undo.as_ref().is_some_and(|u| u.door != door) {
        o = Opened::default();
    }
    let due = o
        .last
        .is_none_or(|at| now.saturating_duration_since(at) >= SWING_EVERY);
    if !o.done && due {
        if o.undo.is_none() {
            let (undo, text) = door_probe::unlock(m, door);
            o.undo = undo;
            s.line(m, &format!("{:016x} unlocked: {text}", door.id));
        }
        o.last = Some(now);
        match swing(o.swings).filter(|_| is.closed != Some(false)) {
            Some(way) => {
                let took = door_probe::swing(m, door, way);
                s.line(
                    m,
                    &format!("{:016x} read {is:x?}, swung {way}: {took}", door.id),
                );
                o.swings += 1;
            }
            None => {
                s.line(m, &format!("{:016x} now {is:x?}", door.id));
                o.done = true;
            }
        }
    }
    s.opened.insert(door.id, o);
}

/// Left the server, or free roam: the doors are the game's own again.
pub(crate) fn clear(m: &Mod) {
    let Some(mut s) = lock().take() else { return };
    for undo in s.opened.drain().filter_map(|(_, o)| o.undo) {
        door_probe::undo(m, undo);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(locked: bool, flags: u32, closed: bool) -> Reading {
        Reading {
            locked,
            flags,
            closed: Some(closed),
        }
    }

    #[test]
    fn a_locked_door_that_gives_way_is_forced() {
        let shut = read(true, 1, true);
        assert!(was_forced(shut, read(false, 0, true)), "the lock went");
        assert!(was_forced(shut, read(true, 1, false)), "open, still locked");
        assert!(!was_forced(shut, shut));
        let closed = None;
        let unread = Reading { closed, ..shut };
        assert!(
            !was_forced(unread, read(true, 1, false)),
            "not known to have been shut"
        );
    }

    #[test]
    fn a_door_pushed_open_or_shut_is_not_forced() {
        let shut = read(false, 0, true);
        assert!(!was_forced(shut, read(false, 0, false)));
        assert!(!was_forced(read(false, 0, false), shut));
        assert!(
            !was_forced(read(false, 0, false), read(true, 1, true)),
            "locked up"
        );
        assert!(
            was_forced(shut, read(false, 0x80000, false)),
            "let open by something"
        );
    }

    #[test]
    fn a_door_that_stays_shut_is_swung_the_other_way_then_left() {
        let ways: Vec<_> = (0..6).map(swing).collect();
        let (a, b) = (Some(1.0), Some(-1.0));
        assert_eq!(ways, [a, b, a, b, None, None]);
    }
}
