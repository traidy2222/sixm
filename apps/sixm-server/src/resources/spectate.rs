//! Staff watching a player unseen: `spectate(admin, target)` until
//! `spectate(admin, nil)`, or until a rule here ends it: either leaves, they
//! are no longer in one zone (a script moved one of them: it ends rather
//! than follow, so a bucket a script keeps private stays private), the
//! resource that started it stops, or the one watched starts to spectate
//! someone themselves. The scripts decide who is staff (`is_admin`); this
//! only says who may watch whom.
//!
//! The network does the hiding ([`larp_net::server::Handle::spectate`]):
//! nobody gets anything of the spectator, the others' games are told they
//! left, and the spectator gets every state and pose of the one watched,
//! however far. The spectator's own game is told in
//! [`larp_net::world::SPECTATE_EVENT`] (only a game that said
//! [`larp_net::world::SPECTATE_READY`]): `("spectate", target)` and
//! `("spectate_end", back)`, `back` the `[x, y, z]` the spectator stood at
//! when it began (or null). Their game hangs its own hidden character on its
//! copy of the one watched, so its camera and the world it loads go with
//! them, and puts it back there at the end.

use std::collections::BTreeMap;

use sixm_script::Json;

/// What the server knows of a player now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Facts {
    pub zone: u32,
    pub in_vehicle: bool,
    pub pos: Option<[f32; 3]>,
    /// Whom the network has them spectate.
    pub watching: Option<u32>,
    /// Their game said it takes the spectate event.
    pub takes: bool,
}

/// Why it ended, as scripts are told it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// `spectate(admin, nil)`.
    Stopped,
    /// One of the two left the server (or the spectator came back over a
    /// new connection).
    Left,
    /// They are no longer in one zone.
    Zone,
    /// The resource that started it stopped.
    Resource,
    /// The one watched started to spectate someone.
    Spectating,
}

impl Why {
    pub fn name(self) -> &'static str {
        match self {
            Why::Stopped => "stopped",
            Why::Left => "left",
            Why::Zone => "zone",
            Why::Resource => "resource",
            Why::Spectating => "spectating",
        }
    }
}

/// What the scripts are told: `player_spectate_started(admin, target)` and
/// `player_spectate_stopped(admin, target, why)`.
#[derive(Clone, Debug, PartialEq)]
pub enum Told {
    Started { admin: u32, target: u32 },
    Stopped { admin: u32, target: u32, why: Why },
}

impl Told {
    pub fn event(&self) -> (&'static str, Vec<Json>) {
        match *self {
            Told::Started { admin, target } => ("player_spectate_started", vec![Json::from(admin), Json::from(target)]),
            Told::Stopped { admin, target, why } => {
                ("player_spectate_stopped", vec![Json::from(admin), Json::from(target), Json::from(why.name())])
            }
        }
    }
}

/// One change for the host: the network to have `admin` spectate `target`
/// (None: no one), then the props' event `args` to `admin`'s game.
#[derive(Clone, Debug, PartialEq)]
pub struct Out {
    pub admin: u32,
    pub target: Option<u32>,
    pub args: Vec<Json>,
}

struct Row {
    /// The running copy of the resource that started it.
    owner: u64,
    target: u32,
    /// Where the spectator stood when it began.
    back: [f32; 3],
}

/// Every spectator, on the scripts' thread. What changed waits in
/// [`Watches::take`] for the host.
#[derive(Default)]
pub struct Watches {
    /// By the spectator.
    rows: BTreeMap<u32, Row>,
    out: Vec<Out>,
    told: Vec<Told>,
}

impl Watches {
    /// `admin` starts to spectate `target` for resource copy `owner`, or why
    /// not. `facts` is what the server knows of a player (None: no such
    /// player).
    pub fn start(&mut self, owner: u64, admin: u32, target: u32, facts: impl Fn(u32) -> Option<Facts>) -> Result<(), &'static str> {
        if admin == target {
            return Err("a player can't spectate themselves");
        }
        let (Some(a), Some(b)) = (facts(admin), facts(target)) else { return Err("no such player") };
        if self.rows.contains_key(&admin) {
            return Err("already spectating");
        }
        if self.rows.contains_key(&target) {
            return Err("they are spectating someone");
        }
        if !a.takes {
            return Err("their game can't spectate");
        }
        if a.zone != b.zone {
            return Err("not in the same zone");
        }
        if a.in_vehicle {
            return Err("in a vehicle");
        }
        let Some(back) = a.pos else { return Err("not in the world yet") };
        // Those who watched the new spectator lose them from sight: it ends.
        let watching: Vec<u32> = self.rows.iter().filter(|(_, r)| r.target == admin).map(|(id, _)| *id).collect();
        for id in watching {
            self.end(id, Why::Spectating);
        }
        self.rows.insert(admin, Row { owner, target, back });
        self.out.push(Out { admin, target: Some(target), args: vec![Json::from("spectate"), Json::from(target)] });
        self.told.push(Told::Started { admin, target });
        Ok(())
    }

    /// `admin` stops spectating, if they were: whichever resource asks.
    pub fn stop(&mut self, admin: u32) -> bool {
        self.end(admin, Why::Stopped)
    }

    fn end(&mut self, admin: u32, why: Why) -> bool {
        let Some(row) = self.rows.remove(&admin) else { return false };
        let back = Json::from(row.back.iter().map(|v| Json::from(f64::from(*v))).collect::<Vec<_>>());
        self.out.push(Out { admin, target: None, args: vec![Json::from("spectate_end"), back] });
        self.told.push(Told::Stopped { admin, target: row.target, why });
        true
    }

    fn end_all(&mut self, which: impl Fn(u32, &Row) -> bool, why: Why) {
        let ids: Vec<u32> = self.rows.iter().filter(|(id, r)| which(**id, r)).map(|(id, _)| *id).collect();
        for id in ids {
            self.end(id, why);
        }
    }

    /// Whom `admin` spectates.
    pub fn spectating(&self, admin: u32) -> Option<u32> {
        self.rows.get(&admin).map(|r| r.target)
    }

    /// Resource copy `owner` stopped (or was started again): what it started ends.
    pub fn stopped(&mut self, owner: u64) {
        self.end_all(|_, r| r.owner == owner, Why::Resource);
    }

    /// Player `id` left: as spectator or as the one watched, it ends.
    pub fn left(&mut self, id: u32) {
        self.end_all(|a, r| a == id || r.target == id, Why::Left);
    }

    /// The rules, against what the server knows now.
    pub fn check(&mut self, facts: impl Fn(u32) -> Option<Facts>) {
        let mut off = Vec::new();
        for (&admin, r) in &self.rows {
            let why = match (facts(admin), facts(r.target)) {
                // A new connection of theirs is in sight, and spectates no one.
                (Some(a), Some(_)) if a.watching != Some(r.target) => Some(Why::Left),
                (Some(a), Some(b)) if a.zone != b.zone => Some(Why::Zone),
                (Some(_), Some(_)) => None,
                _ => Some(Why::Left),
            };
            if let Some(why) = why {
                off.push((admin, why));
            }
        }
        for (admin, why) in off {
            self.end(admin, why);
        }
    }

    /// What changed since the last call: for the host, and to tell the scripts.
    pub fn take(&mut self) -> (Vec<Out>, Vec<Told>) {
        (std::mem::take(&mut self.out), std::mem::take(&mut self.told))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(zone: u32) -> Option<Facts> {
        Some(Facts { zone, in_vehicle: false, pos: Some([1.0, 2.0, 3.0]), watching: None, takes: true })
    }

    fn everyone(id: u32) -> Option<Facts> {
        (id < 100).then(|| up(0)).flatten()
    }

    /// Players 0 to 9 as the network has them once the host applied what
    /// [`Watches::take`] gave, `change`d.
    fn applied(w: &Watches, change: impl Fn(u32, Facts) -> Option<Facts>) -> Vec<Option<Facts>> {
        (0..10).map(|id| everyone(id).and_then(|f| change(id, Facts { watching: w.spectating(id), ..f }))).collect()
    }

    fn check(w: &mut Watches, change: impl Fn(u32, Facts) -> Option<Facts>) {
        let all = applied(w, change);
        w.check(|id| all.get(id as usize).copied().flatten());
    }

    fn ended(w: &mut Watches) -> Vec<(u32, u32, Why)> {
        w.take().1.into_iter().filter_map(|t| match t {
            Told::Stopped { admin, target, why } => Some((admin, target, why)),
            Told::Started { .. } => None,
        }).collect()
    }

    #[test]
    fn the_spectator_s_game_is_told_and_the_scripts_hear_it() {
        let mut w = Watches::default();
        w.start(1, 2, 3, everyone).unwrap();
        let (out, told) = w.take();
        assert_eq!(out, vec![Out { admin: 2, target: Some(3), args: vec![Json::from("spectate"), Json::from(3)] }]);
        assert_eq!(told, vec![Told::Started { admin: 2, target: 3 }]);
        assert_eq!(told[0].event(), ("player_spectate_started", vec![Json::from(2), Json::from(3)]));
        assert_eq!(w.spectating(2), Some(3));
        assert_eq!(w.spectating(3), None);
        assert!(w.stop(2));
        assert!(!w.stop(2), "once");
        let (out, told) = w.take();
        assert_eq!(out, vec![Out { admin: 2, target: None, args: vec![Json::from("spectate_end"), serde_json::json!([1.0, 2.0, 3.0])] }]);
        assert_eq!(told[0].event(), ("player_spectate_stopped", vec![Json::from(2), Json::from(3), Json::from("stopped")]));
    }

    #[test]
    fn refusals() {
        let mut w = Watches::default();
        assert_eq!(w.start(1, 2, 2, everyone), Err("a player can't spectate themselves"));
        assert_eq!(w.start(1, 2, 200, everyone), Err("no such player"));
        assert_eq!(w.start(1, 200, 2, everyone), Err("no such player"));
        w.start(1, 2, 3, everyone).unwrap();
        assert_eq!(w.start(1, 2, 4, everyone), Err("already spectating"));
        assert_eq!(w.start(1, 4, 2, everyone), Err("they are spectating someone"));
        let old = |id: u32| everyone(id).map(|f| Facts { takes: id != 5, ..f });
        assert_eq!(w.start(1, 5, 6, old), Err("their game can't spectate"));
        let apart = |id: u32| if id == 6 { up(1) } else { up(0) };
        assert_eq!(w.start(1, 5, 6, apart), Err("not in the same zone"));
        let driving = |id: u32| everyone(id).map(|f| Facts { in_vehicle: id == 5, ..f });
        assert_eq!(w.start(1, 5, 6, driving), Err("in a vehicle"));
        let nowhere = |id: u32| everyone(id).map(|f| Facts { pos: None, ..f });
        assert_eq!(w.start(1, 5, 6, nowhere), Err("not in the world yet"));
        // The one watched may be in a car, and watched by several.
        let riding = |id: u32| everyone(id).map(|f| Facts { in_vehicle: id == 3, ..f });
        w.start(1, 5, 3, riding).unwrap();
        assert_eq!(w.take().0.len(), 2, "no refusal started anything");
    }

    #[test]
    fn it_ends_when_either_leaves_the_zones_part_or_the_resource_stops() {
        let mut w = Watches::default();
        w.start(1, 2, 3, everyone).unwrap();
        w.start(1, 4, 3, everyone).unwrap();
        w.start(7, 5, 6, everyone).unwrap();
        w.take();
        check(&mut w, |_, f| Some(f));
        assert!(w.take().0.is_empty(), "nothing to end");
        // The one watched goes to another zone: it ends, it doesn't follow.
        check(&mut w, |id, f| Some(Facts { zone: if id == 6 { 9 } else { f.zone }, ..f }));
        assert_eq!(ended(&mut w), [(5, 6, Why::Zone)]);
        // The one two watch leaves: both end.
        w.left(3);
        assert_eq!(ended(&mut w), [(2, 3, Why::Left), (4, 3, Why::Left)]);
        w.start(7, 2, 3, everyone).unwrap();
        w.start(8, 4, 5, everyone).unwrap();
        w.take();
        w.stopped(7);
        assert_eq!(ended(&mut w), [(2, 3, Why::Resource)]);
        // A spectator gone from the network's list (gone, or back over a new
        // connection, in sight): it ends.
        check(&mut w, |_, f| Some(Facts { watching: None, ..f }));
        assert_eq!(ended(&mut w), [(4, 5, Why::Left)]);
        w.start(8, 4, 5, everyone).unwrap();
        w.take();
        check(&mut w, |id, f| (id != 5).then_some(f));
        assert_eq!(ended(&mut w), [(4, 5, Why::Left)]);
    }

    #[test]
    fn watching_someone_who_starts_to_spectate_ends() {
        let mut w = Watches::default();
        w.start(1, 2, 3, everyone).unwrap();
        w.take();
        w.start(1, 3, 4, everyone).unwrap();
        let (out, told) = w.take();
        assert_eq!(told[0], Told::Stopped { admin: 2, target: 3, why: Why::Spectating });
        assert_eq!(told[1], Told::Started { admin: 3, target: 4 });
        assert_eq!(out.iter().map(|o| (o.admin, o.target)).collect::<Vec<_>>(), [(2, None), (3, Some(4))]);
    }
}
