//! genshin-lab: a fight hit by hit, out of what the game tells the server and back.
//!
//! The game itself counts the damage and reports every hit; the server repeats the report with what
//! the enemy really lost. Only facts are kept here, by the numbers of the game: names and sums are for
//! the reader of the file, so a mistake in a name does not spoil what is recorded.
//!
//! The way to read it is from JiveOff/aaru and EugW/irminsul, both MIT.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde::Serialize;

pub mod file;
pub mod journal;
pub mod profile;
pub mod wire;

use profile::PROFILE;
use wire::Message;

/// Without a hit for so long the fight is over.
pub const GAP_MS: i64 = 10_000;
/// A fight begins with the first hit, and what has made that hit was pressed a little before it.
const OPENING_MS: i64 = 5_000;
/// The copies of the server come within a second or two; this is a lot of hits.
const REMEMBERED: usize = 512;
/// A summon of a summon of a summon... and no circles.
const OWNERS: usize = 5;

/// Where the kind of an entity is in its number.
const KIND_BIT: u32 = 27;

type EntityId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Who {
    /// One of the player's own team.
    Avatar(u64),
    /// Somebody else's character: whose is nobody's business.
    Ally,
    Monster(u64),
    /// Known to be neither: a barrel, a core, a tower.
    Thing,
    /// What a scene has itself: the one that deals the reactions, the ground, the team as a whole.
    Elements,
    Ground,
    Team,
    /// The game has not said what it is.
    Unknown,
}

#[derive(Clone, Debug, Serialize)]
pub struct Hit {
    /// Milliseconds of the unix time.
    pub at: i64,
    pub from: Who,
    /// By a summon or a projectile and not by the character itself.
    pub indirect: bool,
    /// The enemy is named as the one who hits itself: what a reaction does.
    pub itself: bool,
    pub to: Who,
    /// Number of the thing: what a barrel or a training dummy is.
    pub thing: Option<u64>,
    /// Which of the same enemies: the first, the second... in this fight. None for the others.
    pub enemy: Option<usize>,
    pub damage: f32,
    /// What the shield of the enemy took.
    pub absorbed: f32,
    pub crit: bool,
    pub element: u64,
    /// Hash of the effect behind the hit and its step.
    pub ability: Option<u64>,
    pub place: Option<u64>,
    /// When there is no hash: whose effect it is and its number there. The scene never says its hashes.
    pub caster: Option<Who>,
    pub number: Option<u64>,
    /// Hash of the animation, for a hit with the weapon itself.
    pub event: Option<u64>,
    /// The reactions that made this very hit bigger, by the numbers of the game.
    pub amplified: Option<u64>,
    pub added: Option<u64>,
    /// The clock of the game, milliseconds from nobody knows when.
    pub stamp: Option<u64>,
    /// The server has repeated it.
    pub confirmed: bool,
    #[serde(skip)]
    key: Key,
}

#[derive(Clone, Debug, Serialize)]
pub struct Press {
    pub at: i64,
    pub by: Who,
    pub skill: u64,
}

/// Who has come to the field.
#[derive(Clone, Debug, Serialize)]
pub struct Swap {
    pub at: i64,
    pub avatar: u64,
}

/// Properties of a character by the numbers of the game: all at the beginning, then what changes.
#[derive(Clone, Debug, Serialize)]
pub struct Stats {
    pub at: i64,
    pub avatar: u64,
    pub values: BTreeMap<u64, f32>,
}

/// How much health one of the team has: at the beginning, then every change. Zero is the death.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Health {
    pub at: i64,
    pub avatar: u64,
    pub hp: f32,
}

/// Something on a character of the team: a buff, a field, a mark. What it does is in the data of the
/// game, by the hash of the ability and the number of the effect in it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Effect {
    pub at: i64,
    /// None: it has outlived the fight.
    pub end: Option<i64>,
    pub avatar: u64,
    pub ability: u64,
    pub number: u64,
    #[serde(skip)]
    key: (EntityId, u64),
}

/// What a character of the team has on.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Build {
    pub avatar: u64,
    pub level: Option<u32>,
    pub constellations: u32,
    pub weapon: Option<Weapon>,
    /// (skill, level)
    pub talents: Vec<(u64, u64)>,
    /// Only to find them in the stash: a guid has the UID inside and never gets to a file.
    #[serde(skip)]
    pub artifacts: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Weapon {
    pub id: u64,
    pub level: u64,
    pub ascension: u64,
    pub refinement: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Reaction {
    pub at: i64,
    pub by: Who,
    pub to: Who,
    pub id: u64,
    pub before: u64,
    pub after: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Enemy {
    pub monster: u64,
    pub level: Option<u32>,
    pub max_hp: Option<f32>,
    /// Before the first hit and by the last word of the server.
    pub hp_before: Option<f32>,
    pub hp_after: Option<f32>,
    /// Every word of the server about it: (when, how much is left).
    pub hp: Vec<(i64, f32)>,
    /// Milliseconds of the unix time. None: it was there before we listened.
    pub appeared: Option<i64>,
    pub died: Option<i64>,
    #[serde(skip)]
    entity: EntityId,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Fight {
    /// How many loading screens there were before: a new wave is in the same room.
    pub room: u32,
    pub scene: Option<u64>,
    pub dungeon: Option<u64>,
    /// Packets that were missed during the fight.
    pub missed: u64,
    /// The recording begins anew before the fight is over.
    pub cut: bool,
    pub team: Vec<u64>,
    pub builds: Vec<Build>,
    pub stats: Vec<Stats>,
    pub health: Vec<Health>,
    /// On the team, in the order they came.
    pub effects: Vec<Effect>,
    /// The first one is who was there at the beginning.
    pub swaps: Vec<Swap>,
    pub enemies: Vec<Enemy>,
    pub hits: Vec<Hit>,
    pub presses: Vec<Press>,
    pub reactions: Vec<Reaction>,
}

/// The same in a hit and in the copy from the server.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Key {
    attacker: EntityId,
    target: EntityId,
    stamp: Option<u64>,
    serial: Option<u64>,
    damage: u32,
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Avatar(u64),
    Monster(u64),
    Gadget {
        owner: Option<EntityId>,
        thing: Option<u64>,
    },
}

#[derive(Clone, Debug)]
struct Entity {
    kind: Kind,
    level: Option<u32>,
    hp: Option<f32>,
    max_hp: Option<f32>,
    appeared: Option<i64>,
    /// Only of characters.
    stats: BTreeMap<u64, f32>,
    build: Option<Build>,
}

/// How often things happened, to see how well the reading works.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Counts {
    pub confirmed: u32,
    /// The server counted differently.
    pub corrected: u32,
    pub refused: u32,
    /// Bundles and fights that are not readable: compressed, or the numbers of the fields are old.
    pub unreadable: u32,
    /// Effects on the team, and those of them that the game has not told the ability of.
    pub effects: u32,
    pub nameless: u32,
}

#[derive(Default)]
pub struct Recorder {
    entities: HashMap<EntityId, Entity>,
    team: Vec<EntityId>,
    own: HashSet<EntityId>,
    on_field: Option<EntityId>,
    /// (who, number of the effect on them) -> hash
    abilities: HashMap<(EntityId, u64), u64>,
    /// What effect made a projectile or a summon.
    made_by: HashMap<EntityId, u64>,
    /// What is on the team now, by whom it is on and its serial number there.
    effects: BTreeMap<(EntityId, u64), Effect>,
    room: u32,
    scene: Option<u64>,
    /// The dungeon that is being entered, and the one where we are.
    entering: Option<u64>,
    dungeon: Option<u64>,
    fight: Option<Fight>,
    /// Pressed while there was no fight.
    opening: VecDeque<Press>,
    done: VecDeque<Fight>,
    pub counts: Counts,
}

impl Recorder {
    pub fn knows_team(&self) -> bool {
        !self.team.is_empty()
    }

    /// The game has closed or a new login begins: its numbers of entities mean nothing any more.
    pub fn reset(&mut self) {
        self.cut();
        *self = Self {
            done: std::mem::take(&mut self.done),
            counts: self.counts,
            room: self.room + 1,
            ..Self::default()
        };
    }

    /// Fights that are over, the oldest first.
    pub fn take(&mut self) -> impl Iterator<Item = Fight> + use<> {
        std::mem::take(&mut self.done).into_iter()
    }

    pub fn tick(&mut self, at: i64) {
        let last = self.fight.as_ref().and_then(|f| f.hits.last());
        if last.is_some_and(|hit| at - hit.at > GAP_MS) {
            self.finish();
        }
    }

    /// Nothing more is coming, and it is not the game that has ended the fight.
    pub fn cut(&mut self) {
        if let Some(fight) = &mut self.fight {
            fight.cut = true;
        }
        self.finish();
    }

    pub fn missed(&mut self, packets: u64) {
        if let Some(fight) = &mut self.fight {
            fight.missed += packets;
        }
    }

    pub fn finish(&mut self) {
        self.done.extend(self.fight.take());
    }

    /// A command of either side, without its header.
    pub fn command(&mut self, at: i64, command: u16, body: &[u8]) {
        self.tick(at);
        let p = &*PROFILE;
        let known = [
            p.scene.command,
            p.dungeon.command,
            p.union.command,
            p.combat.command,
            p.appear.command,
            p.team.command,
            p.abilities.command,
            p.gadget.command,
            p.properties.command,
            p.cast.command,
            p.reaction.command,
        ];
        if !known.contains(&command) {
            return;
        }
        let Some(m) = Message::new(body) else {
            self.counts.unreadable += 1;
            return;
        };
        match command {
            c if c == p.union.command => {
                for item in m.messages(p.union.item) {
                    let inner = item.int(p.union.id).and_then(|id| u16::try_from(id).ok());
                    if let (Some(inner), Some(body)) = (inner, item.message(p.union.body))
                        && inner != p.union.command
                    {
                        self.read(at, inner, body);
                    }
                }
            }
            _ => self.read(at, command, m),
        }
    }

    fn read(&mut self, at: i64, command: u16, m: Message) {
        let p = &*PROFILE;
        match command {
            c if c == p.combat.command => {
                for entry in m.messages(p.combat.entry) {
                    if entry.int(p.combat.kind) == Some(p.combat.hit)
                        && let Some(data) = entry.message(p.combat.data)
                        && let Some(result) = data.message(p.hit.result)
                    {
                        self.hit(at, result);
                    }
                }
            }
            // A loading screen: another room, or the same one again.
            c if c == p.scene.command => {
                self.finish();
                self.opening.clear();
                self.room += 1;
                self.scene = m.int(p.scene.id);
                self.dungeon = self.entering.take();
            }
            // Just before the loading screen.
            c if c == p.dungeon.command => self.entering = m.int(p.dungeon.id),
            c if c == p.appear.command => {
                for entity in m.messages(p.appear.entity) {
                    let id = self.entity(entity);
                    if let Some(entity) = id.and_then(|id| self.entities.get_mut(&id)) {
                        entity.appeared = Some(at);
                    }
                    if m.int(p.appear.why) == Some(p.appear.replaces) {
                        self.swap(at, id);
                    }
                }
            }
            c if c == p.team.command => {
                let members = m.messages(p.team.member);
                let mut on_field = None;
                let team: Vec<_> = members
                    .filter_map(|m| {
                        let id = self.entity(m.message(p.team.entity)?)?;
                        if m.int(p.team.on_scene) == Some(1) {
                            on_field = Some(id);
                        }
                        Some(id)
                    })
                    .collect();
                if !team.is_empty() {
                    self.own.extend(&team);
                    self.effects.retain(|(on, _), _| team.contains(on));
                    self.team = team;
                    self.swap(at, on_field);
                }
            }
            c if c == p.abilities.command => {
                for entry in m.messages(p.abilities.entry) {
                    let added = entry
                        .message(p.abilities.data)
                        .and_then(|d| d.message(p.abilities.added));
                    if let (Some(id), Some(added)) = (entry.int(p.abilities.entity), added) {
                        self.ability(id, added);
                    }
                }
            }
            c if c == p.gadget.command => {
                let Some(id) = m.int(p.gadget.id) else { return };
                let owner = m.int(p.gadget.owner);
                let ability = m
                    .message(p.gadget.ability)
                    .and_then(|name| name.int(p.ability.hash))
                    .or_else(|| self.made_by.get(&owner?).copied());
                if let Some(ability) = ability {
                    self.made_by.insert(id, ability);
                }
                let thing = m.int(p.gadget.config);
                self.entities
                    .insert(id, Entity::new(Kind::Gadget { owner, thing }));
            }
            c if c == p.properties.command => {
                let Some(id) = m.int(p.properties.entity) else {
                    return;
                };
                let Some(entity) = self.entities.get_mut(&id) else {
                    return;
                };
                let before = entity.hp;
                let changed = entity.properties(m, p.properties.property);
                if let Kind::Avatar(avatar) = entity.kind {
                    if let Some(fight) = &mut self.fight
                        && self.own.contains(&id)
                        && let Some(hp) = entity.hp.filter(|_| entity.hp != before)
                    {
                        fight.health.push(Health { at, avatar, hp });
                    }
                    if let Some(fight) = &mut self.fight
                        && self.own.contains(&id)
                        && !changed.is_empty()
                    {
                        fight.stats.push(Stats {
                            at,
                            avatar,
                            values: changed,
                        });
                    }
                    return;
                }
                let enemies = self.fight.iter_mut().flat_map(|f| &mut f.enemies);
                // The dead stay dead: a boss may come back under the same number.
                for enemy in enemies.filter(|e| e.entity == id && e.hp_after != Some(0.0)) {
                    if let Some(hp) = entity.hp.filter(|_| enemy.hp_after != entity.hp) {
                        enemy.hp.push((at, hp));
                    }
                    enemy.hp_after = entity.hp;
                    if entity.hp == Some(0.0) {
                        enemy.died = Some(at);
                    }
                }
            }
            c if c == p.cast.command => {
                let by = m
                    .int(p.cast.caster)
                    .map_or(Who::Unknown, |id| self.who(id).0);
                let Some(skill) = m.int(p.cast.skill) else {
                    return;
                };
                let press = Press { at, by, skill };
                match &mut self.fight {
                    Some(fight) => fight.presses.push(press),
                    None => {
                        self.opening.retain(|p| at - p.at <= OPENING_MS);
                        self.opening.push_back(press);
                    }
                }
            }
            c if c == p.reaction.command => {
                for entry in m.messages(p.reaction.entry) {
                    match entry.int(p.reaction.kind) {
                        Some(kind) if kind == p.reaction.triggered => self.reaction(at, entry),
                        Some(kind) if kind == p.effect.changed => self.effect(at, entry),
                        _ => (),
                    }
                }
            }
            _ => (),
        }
    }

    fn swap(&mut self, at: i64, id: Option<EntityId>) {
        let Some(id) = id.filter(|id| self.own.contains(id) && self.on_field != Some(*id)) else {
            return;
        };
        self.on_field = Some(id);
        if let (Some(fight), Some(avatar)) = (&mut self.fight, self.entities[&id].avatar()) {
            fight.swaps.push(Swap { at, avatar });
        }
    }

    fn reaction(&mut self, at: i64, entry: Message) {
        let p = &PROFILE.reaction;
        let Some(data) = entry.message(p.data) else {
            return;
        };
        let (Some(by), Some(to), Some(id)) =
            (data.int(p.trigger), entry.int(p.target), data.int(p.id))
        else {
            return;
        };
        let reaction = Reaction {
            at,
            by: self.who(by).0,
            to: self.who(to).0,
            id,
            before: data.int(p.before).unwrap_or_default(),
            after: data.int(p.after).unwrap_or_default(),
        };
        if let Some(fight) = &mut self.fight {
            fight.reactions.push(reaction);
        }
    }

    /// Something has come upon one of the team or has gone.
    fn effect(&mut self, at: i64, entry: Message) {
        let p = &PROFILE.effect;
        let (Some(on), Some(head)) = (entry.int(PROFILE.reaction.target), entry.message(p.head))
        else {
            return;
        };
        let avatar = self.entities.get(&on).and_then(Entity::avatar);
        let (Some(avatar), Some(serial)) = (
            avatar.filter(|_| self.own.contains(&on)),
            head.int(p.serial),
        ) else {
            return;
        };
        let key = (on, serial);
        let data = entry.message(PROFILE.reaction.data);
        // The number has been given to another one: the old one is no more, whatever the game says.
        self.effects.remove(&key);
        if let Some(fight) = &mut self.fight {
            let known = fight.effects.iter_mut().rfind(|effect| effect.key == key);
            if let Some(effect) = known.filter(|effect| effect.end.is_none()) {
                effect.end = Some(at);
            }
        }
        if data.and_then(|d| d.int(p.removed)) == Some(1) {
            return;
        }
        self.counts.effects += 1;
        // The hash comes when the ability is of somebody else; otherwise it is one of their own.
        let ability = data
            .and_then(|d| d.message(p.parent)?.int(p.hash))
            .or_else(|| self.abilities.get(&(on, head.int(p.instance)?)).copied());
        let Some(ability) = ability else {
            self.counts.nameless += 1;
            return;
        };
        let effect = Effect {
            at,
            end: None,
            avatar,
            ability,
            // The first one is a zero, and a zero is left out.
            number: data.and_then(|d| d.int(p.number)).unwrap_or_default(),
            key,
        };
        if let Some(fight) = &mut self.fight {
            fight.effects.push(effect.clone());
        }
        self.effects.insert(key, effect);
    }

    fn ability(&mut self, who: EntityId, ability: Message) {
        let p = &PROFILE.ability;
        let hash = ability.message(p.name).and_then(|name| name.int(p.hash));
        if let (Some(hash), Some(number)) = (hash, ability.int(p.number)) {
            self.abilities.insert((who, number), hash);
        }
    }

    fn entity(&mut self, m: Message) -> Option<EntityId> {
        let p = &PROFILE.entity;
        let id = m.int(p.id)?;
        let state = m.message(p.abilities).and_then(|a| a.message(p.state));
        for ability in state.iter().flat_map(|s| s.messages(p.ability)) {
            self.ability(id, ability);
        }
        let kind = if let Some(avatar) = m.message(p.avatar) {
            Kind::Avatar(avatar.int(p.avatar_id)?)
        } else if let Some(monster) = m.message(p.monster) {
            Kind::Monster(monster.int(p.monster_id)?)
        } else {
            let gadget = m.message(p.gadget)?;
            Kind::Gadget {
                owner: gadget.int(p.gadget_owner),
                thing: gadget.int(p.gadget_id),
            }
        };
        let mut entity = Entity::new(kind);
        entity.properties(m, p.property);
        entity.level = level(m);
        if let (Kind::Avatar(avatar), Some(m)) = (kind, m.message(p.avatar)) {
            entity.build = Some(build(avatar, entity.level, m));
        }
        // Between two scenes the numbers may be sent in part.
        if let Some(known) = self.entities.get(&id).filter(|e| e.avatar().is_some()) {
            for (&property, &value) in &known.stats {
                entity.stats.entry(property).or_insert(value);
            }
        }
        self.entities.insert(id, entity);
        Some(id)
    }

    /// From a summon to its owner. Also: is it not the owner itself?
    fn who(&self, entity: EntityId) -> (Who, bool) {
        let mut id = entity;
        for _ in 0..OWNERS {
            let who = match self.entities.get(&id).map(|e| e.kind) {
                Some(Kind::Avatar(avatar)) if self.own.contains(&id) => Who::Avatar(avatar),
                Some(Kind::Avatar(_)) => Who::Ally,
                Some(Kind::Monster(monster)) => Who::Monster(monster),
                Some(Kind::Gadget {
                    owner: Some(owner), ..
                }) => {
                    id = owner;
                    continue;
                }
                Some(Kind::Gadget { owner: None, .. }) => Who::Thing,
                // Nobody announces these: only the kind inside the number tells them.
                None => match (id >> KIND_BIT) & 0xf {
                    3 => Who::Elements,
                    9 => Who::Team,
                    11 => Who::Ground,
                    _ => Who::Unknown,
                },
            };
            return (who, id != entity);
        }
        (Who::Unknown, false)
    }

    fn team(&self) -> Vec<u64> {
        let kinds = self.team.iter().filter_map(|id| self.entities.get(id));
        kinds.filter_map(Entity::avatar).collect()
    }

    fn hit(&mut self, at: i64, m: Message) {
        let p = &PROFILE.hit;
        let (Some(attacker), Some(target)) = (m.int(p.attacker), m.int(p.target)) else {
            return;
        };
        let amount = |field| m.float(field).unwrap_or_default().max(0.0);
        let (damage, absorbed) = (amount(p.damage), amount(p.absorbed));
        let key = Key {
            attacker,
            target,
            stamp: m.int(p.stamp),
            serial: m.int(p.serial),
            damage: m.float(p.sent_damage).unwrap_or(damage).to_bits(),
        };
        if self.repeated(key, damage, absorbed) || (damage == 0.0 && absorbed == 0.0) {
            return;
        }
        let (to, _) = match self.entities.get(&target).map(|e| e.kind) {
            // Of a thing itself, whoever has made it: hits on barrels and cores are not on people.
            Some(Kind::Gadget { .. }) => (Who::Thing, false),
            _ => self.who(target),
        };
        // A reaction names the enemy as the one who hits; the trigger comes in another message.
        let (from, indirect) = if attacker == target {
            (Who::Unknown, false)
        } else {
            self.who(attacker)
        };
        let ability = m.message(p.ability);
        let caster = ability.and_then(|a| a.int(p.caster));
        let hash = ability
            .and_then(|a| self.abilities.get(&(caster?, a.int(p.number)?)))
            .or_else(|| self.made_by.get(&attacker))
            .or_else(|| self.made_by.get(&caster?));
        let mut hit = Hit {
            at,
            from,
            indirect,
            itself: attacker == target,
            to,
            thing: match self.entities.get(&target).map(|e| e.kind) {
                Some(Kind::Gadget { thing, .. }) => thing,
                _ => None,
            },
            enemy: None,
            damage,
            absorbed,
            crit: m.int(p.crit) == Some(1),
            element: m.int(p.element).unwrap_or_default(),
            ability: hash.copied(),
            place: ability.and_then(|a| a.int(p.place)),
            caster: caster.filter(|_| hash.is_none()).map(|c| self.who(c).0),
            number: ability
                .and_then(|a| a.int(p.number))
                .filter(|_| hash.is_none()),
            event: m.int(p.event),
            amplified: m.int(p.amplified).filter(|id| *id != 0),
            added: m.int(p.added).filter(|id| *id != 0),
            stamp: key.stamp,
            confirmed: false,
            key,
        };
        let team = self.team();
        let (room, scene, dungeon) = (self.room, self.scene, self.dungeon);
        let opening = &mut self.opening;
        let fight = self.fight.get_or_insert_with(|| Fight {
            room,
            scene,
            dungeon,
            presses: opening
                .drain(..)
                .filter(|p| at - p.at <= OPENING_MS)
                .collect(),
            ..Fight::default()
        });
        if fight.team.is_empty() {
            fight.team = team;
            fight.effects.extend(self.effects.values().cloned());
            for (id, entity) in self
                .team
                .iter()
                .filter_map(|id| Some((id, self.entities.get(id)?)))
            {
                let Some(avatar) = entity.avatar() else {
                    continue;
                };
                fight.builds.extend(entity.build.clone());
                fight.stats.push(Stats {
                    at,
                    avatar,
                    values: entity.stats.clone(),
                });
                if let Some(hp) = entity.hp {
                    fight.health.push(Health { at, avatar, hp });
                }
                if self.on_field == Some(*id) {
                    fight.swaps.push(Swap { at, avatar });
                }
            }
        }
        if let Who::Monster(monster) = to {
            let known = fight.enemies.iter().rposition(|e| {
                // The same number after the death is the next one.
                e.entity == target && e.monster == monster && e.hp_after != Some(0.0)
            });
            hit.enemy = Some(known.unwrap_or_else(|| {
                let entity = &self.entities[&target];
                fight.enemies.push(Enemy {
                    monster,
                    level: entity.level,
                    max_hp: entity.max_hp,
                    hp_before: entity.hp,
                    hp_after: entity.hp,
                    hp: Vec::new(),
                    appeared: entity.appeared,
                    died: None,
                    entity: target,
                });
                fight.enemies.len() - 1
            }));
        }
        fight.hits.push(hit);
    }

    /// Is it the server's copy of a hit that we have? Then its numbers are the right ones.
    fn repeated(&mut self, key: Key, damage: f32, absorbed: f32) -> bool {
        let refused = key.serial == Some(PROFILE.hit.refused);
        let hits = match &mut self.fight {
            Some(fight) => &mut fight.hits,
            None => return refused,
        };
        let recent = hits.len().saturating_sub(REMEMBERED);
        let place = hits[recent..].iter().rposition(|hit| {
            let serial = if refused { hit.key.serial } else { key.serial };
            hit.key == Key { serial, ..key }
        });
        let Some(place) = place.map(|place| recent + place) else {
            return refused;
        };
        if refused {
            // On an enemy that is dead already.
            hits.remove(place);
            self.counts.refused += 1;
            return true;
        }
        let hit = &mut hits[place];
        self.counts.confirmed += u32::from(!hit.confirmed);
        hit.confirmed = true;
        for (ours, theirs) in [(&mut hit.damage, damage), (&mut hit.absorbed, absorbed)] {
            if theirs > 0.0 && theirs != *ours {
                *ours = theirs;
                self.counts.corrected += 1;
            }
        }
        true
    }
}

impl Entity {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            level: None,
            hp: None,
            max_hp: None,
            appeared: None,
            stats: BTreeMap::new(),
            build: None,
        }
    }

    fn avatar(&self) -> Option<u64> {
        match self.kind {
            Kind::Avatar(avatar) => Some(avatar),
            _ => None,
        }
    }

    /// Returns what is new of a character, without the health: it is told apart. The energy is
    /// here: a burst that is not ready is not a mistake.
    fn properties(&mut self, m: Message, field: u32) -> BTreeMap<u64, f32> {
        let mut changed = BTreeMap::new();
        let p = &PROFILE.property;
        for property in m.messages(field) {
            // A zero is left out.
            let value = property.float(p.value).unwrap_or_default();
            match property.int(p.id) {
                Some(id) if id == p.hp => self.hp = Some(value),
                Some(id) => {
                    if id == p.max_hp {
                        self.max_hp = Some(value);
                    }
                    if self.avatar().is_some() && self.stats.insert(id, value) != Some(value) {
                        changed.insert(id, value);
                    }
                }
                None => (),
            }
        }
        changed
    }
}

fn build(avatar: u64, level: Option<u32>, m: Message) -> Build {
    let p = &PROFILE.build;
    let weapon = m.message(p.weapon).and_then(|w| {
        let refinement = w.messages(p.refinement).next();
        Some(Weapon {
            id: w.int(p.weapon_id)?,
            level: w.int(p.weapon_level).unwrap_or(1),
            ascension: w.int(p.weapon_ascension).unwrap_or(0),
            // The game counts from zero and leaves the zero out.
            refinement: 1 + refinement
                .and_then(|r| r.int(p.refinement_value))
                .unwrap_or(0),
        })
    });
    let talents = m
        .messages(p.talent)
        .filter_map(|t| Some((t.int(p.talent_id)?, t.int(p.talent_level)?)));
    Build {
        avatar,
        level,
        constellations: u32::try_from(m.ints(p.constellations).count()).unwrap_or_default(),
        weapon,
        talents: talents.collect(),
        artifacts: m
            .messages(p.artifact)
            .filter_map(|a| a.int(p.artifact_guid))
            .collect(),
    }
}

fn level(entity: Message) -> Option<u32> {
    let p = &PROFILE.property;
    let mut properties = entity.messages(PROFILE.entity.level);
    let level = properties.find(|property| property.int(p.id) == Some(p.level))?;
    u32::try_from(level.message(p.value)?.int(p.value)?).ok()
}

#[cfg(test)]
pub mod tests;
