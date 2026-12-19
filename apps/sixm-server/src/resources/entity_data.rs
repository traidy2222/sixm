//! Shared entity data: values server scripts keep on a shared object, a
//! car most of the time (`entity_data.set(obj, key, value)`), that every
//! player's game gets, for its client scripts to read
//! (`entity_data.get(obj, key)`). The owner, the keys, the fuel, the
//! impound state of a car: kept once, on the server, and seen by everyone.
//!
//! As for player data ([`super::player_data`]), changes are gathered and
//! sent once a turn ([`EntityData::flush`]): what goes out is each changed
//! key's value as it is then.
//!
//! - a change goes to every player in;
//! - a player joining, or back on a new connection, gets everything;
//! - an object that is gone takes its data with it ([`EntityData::keep_only`]),
//!   and every game is told to forget it.
//!
//! Only server scripts write. A game's scripts read.
//!
//! In the game, these come as event [`EVENT`]: `("set", obj, key, value)`
//! (a nil value: removed) and `("gone", obj)`.

use std::collections::{BTreeMap, BTreeSet};

use sixm_script::Json;

pub use super::player_data::bad_key;
use super::player_data::LARGEST_VALUE;
#[cfg(test)]
use super::player_data::LONGEST_KEY;

/// The event the games get entity data in; scripts may not send it.
pub const EVENT: &str = "sixm:edata";
/// Most keys with a value on one object.
pub const MOST_KEYS: usize = 64;
/// Most objects holding data at once.
pub const MOST_OBJECTS: usize = 4096;

/// What to send: player `id` (only while `who` holds that number) gets
/// event [`EVENT`] with `args`.
#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub id: u32,
    pub who: String,
    pub args: Vec<Json>,
}

/// Every object's data, on the scripts' thread.
#[derive(Default)]
pub struct EntityData {
    objects: BTreeMap<u32, BTreeMap<String, Json>>,
    /// The players in, by number: their key, for addressing what is sent.
    players: BTreeMap<u32, String>,
    /// Keys changed since the last flush.
    dirty: BTreeSet<(u32, String)>,
    /// Objects gone since the last flush, whose data every game forgets.
    gone: BTreeSet<u32>,
}

fn set_args(obj: u32, key: &str, value: Json) -> Vec<Json> {
    vec![Json::from("set"), Json::from(obj), Json::from(key), value]
}

impl EntityData {
    /// Player `id` (key `who`) is in, new or back on a new connection:
    /// their game knows nothing yet, so it gets everything.
    pub fn joined(&mut self, id: u32, who: &str) -> Vec<Out> {
        self.players.insert(id, who.to_owned());
        let mut out = Vec::new();
        for (&obj, values) in &self.objects {
            for (key, value) in values {
                out.push(Out { id, who: who.to_owned(), args: set_args(obj, key, value.clone()) });
            }
        }
        out
    }

    /// Player `id` (key `who`) left. A leave for a connection the number no
    /// longer belongs to changes nothing.
    pub fn left(&mut self, id: u32, who: &str) {
        if self.players.get(&id).is_some_and(|w| w == who) {
            self.players.remove(&id);
        }
    }

    /// Sets (or, with null, removes) `key` on object `obj`. The caller has
    /// checked that the object exists. Sent at the next flush.
    pub fn set(&mut self, obj: u32, key: &str, value: Json) -> Result<(), String> {
        if let Some(why) = bad_key(key) {
            return Err(why);
        }
        if value.is_null() {
            if let Some(values) = self.objects.get_mut(&obj) {
                if values.remove(key).is_some() {
                    self.dirty.insert((obj, key.to_owned()));
                }
                if values.is_empty() {
                    self.objects.remove(&obj);
                }
            }
            return Ok(());
        }
        let size = serde_json::to_vec(&value).map_or(usize::MAX, |v| v.len());
        if size > LARGEST_VALUE {
            return Err(format!("a value is at most {LARGEST_VALUE} bytes as JSON"));
        }
        if !self.objects.contains_key(&obj) && self.objects.len() >= MOST_OBJECTS {
            return Err(format!("at most {MOST_OBJECTS} objects hold data at once"));
        }
        let values = self.objects.entry(obj).or_default();
        if !values.contains_key(key) && values.len() >= MOST_KEYS {
            return Err(format!("an object holds at most {MOST_KEYS} keys"));
        }
        if values.get(key) != Some(&value) {
            values.insert(key.to_owned(), value);
            self.dirty.insert((obj, key.to_owned()));
        }
        Ok(())
    }

    /// `key`'s value on object `obj`, if it has one.
    pub fn get(&self, obj: u32, key: &str) -> Option<&Json> {
        self.objects.get(&obj)?.get(key)
    }

    /// Every key and value on object `obj`.
    pub fn all(&self, obj: u32) -> Option<&BTreeMap<String, Json>> {
        self.objects.get(&obj)
    }

    /// Whether any object holds data: if not, nothing needs checking.
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// The objects holding data now.
    pub fn holders(&self) -> impl Iterator<Item = u32> + '_ {
        self.objects.keys().copied()
    }

    /// Object `obj` is gone: its data goes, and every game is told at the
    /// next flush.
    pub fn removed(&mut self, obj: u32) {
        if self.objects.remove(&obj).is_some() {
            self.dirty.retain(|(o, _)| *o != obj);
            self.gone.insert(obj);
        }
    }

    /// Keeps the data of the objects `alive` says exist, and drops the rest.
    pub fn keep_only(&mut self, alive: impl Fn(u32) -> bool) {
        let dead: Vec<u32> = self.objects.keys().copied().filter(|&o| !alive(o)).collect();
        for obj in dead {
            self.removed(obj);
        }
    }

    /// What the changes since the last flush send, as values are now.
    pub fn flush(&mut self) -> Vec<Out> {
        let mut out = Vec::new();
        for obj in std::mem::take(&mut self.gone) {
            for (&id, who) in &self.players {
                out.push(Out { id, who: who.clone(), args: vec![Json::from("gone"), Json::from(obj)] });
            }
        }
        for (obj, key) in std::mem::take(&mut self.dirty) {
            let value = self.get(obj, &key).cloned().unwrap_or(Json::Null);
            for (&id, who) in &self.players {
                out.push(Out { id, who: who.clone(), args: set_args(obj, &key, value.clone()) });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The values `id` got in `out`, as (object, key, value).
    fn got(out: &[Out], id: u32) -> Vec<(u64, String, Json)> {
        out.iter()
            .filter(|o| o.id == id && o.args[0] == "set")
            .map(|o| (o.args[1].as_u64().unwrap(), o.args[2].as_str().unwrap().to_owned(), o.args[3].clone()))
            .collect()
    }

    fn two() -> EntityData {
        let mut d = EntityData::default();
        d.joined(1, "alice");
        d.joined(2, "bob");
        d
    }

    #[test]
    fn a_value_reaches_everyone_once_and_a_joiner_gets_it_too() {
        let mut d = two();
        d.set(70, "owner", json!(1)).unwrap();
        d.set(70, "fuel", json!(80)).unwrap();
        d.set(70, "fuel", json!(75)).unwrap();
        let out = d.flush();
        for id in [1, 2] {
            assert_eq!(got(&out, id), [(70, "fuel".into(), json!(75)), (70, "owner".into(), json!(1))]);
        }
        assert!(d.flush().is_empty(), "nothing twice");
        d.set(70, "fuel", json!(75)).unwrap();
        assert!(d.flush().is_empty(), "the same value is no change");
        let late = d.joined(3, "carol");
        assert!(late.iter().all(|o| o.id == 3 && o.who == "carol"));
        assert_eq!(got(&late, 3), [(70, "fuel".into(), json!(75)), (70, "owner".into(), json!(1))]);
        assert_eq!(d.get(70, "owner"), Some(&json!(1)));
    }

    #[test]
    fn a_removal_is_sent_and_the_last_key_takes_the_object_off() {
        let mut d = two();
        d.set(70, "owner", json!(1)).unwrap();
        d.flush();
        d.set(70, "owner", Json::Null).unwrap();
        assert_eq!(got(&d.flush(), 2), [(70, "owner".into(), Json::Null)]);
        assert!(d.is_empty());
        d.set(70, "owner", Json::Null).unwrap();
        assert!(d.flush().is_empty(), "removing what is not there is no change");
    }

    #[test]
    fn a_gone_object_takes_its_data_and_every_game_forgets_it() {
        let mut d = two();
        d.set(70, "owner", json!(1)).unwrap();
        d.set(71, "owner", json!(2)).unwrap();
        d.flush();
        d.set(70, "fuel", json!(10)).unwrap();
        d.keep_only(|o| o == 71);
        let out = d.flush();
        let gone: Vec<_> = out.iter().filter(|o| o.args[0] == "gone").map(|o| (o.id, o.args[1].clone())).collect();
        assert_eq!(gone, [(1, json!(70)), (2, json!(70))]);
        assert!(got(&out, 1).is_empty(), "what was waiting for the gone object is dropped");
        assert_eq!(d.get(70, "owner"), None);
        assert_eq!(d.get(71, "owner"), Some(&json!(2)));
        assert_eq!(d.holders().collect::<Vec<_>>(), [71]);
    }

    #[test]
    fn a_leaver_gets_nothing_more_and_a_late_leave_keeps_the_new_player() {
        let mut d = two();
        d.left(1, "alice");
        d.set(70, "owner", json!(2)).unwrap();
        assert!(d.flush().iter().all(|o| o.id == 2));
        d.joined(2, "erin");
        d.left(2, "bob");
        d.set(70, "owner", json!(3)).unwrap();
        assert!(d.flush().iter().all(|o| (o.id, o.who.as_str()) == (2, "erin")));
    }

    #[test]
    fn keys_values_and_counts_are_bounded() {
        let mut d = two();
        assert!(d.set(70, "", json!(1)).is_err());
        assert!(d.set(70, &"k".repeat(LONGEST_KEY + 1), json!(1)).is_err());
        assert!(d.set(70, "big", json!("x".repeat(LARGEST_VALUE))).is_err());
        for i in 0..MOST_KEYS {
            d.set(70, &format!("k{i}"), json!(i)).unwrap();
        }
        assert!(d.set(70, "one-more", json!(1)).is_err());
        d.set(70, "k0", Json::Null).unwrap();
        d.set(70, "one-more", json!(1)).unwrap();
        for obj in 1..MOST_OBJECTS as u32 {
            d.set(1000 + obj, "k", json!(1)).unwrap();
        }
        assert!(d.set(99_999, "k", json!(1)).is_err());
        d.removed(1001);
        d.set(99_999, "k", json!(1)).unwrap();
    }
}
