//! People the server's scripts stand for everyone (`npc.create` there), as
//! this game is told in the server's event [`EVENT`], which it asks for by
//! saying [`READY`] once connected (a server from before them hands it to
//! its scripts, which pass over it): `("npc", id, model, [x, y, z], heading,
//! {preset?, scenario?, invincible, frozen, interact?})`, `("npc_gone", id)`
//! and `("npc_reset")`. The server tells this game of the people of its
//! player's zone only.
//!
//! They are stood with the machinery of `peds.place` (`race_organizers`): one
//! more set of placed people, [`OWNER`]'s, which shares the game's 64 with the
//! race and the resources. Only the nearest [`NEAR_MOST`] within 160 m are in
//! it; each is made within 120 m of the player, held still, unhurt and deaf to
//! the world. Those with `interact` carry the game's interaction with those
//! words; a press is sent back to the server as event [`PRESS`] `(id)`.
//!
//! What a placed person does beyond standing ([`Extras`]: a scenario, not
//! held still, not unhurt) is done here, on the people of every set: the
//! server's, and those a resource placed with a `scenario`.
//!
//! Forgotten when the connection ends: the server tells them again.
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Guid, Mod, natives as n};
use serde_json::Value as Json;

use crate::race_organizers::Want;

/// The event the server tells this game of its people in; resources never
/// hear it.
pub const EVENT: &str = "sixm:npcs";
/// Said once a connection is up: this game takes [`EVENT`].
pub const READY: &str = "sixm:npcs:ok";
/// The set of placed people the server's are: no resource has this name.
pub const OWNER: &str = "\u{0}server";
/// What this game sends when its player presses the interaction on one.
pub const PRESS: &str = "sixm:npc";
/// Most in the set at once: the nearest.
pub const NEAR_MOST: usize = 24;
/// Considered within this many metres of the player: they are made within
/// 120 m, and taken away past 160 m.
const WITHIN: f32 = 160.0;
/// Most kept: the server keeps fewer; this only bounds a wrong server.
const MOST: usize = 4096;
/// How long a scenario is given to start before it is started again.
const SCENARIO_AGAIN: Duration = Duration::from_secs(5);

/// What a placed person does beyond standing held, unhurt and deaf.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extras {
    /// One of the game's scenarios, by its hash.
    pub scenario: Option<u32>,
    pub frozen: bool,
    pub invincible: bool,
}

impl Extras {
    /// As every placed person is made: held still and unhurt.
    pub const PLACED: Extras = Extras {
        scenario: None,
        frozen: true,
        invincible: true,
    };
}

impl Default for Extras {
    fn default() -> Self {
        Extras::PLACED
    }
}

/// One of the server's people.
#[derive(Clone, Debug, PartialEq)]
pub struct Npc {
    pub model: u64,
    pub at: [f32; 3],
    /// Degrees, 0 north, counter-clockwise.
    pub heading: f32,
    pub preset: Option<u32>,
    pub extras: Extras,
    /// The words of the game's interaction on them.
    pub interact: Option<String>,
}

static KNOWN: Mutex<BTreeMap<u64, Npc>> = Mutex::new(BTreeMap::new());

fn known() -> std::sync::MutexGuard<'static, BTreeMap<u64, Npc>> {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, PartialEq)]
enum Said {
    Set(u64, Npc),
    Gone(u64),
    Reset,
}

fn three(v: &Json) -> Option<[f32; 3]> {
    let a = v.as_array().filter(|a| a.len() == 3)?;
    let f = |i: usize| a[i].as_f64().map(|x| x as f32).filter(|x| x.is_finite());
    Some([f(0)?, f(1)?, f(2)?])
}

fn hex8(v: Option<&Json>) -> Option<Option<u32>> {
    match v {
        None | Some(Json::Null) => Some(None),
        Some(v) => {
            let s = v.as_str().filter(|s| s.len() == 8)?;
            Some(Some(u32::from_str_radix(s, 16).ok()?))
        }
    }
}

/// What one event of these kinds says. `None`: not one of them, or not one
/// this game can read.
fn read(args: &[Json]) -> Option<Said> {
    match (args.first()?.as_str()?, args.len()) {
        ("npc_reset", 1) => Some(Said::Reset),
        ("npc_gone", 2) => Some(Said::Gone(args[1].as_u64()?)),
        ("npc", 6) => {
            let id = args[1].as_u64()?;
            let model = u64::from_str_radix(args[2].as_str()?, 16)
                .ok()
                .filter(|m| *m != 0)?;
            let heading = args[4]
                .as_f64()
                .map(|h| h as f32)
                .filter(|h| h.is_finite())?;
            let opts = args[5].as_object()?;
            let flag = |k: &str| opts.get(k).and_then(Json::as_bool).unwrap_or(true);
            let interact = opts
                .get("interact")
                .and_then(Json::as_str)
                .filter(|w| !w.trim().is_empty())
                .map(str::to_owned);
            Some(Said::Set(
                id,
                Npc {
                    model,
                    at: three(&args[3])?,
                    heading: heading.rem_euclid(360.0),
                    preset: hex8(opts.get("preset"))?,
                    extras: Extras {
                        scenario: hex8(opts.get("scenario"))?.filter(|h| *h != 0),
                        frozen: flag("frozen"),
                        invincible: flag("invincible"),
                    },
                    interact,
                },
            ))
        }
        _ => None,
    }
}

/// Takes one [`EVENT`] from the server; one this game can't read is passed
/// over.
pub fn apply(args: &[Json]) {
    let mut k = known();
    match read(args) {
        Some(Said::Reset) => k.clear(),
        Some(Said::Gone(id)) => {
            k.remove(&id);
        }
        Some(Said::Set(id, npc)) if k.len() < MOST || k.contains_key(&id) => {
            k.insert(id, npc);
        }
        _ => {}
    }
}

/// A scenario's hash as a script writes it: 1 to 8 hex digits (`0x`
/// allowed), not 0.
pub fn scenario_text(text: &str) -> Option<u32> {
    let hex = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    if hex.is_empty() || hex.len() > 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok().filter(|h| *h != 0)
}

/// The same, given as a whole number from 1.
pub fn scenario_number(n: f64) -> Option<u32> {
    (n.fract() == 0. && (1. ..=f64::from(u32::MAX)).contains(&n)).then_some(n as u32)
}

/// The connection ended.
pub fn clear() {
    known().clear();
}

/// How many are known.
pub fn count() -> usize {
    known().len()
}

/// The server's people to stand now, in the order of their ids: the
/// [`NEAR_MOST`] nearest to `me` within [`WITHIN`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Near {
    pub ids: Vec<u64>,
    pub wants: Vec<Want>,
    pub words: Vec<Option<String>>,
    pub extras: Vec<Extras>,
}

fn choose(all: &BTreeMap<u64, Npc>, me: [f32; 3]) -> Near {
    let gap = |n: &Npc| {
        n.at.iter()
            .zip(me)
            .map(|(a, b)| (a - b) * (a - b))
            .sum::<f32>()
    };
    let mut close: Vec<(f32, u64, &Npc)> = all
        .iter()
        .map(|(id, n)| (gap(n), *id, n))
        .filter(|(d, _, _)| *d <= WITHIN * WITHIN)
        .collect();
    close.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    close.truncate(NEAR_MOST);
    // By id: the same people keep their places as the player moves.
    close.sort_by_key(|c| c.1);
    let mut near = Near::default();
    for (_, id, n) in close {
        near.ids.push(id);
        near.wants.push(Want {
            at: n.at,
            heading: n.heading,
            model: n.model,
            preset: n.preset,
            dressed: false,
            look: None,
        });
        near.words.push(n.interact.clone());
        near.extras.push(n.extras);
    }
    near
}

/// The people to stand for a player at `me`.
pub fn near(me: [f32; 3]) -> Near {
    choose(&known(), me)
}

/// Puts the server's people near the player in the placed people's lists, as
/// [`OWNER`]'s set; none takes the set away.
pub fn feed(
    near: &Near,
    peds: &mut BTreeMap<String, Vec<Want>>,
    clothes: &mut BTreeMap<String, Vec<Option<crate::outfit::Look>>>,
    prompts: &mut BTreeMap<String, Vec<Option<String>>>,
    extras: &mut BTreeMap<String, Vec<Extras>>,
) {
    if near.ids.is_empty() {
        peds.remove(OWNER);
        clothes.remove(OWNER);
        prompts.remove(OWNER);
        extras.remove(OWNER);
        return;
    }
    peds.insert(OWNER.to_owned(), near.wants.clone());
    clothes.insert(OWNER.to_owned(), vec![None; near.ids.len()]);
    prompts.insert(OWNER.to_owned(), near.words.clone());
    extras.insert(OWNER.to_owned(), near.extras.clone());
}

/// A native call [`Applied::step`] decides on.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Freeze(Guid, bool),
    Invincible(Guid, bool),
    Clear(Guid),
    Start(Guid, u32),
}

/// What was done on one person.
#[derive(Clone, Copy, Debug)]
struct Done {
    extras: Extras,
    /// When its scenario was last started.
    started: Option<Instant>,
}

/// What was done on each placed person beyond standing.
#[derive(Default)]
pub struct Applied {
    by_ped: HashMap<Guid, Done>,
}

impl Applied {
    /// One turn without the game: `here` are the people standing and held,
    /// with what each is to do. A person is made held still and unhurt;
    /// what differs is changed, a scenario the game doesn't run (a few
    /// seconds after it was started) is started again, and the people no
    /// longer here are forgotten.
    fn step(
        &mut self,
        here: &[(Guid, Extras)],
        uses: impl Fn(Guid, u32) -> bool,
        now: Instant,
    ) -> Vec<Act> {
        let mut acts = Vec::new();
        let mut kept = HashMap::with_capacity(here.len());
        for &(ped, want) in here {
            let mut done = self.by_ped.get(&ped).copied().unwrap_or(Done {
                extras: Extras::PLACED,
                started: None,
            });
            if want.frozen != done.extras.frozen {
                acts.push(Act::Freeze(ped, want.frozen));
            }
            if want.invincible != done.extras.invincible {
                acts.push(Act::Invincible(ped, want.invincible));
            }
            let again = match (want.scenario, done.started) {
                (Some(h), Some(at)) if want.scenario == done.extras.scenario => {
                    now.saturating_duration_since(at) >= SCENARIO_AGAIN && !uses(ped, h)
                }
                _ => false,
            };
            if want.scenario != done.extras.scenario || again {
                if done.extras.scenario.is_some() || again {
                    acts.push(Act::Clear(ped));
                }
                done.started = None;
                if let Some(h) = want.scenario {
                    acts.push(Act::Start(ped, h));
                    done.started = Some(now);
                }
            }
            done.extras = want;
            kept.insert(ped, done);
        }
        self.by_ped = kept;
        acts
    }

    /// One turn in the game.
    pub fn tick(&mut self, m: &Mod, here: &[(Guid, Extras)]) {
        if here.is_empty() && self.by_ped.is_empty() {
            return;
        }
        let uses = |ped: Guid, hash: u32| {
            m.call(
                n::IS_PED_USING_SCENARIO_HASH,
                &Args::new().guid(ped).hash(hash),
            )
            .is_some_and(|r| r.bool())
        };
        for act in self.step(here, uses, Instant::now()) {
            match act {
                Act::Freeze(ped, on) => {
                    m.call(n::FREEZE_ENTITY_POSITION, &Args::new().guid(ped).bool(on));
                }
                Act::Invincible(ped, on) => {
                    let _ = larp_mod_api::game::set_invincible(m, ped, on);
                }
                Act::Clear(ped) => {
                    m.call(
                        n::CLEAR_PED_TASKS,
                        &Args::new().guid(ped).bool(true).bool(false),
                    );
                }
                // Looped, entered at once, as a placed person stands.
                Act::Start(ped, hash) => {
                    m.call(
                        n::TASK_START_SCENARIO_IN_PLACE_HASH,
                        &Args::new()
                            .guid(ped)
                            .hash(hash)
                            .int(-1)
                            .bool(true)
                            .uint(0)
                            .float(-1.)
                            .bool(false),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Tests that use the one list of known people take turns.
    static TESTS: Mutex<()> = Mutex::new(());

    fn clerk(at: [f32; 3]) -> Npc {
        Npc {
            model: 0x0c61_2b03_bf8b_de40,
            at,
            heading: 90.,
            preset: None,
            extras: Extras::PLACED,
            interact: Some("Talk".into()),
        }
    }

    #[test]
    fn reads_what_the_server_sends() {
        let set = [
            json!("npc"),
            json!(7),
            json!("0c612b03bf8bde40"),
            json!([1.0, 2.0, 3.0]),
            json!(450.0),
            json!({"preset": "c3cf4581", "scenario": "03f4c5c7", "invincible": false, "frozen": true, "interact": "Talk"}),
        ];
        assert_eq!(
            read(&set),
            Some(Said::Set(
                7,
                Npc {
                    model: 0x0c61_2b03_bf8b_de40,
                    at: [1., 2., 3.],
                    heading: 90.,
                    preset: Some(0xc3cf_4581),
                    extras: Extras {
                        scenario: Some(0x03f4_c5c7),
                        frozen: true,
                        invincible: false
                    },
                    interact: Some("Talk".into()),
                }
            ))
        );
        // Fields left out are as a placed person is.
        let plain = [
            json!("npc"),
            json!(8),
            json!("ab"),
            json!([0, 0, 0]),
            json!(0),
            json!({}),
        ];
        let Some(Said::Set(8, n)) = read(&plain) else {
            panic!("{:?}", read(&plain))
        };
        assert_eq!(
            (n.extras, n.preset, n.interact),
            (Extras::PLACED, None, None)
        );
        assert_eq!(read(&[json!("npc_gone"), json!(7)]), Some(Said::Gone(7)));
        assert_eq!(read(&[json!("npc_reset")]), Some(Said::Reset));
        for bad in [
            vec![
                json!("npc"),
                json!(7),
                json!("0"),
                json!([0, 0, 0]),
                json!(0),
                json!({}),
            ],
            vec![
                json!("npc"),
                json!(7),
                json!("ab"),
                json!([0, 0]),
                json!(0),
                json!({}),
            ],
            vec![
                json!("npc"),
                json!(7),
                json!("ab"),
                json!([0, 0, 0]),
                json!(0),
                json!({"preset": "123"}),
            ],
            vec![
                json!("npc"),
                json!(7),
                json!("ab"),
                json!([0, 0, 0]),
                json!(0),
            ],
            vec![json!("npc_gone"), json!("x")],
        ] {
            assert_eq!(read(&bad), None, "{bad:?}");
        }
    }

    /// What the server says is kept; a reset forgets everyone.
    #[test]
    fn the_server_says_who_stands() {
        let _turn = TESTS.lock().unwrap_or_else(|e| e.into_inner());
        clear();
        let one = vec![
            json!("npc"),
            json!(1),
            json!("ab"),
            json!([0, 0, 0]),
            json!(0),
            json!({}),
        ];
        let two = vec![
            json!("npc"),
            json!(2),
            json!("ab"),
            json!([5, 0, 0]),
            json!(0),
            json!({}),
        ];
        apply(&one);
        apply(&two);
        assert_eq!(count(), 2);
        apply(&[json!("npc_gone"), json!(1)]);
        assert_eq!(near([0.; 3]).ids, [2]);
        apply(&[json!("npc"), json!("bad")]);
        assert_eq!(count(), 1, "an unreadable one is passed over");
        apply(&[json!("npc_reset")]);
        assert_eq!(count(), 0);
        clear();
    }

    #[test]
    fn a_scenario_is_its_hash() {
        assert_eq!(scenario_text("03f4c5c7"), Some(0x03f4_c5c7));
        assert_eq!(scenario_text("0x7"), Some(7));
        for bad in ["", "0", "xyz", "123456789", "0x"] {
            assert_eq!(scenario_text(bad), None, "{bad}");
        }
        assert_eq!(scenario_number(7.0), Some(7));
        for bad in [0.0, -1.0, 1.5, 5e9] {
            assert_eq!(scenario_number(bad), None, "{bad}");
        }
    }

    /// The nearest within 160 m, at most [`NEAR_MOST`], in the order of their
    /// ids, with their words and what they do.
    #[test]
    fn the_nearest_are_stood() {
        let mut all = BTreeMap::new();
        for i in 0..40u64 {
            all.insert(100 - i, clerk([i as f32 * 5., 0., 0.]));
        }
        all.insert(500, clerk([0., 170., 0.]));
        all.insert(
            501,
            Npc {
                interact: None,
                extras: Extras {
                    scenario: Some(9),
                    ..Extras::PLACED
                },
                ..clerk([0., 1., 0.])
            },
        );
        let near = choose(&all, [0.; 3]);
        assert_eq!(near.ids.len(), NEAR_MOST);
        assert!(near.ids.windows(2).all(|w| w[0] < w[1]), "by id");
        assert!(near.ids.contains(&501) && near.ids.contains(&100) && !near.ids.contains(&500));
        assert!(
            !near.ids.contains(&(100 - 23)),
            "the 25th nearest is left out"
        );
        let i = near.ids.iter().position(|id| *id == 501).unwrap();
        assert_eq!(
            (near.words[i].as_deref(), near.extras[i].scenario),
            (None, Some(9))
        );
        assert_eq!(near.wants[i].at, [0., 1., 0.]);
        assert_eq!(near.wants[i].heading, 90.);
        let j = near.ids.iter().position(|id| *id == 100).unwrap();
        assert_eq!(near.words[j].as_deref(), Some("Talk"));
        assert!(choose(&all, [1e4, 0., 0.]).ids.is_empty());
    }

    #[test]
    fn fed_as_the_servers_set() {
        let mut all = BTreeMap::new();
        all.insert(3, clerk([1., 0., 0.]));
        let near = choose(&all, [0.; 3]);
        let (mut peds, mut clothes, mut prompts, mut extras) = Default::default();
        feed(&near, &mut peds, &mut clothes, &mut prompts, &mut extras);
        assert_eq!(peds[OWNER].len(), 1);
        assert_eq!(clothes[OWNER], vec![None]);
        assert_eq!(prompts[OWNER], vec![Some("Talk".to_owned())]);
        assert_eq!(extras[OWNER], vec![Extras::PLACED]);
        feed(
            &Near::default(),
            &mut peds,
            &mut clothes,
            &mut prompts,
            &mut extras,
        );
        assert!(peds.is_empty() && clothes.is_empty() && prompts.is_empty() && extras.is_empty());
    }

    const A: Guid = Guid { low: 1, high: 0 };
    const B: Guid = Guid { low: 2, high: 0 };

    /// A person made as placed needs nothing; one not held still or not
    /// unhurt is changed once; a scenario starts, starts again when the game
    /// doesn't run it a few seconds later, and is cleared when no longer
    /// asked for.
    #[test]
    fn what_a_person_does_beyond_standing() {
        let mut a = Applied::default();
        let t = Instant::now();
        assert!(a.step(&[(A, Extras::PLACED)], |_, _| false, t).is_empty());
        let loose = Extras {
            frozen: false,
            invincible: false,
            scenario: None,
        };
        assert_eq!(
            a.step(&[(A, loose)], |_, _| false, t),
            [Act::Freeze(A, false), Act::Invincible(A, false)]
        );
        assert!(a.step(&[(A, loose)], |_, _| false, t).is_empty(), "once");
        let smoking = Extras {
            scenario: Some(7),
            ..Extras::PLACED
        };
        assert_eq!(
            a.step(&[(B, smoking)], |_, _| false, t),
            [Act::Start(B, 7)],
            "A gone, B new"
        );
        assert!(
            a.step(&[(B, smoking)], |_, _| true, t + SCENARIO_AGAIN)
                .is_empty(),
            "running"
        );
        assert!(
            a.step(&[(B, smoking)], |_, _| false, t + Duration::from_secs(1))
                .is_empty(),
            "not yet"
        );
        assert_eq!(
            a.step(&[(B, smoking)], |_, _| false, t + SCENARIO_AGAIN),
            [Act::Clear(B), Act::Start(B, 7)]
        );
        let other = Extras {
            scenario: Some(8),
            ..Extras::PLACED
        };
        assert_eq!(
            a.step(&[(B, other)], |_, _| true, t + SCENARIO_AGAIN),
            [Act::Clear(B), Act::Start(B, 8)]
        );
        assert_eq!(
            a.step(&[(B, Extras::PLACED)], |_, _| true, t + SCENARIO_AGAIN),
            [Act::Clear(B)]
        );
        // Made again (another ped), it starts again.
        assert_eq!(a.step(&[(A, smoking)], |_, _| false, t), [Act::Start(A, 7)]);
    }
}
