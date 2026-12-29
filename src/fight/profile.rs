//! Where in the traffic a fight is. The numbers of commands and fields change with every version of
//! the game, so they are data and not code.
//!
//! Observed, not documented: EugW/irminsul 617e06e and JiveOff/aaru 51a4a0b (both MIT) found the same
//! ones for 7.3 on their own.

use std::sync::LazyLock;

use serde::Deserialize;

macro_rules! groups {
    ($($name:ident { $($field:ident: $type:ty),* $(,)? })*) => {
        $(#[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name { $(pub $field: $type),* })*
    };
}

groups! {
    Profile {
        game: String, scene: Scene, dungeon: Dungeon, union: Union, combat: Combat, hit: Hit, appear: Appear,
        team: Team, entity: Entity, build: Build, ability: Ability, abilities: Abilities, gadget: Gadget,
        properties: Properties, property: Property, cast: Cast, reaction: Reaction,
        effect: Effect,
    }
    Scene { command: u16, id: u32 }
    Dungeon { command: u16, id: u32 }
    Union { command: u16, item: u32, id: u32, body: u32 }
    Combat { command: u16, entry: u32, kind: u32, data: u32, hit: u64 }
    Hit {
        result: u32, attacker: u32, target: u32, damage: u32, crit: u32, element: u32, event: u32,
        sent_damage: u32, absorbed: u32, serial: u32, refused: u64, stamp: u32, ability: u32,
        caster: u32, number: u32, place: u32, amplified: u32, added: u32,
    }
    Appear { command: u16, entity: u32, why: u32, replaces: u64 }
    Team { command: u16, member: u32, entity: u32, on_scene: u32 }
    Entity {
        id: u32, property: u32, level: u32, avatar: u32, avatar_id: u32, monster: u32, monster_id: u32,
        gadget: u32, gadget_id: u32, gadget_owner: u32, abilities: u32, state: u32, ability: u32,
    }
    Build {
        constellations: u32, weapon: u32, weapon_id: u32, weapon_level: u32, weapon_ascension: u32,
        refinement: u32, refinement_value: u32, artifact: u32, artifact_guid: u32, talent: u32,
        talent_id: u32, talent_level: u32,
    }
    Ability { name: u32, hash: u32, number: u32 }
    Abilities { command: u16, entry: u32, entity: u32, data: u32, added: u32 }
    Gadget { command: u16, id: u32, config: u32, owner: u32, ability: u32 }
    Properties { command: u16, entity: u32, property: u32 }
    Property { id: u32, value: u32, hp: u64, max_hp: u64, level: u64 }
    Cast { command: u16, caster: u32, skill: u32 }
    Reaction {
        command: u16, entry: u32, target: u32, data: u32, kind: u32, triggered: u64, trigger: u32,
        id: u32, before: u32, after: u32,
    }
    // In the same command as a reaction.
    Effect {
        changed: u64, head: u32, serial: u32, instance: u32, removed: u32, parent: u32, hash: u32,
        number: u32,
    }
}

pub static PROFILE: LazyLock<Profile> = LazyLock::new(|| {
    serde_json::from_str(include_str!("fields-7.3.json")).expect("fields-7.3.json")
});
