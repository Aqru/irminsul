use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};

use anime_game_data::{AnimeGameData, Property, SkillType};
use anyhow::Result;
pub use auto_artifactarium::Achievement;
pub use auto_artifactarium::r#gen::protos::{AvatarInfo, Item};
use indexmap::IndexMap;
use protobuf::UnknownValueRef;
use serde::{Deserialize, Serialize};

use crate::fight::file::Artifact;
use crate::good::{self, fake_uninitialized_4th_line};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ExportSettings {
    pub include_characters: bool,
    pub include_artifacts: bool,
    pub include_weapons: bool,
    pub include_materials: bool,
    pub fake_initialize_4th_line: bool,

    pub min_character_level: u32,
    pub min_character_ascension: u32,
    pub min_character_constellation: u32,

    pub min_artifact_level: u32,
    pub min_artifact_rarity: u32,

    pub min_weapon_level: u32,
    pub min_weapon_refinement: u32,
    pub min_weapon_ascension: u32,
    pub min_weapon_rarity: u32,
}

pub struct PlayerData {
    pub(crate) game_data: AnimeGameData,
    achievements: Vec<Achievement>,
    pub(crate) characters: Vec<AvatarInfo>,
    pub(crate) items: Vec<Item>,

    pub(crate) character_equip_guid_map: HashMap<u64, u32>,
    /// Materials that were left out of the last export for their name.
    clashes: AtomicUsize,
}

/// The quest that makes this character stronger is done ("Witch's Homework", "Witch's Revelation").
///
/// It comes as a passive of its own (585101 for Yae Miko, avatar 10000058) in a list our protobuf
/// schema does not name. Field numbers change between game versions, so it is found by its value.
fn quest_upgrade_done(avatar: &AvatarInfo) -> bool {
    let passive = u64::from(avatar.avatar_id % 1000) * 10_000 + 5101;
    avatar
        .special_fields
        .unknown_fields()
        .iter()
        .any(|(_, value)| match value {
            UnknownValueRef::Varint(id) => id == passive,
            UnknownValueRef::LengthDelimited(ids) => {
                varints(ids).is_some_and(|ids| ids.contains(&passive))
            }
            _ => false,
        })
}

/// A packed list of numbers; None when the bytes are something else.
fn varints(bytes: &[u8]) -> Option<Vec<u64>> {
    let mut numbers = Vec::new();
    let (mut number, mut shift) = (0u64, 0);
    for byte in bytes {
        if shift > 63 {
            return None;
        }
        number |= u64::from(byte & 0x7f) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            numbers.push(number);
            (number, shift) = (0, 0);
        }
    }
    (shift == 0).then_some(numbers)
}

impl PlayerData {
    /// None: not an artifact, or it has come after the last word about the stash.
    pub fn artifact(&self, guid: u64) -> Option<Artifact> {
        let item = self.items.iter().find(|item| item.guid == guid)?;
        (item.has_equip() && item.equip().has_reliquary()).then(|| Artifact {
            id: item.item_id,
            level: item.equip().reliquary().level,
        })
    }

    /// The id of the character: a guid says nothing outside of this account.
    pub fn character(&self, guid: u64) -> Option<u32> {
        let avatar = self.characters.iter().find(|avatar| avatar.guid == guid)?;
        Some(avatar.avatar_id)
    }

    pub fn new(game_data: AnimeGameData) -> Self {
        Self {
            game_data,
            achievements: Vec::new(),
            characters: Vec::new(),
            items: Vec::new(),
            character_equip_guid_map: HashMap::new(),
            clashes: AtomicUsize::new(0),
        }
    }

    /// genshin-lab: the player does not want it any more.
    pub fn forget(&mut self) {
        self.achievements.clear();
        self.characters.clear();
        self.items.clear();
        self.character_equip_guid_map.clear();
    }

    pub fn process_achievements(&mut self, achievements: &[Achievement]) {
        self.achievements = achievements.into();
    }

    pub fn process_characters(&mut self, avatars: &[AvatarInfo]) {
        self.character_equip_guid_map.clear();
        for avatar in avatars {
            for guid in &avatar.equip_guid_list {
                self.character_equip_guid_map
                    .insert(*guid, avatar.avatar_id);
            }
        }
        self.characters = avatars.into();
    }

    pub fn process_items(&mut self, items: &[Item]) {
        self.items = items.into();
    }

    pub fn export_genshin_optimizer(&self, settings: &ExportSettings) -> Result<String> {
        let mut good = good::Good {
            format: "GOOD".to_string(),
            version: 3,
            source: "Irminsul".to_string(),
            characters: Vec::new(),
            artifacts: Vec::new(),
            weapons: Vec::new(),
            materials: BTreeMap::new(),
        };

        if settings.include_characters {
            good.characters = self.export_genshin_optimizer_characters(settings);
        }

        if settings.include_artifacts {
            good.artifacts = if settings.fake_initialize_4th_line {
                let artifacts = self.export_genshin_optimizer_artifacts(settings);
                fake_uninitialized_4th_line(artifacts)
            } else {
                self.export_genshin_optimizer_artifacts(settings)
            };
        }

        if settings.include_weapons {
            good.weapons = self.export_genshin_optimizer_weapons(settings);
        }

        if settings.include_materials {
            good.materials = self.export_genshin_optimizer_materials();
        }

        let json = serde_json::to_string(&good)?;
        tracing::trace!("{json}");
        Ok(json)
    }

    pub fn export_genshin_optimizer_characters(
        &self,
        settings: &ExportSettings,
    ) -> Vec<good::Character> {
        // TPS avatars are not normal characters and are excluded from export.
        let tps_avatar_ids: Vec<u32> = [
            self.game_data.get_tps_avatar_id_female(),
            self.game_data.get_tps_avatar_id_male(),
        ]
        .into_iter()
        .filter_map(Result::ok)
        .collect();

        let quests_known = self.characters.iter().any(quest_upgrade_done);

        self.characters
            .iter()
            .filter_map(|character| {
                if character.avatar_type != 1 || tps_avatar_ids.contains(&character.avatar_id) {
                    return None;
                }

                let name = self.game_data.get_character(character.avatar_id).ok()?;
                let level = character.prop_map.get(&4001).map(|prop| prop.val as u32)?;
                let ascension = character.prop_map.get(&1002).map(|prop| prop.val as u32)?;
                let constellation = character.talent_id_list.len() as u32;

                let mut auto = 1;
                let mut skill = 1;
                let mut burst = 1;
                let mut element = None;

                for (id, level) in &character.skill_level_map {
                    let Some(ty) = self.game_data.get_skill_type(*id).ok() else {
                        continue;
                    };
                    match ty {
                        SkillType::Auto => auto = *level,
                        SkillType::Skill => skill = *level,
                        SkillType::Burst => {
                            burst = *level;
                            element = self.game_data.get_skill_element(*id).ok().copied();
                        }
                    }
                }

                if level < settings.min_character_level
                    || ascension < settings.min_character_ascension
                    || constellation < settings.min_character_constellation
                {
                    return None;
                }

                // The Traveler is the only character that can change elements.
                // The GOOD format lets you optionally suffix the Traveler's
                // name with their element (e.g. `TravelerCryo`).
                let mut key = good::to_good_key(name);
                if key == good::TRAVELER_KEY
                    && let Some(element) = element
                {
                    key.push_str(element.as_ref());
                }

                // The game leaves an empty list out, so "no list" means "not done" only when somebody
                // has one. The Traveler's was never seen, so nothing is claimed about them.
                let quest_upgrade = if quest_upgrade_done(character) {
                    Some(true)
                } else if quests_known && !key.starts_with(good::TRAVELER_KEY) {
                    Some(false)
                } else {
                    None
                };

                Some(good::Character {
                    key,
                    level,
                    constellation,
                    ascension,
                    talent: good::TalentLevel { auto, skill, burst },
                    quest_upgrade,
                })
            })
            .collect()
    }

    pub fn round(property: Property, value: f32) -> f32 {
        // The game rounds percentages to 0.1 and non percentages to whole numbers.
        if property.is_percentage() {
            (value * 10.).round() / 10.
        } else {
            value.round()
        }
    }

    pub fn export_genshin_optimizer_artifacts(
        &self,
        settings: &ExportSettings,
    ) -> Vec<good::Artifact> {
        self.items
            .iter()
            .filter_map(|item| {
                if !item.has_equip() {
                    return None;
                }
                let equip = item.equip();
                let location = self
                    .character_equip_guid_map
                    .get(&item.guid)
                    .and_then(|id| {
                        self.game_data
                            .get_character(*id)
                            .ok()
                            .map(|location| good::to_good_key(location).to_string())
                    })
                    .unwrap_or_default();

                if !equip.has_reliquary() {
                    return None;
                }
                let artifact_data = self.game_data.get_artifact(item.item_id).ok()?;
                let artifact = equip.reliquary();
                let mut substats: IndexMap<Property, (f32, f32)> = IndexMap::new();
                for substat_id in artifact.append_prop_id_list.iter() {
                    let Some(substat) = self.game_data.get_affix(*substat_id).ok() else {
                        continue;
                    };
                    let entry = substats
                        .entry(substat.property)
                        .or_insert((0., substat.value as f32));
                    entry.0 += substat.value as f32;
                }
                let substats = substats
                    .into_iter()
                    .map(|(property, (value, initial_value))| good::Substat {
                        key: property.good_name().to_string(),
                        value: Self::round(property, value),
                        initial_value: Self::round(property, initial_value),
                    })
                    .collect();
                let unactivated_substats = artifact
                    .unactivated_prop_id_list
                    .iter()
                    .filter_map(|substat_id| {
                        let substat = self.game_data.get_affix(*substat_id).ok()?;
                        Some(good::Substat {
                            key: substat.property.good_name().to_string(),
                            value: Self::round(substat.property, substat.value as f32),
                            initial_value: Self::round(substat.property, substat.value as f32),
                        })
                    })
                    .collect();
                let total_rolls = artifact.append_prop_id_list.len() as u32;

                let level = artifact.level - 1;
                let rarity = artifact_data.rarity;
                let astral_mark = artifact.starred;
                let elixir_crafted = !artifact.elixer_choices.is_empty();
                let main_stat_key = self
                    .game_data
                    .get_property(artifact.main_prop_id)
                    .ok()?
                    .good_name()
                    .to_string();

                if level < settings.min_artifact_level || rarity < settings.min_artifact_rarity {
                    return None;
                }

                Some(good::Artifact {
                    set_key: good::to_good_key(&artifact_data.set),
                    slot_key: artifact_data.slot.good_name().to_string(),
                    level,
                    rarity,
                    main_stat_key,
                    location,
                    lock: equip.is_locked,
                    substats,
                    total_rolls,
                    astral_mark,
                    elixir_crafted,
                    unactivated_substats,
                })
            })
            .collect()
    }

    pub fn export_genshin_optimizer_weapons(&self, settings: &ExportSettings) -> Vec<good::Weapon> {
        self.items
            .iter()
            .filter_map(|item| {
                if !item.has_equip() {
                    return None;
                }
                let equip = item.equip();
                let location = self
                    .character_equip_guid_map
                    .get(&item.guid)
                    .and_then(|id| {
                        self.game_data
                            .get_character(*id)
                            .ok()
                            .map(|location| good::to_good_key(location).to_string())
                    })
                    .unwrap_or_default();
                if !equip.has_weapon() {
                    return None;
                }
                let weapon_data = self.game_data.get_weapon(item.item_id).ok()?;
                let weapon = equip.weapon();
                let refinement = weapon
                    .affix_map
                    .values()
                    .cloned()
                    .next()
                    .unwrap_or_default()
                    + 1;

                let level = weapon.level;
                let ascension = weapon.promote_level;

                if level < settings.min_weapon_level
                    || refinement < settings.min_weapon_refinement
                    || ascension < settings.min_weapon_ascension
                    || weapon_data.rarity < settings.min_weapon_rarity
                {
                    return None;
                }

                Some(good::Weapon {
                    key: good::to_good_key(&weapon_data.name),
                    level,
                    ascension,
                    refinement,
                    location,
                    lock: equip.is_locked,
                })
            })
            .collect()
    }

    pub fn export_genshin_optimizer_materials(&self) -> BTreeMap<String, u32> {
        let named = self.items.iter().filter_map(|item| {
            if !item.has_material() {
                return None;
            }
            let name = self.game_data.get_material(item.item_id).ok()?;
            Some((good::to_good_key(name), item.item_id, item.material().count))
        });
        let (materials, clashes) = by_name(named);
        // After every change of the stash: only when it is something new.
        if self.clashes.swap(clashes, Ordering::Relaxed) != clashes {
            tracing::info!("materials with the name of another one: {clashes}");
        }
        materials
    }
}

/// The format knows a material by its name only, and a quest item or a card back may be called the same.
/// The real one has the smaller id. Counts are not added up: the other one is not a material.
/// Also how many had to give way.
fn by_name(named: impl Iterator<Item = (String, u32, u32)>) -> (BTreeMap<String, u32>, usize) {
    let mut all: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    let mut clashes = 0;
    for (name, id, count) in named {
        match all.entry(name) {
            Entry::Vacant(free) => {
                free.insert((id, count));
            }
            Entry::Occupied(mut taken) => {
                let was = taken.get().0;
                clashes += usize::from(was != id);
                if id <= was {
                    taken.insert((id, count));
                }
            }
        }
    }
    let materials = all
        .into_iter()
        .map(|(name, (_, count))| (name, count))
        .collect();
    (materials, clashes)
}

#[cfg(test)]
mod tests {
    use auto_artifactarium::r#gen::protos::PropValue;

    use super::*;

    fn avatar(id: u32, unknown: &[(u32, &[u8])]) -> AvatarInfo {
        let mut avatar = AvatarInfo::new();
        avatar.avatar_id = id;
        for (field, bytes) in unknown {
            avatar
                .special_fields
                .mut_unknown_fields()
                .add_length_delimited(*field, bytes.to_vec());
        }
        avatar
    }

    #[test]
    fn of_two_materials_with_one_name_the_smaller_id_stays() {
        let named = |all: &[(&str, u32, u32)]| {
            by_name(
                all.iter()
                    .map(|&(name, id, count)| (name.into(), id, count)),
            )
        };
        let (real, quest, other) = (("Cecilia", 7, 40), ("Cecilia", 900, 1), ("Mora", 8, 5));
        let right = BTreeMap::from([("Cecilia".to_string(), 40), ("Mora".to_string(), 5)]);
        assert_eq!(named(&[real, quest, other]), (right.clone(), 1));
        assert_eq!(named(&[quest, other, real]), (right, 1));
        assert_eq!(named(&[other]).1, 0);
    }

    #[test]
    fn quest_upgrade_is_found_by_its_passive() {
        // 585101 as a varint.
        let list: &[u8] = &[0x8d, 0xdb, 0x23];
        assert!(quest_upgrade_done(&avatar(
            10000058,
            &[(3000, b"text"), (33, list)]
        )));
        assert!(
            !quest_upgrade_done(&avatar(10000035, &[(33, list)])),
            "somebody else's"
        );
        assert!(!quest_upgrade_done(&avatar(10000058, &[])));
        assert_eq!(varints(&[0x8d, 0xdb]), None, "cut in the middle");
    }

    #[test]
    fn a_missing_list_means_not_done_only_when_somebody_has_one() {
        fn exported(avatars: &[AvatarInfo]) -> Vec<(String, Option<bool>)> {
            let db: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/game_data.gz"));
            let db = AnimeGameData::new_from_reader(flate2::read::GzDecoder::new(db)).unwrap();
            let mut data = PlayerData::new(db);
            let mut avatars = avatars.to_vec();
            for avatar in &mut avatars {
                avatar.avatar_type = 1;
                for (prop, val) in [(4001, 90), (1002, 6)] {
                    let mut value = PropValue::new();
                    value.val = val;
                    avatar.prop_map.insert(prop, value);
                }
            }
            data.process_characters(&avatars);
            let settings = ExportSettings {
                include_characters: true,
                include_artifacts: false,
                include_weapons: false,
                include_materials: false,
                fake_initialize_4th_line: false,
                min_character_level: 0,
                min_character_ascension: 0,
                min_character_constellation: 0,
                min_artifact_level: 0,
                min_artifact_rarity: 0,
                min_weapon_level: 0,
                min_weapon_refinement: 0,
                min_weapon_ascension: 0,
                min_weapon_rarity: 0,
            };
            data.export_genshin_optimizer_characters(&settings)
                .into_iter()
                .map(|c| (c.key, c.quest_upgrade))
                .collect()
        }
        let list: &[u8] = &[0x8d, 0xdb, 0x23];
        let (yae, qiqi) = (avatar(10000058, &[(33, list)]), avatar(10000035, &[]));
        assert_eq!(
            exported(&[yae, qiqi.clone()]),
            [
                ("YaeMiko".to_string(), Some(true)),
                ("Qiqi".to_string(), Some(false))
            ]
        );
        assert_eq!(exported(&[qiqi]), [("Qiqi".to_string(), None)]);
    }
}
