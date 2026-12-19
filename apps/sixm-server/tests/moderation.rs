//! The `moderation` resource's `/spectate`: who may, how its words are read,
//! what it asks of the server's `spectate`, and the game's FiveM request
//! (`spectate:request`), with the server stood in for.
use serde_json::{Value as Json, json};
use sixm_script::{Limits, Vm};

const SERVER: &str = include_str!("../resources/moderation/server.luau");

/// The moderation script, with player 1 an admin among players 1 to 3, and
/// the server's `spectate` refusing player 3 ("not in the same zone").
fn server() -> Vm {
    let vm = Vm::new("moderation", Limits::SERVER, |_| {}).unwrap();
    vm.load(
        "fixture",
        r#"
        asked, told, sent, printed = {}, {}, {}, {}
        function is_admin(id) return id == 1 end
        function player(id) if id >= 1 and id <= 3 then return {id=id, name="P" .. id} end return nil end
        function players() return {player(1), player(2), player(3)} end
        function notice(id, text) table.insert(told, {id, text}) end
        function print(s) table.insert(printed, s) end
        function net.emit(...) table.insert(sent, {...}) end
        function spectate(admin, target)
            table.insert(asked, {admin, target or "stop"})
            if target == 3 then return false, "not in the same zone" end
            if target == nil then return watching ~= nil end
            return true
        end
    "#,
    )
    .unwrap();
    vm.load("server.luau", SERVER).unwrap();
    vm
}

fn take(vm: &Vm, what: &str) -> Json {
    let v = vm.eval(&format!("local t = {what}; {what} = {{}}; return t")).unwrap();
    if v == json!({}) { json!([]) } else { v }
}

/// `/spectate <args>` from `src`: what the server was asked, and what `src` was told.
fn spectate(vm: &Vm, src: u32, args: &[&str]) -> (Json, Json) {
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    vm.command("spectate", src, &args, "spectate").unwrap().unwrap();
    (take(vm, "asked"), take(vm, "told"))
}

#[test]
fn an_admin_spectates_by_number_and_stops_with_nothing() {
    let vm = server();
    assert!(vm.command_info("spectate").unwrap().restricted);
    assert_eq!(spectate(&vm, 1, &["#2"]), (json!([[1, 2]]), json!([])));
    assert_eq!(spectate(&vm, 1, &["2"]).0, json!([[1, 2]]), "the # may be left out");
    vm.load("on", "watching = 2").unwrap();
    assert_eq!(spectate(&vm, 1, &[]), (json!([[1, "stop"]]), json!([])));
    vm.load("off", "watching = nil").unwrap();
    assert_eq!(spectate(&vm, 1, &[]), (json!([[1, "stop"]]), json!([[1, "You aren't spectating anyone."]])));
    // The server's refusal, in its words.
    assert_eq!(spectate(&vm, 1, &["#3"]).1, json!([[1, "You can't spectate #3: not in the same zone."]]));
}

#[test]
fn anything_else_is_how_to_type_it_and_only_admins_may() {
    let vm = server();
    let usage = json!([[1, "Use /spectate #id to watch a player unseen, /spectate to stop."]]);
    for args in [&["#0"][..], &["#x"], &["bob"], &["#2", "#3"], &["#99999999999"], &["-2"]] {
        assert_eq!(spectate(&vm, 1, args), (json!([]), usage.clone()), "{args:?}");
    }
    assert_eq!(spectate(&vm, 2, &["#3"]), (json!([]), json!([[2, "Only an admin can spectate."]])));
    // The console has no character.
    assert_eq!(spectate(&vm, 0, &["#2"]).0, json!([]));
    assert_eq!(take(&vm, "printed"), json!(["Use this command in Free Roam."]));
}

#[test]
fn the_list_is_for_the_admin_page() {
    let vm = server();
    spectate(&vm, 1, &["list"]);
    assert_eq!(
        take(&vm, "sent"),
        json!([[1, "moderation:spectate_list", [{"id": 2, "name": "P2"}, {"id": 3, "name": "P3"}]]])
    );
}

#[test]
fn a_game_s_request_is_taken_from_an_admin_only() {
    let vm = server();
    assert!(vm.fire_net("spectate:request", Some(1), &[json!(2)]).is_empty());
    assert!(vm.fire_net("spectate:request", Some(1), &[]).is_empty());
    assert_eq!(take(&vm, "asked"), json!([[1, 2], [1, "stop"]]));
    // Not an admin, or not a player's number: nothing is asked.
    vm.fire_net("spectate:request", Some(2), &[json!(3)]);
    vm.fire_net("spectate:request", Some(1), &[json!("2")]);
    vm.fire_net("spectate:request", Some(1), &[json!(2.5)]);
    vm.fire_net("spectate:request", Some(1), &[json!(-1)]);
    assert_eq!(take(&vm, "asked"), json!([]));
}

#[test]
fn the_admin_hears_when_it_starts_and_ends() {
    let vm = server();
    vm.fire("player_spectate_started", &[json!(1), json!(2)]);
    vm.fire("player_spectate_stopped", &[json!(1), json!(2), json!("zone")]);
    vm.fire("player_spectate_stopped", &[json!(1), json!(2), json!("stopped")]);
    // An admin who left hears nothing.
    vm.fire("player_spectate_stopped", &[json!(9), json!(2), json!("left")]);
    assert_eq!(
        take(&vm, "told"),
        json!([
            [1, "Spectating #2 P2. Nobody sees you. /spectate to stop."],
            [1, "Stopped spectating #2 (one of you changed zone). You are seen again."],
            [1, "Stopped spectating #2. You are seen again."],
        ])
    );
}
