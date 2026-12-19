//! Street names at a place, for `map.location`: the game's
//! `GET_STREET_NAME_AT_COORD` gives the label of the street and of the one
//! crossing it there, and the game's own text table gives their words in
//! the game's language ([`crate::game_text::get`]).
//!
//! The native's id and its layout (a vector and two out cells) are from
//! Kerosene's native table (<https://kerosene.gg/research/database/natives/>,
//! MIT), where it is marked "corroborated"; that its labels are text labels
//! is how the same native works in the older game, not yet checked in this
//! one: a label the text table doesn't know gives no name.

use larp_mod_api::{Args, Mod, Vector3};

/// `GET_STREET_NAME_AT_COORD(Vector3 at, Hash* street, Hash* crossing)`.
const STREET_AT: u64 = 0x4b3e_1b3f_d14b_ef8d;

/// The farthest a place may be from the map's middle on any axis.
const FARTHEST: f64 = 100_000.0;

/// The street and the crossing street at a place, each a name or None.
pub(crate) struct Place {
    pub street: Option<String>,
    pub cross: Option<String>,
}

/// A script's place: none (our own), or all three numbers, finite and on
/// the map.
pub(crate) fn place(x: Option<f64>, y: Option<f64>, z: Option<f64>) -> Result<Option<Vector3>, &'static str> {
    match (x, y, z) {
        (None, None, None) => Ok(None),
        (Some(x), Some(y), Some(z)) if [x, y, z].iter().all(|v| v.is_finite() && v.abs() <= FARTHEST) => {
            Ok(Some(Vector3::new(x as f32, y as f32, z as f32)))
        }
        _ => Err("map.location: x, y and z, finite numbers within 100000, or none"),
    }
}

/// The labels' words, None for no label (0) or one the game has no text for.
fn named(label: u64, words: impl Fn(u32) -> Option<String>) -> Option<String> {
    let label = label as u32;
    (label != 0).then(|| words(label)).flatten().map(|w| w.trim().to_owned()).filter(|w| !w.is_empty())
}

/// The labels of the street and the crossing at `at` (0 for none); None
/// when the game would not answer.
pub(crate) fn labels(m: &Mod, at: Vector3) -> Option<(u32, u32)> {
    let (mut street, mut cross) = (0u64, 0u64);
    m.call(STREET_AT, &Args::new().vector(at).ptr(&raw mut street).ptr(&raw mut cross))?;
    Some((street as u32, cross as u32))
}

/// A label's words, as `GetStreetNameFromHashKey` gives them: None for none.
pub(crate) fn name(label: u32) -> Option<String> {
    named(u64::from(label), crate::game_text::get)
}

/// The names at `at`; None when the game would not answer.
pub(crate) fn at(m: &Mod, at: Vector3) -> Option<Place> {
    let (street, cross) = labels(m, at)?;
    Some(Place { street: name(street), cross: name(cross) })
}

#[test]
fn places_and_names() {
    assert_eq!(place(None, None, None), Ok(None));
    assert!(place(Some(1.0), Some(2.0), Some(3.0)).unwrap().is_some());
    for bad in [(Some(1.0), None, None), (Some(f64::NAN), Some(0.0), Some(0.0)), (Some(200_000.0), Some(0.0), Some(0.0))] {
        assert!(place(bad.0, bad.1, bad.2).is_err(), "{bad:?}");
    }
    let words = |l: u32| (l == 7).then(|| " Ocean Drive ".to_owned());
    assert_eq!(named(7, words).as_deref(), Some("Ocean Drive"));
    assert_eq!(named(0, words), None, "no street");
    assert_eq!(named(8, words), None, "a label with no text");
    assert_eq!(named(0xffff_ffff_0000_0007, words).as_deref(), Some("Ocean Drive"), "the low 32 bits are the label");
}
