//! Offline achievements store, clean-room 55-entry catalog, monotonic multi-source progress
//! importer, timestamped backup-reset, and external achievement DLL detector.

use crate::{atomic, clean, discover, inside, mods::ModInventory, no_link, read, saves};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::time::SystemTime;
use std::time::UNIX_EPOCH;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

pub const SCHEMA_VERSION: u32 = 1;
pub const PLATINUM_ID: u32 = 1000;
pub const BASE_ACHIEVEMENT_COUNT: usize = 54;
pub const TOTAL_GAMERSCORE: u32 = 1000;

/// Known external achievement overlay/notifier DLL filenames (matched case-insensitively).
pub const EXTERNAL_ACHIEVEMENT_DLLS: &[&str] = &[
    "achievements.dll",
    "achievements-with-graphics.dll",
    "local_achievements.dll",
    "vicetrack.dll",
    "rage9_ach_notifier.dll",
    "meritline.dll",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TrophyTier {
    Bronze,
    Silver,
    Gold,
    Mythic,
}

impl TrophyTier {
    pub fn label(self) -> &'static str {
        match self {
            TrophyTier::Bronze => "Bronze",
            TrophyTier::Silver => "Silver",
            TrophyTier::Gold => "Gold",
            TrophyTier::Mythic => "Mythic",
        }
    }

    pub fn parse(contents: &str) -> Option<Self> {
        match contents.trim().to_ascii_lowercase().as_str() {
            "bronze" => Some(TrophyTier::Bronze),
            "silver" => Some(TrophyTier::Silver),
            "gold" => Some(TrophyTier::Gold),
            "mythic" | "platinum" => Some(TrophyTier::Mythic),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticCatalogEntry {
    pub id: u32,
    pub title: &'static str,
    pub description: &'static str,
    pub gamerscore: u32,
    pub tier: TrophyTier,
    pub hidden: bool,
    pub max_value: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub id: u32,
    pub title: String,
    pub description: String,
    pub gamerscore: u32,
    pub tier: TrophyTier,
    pub hidden: bool,
    pub max_value: u32,
}

impl From<StaticCatalogEntry> for CatalogEntry {
    fn from(record: StaticCatalogEntry) -> Self {
        Self {
            id: record.id,
            title: record.title.into(),
            description: record.description.into(),
            gamerscore: record.gamerscore,
            tier: record.tier,
            hidden: record.hidden,
            max_value: record.max_value,
        }
    }
}

const fn entry(
    identifier: u32,
    title: &'static str,
    description: &'static str,
    gamerscore: u32,
    tier: TrophyTier,
    hidden: bool,
    maximum_value: u32,
) -> StaticCatalogEntry {
    StaticCatalogEntry {
        id: identifier,
        title,
        description,
        gamerscore,
        tier,
        hidden,
        max_value: maximum_value,
    }
}

/// Clean-room 55-entry catalog (`1..=54` base achievements totaling 1000G + synthetic `1000` Mythic),
/// matching verified `max_value` progression targets.
pub const BUILTIN_CATALOG: [StaticCatalogEntry; 55] = [
    entry(
        1,
        "Keys Arrival",
        "Complete the opening story sequence in Leonida.",
        10,
        TrophyTier::Bronze,
        true,
        1,
    ),
    entry(
        2,
        "Fresh Out of Parole",
        "Reunite and establish a foothold on the coast.",
        10,
        TrophyTier::Bronze,
        true,
        1,
    ),
    entry(
        3,
        "First Score",
        "Pull off your first major job together.",
        10,
        TrophyTier::Bronze,
        true,
        1,
    ),
    entry(
        4,
        "Vice Lights",
        "Reach the Vice City chapter of the story.",
        10,
        TrophyTier::Bronze,
        true,
        1,
    ),
    entry(
        5,
        "Low Tide, High Stakes",
        "Finish the Grassrivers story arc.",
        15,
        TrophyTier::Bronze,
        true,
        1,
    ),
    entry(
        6,
        "Port Authority",
        "Complete the Port Gellhorn story chapter.",
        15,
        TrophyTier::Bronze,
        true,
        1,
    ),
    entry(
        7,
        "Into the Hills",
        "Complete the Mount Kalaga story chapter.",
        15,
        TrophyTier::Bronze,
        true,
        1,
    ),
    entry(
        8,
        "Neon Fallout",
        "Survive the mid-story turning point.",
        15,
        TrophyTier::Bronze,
        true,
        1,
    ),
    entry(
        9,
        "All Bets In",
        "Complete the penultimate heist setup.",
        15,
        TrophyTier::Bronze,
        true,
        1,
    ),
    entry(
        10,
        "Heat Wave",
        "Escape the state-wide crackdown.",
        15,
        TrophyTier::Bronze,
        true,
        1,
    ),
    entry(
        11,
        "Point of No Return",
        "Lock in your plan for the final job.",
        15,
        TrophyTier::Bronze,
        true,
        1,
    ),
    entry(
        12,
        "Sunset Over Vice",
        "Complete the main story finale.",
        100,
        TrophyTier::Gold,
        true,
        1,
    ),
    entry(
        13,
        "State Champion",
        "Reach 100% total game completion across Leonida.",
        100,
        TrophyTier::Gold,
        false,
        100,
    ),
    entry(
        14,
        "Daredevil Circuit",
        "Complete all 250 stunt challenges across the state.",
        40,
        TrophyTier::Silver,
        false,
        250,
    ),
    entry(
        15,
        "Jack of All Trades",
        "Try all 9 distinct recreation and side activity types.",
        15,
        TrophyTier::Bronze,
        false,
        9,
    ),
    entry(
        16,
        "Deadeye Discipline",
        "Clear all 42 shooting range drills.",
        15,
        TrophyTier::Bronze,
        false,
        42,
    ),
    entry(
        17,
        "Airspace Ace",
        "Win all 14 drone race courses.",
        15,
        TrophyTier::Bronze,
        false,
        14,
    ),
    entry(
        18,
        "Street Legend",
        "Finish first in 20 sanctioned street and off-road races.",
        15,
        TrophyTier::Bronze,
        false,
        20,
    ),
    entry(
        19,
        "Clean Getaway",
        "Lose a maximum-level police pursuit.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        20,
        "Two-Lane Drift",
        "Hold a clean continuous drift at high speed.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        21,
        "Full Throttle",
        "Reach top speed in a tuned performance car.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        22,
        "Coastal Flyer",
        "Pilot an aircraft cleanly under key bridges.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        23,
        "Deep Water",
        "Explore the reefs and wrecks off the Leonida Keys.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        24,
        "Local Legends",
        "Complete all 8 stranger storylines across Leonida.",
        40,
        TrophyTier::Silver,
        false,
        8,
    ),
    entry(
        25,
        "Good Samaritan",
        "Step in to resolve a roadside world encounter.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        26,
        "Night Owl",
        "Visit a club and take in a full late-night set.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        27,
        "Inner Calm",
        "Discover and complete all 18 meditation spots.",
        15,
        TrophyTier::Bronze,
        false,
        18,
    ),
    entry(
        28,
        "Picture Perfect",
        "Capture and save a scenic shot with Photo Studio.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        29,
        "Full Deck",
        "Assemble all 3 collectible card sets.",
        15,
        TrophyTier::Bronze,
        false,
        3,
    ),
    entry(
        30,
        "Checked In Everywhere",
        "Log in at all 100 social check-in landmarks.",
        40,
        TrophyTier::Silver,
        false,
        100,
    ),
    entry(
        31,
        "Challenge Accepted",
        "Complete 50 gameplay and mastery challenges.",
        40,
        TrophyTier::Silver,
        false,
        50,
    ),
    entry(
        32,
        "Custom Ride",
        "Fully upgrade a personal vehicle at a mod shop.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        33,
        "Fresh Fit",
        "Assemble a custom outfit across every apparel slot.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        34,
        "Motorhead",
        "Drive 100 unique vehicle models across Leonida.",
        15,
        TrophyTier::Bronze,
        false,
        100,
    ),
    entry(
        35,
        "Open Water",
        "Cross the channel on a personal watercraft.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        36,
        "Swamp Runner",
        "Navigate the wetlands at speed in an airboat.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        37,
        "Backcountry Tracker",
        "Observe rare wildlife in the northern wilds.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        38,
        "Silent Approach",
        "Clear an enemy compound without tripping an alarm.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        39,
        "Vault Cracker",
        "Crack all 5 regional bank vaults.",
        15,
        TrophyTier::Bronze,
        false,
        5,
    ),
    entry(
        40,
        "High Roller",
        "Win a big payout at a local wagering venue.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        41,
        "Cartographer",
        "Reveal all 52 map regions across Leonida.",
        40,
        TrophyTier::Silver,
        false,
        52,
    ),
    entry(
        42,
        "Turf Cleared",
        "Shut down all 9 rival gang operations.",
        40,
        TrophyTier::Silver,
        false,
        9,
    ),
    entry(
        43,
        "Partner Sync",
        "Execute a seamless dual-character takedown.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        44,
        "Bounty Hunter",
        "Bring in a high-value bail target alive.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        45,
        "Off the Grid",
        "Evade search helicopters from the wilderness.",
        10,
        TrophyTier::Bronze,
        true,
        1,
    ),
    entry(
        46,
        "Urban Legend",
        "Uncover a hidden Leonida urban myth encounter.",
        10,
        TrophyTier::Bronze,
        true,
        1,
    ),
    entry(
        47,
        "Crossroads",
        "Reach 500 cumulative world reputation choices.",
        20,
        TrophyTier::Bronze,
        false,
        500,
    ),
    entry(
        48,
        "Air Support",
        "Land a helicopter on a downtown skyscraper pad.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        49,
        "Precision Driver",
        "Finish a timed point-to-point run with zero collisions.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        50,
        "Arsenal Ready",
        "Customize a full loadout with optics and grips.",
        10,
        TrophyTier::Bronze,
        false,
        1,
    ),
    entry(
        51,
        "Dirty Money",
        "Collect 250,000 in marked bills.",
        15,
        TrophyTier::Bronze,
        false,
        250_000,
    ),
    entry(
        52,
        "Big Spender",
        "Spend 100,000 across shops and services.",
        15,
        TrophyTier::Bronze,
        false,
        100_000,
    ),
    entry(
        53,
        "Real Estate Mogul",
        "Acquire all 8 purchasable garages.",
        15,
        TrophyTier::Bronze,
        false,
        8,
    ),
    entry(
        54,
        "Scooter Duo",
        "Cruise 10 miles alongside your partner on scooters.",
        10,
        TrophyTier::Bronze,
        false,
        10,
    ),
    entry(
        PLATINUM_ID,
        "King of Leonida",
        "Unlock all 54 base achievements.",
        0,
        TrophyTier::Mythic,
        false,
        54,
    ),
];

/// Canonical FNV-1a 64-bit parity fingerprint over all 55 built-in catalog entries
/// `(id, gamerscore, tier, hidden, max_value, title, description)`.
/// Must match `crates/velo-hle/src/achievements/catalog.rs::CANONICAL_CATALOG_FNV1A_64`.
pub const CANONICAL_CATALOG_FNV1A_64: u64 = 0x9e83_883d_4ad8_ac65;

fn fnv1a_64_update(mut digest: u64, raw_bytes: &[u8]) -> u64 {
    for &byte in raw_bytes {
        digest ^= u64::from(byte);
        digest = digest.wrapping_mul(0x0000_0100_0000_01b3);
    }
    digest
}

fn tier_tag(tier: TrophyTier) -> u8 {
    match tier {
        TrophyTier::Bronze => 0,
        TrophyTier::Silver => 1,
        TrophyTier::Gold => 2,
        TrophyTier::Mythic => 3,
    }
}

/// Computes the deterministic FNV-1a 64-bit parity fingerprint of `BUILTIN_CATALOG`.
pub fn builtin_catalog_fingerprint() -> u64 {
    let mut number: u64 = 0xcbf2_9ce4_8422_2325;
    for item in &BUILTIN_CATALOG {
        number = fnv1a_64_update(number, &item.id.to_le_bytes());
        number = fnv1a_64_update(number, &item.gamerscore.to_le_bytes());
        number = fnv1a_64_update(number, &[tier_tag(item.tier), u8::from(item.hidden)]);
        number = fnv1a_64_update(number, &item.max_value.to_le_bytes());
        number = fnv1a_64_update(number, &(item.title.len() as u32).to_le_bytes());
        number = fnv1a_64_update(number, item.title.as_bytes());
        number = fnv1a_64_update(number, &(item.description.len() as u32).to_le_bytes());
        number = fnv1a_64_update(number, item.description.as_bytes());
    }
    number
}

fn default_schema() -> u32 {
    SCHEMA_VERSION
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AchievementEntry {
    pub percent: u8,
    #[serde(default)]
    pub unlocked_at: Option<i64>,
    #[serde(default)]
    pub imported: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AchievementStore {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default)]
    pub title_id: String,
    #[serde(default)]
    pub seeded_quiet_import: bool,
    #[serde(default)]
    pub entries: BTreeMap<String, AchievementEntry>,
}

impl Default for AchievementStore {
    fn default() -> Self {
        Self {
            schema: SCHEMA_VERSION,
            title_id: String::new(),
            seeded_quiet_import: false,
            entries: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    Ignored,
    Unchanged,
    Added,
    Upgraded,
}

impl AchievementStore {
    pub fn for_title(title_id: &str) -> Self {
        Self {
            schema: SCHEMA_VERSION,
            title_id: title_id.to_ascii_uppercase(),
            seeded_quiet_import: false,
            entries: BTreeMap::new(),
        }
    }

    pub fn entry(&self, identifier: u32) -> Option<&AchievementEntry> {
        self.entries.get(&identifier.to_string())
    }

    pub fn percent(&self, identifier: u32) -> u8 {
        self.entry(identifier)
            .map_or(0, |value| value.percent.min(100))
    }

    pub fn is_unlocked(&self, identifier: u32) -> bool {
        self.percent(identifier) >= 100
    }

    /// Monotonic merge: never downgrades existing progress or discards a known unlock timestamp.
    pub fn merge_entry(
        &mut self,
        identifier: u32,
        percent: u8,
        unlocked_at: Option<i64>,
        imported: bool,
    ) -> MergeOutcome {
        if identifier == 0 || identifier > 4096 {
            return MergeOutcome::Ignored;
        }
        let pct = percent.min(100);
        if pct == 0 {
            return MergeOutcome::Ignored;
        }
        let ts = if pct == 100 {
            unlocked_at.filter(|&this_unlocked_at| this_unlocked_at > 0)
        } else {
            None
        };
        let lookup_key = identifier.to_string();
        match self.entries.get_mut(&lookup_key) {
            None => {
                self.entries.insert(
                    lookup_key,
                    AchievementEntry {
                        percent: pct,
                        unlocked_at: ts,
                        imported,
                    },
                );
                MergeOutcome::Added
            }
            Some(existing) => {
                let old_pct = existing.percent.min(100);
                if pct > old_pct {
                    existing.percent = pct;
                    if pct == 100 {
                        existing.unlocked_at = existing.unlocked_at.or(ts);
                        existing.imported = imported;
                    }
                    MergeOutcome::Upgraded
                } else if pct == 100
                    && old_pct == 100
                    && existing.unlocked_at.is_none()
                    && ts.is_some()
                {
                    existing.unlocked_at = ts;
                    if !imported {
                        existing.imported = false;
                    }
                    MergeOutcome::Upgraded
                } else {
                    MergeOutcome::Unchanged
                }
            }
        }
    }

    /// Auto-synthesize Platinum/Mythic (`id = 1000`) once all 54 base IDs (`1..=54`) reach `100%`.
    /// Returns `true` if Platinum was newly synthesized.
    pub fn synthesize_platinum(&mut self, now_unix: Option<i64>) -> bool {
        let all_base_done =
            (1..=BASE_ACHIEVEMENT_COUNT as u32).all(|index| self.is_unlocked(index));
        if !all_base_done || self.is_unlocked(PLATINUM_ID) {
            return false;
        }
        let all_imported = (1..=BASE_ACHIEVEMENT_COUNT as u32)
            .all(|index| self.entry(index).is_some_and(|value| value.imported));
        let newest_ts = (1..=BASE_ACHIEVEMENT_COUNT as u32)
            .filter_map(|index| self.entry(index).and_then(|value| value.unlocked_at))
            .max();
        let unlocked_at = if all_imported {
            newest_ts
        } else {
            now_unix.or(newest_ts)
        };
        self.entries.insert(
            PLATINUM_ID.to_string(),
            AchievementEntry {
                percent: 100,
                unlocked_at,
                imported: all_imported,
            },
        );
        true
    }

    pub fn base_unlocked_count(&self) -> usize {
        (1..=BASE_ACHIEVEMENT_COUNT as u32)
            .filter(|&index| self.is_unlocked(index))
            .count()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedAchievement {
    pub def: CatalogEntry,
    pub percent: u8,
    pub unlocked_at: Option<i64>,
    pub imported: bool,
}

impl ResolvedAchievement {
    pub fn unlocked(&self) -> bool {
        self.percent >= 100
    }

    pub fn current_count(&self) -> u32 {
        if self.def.id == PLATINUM_ID {
            return ((u64::from(self.percent) * u64::from(self.def.max_value) + 50) / 100)
                .min(u64::from(self.def.max_value)) as u32;
        }
        if self.percent >= 100 {
            self.def.max_value
        } else {
            ((u64::from(self.percent) * u64::from(self.def.max_value) + 50) / 100)
                .min(u64::from(self.def.max_value)) as u32
        }
    }

    pub fn status_text(&self, base_unlocked: usize) -> String {
        if self.unlocked() {
            if let Some(ts) = self.unlocked_at
                && let Some(date) = format_unlocked_date(ts)
            {
                return format!("Unlocked · {date}");
            }
            if self.imported {
                return "Imported".into();
            }
            return "Unlocked".into();
        }
        if self.def.id == PLATINUM_ID {
            let pct = ((base_unlocked * 100) / BASE_ACHIEVEMENT_COUNT).min(99);
            return format!("{base_unlocked} / {BASE_ACHIEVEMENT_COUNT} · {pct}%");
        }
        if self.def.max_value > 1 {
            format!(
                "{} / {} · {}%",
                self.current_count(),
                self.def.max_value,
                self.percent
            )
        } else if self.percent > 0 {
            format!("{}%", self.percent)
        } else {
            "Locked".into()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AchievementsSummary {
    pub base_unlocked: usize,
    pub base_total: usize,
    pub total_unlocked: usize,
    pub total_entries: usize,
    pub gamerscore: u32,
    pub max_gamerscore: u32,
    pub platinum_unlocked: bool,
}

impl AchievementsSummary {
    pub fn percent(&self) -> u32 {
        if self.base_total == 0 {
            0
        } else {
            ((self.base_unlocked as u32 * 100) / self.base_total as u32).min(100)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AchievementsSnapshot {
    pub title_id: String,
    pub store: AchievementStore,
    pub items: Vec<ResolvedAchievement>,
    pub summary: AchievementsSummary,
    pub custom_catalog_loaded: bool,
}

impl Default for AchievementsSnapshot {
    fn default() -> Self {
        build_snapshot(
            discover::UNSET_TITLE_ID,
            AchievementStore::for_title(discover::UNSET_TITLE_ID),
            default_catalog(),
            false,
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSourceReport {
    pub label: String,
    pub path: PathBuf,
    pub added: usize,
    pub upgraded: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportResult {
    pub imported_new: usize,
    pub upgraded: usize,
    pub unchanged: usize,
    pub platinum_unlocked: bool,
    pub sources_scanned: usize,
    pub sources_matched: Vec<ImportSourceReport>,
}

impl ImportResult {
    pub fn total_changed(&self) -> usize {
        self.imported_new + self.upgraded
    }

    pub fn summary_line(&self) -> String {
        if self.total_changed() == 0 {
            if self.sources_scanned == 0 {
                return "No external achievement sources found".into();
            }
            return format!(
                "Already up to date (checked {} source{})",
                self.sources_scanned,
                if self.sources_scanned == 1 { "" } else { "s" }
            );
        }
        let mut names: Vec<&str> = self
            .sources_matched
            .iter()
            .map(|this_sources_matched| this_sources_matched.label.as_str())
            .collect();
        names.dedup();
        let source_text = if names.len() <= 2 {
            names.join(", ")
        } else {
            format!("{}, +{} more", names[..2].join(", "), names.len() - 2)
        };
        let mut pieces = Vec::new();
        if self.imported_new > 0 {
            pieces.push(format!("{} imported", self.imported_new));
        }
        if self.upgraded > 0 {
            pieces.push(format!("{} upgraded", self.upgraded));
        }
        if self.platinum_unlocked {
            pieces.push("King of Leonida unlocked".into());
        }
        format!("{} ({source_text})", pieces.join(" · "))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetResult {
    pub backup_path: Option<PathBuf>,
    pub cleared_entries: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalAchievementMod {
    pub name: String,
    pub display_dir: String,
    pub path: PathBuf,
}

pub fn format_unlocked_date(unix_seconds: i64) -> Option<String> {
    let dt = time::OffsetDateTime::from_unix_timestamp(unix_seconds).ok()?;
    let fmt = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]").ok()?;
    dt.format(&fmt).ok()
}

fn timestamp_slug() -> String {
    let current_time = time::OffsetDateTime::now_utc();
    let fmt =
        time::format_description::parse_borrowed::<2>("[year][month][day]-[hour][minute][second]")
            .unwrap();
    current_time
        .format(&fmt)
        .unwrap_or_else(|_| current_time.unix_timestamp().to_string())
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_secs() as i64)
}

pub fn default_catalog() -> Vec<CatalogEntry> {
    BUILTIN_CATALOG
        .iter()
        .copied()
        .map(CatalogEntry::from)
        .collect()
}

pub fn title_data_dir(root: &Path, title_id: &str) -> Result<PathBuf> {
    let ascii_uppercase = title_id.trim().to_ascii_uppercase();
    ensure!(
        discover::valid_title_id(&ascii_uppercase),
        "Invalid title ID: {title_id}"
    );
    inside(root, Path::new(&format!("data/{ascii_uppercase}")))
}

pub fn store_path(root: &Path, title_id: &str) -> Result<PathBuf> {
    Ok(title_data_dir(root, title_id)?.join("achievements.json"))
}

pub fn mirror_txt_path(root: &Path, title_id: &str) -> Result<PathBuf> {
    Ok(title_data_dir(root, title_id)?.join("achievements.txt"))
}

pub fn catalog_override_path(root: &Path, title_id: &str) -> Result<PathBuf> {
    Ok(title_data_dir(root, title_id)?.join("achievements-catalog.tsv"))
}

/// Detect whether any known external achievement DLL is enabled in `ModInventory`.
pub fn detect_external_achievement_mod(inv: &ModInventory) -> Option<ExternalAchievementMod> {
    for record in &inv.mods {
        if !record.enabled {
            continue;
        }
        let file_name = record
            .path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or(record.name.as_str());
        let lower = file_name.to_ascii_lowercase();
        let lower_name = record.name.to_ascii_lowercase();
        if EXTERNAL_ACHIEVEMENT_DLLS
            .iter()
            .any(|&known| lower == known || lower_name == known)
        {
            return Some(ExternalAchievementMod {
                name: file_name.to_string(),
                display_dir: record.display_dir.clone(),
                path: record.path.clone(),
            });
        }
    }
    None
}

/// Parse an optional `<data>/<title_id>/achievements-catalog.tsv` override and apply it on top of
/// the built-in 55-entry catalog.
///
/// Supported columns (tab-separated, `#` comments and header rows skipped):
/// `id \t title \t description [\t gamerscore [\t tier [\t hidden [\t max_value]]]]`
pub fn load_catalog(root: &Path, title_id: &str) -> (Vec<CatalogEntry>, bool) {
    let mut b_tree_map: BTreeMap<u32, CatalogEntry> = default_catalog()
        .into_iter()
        .map(|item| (item.id, item))
        .collect();
    let Ok(file_path) = catalog_override_path(root, title_id) else {
        return (ordered_catalog(b_tree_map), false);
    };
    let Ok(raw_bytes) = read(&file_path, 2 << 20) else {
        return (ordered_catalog(b_tree_map), false);
    };
    let contents = String::from_utf8_lossy(&raw_bytes);
    let mut loaded_any = false;
    for raw_line in contents
        .strip_prefix('\u{feff}')
        .unwrap_or(&contents)
        .lines()
    {
        let text_line = raw_line.trim();
        if text_line.is_empty() || text_line.starts_with('#') {
            continue;
        }
        let columns: Vec<&str> = text_line.split('\t').map(str::trim).collect();
        if columns.len() < 2 {
            continue;
        }
        let Ok(identifier) = columns[0].parse::<u32>() else {
            continue; // skip header row like "id\ttitle\tdescription"
        };
        if identifier == 0 || identifier > 4096 {
            continue;
        }
        let title = columns[1].to_string();
        if title.is_empty() {
            continue;
        }
        let descriptor = columns.get(2).copied().unwrap_or("").to_string();
        let record = b_tree_map
            .entry(identifier)
            .or_insert_with(|| CatalogEntry {
                id: identifier,
                title: title.clone(),
                description: descriptor.clone(),
                gamerscore: if identifier == PLATINUM_ID { 0 } else { 15 },
                tier: if identifier == PLATINUM_ID {
                    TrophyTier::Mythic
                } else {
                    TrophyTier::Bronze
                },
                hidden: false,
                max_value: 1,
            });
        record.title = title;
        if !descriptor.is_empty() {
            record.description = descriptor;
        }
        if let Some(gs) = columns.get(3).and_then(|column| column.parse::<u32>().ok()) {
            record.gamerscore = gs.min(1000);
        }
        if let Some(tier) = columns.get(4).and_then(|column| TrophyTier::parse(column)) {
            record.tier = tier;
        }
        if let Some(hidden) = columns.get(5).and_then(|column| parse_bool_token(column)) {
            record.hidden = hidden;
        }
        if let Some(maximum_value) = columns.get(6).and_then(|column| column.parse::<u32>().ok()) {
            if maximum_value >= 1 {
                record.max_value = maximum_value;
            }
        }
        loaded_any = true;
    }
    (ordered_catalog(b_tree_map), loaded_any)
}

fn ordered_catalog(mut b_tree_map: BTreeMap<u32, CatalogEntry>) -> Vec<CatalogEntry> {
    let platinum = b_tree_map.remove(&PLATINUM_ID);
    let mut catalog_entries: Vec<CatalogEntry> = b_tree_map.into_values().collect();
    if let Some(this_platinum) = platinum {
        catalog_entries.push(this_platinum);
    }
    catalog_entries
}

fn parse_bool_token(contents: &str) -> Option<bool> {
    match contents.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "hidden" => Some(true),
        "false" | "0" | "no" | "visible" => Some(false),
        _ => None,
    }
}

/// Read `<data>/<title_id>/achievements.json` only (returns empty store if the file does not exist).
fn load_store_json_only(root: &Path, title_id: &str) -> Result<(AchievementStore, bool)> {
    let ascii_uppercase = title_id.trim().to_ascii_uppercase();
    let mut store = AchievementStore::for_title(&ascii_uppercase);
    let json_path = store_path(root, &ascii_uppercase)?;
    if json_path.is_file() {
        let raw_bytes = read(&json_path, 4 << 20)?;
        let parsed: AchievementStore =
            serde_json::from_slice(&raw_bytes).context("parse achievements.json")?;
        store.schema = if parsed.schema == 0 {
            SCHEMA_VERSION
        } else {
            parsed.schema
        };
        store.title_id = if parsed.title_id.is_empty() {
            ascii_uppercase.clone()
        } else {
            parsed.title_id
        };
        store.seeded_quiet_import = parsed.seeded_quiet_import;
        for (k, v) in parsed.entries {
            if let Ok(number_id) = k.trim().parse::<u32>() {
                store.merge_entry(number_id, v.percent, v.unlocked_at, v.imported);
            }
        }
        Ok((store, true))
    } else {
        Ok((store, false))
    }
}

/// Read `<data>/<title_id>/achievements.json`, falling back (read-only) to sibling
/// `<data>/<title_id>/achievements.txt` if JSON has not been written yet.
pub fn load_store(root: &Path, title_id: &str) -> Result<AchievementStore> {
    let ascii_uppercase = title_id.trim().to_ascii_uppercase();
    let (mut store, had_json) = load_store_json_only(root, &ascii_uppercase)?;
    if !had_json {
        // Seed in-memory view from sibling LarpCity achievements.txt if present
        let txt_path = mirror_txt_path(root, &ascii_uppercase)?;
        if txt_path.is_file()
            && let Ok(raw_bytes) = read(&txt_path, 1 << 20)
        {
            for (ach_id, pct, ts) in parse_text_progress(&raw_bytes) {
                store.merge_entry(ach_id, pct, ts, true);
            }
        }
    }
    store.synthesize_platinum(None);
    Ok(store)
}

/// Atomically persist `<data>/<title_id>/achievements.json` (auto-synthesizing Platinum `1000`
/// when `1..=54` are all 100%) and mirror `<data>/<title_id>/achievements.txt`.
pub fn save_store(root: &Path, title_id: &str, store: &mut AchievementStore) -> Result<()> {
    let ascii_uppercase = title_id.trim().to_ascii_uppercase();
    let folder = title_data_dir(root, &ascii_uppercase)?;
    clean(&folder)?;
    fs::create_dir_all(&folder)?;
    no_link(&folder)?;

    store.schema = SCHEMA_VERSION;
    if store.title_id.is_empty() {
        store.title_id = ascii_uppercase.clone();
    }
    store.synthesize_platinum(Some(unix_now()));

    let json_path = folder.join("achievements.json");
    let mut raw_bytes = serde_json::to_vec_pretty(store)?;
    raw_bytes.push(b'\n');
    atomic(&json_path, &raw_bytes)?;

    // Mirror LarpCity / AmericasLauncher compatible achievements.txt (`<id>\t<percent>`)
    let mut numeric: Vec<(u32, u8)> = store
        .entries
        .iter()
        .filter_map(|(k, v)| {
            let number = k.parse::<u32>().ok()?;
            ((1..=BASE_ACHIEVEMENT_COUNT as u32).contains(&number) && v.percent > 0)
                .then_some((number, v.percent.min(100)))
        })
        .collect();
    numeric.sort_by_key(|&(identifier, _)| identifier);
    let mut txt = String::new();
    for (ach_id, pct) in numeric {
        txt.push_str(&format!("{ach_id}\t{pct}\n"));
    }
    let txt_path = folder.join("achievements.txt");
    atomic(&txt_path, txt.as_bytes())?;
    Ok(())
}

/// Load full `AchievementsSnapshot` (catalog + store + summary) for the launcher UI.
pub fn load_snapshot(root: &Path, title_id: &str) -> AchievementsSnapshot {
    let identifier = if discover::valid_title_id(title_id) {
        title_id.to_ascii_uppercase()
    } else {
        discover::UNSET_TITLE_ID.to_string()
    };
    let (catalog, custom_catalog_loaded) = load_catalog(root, &identifier);
    let store =
        load_store(root, &identifier).unwrap_or_else(|_| AchievementStore::for_title(&identifier));
    build_snapshot(&identifier, store, catalog, custom_catalog_loaded)
}

fn build_snapshot(
    title_id: &str,
    store: AchievementStore,
    mut catalog: Vec<CatalogEntry>,
    custom_catalog_loaded: bool,
) -> AchievementsSnapshot {
    let known: BTreeSet<u32> = catalog.iter().map(|this_catalog| this_catalog.id).collect();
    let mut extra_ids: Vec<u32> = store
        .entries
        .keys()
        .filter_map(|lookup_key| lookup_key.parse::<u32>().ok())
        .filter(|identifier| !known.contains(identifier))
        .collect();
    extra_ids.sort_unstable();
    for extra_id in extra_ids {
        catalog.push(CatalogEntry {
            id: extra_id,
            title: format!("Achievement #{extra_id}"),
            description: "Tracked offline progress.".into(),
            gamerscore: 0,
            tier: TrophyTier::Bronze,
            hidden: false,
            max_value: 1,
        });
    }

    let mut base_unlocked = 0usize;
    let mut base_total = 0usize;
    let mut total_unlocked = 0usize;
    let mut gamerscore = 0u32;
    let mut maximum_gamerscore = 0u32;
    let mut platinum_unlocked = false;

    let mut items = Vec::with_capacity(catalog.len());
    for definition in catalog {
        let ent = store.entry(definition.id);
        let percent = ent.map_or(0, |this_ent| this_ent.percent.min(100));
        let unlocked = percent >= 100;
        if definition.id == PLATINUM_ID {
            platinum_unlocked = unlocked;
        } else if (1..=BASE_ACHIEVEMENT_COUNT as u32).contains(&definition.id) {
            base_total += 1;
            if unlocked {
                base_unlocked += 1;
            }
        }
        if unlocked {
            total_unlocked += 1;
            gamerscore = gamerscore.saturating_add(definition.gamerscore);
        }
        maximum_gamerscore = maximum_gamerscore.saturating_add(definition.gamerscore);
        items.push(ResolvedAchievement {
            def: definition,
            percent,
            unlocked_at: ent.and_then(|this_ent| this_ent.unlocked_at),
            imported: ent.is_some_and(|this_ent| this_ent.imported),
        });
    }

    // Recompute synthetic Platinum progress percentage for display while locked
    if !platinum_unlocked
        && let Some(plat) = items.iter_mut().find(|item| item.def.id == PLATINUM_ID)
    {
        plat.percent = ((base_unlocked * 100) / BASE_ACHIEVEMENT_COUNT.max(1)).min(99) as u8;
    }

    let summary = AchievementsSummary {
        base_unlocked,
        base_total,
        total_unlocked,
        total_entries: items.len(),
        gamerscore,
        max_gamerscore: maximum_gamerscore,
        platinum_unlocked,
    };

    AchievementsSnapshot {
        title_id: title_id.to_string(),
        store,
        items,
        summary,
        custom_catalog_loaded,
    }
}

/// Safe reset: atomically backs up existing `achievements.json` to
/// `<data>/<title_id>/achievements-backup-<timestamp>.json` before clearing progress.
pub fn reset_progress_with_backup(root: &Path, title_id: &str) -> Result<ResetResult> {
    let ascii_uppercase = title_id.trim().to_ascii_uppercase();
    let folder = title_data_dir(root, &ascii_uppercase)?;
    clean(&folder)?;
    fs::create_dir_all(&folder)?;
    no_link(&folder)?;

    let existing_store = load_store(root, &ascii_uppercase)?;
    let cleared_entries = existing_store.entries.len();

    let json_path = folder.join("achievements.json");
    let backup_path = if json_path.is_file() {
        let raw_value = read(&json_path, 4 << 20)?;
        let slug = timestamp_slug();
        let mut option = folder.join(format!("achievements-backup-{slug}.json"));
        let mut sequence = 1u32;
        while option.exists() {
            option = folder.join(format!("achievements-backup-{slug}-{sequence}.json"));
            sequence += 1;
        }
        atomic(&option, &raw_value)?;
        Some(option)
    } else if cleared_entries > 0 {
        let slug = timestamp_slug();
        let option = folder.join(format!("achievements-backup-{slug}.json"));
        let mut vec_pretty = serde_json::to_vec_pretty(&existing_store)?;
        vec_pretty.push(b'\n');
        atomic(&option, &vec_pretty)?;
        Some(option)
    } else {
        None
    };

    let mut renewed = AchievementStore::for_title(&ascii_uppercase);
    save_store(root, &ascii_uppercase, &mut renewed)?;
    Ok(ResetResult {
        backup_path,
        cleared_entries,
    })
}

/// Auto-scan and monotonically merge achievement progress from:
/// 1. Sibling LarpCity `<data>/<title_id>/achievements.txt` (+ sibling installs & runner AppData)
/// 2. `%LOCALAPPDATA%\GTA VI Achievements Enhanced`
/// 3. `%LOCALAPPDATA%\ViceTrack`
/// 4. SumoNoir-Achievements data folders + `<root>\mods\`, `<root>\bin\mods\`, and `%LOCALAPPDATA%\velo\mods\`
///
/// Never downgrades existing progress. Persists atomically if any entry was added or upgraded
/// (or if `achievements.json` does not exist yet and imported entries were merged).
pub fn import_external_progress(
    root: &Path,
    title_id: &str,
    local_app_data: Option<&Path>,
) -> Result<ImportResult> {
    let ascii_uppercase = title_id.trim().to_ascii_uppercase();
    ensure!(
        discover::valid_title_id(&ascii_uppercase),
        "Invalid title ID: {title_id}"
    );

    let (mut store, had_json_before) = load_store_json_only(root, &ascii_uppercase)?;
    let had_platinum_before = store.is_unlocked(PLATINUM_ID);

    let candidates = collect_import_sources(root, &ascii_uppercase, local_app_data);
    let mut visited = BTreeSet::new();
    // Avoid importing our own achievements.json as an external source
    if let Ok(own_json) = store_path(root, &ascii_uppercase)
        && let Ok(ident) = saves::canonical_identity(&own_json)
    {
        visited.insert(ident);
    }

    let mut result = ImportResult::default();
    for (label, file_path) in candidates {
        if !file_path.is_file() || no_link(&file_path).is_err() {
            continue;
        }
        let Ok(ident) = saves::canonical_identity(&file_path) else {
            continue;
        };
        if !visited.insert(ident) {
            continue;
        }
        let Ok(raw_bytes) = read(&file_path, 4 << 20) else {
            continue;
        };
        let parsed = parse_external_progress_file(&file_path, &raw_bytes);
        result.sources_scanned += 1;
        if parsed.is_empty() {
            continue;
        }
        let mut added = 0usize;
        let mut upgraded = 0usize;
        for (ach_id, pct, ts) in parsed {
            match store.merge_entry(ach_id, pct, ts, true) {
                MergeOutcome::Added => {
                    added += 1;
                    result.imported_new += 1;
                }
                MergeOutcome::Upgraded => {
                    upgraded += 1;
                    result.upgraded += 1;
                }
                MergeOutcome::Unchanged => {
                    result.unchanged += 1;
                }
                MergeOutcome::Ignored => {}
            }
        }
        if added > 0 || upgraded > 0 {
            result.sources_matched.push(ImportSourceReport {
                label,
                path: file_path,
                added,
                upgraded,
            });
        }
    }

    let newly_platinum = store.synthesize_platinum(None) && !had_platinum_before;
    result.platinum_unlocked = newly_platinum;

    if result.total_changed() > 0 || (!had_json_before && !store.entries.is_empty()) {
        store.seeded_quiet_import = true;
        save_store(root, &ascii_uppercase, &mut store)?;
    }

    Ok(result)
}

fn collect_import_sources(
    root: &Path,
    title_id: &str,
    local_app_data: Option<&Path>,
) -> Vec<(String, PathBuf)> {
    let mut output = Vec::new();

    // 1a. Current install's sibling LarpCity achievements.txt
    if let Ok(txt) = mirror_txt_path(root, title_id)
        && txt.is_file()
    {
        output.push(("LarpCity achievements.txt".into(), txt));
    }

    // 1b. Sibling install folders next to root
    if let Some(parent) = root.parent()
        && let Ok(entries) = fs::read_dir(parent)
    {
        for record in entries.flatten() {
            let path_result = record.path();
            if path_result == root || !path_result.is_dir() {
                continue;
            }
            let folder = record.file_name().to_string_lossy().into_owned();
            for fname in ["achievements.json", "achievements.txt"] {
                let cand = path_result.join(format!("data/{title_id}/{fname}"));
                if cand.is_file() {
                    output.push((format!("Sibling ({folder})"), cand));
                }
            }
        }
    }

    // 1c. %LOCALAPPDATA% sibling runner data folders
    if let Some(local) = local_app_data {
        for sub in [
            "velo",
            "larp",
            "larp-more-better",
            "LarpMoreBetter",
            "larp-epoch3-frontier",
        ] {
            for fname in ["achievements.json", "achievements.txt"] {
                let cand = local.join(sub).join(format!("data/{title_id}/{fname}"));
                if cand.is_file() {
                    output.push((format!("AppData ({sub})"), cand));
                }
            }
        }

        // 2. %LOCALAPPDATA%\GTA VI Achievements Enhanced
        scan_external_mod_dir(
            &local.join("GTA VI Achievements Enhanced"),
            "Achievements Enhanced",
            2,
            &mut output,
        );

        // 3. %LOCALAPPDATA%\ViceTrack
        scan_external_mod_dir(&local.join("ViceTrack"), "ViceTrack", 2, &mut output);

        // 4a. SumoNoir-Achievements & community AppData folders
        for (folder_name, label) in [
            ("SumoNoir-Achievements", "SumoNoir"),
            ("SumoNoir Achievements", "SumoNoir"),
            ("SumoNoir", "SumoNoir"),
            ("Meritline", "Meritline"),
            ("local-achievements", "Local Achievements"),
            ("GTA VI Achievements", "SumoNoir"),
        ] {
            scan_external_mod_dir(&local.join(folder_name), label, 2, &mut output);
        }

        // 4b. %LOCALAPPDATA%\velo\mods\ sibling files
        scan_mods_progress_dir(
            &local.join("velo").join("mods"),
            "AppData mods",
            &mut output,
        );
    }

    // 4c. <root>\mods\ and <root>\bin\mods\ sibling files
    scan_mods_progress_dir(&root.join("mods"), "mods folder", &mut output);
    scan_mods_progress_dir(
        &root.join("bin").join("mods"),
        "bin\\mods folder",
        &mut output,
    );

    output
}

fn scan_external_mod_dir(
    folder: &Path,
    label: &str,
    maximum_depth: usize,
    output: &mut Vec<(String, PathBuf)>,
) {
    if !folder.is_dir() || no_link(folder).is_err() {
        return;
    }
    let mut stack = vec![(folder.to_path_buf(), 0usize)];
    while let Some((current, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&current) else {
            continue;
        };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for record in entries {
            let path_result = record.path();
            let Ok(ft) = record.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if depth < maximum_depth {
                    stack.push((path_result, depth + 1));
                }
            } else if ft.is_file() && is_candidate_progress_file(&path_result, false) {
                output.push((label.to_string(), path_result));
            }
        }
    }
}

fn scan_mods_progress_dir(folder: &Path, label: &str, output: &mut Vec<(String, PathBuf)>) {
    if !folder.is_dir() || no_link(folder).is_err() {
        return;
    }
    let Ok(rd) = fs::read_dir(folder) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for record in entries {
        let path_result = record.path();
        let Ok(ft) = record.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name_lower = record.file_name().to_string_lossy().to_ascii_lowercase();
        if ft.is_dir() {
            if name_lower.contains("sumonoir")
                || name_lower.contains("achiev")
                || name_lower.contains("vicetrack")
                || name_lower.contains("meritline")
            {
                scan_external_mod_dir(&path_result, label, 1, output);
            }
        } else if ft.is_file() && is_candidate_progress_file(&path_result, true) {
            output.push((label.to_string(), path_result));
        }
    }
}

fn is_candidate_progress_file(file_path: &Path, require_keyword: bool) -> bool {
    let Some(name) = file_path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("achievements-backup-")
        || lower == "achievements-catalog.tsv"
        || lower.contains("catalog")
        || lower.contains("lang")
        || lower.contains("locale")
        || lower.contains("config")
        || lower.contains("settings")
    {
        return false;
    }
    let ext = file_path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !matches!(ext.as_str(), "json" | "txt" | "dat" | "tsv" | "csv") {
        return false;
    }
    if !require_keyword {
        return true;
    }
    lower.contains("achiev")
        || lower.contains("sumonoir")
        || lower.contains("vicetrack")
        || lower.contains("meritline")
        || lower.contains("trophy")
        || lower.contains("trophies")
}

/// Parse an external achievement progress file (JSON or line-oriented text/TSV/CSV).
pub fn parse_external_progress_file(
    file_path: &Path,
    raw_bytes: &[u8],
) -> Vec<(u32, u8, Option<i64>)> {
    let is_json = file_path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("json"));
    let trimmed = raw_bytes
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(raw_bytes)
        .iter()
        .copied()
        .find(|item| !item.is_ascii_whitespace());
    if is_json || matches!(trimmed, Some(b'{' | b'[')) {
        let json_entries = parse_json_progress(raw_bytes);
        if !json_entries.is_empty() || is_json {
            return json_entries;
        }
    }
    parse_text_progress(raw_bytes)
}

fn normalize_timestamp(raw_value: i64) -> Option<i64> {
    if raw_value <= 0 {
        None
    } else if raw_value > 1_000_000_000_000 {
        Some(raw_value / 1000)
    } else {
        Some(raw_value)
    }
}

fn parse_json_progress(raw_bytes: &[u8]) -> Vec<(u32, u8, Option<i64>)> {
    let slice = raw_bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw_bytes);
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(slice) else {
        return Vec::new();
    };
    let mut output = Vec::new();
    extract_json_value(&value, &mut output);
    output
}

fn extract_json_value(value: &serde_json::Value, output: &mut Vec<(u32, u8, Option<i64>)>) {
    match value {
        serde_json::Value::Array(arr) => extract_json_array(arr, output),
        serde_json::Value::Object(object) => {
            // 1. Known nested containers (`entries`, `achievements`, `progress`, `unlocked`, `items`)
            for lookup_key in ["entries", "achievements", "progress", "unlocked", "items"] {
                if let Some(sub) = object.get(lookup_key) {
                    extract_json_value(sub, output);
                }
            }
            // 2. Direct `<id>: <entry>` map (e.g. `{ "1": 100, "14": { "percent": 48 } }`)
            for (k, v) in object {
                let Ok(identifier) = k.trim().parse::<u32>() else {
                    continue;
                };
                if identifier == 0 || identifier > 4096 {
                    continue;
                }
                if let Some((pct, ts)) = extract_entry_fields(v) {
                    output.push((identifier, pct, ts));
                }
            }
        }
        _ => {}
    }
}

fn extract_json_array(arr: &[serde_json::Value], output: &mut Vec<(u32, u8, Option<i64>)>) {
    for item in arr {
        match item {
            serde_json::Value::Number(number) => {
                if let Some(identifier) = number.as_u64().and_then(|u64| u32::try_from(u64).ok())
                    && identifier > 0
                    && identifier <= 4096
                {
                    output.push((identifier, 100, None));
                }
            }
            serde_json::Value::String(string) => {
                if let Ok(identifier) = string.trim().parse::<u32>()
                    && identifier > 0
                    && identifier <= 4096
                {
                    output.push((identifier, 100, None));
                }
            }
            serde_json::Value::Object(object) => {
                let identifier = object.get("id").and_then(|value| match value {
                    serde_json::Value::Number(number) => {
                        number.as_u64().and_then(|u64| u32::try_from(u64).ok())
                    }
                    serde_json::Value::String(string) => string.trim().parse::<u32>().ok(),
                    _ => None,
                });
                let Some(identifier) =
                    identifier.filter(|&identifier| identifier > 0 && identifier <= 4096)
                else {
                    continue;
                };
                if let Some((pct, ts)) = extract_entry_fields(item) {
                    output.push((identifier, pct, ts));
                }
            }
            _ => {}
        }
    }
}

fn extract_entry_fields(value: &serde_json::Value) -> Option<(u8, Option<i64>)> {
    match value {
        serde_json::Value::Bool(true) => Some((100, None)),
        serde_json::Value::Bool(false) => None,
        serde_json::Value::Number(number) => {
            let pct = number
                .as_u64()
                .or_else(|| number.as_f64().map(|f64| f64.round() as u64))?;
            let pct = pct.min(100) as u8;
            (pct > 0).then_some((pct, None))
        }
        serde_json::Value::Object(object) => {
            let unlocked = object
                .get("unlocked")
                .or_else(|| object.get("completed"))
                .and_then(serde_json::Value::as_bool);
            let pct_opt = object
                .get("percent")
                .or_else(|| object.get("percentComplete"))
                .or_else(|| object.get("percent_complete"))
                .or_else(|| object.get("progress"))
                .and_then(|this_value| {
                    this_value
                        .as_u64()
                        .or_else(|| this_value.as_f64().map(|f64| f64.round().max(0.) as u64))
                        .or_else(|| {
                            this_value
                                .as_str()
                                .and_then(|inner_value| inner_value.trim().parse::<u64>().ok())
                        })
                })
                .map(|item| item.min(100) as u8);
            let ts = object
                .get("unlocked_at")
                .or_else(|| object.get("unlockedAt"))
                .or_else(|| object.get("unlocked_unix"))
                .or_else(|| object.get("unlockedUnix"))
                .or_else(|| object.get("timestamp"))
                .and_then(|this_value| {
                    this_value.as_i64().or_else(|| {
                        this_value
                            .as_str()
                            .and_then(|inner_value| inner_value.trim().parse::<i64>().ok())
                    })
                })
                .and_then(normalize_timestamp);
            let pct = match (pct_opt, unlocked) {
                (Some(p), Some(true)) => p.max(100),
                (Some(p), _) => p,
                (None, Some(true)) => 100,
                (None, _) if ts.is_some() => 100,
                _ => return None,
            };
            (pct > 0).then_some((pct, ts))
        }
        _ => None,
    }
}

fn parse_text_progress(raw_bytes: &[u8]) -> Vec<(u32, u8, Option<i64>)> {
    let contents = String::from_utf8_lossy(raw_bytes);
    let mut output = Vec::new();
    for raw_line in contents
        .strip_prefix('\u{feff}')
        .unwrap_or(&contents)
        .lines()
    {
        let text_line = raw_line.trim();
        if text_line.is_empty()
            || text_line.starts_with('#')
            || text_line.starts_with(';')
            || text_line.starts_with("//")
        {
            continue;
        }
        // Accept tab, comma, whitespace, `=`, or `:` separators:
        // e.g. `14\t48`, `1 100 1797494400`, `14,48`, `1=100`
        let tokens: Vec<&str> = text_line
            .split(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | '=' | ':'))
            .filter(|item| !item.is_empty())
            .collect();
        if tokens.len() < 2 {
            continue;
        }
        let Ok(identifier) = tokens[0].parse::<u32>() else {
            continue;
        };
        if identifier == 0 || identifier > 4096 {
            continue;
        }
        let pct_text = tokens[1].trim_end_matches('%');
        let Ok(pct_raw) = pct_text.parse::<u32>() else {
            // Skip catalog TSV lines like `1\tKeys Arrival\t...`
            continue;
        };
        let pct = pct_raw.min(100) as u8;
        if pct == 0 {
            continue;
        }
        let ts = tokens
            .get(2)
            .and_then(|token| token.parse::<i64>().ok())
            .and_then(normalize_timestamp);
        output.push((identifier, pct, ts));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::{ModEntry, ModKind};

    #[test]
    fn builtin_catalog_matches_55_entries_1000g_and_verified_max_values() {
        assert_eq!(BUILTIN_CATALOG.len(), 55);
        let mut ids = BTreeSet::new();
        let mut base_gs = 0u32;
        let mut bronze = 0usize;
        let mut silver = 0usize;
        let mut gold = 0usize;
        let mut mythic = 0usize;
        let mut bronze_gs = 0u32;
        let mut silver_gs = 0u32;
        let mut gold_gs = 0u32;
        let mut mythic_gs = 0u32;
        for item in BUILTIN_CATALOG {
            assert!(ids.insert(item.id), "duplicate id {}", item.id);
            assert!(!item.title.is_empty());
            assert!(!item.description.is_empty());
            assert!(item.max_value >= 1);
            match item.tier {
                TrophyTier::Bronze => {
                    bronze += 1;
                    bronze_gs += item.gamerscore;
                }
                TrophyTier::Silver => {
                    silver += 1;
                    silver_gs += item.gamerscore;
                }
                TrophyTier::Gold => {
                    gold += 1;
                    gold_gs += item.gamerscore;
                }
                TrophyTier::Mythic => {
                    mythic += 1;
                    mythic_gs += item.gamerscore;
                }
            }
            if item.id == PLATINUM_ID {
                assert_eq!(item.gamerscore, 0);
                assert_eq!(item.tier, TrophyTier::Mythic);
            } else {
                assert!((1..=54).contains(&item.id));
                base_gs += item.gamerscore;
            }
        }
        assert_eq!(base_gs, 1000);
        assert_eq!((bronze, silver, gold, mythic), (46, 6, 2, 1));
        assert_eq!(
            (gold_gs, silver_gs, bronze_gs, mythic_gs),
            (200, 240, 560, 0)
        );
        assert_eq!(
            builtin_catalog_fingerprint(),
            CANONICAL_CATALOG_FNV1A_64,
            "launcher BUILTIN_CATALOG drifted from canonical parity fingerprint"
        );

        let expected_maximum: &[(u32, u32)] = &[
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
        for &(identifier, maximum_value) in expected_maximum {
            let located = BUILTIN_CATALOG
                .iter()
                .find(|builtin_catalog| builtin_catalog.id == identifier)
                .unwrap();
            assert_eq!(
                located.max_value, maximum_value,
                "max_value mismatch for id {identifier}"
            );
        }
    }

    #[test]
    fn store_atomic_roundtrip_monotonic_platinum_and_txt_mirror() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let thread_id = "2053159A";

        let mut store = AchievementStore::for_title(thread_id);
        assert_eq!(
            store.merge_entry(1, 100, Some(1_797_494_400), false),
            MergeOutcome::Added
        );
        assert_eq!(store.merge_entry(14, 48, None, false), MergeOutcome::Added);
        // Never downgrade existing progress
        assert_eq!(
            store.merge_entry(14, 20, None, true),
            MergeOutcome::Unchanged
        );
        assert_eq!(store.percent(14), 48);
        assert_eq!(
            store.merge_entry(1, 50, None, true),
            MergeOutcome::Unchanged
        );
        assert_eq!(store.percent(1), 100);

        save_store(root, thread_id, &mut store)?;
        assert!(root.join("data/2053159A/achievements.json").is_file());
        let txt = fs::read_to_string(root.join("data/2053159A/achievements.txt"))?;
        assert_eq!(txt, "1\t100\n14\t48\n");

        let loaded = load_store(root, thread_id)?;
        assert_eq!(loaded.schema, 1);
        assert_eq!(loaded.title_id, thread_id);
        assert_eq!(loaded.percent(1), 100);
        assert_eq!(loaded.percent(14), 48);
        assert!(!loaded.is_unlocked(PLATINUM_ID));

        // Unlock all 1..=54 -> auto-synthesizes Platinum 1000
        let mut full = loaded;
        for index in 1..=54 {
            full.merge_entry(index, 100, Some(1_797_580_800), false);
        }
        save_store(root, thread_id, &mut full)?;
        let reloaded = load_store(root, thread_id)?;
        assert!(reloaded.is_unlocked(PLATINUM_ID));
        assert_eq!(reloaded.base_unlocked_count(), 54);
        let full_txt = fs::read_to_string(root.join("data/2053159A/achievements.txt"))?;
        let full_lines: Vec<&str> = full_txt.lines().collect();
        assert_eq!(full_lines.len(), 54);
        assert_eq!(full_lines.first().copied(), Some("1\t100"));
        assert_eq!(full_lines.last().copied(), Some("54\t100"));
        assert!(!full_txt.contains("1000\t"));
        Ok(())
    }

    #[test]
    fn importer_merges_all_sources_monotonically_without_downgrade() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path().join("velo");
        let local = folder.path().join("localappdata");
        let thread_id = "2053159A";
        fs::create_dir_all(root.join(format!("data/{thread_id}")))?;

        // Seed existing store with ID 14 at 80% (must NOT be downgraded by 30% in external file)
        let mut initial = AchievementStore::for_title(thread_id);
        initial.merge_entry(14, 80, None, false);
        save_store(&root, thread_id, &mut initial)?;

        // Source 1: Sibling LarpCity achievements.txt (in a sibling install)
        let sibling = folder.path().join("larpcity-old");
        fs::create_dir_all(sibling.join(format!("data/{thread_id}")))?;
        fs::write(
            sibling.join(format!("data/{thread_id}/achievements.txt")),
            "1\t100\n14\t30\n15\t55\n",
        )?;

        // Source 2: %LOCALAPPDATA%\GTA VI Achievements Enhanced
        let enhanced = local.join("GTA VI Achievements Enhanced");
        fs::create_dir_all(&enhanced)?;
        fs::write(
            enhanced.join("progress.txt"),
            "# id percent unlocked_unix\n2 100 1797494400\n15 90 0\n",
        )?;

        // Source 3: %LOCALAPPDATA%\ViceTrack
        let vicetrack = local.join("ViceTrack");
        fs::create_dir_all(&vicetrack)?;
        fs::write(
            vicetrack.join("achievements.json"),
            r#"{"achievements":[{"id":3,"percentComplete":100,"unlockedAt":1797500000},{"id":14,"percent":25}]}"#,
        )?;

        // Source 4: SumoNoir folder + <root>\mods\ sibling
        let sumonoir = local.join("SumoNoir-Achievements");
        fs::create_dir_all(&sumonoir)?;
        fs::write(sumonoir.join("achievements.txt"), "4 100 1797510000\n")?;
        fs::create_dir_all(root.join("mods"))?;
        fs::write(
            root.join("mods/meritline-achievements.json"),
            r#"{"5": 100}"#,
        )?;

        let resource = import_external_progress(&root, thread_id, Some(&local))?;
        assert!(resource.imported_new >= 5);
        assert!(resource.sources_matched.len() >= 4);

        let later = load_store(&root, thread_id)?;
        assert_eq!(later.percent(1), 100);
        assert_eq!(later.percent(2), 100);
        assert_eq!(later.entry(2).unwrap().unlocked_at, Some(1_797_494_400));
        assert_eq!(later.percent(3), 100);
        assert_eq!(later.percent(4), 100);
        assert_eq!(later.percent(5), 100);
        assert_eq!(later.percent(14), 80); // monotonic: kept 80%, not downgraded to 30% or 25%
        assert_eq!(later.percent(15), 90); // upgraded from 55% to 90%
        assert!(later.seeded_quiet_import);

        // Re-running import is idempotent
        let res2 = import_external_progress(&root, thread_id, Some(&local))?;
        assert_eq!(res2.total_changed(), 0);

        // Fresh install in isolated parent with only sibling data/<title_id>/achievements.txt
        let fresh_parent = tempfile::tempdir()?;
        let fresh_root = fresh_parent.path().join("fresh-velo");
        fs::create_dir_all(fresh_root.join(format!("data/{thread_id}")))?;
        fs::write(
            fresh_root.join(format!("data/{thread_id}/achievements.txt")),
            "1\t100\n13\t42\n",
        )?;
        let fresh_resource = import_external_progress(&fresh_root, thread_id, None)?;
        assert_eq!(fresh_resource.imported_new, 2);
        assert!(
            fresh_root
                .join(format!("data/{thread_id}/achievements.json"))
                .is_file()
        );
        let fresh_store = load_store(&fresh_root, thread_id)?;
        assert_eq!(fresh_store.percent(1), 100);
        assert_eq!(fresh_store.percent(13), 42);
        Ok(())
    }

    #[test]
    fn reset_progress_creates_timestamped_backup_and_clears_store() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let thread_id = "2053159A";

        let mut store = AchievementStore::for_title(thread_id);
        store.merge_entry(1, 100, Some(1_797_494_400), false);
        store.merge_entry(14, 60, None, false);
        save_store(root, thread_id, &mut store)?;

        let reset = reset_progress_with_backup(root, thread_id)?;
        assert_eq!(reset.cleared_entries, 2);
        let backup = reset.backup_path.expect("backup file must be created");
        assert!(backup.is_file());
        assert!(
            backup
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("achievements-backup-")
        );

        let backed_up: AchievementStore = serde_json::from_slice(&fs::read(&backup)?)?;
        assert_eq!(backed_up.percent(1), 100);
        assert_eq!(backed_up.percent(14), 60);

        let cleared = load_store(root, thread_id)?;
        assert!(cleared.entries.is_empty());
        assert_eq!(
            fs::read_to_string(root.join("data/2053159A/achievements.txt"))?,
            ""
        );
        Ok(())
    }

    #[test]
    fn catalog_tsv_override_and_external_mod_detector() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let thread_id = "2053159A";
        fs::create_dir_all(root.join(format!("data/{thread_id}")))?;
        fs::write(
            root.join(format!("data/{thread_id}/achievements-catalog.tsv")),
            "# custom override\nid\ttitle\tdescription\tgamerscore\ttier\thidden\tmax_value\n1\tCustom Welcome\tCustom desc\t25\tSilver\tfalse\t1\n",
        )?;
        let (cat, loaded) = load_catalog(root, thread_id);
        assert!(loaded);
        let first = cat.iter().find(|this_cat| this_cat.id == 1).unwrap();
        assert_eq!(first.title, "Custom Welcome");
        assert_eq!(first.description, "Custom desc");
        assert_eq!(first.gamerscore, 25);
        assert_eq!(first.tier, TrophyTier::Silver);

        let mut inv = ModInventory::default();
        assert!(detect_external_achievement_mod(&inv).is_none());
        inv.mods.push(ModEntry {
            id: "dll:achievements.dll".into(),
            name: "Achievements.dll".into(),
            kind: ModKind::NativeDll,
            enabled: false,
            path: root.join("mods/Achievements.dll"),
            display_dir: "mods\\".into(),
            loader: "Velo Native".into(),
            size_bytes: 1024,
            file_count: 1,
            description: String::new(),
            sha256_prefix: None,
            protected: false,
            shadowed_by: None,
            dual_copy: false,
            is_dir: false,
        });
        assert!(detect_external_achievement_mod(&inv).is_none());
        inv.mods[0].enabled = true;
        let det = detect_external_achievement_mod(&inv).expect("enabled dll detected");
        assert_eq!(det.name, "Achievements.dll");
        Ok(())
    }
}
