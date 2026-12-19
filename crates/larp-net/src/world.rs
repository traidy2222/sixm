//! Optional features. Never infer support from a build number.
//!
//! # Capability fields (`mod_v1`, `mod_v2`)
//!
//! **`mod_v1` is FULL.** Do NOT add new features to `mod_v1` or renumber its
//! existing constants (bits 0–16, 18, 19, 21–29 are used, 20 and 30 are in
//! `CLAIMED`, and 17 and 31 are spoken for by unmerged work).
//!
//! New optional features go in **`mod_v2`**:
//! - Write every bit as `1 << N` (never decimal).
//! - Reserve a bit in `CLAIMED_V2` while work is unmerged so parallel PRs do
//!   not collide.
//! - Add the constant to `FEATURES_V2`, and to `ENABLED_V2` when ready to
//!   negotiate; the compile-time check verifies one bit per feature, no
//!   duplicates, nothing missing, and no overlap with `CLAIMED_V2`.
//! - Put any prerequisite rule (including across `mod_v1` and `mod_v2`) in
//!   `DEPS`.
//!
//! When `mod_v2` fills up, add `mod_v3` mechanically following the same
//! pattern (one field in [`Caps`], `CLAIMED_V3`/`ENABLED_V3`/`FEATURES_V3`,
//! one `check_features` call, one `CapBit::V3` variant, and `mod_v3` on
//! `Hello`/`Welcome`).
use serde::{Deserialize, Serialize};
pub const MAP: u32 = 1;
pub const SHOVE: u32 = 2;
/// Players' carried weapons ([`crate::proto::ClientMsg::Carried`]): what each
/// carries, stowed or in hand, so other games' copies wear the same.
pub const CARRIED_WEAPONS: u32 = 4;
pub const COMPACT_POSE: u32 = 8;
/// States without their default fields: [`crate::compact_state`].
pub const COMPACT_STATE: u32 = 16;
/// A game that brings a car it owns to the looks a server script sets on it
/// ([`crate::server::Handle::set_car_looks`]). The server sets none on a car whose owner's
/// connection did not agree to it.
pub const CAR_LOOKS: u32 = 64;
/// Wanted levels between occupants of an admitted shared vehicle.
pub const SHARED_WANTED: u32 = 32;
/// Voice without its 8 kHz fallback: a game that said it decodes Opus
/// (`sixm:voice:wideband`) gets [`crate::proto::compact_voice`] frames.
pub const COMPACT_VOICE: u32 = 256;
/// Both endpoints accept up to 256 fitted parts per vehicle look
/// ([`crate::proto::MAX_VEHICLE_LOOKS_PARTS`]); without it, 64.
pub const LARGE_LOOKS: u32 = 128;
/// Voice frames sent with the Radio key held ([`crate::proto::encode_voice_radio`]),
/// and the server's word that a player is on a radio channel (`sixm:voice:radio`).
pub const RADIO_VOICE: u32 = 512;
/// A game that can enforce a server's empty-world presentation.
pub const EMPTY_WORLD: u32 = 1024;
/// A game that takes the files a server offers ([`crate::streams`]). A server sends its catalogue
/// only to a connection that offered this bit, and the bit is offered only by a game that has
/// somewhere to keep them.
pub const STREAM_FILES: u32 = 2048;
/// A game that plays the server's own radio station: the server sends it the
/// station's audio ([`crate::proto::encode_station_audio`]) while it is in or
/// near a car tuned to it, and tells it the station's name (`sixm:station`). A
/// player who turned server radio off withholds it, and gets neither.
pub const STATION_AUDIO: u32 = 4096;
/// The state of the phone in a player's hand, in their states
/// ([`crate::proto::PlayerState::phone`], the `"PH01"` extension): a game
/// that sends it and shows it on the copies of others.
pub const PHONE_HELD: u32 = 8192;
/// Voice frames sent with the second Radio key held ([`crate::proto::encode_voice_radio2`]),
/// and the server's word that a player is on a `"radio2"` channel (the second argument of
/// `sixm:voice:radio`). A bit of its own, so a game or server with only [`RADIO_VOICE`] works as before.
pub const RADIO2_VOICE: u32 = 16384;
/// Accept a server-selected source for nearby pedestrians and traffic.
pub const LOCAL_POPULATION: u32 = 32768;
/// The held player's visual pose during a close-range grapple.
pub const GRAPPLE: u32 = 524288;
/// A client can ask the server to recheck a continuing grip on a pose frame.
pub const GRAPPLE_RENEW: u32 = 1 << 26;
/// A game that also takes FasterMP's own sounds (`.opus`) from a server's files
/// ([`crate::streams`]), on top of [`STREAM_FILES`]. Without it a game is not offered them.
/// Servers accept it; a game withholds it until it plays them.
pub const STREAM_SOUNDS: u32 = 2097152;
/// A game that takes a resource's client files up to [`crate::proto::MAX_BUNDLE`]. Without it a
/// game gets the resource's legacy files ([`crate::server::Server::start_resource_with_legacy`]),
/// within the limits games had before: [`crate::proto::LEGACY_BUNDLE`].
pub const BIG_BUNDLES: u32 = 1 << 27;
/// The client accepts models with a dedicated key and template.
pub const KEYED_MODELS: u32 = 1 << 28;
/// The model declaration reader accepts city-sized packs, not just a larger wire bundle.
pub const LARGE_MODEL_PACKS: u32 = 1 << 29;
/// Private invitations and responses for two players on foot.
pub const GESTURES: u32 = 1 << 22;
/// Wait for both players to line up before starting the gesture.
pub const GESTURE_READY: u32 = 1 << 23;
/// Extended wanted/police AI controls, arrest interception, and ped-kill events.
pub const WANTED: u32 = 1 << 24;
/// Voice frames a server marks with how the listener hears them, over a radio or a phone
/// channel ([`crate::proto::encode_voice_heard`]). Without it a game gets every frame plain.
pub const VOICE_EFFECTS: u32 = 1 << 25;
/// Bits that work not yet on main has taken, so no feature here takes one too.
/// `1 << 20` stream models (branch feat/stream-models), `1 << 30` law tags (#505).
const CLAIMED: u32 = 1 << 20 | 1 << 30;

/// Keep a 55 m neighbourhood within the source's 200 m scan at the edge.
/// The separate leave distance keeps the source stable near the boundary.
pub const LOCAL_JOIN: f32 = 120.;
pub const LOCAL_LEAVE: f32 = 140.;

/// Use the same rule before offering an NPC or car and when admitting it.
/// Streets can overlap. A bridge above one can have a different source.
pub fn local_population_owner(at: [f32; 3], sources: impl Iterator<Item = (u32, [f32; 3])>) -> Option<u32> {
    sources.filter_map(|(id, p)| {
        let dz = p[2] - at[2];
        let d2 = (p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2) + dz * dz;
        (dz.abs() < 6. && d2 < 200. * 200.).then_some((id, d2))
    }).min_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0))).map(|(id, _)| id)
}

// Reserve the message bits without enabling them in either handshake.
pub const PATROL_RETURN: u32 = 65536;
pub const EMERGENCY_VEHICLES: u32 = 262144;
const ENABLED: u32 = SHOVE
    | COMPACT_POSE
    | COMPACT_STATE
    | SHARED_WANTED
    | CAR_LOOKS
    | LARGE_LOOKS
    | COMPACT_VOICE
    | RADIO_VOICE
    | RADIO2_VOICE
    | EMPTY_WORLD
    | STREAM_FILES
    | STATION_AUDIO
    | PHONE_HELD
    | LOCAL_POPULATION
    | GRAPPLE
    | GRAPPLE_RENEW
    | STREAM_SOUNDS
    | GESTURES
    | GESTURE_READY
    | WANTED | VOICE_EFFECTS | BIG_BUNDLES | KEYED_MODELS | LARGE_MODEL_PACKS | CARRIED_WEAPONS; // MAP stays off
/// Every feature, MAP too. A new one goes here as well.
const FEATURES: [u32; 28] = [
    CARRIED_WEAPONS,
    BIG_BUNDLES,
    KEYED_MODELS,
    LARGE_MODEL_PACKS,
    MAP,
    SHOVE,
    COMPACT_POSE,
    COMPACT_STATE,
    SHARED_WANTED,
    CAR_LOOKS,
    LARGE_LOOKS,
    COMPACT_VOICE,
    RADIO_VOICE,
    RADIO2_VOICE,
    EMPTY_WORLD,
    STREAM_FILES,
    STATION_AUDIO,
    PHONE_HELD,
    LOCAL_POPULATION,
    PATROL_RETURN,
    EMERGENCY_VEHICLES,
    GRAPPLE,
    GRAPPLE_RENEW,
    STREAM_SOUNDS,
    GESTURES,
    GESTURE_READY,
    WANTED,
    VOICE_EFFECTS,
];

/// The Police category also contains story characters. Only the dispatch
/// models in the bundled list can be linked to parked patrol cars.
pub fn dispatch_model(model: u64) -> bool {
    static MODELS: std::sync::LazyLock<Vec<u64>> = std::sync::LazyLock::new(|| {
        // Kerosene ped list (MIT), credited in the source file.
        include_str!("../../../apps/sixm-server/resources/peds/peds.txt").lines().filter_map(|line| {
            let (category, rest) = line.split_once('|')?;
            let (name, value) = rest.split_once('|')?;
            if category != "Police" || !name.contains("_policedispatch_") { return None; }
            u64::from_str_radix(value, 16).ok()
        }).collect()
    });
    MODELS.contains(&model)
}

#[derive(Clone, Copy, PartialEq)]
enum Rescue { Medical, Fire }

// Kerosene lists (MIT), credited in the source files. A station employee
// or hospital worker can be ordinary street population.
fn crew(model: u64) -> Option<Rescue> {
    static CREWS: std::sync::LazyLock<Vec<(u64, Rescue)>> = std::sync::LazyLock::new(|| {
        include_str!("../../../apps/sixm-server/resources/peds/peds.txt").lines().filter_map(|line| {
            let (name, value) = line.strip_prefix("Workers|")?.split_once('|')?;
            let service = if name.contains("_emt_") { Rescue::Medical }
                else if name.contains("_firefighteruniform_") { Rescue::Fire }
                else { return None };
            Some((u64::from_str_radix(value, 16).ok()?, service))
        }).collect()
    });
    CREWS.iter().find_map(|&(id, service)| (model == id).then_some(service))
}

fn fleet(vehicle: u64) -> Option<Rescue> {
    static FLEET: std::sync::LazyLock<Vec<(u64, Rescue)>> = std::sync::LazyLock::new(|| {
        include_str!("../../../apps/sixm-server/resources/peds/vehicles.txt").lines().filter_map(|line| {
            let (name, value) = line.strip_prefix("Emergency & Military|")?.split_once('|')?;
            let service = match name {
                "ambulance" | "ambulance2" => Rescue::Medical,
                "firetruk2" => Rescue::Fire,
                _ => return None,
            };
            Some((u64::from_str_radix(value, 16).ok()?, service))
        }).collect()
    });
    FLEET.iter().find_map(|&(id, service)| (vehicle == id).then_some(service))
}

pub fn rescue_model(model: u64) -> bool { crew(model).is_some() }
pub fn rescue_vehicle(vehicle: u64) -> bool { fleet(vehicle).is_some() }
pub fn rescue_driver(model: u64, vehicle: u64) -> bool {
    crew(model).is_some_and(|service| fleet(vehicle) == Some(service))
}
pub fn responder_model(model: u64) -> bool { dispatch_model(model) || rescue_model(model) }
/// Bits in `mod_v2` that work not yet on main has taken, so no feature here takes one too.
/// - `1 << 0`: area population (step 4 of the traffic sync plan), not yet used.
const CLAIMED_V2: u32 = 1 << 0;

/// Enabled `mod_v2` features. Empty until the first real `mod_v2` feature lands.
const ENABLED_V2: u32 = 0;

/// Every `mod_v2` feature (enabled or reserved). A new one goes here as well.
const FEATURES_V2: &[u32] = &[];

/// Negotiated or offered feature bits across all capability words (`mod_v1`, `mod_v2`, ...).
/// Keeping all words together prevents mixing up fields and allows prerequisite rules
/// across words. Adding `mod_v3` later means adding one field here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    pub v1: u32,
    pub v2: u32,
}

impl Caps {
    pub const EMPTY: Self = Self { v1: 0, v2: 0 };

    pub const fn new(v1: u32, v2: u32) -> Self {
        Self { v1, v2 }
    }

    pub const fn from_wire(v1: Option<u32>, v2: Option<u32>) -> Self {
        Self {
            v1: match v1 { Some(b) => b, None => 0 },
            v2: match v2 { Some(b) => b, None => 0 },
        }
    }

    pub const fn v1_wire(self) -> Option<u32> {
        if self.v1 != 0 { Some(self.v1) } else { None }
    }

    pub const fn v2_wire(self) -> Option<u32> {
        if self.v2 != 0 { Some(self.v2) } else { None }
    }

    pub const fn has_v1(self, bit: u32) -> bool {
        self.v1 & bit != 0
    }

    pub const fn has_v2(self, bit: u32) -> bool {
        self.v2 & bit != 0
    }

    pub const fn without(self, withheld: Self) -> Self {
        Self {
            v1: self.v1 & !withheld.v1,
            v2: self.v2 & !withheld.v2,
        }
    }

    pub const fn intersect(self, other: Self) -> Self {
        Self {
            v1: self.v1 & other.v1,
            v2: self.v2 & other.v2,
        }
    }
}

/// Each feature is a bit of its own: none is two bits, two never share one, none is left out,
/// and none sits on a bit reserved in `claimed`.
const fn check_features(features: &[u32], expected: u32, claimed: u32) {
    let (mut i, mut all) = (0, 0);
    while i < features.len() {
        assert!(features[i].is_power_of_two(), "a feature is one bit");
        assert!(all & features[i] == 0, "two features share a bit");
        all |= features[i];
        i += 1;
    }
    assert!(all == expected, "a feature missing from FEATURES");
    assert!(all & claimed == 0, "a feature on a bit other work has taken");
}

const _: () = check_features(
    &FEATURES,
    MAP | ENABLED | PATROL_RETURN | EMERGENCY_VEHICLES,
    CLAIMED,
);
const _: () = check_features(FEATURES_V2, ENABLED_V2, CLAIMED_V2);

#[derive(Clone, Copy)]
enum CapBit {
    V1(u32),
    #[cfg_attr(not(test), allow(dead_code))]
    V2(u32),
}

impl CapBit {
    const fn is_set(self, caps: Caps) -> bool {
        match self {
            Self::V1(b) => caps.v1 & b != 0,
            Self::V2(b) => caps.v2 & b != 0,
        }
    }

    const fn clear(self, caps: &mut Caps) {
        match self {
            Self::V1(b) => caps.v1 &= !b,
            Self::V2(b) => caps.v2 &= !b,
        }
    }
}

/// A prerequisite rule: `dependent` stays set only when `requires` is negotiated too.
/// Either side may live in `mod_v1` or `mod_v2`.
#[derive(Clone, Copy)]
struct Dep {
    requires: CapBit,
    dependent: CapBit,
}

const DEPS: &[Dep] = &[
    Dep { requires: CapBit::V1(BIG_BUNDLES), dependent: CapBit::V1(LARGE_MODEL_PACKS) },
    Dep { requires: CapBit::V1(GESTURES), dependent: CapBit::V1(GESTURE_READY) },
    Dep { requires: CapBit::V1(GRAPPLE), dependent: CapBit::V1(GRAPPLE_RENEW) },
];

fn negotiate_caps_with(local: Caps, peer: Caps, known: Caps, deps: &[Dep]) -> Caps {
    let mut caps = local.intersect(peer).intersect(known);
    // Fixed-point loop so multi-hop dependencies across fields strip cleanly in any order.
    loop {
        let before = caps;
        for dep in deps {
            if !dep.requires.is_set(caps) {
                dep.dependent.clear(&mut caps);
            }
        }
        if caps == before {
            return caps;
        }
    }
}

fn negotiate_caps(local: Caps, peer: Caps) -> Caps {
    negotiate_caps_with(local, peer, Caps::new(MAP | ENABLED, ENABLED_V2), DEPS)
}

#[cfg(test)]
fn negotiate(local: u32, peer: Option<u32>) -> Option<u32> {
    negotiate_caps(Caps::new(local, 0), Caps::from_wire(peer, None)).v1_wire()
}
pub fn offer_caps() -> Caps {
    let all = Caps::new(ENABLED, ENABLED_V2);
    negotiate_caps(all, all)
}
pub fn offer_caps_without(withheld: Caps) -> Caps {
    let all = Caps::new(ENABLED, ENABLED_V2);
    negotiate_caps(all.without(withheld), all)
}
pub fn accepted_caps(peer: Caps) -> Caps {
    negotiate_caps(Caps::new(ENABLED, ENABLED_V2), peer)
}
pub fn offer() -> Option<u32> {
    offer_caps().v1_wire()
}
/// What a client offers in `mod_v1`: everything but the `withheld` bits, such as [`CAR_LOOKS`] for a game
/// that does not bring its cars to a script's looks, or [`STREAM_FILES`] for one that keeps no downloaded files.
pub fn offer_without(withheld: u32) -> Option<u32> {
    offer_caps_without(Caps::new(withheld, 0)).v1_wire()
}
pub fn accepted(peer: Option<u32>) -> Option<u32> {
    accepted_caps(Caps::from_wire(peer, None)).v1_wire()
}
/// What this build offers in `mod_v2` (`None` when no `mod_v2` feature is enabled).
pub fn offer_v2() -> Option<u32> {
    offer_caps().v2_wire()
}
/// What a client offers in `mod_v2`: everything enabled in `mod_v2` except `withheld`.
pub fn offer_v2_without(withheld: u32) -> Option<u32> {
    offer_caps_without(Caps::new(0, withheld)).v2_wire()
}
/// Accepted `mod_v2` bits when only `mod_v2` is supplied.
/// Prefer [`accepted_caps`] during handshake negotiation so cross-field prerequisites
/// referencing `mod_v1` are evaluated against the peer's full offer.
pub fn accepted_v2(peer: Option<u32>) -> Option<u32> {
    accepted_caps(Caps::from_wire(None, peer)).v2_wire()
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub handle: String,
    pub generation: u64,
    pub revision: u64,
    pub pos: [f32; 3],
    pub radius: f32,
    pub inside: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub epoch: u64,
    pub view: u64,
    pub seq: u64,
    // Single atomic replacement includes begin and end. Empty clears the view.
    pub records: Vec<Place>,
}
impl Page {
    pub fn valid(&self, bits: u32) -> bool {
        if bits & MAP == 0
            || self.epoch == 0
            || self.view == 0
            || self.seq == 0
            || self.records.len() > 64
        {
            return false;
        }
        let mut ids = std::collections::BTreeSet::new();
        self.records.iter().all(|p| {
            p.generation != 0
                && p.revision != 0
                && (0.5..=100.).contains(&p.radius)
                && p.pos.iter().all(|v| v.abs() <= 100000.)
                && !p.handle.is_empty()
                && p.handle.len() <= 160
                && p.handle
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'))
                && ids.insert(&p.handle)
        }) && crate::proto::checked_body(
            &crate::proto::ServerMsg::ModPage { page: self.clone() },
            32768,
        )
        .is_ok()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opt_in_only() {
        assert_eq!(negotiate(MAP, None), None);
        assert_eq!(negotiate(0, Some(MAP)), None);
        assert_eq!(negotiate(MAP, Some(2)), None);
        assert_eq!(negotiate(MAP, Some(u32::MAX)), Some(MAP));
        assert_eq!(
            offer(),
            Some(
                SHOVE
                    | COMPACT_POSE
                    | COMPACT_STATE
                    | SHARED_WANTED
                    | CAR_LOOKS
                    | LARGE_LOOKS
                    | COMPACT_VOICE
                    | RADIO_VOICE
                    | RADIO2_VOICE
                    | EMPTY_WORLD
                    | STREAM_FILES
                    | STATION_AUDIO
                    | PHONE_HELD
                    | LOCAL_POPULATION
                    | GRAPPLE
                    | GRAPPLE_RENEW
                    | STREAM_SOUNDS
                    | GESTURES
                    | GESTURE_READY
                    | WANTED | VOICE_EFFECTS | BIG_BUNDLES | KEYED_MODELS | LARGE_MODEL_PACKS | CARRIED_WEAPONS
            )
        );
        assert_eq!(negotiate(ENABLED & !GRAPPLE, offer()), offer_without(GRAPPLE));
        assert_eq!(accepted(Some(GRAPPLE)), Some(GRAPPLE));
        let old = COMPACT_POSE | COMPACT_STATE;
        assert_eq!(accepted(Some(old)), Some(old));
        assert_eq!(negotiate(old, offer()), Some(old));
        assert_eq!(accepted(Some(SHARED_WANTED)), Some(SHARED_WANTED));
        assert_eq!(accepted(Some(WANTED)), Some(WANTED));
        assert_eq!(negotiate(WANTED, None), None);
        assert_eq!(negotiate(WANTED, Some(WANTED)), Some(WANTED));
        assert_eq!(accepted(Some(COMPACT_STATE | SHOVE)), Some(COMPACT_STATE | SHOVE));
        assert_eq!(accepted(None), None);
        assert_eq!(accepted(Some(MAP)), None);
        assert_eq!(accepted(Some(SHOVE | MAP)), Some(SHOVE));
    }
    #[test]
    fn wanted_bit_cannot_renew_a_grip() {
        let wanted = 1 << 24;
        assert_eq!(accepted(Some(GRAPPLE | wanted)).unwrap() & GRAPPLE_RENEW, 0);
    }
    #[test]
    fn voice_effects_and_grab_renewal_do_not_negotiate_each_other() {
        // Both builds support ordinary grabs, so the GRAPPLE dependency alone cannot help.
        let shared = GRAPPLE | COMPACT_VOICE | RADIO_VOICE | RADIO2_VOICE;
        let effects = shared | (1 << 25); // VOICE_EFFECTS in #637
        let renewal = shared | GRAPPLE_RENEW;
        for (server, client) in [(effects, renewal), (renewal, effects)] {
            assert_eq!(negotiate(server, Some(client)), Some(shared));
        }
        assert_eq!(negotiate(renewal, Some(renewal)), Some(renewal));
    }
    #[test]
    fn renewing_a_grab_requires_playback_and_both_offers() {
        let both = GRAPPLE | GRAPPLE_RENEW;
        assert_eq!(accepted(Some(both)), Some(both));
        assert_eq!(accepted(Some(GRAPPLE_RENEW)), None);
        assert_eq!(offer_without(GRAPPLE).unwrap() & both, 0);
        assert_eq!(offer_without(GRAPPLE_RENEW).unwrap() & both, GRAPPLE);
        assert_eq!(negotiate(GRAPPLE, offer()), Some(GRAPPLE));
    }
    #[test]
    fn car_looks_needs_both_sides() {
        // What a build from before the bit offers, and what a server from before it answers with.
        let before = COMPACT_POSE | COMPACT_STATE;
        assert_eq!(
            accepted(Some(before)),
            Some(before),
            "an old client: no car looks"
        );
        assert_eq!(accepted(None), None);
        assert_eq!(accepted(offer()), offer());
        assert_eq!(accepted(offer()).unwrap() & CAR_LOOKS, CAR_LOOKS);
        assert_eq!(
            accepted(Some(CAR_LOOKS)),
            Some(CAR_LOOKS),
            "a bit of its own: it does not ride on another"
        );
        // A new client's offer to an old server: the old server keeps what it knows and its
        // answer has no car looks, so the new client sees it was not agreed.
        assert_eq!(offer().unwrap() & before, before);
        assert_eq!(offer_without(0), offer());
        assert_eq!(
            offer_without(CAR_LOOKS),
            Some(
                before
                    | SHARED_WANTED
                    | SHOVE
                    | LARGE_LOOKS
                    | COMPACT_VOICE
                    | RADIO_VOICE
                    | RADIO2_VOICE
                    | EMPTY_WORLD
                    | STREAM_FILES
                    | STATION_AUDIO
                    | PHONE_HELD
                    | LOCAL_POPULATION
                    | GRAPPLE
                    | GRAPPLE_RENEW
                    | STREAM_SOUNDS
                    | GESTURES
                    | GESTURE_READY
                    | WANTED | VOICE_EFFECTS | BIG_BUNDLES | KEYED_MODELS | LARGE_MODEL_PACKS | CARRIED_WEAPONS
            )
        );
    }
    #[test]
    fn response_links_are_reserved_until_both_ends_can_use_them() {
        let reserved = PATROL_RETURN | EMERGENCY_VEHICLES;
        assert_eq!(offer().unwrap() & reserved, 0);
        assert_eq!(offer_without(0).unwrap() & reserved, 0);
        assert_eq!(accepted(Some(reserved)), None);
        assert_eq!(accepted(Some(reserved | PHONE_HELD)), Some(PHONE_HELD));
    }
    #[test]
    fn only_dispatch_officers_qualify_for_a_patrol_link() {
        assert!(dispatch_model(0xe0d227a44387b3e9));
        assert!(!dispatch_model(0x3544d53f5e91b166)); // story deputy
        assert!(!dispatch_model(0));
    }
    #[test]
    fn dispatch_and_rescue_crews_use_their_own_models() {
        let emt = 0x6134999300302880;
        let firefighter = 0xea63208e69650ea6;
        let engine = 0x9f174535f0776a5b;
        for model in [emt, firefighter] {
            assert!(rescue_model(model) && responder_model(model) && !dispatch_model(model));
        }
        let officer = 0xe0d227a44387b3e9;
        assert!(responder_model(officer) && !rescue_model(officer));
        for other in [0x8eb4dcf5d5e5a2d4, 0x3c3e8979e6dcf578, 0] {
            assert!(!responder_model(other), "hospital staff and station workers stay ordinary");
        }
        for ambulance in [0x3b0670bea7102573, 0x4987c27afc041e6d] {
            assert!(rescue_vehicle(ambulance) && rescue_driver(emt, ambulance));
            assert!(!rescue_driver(firefighter, ambulance));
        }
        assert!(rescue_vehicle(engine) && rescue_driver(firefighter, engine));
        assert!(!rescue_vehicle(0) && !rescue_driver(emt, engine) && !rescue_driver(0, 0));
    }
    #[test]
    fn compact_voice_needs_both_sides() {
        // A client from before the bit, and the answer of a server from before it.
        let before = SHOVE | COMPACT_POSE | COMPACT_STATE | SHARED_WANTED | CAR_LOOKS | LARGE_LOOKS;
        assert_eq!(accepted(Some(before)), Some(before), "an old client: the voice it gets today");
        assert_eq!(negotiate(before, offer()).unwrap() & COMPACT_VOICE, 0, "an old server");
        assert_eq!(accepted(offer()).unwrap() & COMPACT_VOICE, COMPACT_VOICE);
        assert_eq!(accepted(Some(COMPACT_VOICE)), Some(COMPACT_VOICE), "a bit of its own");
        assert_eq!(offer_without(COMPACT_VOICE).unwrap() & COMPACT_VOICE, 0);
        assert_eq!(COMPACT_VOICE & (MAP | SHOVE | COMPACT_POSE | COMPACT_STATE | SHARED_WANTED | CAR_LOOKS | LARGE_LOOKS), 0);
    }
    #[test]
    fn radio_voice_needs_both_sides() {
        // What a build from before the bit offers, and what a server from before it answers with.
        let before = COMPACT_POSE | COMPACT_STATE;
        assert_eq!(
            accepted(Some(before)),
            Some(before),
            "an old client or an old server's answer: no radio voice"
        );
        assert_eq!(accepted(offer()), offer());
        assert_eq!(accepted(offer()).unwrap() & RADIO_VOICE, RADIO_VOICE);
        assert_eq!(
            accepted(Some(RADIO_VOICE)),
            Some(RADIO_VOICE),
            "a bit of its own: it does not ride on another"
        );
        assert_eq!(accepted(None), None);
    }
    #[test]
    fn radio2_voice_needs_both_sides() {
        // A build with only the first radio key offers RADIO_VOICE and not this bit; a server like it answers without it.
        let first_key_only = COMPACT_POSE | COMPACT_STATE | RADIO_VOICE;
        assert_eq!(
            accepted(Some(first_key_only)),
            Some(first_key_only),
            "an old client: the first key works, the second does not exist"
        );
        assert_eq!(
            negotiate(first_key_only, offer()).unwrap() & (RADIO_VOICE | RADIO2_VOICE),
            RADIO_VOICE,
            "an old server"
        );
        assert_eq!(
            negotiate(offer().unwrap(), Some(first_key_only)).unwrap() & RADIO2_VOICE,
            0,
            "an old client"
        );
        assert_eq!(accepted(offer()).unwrap() & RADIO2_VOICE, RADIO2_VOICE);
        assert_eq!(offer_without(RADIO2_VOICE).unwrap() & RADIO2_VOICE, 0);
        assert_eq!(
            accepted(Some(RADIO2_VOICE)),
            Some(RADIO2_VOICE),
            "a bit of its own: it does not ride on RADIO_VOICE"
        );
    }
    #[test]
    fn phone_held_needs_both_sides() {
        // An old game offers no such bit; an old server answers without it.
        assert_eq!(accepted(Some(COMPACT_POSE | COMPACT_STATE)).unwrap() & PHONE_HELD, 0);
        assert_eq!(accepted(Some(offer_without(PHONE_HELD).unwrap())).unwrap() & PHONE_HELD, 0);
        assert_eq!(negotiate(offer_without(PHONE_HELD).unwrap(), offer()).unwrap() & PHONE_HELD, 0);
        assert_eq!(accepted(offer()).unwrap() & PHONE_HELD, PHONE_HELD);
        assert_eq!(accepted(Some(PHONE_HELD)), Some(PHONE_HELD), "a bit of its own: it does not ride on another");
    }
    #[test]
    fn stream_files_need_both_sides() {
        // A game with nowhere to keep files does not offer it, and a server never answers with it then.
        let without = offer_without(STREAM_FILES).unwrap();
        assert_eq!(without & STREAM_FILES, 0);
        assert_eq!(accepted(Some(without)).unwrap() & STREAM_FILES, 0);
        // An old game offers no such bit; an old server answers without it.
        assert_eq!(accepted(Some(COMPACT_POSE)).unwrap() & STREAM_FILES, 0);
        let with = offer_without(0).unwrap();
        assert_eq!(accepted(Some(with)).unwrap() & STREAM_FILES, STREAM_FILES);
        assert_eq!(accepted(Some(STREAM_FILES)), Some(STREAM_FILES), "a bit of its own: it does not ride on another");
        assert_eq!(STREAM_FILES.count_ones(), 1);
    }
    #[test]
    fn station_audio_needs_both_sides() {
        // A player who turned server radio off withholds it; the server then never answers with it.
        let without = offer_without(STATION_AUDIO).unwrap();
        assert_eq!(without & STATION_AUDIO, 0);
        assert_eq!(accepted(Some(without)).unwrap() & STATION_AUDIO, 0);
        // An old game offers no such bit; an old server answers without it.
        assert_eq!(accepted(Some(COMPACT_POSE)).unwrap() & STATION_AUDIO, 0);
        assert_eq!(negotiate(COMPACT_POSE | COMPACT_STATE, offer()).unwrap() & STATION_AUDIO, 0);
        assert_eq!(accepted(offer()).unwrap() & STATION_AUDIO, STATION_AUDIO);
        assert_eq!(accepted(Some(STATION_AUDIO)), Some(STATION_AUDIO), "a bit of its own: it does not ride on another");
    }
    #[test]
    fn wanted_needs_both_sides() {
        let b193 = SHOVE
            | COMPACT_POSE
            | COMPACT_STATE
            | SHARED_WANTED
            | CAR_LOOKS
            | LARGE_LOOKS
            | COMPACT_VOICE
            | RADIO_VOICE;
        let b194 = b193
            | EMPTY_WORLD
            | STREAM_FILES
            | STATION_AUDIO
            | PHONE_HELD
            | RADIO2_VOICE
            | LOCAL_POPULATION
            | GRAPPLE
            | STREAM_SOUNDS
            | GESTURES
            | GESTURE_READY;
        assert_eq!(accepted(Some(b193)), Some(b193));
        assert_eq!(accepted(Some(b194)), Some(b194));
        assert_eq!(negotiate(b193, offer()).unwrap() & WANTED, 0);
        assert_eq!(negotiate(b194, offer()).unwrap() & WANTED, 0);
        assert_eq!(accepted(offer()).unwrap() & WANTED, WANTED);
        assert_eq!(offer_without(WANTED).unwrap() & WANTED, 0);
        assert_eq!(WANTED & (MAP | b194), 0);
    }
    #[test]
    fn gestures_require_both_peers_and_never_alias_world_or_stream_features() {
        let before = ENABLED & !(GESTURES | GESTURE_READY);
        assert_eq!(accepted(Some(before)), Some(before));
        assert_eq!(negotiate(before, offer()), Some(before));
        assert_eq!(offer_without(GESTURES), Some(before));
        assert_eq!(accepted(Some(GESTURES)), Some(GESTURES));
        assert_eq!(accepted(Some(GESTURE_READY)), None);
        assert_eq!(offer_without(GESTURE_READY), Some(before | GESTURES));
        assert_eq!(negotiate(before | GESTURES, offer()), Some(before | GESTURES));
        let ordinary = EMPTY_WORLD | STREAM_FILES | STREAM_SOUNDS | CAR_LOOKS;
        assert_eq!(accepted(Some(ordinary)), Some(ordinary));
        assert_eq!(accepted(Some(ordinary | GESTURE_READY)), Some(ordinary));
        assert_eq!(negotiate(before, Some(GESTURES | GESTURE_READY)), None);
    }
    #[test]
    fn mod_v2_starts_empty_ignores_unknown_and_supports_cross_field_deps() {
        // Test-only `mod_v2` feature bits (no real `mod_v2` feature is defined in this PR).
        const TEST_V2_A: u32 = 1 << 1;
        const TEST_V2_B: u32 = 1 << 2;
        const TEST_V2_FEATURES: &[u32] = &[TEST_V2_A, TEST_V2_B];
        // Same compile-time validator as `mod_v1` and `mod_v2`.
        const _: () = check_features(TEST_V2_FEATURES, TEST_V2_A | TEST_V2_B, CLAIMED_V2);

        // With no real `mod_v2` features enabled, offers and accepted sets are empty,
        // and any unknown or claimed bit sent by a peer is ignored.
        assert_eq!(CLAIMED_V2, 1 << 0);
        assert_eq!(offer_v2(), None);
        assert_eq!(offer_v2_without(u32::MAX), None);
        assert_eq!(accepted_v2(None), None);
        assert_eq!(accepted_v2(Some(0)), None);
        assert_eq!(accepted_v2(Some(CLAIMED_V2)), None);
        assert_eq!(accepted_v2(Some(u32::MAX)), None);
        assert_eq!(accepted_caps(Caps::new(SHOVE, u32::MAX)), Caps::new(SHOVE, 0));
        assert_eq!(Caps::from_wire(None, None), Caps::EMPTY);
        assert_eq!(Caps::from_wire(Some(0), Some(0)).v1_wire(), None);
        assert_eq!(Caps::from_wire(Some(0), Some(0)).v2_wire(), None);

        // New-with-new intersection and unknown bit stripping on a test-only `mod_v2` set.
        let known = Caps::new(MAP | ENABLED, TEST_V2_A | TEST_V2_B);
        let deps = [
            // Listed out of order to prove the fixed-point loop handles chains across fields.
            Dep { requires: CapBit::V2(TEST_V2_A), dependent: CapBit::V2(TEST_V2_B) },
            Dep { requires: CapBit::V1(GRAPPLE), dependent: CapBit::V2(TEST_V2_A) },
        ];
        let both = Caps::new(GRAPPLE, TEST_V2_A | TEST_V2_B);
        assert_eq!(
            negotiate_caps_with(both, Caps::new(GRAPPLE, TEST_V2_A | CLAIMED_V2 | (1 << 31)), known, &deps),
            Caps::new(GRAPPLE, TEST_V2_A),
        );
        // Missing the `mod_v1` prerequisite strips the `mod_v2` dependent AND its chained child.
        assert_eq!(
            negotiate_caps_with(both, Caps::new(0, TEST_V2_A | TEST_V2_B), known, &deps),
            Caps::EMPTY,
        );
        assert_eq!(
            negotiate_caps_with(Caps::new(0, TEST_V2_A | TEST_V2_B), both, known, &deps),
            Caps::EMPTY,
        );
        // Reverse direction: a `mod_v1` feature requiring a `mod_v2` bit.
        let rev_deps = [Dep { requires: CapBit::V2(TEST_V2_A), dependent: CapBit::V1(GRAPPLE_RENEW) }];
        assert_eq!(
            negotiate_caps_with(
                Caps::new(GRAPPLE | GRAPPLE_RENEW, TEST_V2_A),
                Caps::new(GRAPPLE | GRAPPLE_RENEW, 0),
                known,
                &rev_deps,
            ),
            Caps::new(GRAPPLE, 0),
        );
    }
    #[test]
    fn snapshot_checks() {
        let mut p = Page {
            epoch: 2,
            view: 1,
            seq: 1,
            records: vec![Place {
                handle: "a".into(),
                generation: 1,
                revision: 1,
                pos: [0.; 3],
                radius: 2.,
                inside: false,
            }],
        };
        assert!(!p.valid(0));
        assert!(p.valid(MAP));
        p.records.push(p.records[0].clone());
        assert!(!p.valid(MAP));
        p.records.pop();
        p.records[0].pos[0] = f32::INFINITY;
        assert!(!p.valid(MAP));
    }
}

/// Connection-local mirror. Each message is a full replacement, so a later
/// valid sequence heals a gap without intent traffic or retained deltas.
#[derive(Clone, Default, Debug)]
pub struct Mirror {
    head: Option<(u64, u64, u64)>,
    page: Option<std::sync::Arc<Page>>,
}
impl Mirror {
    pub fn page(&self) -> Option<&Page> {
        self.page.as_deref()
    }
    pub(crate) fn accept(&mut self, bits: u32, next: Page) {
        if self.head.is_some_and(|(epoch, view, seq)| {
            epoch != next.epoch || next.view < view || next.seq <= seq
        }) {
            return;
        }
        if !next.valid(bits) {
            self.page = None;
            return;
        }
        self.head = Some((next.epoch, next.view, next.seq));
        self.page = Some(std::sync::Arc::new(next));
    }
}
#[test]
fn old_view_and_replay_cannot_replace_newer() {
    let mut m = Mirror::default();
    let page = |view, seq| Page {
        epoch: 1,
        view,
        seq,
        records: vec![],
    };
    m.accept(MAP, page(1, 1));
    m.accept(MAP, page(2, 3));
    m.accept(MAP, page(1, 4));
    m.accept(MAP, page(2, 2));
    assert_eq!(m.page().unwrap().seq, 3);
    m.accept(MAP, page(2, 4));
    assert_eq!(m.page().unwrap().seq, 4);
    m = Mirror::default();
    assert!(m.page().is_none());
}
