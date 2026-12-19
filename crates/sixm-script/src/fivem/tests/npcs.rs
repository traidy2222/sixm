//! People a script stands: the server's `npc` (everyone sees them) and the
//! game's `peds.place` (this screen alone), behind FiveM's `CreatePed` and the
//! calls made on such a ped.
#![allow(unused_imports)]

use std::cell::RefCell;
use std::rc::Rc;

use mlua::{Value, Variadic};
use serde_json::json;

use super::super::*;
use super::helpers::*;
use crate::to_json;

/// The server's `npc` table, each call written down.
const SERVER_NPCS: &str = r#"
local rows, last = {}, 0
npc = {
    create = function(t)
        __log("npc.create", t)
        if t.model == "ffffffffffffffff" then return nil, "a resource keeps at most 256 people" end
        last += 1
        local r = table.clone(t)
        r.id, r.zone = last, t.zone or 0
        rows[last] = r
        return last
    end,
    remove = function(id)
        __log("npc.remove", id)
        local had = rows[id] ~= nil
        rows[id] = nil
        return had
    end,
    set = function(id, t)
        __log("npc.set", id, t)
        if not rows[id] then return false, "no such person" end
        for k, v in t do rows[id][k] = v end
        return true
    end,
    get = function(id)
        local r = rows[id]
        return if r then table.clone(r) else nil
    end,
    list = function()
        local out = {}
        for _, r in rows do table.insert(out, table.clone(r)) end
        return out
    end,
}
"#;

fn server_vm() -> (Vm, Said) {
    vm_with("shops", true, &Info::default(), None, |vm, said| {
        let s = said.clone();
        vm.function(
            "",
            "__log",
            move |lua, (name, args): (String, Variadic<Value>)| {
                s.borrow_mut().push((name, to_json(lua, args)?));
                Ok(())
            },
        )
        .unwrap();
        vm.load("npcs", SERVER_NPCS).unwrap();
    })
}

fn calls(said: &Said, prefix: &str) -> Vec<(String, Vec<Json>)> {
    said.borrow()
        .iter()
        .filter(|(n, _)| n.starts_with(prefix))
        .cloned()
        .collect()
}

/// A model as sixm knows it: its hex, or a name of the bundled ped list, as
/// text or as FiveM's hash of it (`GetHashKey`, `` `name` ``).
#[test]
fn ped_models_are_hex_or_listed_names() {
    assert_eq!(ped_model("0c612b03bf8bde40"), Some(0x0c61_2b03_bf8b_de40));
    assert_eq!(ped_model("0x0c612b03bf8bde40"), Some(0x0c61_2b03_bf8b_de40));
    assert_eq!(
        ped_model("ag_beu_player01_m_00"),
        Some(0x682f_7549_0eda_43fb)
    );
    assert_eq!(
        ped_model("AG_BEU_PLAYER01_M_00"),
        Some(0x682f_7549_0eda_43fb),
        "names in any case"
    );
    assert_eq!(
        ped_model_of_hash(joaat("ag_beu_player01_m_00")),
        Some(0x682f_7549_0eda_43fb)
    );
    for bad in ["", "0", "0x", "a_m_y_hipster_01", "11112222333344445"] {
        assert_eq!(ped_model(bad), None, "{bad}");
    }
    assert_eq!(
        ped_model_of_hash(joaat("a_m_y_hipster_01")),
        None,
        "a name of another game"
    );
}

/// On the server, `CreatePed` is `npc.create` (FiveM's handle is 0x20000000 +
/// its id), and the calls FiveM scripts make on such a ped change it there:
/// heading, held still, unhurt, its scenario, its bucket. A model sixm doesn't
/// know, or one refused, makes nothing (0), said once.
#[test]
fn create_ped_on_the_server_is_npc_create() {
    let (vm, said) = server_vm();
    let smoking = joaat("WORLD_HUMAN_SMOKING") as u32;
    vm.load_fivem(
        "s.lua",
        r#"
        local a = CreatePed(4, "0c612b03bf8bde40", 1.0, 2.0, 3.0, 90.0, true, true)
        local b = CreatePed(4, `ag_beu_player01_m_00`, 4, 5, 6, 0, false, false)
        local c = CreatePed(4, 0x1234, 0, 0, 0, 0)
        local d = CreatePed(4, "ffffffffffffffff", 0, 0, 0, 0)
        SetEntityInvincible(a, false)
        FreezeEntityPosition(a, false)
        SetBlockingOfNonTemporaryEvents(a, true)
        TaskStartScenarioInPlace(a, "WORLD_HUMAN_SMOKING", 0, true)
        SetEntityHeading(a, 180.0)
        SetEntityCoords(a, 7.0, 8.0, 9.0)
        SetEntityRoutingBucket(a, 3)
        local at = GetEntityCoords(a)
        GOT = { a, b, c, d, DoesEntityExist(a), GetEntityType(a), GetEntityHeading(a), GetEntityRoutingBucket(a),
            #GetAllPeds(), at.x, at.y, at.z, IsPedAPlayer(a), DoesEntityExist(0x20000000 + 99),
            IsEntityAPed(a), IsEntityAPed(0x20000000 + 99) }
        ClearPedTasks(a)
        DeletePed(b)
        DeleteEntity(a)
        AFTER = { DoesEntityExist(a), DoesEntityExist(b) }
        "#,
    )
    .unwrap();
    assert_eq!(
        vm.eval("return GOT").unwrap(),
        json!([
            0x2000_0001,
            0x2000_0002,
            0,
            0,
            true,
            1,
            180,
            3,
            3,
            7,
            8,
            9,
            false,
            false,
            true,
            false
        ])
    );
    assert_eq!(vm.eval("return AFTER").unwrap(), json!([false, false]));
    assert_eq!(
        calls(&said, "npc."),
        vec![
            (
                "npc.create".into(),
                vec![json!({"model": "0c612b03bf8bde40", "x": 1, "y": 2, "z": 3, "heading": 90})]
            ),
            (
                "npc.create".into(),
                vec![json!({"model": "682f75490eda43fb", "x": 4, "y": 5, "z": 6, "heading": 0})]
            ),
            (
                "npc.create".into(),
                vec![json!({"model": "ffffffffffffffff", "x": 0, "y": 0, "z": 0, "heading": 0})]
            ),
            (
                "npc.set".into(),
                vec![json!(1), json!({"invincible": false})]
            ),
            ("npc.set".into(), vec![json!(1), json!({"frozen": false})]),
            (
                "npc.set".into(),
                vec![json!(1), json!({"scenario": smoking})]
            ),
            ("npc.set".into(), vec![json!(1), json!({"heading": 180})]),
            (
                "npc.set".into(),
                vec![json!(1), json!({"x": 7, "y": 8, "z": 9})]
            ),
            ("npc.set".into(), vec![json!(1), json!({"zone": 3})]),
            ("npc.set".into(), vec![json!(1), json!({"scenario": false})]),
            ("npc.remove".into(), vec![json!(2)]),
            ("npc.remove".into(), vec![json!(1)]),
        ]
    );
}

/// The game's `peds.place`, each list written down; `place_busy` refuses as
/// a list changed less than a second ago does.
const GAME_PEDS: &str = r#"
peds = {
    place = function(list)
        __log("peds.place", list)
        if place_busy then return false, "changed less than a second ago" end
        return true
    end,
    clear = function() __log("peds.clear") return true end,
}
"#;

fn placed(said: &Said) -> Vec<Json> {
    said.borrow()
        .iter()
        .filter(|(n, _)| n == "peds.place")
        .map(|(_, a)| a[0].clone())
        .collect()
}

/// In the game, `CreatePed` stands a person for this screen alone, as FiveM's
/// non-networked peds: the resource's `peds.place` list, sent once a frame
/// with every change of that frame. `TaskStartScenarioInPlace` and
/// `SetEntityHeading` change its entry, `DeletePed` takes it out; the calls
/// that hold it still and deaf do nothing more (placed people are). A list
/// refused for changing too often is sent again a second later.
#[test]
fn create_ped_in_the_game_is_a_placed_person() {
    let (vm, said) = vm_with("shops", false, &Info::default(), None, |vm, said| {
        let s = said.clone();
        vm.function(
            "",
            "__log",
            move |lua, (name, args): (String, Variadic<Value>)| {
                s.borrow_mut().push((name, to_json(lua, args)?));
                Ok(())
            },
        )
        .unwrap();
        vm.function("input", "has_key", |_, _: String| Ok(true))
            .unwrap();
        vm.load("mocks", GAME_MOCKS).unwrap();
        vm.load("peds", GAME_PEDS).unwrap();
    });
    let smoking = format!("{:08x}", joaat("WORLD_HUMAN_SMOKING") as u32);
    vm.load_fivem(
        "c.lua",
        r#"
        local a = CreatePed(4, "0c612b03bf8bde40", 1, 2, 3, 90, false, true)
        local b = CreatePed(4, `ag_beu_player01_m_00`, 4, 5, 6, 0, false, false)
        local c = CreatePed(4, 0x1234, 0, 0, 0, 0)
        TaskStartScenarioInPlace(a, "WORLD_HUMAN_SMOKING", 0, true)
        SetEntityHeading(b, 45.0)
        FreezeEntityPosition(a, true)
        SetEntityInvincible(a, true)
        SetBlockingOfNonTemporaryEvents(a, true)
        GOT = { a ~= 0, b ~= 0 and b ~= a, c, DoesEntityExist(a), DoesEntityExist(b), DoesEntityExist(11), DoesEntityExist(99) }
        A, B = a, b
        "#,
    )
    .unwrap();
    assert_eq!(
        vm.eval("return GOT").unwrap(),
        json!([true, true, 0, true, true, true, false])
    );
    run_for(&vm, 5);
    assert_eq!(
        placed(&said),
        vec![json!([
            {"x": 1, "y": 2, "z": 3, "heading": 90, "model": "0c612b03bf8bde40", "scenario": smoking},
            {"x": 4, "y": 5, "z": 6, "heading": 45, "model": "682f75490eda43fb"},
        ])],
        "one list for the frame's changes"
    );
    assert!(
        logged(&said).iter().all(|(n, _)| n == "peds.place"),
        "nothing of the game's own on them: {:?}",
        logged(&said)
    );
    vm.eval("place_busy = true DeletePed(B) ClearPedTasks(A)")
        .unwrap();
    run_for(&vm, 5);
    vm.eval("place_busy = false").unwrap();
    assert_eq!(placed(&said).len(), 2, "refused once");
    run_for(&vm, 1100);
    let last = placed(&said).pop().unwrap();
    assert_eq!(
        last,
        json!([{"x": 1, "y": 2, "z": 3, "heading": 90, "model": "0c612b03bf8bde40"}]),
        "sent again"
    );
    vm.eval("DeleteEntity(A)").unwrap();
    run_for(&vm, 5);
    assert_eq!(
        logged(&said).last().map(|(n, _)| n.as_str()),
        Some("peds.clear"),
        "the last one gone"
    );
    assert_eq!(vm.eval("return DoesEntityExist(A)").unwrap(), json!(false));
}
