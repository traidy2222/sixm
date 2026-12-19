//! Doors of the game's own that a player forced open, open for everyone: what
//! a game and the server say about them, as the [`EVENT`] event. A server from
//! before this passes a game's on to its scripts, which ignore it; a game from
//! before it ignores the server's.
use serde_json::Value;

pub const EVENT: &str = "sixm:forced_doors";
/// A game to the server: `FORCED, id, x, y, z`, "our player forced this door".
/// The id is the game's own, in 16 hex digits: the same in every game.
pub const FORCED: &str = "forced";
/// The server to a game, every second while there are any near it:
/// `OPEN, [[id, x, y, z], ...]`, all of them.
pub const OPEN: &str = "open";
/// The most one game is told of.
pub const MOST: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Door {
    pub id: u64,
    pub at: [f32; 3],
}

impl Door {
    fn list(&self) -> Vec<Value> {
        let [x, y, z] = self.at;
        vec![
            format!("{:016x}", self.id).into(),
            x.into(),
            y.into(),
            z.into(),
        ]
    }

    fn read(args: &[Value]) -> Option<Door> {
        let [id, x, y, z] = args else { return None };
        let id = id.as_str().filter(|s| s.len() == 16)?;
        let id = u64::from_str_radix(id, 16).ok().filter(|id| *id != 0)?;
        let mut at = [0.0; 3];
        for (to, from) in at.iter_mut().zip([x, y, z]) {
            *to = from.as_f64().filter(|v| v.abs() <= 100_000.0)? as f32;
        }
        Some(Door { id, at })
    }
}

pub fn force(door: Door) -> Vec<Value> {
    [FORCED.into()].into_iter().chain(door.list()).collect()
}

/// What a game's [`force`] names.
pub fn forced(args: &[Value]) -> Option<Door> {
    (args.first()? == FORCED).then(|| Door::read(&args[1..]))?
}

pub fn told(doors: &[Door]) -> Vec<Value> {
    let list: Vec<Value> = doors.iter().map(|d| d.list().into()).collect();
    vec![OPEN.into(), list.into()]
}

/// What the server's [`told`] says.
pub fn heard(args: &[Value]) -> Option<Vec<Door>> {
    let [kind, Value::Array(list)] = args else {
        return None;
    };
    (kind == OPEN).then(|| {
        list.iter()
            .take(MOST)
            .filter_map(|d| Door::read(d.as_array()?))
            .collect()
    })
}

#[test]
fn only_whole_messages_are_read() {
    let door = Door {
        id: 0x00f0_ab5a_722a_b8ad,
        at: [1.0, 2.0, 3.0],
    };
    assert_eq!(forced(&force(door)), Some(door));
    assert_eq!(heard(&told(&[door])), Some(vec![door]));
    assert_eq!(heard(&force(door)), None);
    assert_eq!(forced(&told(&[door])), None);
    for bad in [
        vec![FORCED.into()],
        vec![
            FORCED.into(),
            "0000000000000000".into(),
            1.0.into(),
            1.0.into(),
            1.0.into(),
        ],
        vec![
            FORCED.into(),
            "ab".into(),
            1.0.into(),
            1.0.into(),
            1.0.into(),
        ],
        vec![
            FORCED.into(),
            "00f0ab5a722ab8ad".into(),
            1e9.into(),
            1.0.into(),
            1.0.into(),
        ],
    ] {
        assert_eq!(forced(&bad), None, "{bad:?}");
    }
}
