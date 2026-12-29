use super::*;
use crate::live::tests::{Msg, m};

const AYAKA: u64 = 10_000_002;
const DILUC: u64 = 10_000_016;
const SLIME: u64 = 20_010_101;

pub const AYAKA_ENTITY: u64 = 16_777_217;
const DILUC_ENTITY: u64 = 16_777_218;
const FRIEND_ENTITY: u64 = 16_777_300;
pub const ENEMY: u64 = 33_554_433;
const SUMMON: u64 = 67_108_865;
const BARREL: u64 = 67_108_900;
const FROSTFLAKE: u64 = 0x1234_5678;

pub const UNION: u16 = 4746;
pub const TEAM: u16 = 6295;
pub const APPEAR: u16 = 23648;
const COMBAT: u16 = 4369;
pub const PROPERTIES: u16 = 6587;

fn float(mut m: Msg, number: u32, value: f32) -> Msg {
    let mut key = u64::from(number) << 3 | 5;
    while key >= 0x80 {
        m.0.push(key as u8 | 0x80);
        key >>= 7;
    }
    m.0.push(key as u8);
    m.0.extend(value.to_le_bytes());
    m
}

fn hp(value: f32) -> Msg {
    // The game leaves a zero out.
    let property = m().int(1, 1010);
    if value == 0.0 {
        property
    } else {
        float(property, 2, value)
    }
}

pub fn team() -> Msg {
    let avatar = |entity, avatar| {
        let effect = m().msg(1, m().int(2, FROSTFLAKE)).int(4, 3);
        let effects = m().msg(1, m().msg(3, effect));
        m().int(2, entity)
            .msg(10, m().int(1, 700_000_001).int(2, avatar))
            .msg(21, effects)
    };
    m().msg(10, m().msg(5, avatar(AYAKA_ENTITY, AYAKA)))
        .msg(10, m().msg(5, avatar(DILUC_ENTITY, DILUC)))
}

pub fn enemy(health: f32) -> Msg {
    let level = m().int(1, 4001).msg(2, m().int(2, 90));
    let entity = m().int(2, ENEMY).msg(11, m().int(1, SLIME));
    let entity = entity
        .msg(5, level)
        .msg(6, hp(health))
        .msg(6, float(m().int(1, 2000), 2, 1000.0));
    m().msg(7, entity)
}

pub fn health(value: f32) -> Msg {
    m().int(10, ENEMY).msg(6, hp(value))
}

/// `serial` tells one hit from another.
fn result(attacker: u64, target: u64, sent: f32, real: f32, serial: u64) -> Msg {
    let hit = m().int(2, 5).int(6, 1).int(9, target);
    let hit = hit
        .msg(10, m().int(5, attacker).int(9, 3).int(15, 65603))
        .int(12, attacker);
    let hit = float(hit, 14, real).int(838, serial);
    let hit = float(hit, 1687, sent).int(1799, serial.min(1000));
    m().msg(11, m().msg(4, m().msg(10, hit)).int(5, 1))
}

/// Inside of a bundle, as the game sends them.
pub fn hit(attacker: u64, sent: f32, real: f32, serial: u64) -> Msg {
    let body = result(attacker, ENEMY, sent, real, serial);
    m().msg(10, m().msg(1, body).int(10, COMBAT.into()))
}

fn started() -> Recorder {
    let mut recorder = Recorder::default();
    recorder.command(0, TEAM, &team().0);
    recorder.command(0, APPEAR, &enemy(1000.0).0);
    recorder
}

fn only(mut recorder: Recorder) -> Fight {
    recorder.finish();
    let mut fights = recorder.take();
    let fight = fights.next().unwrap();
    assert!(fights.next().is_none());
    fight
}

#[test]
fn a_hit_is_counted_once_and_as_the_server_says() {
    let mut recorder = started();
    recorder.command(1000, UNION, &hit(AYAKA_ENTITY, 300.0, 300.0, 1).0);
    recorder.command(1100, UNION, &hit(DILUC_ENTITY, 200.0, 200.0, 2).0);
    recorder.command(1200, UNION, &hit(AYAKA_ENTITY, 300.0, 250.0, 1).0);
    recorder.command(1300, PROPERTIES, &health(550.0).0);
    assert_eq!(recorder.counts.confirmed, 1);
    assert_eq!(recorder.counts.corrected, 1);

    let fight = only(recorder);
    assert_eq!(fight.team, [AYAKA, DILUC]);
    let hits: Vec<_> = fight.hits.iter().map(|h| (h.from, h.damage)).collect();
    let expected = [(Who::Avatar(AYAKA), 250.0), (Who::Avatar(DILUC), 200.0)];
    assert_eq!(hits, expected);
    let hit = &fight.hits[0];
    assert_eq!(
        (hit.at, hit.to, hit.enemy),
        (1000, Who::Monster(SLIME), Some(0))
    );
    assert_eq!((hit.ability, hit.place), (Some(FROSTFLAKE), Some(65603)));
    assert!(hit.crit && hit.confirmed && !hit.indirect);
    let enemy = &fight.enemies[0];
    assert_eq!((enemy.level, enemy.max_hp), (Some(90), Some(1000.0)));
    assert_eq!(
        (enemy.hp_before, enemy.hp_after),
        (Some(1000.0), Some(550.0))
    );
}

#[test]
fn a_refused_hit_is_taken_back() {
    let mut recorder = started();
    recorder.command(1000, UNION, &hit(AYAKA_ENTITY, 300.0, 300.0, 1).0);
    recorder.command(1000, UNION, &hit(AYAKA_ENTITY, 400.0, 400.0, 2000).0);
    recorder.command(1100, UNION, &hit(AYAKA_ENTITY, 400.0, 400.0, 0xffff_ffff).0);
    // Of a hit that we have never seen.
    recorder.command(1100, UNION, &hit(AYAKA_ENTITY, 500.0, 500.0, 0xffff_ffff).0);
    assert_eq!(recorder.counts.refused, 1);
    assert_eq!(only(recorder).hits.len(), 1);
}

#[test]
fn a_summon_works_for_its_owner_and_a_friend_has_no_name() {
    let mut recorder = started();
    let summon = m().int(2, AYAKA_ENTITY).int(11, SUMMON).int(12, 41_002_001);
    recorder.command(500, 20129, &summon.0);
    let friend = m().int(2, FRIEND_ENTITY).msg(10, m().int(2, DILUC));
    recorder.command(500, APPEAR, &m().msg(7, friend).0);
    let barrel = m().int(2, BARREL).msg(13, m().int(4, AYAKA_ENTITY));
    recorder.command(500, APPEAR, &m().msg(7, barrel).0);

    recorder.command(1000, UNION, &hit(SUMMON, 10.0, 10.0, 1).0);
    recorder.command(1000, UNION, &hit(FRIEND_ENTITY, 20.0, 20.0, 2).0);
    recorder.command(1000, COMBAT, &result(ENEMY, AYAKA_ENTITY, 30.0, 30.0, 3).0);
    recorder.command(1000, COMBAT, &result(AYAKA_ENTITY, BARREL, 40.0, 40.0, 4).0);
    recorder.command(1000, UNION, &hit(99, 50.0, 50.0, 5).0);
    let fight = only(recorder);
    let hits: Vec<_> = fight.hits.iter().map(|h| (h.from, h.to, h.enemy)).collect();
    let (ayaka, slime) = (Who::Avatar(AYAKA), Who::Monster(SLIME));
    let expected = [
        (ayaka, slime, Some(0)),
        (Who::Ally, slime, Some(0)),
        (slime, ayaka, None),
        (ayaka, Who::Thing, None),
        (Who::Unknown, slime, Some(0)),
    ];
    assert_eq!(hits, expected);
    assert!(fight.hits[0].indirect);

    // Neither the account nor the entities get out: a file may be given to friends.
    let json = serde_json::to_string(&fight).unwrap();
    for private in [700_000_001, AYAKA_ENTITY, FRIEND_ENTITY, ENEMY, SUMMON] {
        assert!(!json.contains(&private.to_string()), "{private}");
    }
}

#[test]
fn a_fight_ends_with_silence_a_loading_screen_or_the_game() {
    let mut recorder = started();
    let strike = |recorder: &mut Recorder, at, serial| {
        recorder.command(at, UNION, &hit(AYAKA_ENTITY, 1.0, 1.0, serial).0);
    };
    strike(&mut recorder, 1_000, 1);
    strike(&mut recorder, 10_000, 2);
    strike(&mut recorder, 30_000, 3);
    recorder.command(31_000, 9390, &m().int(8, 3).0);
    strike(&mut recorder, 32_000, 4);
    recorder.reset();
    // The numbers of entities are of the last session.
    strike(&mut recorder, 33_000, 5);
    recorder.finish();
    let fights: Vec<_> = recorder.take().collect();
    let hits: Vec<_> = fights.iter().map(|f| f.hits.len()).collect();
    assert_eq!(hits, [2, 1, 1, 1]);
    let rooms: Vec<_> = fights.iter().map(|f| f.room).collect();
    assert_eq!(rooms, [0, 0, 1, 2]);
    assert_eq!(fights[3].hits[0].from, Who::Unknown);
}

#[test]
fn what_was_pressed_just_before_the_first_hit_is_of_the_fight() {
    let mut recorder = started();
    let press = |recorder: &mut Recorder, at, skill| {
        recorder.command(at, 20286, &m().int(5, skill).int(7, AYAKA_ENTITY).0);
    };
    press(&mut recorder, 1_000, 1);
    press(&mut recorder, 7_000, 2);
    press(&mut recorder, 9_700, 3);
    recorder.command(10_000, UNION, &hit(AYAKA_ENTITY, 1.0, 1.0, 1).0);
    press(&mut recorder, 10_500, 4);
    // Another fight, and one after a loading screen.
    press(&mut recorder, 29_000, 5);
    recorder.command(30_000, UNION, &hit(AYAKA_ENTITY, 1.0, 1.0, 2).0);
    recorder.command(31_000, 9390, &m().int(8, 3).0);
    press(&mut recorder, 31_500, 6);
    recorder.command(32_000, 9390, &m().int(8, 3).0);
    recorder.command(32_500, UNION, &hit(AYAKA_ENTITY, 1.0, 1.0, 3).0);
    recorder.finish();
    let pressed: Vec<Vec<_>> = recorder
        .take()
        .map(|f| f.presses.iter().map(|p| p.skill).collect())
        .collect();
    assert_eq!(pressed, [vec![2, 3, 4], vec![5], vec![]]);
}

#[test]
fn the_health_of_an_enemy_is_written_as_it_changes() {
    let mut recorder = started();
    recorder.command(1_000, UNION, &hit(AYAKA_ENTITY, 300.0, 300.0, 1).0);
    recorder.command(1_020, PROPERTIES, &health(900.0).0);
    recorder.command(1_040, PROPERTIES, &health(900.0).0);
    // It heals.
    recorder.command(2_000, PROPERTIES, &health(950.0).0);
    recorder.command(3_000, UNION, &hit(AYAKA_ENTITY, 950.0, 950.0, 2).0);
    recorder.command(3_010, PROPERTIES, &health(0.0).0);
    let file = file::File::new(&only(recorder), "test", |_| None).unwrap();
    let json = serde_json::to_value(&file).unwrap();
    let expected = serde_json::json!([{"t": 20, "hp": 900.0}, {"t": 1000, "hp": 950.0}, {"t": 2010, "hp": 0.0}]);
    assert_eq!(json["enemies"][0]["health"], expected);
}

#[test]
fn a_boss_with_the_number_of_the_dead_one_is_another() {
    let mut recorder = started();
    recorder.command(1000, UNION, &hit(AYAKA_ENTITY, 1000.0, 1000.0, 1).0);
    recorder.command(1100, PROPERTIES, &health(0.0).0);
    recorder.command(2000, APPEAR, &enemy(500.0).0);
    recorder.command(3000, UNION, &hit(AYAKA_ENTITY, 100.0, 100.0, 2).0);
    recorder.command(3100, PROPERTIES, &health(400.0).0);
    let fight = only(recorder);
    let enemies: Vec<_> = fight
        .enemies
        .iter()
        .map(|e| (e.hp_before, e.hp_after))
        .collect();
    let expected = [(Some(1000.0), Some(0.0)), (Some(500.0), Some(400.0))];
    assert_eq!(enemies, expected);
    let times: Vec<_> = fight.enemies.iter().map(|e| (e.appeared, e.died)).collect();
    assert_eq!(times, [(Some(0), Some(1100)), (Some(2000), None)]);
}

#[test]
fn garbage_costs_nothing() {
    let mut recorder = started();
    for command in [
        UNION, COMBAT, TEAM, APPEAR, PROPERTIES, 20129, 20286, 6247, 27029, 1,
    ] {
        for body in [
            &[][..],
            &[0xff; 9],
            &[0x52, 0],
            &[0x5a, 2, 0x22, 0],
            &[0x08, 1],
        ] {
            recorder.command(1000, command, body);
        }
    }
    recorder.command(1000, UNION, &hit(AYAKA_ENTITY, f32::NAN, f32::NAN, 1).0);
    recorder.command(1000, UNION, &hit(AYAKA_ENTITY, -5.0, -5.0, 2).0);
    assert!(recorder.counts.unreadable > 0);
    recorder.finish();
    assert_eq!(recorder.take().count(), 0);
}

#[test]
fn a_file_says_where_the_fight_was_and_nothing_about_the_player() {
    let mut recorder = Recorder::default();
    recorder.command(0, 24530, &m().int(2, 149).0);
    recorder.command(0, 9390, &m().int(8, 48001).0);
    recorder.command(0, TEAM, &team().0);
    recorder.command(0, APPEAR, &enemy(1000.0).0);
    recorder.command(1000, UNION, &hit(AYAKA_ENTITY, 300.0, 300.0, 1).0);
    // The scene's own entity for the reactions: it never says the hash of what it does.
    recorder.command(1500, UNION, &hit(0x9810_0001, 50.0, 50.0, 2).0);
    recorder.missed(3);
    recorder.command(1600, UNION, &hit(FRIEND_ENTITY, 20.0, 20.0, 3).0);
    recorder.cut();
    // The next room is not a dungeon.
    recorder.command(2000, 9390, &m().int(8, 3).0);
    assert_eq!((recorder.scene, recorder.dungeon), (Some(3), None));

    let fight = recorder.take().next().unwrap();
    let file = file::File::new(&fight, "test", |guid| {
        (guid == 700_000_001 << 32 | 7).then_some(file::Artifact {
            id: 81544,
            level: 21,
        })
    })
    .unwrap();
    let folder = tempfile::tempdir().unwrap();
    let size = file.write(folder.path()).unwrap();
    let text = std::fs::read_to_string(folder.path().join("1000.json")).unwrap();
    assert_eq!(text.len(), size);
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        (&json["scene"], &json["dungeon"]),
        (&48001.into(), &149.into())
    );
    assert_eq!((&json["missed"], &json["cut"]), (&3.into(), &true.into()));
    let hits = json["hits"].as_array().unwrap();
    let times: Vec<_> = hits.iter().map(|h| h["t"].as_i64().unwrap()).collect();
    assert_eq!(times, [0, 500, 600]);
    assert_eq!(
        (&hits[0]["by"], &hits[0]["id"]),
        (&"avatar".into(), &AYAKA.into())
    );
    assert_eq!(
        (&hits[1]["by"], &hits[1]["number"]),
        (&"elements".into(), &3.into())
    );
    for private in [700_000_001, AYAKA_ENTITY, FRIEND_ENTITY, ENEMY] {
        assert!(!text.contains(&private.to_string()), "{private}");
    }
}

/// Attack 2001, health 1010, energy 1000.
fn property(id: u64, value: f32) -> Msg {
    float(m().int(1, id), 2, value)
}

fn equipped() -> Msg {
    let weapon = m()
        .int(3, 11_509)
        .int(5, 90)
        .int(6, 6)
        .msg(8, m().int(1, 111_509));
    let avatar = m().int(1, 700_000_001).int(2, AYAKA).msg(8, weapon);
    let avatar = avatar
        .int(7, 21)
        .int(7, 22)
        .msg(9, m().int(2, 700_000_001 << 32 | 7))
        .msg(13, m().int(1, 10_024).int(2, 9));
    let ayaka = m()
        .int(2, AYAKA_ENTITY)
        .msg(10, avatar)
        .msg(6, property(2001, 2000.0))
        .msg(6, property(1010, 900.0))
        .msg(6, property(1000, 80.0));
    let diluc = m()
        .int(2, DILUC_ENTITY)
        .msg(10, m().int(2, DILUC))
        .msg(6, property(2001, 1500.0));
    m().msg(10, m().msg(5, ayaka).int(2, 1))
        .msg(10, m().msg(5, diluc))
}

#[test]
fn a_file_has_the_numbers_of_the_team_and_who_was_on_the_field() {
    let mut recorder = Recorder::default();
    recorder.command(0, TEAM, &equipped().0);
    recorder.command(0, APPEAR, &enemy(1000.0).0);
    recorder.command(1000, UNION, &hit(AYAKA_ENTITY, 300.0, 300.0, 100).0);
    // The attack has grown, the energy is spent, an enemy has hit back.
    let change = m().int(10, AYAKA_ENTITY).msg(6, property(2001, 2500.0));
    recorder.command(1200, PROPERTIES, &change.msg(6, property(1010, 800.0)).0);
    recorder.command(
        1200,
        COMBAT,
        &result(ENEMY, AYAKA_ENTITY, 100.0, 100.0, 5).0,
    );
    recorder.command(
        1300,
        PROPERTIES,
        &m().int(10, AYAKA_ENTITY).msg(6, property(1000, 0.0)).0,
    );
    recorder.command(1400, 20286, &m().int(5, 10_024).int(7, AYAKA_ENTITY).0);
    let diluc = m().int(2, DILUC_ENTITY).msg(10, m().int(2, DILUC));
    recorder.command(2000, APPEAR, &m().msg(7, diluc).int(11, 3).0);
    recorder.command(2500, UNION, &hit(DILUC_ENTITY, 200.0, 200.0, 700).0);

    let fight = only(recorder);
    let text = serde_json::to_string(
        &file::File::new(&fight, "test", |guid| {
            (guid == 700_000_001 << 32 | 7).then_some(file::Artifact {
                id: 81544,
                level: 21,
            })
        })
        .unwrap(),
    )
    .unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    let build = &json["builds"][0];
    assert_eq!(build["constellations"], 2);
    assert_eq!(build["talents"]["10024"], 9);
    let weapon = serde_json::json!({"id": 11_509, "level": 90, "ascension": 6, "refinement": 1});
    assert_eq!(build["weapon"], weapon);
    assert_eq!(
        build["artifacts"],
        serde_json::json!([{"id": 81544, "level": 21}])
    );
    let stats: Vec<_> = json["stats"].as_array().unwrap().iter().collect();
    let expected = [
        serde_json::json!({"t": 0, "id": AYAKA, "values": {"1000": 80.0, "2001": 2000.0}}),
        serde_json::json!({"t": 0, "id": DILUC, "values": {"2001": 1500.0}}),
        serde_json::json!({"t": 200, "id": AYAKA, "values": {"2001": 2500.0}}),
        serde_json::json!({"t": 300, "id": AYAKA, "values": {"1000": 0.0}}),
    ];
    assert_eq!(stats, expected.iter().collect::<Vec<_>>());
    let health = serde_json::json!([{"t": 0, "id": AYAKA, "hp": 900.0}, {"t": 200, "id": AYAKA, "hp": 800.0}]);
    assert_eq!(json["health"], health);
    let taken = &json["taken"][0];
    assert_eq!(
        (&taken["by"], &taken["to"]),
        (&"monster".into(), &AYAKA.into())
    );
    assert_eq!(
        (&taken["damage"], &json["taken"][1]),
        (&100.0.into(), &serde_json::Value::Null)
    );
    let swaps = serde_json::json!([{"t": 0, "id": AYAKA}, {"t": 1000, "id": DILUC}]);
    assert_eq!(json["swaps"], swaps);
    assert_eq!(json["presses"][0]["id"], AYAKA);
    assert_eq!(
        (&json["hits"][0]["game"], &json["hits"][1]["game"]),
        (&0.into(), &600.into())
    );
    // A guid has the UID inside.
    for private in [
        700_000_001,
        700_000_001 << 32 | 7,
        AYAKA_ENTITY,
        DILUC_ENTITY,
    ] {
        assert!(!text.contains(&private.to_string()), "{private}");
    }
}

#[test]
fn a_dummy_is_written_and_a_barrel_on_the_way_is_not() {
    let strike = |times: u64| {
        let mut recorder = started();
        let dummy = m().int(2, BARREL).msg(13, m().int(1, 70_500_001));
        recorder.command(500, APPEAR, &m().msg(7, dummy).0);
        for n in 0..times {
            let body = result(AYAKA_ENTITY, BARREL, 40.0, 40.0, n + 1);
            recorder.command(1000 + n as i64 * 100, COMBAT, &body.0);
        }
        file::File::new(&only(recorder), "test", |_| None).map(|f| serde_json::to_value(f).unwrap())
    };
    assert!(strike(4).is_none());
    let json = strike(5).unwrap();
    assert_eq!(json["things"].as_array().unwrap().len(), 5);
    assert_eq!(json["things"][0]["to"], 70_500_001);
    assert_eq!(json["hits"].as_array().unwrap().len(), 0);
}

/// `serial` of an effect on Ayaka: comes with the ability 3 of her own or with a hash, or goes.
fn effect(serial: u64, hash: Option<u64>, goes: bool) -> Msg {
    let mut data = m().int(7, 2);
    if let Some(hash) = hash {
        data = data.msg(5, m().int(2, hash));
    }
    if goes {
        data = data.int(3, 1);
    }
    let head = m().int(5, serial).int(7, 3);
    let entry = m().int(12, AYAKA_ENTITY).int(7, 1).msg(1, head);
    m().msg(12, entry.msg(14, data))
}

#[test]
fn an_effect_is_one_stretch_from_before_the_fight_to_its_end() {
    const EFFECTS: u16 = 6247;
    let mut recorder = started();
    recorder.command(500, EFFECTS, &effect(1, None, false).0);
    recorder.command(1000, UNION, &hit(AYAKA_ENTITY, 300.0, 300.0, 1).0);
    recorder.command(1500, EFFECTS, &effect(1, None, true).0);
    // A field puts it on again and again, each time under a new number.
    for n in 0..4 {
        let at = 2000 + 500 * n as i64;
        recorder.command(at, EFFECTS, &effect(10 + n, Some(77), false).0);
        recorder.command(at + 450, EFFECTS, &effect(10 + n, None, true).0);
    }
    // A step of an attack, and one that stays.
    recorder.command(4500, EFFECTS, &effect(20, Some(78), false).0);
    recorder.command(4600, EFFECTS, &effect(20, None, true).0);
    recorder.command(5000, EFFECTS, &effect(21, Some(79), false).0);
    recorder.command(5100, UNION, &hit(AYAKA_ENTITY, 300.0, 300.0, 2).0);
    assert_eq!((recorder.counts.effects, recorder.counts.nameless), (7, 0));

    let file = file::File::new(&only(recorder), "test", |_| None).unwrap();
    let file = serde_json::to_value(file).unwrap();
    let expected = serde_json::json!([
        {"t": -500, "end": 500, "id": AYAKA, "ability": FROSTFLAKE, "number": 2},
        {"t": 1000, "end": 2950, "id": AYAKA, "ability": 77, "number": 2},
        {"t": 4000, "id": AYAKA, "ability": 79, "number": 2},
    ]);
    assert_eq!(file["effects"], expected);
}
