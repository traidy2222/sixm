//! People the server's scripts stand in the world for everyone
//! (`npc.create`): a shopkeeper, a job giver, a guard. Each has a model, a
//! place and a heading, a zone (FiveM's routing bucket), and may play one of
//! the game's scenarios and carry the game's interaction with a script's
//! words, whose press the scripts hear as `npc_interact`.
//!
//! Nothing is made here: each game stands its own copy, with the machinery of
//! `peds.place` (held still, unhurt, deaf to the world), near its player only.
//! Games are told in an event of their own, [`EVENT`], sent only to a game
//! that said [`READY`] when it joined (as `sixm:voice:wideband` is said: every
//! bit of the capability word is taken or claimed). Its kinds:
//! - `("npc", id, model, [x, y, z], heading, {preset?, scenario?, invincible, frozen, interact?})`:
//!   a person in its zone, new or changed;
//! - `("npc_gone", id)`;
//! - `("npc_reset")`: forget every person (the player changed zone; the
//!   people of the new one follow).
//!
//! A game is told of the people of its own zone only: when it comes in, when
//! its zone changes, and of each change after. A press comes back as the
//! game's event [`PRESS`] `(id)`, which is checked here (the zone, the
//! distance, how often) before the scripts hear it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use sixm_script::Json;

/// The event the people are told in. Server scripts may not send it.
pub const EVENT: &str = "sixm:npcs";
/// Argument-free, from a game that takes [`EVENT`]: said once a connection is
/// up. A game that never says it is told nothing (its player sees nobody).
pub const READY: &str = "sixm:npcs:ok";
/// What a game sends when its player presses the interaction on a person;
/// scripts never hear it as such.
pub const PRESS: &str = "sixm:npc";
/// Most people one resource keeps.
pub const MOST_PER_RESOURCE: usize = 256;
/// Most people on the server, all resources together.
pub const MOST: usize = 2048;
/// Most `create` and `set` one resource may ask for in [`RATE_WINDOW`].
pub const RATE: usize = 100;
const RATE_WINDOW: Duration = Duration::from_secs(1);
/// Furthest a player's last place may be from a person they press (m): the
/// game shows the interaction within about 2 m, and a state is a moment old.
pub const REACH: f32 = 4.0;
/// How often one player's presses are heard.
pub const PRESS_EVERY: Duration = Duration::from_millis(250);
/// Most bytes of an interaction's words, of a name.
pub const MOST_WORDS: usize = 60;
pub const MOST_NAME: usize = 64;
/// Furthest from 0 a place may be, on each axis (m).
pub const FURTHEST: f32 = 100_000.;

#[derive(Clone, Debug, PartialEq)]
pub struct Npc {
    pub model: u64,
    pub pos: [f32; 3],
    /// Degrees, 0 north, counter-clockwise (as FiveM's).
    pub heading: f32,
    pub zone: u32,
    /// The key of a look, as `skin.preset` gives it.
    pub preset: Option<u32>,
    /// One of the game's scenarios, by its hash.
    pub scenario: Option<u32>,
    pub invincible: bool,
    pub frozen: bool,
    /// A name for the scripts; not shown.
    pub name: Option<String>,
    /// The words of the game's interaction on them; none, no interaction.
    pub interact: Option<String>,
}

impl Npc {
    /// One of `model` at `pos`, facing north, in zone 0, held still and unhurt.
    pub fn new(model: u64, pos: [f32; 3]) -> Npc {
        Npc {
            model,
            pos,
            heading: 0.,
            zone: 0,
            preset: None,
            scenario: None,
            invincible: true,
            frozen: true,
            name: None,
            interact: None,
        }
    }

    /// Why it can't be, if it can't.
    pub fn check(&self) -> Result<(), String> {
        if self.model == 0 {
            return Err("a model is needed".into());
        }
        if !self
            .pos
            .iter()
            .all(|v| v.is_finite() && v.abs() <= FURTHEST)
            || !self.heading.is_finite()
        {
            return Err(format!(
                "a place is a number within {FURTHEST} of 0 on each axis"
            ));
        }
        if self
            .interact
            .as_ref()
            .is_some_and(|w| w.len() > MOST_WORDS || w.trim().is_empty())
        {
            return Err(format!("interact is up to {MOST_WORDS} bytes of words"));
        }
        if self.name.as_ref().is_some_and(|n| n.len() > MOST_NAME) {
            return Err(format!("a name is up to {MOST_NAME} bytes"));
        }
        Ok(())
    }
}

/// What `npc.set` changes: each field given replaces the one there.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    pub model: Option<u64>,
    pub pos: [Option<f32>; 3],
    pub heading: Option<f32>,
    pub zone: Option<u32>,
    pub preset: Option<Option<u32>>,
    pub scenario: Option<Option<u32>>,
    pub invincible: Option<bool>,
    pub frozen: Option<bool>,
    pub name: Option<Option<String>>,
    pub interact: Option<Option<String>>,
}

impl Change {
    /// Puts each field given on `n`.
    pub fn apply_to(&self, n: &mut Npc) {
        if let Some(m) = self.model {
            n.model = m;
        }
        for (i, v) in self.pos.iter().enumerate() {
            if let Some(v) = v {
                n.pos[i] = *v;
            }
        }
        if let Some(h) = self.heading {
            n.heading = h.rem_euclid(360.);
        }
        if let Some(z) = self.zone {
            n.zone = z;
        }
        if let Some(p) = self.preset {
            n.preset = p;
        }
        if let Some(s) = self.scenario {
            n.scenario = s;
        }
        if let Some(i) = self.invincible {
            n.invincible = i;
        }
        if let Some(f) = self.frozen {
            n.frozen = f;
        }
        if let Some(name) = &self.name {
            n.name.clone_from(name);
        }
        if let Some(words) = &self.interact {
            n.interact.clone_from(words);
        }
    }
}

struct Row {
    /// The running copy of the resource that made it (a restart is a new one).
    owner: u64,
    resource: String,
    npc: Npc,
}

/// Event [`EVENT`] with `args`, for player `to`'s game.
#[derive(Clone, Debug, PartialEq)]
pub struct Out {
    pub to: u32,
    pub args: Vec<Json>,
}

/// A player as the rules need them: id, zone, and whether their game said
/// [`READY`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seen {
    pub id: u32,
    pub zone: u32,
    pub takes: bool,
}

/// Why a press is not heard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    NoSuchPerson,
    NoInteraction,
    OtherZone,
    TooFar,
    TooOften,
}

#[derive(Default)]
pub struct Npcs {
    last: u64,
    rows: BTreeMap<u64, Row>,
    /// The zone each game was last told the people of.
    told: BTreeMap<u32, u32>,
    out: Vec<Out>,
    /// When each resource last created or changed one, for [`RATE`].
    asked: BTreeMap<u64, VecDeque<Instant>>,
    /// When each player's last press was heard.
    pressed: BTreeMap<u32, Instant>,
    /// The players whose game said [`READY`].
    ready: BTreeSet<u32>,
}

fn hex8(v: u32) -> Json {
    Json::from(format!("{v:08x}"))
}

fn set_args(id: u64, n: &Npc) -> Vec<Json> {
    let mut opts = serde_json::Map::new();
    if let Some(p) = n.preset {
        opts.insert("preset".into(), hex8(p));
    }
    if let Some(s) = n.scenario {
        opts.insert("scenario".into(), hex8(s));
    }
    opts.insert("invincible".into(), Json::from(n.invincible));
    opts.insert("frozen".into(), Json::from(n.frozen));
    if let Some(w) = &n.interact {
        opts.insert("interact".into(), Json::from(w.as_str()));
    }
    vec![
        Json::from("npc"),
        Json::from(id),
        Json::from(format!("{:016x}", n.model)),
        Json::from(
            n.pos
                .iter()
                .map(|v| Json::from(f64::from(*v)))
                .collect::<Vec<_>>(),
        ),
        Json::from(f64::from(n.heading)),
        Json::Object(opts),
    ]
}

fn gone_args(id: u64) -> Vec<Json> {
    vec![Json::from("npc_gone"), Json::from(id)]
}

impl Npcs {
    /// Whether there is nothing to keep up: no person, and no game told of any.
    pub fn idle(&self) -> bool {
        self.rows.is_empty() && self.told.is_empty() && self.out.is_empty()
    }

    /// A rate check for resource copy `owner`, counted when it passes.
    fn may(&mut self, owner: u64, now: Instant) -> Result<(), String> {
        let asked = self.asked.entry(owner).or_default();
        while asked
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= RATE_WINDOW)
        {
            asked.pop_front();
        }
        if asked.len() >= RATE {
            return Err(format!("at most {RATE} people made or changed a second"));
        }
        asked.push_back(now);
        Ok(())
    }

    /// Each game told of `zone`, to be sent `args`.
    fn tell_zone(&mut self, zone: u32, args: &[Json]) {
        for (&to, &z) in &self.told {
            if z == zone {
                self.out.push(Out {
                    to,
                    args: args.to_vec(),
                });
            }
        }
    }

    /// Stands `npc` for resource copy `owner` (of resource `resource`): its id.
    pub fn create(
        &mut self,
        owner: u64,
        resource: &str,
        npc: Npc,
        now: Instant,
    ) -> Result<u64, String> {
        npc.check()?;
        if self.rows.values().filter(|r| r.owner == owner).count() >= MOST_PER_RESOURCE {
            return Err(format!(
                "a resource keeps at most {MOST_PER_RESOURCE} people"
            ));
        }
        if self.rows.len() >= MOST {
            return Err(format!("the server keeps at most {MOST} people"));
        }
        self.may(owner, now)?;
        self.last += 1;
        let id = self.last;
        self.tell_zone(npc.zone, &set_args(id, &npc));
        self.rows.insert(
            id,
            Row {
                owner,
                resource: resource.to_owned(),
                npc,
            },
        );
        Ok(id)
    }

    /// Changes person `id`, if resource copy `owner` made it.
    pub fn set(
        &mut self,
        owner: u64,
        id: u64,
        change: &Change,
        now: Instant,
    ) -> Result<(), String> {
        let Some(row) = self.rows.get(&id) else {
            return Err("no such person".into());
        };
        if row.owner != owner {
            return Err("another resource's person".into());
        }
        let mut npc = row.npc.clone();
        change.apply_to(&mut npc);
        npc.check()?;
        if npc == row.npc {
            return Ok(());
        }
        let before = row.npc.zone;
        self.may(owner, now)?;
        if before != npc.zone {
            self.tell_zone(before, &gone_args(id));
        }
        self.tell_zone(npc.zone, &set_args(id, &npc));
        if let Some(row) = self.rows.get_mut(&id) {
            row.npc = npc;
        }
        Ok(())
    }

    /// Takes person `id` away, if resource copy `owner` made it.
    pub fn remove(&mut self, owner: u64, id: u64) -> bool {
        if self.rows.get(&id).is_none_or(|r| r.owner != owner) {
            return false;
        }
        let row = self.rows.remove(&id).expect("checked");
        self.tell_zone(row.npc.zone, &gone_args(id));
        true
    }

    /// Resource copy `owner` stopped (or was started again): its people go.
    pub fn stopped(&mut self, owner: u64) {
        self.asked.remove(&owner);
        let ids: Vec<u64> = self
            .rows
            .iter()
            .filter(|(_, r)| r.owner == owner)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.remove(owner, id);
        }
    }

    /// Player `id` left: nothing more for their game.
    pub fn left(&mut self, id: u32) {
        self.ready.remove(&id);
        self.told.remove(&id);
        self.pressed.remove(&id);
        self.out.retain(|o| o.to != id);
    }

    /// Player `id`'s game said [`READY`]: it takes [`EVENT`].
    pub fn ready(&mut self, id: u32) {
        self.ready.insert(id);
    }

    /// Whether player `id`'s game said [`READY`].
    pub fn takes(&self, id: u32) -> bool {
        self.ready.contains(&id)
    }

    /// Brings each game up to its zone: one that comes in, or whose zone
    /// changed, is told every person there (after a reset, for one told of
    /// another zone before). `players` is everyone in now.
    pub fn sync(&mut self, players: &[Seen]) {
        self.told
            .retain(|id, _| players.iter().any(|p| p.id == *id && p.takes));
        if self.rows.is_empty() {
            // Nobody to keep up: a game told of nobody needs nothing more.
            self.told.clear();
            return;
        }
        for p in players.iter().filter(|p| p.takes) {
            let before = self.told.get(&p.id).copied();
            if before == Some(p.zone) {
                continue;
            }
            if before.is_some() {
                self.out.push(Out {
                    to: p.id,
                    args: vec![Json::from("npc_reset")],
                });
            }
            for (&id, r) in &self.rows {
                if r.npc.zone == p.zone {
                    self.out.push(Out {
                        to: p.id,
                        args: set_args(id, &r.npc),
                    });
                }
            }
            self.told.insert(p.id, p.zone);
        }
    }

    /// What to send since the last time.
    pub fn take(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    /// Player `player`, in `zone` and last at `at`, pressed the interaction
    /// on person `id`: whether the scripts hear it.
    pub fn press(
        &mut self,
        player: u32,
        id: u64,
        zone: u32,
        at: Option<[f32; 3]>,
        now: Instant,
    ) -> Result<(), Refused> {
        let n = &self.rows.get(&id).ok_or(Refused::NoSuchPerson)?.npc;
        if n.interact.is_none() {
            return Err(Refused::NoInteraction);
        }
        if n.zone != zone {
            return Err(Refused::OtherZone);
        }
        let near = at.is_some_and(|a| {
            let d: f32 = a.iter().zip(&n.pos).map(|(a, b)| (a - b) * (a - b)).sum();
            d <= REACH * REACH
        });
        if !near {
            return Err(Refused::TooFar);
        }
        if self
            .pressed
            .get(&player)
            .is_some_and(|t| now.saturating_duration_since(*t) < PRESS_EVERY)
        {
            return Err(Refused::TooOften);
        }
        self.pressed.insert(player, now);
        Ok(())
    }

    pub fn get(&self, id: u64) -> Option<(&str, &Npc)> {
        self.rows.get(&id).map(|r| (r.resource.as_str(), &r.npc))
    }

    /// Every person, by id.
    pub fn all(&self) -> impl Iterator<Item = (u64, &str, &Npc)> {
        self.rows
            .iter()
            .map(|(id, r)| (*id, r.resource.as_str(), &r.npc))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOP: u64 = 1;
    const GUARDS: u64 = 2;

    fn clerk(zone: u32) -> Npc {
        Npc {
            zone,
            interact: Some("Talk".into()),
            ..Npc::new(0x0c61_2b03_bf8b_de40, [10., 20., 30.])
        }
    }

    fn seen(id: u32, zone: u32) -> Seen {
        Seen {
            id,
            zone,
            takes: true,
        }
    }

    fn kinds(out: &[Out], to: u32) -> Vec<String> {
        out.iter()
            .filter(|o| o.to == to)
            .map(|o| match o.args[0].as_str() {
                Some("npc_reset") => "reset".to_owned(),
                Some(kind) => format!("{kind} {}", o.args[1]),
                None => "?".to_owned(),
            })
            .collect()
    }

    #[test]
    fn what_a_game_is_sent() {
        let n = Npc {
            heading: 90.,
            preset: Some(0xc3cf_4581),
            scenario: Some(0x03f4_c5c7),
            frozen: false,
            ..clerk(0)
        };
        assert_eq!(
            set_args(7, &n),
            vec![
                Json::from("npc"),
                Json::from(7),
                Json::from("0c612b03bf8bde40"),
                serde_json::json!([10.0, 20.0, 30.0]),
                Json::from(90.0),
                serde_json::json!({"preset": "c3cf4581", "scenario": "03f4c5c7", "invincible": true, "frozen": false, "interact": "Talk"}),
            ]
        );
        assert_eq!(gone_args(7), vec![Json::from("npc_gone"), Json::from(7)]);
    }

    /// A game coming in is told every person of its zone, and only those;
    /// one of a game that didn't say [`READY`] is told nothing.
    #[test]
    fn a_game_is_told_the_people_of_its_zone() {
        let mut n = Npcs::default();
        let now = Instant::now();
        let a = n.create(SHOP, "shop", clerk(0), now).unwrap();
        let b = n.create(SHOP, "shop", clerk(5), now).unwrap();
        assert!(n.take().is_empty(), "no game told yet");
        n.sync(&[
            seen(1, 0),
            seen(2, 5),
            Seen {
                id: 3,
                zone: 0,
                takes: false,
            },
        ]);
        let out = n.take();
        assert_eq!(kinds(&out, 1), [format!("npc {a}")]);
        assert_eq!(kinds(&out, 2), [format!("npc {b}")]);
        assert!(kinds(&out, 3).is_empty(), "an old game");
        n.sync(&[seen(1, 0), seen(2, 5)]);
        assert!(n.take().is_empty(), "told once");
        // A change goes to the zone's games alone; a new one too.
        let c = n.create(GUARDS, "guards", clerk(5), now).unwrap();
        n.set(
            SHOP,
            a,
            &Change {
                heading: Some(450.),
                ..Change::default()
            },
            now,
        )
        .unwrap();
        let out = n.take();
        assert_eq!(kinds(&out, 1), [format!("npc {a}")]);
        assert_eq!(out[1].args[4], Json::from(90.0), "headings within 0 to 360");
        assert_eq!(kinds(&out, 2), [format!("npc {c}")]);
        // The same again is nothing to send.
        n.set(
            SHOP,
            a,
            &Change {
                heading: Some(90.),
                ..Change::default()
            },
            now,
        )
        .unwrap();
        assert!(n.take().is_empty());
    }

    /// A game whose zone changes forgets the people of the old zone and is
    /// told those of the new; a person moved to another zone leaves one and
    /// comes in the other.
    #[test]
    fn zones_change() {
        let mut n = Npcs::default();
        let now = Instant::now();
        let a = n.create(SHOP, "shop", clerk(0), now).unwrap();
        let b = n.create(SHOP, "shop", clerk(5), now).unwrap();
        n.sync(&[seen(1, 0), seen(2, 5)]);
        n.take();
        n.sync(&[seen(1, 5), seen(2, 5)]);
        assert_eq!(
            kinds(&n.take(), 1),
            ["reset".to_owned(), format!("npc {b}")]
        );
        n.set(
            SHOP,
            a,
            &Change {
                zone: Some(5),
                ..Change::default()
            },
            now,
        )
        .unwrap();
        let out = n.take();
        assert_eq!(kinds(&out, 1), [format!("npc {a}")]);
        assert_eq!(kinds(&out, 2), [format!("npc {a}")]);
        n.set(
            SHOP,
            a,
            &Change {
                zone: Some(0),
                ..Change::default()
            },
            now,
        )
        .unwrap();
        assert_eq!(kinds(&n.take(), 1), [format!("npc_gone {a}")]);
        // A player who left is told nothing more, and told all again if back.
        n.left(1);
        assert!(n.remove(SHOP, b));
        assert_eq!(kinds(&n.take(), 2), [format!("npc_gone {b}")]);
        n.sync(&[seen(1, 0)]);
        assert_eq!(kinds(&n.take(), 1), [format!("npc {a}")]);
    }

    /// Only the resource that made a person changes or takes it away; its
    /// stop takes all of its people away.
    #[test]
    fn a_person_is_its_resources() {
        let mut n = Npcs::default();
        let now = Instant::now();
        let a = n.create(SHOP, "shop", clerk(0), now).unwrap();
        let c = n.create(GUARDS, "guards", clerk(0), now).unwrap();
        n.sync(&[seen(1, 0)]);
        n.take();
        assert_eq!(
            n.set(
                GUARDS,
                a,
                &Change {
                    frozen: Some(false),
                    ..Change::default()
                },
                now
            ),
            Err("another resource's person".into())
        );
        assert_eq!(
            n.set(SHOP, 99, &Change::default(), now),
            Err("no such person".into())
        );
        assert!(!n.remove(GUARDS, a));
        assert_eq!(n.get(a).map(|(r, _)| r), Some("shop"));
        n.stopped(SHOP);
        assert_eq!(kinds(&n.take(), 1), [format!("npc_gone {a}")]);
        assert!(n.get(a).is_none() && n.get(c).is_some());
        assert_eq!(n.all().count(), 1);
        // The last one gone: nothing to keep up.
        n.stopped(GUARDS);
        n.take();
        n.sync(&[seen(1, 0)]);
        assert!(n.idle());
    }

    #[test]
    fn limits() {
        let mut n = Npcs::default();
        let now = Instant::now();
        assert!(
            n.create(
                SHOP,
                "shop",
                Npc {
                    pos: [f32::NAN, 0., 0.],
                    ..clerk(0)
                },
                now
            )
            .is_err()
        );
        assert!(
            n.create(
                SHOP,
                "shop",
                Npc {
                    pos: [2e5, 0., 0.],
                    ..clerk(0)
                },
                now
            )
            .is_err()
        );
        assert!(
            n.create(
                SHOP,
                "shop",
                Npc {
                    interact: Some("x".repeat(61)),
                    ..clerk(0)
                },
                now
            )
            .is_err()
        );
        assert!(
            n.create(
                SHOP,
                "shop",
                Npc {
                    interact: Some("  ".into()),
                    ..clerk(0)
                },
                now
            )
            .is_err()
        );
        assert!(
            n.create(
                SHOP,
                "shop",
                Npc {
                    model: 0,
                    ..clerk(0)
                },
                now
            )
            .is_err()
        );
        for _ in 0..RATE {
            n.create(SHOP, "shop", clerk(0), now).unwrap();
        }
        assert!(
            n.create(SHOP, "shop", clerk(0), now)
                .unwrap_err()
                .contains("a second")
        );
        assert!(
            n.create(GUARDS, "guards", clerk(0), now).is_ok(),
            "each resource its own rate"
        );
        let mut t = now;
        while n.all().filter(|(_, r, _)| *r == "shop").count() < MOST_PER_RESOURCE {
            t += RATE_WINDOW;
            for _ in 0..RATE {
                if n.create(SHOP, "shop", clerk(0), t).is_err() {
                    break;
                }
            }
        }
        assert!(
            n.create(SHOP, "shop", clerk(0), t + RATE_WINDOW)
                .unwrap_err()
                .contains("at most 256")
        );
    }

    /// A press is heard from a player in the person's zone, within reach, on a
    /// person with an interaction, a few times a second at most.
    #[test]
    fn presses() {
        let mut n = Npcs::default();
        let now = Instant::now();
        let a = n.create(SHOP, "shop", clerk(0), now).unwrap();
        let mute = n
            .create(
                SHOP,
                "shop",
                Npc {
                    interact: None,
                    ..clerk(0)
                },
                now,
            )
            .unwrap();
        let here = Some([11., 21., 30.]);
        assert_eq!(n.press(1, 99, 0, here, now), Err(Refused::NoSuchPerson));
        assert_eq!(n.press(1, mute, 0, here, now), Err(Refused::NoInteraction));
        assert_eq!(n.press(1, a, 3, here, now), Err(Refused::OtherZone));
        assert_eq!(
            n.press(1, a, 0, Some([15., 20., 30.]), now),
            Err(Refused::TooFar)
        );
        assert_eq!(
            n.press(1, a, 0, None, now),
            Err(Refused::TooFar),
            "nowhere yet"
        );
        assert_eq!(n.press(1, a, 0, here, now), Ok(()));
        assert_eq!(
            n.press(1, a, 0, here, now + Duration::from_millis(100)),
            Err(Refused::TooOften)
        );
        assert_eq!(
            n.press(2, a, 0, here, now + Duration::from_millis(100)),
            Ok(()),
            "each player their own"
        );
        assert_eq!(n.press(1, a, 0, here, now + PRESS_EVERY), Ok(()));
    }
}
