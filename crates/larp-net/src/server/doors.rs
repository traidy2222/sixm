//! Doors a player forced open: the games near are told while anyone is there,
//! so the same door is open for all. A claim, like everything a game says: it
//! needs a fresh position at the door, and opens nothing but that door.
use super::{Hub, ServerMsg, dist};
use crate::doors::{Door, EVENT, MOST, forced, told};
use std::time::{Duration, Instant};

const FRESH: Duration = Duration::from_secs(2);
/// The player stands within this (m) of the door.
const REACH: f32 = 6.0;
/// With nobody within [`NEAR`] for this long, the door is as before.
const EMPTY: Duration = Duration::from_secs(10);
const NEAR: f32 = 60.0;
const KEPT: usize = 256;

pub(super) struct Open {
    door: Door,
    zone: u32,
    last_near: Instant,
}

/// Whether it is new.
fn add(open: &mut Vec<Open>, door: Door, zone: u32, now: Instant) -> bool {
    if open.len() >= KEPT || open.iter().any(|o| o.zone == zone && o.door.id == door.id) {
        return false;
    }
    open.push(Open {
        door,
        zone,
        last_near: now,
    });
    true
}

impl Hub {
    pub(super) fn report_door(&mut self, id: u32, args: &[serde_json::Value]) {
        let Some(door) = forced(args) else { return };
        let now = Instant::now();
        let Some(me) = self.peers.get(&id).filter(|p| p.alive) else {
            return;
        };
        let near = me.raw_pose.is_some_and(|(pos, t)| {
            now.saturating_duration_since(t) <= FRESH && dist(pos, door.at) <= REACH
        });
        let zone = me.zone;
        // An empty world's doors are the resources' ([`crate::world::EMPTY_WORLD`]).
        if near && !self.world.empty_world && add(&mut self.forced_doors, door, zone, now) {
            self.tell_doors();
        }
    }

    fn tell_doors(&self) {
        for p in self.peers.values() {
            let Some(at) = p.pos else { continue };
            let mut near: Vec<(f32, Door)> = self
                .forced_doors
                .iter()
                .filter(|o| o.zone == p.zone)
                .map(|o| (dist(at, o.door.at), o.door))
                .filter(|(far, _)| *far <= super::RELEVANT)
                .collect();
            if near.is_empty() {
                continue;
            }
            near.sort_by(|a, b| a.0.total_cmp(&b.0));
            let doors: Vec<Door> = near.into_iter().take(MOST).map(|(_, d)| d).collect();
            let _ = p.tx.send(ServerMsg::Event {
                name: EVENT.into(),
                args: told(&doors),
            });
        }
    }

    /// Once a second: drops those everyone left, and says the rest again, so
    /// whoever comes near later knows too.
    pub(super) fn keep_doors(&mut self, now: Instant) {
        if self.forced_doors.is_empty() {
            return;
        }
        let mut open = std::mem::take(&mut self.forced_doors);
        for o in &mut open {
            let anyone = |p: &super::Peer| {
                p.zone == o.zone && p.pos.is_some_and(|at| dist(at, o.door.at) <= NEAR)
            };
            if self.peers.values().any(anyone) {
                o.last_near = now;
            }
        }
        open.retain(|o| now.saturating_duration_since(o.last_near) < EMPTY);
        self.forced_doors = open;
        self.tell_doors();
    }
}

#[test]
fn a_door_is_kept_once_in_each_copy_of_the_world() {
    let now = Instant::now();
    let mut open = Vec::new();
    let door = |id| Door { id, at: [0.0; 3] };
    assert!(add(&mut open, door(1), 0, now));
    assert!(!add(&mut open, door(1), 0, now));
    assert!(add(&mut open, door(1), 7, now));
    for id in 2..1000 {
        add(&mut open, door(id), 0, now);
    }
    assert_eq!(open.len(), KEPT);
}
