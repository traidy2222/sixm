//! Spectating, on the spectator's own screen. The server's script decides
//! (`spectate(admin, target)` there) and the server hides the spectator from
//! every other game; this game is told in [`EVENT`]: `("spectate", target)`
//! and `("spectate_end", back)`, `back` the `[x, y, z]` it stood at, or null.
//! The server sends it only to a game that said [`READY`] (an older game
//! never does, and the server refuses to have it spectate).
//!
//! The game loads the world around the player, not around a camera, and the
//! copies of other players only within a few hundred metres of them. So our
//! own character goes with the one watched: hidden on this screen too and
//! passing through everything, it is put where they are when their copy is
//! not here yet, held still until it is, then hung on their copy, and the
//! controls that would move it are kept from the game. The game's own camera
//! follows our character as always, so it follows them, and the mouse still
//! turns it. At the end it is let go, put back where it stood, and shown
//! again.
//!
//! `ATTACH_ENTITY_TO_ENTITY` is called as [`crate::held`] calls it for props
//! (seen in the game with objects on players): thing, holder, bone index 0
//! (the body itself), no offset or turn, four flags off, rotation order 2.
//!
//! None of this has been seen in the game yet: a hidden player hung on a
//! copy, and the game's camera on such a player, are not checked.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Guid, Mod, Vector3, game, natives as n};
use serde_json::Value as Json;

pub use larp_net::world::{SPECTATE_EVENT as EVENT, SPECTATE_READY as READY};

/// Who asks for the moves (`tp`): not a resource, so no resource's stop drops them.
const FROM: &str = "sixm:spectate";
/// The game is told again this often, as a respawn or a teleport undoes it.
const AGAIN: Duration = Duration::from_secs(1);
/// How often our character is put where the one watched is while their copy
/// is not here.
const JUMP_EVERY: Duration = Duration::from_secs(2);
/// How often whether our character hangs on their copy is checked.
const HANG_EVERY: Duration = Duration::from_millis(200);
/// What is kept from the game while watching:
/// walking (all three of the game's walk controls: forward and back, left
/// and right, and forward alone), running, jumping, getting into cars,
/// attacking and aiming.
const KEPT: [&str; 10] = [
    "input_move_ud", "input_move_lr", "input_move_up_only", "input_sprint", "jump", "enter", "attack", "aim",
    "punch", "grapple",
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Off,
    Watching { target: u32 },
    /// Ended: put back at `back` (or left where it is) and shown at the next tick.
    Ending { back: Option<[f32; 3]> },
}

struct State {
    phase: Phase,
    /// Our character as last hidden, and when.
    hidden: Option<(Guid, Instant)>,
    /// Whether it is held still now.
    frozen: bool,
    jumped: Option<Instant>,
    /// The copy our character was hung on, and when that was last checked.
    hung: Option<Guid>,
    looked: Option<Instant>,
}

const OFF: State = State { phase: Phase::Off, hidden: None, frozen: false, jumped: None, hung: None, looked: None };
static STATE: Mutex<State> = Mutex::new(OFF);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn three(v: &Json) -> Option<[f32; 3]> {
    let a = v.as_array().filter(|a| a.len() == 3)?;
    let f = |i: usize| a[i].as_f64().map(|x| x as f32).filter(|x| x.is_finite() && x.abs() < 100_000.0);
    Some([f(0)?, f(1)?, f(2)?])
}

/// What one event says: watch `Some(target)`, or end (`None`, and where to
/// go back to). None for any other kind or a bad one.
fn read(args: &[Json]) -> Option<Phase> {
    match (args.first()?.as_str()?, args.len()) {
        ("spectate", 2) => Some(Phase::Watching { target: u32::try_from(args[1].as_u64()?).ok()? }),
        ("spectate_end", 2) => Some(Phase::Ending { back: three(&args[1]) }),
        _ => None,
    }
}

/// Takes one [`EVENT`] from the server.
pub fn apply(args: &[Json]) {
    let Some(phase) = read(args) else { return };
    let mut s = state();
    match phase {
        Phase::Watching { .. } => {
            s.phase = phase;
            s.jumped = None;
            (s.hung, s.looked) = (None, None);
        }
        // Only an end of what is on.
        Phase::Ending { .. } if s.phase != Phase::Off => s.phase = phase,
        _ => {}
    }
}

/// The connection ended: no one is watched; our character stays where it
/// is, and is shown again.
pub fn clear() {
    let mut s = state();
    if s.phase != Phase::Off {
        s.phase = Phase::Ending { back: None };
    }
}

/// Whom this game spectates.
pub fn watching() -> Option<u32> {
    match state().phase {
        Phase::Watching { target } => Some(target),
        _ => None,
    }
}

/// Our character out of sight and passing through everything (`false`), or back.
fn seen(m: &Mod, ped: Guid, on: bool) {
    m.call(n::SET_ENTITY_VISIBLE, &Args::new().guid(ped).bool(on).bool(false));
    m.call(n::SET_ENTITY_COLLISION, &Args::new().guid(ped).bool(on).bool(on));
}

fn freeze(m: &Mod, ped: Guid, on: bool) {
    m.call(n::FREEZE_ENTITY_POSITION, &Args::new().guid(ped).bool(on));
}

fn parent_of(m: &Mod, g: Guid) -> Option<Guid> {
    m.call(n::GET_ENTITY_ATTACHED_TO, &Args::new().guid(g)).map(|r| r.guid())
}

/// Our character on the copy's body itself, at its middle.
fn hang(m: &Mod, own: Guid, copy: Guid) -> bool {
    let args = Args::new().guid(own).guid(copy).int(0).vector(Vector3::default()).vector(Vector3::default())
        .bool(false).bool(false).bool(false).bool(false).int(2);
    m.call(n::ATTACH_ENTITY_TO_ENTITY, &args).is_some()
}

/// Keeps the controls that would move our character from the game, for this frame.
fn keep_controls(m: &Mod) {
    for name in KEPT {
        if let Some(action) = crate::control_actions::action(name) {
            let args = Args::new().int(crate::control_actions::PLAYER).int(action as i32).bool(false);
            m.call(n::DISABLE_CONTROL_ACTION, &args);
        }
    }
}

/// Once a frame. Cheap when no one is watched: one short lock.
pub fn tick(m: &Mod) {
    let phase = state().phase;
    match phase {
        Phase::Off => {}
        Phase::Watching { target } => watch(m, target),
        Phase::Ending { back } => end(m, back),
    }
}

fn watch(m: &Mod, target: u32) {
    let Some(own) = game::player_ped(m) else { return };
    let now = Instant::now();
    let copy = crate::puppets::ped_of(target);
    let mut s = state();
    if s.hidden.is_none_or(|(g, at)| g != own || now.saturating_duration_since(at) >= AGAIN) {
        seen(m, own, false);
        s.hidden = Some((own, now));
    }
    // Their copy here: hung on it, free to follow it. Not yet: held still
    // where they are, so the game makes it.
    let wait = copy.is_none();
    if wait != s.frozen {
        freeze(m, own, wait);
        s.frozen = wait;
    }
    keep_controls(m);
    if let Some(copy) = copy {
        if s.looked.is_none_or(|t| now.saturating_duration_since(t) >= HANG_EVERY) {
            s.looked = Some(now);
            if parent_of(m, own) != Some(copy) && hang(m, own, copy) && s.hung != Some(copy) {
                s.hung = Some(copy);
                m.log(&format!("spectate: hung on #{target}'s copy"));
            }
        }
    }
    if wait && s.jumped.is_none_or(|t| now.saturating_duration_since(t) >= JUMP_EVERY) && !crate::tp::pending() {
        let at = crate::net::view().and_then(|v| v.states.get(&target).map(|(st, _)| st.pos));
        if let Some([x, y, z]) = at {
            s.jumped = Some(now);
            drop(s);
            crate::tp::ask_exact(m, x, y, z, FROM);
        }
    }
}

fn end(m: &Mod, back: Option<[f32; 3]>) {
    let own = game::player_ped(m);
    let mut s = state();
    if let Some(own) = own {
        // Let go of the copy before the move back: it must not drag it along.
        m.call(n::DETACH_ENTITY, &Args::new().guid(own).bool(true).bool(true));
        freeze(m, own, false);
        seen(m, own, true);
    }
    if let Some((old, _)) = s.hidden.filter(|(g, _)| Some(*g) != own) {
        // A body from before (a respawn while watching) is shown too.
        if crate::world::existence(m, old) == Some(true) {
            seen(m, old, true);
        }
    }
    *s = OFF;
    drop(s);
    crate::tp::drop_asked(FROM);
    if let Some([x, y, z]) = back {
        crate::tp::ask_exact(m, x, y, z, FROM);
    }
}

/// The mod unloads: our character is let go and shown, where it is.
pub fn stop(m: &Mod) {
    let on = state().phase != Phase::Off;
    if on {
        end(m, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_what_the_server_sends() {
        assert_eq!(read(&[json!("spectate"), json!(7)]), Some(Phase::Watching { target: 7 }));
        assert_eq!(read(&[json!("spectate_end"), json!([1.5, 2, -3])]), Some(Phase::Ending { back: Some([1.5, 2.0, -3.0]) }));
        assert_eq!(read(&[json!("spectate_end"), Json::Null]), Some(Phase::Ending { back: None }));
        // A place out of the world is no place to go back to.
        assert_eq!(read(&[json!("spectate_end"), json!([1e9, 0, 0])]), Some(Phase::Ending { back: None }));
        assert_eq!(read(&[json!("spectate"), json!(-1)]), None);
        assert_eq!(read(&[json!("spectate")]), None);
        assert_eq!(read(&[json!("hold"), json!(1)]), None);
    }

    /// An end needs a start; an end puts back where it began.
    #[test]
    fn an_end_needs_a_start() {
        apply(&[json!("set"), json!(1)]);
        apply(&[json!("spectate_end"), Json::Null]);
        assert_eq!(state().phase, Phase::Off, "nothing to end");
        apply(&[json!("spectate"), json!(4_000_000_001u32)]);
        assert_eq!(watching(), Some(4_000_000_001));
        apply(&[json!("spectate_end"), json!([1, 2, 3])]);
        assert_eq!(watching(), None);
        assert_eq!(state().phase, Phase::Ending { back: Some([1.0, 2.0, 3.0]) });
        state().phase = Phase::Off;
    }

    /// Walking takes all three of the game's walk controls: with forward
    /// alone left to the game, the hung character could still walk.
    #[test]
    fn walking_is_kept_whole() {
        for walk in ["input_move_ud", "input_move_lr", "input_move_up_only"] {
            assert!(KEPT.contains(&walk), "{walk}");
        }
        for name in KEPT {
            assert!(crate::control_actions::action(name).is_some(), "{name}");
        }
    }
}
