//! One fight, one file. Without anything that says whose it is: no UID, no names, no
//! numbers of things or entities. Somebody else's character is only an ally.

use std::collections::BTreeMap;
use std::path::Path;
use std::{fs, io};

use serde::Serialize;

use super::profile::PROFILE;
use super::{Fight, Weapon, Who};

pub const SCHEMA: u32 = 2;
/// An effect that is put on again within this time has never gone: a field does it every half a second.
const RENEWED_MS: i64 = 500;
/// Shorter ones are steps of an attack, there are thousands of them and nobody would see one.
const SHORT_MS: i64 = 500;
/// So many hits on one thing are practice on a dummy, fewer is a barrel on the way.
const PRACTICE: usize = 5;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct File {
    schema_version: u32,
    recorder: String,
    game: &'static str,
    /// Of the first hit that is written, milliseconds of the unix time. All other times are from it.
    started_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    scene: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dungeon: Option<u64>,
    missed: u64,
    cut: bool,
    team: Vec<u64>,
    builds: Vec<Build>,
    stats: Vec<Stats>,
    /// Of the team: at the beginning and every change.
    health: Vec<Health>,
    /// On the team: by the hash of the ability and the number of the effect in it.
    effects: Vec<Effect>,
    swaps: Vec<Swap>,
    enemies: Vec<Enemy>,
    hits: Vec<Hit>,
    /// On what is not an enemy: a training dummy, a barrel. `to` is the number of the thing.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    things: Vec<Hit>,
    /// On the team by the enemies. `to` is whose character it is by its number.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    taken: Vec<Hit>,
    presses: Vec<Press>,
    reactions: Vec<Reaction>,
}

#[derive(Serialize)]
struct Left {
    t: i64,
    hp: f32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Enemy {
    id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    level: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_hp: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hp_before: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hp_after: Option<f32>,
    /// Whether it heals, and how much of a hit has reached the health.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    health: Vec<Left>,
    #[serde(skip_serializing_if = "Option::is_none")]
    appeared: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    died: Option<i64>,
}

#[derive(Serialize)]
struct Hit {
    t: i64,
    by: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    /// Which of the enemies.
    to: u64,
    damage: f32,
    #[serde(skip_serializing_if = "is_zero")]
    absorbed: f32,
    #[serde(skip_serializing_if = "is_false")]
    crit: bool,
    element: u64,
    /// By a summon or a projectile.
    #[serde(skip_serializing_if = "is_false")]
    indirect: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ability: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    place: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    caster: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    event: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    amplified: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    added: Option<u64>,
    /// By the clock of the game, from the same hit as `t`.
    #[serde(skip_serializing_if = "Option::is_none")]
    game: Option<i64>,
}

/// What an artifact is, without its guid.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Artifact {
    pub id: u32,
    pub level: u32,
}

#[derive(Serialize)]
struct Build {
    id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    level: Option<u32>,
    constellations: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    weapon: Option<Weapon>,
    talents: BTreeMap<u64, u64>,
    artifacts: Vec<Artifact>,
}

#[derive(Serialize)]
struct Stats {
    t: i64,
    id: u64,
    values: BTreeMap<u64, f32>,
}

#[derive(Serialize)]
struct Health {
    t: i64,
    id: u64,
    hp: f32,
}

/// `t` is before zero when it was there before the fight. No `end`: it was still there after.
#[derive(Serialize)]
struct Effect {
    t: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    end: Option<i64>,
    id: u64,
    ability: u64,
    number: u64,
}

#[derive(Serialize)]
struct Swap {
    t: i64,
    id: u64,
}

#[derive(Serialize)]
struct Press {
    t: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    skill: u64,
}

#[derive(Serialize)]
struct Reaction {
    t: i64,
    by: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    /// Only on the team: whose character it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<u64>,
    reaction: u64,
}

fn is_zero(number: &f32) -> bool {
    *number == 0.0
}

fn is_false(flag: &bool) -> bool {
    !flag
}

/// The same effect on the same one is one stretch, however many times it was put on.
fn stretches(effects: &[super::Effect]) -> Vec<super::Effect> {
    let mut last: BTreeMap<(u64, u64, u64), usize> = BTreeMap::new();
    let mut all: Vec<super::Effect> = Vec::new();
    let mut effects = effects.to_vec();
    effects.sort_by_key(|effect| effect.at);
    for effect in effects {
        let place = last
            .entry((effect.avatar, effect.ability, effect.number))
            .or_insert(all.len());
        match all.get_mut(*place) {
            Some(before) if before.end.is_none_or(|end| effect.at - end <= RENEWED_MS) => {
                // Two at once: until the last of them has gone.
                before.end = before.end.zip(effect.end).map(|(a, b)| a.max(b));
            }
            _ => {
                *place = all.len();
                all.push(effect);
            }
        }
    }
    all.retain(|effect| effect.end.is_none_or(|end| end - effect.at >= SHORT_MS));
    all
}

fn who(who: Who) -> (&'static str, Option<u64>) {
    match who {
        Who::Avatar(id) => ("avatar", Some(id)),
        Who::Monster(id) => ("monster", Some(id)),
        Who::Ally => ("ally", None),
        Who::Thing => ("thing", None),
        Who::Elements => ("elements", None),
        Who::Ground => ("ground", None),
        Who::Team => ("team", None),
        Who::Unknown => ("unknown", None),
    }
}

impl File {
    /// None: nobody has hit an enemy or a dummy.
    pub fn new(
        fight: &Fight,
        recorder: &str,
        artifact: impl Fn(u64) -> Option<Artifact>,
    ) -> Option<Self> {
        let on_thing = |hit: &&super::Hit| hit.to == Who::Thing && hit.thing.is_some();
        let mut practice = BTreeMap::new();
        for hit in fight.hits.iter().filter(on_thing) {
            *practice.entry(hit.thing).or_insert(0) += 1;
        }
        let practice = practice.values().any(|&hits| hits >= PRACTICE);
        let is_written = |hit: &&super::Hit| hit.enemy.is_some() || (practice && on_thing(hit));
        let first = fight.hits.iter().find(is_written)?;
        let started_at = first.at;
        let since = |at: i64| at - started_at;
        let written = |hit: &super::Hit, to: u64| {
            // An enemy that hits itself is how the game writes down a reaction.
            let (by, id) = if hit.itself {
                ("itself", None)
            } else {
                who(hit.from)
            };
            Hit {
                t: since(hit.at),
                by,
                id,
                to,
                damage: hit.damage,
                absorbed: hit.absorbed,
                crit: hit.crit,
                element: hit.element,
                indirect: hit.indirect,
                ability: hit.ability,
                place: hit.place,
                caster: hit.caster.map(|caster| who(caster).0),
                number: hit.number,
                event: hit.event,
                amplified: hit.amplified,
                added: hit.added,
                game: hit.stamp.zip(first.stamp).and_then(|(now, first)| {
                    i64::try_from(i128::from(now) - i128::from(first)).ok()
                }),
            }
        };
        let hits = fight.hits.iter();
        let hits = hits.filter_map(|hit| Some(written(hit, hit.enemy? as u64)));
        let things = fight.hits.iter().filter(on_thing);
        let things = things.filter_map(|hit| Some(written(hit, hit.thing?)));
        let taken = fight.hits.iter().filter_map(|hit| match hit.to {
            Who::Avatar(id) => Some(written(hit, id)),
            _ => None,
        });
        let builds = fight.builds.iter().map(|build| Build {
            id: build.avatar,
            level: build.level,
            constellations: build.constellations,
            weapon: build.weapon.clone(),
            talents: build.talents.iter().copied().collect(),
            artifacts: build
                .artifacts
                .iter()
                .filter_map(|&guid| artifact(guid))
                .collect(),
        });
        let stats = fight.stats.iter().map(|stats| Stats {
            t: since(stats.at),
            id: stats.avatar,
            values: stats.values.clone(),
        });
        let health = fight.health.iter().map(|health| Health {
            t: since(health.at),
            id: health.avatar,
            hp: health.hp,
        });
        let effects = stretches(&fight.effects).into_iter().map(|effect| Effect {
            t: since(effect.at),
            end: effect.end.map(since),
            id: effect.avatar,
            ability: effect.ability,
            number: effect.number,
        });
        let swaps = fight.swaps.iter().map(|swap| Swap {
            t: since(swap.at),
            id: swap.avatar,
        });
        let enemies = fight.enemies.iter().map(|enemy| Enemy {
            id: enemy.monster,
            level: enemy.level,
            max_hp: enemy.max_hp,
            hp_before: enemy.hp_before,
            hp_after: enemy.hp_after,
            health: enemy
                .hp
                .iter()
                .map(|&(at, hp)| Left { t: since(at), hp })
                .collect(),
            appeared: enemy.appeared.map(since),
            died: enemy.died.map(since),
        });
        let presses = fight.presses.iter().map(|press| Press {
            t: since(press.at),
            id: who(press.by).1,
            skill: press.skill,
        });
        let reactions = fight.reactions.iter().map(|reaction| {
            let (by, id) = who(reaction.by);
            Reaction {
                t: since(reaction.at),
                by,
                id,
                to: match reaction.to {
                    Who::Avatar(to) => Some(to),
                    _ => None,
                },
                reaction: reaction.id,
            }
        });
        Some(Self {
            schema_version: SCHEMA,
            recorder: recorder.to_owned(),
            game: &PROFILE.game,
            started_at,
            scene: fight.scene,
            dungeon: fight.dungeon,
            missed: fight.missed,
            cut: fight.cut,
            team: fight.team.clone(),
            builds: builds.collect(),
            stats: stats.collect(),
            health: health.collect(),
            effects: effects.collect(),
            swaps: swaps.collect(),
            enemies: enemies.collect(),
            hits: hits.collect(),
            things: things.collect(),
            taken: taken.collect(),
            presses: presses.collect(),
            reactions: reactions.collect(),
        })
    }

    /// A reader sees the whole file or none. Returns its size.
    pub fn write(&self, folder: &Path) -> io::Result<usize> {
        let json = serde_json::to_vec(self)?;
        let unfinished = folder.join(format!("{}.tmp", self.started_at));
        fs::write(&unfinished, &json)?;
        fs::rename(
            &unfinished,
            folder.join(format!("{}.json", self.started_at)),
        )?;
        Ok(json.len())
    }
}
