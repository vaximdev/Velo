//! Clean-room achievement metadata catalog and user TSV override support.
//!
//! Built-in titles and descriptions are original clean-room English summaries.
//! Numeric progress denominators (`max_value`) for the 55-entry catalog match
//! the title's achievement manager table (IDs `1..=54` plus synthetic completion
//! award `1000`). Users may also drop `<data>/<title_id>/achievements-catalog.tsv`
//! beside `achievements.json` to localize or override titles and descriptions.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use velo_ingame_ui::achievements::AchievementTier;

/// Known Xbox Series TitleIds for the 55-entry Leonida / Vice City catalog.
pub const PRIMARY_TITLE_IDS: &[u32] = &[0x7952_987A, 0x2053_159A];
/// Synthetic completionist achievement unlocked once base IDs `1..=54` hit 100%.
pub const PLATINUM_ID: u32 = 1000;
/// Base achievement count required to unlock `PLATINUM_ID`.
pub const BASE_COUNT: u32 = 54;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogEntry {
    pub id: u32,
    pub title: String,
    pub description: String,
    pub gamerscore: u16,
    pub tier: AchievementTier,
    pub max_value: u32,
    pub hidden: bool,
}

#[derive(Clone, Copy)]
struct StaticEntry {
    id: u32,
    title: &'static str,
    description: &'static str,
    gamerscore: u16,
    tier: AchievementTier,
    max_value: u32,
    hidden: bool,
}

const fn entry(
    identifier: u32,
    title: &'static str,
    description: &'static str,
    gamerscore: u16,
    tier: AchievementTier,
    maximum_value: u32,
    hidden: bool,
) -> StaticEntry {
    StaticEntry {
        id: identifier,
        title,
        description,
        gamerscore,
        tier,
        max_value: maximum_value,
        hidden,
    }
}

/// Clean-room 55-entry catalog (`1..=54` summing to 1000G + `1000` Mythic 0G).
/// Tier breakdown: 46 Bronze (560G), 6 Silver (240G), 2 Gold (200G), 1 Mythic (0G).
const BUILTIN_CATALOG: [StaticEntry; 55] = [
    // Story & chapter milestones (hidden by default to prevent spoilers).
    entry(
        1,
        "Keys Arrival",
        "Complete the opening story sequence in Leonida.",
        10,
        AchievementTier::Bronze,
        1,
        true,
    ),
    entry(
        2,
        "Fresh Out of Parole",
        "Reunite and establish a foothold on the coast.",
        10,
        AchievementTier::Bronze,
        1,
        true,
    ),
    entry(
        3,
        "First Score",
        "Pull off your first major job together.",
        10,
        AchievementTier::Bronze,
        1,
        true,
    ),
    entry(
        4,
        "Vice Lights",
        "Reach the Vice City chapter of the story.",
        10,
        AchievementTier::Bronze,
        1,
        true,
    ),
    entry(
        5,
        "Low Tide, High Stakes",
        "Finish the Grassrivers story arc.",
        15,
        AchievementTier::Bronze,
        1,
        true,
    ),
    entry(
        6,
        "Port Authority",
        "Complete the Port Gellhorn story chapter.",
        15,
        AchievementTier::Bronze,
        1,
        true,
    ),
    entry(
        7,
        "Into the Hills",
        "Complete the Mount Kalaga story chapter.",
        15,
        AchievementTier::Bronze,
        1,
        true,
    ),
    entry(
        8,
        "Neon Fallout",
        "Survive the mid-story turning point.",
        15,
        AchievementTier::Bronze,
        1,
        true,
    ),
    entry(
        9,
        "All Bets In",
        "Complete the penultimate heist setup.",
        15,
        AchievementTier::Bronze,
        1,
        true,
    ),
    entry(
        10,
        "Heat Wave",
        "Escape the state-wide crackdown.",
        15,
        AchievementTier::Bronze,
        1,
        true,
    ),
    entry(
        11,
        "Point of No Return",
        "Lock in your plan for the final job.",
        15,
        AchievementTier::Bronze,
        1,
        true,
    ),
    entry(
        12,
        "Sunset Over Vice",
        "Complete the main story finale.",
        100,
        AchievementTier::Gold,
        1,
        true,
    ),
    // Completion & open-world mastery.
    entry(
        13,
        "State Champion",
        "Reach 100% total game completion across Leonida.",
        100,
        AchievementTier::Gold,
        100,
        false,
    ),
    entry(
        14,
        "Daredevil Circuit",
        "Complete all 250 stunt challenges across the state.",
        40,
        AchievementTier::Silver,
        250,
        false,
    ),
    entry(
        15,
        "Jack of All Trades",
        "Try all 9 distinct recreation and side activity types.",
        15,
        AchievementTier::Bronze,
        9,
        false,
    ),
    entry(
        16,
        "Deadeye Discipline",
        "Clear all 42 shooting range drills.",
        15,
        AchievementTier::Bronze,
        42,
        false,
    ),
    entry(
        17,
        "Airspace Ace",
        "Win all 14 drone race courses.",
        15,
        AchievementTier::Bronze,
        14,
        false,
    ),
    entry(
        18,
        "Street Legend",
        "Finish first in 20 sanctioned street and off-road races.",
        15,
        AchievementTier::Bronze,
        20,
        false,
    ),
    entry(
        19,
        "Clean Getaway",
        "Lose a maximum-level police pursuit.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        20,
        "Two-Lane Drift",
        "Hold a clean continuous drift at high speed.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        21,
        "Full Throttle",
        "Reach top speed in a tuned performance car.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        22,
        "Coastal Flyer",
        "Pilot an aircraft cleanly under key bridges.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        23,
        "Deep Water",
        "Explore the reefs and wrecks off the Leonida Keys.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        24,
        "Local Legends",
        "Complete all 8 stranger storylines across Leonida.",
        40,
        AchievementTier::Silver,
        8,
        false,
    ),
    entry(
        25,
        "Good Samaritan",
        "Step in to resolve a roadside world encounter.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        26,
        "Night Owl",
        "Visit a club and take in a full late-night set.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        27,
        "Inner Calm",
        "Discover and complete all 18 meditation spots.",
        15,
        AchievementTier::Bronze,
        18,
        false,
    ),
    entry(
        28,
        "Picture Perfect",
        "Capture and save a scenic shot with Photo Studio.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        29,
        "Full Deck",
        "Assemble all 3 collectible card sets.",
        15,
        AchievementTier::Bronze,
        3,
        false,
    ),
    entry(
        30,
        "Checked In Everywhere",
        "Log in at all 100 social check-in landmarks.",
        40,
        AchievementTier::Silver,
        100,
        false,
    ),
    entry(
        31,
        "Challenge Accepted",
        "Complete 50 gameplay and mastery challenges.",
        40,
        AchievementTier::Silver,
        50,
        false,
    ),
    entry(
        32,
        "Custom Ride",
        "Fully upgrade a personal vehicle at a mod shop.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        33,
        "Fresh Fit",
        "Assemble a custom outfit across every apparel slot.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        34,
        "Motorhead",
        "Drive 100 unique vehicle models across Leonida.",
        15,
        AchievementTier::Bronze,
        100,
        false,
    ),
    entry(
        35,
        "Open Water",
        "Cross the channel on a personal watercraft.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        36,
        "Swamp Runner",
        "Navigate the wetlands at speed in an airboat.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        37,
        "Backcountry Tracker",
        "Observe rare wildlife in the northern wilds.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        38,
        "Silent Approach",
        "Clear an enemy compound without tripping an alarm.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        39,
        "Vault Cracker",
        "Crack all 5 regional bank vaults.",
        15,
        AchievementTier::Bronze,
        5,
        false,
    ),
    entry(
        40,
        "High Roller",
        "Win a big payout at a local wagering venue.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        41,
        "Cartographer",
        "Reveal all 52 map regions across Leonida.",
        40,
        AchievementTier::Silver,
        52,
        false,
    ),
    entry(
        42,
        "Turf Cleared",
        "Shut down all 9 rival gang operations.",
        40,
        AchievementTier::Silver,
        9,
        false,
    ),
    entry(
        43,
        "Partner Sync",
        "Execute a seamless dual-character takedown.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        44,
        "Bounty Hunter",
        "Bring in a high-value bail target alive.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        45,
        "Off the Grid",
        "Evade search helicopters from the wilderness.",
        10,
        AchievementTier::Bronze,
        1,
        true,
    ),
    entry(
        46,
        "Urban Legend",
        "Uncover a hidden Leonida urban myth encounter.",
        10,
        AchievementTier::Bronze,
        1,
        true,
    ),
    entry(
        47,
        "Crossroads",
        "Reach 500 cumulative world reputation choices.",
        20,
        AchievementTier::Bronze,
        500,
        false,
    ),
    entry(
        48,
        "Air Support",
        "Land a helicopter on a downtown skyscraper pad.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        49,
        "Precision Driver",
        "Finish a timed point-to-point run with zero collisions.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        50,
        "Arsenal Ready",
        "Customize a full loadout with optics and grips.",
        10,
        AchievementTier::Bronze,
        1,
        false,
    ),
    entry(
        51,
        "Dirty Money",
        "Collect 250,000 in marked bills.",
        15,
        AchievementTier::Bronze,
        250_000,
        false,
    ),
    entry(
        52,
        "Big Spender",
        "Spend 100,000 across shops and services.",
        15,
        AchievementTier::Bronze,
        100_000,
        false,
    ),
    entry(
        53,
        "Real Estate Mogul",
        "Acquire all 8 purchasable garages.",
        15,
        AchievementTier::Bronze,
        8,
        false,
    ),
    entry(
        54,
        "Scooter Duo",
        "Cruise 10 miles alongside your partner on scooters.",
        10,
        AchievementTier::Bronze,
        10,
        false,
    ),
    // Synthetic Completionist / Mythic trophy (auto-unlocked once 1..=54 reach 100%).
    entry(
        PLATINUM_ID,
        "King of Leonida",
        "Unlock all 54 base achievements.",
        0,
        AchievementTier::Mythic,
        BASE_COUNT,
        false,
    ),
];

/// Canonical FNV-1a 64-bit parity fingerprint over all 55 built-in catalog entries
/// `(id, gamerscore, tier, hidden, max_value, title, description)`.
/// Must match `apps/velo-launcher/src/achievements.rs::CANONICAL_CATALOG_FNV1A_64`.
pub const CANONICAL_CATALOG_FNV1A_64: u64 = 0x9e83_883d_4ad8_ac65;

fn fnv1a_64_update(mut digest: u64, raw_bytes: &[u8]) -> u64 {
    for &byte in raw_bytes {
        digest ^= u64::from(byte);
        digest = digest.wrapping_mul(0x0000_0100_0000_01b3);
    }
    digest
}

fn tier_tag(tier: AchievementTier) -> u8 {
    match tier {
        AchievementTier::Bronze => 0,
        AchievementTier::Silver => 1,
        AchievementTier::Gold => 2,
        AchievementTier::Mythic => 3,
    }
}

/// Computes the deterministic FNV-1a 64-bit parity fingerprint of `BUILTIN_CATALOG`.
pub fn builtin_catalog_fingerprint() -> u64 {
    let mut number: u64 = 0xcbf2_9ce4_8422_2325;
    for item in &BUILTIN_CATALOG {
        number = fnv1a_64_update(number, &item.id.to_le_bytes());
        number = fnv1a_64_update(number, &u32::from(item.gamerscore).to_le_bytes());
        number = fnv1a_64_update(number, &[tier_tag(item.tier), u8::from(item.hidden)]);
        number = fnv1a_64_update(number, &item.max_value.to_le_bytes());
        number = fnv1a_64_update(number, &(item.title.len() as u32).to_le_bytes());
        number = fnv1a_64_update(number, item.title.as_bytes());
        number = fnv1a_64_update(number, &(item.description.len() as u32).to_le_bytes());
        number = fnv1a_64_update(number, item.description.as_bytes());
    }
    number
}

/// Returns whether `title_id` uses the built-in 55-entry catalog.
pub fn is_primary_title(title_id: u32) -> bool {
    PRIMARY_TITLE_IDS.contains(&title_id)
}

/// Active metadata catalog for a title, optionally merged with a user TSV override.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub has_platinum: bool,
    entries: BTreeMap<u32, CatalogEntry>,
}

impl Catalog {
    /// Builds the default catalog for `title_id`, applying an optional TSV override file.
    pub fn for_title(title_id: u32, override_tsv: Option<&Path>) -> Self {
        let mut catalog = if is_primary_title(title_id) {
            Self::builtin_primary()
        } else {
            Self {
                has_platinum: false,
                entries: BTreeMap::new(),
            }
        };
        if let Some(file_path) = override_tsv
            && let Ok(contents) = fs::read_to_string(file_path)
        {
            catalog.apply_tsv(&contents);
        }
        catalog
    }

    pub fn builtin_primary() -> Self {
        let mut entries = BTreeMap::new();
        for item in BUILTIN_CATALOG {
            entries.insert(
                item.id,
                CatalogEntry {
                    id: item.id,
                    title: item.title.to_owned(),
                    description: item.description.to_owned(),
                    gamerscore: item.gamerscore,
                    tier: item.tier,
                    max_value: item.max_value,
                    hidden: item.hidden,
                },
            );
        }
        Self {
            has_platinum: true,
            entries,
        }
    }

    /// Parses a tab-separated override file:
    /// `id\ttitle\tdescription[\tgamerscore[\ttier[\thidden[\tmax_value]]]]`
    pub fn apply_tsv(&mut self, contents: &str) {
        for raw_line in contents.lines() {
            let text_line = raw_line.trim_start_matches('\u{feff}').trim();
            if text_line.is_empty() || text_line.starts_with('#') {
                continue;
            }
            let columns: Vec<&str> = text_line.split('\t').collect();
            if columns.len() < 2 {
                continue;
            }
            let Ok(identifier) = columns[0].trim().parse::<u32>() else {
                continue; // Skips header rows such as `id\ttitle\tdescription`.
            };
            if identifier == 0 || identifier > 4096 {
                continue;
            }
            let title = columns[1].trim();
            if title.is_empty() {
                continue;
            }
            let descriptor = columns.get(2).map(|column| column.trim()).unwrap_or("");
            let existing = self.entries.get(&identifier).cloned();
            let gamerscore = columns
                .get(3)
                .and_then(|column| column.trim().parse::<u16>().ok())
                .or_else(|| {
                    existing
                        .as_ref()
                        .map(|this_existing| this_existing.gamerscore)
                })
                .unwrap_or(0);
            let tier = columns
                .get(4)
                .and_then(|column| parse_tier(column))
                .or_else(|| existing.as_ref().map(|this_existing| this_existing.tier))
                .unwrap_or(AchievementTier::Bronze);
            let hidden = columns
                .get(5)
                .and_then(|column| parse_bool(column))
                .or_else(|| existing.as_ref().map(|this_existing| this_existing.hidden))
                .unwrap_or(false);
            let maximum_value = columns
                .get(6)
                .and_then(|column| column.trim().parse::<u32>().ok())
                .filter(|&item| item > 0)
                .or_else(|| {
                    existing
                        .as_ref()
                        .map(|this_existing| this_existing.max_value)
                })
                .unwrap_or(1);
            let description = if descriptor.is_empty() {
                existing
                    .map(|this_existing| this_existing.description)
                    .unwrap_or_else(|| "Unlocked via title progress.".to_owned())
            } else {
                descriptor.to_owned()
            };
            self.entries.insert(
                identifier,
                CatalogEntry {
                    id: identifier,
                    title: title.to_owned(),
                    description,
                    gamerscore,
                    tier,
                    max_value: maximum_value,
                    hidden,
                },
            );
            if identifier == PLATINUM_ID {
                self.has_platinum = true;
            }
        }
    }

    pub fn get(&self, identifier: u32) -> Option<&CatalogEntry> {
        self.entries.get(&identifier)
    }

    /// Resolves metadata for `id`, synthesizing a clean generic fallback for unknown titles/IDs.
    pub fn resolve(&self, identifier: u32) -> CatalogEntry {
        if let Some(located) = self.entries.get(&identifier) {
            return located.clone();
        }
        CatalogEntry {
            id: identifier,
            title: format!("Achievement #{identifier}"),
            description: "Unlocked via title progress.".to_owned(),
            gamerscore: 0,
            tier: AchievementTier::Bronze,
            max_value: 1,
            hidden: false,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &CatalogEntry> {
        self.entries.values()
    }

    pub fn base_total_count(&self) -> u16 {
        if self.has_platinum {
            BASE_COUNT as u16
        } else {
            self.entries
                .keys()
                .filter(|&&lookup_key| lookup_key != PLATINUM_ID)
                .count() as u16
        }
    }

    pub fn total_gamerscore(&self) -> u32 {
        self.entries
            .values()
            .filter(|record| record.id != PLATINUM_ID)
            .map(|record| u32::from(record.gamerscore))
            .sum()
    }
}

fn parse_tier(contents: &str) -> Option<AchievementTier> {
    match contents.trim().to_ascii_lowercase().as_str() {
        "bronze" | "standard" | "common" => Some(AchievementTier::Bronze),
        "silver" => Some(AchievementTier::Silver),
        "gold" | "rare" => Some(AchievementTier::Gold),
        "mythic" | "platinum" => Some(AchievementTier::Mythic),
        _ => None,
    }
}

fn parse_bool(contents: &str) -> Option<bool> {
    match contents.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "hidden" | "secret" => Some(true),
        "0" | "false" | "no" | "off" | "visible" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_catalog_has_55_entries_1000g_and_verified_max_values() {
        let cat = Catalog::builtin_primary();
        assert_eq!(cat.entries.len(), 55);
        assert!(cat.has_platinum);
        for index in 1..=BASE_COUNT {
            assert!(cat.get(index).is_some(), "missing base id {index}");
        }
        let plat = cat.get(PLATINUM_ID).expect("missing platinum id 1000");
        assert_eq!(plat.gamerscore, 0);
        assert_eq!(plat.tier, AchievementTier::Mythic);
        assert_eq!(plat.max_value, BASE_COUNT);
        assert_eq!(cat.total_gamerscore(), 1000);

        let verified_targets: &[(u32, u32)] = &[
            (13, 100),
            (14, 250),
            (15, 9),
            (16, 42),
            (17, 14),
            (18, 20),
            (24, 8),
            (27, 18),
            (29, 3),
            (30, 100),
            (31, 50),
            (34, 100),
            (39, 5),
            (41, 52),
            (42, 9),
            (47, 500),
            (51, 250_000),
            (52, 100_000),
            (53, 8),
            (54, 10),
        ];
        for &(identifier, expected_maximum) in verified_targets {
            assert_eq!(
                cat.get(identifier).unwrap().max_value,
                expected_maximum,
                "id {identifier}"
            );
        }
    }

    #[test]
    fn canonical_catalog_parity_fingerprint_and_tier_sums() {
        let mut bronze_count = 0usize;
        let mut silver_count = 0usize;
        let mut gold_count = 0usize;
        let mut mythic_count = 0usize;
        let mut bronze_gs = 0u32;
        let mut silver_gs = 0u32;
        let mut gold_gs = 0u32;
        let mut mythic_gs = 0u32;

        for item in &BUILTIN_CATALOG {
            match item.tier {
                AchievementTier::Bronze => {
                    bronze_count += 1;
                    bronze_gs += u32::from(item.gamerscore);
                }
                AchievementTier::Silver => {
                    silver_count += 1;
                    silver_gs += u32::from(item.gamerscore);
                }
                AchievementTier::Gold => {
                    gold_count += 1;
                    gold_gs += u32::from(item.gamerscore);
                }
                AchievementTier::Mythic => {
                    mythic_count += 1;
                    mythic_gs += u32::from(item.gamerscore);
                }
            }
        }

        assert_eq!(
            (bronze_count, silver_count, gold_count, mythic_count),
            (46, 6, 2, 1)
        );
        assert_eq!(
            (gold_gs, silver_gs, bronze_gs, mythic_gs),
            (200, 240, 560, 0)
        );
        assert_eq!(gold_gs + silver_gs + bronze_gs + mythic_gs, 1000);
        assert_eq!(
            builtin_catalog_fingerprint(),
            CANONICAL_CATALOG_FNV1A_64,
            "engine BUILTIN_CATALOG drifted from canonical parity fingerprint"
        );
    }

    #[test]
    fn unknown_title_falls_back_and_tsv_overrides_apply() {
        let mut cat = Catalog::for_title(0x1234_5678, None);
        assert!(!cat.has_platinum);
        let generic = cat.resolve(7);
        assert_eq!(generic.title, "Achievement #7");
        assert_eq!(generic.max_value, 1);

        cat.apply_tsv("id\ttitle\tdescription\tgamerscore\ttier\thidden\tmax_value\n7\tCustom Title\tCustom desc\t25\tgold\ttrue\t12\n");
        let overridden = cat.resolve(7);
        assert_eq!(overridden.title, "Custom Title");
        assert_eq!(overridden.description, "Custom desc");
        assert_eq!(overridden.gamerscore, 25);
        assert_eq!(overridden.tier, AchievementTier::Gold);
        assert!(overridden.hidden);
        assert_eq!(overridden.max_value, 12);
    }
}
