//! genshin-lab: changes of the stash while the game runs.
//!
//! The login brings the whole stash (a snapshot); after it the server sends small packets about what
//! has changed. Their numbers and field numbers are shuffled in every game version, so nothing here
//! relies on them: a packet is recognised by what is inside. Guids are unique 64-bit numbers we know
//! from the snapshot, ids must exist in the game data, and both have to agree with each other.
//! What is not certain is left alone: the next login brings a fresh snapshot anyway.
//!
//! Only packets from the server are read: a request may still be refused.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use anime_game_data::ArtifactSlot;
use auto_artifactarium::GameCommand;
use auto_artifactarium::r#gen::protos::{AvatarInfo, Item};

use crate::player_data::PlayerData;

const PROP_ASCENSION: u32 = 1002;
const PROP_LEVEL: u32 = 4001;
const WEAPON_SLOT: u64 = 6;
/// A list of items that look deleted is believed only if none of them is heard of around that time. Once
/// the command is known to delete, only what comes after the list counts.
const DELETE_DOUBT: Duration = Duration::from_secs(3);
const MAX_LOGGED_SHAPES: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

fn varint(data: &mut &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = data.split_first()?;
        *data = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

fn take<'a>(data: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    let (head, rest) = data.split_at_checked(len)?;
    *data = rest;
    Some(head)
}

/// Any protobuf message without its schema; None if it is not one.
pub fn fields(mut data: &[u8]) -> Option<Vec<(u32, Value<'_>)>> {
    let mut result = Vec::new();
    while !data.is_empty() {
        let key = varint(&mut data)?;
        let number = u32::try_from(key >> 3).ok().filter(|&n| n != 0)?;
        let value = match key & 7 {
            0 => Value::Varint(varint(&mut data)?),
            1 => take(&mut data, 8).map(|_| Value::Fixed)?,
            2 => {
                let len = usize::try_from(varint(&mut data)?).ok()?;
                Value::Bytes(take(&mut data, len)?)
            }
            5 => take(&mut data, 4).map(|_| Value::Fixed)?,
            _ => return None,
        };
        result.push((number, value));
    }
    Some(result)
}

fn packed(mut data: &[u8]) -> Option<Vec<u64>> {
    let mut result = Vec::new();
    while !data.is_empty() {
        result.push(varint(&mut data)?);
    }
    (!result.is_empty()).then_some(result)
}

fn message(data: &[u8]) -> GameCommand {
    GameCommand {
        command_id: 0,
        header_len: 0,
        data_len: data.len() as u32,
        proto_data: data.to_vec(),
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Outcome {
    /// Not about the stash, or not certain.
    #[default]
    Nothing,
    /// The state is updated, but nobody waits for it (materials, fodder): it goes along with the next export.
    Quiet,
    Changed,
}

impl Outcome {
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Changed, _) | (_, Self::Changed) => Self::Changed,
            (Self::Quiet, _) | (_, Self::Quiet) => Self::Quiet,
            _ => Self::Nothing,
        }
    }
}

struct Deletion {
    command_id: u16,
    guids: Vec<u64>,
    at: Instant,
    /// One of the items was mentioned just before the list: locked in front of it, or used up right after.
    doubtful: bool,
    /// One of the items was mentioned after the list: it is alive.
    alive: bool,
}

/// Where the «put on» packet of this game version keeps the avatar and the slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct EquipShape {
    command_id: u16,
    avatar: u32,
    slot: u32,
}

#[derive(Default)]
pub struct Live {
    deletions: Vec<Deletion>,
    /// When an item was last mentioned with its contents or put on.
    seen: HashMap<u64, Instant>,
    /// Commands that listed items which turned out to be alive.
    not_deletions: HashSet<u16>,
    /// Commands whose lists nobody has contradicted.
    sure_deletions: HashSet<u16>,
    equip_shape: Option<EquipShape>,
    logged: HashSet<(u16, String)>,
    /// Built from the state when first needed, dropped when the state changes.
    known: Option<Known>,
    before_login: Option<Snapshot>,
}

impl Live {
    /// A new login: a snapshot is coming, what was in doubt does not matter any more. What the commands
    /// were neither: a mistake would last for days, and an update of the game changes their numbers.
    pub fn on_login(&mut self, data: &PlayerData) {
        self.deletions.clear();
        self.seen.clear();
        self.not_deletions.clear();
        self.sure_deletions.clear();
        self.known = None;
        self.before_login = Some(Snapshot::of(data)).filter(|s| !s.characters.is_empty());
    }

    /// The snapshot of the new login is here: how well did we follow the game before it? Changes made
    /// elsewhere in between (a phone) count too. Returns the UID of the account.
    pub fn on_snapshot(&mut self, data: &PlayerData) -> Option<u64> {
        self.known = None;
        if let Some(before) = self.before_login.take() {
            let wrong = before.differences(&Snapshot::of(data));
            tracing::info!("live: differences from the new login: {wrong:?}");
        }
        let account = Known::new(data).account;
        tracing::info!(
            "live: following {} characters and {} items{}",
            data.characters.len(),
            data.items.len(),
            if account.is_some() {
                ""
            } else {
                ": impossible, guids have no common account"
            }
        );
        account
    }

    pub fn on_command(
        &mut self,
        data: &mut PlayerData,
        command: &GameCommand,
        now: Instant,
    ) -> Outcome {
        let known = self.known.take().unwrap_or_else(|| Known::new(data));
        let outcome = self.recognise(data, &known, command, now);
        if outcome == Outcome::Nothing {
            self.known = Some(known);
        }
        outcome
    }

    fn recognise(
        &mut self,
        data: &mut PlayerData,
        known: &Known,
        command: &GameCommand,
        now: Instant,
    ) -> Outcome {
        // The packet starts with its own header, a separate message.
        let Some(body) = command.proto_data.get(usize::from(command.header_len)..) else {
            return Outcome::Nothing;
        };
        let Some(fields) = fields(body) else {
            return Outcome::Nothing;
        };
        if known.account.is_none() {
            return Outcome::Nothing;
        }

        let items = known.items(data, &fields);
        if !items.is_empty() {
            let mut outcome = Outcome::Quiet;
            for item in items {
                self.mention(item.guid, now);
                outcome = outcome.and(data.upsert_item(item));
            }
            return outcome;
        }
        let avatars = known.avatars(data, &fields);
        if !avatars.is_empty() {
            for avatar in avatars {
                tracing::info!("live: a character has come or changed");
                data.upsert_avatar(avatar);
            }
            return Outcome::Changed;
        }
        if let Some(outcome) = self.equip(data, known, command.command_id, &fields, now) {
            return outcome;
        }
        if let Some(outcome) = known.avatar_change(data, &fields) {
            return outcome;
        }
        if let Some(guids) = known.deleted(&fields)
            && !self.not_deletions.contains(&command.command_id)
        {
            let doubtful = guids.iter().any(|guid| {
                let seen = self.seen.get(guid);
                seen.is_some_and(|&at| now.duration_since(at) <= DELETE_DOUBT)
            });
            self.deletions.push(Deletion {
                command_id: command.command_id,
                guids,
                at: now,
                doubtful,
                alive: false,
            });
            return Outcome::Nothing;
        }
        self.log_shape(known, command.command_id, &fields);
        Outcome::Nothing
    }

    fn mention(&mut self, guid: u64, now: Instant) {
        self.seen.insert(guid, now);
        for deletion in &mut self.deletions {
            deletion.alive |= deletion.guids.contains(&guid);
        }
    }

    /// Does a message name our items or characters?
    pub fn is_ours(&mut self, data: &PlayerData, message: &[u8]) -> bool {
        let known = self.known.get_or_insert_with(|| Known::new(data));
        known.account.is_some() && fields(message).is_some_and(|f| known.shape(&f).is_some())
    }

    /// No deletion is in doubt: an action that eats items is known to its end.
    pub fn settled(&self) -> bool {
        self.deletions.is_empty()
    }

    /// Once a second: deletions nobody has contradicted.
    pub fn tick(&mut self, data: &mut PlayerData, now: Instant) -> Outcome {
        let mut outcome = Outcome::Nothing;
        let (due, waiting) = std::mem::take(&mut self.deletions)
            .into_iter()
            .partition(|d| now.duration_since(d.at) >= DELETE_DOUBT);
        self.deletions = waiting;
        for deletion in due {
            let id = deletion.command_id;
            let sure = self.sure_deletions.contains(&id);
            if deletion.alive && !sure {
                if self.not_deletions.insert(id) {
                    tracing::info!("live: command {id} lists items but does not delete them");
                }
            } else if deletion.alive || self.not_deletions.contains(&id) {
                // This list is not believed, the next one of the command may be.
            } else if deletion.doubtful && !sure {
                tracing::info!("live: command {id} lists items that have just changed, skipped");
            } else {
                self.sure_deletions.insert(id);
                outcome = outcome.and(data.delete_items(&deletion.guids));
            }
        }
        if outcome != Outcome::Nothing {
            self.known = None;
        }
        self.seen
            .retain(|_, at| now.duration_since(*at) < DELETE_DOUBT * 4);
        outcome
    }

    /// `{avatar guid, slot, item id, item guid, ...}`: put on. Without the item: taken off, but
    /// such a packet looks like many others, so it is believed only after a «put on» of the same
    /// command has shown where the avatar and the slot are.
    fn equip(
        &mut self,
        data: &mut PlayerData,
        known: &Known,
        command_id: u16,
        fields: &[(u32, Value)],
        now: Instant,
    ) -> Option<Outcome> {
        let numbers = varints(fields);
        let (avatar_field, avatar) = known.only_avatar(&numbers)?;
        let worn: Vec<_> = numbers
            .iter()
            .filter_map(|(_, value)| known.equips.get(value).map(|equip| (*value, *equip)))
            .collect();
        match worn[..] {
            [(guid, equip)] if numbers.iter().any(|(_, v)| *v == u64::from(equip.item_id)) => {
                let slots: Vec<u32> = numbers
                    .iter()
                    .filter(|(_, value)| *value == equip.slot)
                    .map(|(number, _)| *number)
                    .collect();
                if let [slot] = slots[..] {
                    self.equip_shape = Some(EquipShape {
                        command_id,
                        avatar: avatar_field,
                        slot,
                    });
                }
                self.mention(guid, now);
                Some(data.wear(avatar, guid, equip.slot))
            }
            [] => {
                let shape = self
                    .equip_shape
                    .filter(|s| s.command_id == command_id && s.avatar == avatar_field)?;
                let slot = numbers.iter().find(|(number, _)| *number == shape.slot)?.1;
                // A weapon can only be exchanged.
                (1..WEAPON_SLOT)
                    .contains(&slot)
                    .then(|| data.take_off(avatar, slot))
            }
            _ => None,
        }
    }

    /// Packets about our characters or items that nobody understood: only their structure, never
    /// their values. This is how we learn what a new game version sends.
    fn log_shape(&mut self, known: &Known, command_id: u16, fields: &[(u32, Value)]) {
        if self.logged.len() >= MAX_LOGGED_SHAPES {
            return;
        }
        if let Some(shape) = known.shape(fields)
            && self.logged.insert((command_id, shape.clone()))
        {
            tracing::info!("live: not understood: command {command_id} {{{shape}}}");
        }
    }
}

fn varints(fields: &[(u32, Value)]) -> Vec<(u32, u64)> {
    fields
        .iter()
        .filter_map(|(number, value)| match value {
            Value::Varint(value) => Some((*number, *value)),
            _ => None,
        })
        .collect()
}

#[derive(Clone, Copy)]
struct Equip {
    item_id: u32,
    slot: u64,
}

/// What we know from the snapshot, for looking numbers up.
struct Known {
    /// The high half of every guid of this account: its UID.
    account: Option<u64>,
    /// guid -> avatar id
    avatars: HashMap<u64, u32>,
    equips: HashMap<u64, Equip>,
    items: HashSet<u64>,
}

impl Known {
    fn new(data: &PlayerData) -> Self {
        let mut accounts = data.characters.iter().map(|avatar| avatar.guid >> 32);
        let account = accounts
            .next()
            .filter(|&first| first != 0 && accounts.all(|other| other == first))
            .filter(|_| !data.items.is_empty());
        Self {
            account,
            avatars: data
                .characters
                .iter()
                .map(|a| (a.guid, a.avatar_id))
                .collect(),
            equips: data
                .items
                .iter()
                .filter_map(|item| {
                    let slot = data.slot(item)?;
                    let item_id = item.item_id;
                    Some((item.guid, Equip { item_id, slot }))
                })
                .collect(),
            items: data.items.iter().map(|item| item.guid).collect(),
        }
    }

    fn ours(&self, guid: u64) -> bool {
        self.account == Some(guid >> 32)
    }

    /// Items and characters both start with `1: id, 2: guid`. Cheap: most packets end here.
    fn has_our_guid(&self, bytes: &[u8]) -> Option<()> {
        fields(bytes)?
            .iter()
            .any(|(number, value)| {
                *number == 2 && matches!(value, Value::Varint(guid) if self.ours(*guid))
            })
            .then_some(())
    }

    /// Every entry of a repeated field has to be an item of ours, or it is some other field.
    fn items(&self, data: &PlayerData, fields: &[(u32, Value)]) -> Vec<Item> {
        repeated(fields, |bytes| {
            self.has_our_guid(bytes)?;
            let item = message(bytes).parse_proto::<Item>().ok()?;
            (self.ours(item.guid) && data.is_plausible(&item)).then_some(item)
        })
    }

    fn avatars(&self, data: &PlayerData, fields: &[(u32, Value)]) -> Vec<AvatarInfo> {
        repeated(fields, |bytes| {
            self.has_our_guid(bytes)?;
            let avatar = message(bytes).parse_proto::<AvatarInfo>().ok()?;
            (self.ours(avatar.guid)
                && avatar.avatar_type == 1
                && avatar.prop_map.contains_key(&PROP_LEVEL)
                && avatar.prop_map.contains_key(&PROP_ASCENSION)
                && !avatar.equip_guid_list.is_empty()
                && data.game_data.get_character(avatar.avatar_id).is_ok())
            .then_some(avatar)
        })
    }

    fn only_avatar(&self, numbers: &[(u32, u64)]) -> Option<(u32, u64)> {
        let mut avatars = numbers
            .iter()
            .filter(|(_, value)| self.avatars.contains_key(value));
        let first = avatars.next()?;
        avatars.next().is_none().then_some(*first)
    }

    /// `{list of our items, store = 1}`.
    fn deleted(&self, fields: &[(u32, Value)]) -> Option<Vec<u64>> {
        let (list, store) = match fields {
            [(_, Value::Bytes(list)), (_, Value::Varint(store))]
            | [(_, Value::Varint(store)), (_, Value::Bytes(list))] => (list, store),
            _ => return None,
        };
        packed(list).filter(|guids| *store == 1 && guids.iter().all(|g| self.items.contains(g)))
    }

    /// Level and ascension, a talent level, a constellation.
    fn avatar_change(&self, data: &mut PlayerData, fields: &[(u32, Value)]) -> Option<Outcome> {
        let numbers = varints(fields);
        let (_, guid) = self.only_avatar(&numbers)?;
        let rest: Vec<u64> = numbers
            .iter()
            .map(|(_, value)| *value)
            .filter(|value| *value != guid)
            .collect();
        let avatar = data.characters.iter_mut().find(|a| a.guid == guid)?;

        // {avatar guid, map of properties}
        if rest.is_empty() && numbers.len() < fields.len() {
            let entries: Vec<(u32, u64)> = repeated(fields, map_entry);
            if entries.len() + 1 != fields.len()
                || !entries
                    .iter()
                    .all(|(key, _)| avatar.prop_map.contains_key(key))
            {
                return None;
            }
            let mut outcome = Outcome::Quiet;
            for (key, value) in entries {
                let max = match key {
                    PROP_LEVEL => 100,
                    PROP_ASCENSION => 6,
                    _ => continue,
                };
                let Some(prop) = avatar.prop_map.get_mut(&key) else {
                    continue;
                };
                // Neither ever goes down.
                if value <= max && value as i64 > prop.val {
                    prop.val = value as i64;
                    outcome = Outcome::Changed;
                }
            }
            return Some(outcome);
        }
        if numbers.len() != fields.len() || rest.len() != 3 {
            return None;
        }

        // {avatar guid, skill id, level before, level after}
        if let Some(&skill) = rest
            .iter()
            .find(|v| u32::try_from(**v).is_ok_and(|id| avatar.skill_level_map.contains_key(&id)))
        {
            let level = avatar.skill_level_map.get_mut(&(skill as u32))?;
            let mut levels: Vec<u64> = rest.iter().copied().filter(|v| *v != skill).collect();
            levels.sort_unstable();
            return match levels[..] {
                [before, after] if before == u64::from(*level) && after > before && after <= 10 => {
                    *level = after as u32;
                    Some(Outcome::Changed)
                }
                _ => None,
            };
        }

        // {avatar guid, entity, talent id, skill depot}: constellations of avatar 100000NN are NN1..NN6.
        let next = u64::from(avatar.avatar_id.checked_sub(10_000_000)?) * 10
            + avatar.talent_id_list.len() as u64
            + 1;
        if avatar.talent_id_list.len() < 6
            && rest.contains(&next)
            && rest.contains(&u64::from(avatar.skill_depot_id))
        {
            avatar.talent_id_list.push(next as u32);
            return Some(Outcome::Changed);
        }
        None
    }

    fn role(&self, value: u64) -> &'static str {
        if self.avatars.contains_key(&value) {
            "avatar"
        } else if self.equips.contains_key(&value) {
            "equip"
        } else if self.items.contains(&value) {
            "item"
        } else if self.ours(value) {
            "guid"
        } else if value <= 100 {
            "small"
        } else {
            "number"
        }
    }

    /// None when none of our characters or items is mentioned.
    fn shape(&self, fields: &[(u32, Value)]) -> Option<String> {
        const OURS: [&str; 4] = ["avatar", "equip", "item", "guid"];
        let mut about_us = false;
        let mut parts: Vec<String> = Vec::new();
        for (number, value) in fields {
            let text = match value {
                Value::Varint(value) => {
                    let role = self.role(*value);
                    about_us |= OURS.contains(&role);
                    role.to_string()
                }
                Value::Fixed => "fixed".to_string(),
                Value::Bytes(bytes) => {
                    let list = packed(bytes).map(|l| {
                        let role = self.role(l[0]);
                        (role, l.iter().all(|v| self.role(*v) == role))
                    });
                    match list {
                        Some((role, true)) if OURS.contains(&role) => {
                            about_us = true;
                            format!("[{role}]")
                        }
                        _ => {
                            let inside = self::fields(bytes).unwrap_or_default();
                            let roles: Vec<String> = varints(&inside)
                                .into_iter()
                                .map(|(n, v)| (n, self.role(v)))
                                .filter(|(_, role)| OURS.contains(role))
                                .map(|(n, role)| format!("{n}:{role}"))
                                .collect();
                            about_us |= !roles.is_empty();
                            format!("<{}>", roles.join(" "))
                        }
                    }
                }
            };
            let part = format!("{number}:{text}");
            if parts.last() != Some(&part) {
                parts.push(part);
            }
        }
        about_us.then(|| parts.join(", "))
    }
}

fn map_entry(bytes: &[u8]) -> Option<(u32, u64)> {
    match fields(bytes)?[..] {
        [(1, Value::Varint(key)), (2, Value::Varint(value))] => {
            Some((u32::try_from(key).ok()?, value))
        }
        // A zero value is left out.
        [(1, Value::Varint(key))] => Some((u32::try_from(key).ok()?, 0)),
        _ => None,
    }
}

/// The field all of whose entries `parse`; empty when there is none.
fn repeated<T>(fields: &[(u32, Value)], parse: impl Fn(&[u8]) -> Option<T>) -> Vec<T> {
    let mut numbers: Vec<u32> = fields.iter().map(|(number, _)| *number).collect();
    numbers.dedup();
    numbers
        .into_iter()
        .find_map(|wanted| {
            fields
                .iter()
                .filter(|(number, _)| *number == wanted)
                .map(|(_, value)| match value {
                    Value::Bytes(bytes) => parse(bytes),
                    _ => None,
                })
                .collect::<Option<Vec<T>>>()
        })
        .unwrap_or_default()
}

/// Level, ascension, constellations, talents.
type Character = (i64, i64, usize, Vec<(u32, u32)>);

/// What an export would say, by guid.
struct Snapshot {
    /// Level and contents of artifacts and weapons.
    equips: HashMap<u64, Item>,
    /// item guid -> avatar id
    worn: HashMap<u64, u32>,
    characters: HashMap<u64, Character>,
}

#[derive(Debug, Default, Eq, PartialEq)]
#[allow(dead_code)] // read by the log line
struct Differences {
    missing_items: usize,
    extra_items: usize,
    changed_items: usize,
    worn: usize,
    characters: usize,
}

impl Snapshot {
    fn of(data: &PlayerData) -> Self {
        let equips: HashMap<u64, Item> = data
            .items
            .iter()
            .filter(|item| data.matters(item))
            .map(|item| (item.guid, item.clone()))
            .collect();
        Self {
            worn: data
                .character_equip_guid_map
                .iter()
                .map(|(guid, id)| (*guid, *id))
                .collect(),
            equips,
            characters: data
                .characters
                .iter()
                .map(|a| {
                    let prop = |key| a.prop_map.get(&key).map_or(0, |p| p.val);
                    let mut talents: Vec<_> =
                        a.skill_level_map.iter().map(|(k, v)| (*k, *v)).collect();
                    talents.sort_unstable();
                    let constellations = a.talent_id_list.len();
                    (
                        a.guid,
                        (
                            prop(PROP_LEVEL),
                            prop(PROP_ASCENSION),
                            constellations,
                            talents,
                        ),
                    )
                })
                .collect(),
        }
    }

    fn differences(&self, fresh: &Self) -> Differences {
        fn count<T: PartialEq>(ours: &HashMap<u64, T>, fresh: &HashMap<u64, T>) -> usize {
            let lost = ours.keys().filter(|k| !fresh.contains_key(k)).count();
            lost + fresh.iter().filter(|(k, v)| ours.get(k) != Some(v)).count()
        }
        let absent = |a: &HashMap<u64, Item>, b: &HashMap<u64, Item>| {
            a.keys().filter(|guid| !b.contains_key(guid)).count()
        };
        Differences {
            missing_items: absent(&fresh.equips, &self.equips),
            extra_items: absent(&self.equips, &fresh.equips),
            changed_items: fresh
                .equips
                .iter()
                .filter(|(guid, item)| self.equips.get(guid).is_some_and(|old| old != *item))
                .count(),
            worn: count(&self.worn, &fresh.worn),
            characters: count(&self.characters, &fresh.characters),
        }
    }
}

/// The state behind the export, changed in place.
impl PlayerData {
    fn slot(&self, item: &Item) -> Option<u64> {
        if !item.has_equip() {
            None
        } else if item.equip().has_weapon() {
            Some(WEAPON_SLOT)
        } else {
            Some(match self.game_data.get_artifact(item.item_id).ok()?.slot {
                ArtifactSlot::Flower => 1,
                ArtifactSlot::Plume => 2,
                ArtifactSlot::Sands => 3,
                ArtifactSlot::Goblet => 4,
                ArtifactSlot::Circlet => 5,
            })
        }
    }

    /// The id and the contents of an item agree with the game data.
    fn is_plausible(&self, item: &Item) -> bool {
        if item.has_material() {
            return self.game_data.get_material(item.item_id).is_ok();
        }
        if !item.has_equip() {
            return false;
        }
        let equip = item.equip();
        if equip.has_weapon() {
            let weapon = equip.weapon();
            return self.game_data.get_weapon(item.item_id).is_ok()
                && (1..=100).contains(&weapon.level)
                && weapon.promote_level <= 6;
        }
        if !equip.has_reliquary() {
            return false;
        }
        let artifact = equip.reliquary();
        self.game_data.get_artifact(item.item_id).is_ok()
            && (1..=21).contains(&artifact.level)
            && self.game_data.get_property(artifact.main_prop_id).is_ok()
            && artifact
                .append_prop_id_list
                .iter()
                .all(|id| self.game_data.get_affix(*id).is_ok())
    }

    /// Is the player waiting to see it? Fodder drops all the time.
    fn matters(&self, item: &Item) -> bool {
        if !item.has_equip() {
            return false;
        }
        let equip = item.equip();
        if equip.has_weapon() {
            return equip.weapon().level > 1
                || self
                    .game_data
                    .get_weapon(item.item_id)
                    .is_ok_and(|weapon| weapon.rarity > 3);
        }
        self.game_data
            .get_artifact(item.item_id)
            .is_ok_and(|artifact| artifact.rarity == 5)
    }

    fn upsert_item(&mut self, item: Item) -> Outcome {
        let outcome = if self.matters(&item) {
            Outcome::Changed
        } else {
            Outcome::Quiet
        };
        match self.items.iter_mut().find(|i| i.guid == item.guid) {
            Some(old) if *old == item => return Outcome::Quiet,
            Some(old) => *old = item,
            None => self.items.push(item),
        }
        outcome
    }

    fn delete_items(&mut self, guids: &[u64]) -> Outcome {
        let mut outcome = Outcome::Quiet;
        let (gone, left) = std::mem::take(&mut self.items)
            .into_iter()
            .partition(|item| guids.contains(&item.guid));
        self.items = left;
        let gone: Vec<Item> = gone;
        for item in gone {
            self.character_equip_guid_map.remove(&item.guid);
            if self.matters(&item) {
                outcome = Outcome::Changed;
            }
        }
        outcome
    }

    fn upsert_avatar(&mut self, avatar: AvatarInfo) {
        self.character_equip_guid_map
            .retain(|_, owner| *owner != avatar.avatar_id);
        for guid in &avatar.equip_guid_list {
            self.character_equip_guid_map
                .insert(*guid, avatar.avatar_id);
        }
        match self.characters.iter_mut().find(|a| a.guid == avatar.guid) {
            Some(old) => *old = avatar,
            None => self.characters.push(avatar),
        }
    }

    fn avatar_id(&self, guid: u64) -> Option<u32> {
        let avatar = self.characters.iter().find(|a| a.guid == guid)?;
        Some(avatar.avatar_id)
    }

    /// The one before goes back to the stash; the character it was taken from is left without it
    /// until the server says what they wear instead.
    fn wear(&mut self, avatar: u64, guid: u64, slot: u64) -> Outcome {
        let Some(id) = self.avatar_id(avatar) else {
            return Outcome::Nothing;
        };
        if self.character_equip_guid_map.get(&guid) == Some(&id) {
            return Outcome::Quiet;
        }
        self.take_off(avatar, slot);
        self.character_equip_guid_map.insert(guid, id);
        Outcome::Changed
    }

    fn take_off(&mut self, avatar: u64, slot: u64) -> Outcome {
        let Some(id) = self.avatar_id(avatar) else {
            return Outcome::Nothing;
        };
        let worn: Vec<u64> = self
            .items
            .iter()
            .filter(|item| {
                self.character_equip_guid_map.get(&item.guid) == Some(&id)
                    && self.slot(item) == Some(slot)
            })
            .map(|item| item.guid)
            .collect();
        for guid in &worn {
            self.character_equip_guid_map.remove(guid);
        }
        if worn.is_empty() {
            Outcome::Quiet
        } else {
            Outcome::Changed
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use flate2::read::GzDecoder;

    use super::*;

    pub(crate) const ACCOUNT: u64 = 700_000_001 << 32;
    pub(crate) const AYAKA: u32 = 10_000_002;
    pub(crate) const DILUC: u32 = 10_000_016;
    pub(crate) const AYAKA_GUID: u64 = ACCOUNT | 1;
    pub(crate) const DILUC_GUID: u64 = ACCOUNT | 2;
    const DEPOT: u32 = 201;

    /// A protobuf writer that knows as little about the schema as the packets tell us.
    #[derive(Clone, Default)]
    pub(crate) struct Msg(pub(crate) Vec<u8>);

    impl Msg {
        fn raw(mut self, mut v: u64) -> Self {
            while v >= 0x80 {
                self.0.push(v as u8 | 0x80);
                v >>= 7;
            }
            self.0.push(v as u8);
            self
        }
        pub(crate) fn int(self, number: u32, v: u64) -> Self {
            self.raw(u64::from(number) << 3).raw(v)
        }
        pub(crate) fn msg(self, number: u32, m: Msg) -> Self {
            let mut out = self.raw(u64::from(number) << 3 | 2).raw(m.0.len() as u64);
            out.0.extend(m.0);
            out
        }
        fn list(self, number: u32, values: &[u64]) -> Self {
            self.msg(number, values.iter().fold(Msg::default(), |m, v| m.raw(*v)))
        }
        fn entry(self, number: u32, key: u32, value: u64) -> Self {
            self.msg(number, m().int(1, key.into()).int(2, value))
        }
    }

    pub(crate) fn m() -> Msg {
        Msg::default()
    }

    /// With a header in front, as in the game: it has numbers of its own.
    fn command(id: u16, body: Msg) -> GameCommand {
        let header = m().int(3, 77).int(6, 1_700_000_000_000);
        GameCommand {
            command_id: id,
            header_len: header.0.len() as u16,
            data_len: body.0.len() as u32,
            proto_data: [header.0, body.0].concat(),
        }
    }

    fn game_data() -> anime_game_data::AnimeGameData {
        let db: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/game_data.gz"));
        anime_game_data::AnimeGameData::new_from_reader(GzDecoder::new(db)).unwrap()
    }

    pub(crate) struct Game {
        data: PlayerData,
        live: Live,
        now: Instant,
        pub(crate) flowers: Vec<u32>,
        sands: u32,
        sword: u32,
        main: u32,
        affix: u32,
        material: u32,
        skill: u32,
    }

    impl Game {
        /// Ayaka wears flower 11, Diluc flower 12, flower 13 and sands 14 are free, weapon 15 is Ayaka's.
        pub(crate) fn new() -> Self {
            let gd = game_data();
            let artifacts = |slot| {
                (1..100_000)
                    .filter(|id| {
                        gd.get_artifact(*id)
                            .is_ok_and(|a| a.slot == slot && a.rarity == 5)
                    })
                    .collect::<Vec<u32>>()
            };
            let find = |ok: &dyn Fn(u32) -> bool| (1..1_000_000).find(|id| ok(*id)).unwrap();
            let mut game = Self {
                flowers: artifacts(ArtifactSlot::Flower),
                sands: artifacts(ArtifactSlot::Sands)[0],
                sword: find(&|id| gd.get_weapon(id).is_ok_and(|w| w.rarity == 5)),
                main: find(&|id| gd.get_property(id).is_ok()),
                affix: find(&|id| gd.get_affix(id).is_ok()),
                material: find(&|id| gd.get_material(id).is_ok()),
                skill: find(&|id| gd.get_skill_type(id).is_ok()),
                data: PlayerData::new(gd),
                live: Live::default(),
                now: Instant::now(),
            };
            game.snapshot();
            game
        }

        fn parsed<T>(list: Vec<Msg>, parse: impl Fn(&GameCommand) -> T) -> Vec<T> {
            list.into_iter().map(|m| parse(&message(&m.0))).collect()
        }

        fn snapshot(&mut self) {
            let items = vec![
                self.artifact(11, self.flowers[0], 1),
                self.artifact(12, self.flowers[1], 21),
                self.artifact(13, self.flowers[2], 1),
                self.artifact(14, self.sands, 1),
                self.weapon(15, 90),
                self.stack(16, 5),
            ];
            let avatars = vec![
                self.avatar(AYAKA, AYAKA_GUID, &[11, 15], 80),
                self.avatar(DILUC, DILUC_GUID, &[12], 90),
            ];
            let items = Self::parsed(items, |c| c.parse_proto().unwrap());
            let avatars = Self::parsed(avatars, |c| c.parse_proto().unwrap());
            self.data.process_items(&items);
            self.data.process_characters(&avatars);
            self.live.on_snapshot(&self.data);
        }

        pub(crate) fn artifact(&self, n: u64, id: u32, level: u64) -> Msg {
            let reliquary = m()
                .int(1, level)
                .int(4, self.main.into())
                .list(5, &[self.affix.into(), self.affix.into()]);
            m().int(1, id.into())
                .int(2, ACCOUNT | n)
                .msg(6, m().msg(1, reliquary))
        }
        pub(crate) fn weapon(&self, n: u64, level: u64) -> Msg {
            m().int(1, self.sword.into())
                .int(2, ACCOUNT | n)
                .msg(6, m().msg(2, m().int(1, level).int(3, 6)))
        }
        pub(crate) fn stack(&self, n: u64, count: u64) -> Msg {
            m().int(1, self.material.into())
                .int(2, ACCOUNT | n)
                .msg(5, m().int(1, count))
        }
        pub(crate) fn avatar(&self, id: u32, guid: u64, worn: &[u64], level: u64) -> Msg {
            let prop = |key: u32, v: u64| {
                m().int(1, key.into())
                    .msg(2, m().int(1, key.into()).int(4, v))
            };
            m().int(1, id.into())
                .int(2, guid)
                .msg(3, prop(PROP_LEVEL, level))
                .msg(3, prop(PROP_ASCENSION, 5))
                .msg(3, prop(1001, 100))
                .list(5, &worn.iter().map(|n| ACCOUNT | n).collect::<Vec<_>>())
                .list(6, &[u64::from(id - 10_000_000) * 10 + 1])
                .int(11, DEPOT.into())
                .entry(15, self.skill, 8)
                .int(19, 1)
        }

        fn get(&mut self, id: u16, body: Msg) -> Outcome {
            self.live
                .on_command(&mut self.data, &command(id, body), self.now)
        }
        fn wait(&mut self, time: Duration) -> Outcome {
            self.now += time;
            self.live.tick(&mut self.data, self.now)
        }
        fn owner(&self, n: u64) -> Option<u32> {
            self.data
                .character_equip_guid_map
                .get(&(ACCOUNT | n))
                .copied()
        }
        fn has(&self, n: u64) -> bool {
            self.data.items.iter().any(|i| i.guid == ACCOUNT | n)
        }
        fn ayaka(&self) -> &AvatarInfo {
            self.data
                .characters
                .iter()
                .find(|a| a.guid == AYAKA_GUID)
                .unwrap()
        }
        fn put_on(&self, avatar: u64, n: u64, id: u32, slot: u64) -> Msg {
            m().int(9, slot)
                .int(4, ACCOUNT | n)
                .int(12, avatar)
                .int(1, id.into())
        }
    }

    #[test]
    fn a_new_artifact_and_an_upgrade() {
        let mut g = Game::new();
        let new = g.artifact(20, g.flowers[3], 1);
        assert_eq!(g.get(500, m().int(3, 1).msg(8, new)), Outcome::Changed);
        assert!(g.has(20));
        let up = g.artifact(20, g.flowers[3], 5);
        assert_eq!(g.get(500, m().msg(8, up.clone())), Outcome::Changed);
        let item = g
            .data
            .items
            .iter()
            .find(|i| i.guid == ACCOUNT | 20)
            .unwrap();
        assert_eq!(item.equip().reliquary().level, 5);
        assert_eq!(
            g.get(500, m().msg(8, up)),
            Outcome::Quiet,
            "nothing new in it"
        );
    }

    #[test]
    fn materials_wait_for_something_better() {
        let mut g = Game::new();
        let flower = g.stack(16, 6);
        assert_eq!(g.get(500, m().msg(8, flower)), Outcome::Quiet);
    }

    #[test]
    fn strangers_and_nonsense_are_ignored() {
        let mut g = Game::new();
        let real = g.artifact(20, g.flowers[3], 1);
        let count = g.data.items.len();
        let stranger = m().int(1, g.flowers[3].into()).int(2, 5 << 32 | 20);
        let no_such_id = g.artifact(21, 99_999_999, 1);
        let bad_level = g.artifact(22, g.flowers[3], 40);
        for bad in [stranger, no_such_id, bad_level] {
            // One bad entry spoils the list.
            g.get(500, m().msg(8, real.clone()).msg(8, bad));
        }
        g.get(501, m().list(3, &[1, 2, 3]).int(1, 1));
        assert_eq!(g.data.items.len(), count);
    }

    #[test]
    fn put_on_from_the_stash_and_from_another_character() {
        let mut g = Game::new();
        let body = g.put_on(AYAKA_GUID, 13, g.flowers[2], 1);
        assert_eq!(g.get(600, body), Outcome::Changed);
        assert_eq!((g.owner(13), g.owner(11)), (Some(AYAKA), None));
        assert_eq!(g.owner(15), Some(AYAKA), "other slots stay");

        // Diluc's flower goes to Ayaka, hers to him: two packets.
        let hers = g.put_on(AYAKA_GUID, 12, g.flowers[1], 1);
        let his = g.put_on(DILUC_GUID, 13, g.flowers[2], 1);
        g.get(600, hers);
        g.get(600, his);
        assert_eq!((g.owner(12), g.owner(13)), (Some(AYAKA), Some(DILUC)));
    }

    #[test]
    fn a_wrong_item_id_is_not_put_on() {
        let mut g = Game::new();
        let body = g.put_on(AYAKA_GUID, 13, g.flowers[0], 1);
        assert_eq!(g.get(600, body), Outcome::Nothing);
        assert_eq!(g.owner(13), None);
    }

    #[test]
    fn taken_off_once_the_packet_is_known() {
        let mut g = Game::new();
        let off = m().int(9, 1).int(12, DILUC_GUID);
        assert_eq!(g.get(600, off.clone()), Outcome::Nothing, "not certain yet");
        let sands = g.put_on(AYAKA_GUID, 14, g.sands, 3);
        g.get(600, sands);
        assert_eq!(g.get(601, off.clone()), Outcome::Nothing, "another command");
        assert_eq!(g.owner(12), Some(DILUC));
        assert_eq!(g.get(600, off), Outcome::Changed);
        assert_eq!(g.owner(12), None);
    }

    #[test]
    fn deleted_after_a_moment_of_doubt() {
        let mut g = Game::new();
        let list = [ACCOUNT | 13, ACCOUNT | 14];
        assert_eq!(g.get(700, m().list(2, &list).int(5, 1)), Outcome::Nothing);
        assert_eq!(g.wait(Duration::from_secs(1)), Outcome::Nothing);
        assert!(!g.live.settled());
        assert_eq!(g.wait(DELETE_DOUBT), Outcome::Changed);
        assert!(g.live.settled());
        assert!(!g.has(13) && !g.has(14) && g.has(12));
    }

    #[test]
    fn a_list_of_locked_items_is_not_a_deletion() {
        let mut g = Game::new();
        for changed_first in [true, false] {
            let locked = g.artifact(13, g.flowers[2], 1);
            if changed_first {
                g.get(500, m().msg(8, locked.clone()));
            }
            g.get(701, m().list(2, &[ACCOUNT | 13]).int(5, 1));
            if !changed_first {
                g.get(500, m().msg(8, locked));
            }
            g.wait(DELETE_DOUBT);
            assert!(g.has(13));
        }
        // And the command is remembered.
        g.wait(Duration::from_secs(60));
        g.get(701, m().list(2, &[ACCOUNT | 14]).int(5, 1));
        g.wait(DELETE_DOUBT);
        assert!(g.has(14));
    }

    /// Two upgrades in a row: the first leaves some ore, the second eats the rest of it.
    #[test]
    fn a_stack_used_up_right_after_a_change_does_not_stop_deletions() {
        let mut g = Game::new();
        let ore = g.stack(16, 1);
        g.get(500, m().msg(8, ore));
        g.wait(Duration::from_secs(1));
        g.get(700, m().list(2, &[ACCOUNT | 16]).int(5, 1));
        g.wait(DELETE_DOUBT);
        g.wait(Duration::from_secs(60));
        g.get(700, m().list(2, &[ACCOUNT | 13]).int(5, 1));
        assert_eq!(g.wait(DELETE_DOUBT), Outcome::Changed);
        assert!(!g.has(13));

        // Now the command is known: unlocked and salvaged at once.
        let unlocked = g.artifact(14, g.sands, 1);
        g.get(500, m().msg(8, unlocked));
        g.get(700, m().list(2, &[ACCOUNT | 14]).int(5, 1));
        g.wait(DELETE_DOUBT);
        assert!(!g.has(14));
    }

    /// The numbers of commands change with an update of the game, and we may outlive it.
    #[test]
    fn a_new_login_forgets_what_the_commands_were() {
        let mut g = Game::new();
        g.get(700, m().list(2, &[ACCOUNT | 13]).int(5, 1));
        let locked = g.artifact(13, g.flowers[2], 1);
        g.get(500, m().msg(8, locked));
        g.wait(DELETE_DOUBT);
        assert!(g.has(13));

        g.live.on_login(&g.data);
        g.snapshot();
        g.get(700, m().list(2, &[ACCOUNT | 13]).int(5, 1));
        g.wait(DELETE_DOUBT);
        assert!(!g.has(13));
    }

    #[test]
    fn a_list_with_anything_unknown_is_not_a_deletion() {
        let mut g = Game::new();
        g.get(700, m().list(2, &[ACCOUNT | 13, ACCOUNT | 999]).int(5, 1));
        g.get(700, m().list(2, &[ACCOUNT | 13]));
        g.get(700, m().list(2, &[ACCOUNT | 13]).int(5, 1).int(6, 9));
        g.wait(DELETE_DOUBT);
        assert!(g.has(13));
    }

    #[test]
    fn level_talent_and_constellation() {
        let mut g = Game::new();
        let level = m()
            .int(7, AYAKA_GUID)
            .entry(2, PROP_LEVEL, 81)
            .entry(2, 1001, 0);
        assert_eq!(g.get(800, level), Outcome::Changed);
        assert_eq!(g.ayaka().prop_map[&PROP_LEVEL].val, 81);
        let experience = m().int(7, AYAKA_GUID).entry(2, 1001, 50);
        assert_eq!(g.get(800, experience), Outcome::Quiet);

        let talent = |from, to| m().int(1, to).int(5, AYAKA_GUID).int(6, from);
        let skill = u64::from(g.skill);
        assert_eq!(g.get(801, talent(8, 9).int(8, skill)), Outcome::Changed);
        assert_eq!(g.ayaka().skill_level_map[&g.skill], 9);
        assert_eq!(g.get(801, talent(3, 4).int(8, skill)), Outcome::Nothing);

        let c2 = m()
            .int(4, 22)
            .int(5, 16_777_300)
            .int(6, AYAKA_GUID)
            .int(9, DEPOT.into());
        assert_eq!(g.get(802, c2.clone()), Outcome::Changed);
        assert_eq!(g.ayaka().talent_id_list, vec![21, 22]);
        assert_eq!(g.get(802, c2), Outcome::Nothing, "not twice");
    }

    #[test]
    fn a_new_character_with_a_weapon() {
        let mut g = Game::new();
        let weapon = g.weapon(30, 1);
        g.get(500, m().msg(8, weapon));
        let new = g.avatar(10_000_003, ACCOUNT | 3, &[30], 1);
        assert_eq!(g.get(900, m().int(1, 1).msg(6, new)), Outcome::Changed);
        assert_eq!(g.data.characters.len(), 3);
        assert_eq!(g.owner(30), Some(10_000_003));
    }

    #[test]
    fn differences_are_counted_against_the_next_login() {
        let mut g = Game::new();
        let same = Snapshot::of(&g.data);
        assert_eq!(
            same.differences(&Snapshot::of(&g.data)),
            Differences::default()
        );
        let body = g.put_on(AYAKA_GUID, 13, g.flowers[2], 1);
        g.get(600, body);
        let new = g.artifact(20, g.flowers[3], 1);
        g.get(500, m().msg(8, new));
        let up = g.artifact(12, g.flowers[1], 20);
        g.get(500, m().msg(8, up));
        let followed = Snapshot::of(&g.data);
        assert_eq!(
            same.differences(&followed),
            Differences {
                missing_items: 1,
                changed_items: 1,
                worn: 2,
                ..Default::default()
            }
        );
    }

    #[test]
    fn the_log_has_the_structure_and_no_values() {
        let g = Game::new();
        let known = Known::new(&g.data);
        let body = m()
            .int(4, AYAKA_GUID)
            .int(5, 123_456)
            .msg(6, m().int(1, ACCOUNT | 13));
        let shape = known.shape(&fields(&body.0).unwrap()).unwrap();
        assert_eq!(shape, "4:avatar, 5:number, 6:<1:equip>");
        assert_eq!(known.shape(&fields(&m().int(1, 5).0).unwrap()), None);
    }
}
