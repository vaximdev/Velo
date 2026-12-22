//! What the weather should do next: pure logic, no game calls, so every rule is tested on the host.
//!
//! The weather comes in **spells**, timed on the game's clock:
//!
//! * **Fair spells** (`fair_share` of the time, 40% by default): the crate lets go and the game plays
//!   its own weather for the chapter reached (its season: in chapter 1 a mostly clear winter).
//! * **Unsettled spells** (the rest): the mod's own weather, never plain sun. Within a spell the
//!   weather moves around freely: clouds, overcast, showers, rain, thunder, storms, back to rain,
//!   back to storms... Nearby changes are likelier, but any change can happen. A *mixed* spell
//!   wanders over everything; a *storm system* stays on the stormy end and can last for days.
//!
//! Spells last 4 to 48 in-game hours (both kinds drawn alike, so the time share follows the odds).
//! Within an unsettled spell each weather lasts an hour or a few, sometimes half a day or more.
//!
//! During story missions (and loading / faded screens) nothing is changed; in a mission the mod
//! lets go, so the mission plays with its own weather, and takes over again a little after.
//!
//! The weather kinds, their hashes and the mission handling follow a GPL-3.0-or-later community
//! weather fix; the chapter season pairs are the ones the game's own season script uses.

/// Weather type name hashes (joaat), as the game's data names them.
pub mod hash {
    pub const SUNNY: u32 = 0x614A_1F91;
    pub const CLEAR: u32 = 0x36A8_3D84;
    pub const MISTY: u32 = 0x5974_E8E5;
    pub const FOG: u32 = 0xD61B_DE01;
    pub const CLOUDS: u32 = 0x30FD_AF5C;
    pub const OVERCAST: u32 = 0xBB89_8D2D;
    pub const DARK_OVERCAST: u32 = 0x19D4_F1D9;
    pub const DRIZZLE: u32 = 0x995C_7F44;
    pub const SHOWER: u32 = 0xE726_79D5;
    pub const RAIN: u32 = 0x54A6_9840;
    pub const THUNDER: u32 = 0xB677_829F;
    pub const THUNDERSTORM: u32 = 0x7C1C_4A13;
    pub const HURRICANE: u32 = 0x320D_0951;
    /// `am_tropical_storm`: the game's own type, no generic name maps to it. In the tour it put
    /// the most rain on the player (1.0, like the hurricane).
    pub const TROPICAL_STORM: u32 = 0x0669_5AA4;
    pub const HAIL: u32 = 0x75A9_E268;
    pub const SANDSTORM: u32 = 0xB17F_6111;
}

/// The weathers the mod uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Sunny,
    Clear,
    Misty,
    Fog,
    Clouds,
    Overcast,
    DarkOvercast,
    Drizzle,
    Shower,
    Rain,
    Thunder,
    Thunderstorm,
    TropicalStorm,
    Hurricane,
}

impl Kind {
    pub const ALL: [Kind; 14] = [
        Kind::Sunny,
        Kind::Clear,
        Kind::Misty,
        Kind::Fog,
        Kind::Clouds,
        Kind::Overcast,
        Kind::DarkOvercast,
        Kind::Drizzle,
        Kind::Shower,
        Kind::Rain,
        Kind::Thunder,
        Kind::Thunderstorm,
        Kind::TropicalStorm,
        Kind::Hurricane,
    ];

    pub const fn hash(self) -> u32 {
        match self {
            Kind::Sunny => hash::SUNNY,
            Kind::Clear => hash::CLEAR,
            Kind::Misty => hash::MISTY,
            Kind::Fog => hash::FOG,
            Kind::Clouds => hash::CLOUDS,
            Kind::Overcast => hash::OVERCAST,
            Kind::DarkOvercast => hash::DARK_OVERCAST,
            Kind::Drizzle => hash::DRIZZLE,
            Kind::Shower => hash::SHOWER,
            Kind::Rain => hash::RAIN,
            Kind::Thunder => hash::THUNDER,
            Kind::Thunderstorm => hash::THUNDERSTORM,
            Kind::TropicalStorm => hash::TROPICAL_STORM,
            Kind::Hurricane => hash::HURRICANE,
        }
    }

    pub fn from_hash(number: u32) -> Option<Kind> {
        Kind::ALL
            .iter()
            .copied()
            .find(|everything| everything.hash() == number)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Kind::Sunny => "Sunny",
            Kind::Clear => "Clear",
            Kind::Misty => "Misty",
            Kind::Fog => "Fog",
            Kind::Clouds => "Clouds",
            Kind::Overcast => "Overcast",
            Kind::DarkOvercast => "Dark overcast",
            Kind::Drizzle => "Drizzle",
            Kind::Shower => "Shower",
            Kind::Rain => "Rain",
            Kind::Thunder => "Thunder",
            Kind::Thunderstorm => "Thunderstorm",
            Kind::TropicalStorm => "Tropical storm",
            Kind::Hurricane => "Hurricane",
        }
    }

    pub fn parse(contents: &str) -> Option<Kind> {
        let norm = |text: &str| {
            text.chars()
                .filter(|character| character.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase()
        };
        let norm_result = norm(contents);
        Kind::ALL
            .iter()
            .copied()
            .find(|everything| norm(everything.name()) == norm_result)
    }

    pub const fn is_fair(self) -> bool {
        matches!(self, Kind::Sunny | Kind::Clear)
    }

    pub const fn is_wet(self) -> bool {
        matches!(
            self,
            Kind::Drizzle
                | Kind::Shower
                | Kind::Rain
                | Kind::Thunder
                | Kind::Thunderstorm
                | Kind::TropicalStorm
                | Kind::Hurricane
        )
    }

    pub const fn is_stormy(self) -> bool {
        matches!(
            self,
            Kind::Thunder | Kind::Thunderstorm | Kind::TropicalStorm | Kind::Hurricane
        )
    }

    /// How rough it is, 0 (fair) to 9 (hurricane): nearby levels are likelier next.
    pub const fn level(self) -> i32 {
        match self {
            Kind::Sunny | Kind::Clear => 0,
            Kind::Misty | Kind::Fog | Kind::Clouds => 1,
            Kind::Overcast => 2,
            Kind::DarkOvercast | Kind::Drizzle => 3,
            Kind::Shower => 4,
            Kind::Rain => 5,
            Kind::Thunder => 6,
            Kind::Thunderstorm => 7,
            Kind::TropicalStorm => 8,
            Kind::Hurricane => 9,
        }
    }
}

/// joaat, the game's name hash.
pub fn joaat(contents: &str) -> u32 {
    let mut number: u32 = 0;
    for byte in contents.to_ascii_lowercase().bytes() {
        number = number.wrapping_add(byte as u32);
        number = number.wrapping_add(number << 10);
        number ^= number >> 6;
    }
    number = number.wrapping_add(number << 3);
    number ^= number >> 11;
    number.wrapping_add(number << 15)
}

/// The game's own weather type names on 1.0.2.1 (found by hashing candidate names against its
/// type table): the `am_` types (the generic names map onto these), each also per season.
pub const GAME_TYPE_NAMES: &[&str] = &[
    "highpressure",
    "sunny",
    "misty",
    "fog",
    "clouds",
    "overcast",
    "dark_overcast",
    "drizzle",
    "rain",
    "thunder",
    "thunderstorm",
    "hurricane",
    "shower",
    "hail",
    "sandstorm",
    "clear",
    "am_overcast_light",
    "am_highpressure",
    "am_clear",
    "am_sunny",
    "am_misty",
    "am_fog",
    "am_scattered_clouds",
    "am_clouds",
    "am_mixed",
    "am_mixed_heavy",
    "am_overcast",
    "am_haze",
    "am_heavyrain",
    "am_rain",
    "am_shower",
    "am_drizzle",
    "am_thunder",
    "am_thunder_lightning",
    "am_thunder_storm",
    "am_tropical_storm",
    "am_hurricane",
    "am_highpressure_sp",
    "am_clear_sp",
    "am_sunny_sp",
    "am_scattered_clouds_sp",
    "am_mixed_sp",
    "am_clouds_sp",
    "am_drizzle_sp",
    "am_rain_sp",
    "am_heavyrain_sp",
    "am_shower_sp",
    "am_shower_clear_sp",
    "am_shower_mixed_sp",
    "am_misty_sp",
    "am_fog_sp",
    "am_highpressure_su",
    "am_clear_su",
    "am_sunny_su",
    "am_scattered_clouds_su",
    "am_clouds_su",
    "am_haze_su",
    "am_mixed_su",
    "am_overcast_su",
    "am_rain_su",
    "am_heavyrain_su",
    "am_shower_su",
    "am_shower_clear_su",
    "am_shower_mixed_su",
    "am_drizzle_su",
    "am_thunder_su",
    "am_thunder_lightning_su",
    "am_thunder_storm_su",
    "am_tropical_storm_su",
    "am_highpressure_au",
    "am_clear_au",
    "am_sunny_au",
    "am_scattered_clouds_au",
    "am_clouds_au",
    "am_mixed_au",
    "am_haze_au",
    "am_overcast_au",
    "am_rain_au",
    "am_heavyrain_au",
    "am_shower_au",
    "am_shower_clear_au",
    "am_shower_mixed_au",
    "am_drizzle_au",
    "am_thunder_au",
    "am_thunder_lightning_au",
    "am_thunder_storm_au",
    "am_tropical_storm_au",
    "am_hurricane_au",
    "am_misty_au",
    "am_fog_au",
];

/// A name for any weather hash the game reports (its own type name when known).
pub fn hash_name(number: u32) -> String {
    if number == 0 {
        return "none".into();
    }
    if let Some(game_type_names) = GAME_TYPE_NAMES
        .iter()
        .find(|game_type_name| joaat(game_type_name) == number)
    {
        return (*game_type_names).into();
    }
    format!("{number:#010x}")
}

/// How restless the unsettled spells are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variance {
    /// Weathers last 3 to 8 hours; storm systems are rare.
    Low,
    /// 2.5 to 7 hours; a storm system now and then.
    Medium,
    /// 2 to 6 hours; storm systems often.
    High,
    /// 1.5 to 4 hours; storm systems half the time.
    Extreme,
}

impl Variance {
    pub fn parse(contents: &str) -> Option<Variance> {
        match contents.trim().to_ascii_lowercase().as_str() {
            "low" | "1" => Some(Variance::Low),
            "medium" | "normal" | "2" => Some(Variance::Medium),
            "high" | "3" => Some(Variance::High),
            "extreme" | "chaos" | "4" => Some(Variance::Extreme),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Variance::Low => "low",
            Variance::Medium => "medium",
            Variance::High => "high",
            Variance::Extreme => "extreme",
        }
    }

    /// In-game minutes a weather usually lasts in an unsettled spell (min, max).
    pub const fn usual_minutes(self) -> (u64, u64) {
        match self {
            // An in-game hour is a few real minutes, and the game's weather drifts in over the
            // map: a storm takes a couple of real minutes to roll over the player.
            Variance::Low => (180, 480),
            Variance::Medium => (150, 420),
            Variance::High => (120, 360),
            Variance::Extreme => (90, 240),
        }
    }

    /// Percent of unsettled spells that are storm systems.
    pub const fn storm_system_percent(self) -> u64 {
        match self {
            Variance::Low => 15,
            Variance::Medium => 25,
            Variance::High => 35,
            Variance::Extreme => 50,
        }
    }
}

/// `SplitMix64`: small, seedable, good enough for weather.
#[derive(Clone, Copy, Debug)]
pub struct Rng(u64);

impl Rng {
    pub const fn new(random_seed: u64) -> Self {
        Rng(random_seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// 0 to `bound - 1` (0 for a bound of 0 or 1).
    pub fn below(&mut self, bound: u64) -> u64 {
        if bound <= 1 {
            0
        } else {
            self.next_u64() % bound
        }
    }

    /// `lo` to `hi`, both included.
    pub fn between(&mut self, low: u64, high: u64) -> u64 {
        if high <= low {
            low
        } else {
            low + self.below(high - low + 1)
        }
    }

    /// True `pct` percent of the time.
    pub fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }

    /// A weighted pick (`None` if every weight is 0).
    pub fn pick<T: Copy>(&mut self, items: &[(T, u64)]) -> Option<T> {
        let total: u64 = items.iter().map(|&(_, item)| item).sum();
        if total == 0 {
            return None;
        }
        let mut roll = self.below(total);
        for &(item, this_item) in items {
            if roll < this_item {
                return Some(item);
            }
            roll -= this_item;
        }
        None
    }
}

/// Night and dawn (22:00 to 07:59): mist and fog can form.
pub const fn foggy_hour(hour: u32) -> bool {
    hour >= 22 || hour <= 7
}

/// The kind of spell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpellKind {
    /// The game's own weather for the chapter reached.
    Fair,
    /// The mod's weather over its whole range.
    Mixed,
    /// The mod's weather at the stormy end: rain, thunder, storms.
    StormSystem,
}

impl SpellKind {
    pub const fn name(self) -> &'static str {
        match self {
            SpellKind::Fair => "fair (the game's own weather for your chapter)",
            SpellKind::Mixed => "unsettled",
            SpellKind::StormSystem => "storm system",
        }
    }
}

/// How likely each weather is in a spell, before the step from the current one.
fn spell_weight(spell: SpellKind, category: Kind, hour: u32, hurricanes: bool) -> u64 {
    use Kind::*;
    let night = foggy_hour(hour);
    match spell {
        SpellKind::Fair => 0,
        SpellKind::Mixed => match category {
            Sunny | Clear => 0,
            Clouds => 14,
            Overcast => 16,
            DarkOvercast => 12,
            Misty => {
                if night {
                    8
                } else {
                    2
                }
            }
            Fog => {
                if night {
                    6
                } else {
                    0
                }
            }
            Drizzle => 10,
            Shower => 12,
            Rain => 14,
            Thunder => 10,
            Thunderstorm => 11,
            TropicalStorm => 3,
            Hurricane => 0,
        },
        SpellKind::StormSystem => match category {
            Sunny | Clear | Misty | Fog | Clouds => 0,
            Overcast => 5,
            DarkOvercast => 12,
            Drizzle => 4,
            Shower => 10,
            Rain => 22,
            Thunder => 14,
            Thunderstorm => 22,
            TropicalStorm => 14,
            Hurricane => {
                if hurricanes {
                    3
                } else {
                    0
                }
            }
        },
    }
}

/// How the step from one weather to another weighs: close levels likelier, but any can happen.
fn step_weight(category: Kind, destination: Kind) -> u64 {
    match (category.level() - destination.level()).abs() {
        0 => 3,
        1 => 6,
        2 => 4,
        3 => 2,
        _ => 1,
    }
}

/// Rain or worse: what counts towards a stormy stretch.
pub const fn is_stormy_stretch(k: Kind) -> bool {
    matches!(
        k,
        Kind::Rain | Kind::Thunder | Kind::Thunderstorm | Kind::TropicalStorm | Kind::Hurricane
    )
}

/// The next weather in a spell, never the same as `from`, only from `available`.
pub fn pick_next(
    spell: SpellKind,
    category: Kind,
    hour: u32,
    hurricanes: bool,
    available: &[Kind],
    random: &mut Rng,
) -> Option<Kind> {
    pick_next_calm(spell, category, hour, hurricanes, available, false, random)
}

/// As [`pick_next`]; with `calm`, no rain or storms (a stormy stretch has lasted long enough).
pub fn pick_next_calm(
    spell: SpellKind,
    category: Kind,
    hour: u32,
    hurricanes: bool,
    available: &[Kind],
    calm: bool,
    random: &mut Rng,
) -> Option<Kind> {
    let table: Vec<(Kind, u64)> = available
        .iter()
        .copied()
        .filter(|&this_available| {
            this_available != category && !(calm && is_stormy_stretch(this_available))
        })
        .map(|this_available| {
            (
                this_available,
                spell_weight(spell, this_available, hour, hurricanes)
                    * step_weight(category, this_available),
            )
        })
        .collect();
    random.pick(&table).or_else(|| {
        // A storm system has nothing calm enough: overcast is.
        calm.then(|| {
            [Kind::DarkOvercast, Kind::Overcast, Kind::Clouds]
                .into_iter()
                .find(|item| available.contains(item) && *item != category)
        })
        .flatten()
    })
}

/// Settings the engine needs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    pub variance: Variance,
    pub hurricanes: bool,
    /// Percent of the time in fair spells.
    pub fair_share: u64,
    /// In-game hours a spell lasts (min, max).
    pub spell_hours: (u64, u64),
    /// Real ms a change blends over (min, max).
    pub blend_ms: (u64, u64),
}

impl Tuning {
    pub fn new(
        variance: Variance,
        hurricanes: bool,
        fair_share: u64,
        spell_hours: (u64, u64),
        fast: bool,
    ) -> Self {
        Tuning {
            variance,
            hurricanes,
            fair_share: fair_share.min(100),
            spell_hours,
            blend_ms: if fast {
                (20_000, 30_000)
            } else {
                (45_000, 90_000)
            },
        }
    }

    /// In-game minutes a spell lasts: anything from the minimum to the maximum, the shorter
    /// end likelier (about 19 hours on average with 4 to 48).
    pub fn spell_minutes(&self, random: &mut Rng) -> u64 {
        let low = self.spell_hours.0.max(1) * 60;
        let high = self.spell_hours.1.max(self.spell_hours.0.max(1)) * 60;
        // The smaller of two draws: skewed short, the long end still reachable.
        let between_result = random.between(low, high);
        let result = random.between(low, high);
        between_result.min(result)
    }

    /// In-game minutes one weather lasts inside an unsettled spell.
    pub fn weather_minutes(&self, category: Kind, spell: SpellKind, random: &mut Rng) -> u64 {
        let (low, high) = self.variance.usual_minutes();
        let long_pct = match (spell, category.is_stormy() || category == Kind::Rain) {
            (SpellKind::StormSystem, true) => 15,
            (_, true) => 8,
            _ => 5,
        };
        if random.chance(long_pct) {
            random.between(12 * 60, 48 * 60) // a long one: half a day to two days
        } else if random.chance(25) {
            random.between(high, 12 * 60) // a longer one
        } else {
            random.between(low, high)
        }
    }
}

/// Who holds the game's weather now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    /// Nothing: the game's own cycle runs.
    Nobody,
    /// The weather this engine held.
    Us,
    /// Another weather (a mission's, or one the save brought back).
    Other,
    /// Can't be told.
    Unknown,
}

/// One look at the game, each tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// Real ms (the game timer: stops while the game is paused). Times blends.
    pub now_ms: u64,
    /// In-game minutes (the clock and date as one count). Times spells and weathers.
    pub clock_min: i64,
    /// A story mission runs: the mission owns the weather.
    pub busy: bool,
    /// The screen is loading, faded out or switching characters: wait without changing anything.
    pub quiet: bool,
    /// The weather the game shows: from, to, how far (0 to 1).
    pub from: u32,
    pub to: u32,
    pub blend: f32,
    pub holder: Holder,
    pub hour: u32,
}

impl Look {
    /// The weather mostly shown.
    pub fn shown(&self) -> u32 {
        if self.blend < 0.5 { self.from } else { self.to }
    }
}

/// What to do now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    Nothing,
    /// A blend from `from` to `to` over `len_ms`, `t` of the way (0 when it starts).
    Step {
        from: u32,
        to: Kind,
        t: f32,
        len_ms: u64,
    },
    /// The blend reached `to`: hold it.
    Hold(Kind),
    /// Let go: the game's own weather (or the mission's) again.
    Release,
    /// A fair spell starts: the game's own weather. Let go if we held, and put the game on the
    /// season of the chapter reached.
    Fair {
        release: bool,
    },
}

/// A blend the engine drives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Blend {
    pub from: u32,
    pub to: Kind,
    pub start_ms: u64,
    pub len_ms: u64,
}

/// A spell and when it ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spell {
    pub kind: SpellKind,
    pub start_min: i64,
    pub end_min: i64,
}

/// Why the engine is not changing the weather.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Idle {
    Running,
    /// A mission owns the weather.
    Busy,
    /// Waiting a moment after one ended.
    Settling,
    /// Switched off (the development key).
    Off,
}

/// The longest one stretch of rain and storms may last, in in-game minutes (two days).
pub const MAX_STORMY_MIN: i64 = 48 * 60;
/// A weather that would end this close to its spell's end runs to the end instead (in-game minutes).
pub const MIN_TAIL_MIN: i64 = 60;

/// A forced weather blends in over this long (real ms).
pub const FORCED_BLEND_MS: u64 = 15_000;

/// After a mission, this long (real ms) before the engine takes the weather again.
pub const SETTLE_MS: u64 = 20_000;
/// A clock this far behind the last look: a save was loaded (or the clock was set back).
pub const CLOCK_BACK_MIN: i64 = 30;

/// The weather engine.
#[derive(Clone, Debug)]
pub struct Engine {
    pub tuning: Tuning,
    pub rng: Rng,
    pub available: Vec<Kind>,
    pub on: bool,
    pub idle: Idle,
    pub spell: Option<Spell>,
    /// The weather it shows in an unsettled spell, and when (in-game minute) it changes.
    pub current: Option<Kind>,
    pub current_end_min: i64,
    /// The weather it holds now (after a blend finished).
    pub held: Option<Kind>,
    pub blend: Option<Blend>,
    settle_until: Option<u64>,
    last_clock: Option<i64>,
    /// When the current stretch of rain and storms began (in-game minute).
    stormy_since: Option<i64>,
    pub changes: u32,
    pub spells: u32,
    /// One weather held all the time instead of spells (the `force` setting).
    pub forced: Option<Kind>,
}

impl Engine {
    pub fn new(tuning: Tuning, random_seed: u64, available: Vec<Kind>) -> Self {
        Engine {
            tuning,
            rng: Rng::new(random_seed),
            available,
            on: true,
            idle: Idle::Running,
            spell: None,
            current: None,
            current_end_min: 0,
            held: None,
            blend: None,
            settle_until: None,
            last_clock: None,
            stormy_since: None,
            changes: 0,
            spells: 0,
            forced: None,
        }
    }

    /// In-game minutes until the spell ends.
    pub fn spell_left(&self, look: &Look) -> Option<i64> {
        self.spell
            .map(|this_spell| this_spell.end_min - look.clock_min)
    }

    /// In-game minutes until the weather changes (unsettled spells).
    pub fn weather_left(&self, look: &Look) -> Option<i64> {
        self.current.map(|_| self.current_end_min - look.clock_min)
    }

    /// A stretch of rain and storms has run its two days (or close): the next weather is calmer.
    fn too_stormy(&self, look: &Look) -> bool {
        self.stormy_since
            .is_some_and(|since| look.clock_min - since >= MAX_STORMY_MIN - MIN_TAIL_MIN)
    }

    fn ours(&self) -> bool {
        self.held.is_some() || self.blend.is_some()
    }

    /// Lets go of the weather; whether a hold of ours has to be released.
    fn let_go(&mut self, l: &Look) -> bool {
        let ours = self.ours();
        self.held = None;
        self.blend = None;
        ours && matches!(l.holder, Holder::Us | Holder::Unknown)
    }

    /// Picks the next spell kind. Fair and unsettled spells are drawn alike in length, so the time
    /// share follows how often each comes: up to a 50% share, a fair spell is always followed by
    /// an unsettled one (so sun never outlasts one spell) and an unsettled one by a fair one with
    /// odds `s / (1 - s)`; above 50%, every unsettled spell is followed by a fair one and a fair
    /// one by another with odds `2 - 1/s`. A storm system is never followed by another.
    fn draw_spell_kind(&mut self, previous: Option<SpellKind>) -> SpellKind {
        let s = self.tuning.fair_share as f64 / 100.0;
        let fair_odds = match previous {
            Some(SpellKind::Fair) if s <= 0.5 => 0.0,
            Some(SpellKind::Fair) => (2.0 - 1.0 / s).clamp(0.0, 1.0),
            Some(_) if s >= 0.5 => 1.0,
            Some(_) => s / (1.0 - s),
            None => s,
        };
        if s >= 1.0 || (self.rng.below(1_000_000) as f64) < fair_odds * 1_000_000.0 {
            return SpellKind::Fair;
        }
        if previous != Some(SpellKind::StormSystem)
            && self.rng.chance(self.tuning.variance.storm_system_percent())
        {
            SpellKind::StormSystem
        } else {
            SpellKind::Mixed
        }
    }

    /// Starts a spell of `kind` now.
    fn begin_spell(&mut self, category: SpellKind, look: &Look) -> Act {
        let length = self.tuning.spell_minutes(&mut self.rng) as i64;
        self.spell = Some(Spell {
            kind: category,
            start_min: look.clock_min,
            end_min: look.clock_min + length,
        });
        self.spells += 1;
        if category == SpellKind::Fair {
            self.current = None;
            self.stormy_since = None;
            let release = self.let_go(look);
            return Act::Fair { release };
        }
        let calm = self.too_stormy(look);
        // Coming out of fair weather, clouds usually build first; now and then a squall.
        let origin = self
            .held
            .or(self.current)
            .or_else(|| Kind::from_hash(look.shown()))
            .unwrap_or(Kind::Sunny);
        let first = if origin.is_fair() && !self.rng.chance(30) {
            let night = foggy_hour(look.hour);
            let build: Vec<(Kind, u64)> = [
                (Kind::Clouds, 5),
                (Kind::Overcast, 4),
                (Kind::DarkOvercast, 2),
                (Kind::Misty, if night { 2 } else { 0 }),
            ]
            .into_iter()
            .filter(|(k, _)| {
                self.available.contains(k) && spell_weight(category, *k, look.hour, true) > 0
            })
            .collect();
            self.rng.pick(&build)
        } else {
            None
        };
        let first = first.or_else(|| {
            pick_next_calm(
                category,
                origin,
                look.hour,
                self.tuning.hurricanes,
                &self.available,
                calm,
                &mut self.rng,
            )
        });
        match first {
            Some(this_first) => self.change_to(this_first, look),
            None => Act::Nothing,
        }
    }

    /// Blends to `k` (in an unsettled spell) and times how long it lasts.
    fn change_to(&mut self, this_kind: Kind, look: &Look) -> Act {
        let spell = self
            .spell
            .map_or(SpellKind::Mixed, |this_spell| this_spell.kind);
        let mins = self.tuning.weather_minutes(this_kind, spell, &mut self.rng) as i64;
        let mut finish = look.clock_min + mins;
        if let Some(this_spell) = self.spell.as_mut() {
            // No scrap of a weather at the end of a spell: one ending within the last hour runs to
            // the end; with less than an hour left, the spell runs on an hour.
            if this_spell.end_min - look.clock_min < MIN_TAIL_MIN {
                this_spell.end_min = look.clock_min + MIN_TAIL_MIN;
            }
            if this_spell.end_min - finish < MIN_TAIL_MIN {
                finish = this_spell.end_min;
            }
        }
        // Rain and storms: one stretch lasts two days at most.
        if is_stormy_stretch(this_kind) {
            let since = *self.stormy_since.get_or_insert(look.clock_min);
            finish = finish.min(since + MAX_STORMY_MIN);
        } else {
            self.stormy_since = None;
        }
        self.current = Some(this_kind);
        self.current_end_min = finish.max(look.clock_min + 1);
        let origin = self.held.map(Kind::hash).unwrap_or_else(|| look.shown());
        let (low, high) = self.tuning.blend_ms;
        let length = self.rng.between(low, high).max(1);
        self.blend = Some(Blend {
            from: origin,
            to: this_kind,
            start_ms: look.now_ms,
            len_ms: length,
        });
        Act::Step {
            from: origin,
            to: this_kind,
            t: 0.0,
            len_ms: length,
        }
    }

    /// Switches the engine off (it lets go) or on again.
    pub fn set_on(&mut self, enabled: bool, look: &Look) -> Act {
        self.on = enabled;
        if enabled {
            self.idle = Idle::Running;
            self.spell = None; // a fresh spell at the next tick
            Act::Nothing
        } else {
            self.idle = Idle::Off;
            if self.let_go(look) {
                Act::Release
            } else {
                Act::Nothing
            }
        }
    }

    /// Development: the next weather now (an unsettled spell starts if it was fair).
    pub fn next_now(&mut self, look: &Look) -> Act {
        if !self.on || look.busy || look.quiet {
            return Act::Nothing;
        }
        self.settle_until = None;
        match self.spell {
            Some(this_spell) if this_spell.kind != SpellKind::Fair => {
                let origin = self.current.unwrap_or(Kind::Clouds);
                let calm = self.too_stormy(look);
                match pick_next_calm(
                    this_spell.kind,
                    origin,
                    look.hour,
                    self.tuning.hurricanes,
                    &self.available,
                    calm,
                    &mut self.rng,
                ) {
                    Some(k) => self.change_to(k, look),
                    None => Act::Nothing,
                }
            }
            _ => self.begin_spell(SpellKind::Mixed, look),
        }
    }

    /// Development: a storm system now, starting with `k`.
    pub fn storm_now(&mut self, look: &Look, this_kind: Kind) -> Act {
        if !self.on || look.busy || look.quiet || !self.available.contains(&this_kind) {
            return Act::Nothing;
        }
        self.settle_until = None;
        let length = self.tuning.spell_minutes(&mut self.rng) as i64;
        self.spell = Some(Spell {
            kind: SpellKind::StormSystem,
            start_min: look.clock_min,
            end_min: look.clock_min + length,
        });
        self.spells += 1;
        self.change_to(this_kind, look)
    }

    /// Development: end the spell now; the next is of the other sort (fair <-> unsettled).
    pub fn new_spell_now(&mut self, look: &Look) -> Act {
        if !self.on || look.busy || look.quiet {
            return Act::Nothing;
        }
        let category = match self.spell.map(|this_spell| this_spell.kind) {
            Some(SpellKind::Fair) => {
                if self.rng.chance(self.tuning.variance.storm_system_percent()) {
                    SpellKind::StormSystem
                } else {
                    SpellKind::Mixed
                }
            }
            _ => SpellKind::Fair,
        };
        self.begin_spell(category, look)
    }

    /// One tick.
    pub fn tick(&mut self, l: &Look) -> Act {
        if !self.on {
            self.idle = Idle::Off;
            return Act::Nothing;
        }
        // A save loaded (the clock went back): start afresh.
        if let Some(latest) = self.last_clock {
            if l.clock_min < latest - CLOCK_BACK_MIN {
                self.spell = None;
                self.current = None;
                self.held = None;
                self.blend = None;
                self.stormy_since = None;
            }
        }
        self.last_clock = Some(l.clock_min);

        if l.busy {
            self.idle = Idle::Busy;
            self.settle_until = None;
            return if self.let_go(l) {
                Act::Release
            } else {
                Act::Nothing
            };
        }
        if self.idle == Idle::Busy {
            self.idle = Idle::Settling;
            self.settle_until = Some(l.now_ms + SETTLE_MS);
        }
        if let Some(until) = self.settle_until {
            if l.now_ms < until {
                self.idle = Idle::Settling;
                return Act::Nothing;
            }
            self.settle_until = None;
        }
        if l.quiet {
            return Act::Nothing;
        }
        self.idle = Idle::Running;

        // A forced weather: blend to it once (quickly), then keep holding it.
        if let Some(this_forced) = self.forced {
            if let Some(this_blend) = self.blend {
                let t =
                    l.now_ms.saturating_sub(this_blend.start_ms) as f32 / this_blend.len_ms as f32;
                if t >= 1.0 {
                    self.blend = None;
                    self.held = Some(this_blend.to);
                    self.changes += 1;
                    return Act::Hold(this_blend.to);
                }
                return Act::Step {
                    from: this_blend.from,
                    to: this_blend.to,
                    t: t.clamp(0.0, 1.0),
                    len_ms: this_blend.len_ms,
                };
            }
            if self.held == Some(this_forced) && !matches!(l.holder, Holder::Nobody | Holder::Other)
            {
                return Act::Nothing;
            }
            self.held = None;
            self.current = Some(this_forced);
            self.current_end_min = i64::MAX;
            let origin = l.shown();
            let length = FORCED_BLEND_MS;
            self.blend = Some(Blend {
                from: origin,
                to: this_forced,
                start_ms: l.now_ms,
                len_ms: length,
            });
            return Act::Step {
                from: origin,
                to: this_forced,
                t: 0.0,
                len_ms: length,
            };
        }

        // A new spell when there is none or it is over.
        let spell = match self.spell {
            Some(this_spell) if l.clock_min < this_spell.end_min => this_spell,
            previous => {
                let category =
                    self.draw_spell_kind(previous.map(|this_previous| this_previous.kind));
                return self.begin_spell(category, l);
            }
        };
        if spell.kind == SpellKind::Fair {
            return Act::Nothing;
        }

        // A blend in progress: a step, or done and held.
        if let Some(this_blend) = self.blend {
            let t = l.now_ms.saturating_sub(this_blend.start_ms) as f32 / this_blend.len_ms as f32;
            if t >= 1.0 {
                self.blend = None;
                self.held = Some(this_blend.to);
                self.changes += 1;
                return Act::Hold(this_blend.to);
            }
            return Act::Step {
                from: this_blend.from,
                to: this_blend.to,
                t: t.clamp(0.0, 1.0),
                len_ms: this_blend.len_ms,
            };
        }

        // Our hold is gone (a load, a mission's weather): blend back to the spell's weather.
        if self.held.is_some() && matches!(l.holder, Holder::Nobody | Holder::Other) {
            self.held = None;
        }
        if self.held.is_none() {
            let this_current = self.current.unwrap_or(Kind::Clouds);
            let finish = self.current_end_min;
            let act = self.change_to(this_current, l);
            self.current_end_min = finish.max(l.clock_min + 1);
            return act;
        }

        // The weather's time is up: the next.
        if l.clock_min >= self.current_end_min {
            let origin = self.current.unwrap_or(Kind::Clouds);
            let calm = self.too_stormy(l);
            if let Some(k) = pick_next_calm(
                spell.kind,
                origin,
                l.hour,
                self.tuning.hurricanes,
                &self.available,
                calm,
                &mut self.rng,
            ) {
                return self.change_to(k, l);
            }
        }
        Act::Nothing
    }
}

// ------------------------------------------------------------------------------------------------
// Seasons
// ------------------------------------------------------------------------------------------------

pub const WINTER: u32 = 0x3EAC_282A; // joaat("winter")
pub const SPRING: u32 = 0x6A4F_DBC9; // joaat("spring")
pub const SUMMER: u32 = 0x91F6_D955; // joaat("summer")
pub const AUTUMN: u32 = 0x6C51_F409; // joaat("autumn")

/// A season and one of its weather cycles, as the game's season script sets them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Season {
    pub season: u32,
    pub cycle: u32,
    pub name: &'static str,
}

/// The game's own (season, cycle) pairs for chapters 1 to 5.
pub const SEASONS: [Season; 5] = [
    Season {
        season: WINTER,
        cycle: 0xD74C_17E3,
        name: "Winter (chapter 1)",
    },
    Season {
        season: SPRING,
        cycle: 0x011C_FBC6,
        name: "Spring (chapter 2)",
    },
    Season {
        season: SPRING,
        cycle: 0x6F9D_6D8A,
        name: "Spring (chapter 3)",
    },
    Season {
        season: SUMMER,
        cycle: 0xE402_EEEA,
        name: "Summer (chapter 4)",
    },
    Season {
        season: AUTUMN,
        cycle: 0xB0F3_4E0C,
        name: "Autumn (chapter 5)",
    },
];

/// Chapter 1's season.
pub const CHAPTER_ONE: Season = SEASONS[0];

/// The story flag set when each chapter is reached (latest first), and that chapter's season:
/// the table the game's own season script uses.
pub const CHAPTER_FLAGS: [(u32, u8, Season); 5] = [
    (0x9817_5B29, 5, SEASONS[4]),
    (0x47B0_3A5C, 4, SEASONS[3]),
    (0x35C1_167E, 3, SEASONS[2]),
    (0x63F7_F2EB, 2, SEASONS[1]),
    (0x0161_2DBB, 1, SEASONS[0]),
];

/// The chapter reached and its season: the furthest chapter whose flag `is_set` says is set,
/// else the chapter whose season the game is on, else `None` (before chapter 1, or a season of
/// a mission's own).
pub fn chapter_season(
    mut is_set: impl FnMut(u32) -> bool,
    season: u32,
    cycle: u32,
) -> Option<(u8, Season)> {
    CHAPTER_FLAGS
        .iter()
        .find(|(flag, _, _)| is_set(*flag))
        .or_else(|| {
            CHAPTER_FLAGS
                .iter()
                .find(|(_, _, s)| s.season == season && s.cycle == cycle)
        })
        .map(|&(_, item, this_item)| (item, this_item))
}

pub fn season_name(season: u32, cycle: u32) -> &'static str {
    if let Some(seasons) = SEASONS
        .iter()
        .find(|this_season| this_season.season == season && this_season.cycle == cycle)
    {
        return seasons.name;
    }
    match season {
        WINTER => "Winter (start-up cycle)",
        SPRING => "Spring (other cycle)",
        SUMMER => "Summer (other cycle)",
        AUTUMN => "Autumn (other cycle)",
        0 => "not loaded",
        _ => "unknown",
    }
}

/// In-game minutes from the game's date and clock (31-day months: enough to count forward).
pub fn clock_minutes(year: u32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    ((year as i64 * 12 + month as i64) * 31 + day as i64) * 1440 + hour as i64 * 60 + minute as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn tuning(variance: Variance) -> Tuning {
        Tuning::new(variance, true, 40, (4, 48), false)
    }

    fn look(current_time: u64, minimum: i64, busy: bool, holder: Holder) -> Look {
        Look {
            now_ms: current_time,
            clock_min: minimum,
            busy,
            quiet: false,
            from: hash::SUNNY,
            to: hash::SUNNY,
            blend: 0.0,
            holder,
            hour: 12,
        }
    }

    #[test]
    fn hashes_are_the_joaat_of_the_names() {
        fn joaat(contents: &str) -> u32 {
            let mut number: u32 = 0;
            for byte in contents.to_ascii_lowercase().bytes() {
                number = number.wrapping_add(byte as u32);
                number = number.wrapping_add(number << 10);
                number ^= number >> 6;
            }
            number = number.wrapping_add(number << 3);
            number ^= number >> 11;
            number.wrapping_add(number << 15)
        }
        assert_eq!(joaat("winter"), WINTER);
        assert_eq!(joaat("spring"), SPRING);
        assert_eq!(joaat("summer"), SUMMER);
        assert_eq!(joaat("autumn"), AUTUMN);
        assert_eq!(joaat("sunny"), hash::SUNNY);
        assert_eq!(joaat("thunderstorm"), hash::THUNDERSTORM);
        assert_eq!(joaat("hurricane"), hash::HURRICANE);
        assert_eq!(joaat("rain"), hash::RAIN);
    }

    #[test]
    fn game_type_names() {
        assert_eq!(hash_name(joaat("am_thunder_storm")), "am_thunder_storm");
        assert_eq!(joaat("am_rain"), 0x2F55_E2BE);
        assert_eq!(joaat("am_thunder_storm"), 0xFA4D_667F);
        assert_eq!(hash_name(0x1234_5678), "0x12345678");
    }

    #[test]
    fn every_kind_round_trips() {
        for item in Kind::ALL {
            assert_eq!(Kind::from_hash(item.hash()), Some(item));
            assert_eq!(Kind::parse(item.name()), Some(item));
        }
        assert_eq!(Kind::parse("dark_overcast"), Some(Kind::DarkOvercast));
    }

    /// Runs the engine over `days` in-game days, a tick every 5 in-game minutes (blends finish at
    /// once). Returns the minutes per spell kind, and each weather shown in turn with its minutes
    /// (`None` = a fair spell).
    fn simulate(
        variance: Variance,
        random_seed: u64,
        days: i64,
    ) -> (HashMap<SpellKind, i64>, Vec<(Option<Kind>, i64)>) {
        let mut engine = Engine::new(tuning(variance), random_seed, Kind::ALL.to_vec());
        let mut by_spell = HashMap::new();
        let mut runs: Vec<(Option<Kind>, i64)> = Vec::new();
        let (mut current_time, mut minimum) = (0u64, 1_000_000i64);
        let finish = minimum + days * 1440;
        while minimum < finish {
            let holder = if engine.held.is_some() {
                Holder::Us
            } else {
                Holder::Nobody
            };
            let mut look_result = look(current_time, minimum, false, holder);
            look_result.hour = ((minimum / 60) % 24) as u32;
            let _ = engine.tick(&look_result);
            if engine.blend.is_some() {
                current_time += 200_000;
                let mut l2 = look_result;
                l2.now_ms = current_time;
                let _ = engine.tick(&l2);
            }
            let spell = engine.spell.unwrap().kind;
            *by_spell.entry(spell).or_insert(0) += 5;
            let displayed = if spell == SpellKind::Fair {
                None
            } else {
                engine.current
            };
            match runs.last_mut() {
                Some((k, m)) if *k == displayed => *m += 5,
                _ => runs.push((displayed, 5)),
            }
            minimum += 5;
            current_time += 1_000;
        }
        (by_spell, runs)
    }

    #[test]
    fn about_forty_percent_fair() {
        for random_seed in [1, 2, 3] {
            let (by, _) = simulate(Variance::High, random_seed, 2000);
            let total: i64 = by.values().sum();
            let fair = *by.get(&SpellKind::Fair).unwrap_or(&0) as f64 / total as f64;
            assert!(
                (0.34..=0.46).contains(&fair),
                "seed {random_seed}: fair share {fair}"
            );
        }
    }

    #[test]
    fn spells_last_up_to_two_days_and_no_longer() {
        let tuning_result = tuning(Variance::High);
        let mut random = Rng::new(9);
        let (mut longest, mut shortest) = (0, u64::MAX);
        for _ in 0..5000 {
            let spell_minutes_result = tuning_result.spell_minutes(&mut random);
            longest = longest.max(spell_minutes_result);
            shortest = shortest.min(spell_minutes_result);
        }
        assert!(longest <= 48 * 60 && longest > 40 * 60, "{longest}");
        assert!(shortest >= 4 * 60, "{shortest}");
    }

    #[test]
    fn never_sunny_in_unsettled_spells() {
        let (_, runs) = simulate(Variance::Extreme, 4, 1000);
        for item in runs.into_iter().filter_map(|(k, _)| k) {
            assert!(!item.is_fair(), "{item:?}");
        }
    }

    #[test]
    fn the_weather_wanders_back_and_forth() {
        let (_, runs) = simulate(Variance::High, 5, 1500);
        let sequence: Vec<Kind> = runs.iter().filter_map(|(k, _)| *k).collect();
        assert!(
            sequence
                .windows(2)
                .any(|pair| (pair[0].level() - pair[1].level()).abs() >= 3),
            "no big jumps"
        );
        assert!(
            sequence
                .windows(3)
                .any(|pair| pair[0].is_stormy() && pair[1] == Kind::Rain && pair[2].is_stormy()),
            "no storm-rain-storm"
        );
        let ups = sequence
            .windows(2)
            .filter(|pair| pair[1].level() > pair[0].level())
            .count();
        let downs = sequence
            .windows(2)
            .filter(|pair| pair[1].level() < pair[0].level())
            .count();
        assert!(ups > 50 && downs > 50, "{ups} up, {downs} down");
        for item in Kind::ALL.iter().filter(|everything| !everything.is_fair()) {
            assert!(sequence.contains(item), "{item:?} never");
        }
    }

    /// Lengths of consecutive runs matching `f`.
    fn stretches(
        runs: &[(Option<Kind>, i64)],
        callback: impl Fn(Option<Kind>) -> bool,
    ) -> Vec<i64> {
        let mut output = Vec::new();
        let mut current = 0;
        for (k, m) in runs {
            if callback(*k) {
                current += m;
            } else if current > 0 {
                output.push(current);
                current = 0;
            }
        }
        output
    }

    #[test]
    fn storms_and_sun_can_last_a_long_time() {
        let (_, runs) = simulate(Variance::High, 6, 3000);
        let storms = stretches(&runs, |k| {
            k.is_some_and(|value| value.is_stormy() || value == Kind::Rain)
        });
        let longest_storm = *storms.iter().max().unwrap();
        assert!(
            longest_storm >= 24 * 60,
            "the longest storm stretch is only {} h",
            longest_storm / 60
        );
        assert!(
            longest_storm <= MAX_STORMY_MIN,
            "a storm stretch of {} h",
            longest_storm / 60
        );
        let fair = stretches(&runs, |k| k.is_none());
        let longest_fair = *fair.iter().max().unwrap();
        assert!(
            longest_fair >= 24 * 60,
            "the longest fair stretch is only {} h",
            longest_fair / 60
        );
        assert!(
            longest_fair <= 48 * 60 + MIN_TAIL_MIN,
            "a fair stretch of {} h",
            longest_fair / 60
        );
        // A single weather never outlasts two days.
        for (k, m) in &runs {
            if k.is_some() {
                assert!(*m <= 48 * 60, "{k:?} for {} h", m / 60);
            }
        }
    }

    #[test]
    fn no_scraps_of_weather() {
        for random_seed in [7, 8, 9] {
            let (_, runs) = simulate(Variance::High, random_seed, 1000);
            // Each weather lasts at least most of an hour (the first and last runs aside).
            for (k, m) in &runs[1..runs.len() - 1] {
                assert!(*m >= 30, "seed {random_seed}: {k:?} for {m} min");
            }
        }
    }

    #[test]
    fn the_share_holds_for_other_settings() {
        for share in [0u64, 20, 40, 60, 80] {
            let mut engine = Engine::new(
                Tuning::new(Variance::High, true, share, (4, 48), false),
                share + 1,
                Kind::ALL.to_vec(),
            );
            let (mut fair, mut total) = (0i64, 0i64);
            let (mut current_time, mut minimum) = (0u64, 0i64);
            while minimum < 2000 * 1440 {
                let holder = if engine.held.is_some() {
                    Holder::Us
                } else {
                    Holder::Nobody
                };
                let look_result = look(current_time, minimum, false, holder);
                engine.tick(&look_result);
                if engine.blend.is_some() {
                    current_time += 200_000;
                    engine.tick(&look(current_time, minimum, false, holder));
                }
                if engine.spell.unwrap().kind == SpellKind::Fair {
                    fair += 10;
                }
                total += 10;
                minimum += 10;
                current_time += 1_000;
            }
            let actual = fair as f64 * 100.0 / total as f64;
            assert!(
                (actual - share as f64).abs() <= 6.0,
                "fair_share {share}: got {actual:.1}%"
            );
        }
    }

    #[test]
    fn weathers_inside_a_spell_usually_last_hours() {
        let (_, runs) = simulate(Variance::High, 7, 1000);
        let mut lens: Vec<i64> = runs
            .iter()
            .filter(|(k, _)| k.is_some())
            .map(|(_, m)| *m)
            .collect();
        lens.sort();
        let median = lens[lens.len() / 2];
        assert!((120..=10 * 60).contains(&median), "median {median} min");
    }

    #[test]
    fn storm_systems_stay_stormy() {
        let mut random = Rng::new(11);
        let mut rain = Kind::Rain;
        for _ in 0..2000 {
            rain = pick_next(
                SpellKind::StormSystem,
                rain,
                12,
                true,
                &Kind::ALL,
                &mut random,
            )
            .unwrap();
            assert!(rain.level() >= 2, "{rain:?}");
        }
    }

    #[test]
    fn hurricanes_only_when_allowed() {
        let mut random = Rng::new(12);
        let mut thunderstorm = Kind::Thunderstorm;
        for _ in 0..5000 {
            thunderstorm = pick_next(
                SpellKind::StormSystem,
                thunderstorm,
                12,
                false,
                &Kind::ALL,
                &mut random,
            )
            .unwrap();
            assert_ne!(thunderstorm, Kind::Hurricane);
        }
    }

    #[test]
    fn only_available_weathers() {
        let avail = [Kind::Sunny, Kind::Clouds, Kind::Rain, Kind::Thunder];
        let mut random = Rng::new(13);
        let mut clouds = Kind::Clouds;
        for _ in 0..1000 {
            clouds = pick_next(SpellKind::Mixed, clouds, 12, true, &avail, &mut random).unwrap();
            assert!(avail.contains(&clouds) && !clouds.is_fair());
        }
    }

    #[test]
    fn no_fog_by_day() {
        let mut random = Rng::new(14);
        for _ in 0..3000 {
            let pick_next_result = pick_next(
                SpellKind::Mixed,
                Kind::Clouds,
                13,
                true,
                &Kind::ALL,
                &mut random,
            )
            .unwrap();
            assert_ne!(pick_next_result, Kind::Fog);
        }
    }

    #[test]
    fn a_fair_spell_lets_go_and_a_new_spell_follows_when_it_ends() {
        let mut engine = Engine::new(
            Tuning::new(Variance::High, true, 100, (4, 4), false),
            1,
            Kind::ALL.to_vec(),
        );
        assert_eq!(
            engine.tick(&look(0, 0, false, Holder::Nobody)),
            Act::Fair { release: false }
        );
        assert_eq!(
            engine.tick(&look(1, 100, false, Holder::Nobody)),
            Act::Nothing
        );
        assert_eq!(
            engine.tick(&look(2, 240, false, Holder::Nobody)),
            Act::Fair { release: false }
        );
    }

    #[test]
    fn an_unsettled_spell_blends_holds_and_changes_on_the_clock() {
        let mut e = Engine::new(
            Tuning::new(Variance::High, true, 0, (48, 48), false),
            2,
            Kind::ALL.to_vec(),
        );
        let destination = match e.tick(&look(0, 0, false, Holder::Nobody)) {
            Act::Step {
                from: origin,
                to: destination,
                t,
                ..
            } => {
                assert_eq!((origin, t), (hash::SUNNY, 0.0));
                assert!(!destination.is_fair());
                destination
            }
            a => panic!("{a:?}"),
        };
        let len = e.blend.unwrap().len_ms;
        assert!(matches!(
            e.tick(&look(len / 2, 1, false, Holder::Nobody)),
            Act::Step { .. }
        ));
        assert_eq!(
            e.tick(&look(len, 2, false, Holder::Nobody)),
            Act::Hold(destination)
        );
        let finish = e.current_end_min;
        assert_eq!(
            e.tick(&look(len + 10, finish - 1, false, Holder::Us)),
            Act::Nothing
        );
        match e.tick(&look(len + 20, finish, false, Holder::Us)) {
            Act::Step {
                from: origin,
                to: following,
                ..
            } => {
                assert_eq!(origin, destination.hash());
                assert_ne!(following, destination);
            }
            a => panic!("{a:?}"),
        }
    }

    #[test]
    fn a_mission_takes_the_weather_and_gives_it_back() {
        let mut engine = Engine::new(
            Tuning::new(Variance::High, true, 0, (48, 48), false),
            3,
            Kind::ALL.to_vec(),
        );
        engine.tick(&look(0, 0, false, Holder::Nobody));
        let length = engine.blend.unwrap().len_ms;
        let retained = match engine.tick(&look(length, 1, false, Holder::Nobody)) {
            Act::Hold(hold) => hold,
            a => panic!("{a:?}"),
        };
        assert_eq!(
            engine.tick(&look(length + 10, 2, true, Holder::Us)),
            Act::Release
        );
        assert_eq!(engine.idle, Idle::Busy);
        assert_eq!(
            engine.tick(&look(length + 20, 3, true, Holder::Other)),
            Act::Nothing
        );
        let finish = length + 100_000;
        assert_eq!(
            engine.tick(&look(finish, 60, false, Holder::Other)),
            Act::Nothing
        );
        assert_eq!(engine.idle, Idle::Settling);
        match engine.tick(&look(finish + SETTLE_MS, 61, false, Holder::Other)) {
            Act::Step {
                to: destination, ..
            } => assert_eq!(destination, retained),
            a => panic!("{a:?}"),
        }
    }

    #[test]
    fn someone_elses_hold_is_never_released() {
        let mut engine = Engine::new(
            Tuning::new(Variance::High, true, 0, (48, 48), false),
            5,
            Kind::ALL.to_vec(),
        );
        engine.tick(&look(0, 0, false, Holder::Nobody));
        let length = engine.blend.unwrap().len_ms;
        engine.tick(&look(length, 1, false, Holder::Nobody));
        assert_eq!(
            engine.tick(&look(length + 5, 2, true, Holder::Other)),
            Act::Nothing
        );
    }

    #[test]
    fn a_fair_spell_after_ours_releases_it() {
        let mut engine = Engine::new(
            Tuning::new(Variance::High, true, 0, (4, 4), false),
            6,
            Kind::ALL.to_vec(),
        );
        engine.tick(&look(0, 0, false, Holder::Nobody));
        let length = engine.blend.unwrap().len_ms;
        engine.tick(&look(length, 1, false, Holder::Nobody));
        engine.tuning.fair_share = 100;
        assert_eq!(
            engine.tick(&look(length + 5, 240, false, Holder::Us)),
            Act::Fair { release: true }
        );
        assert!(engine.held.is_none());
    }

    #[test]
    fn a_load_starts_afresh() {
        let mut engine = Engine::new(
            Tuning::new(Variance::High, true, 0, (48, 48), false),
            7,
            Kind::ALL.to_vec(),
        );
        engine.tick(&look(0, 10_000, false, Holder::Nobody));
        let first = engine.spell.unwrap();
        let a = engine.tick(&look(1_000, 5_000, false, Holder::Nobody));
        assert!(matches!(a, Act::Step { .. }));
        assert_ne!(engine.spell.unwrap().start_min, first.start_min);
    }

    #[test]
    fn a_fade_or_load_waits_without_letting_go() {
        let mut e = Engine::new(
            Tuning::new(Variance::High, true, 0, (48, 48), false),
            8,
            Kind::ALL.to_vec(),
        );
        e.tick(&look(0, 0, false, Holder::Nobody));
        let mut look_result = look(5_000, 1, false, Holder::Nobody);
        look_result.quiet = true;
        assert_eq!(e.tick(&look_result), Act::Nothing);
        assert!(e.blend.is_some());
        assert!(matches!(
            e.tick(&look(6_000, 2, false, Holder::Nobody)),
            Act::Step { .. }
        ));
    }

    #[test]
    fn development_keys() {
        let mut e = Engine::new(
            Tuning::new(Variance::High, true, 100, (4, 48), true),
            9,
            Kind::ALL.to_vec(),
        );
        assert!(matches!(
            e.tick(&look(0, 0, false, Holder::Nobody)),
            Act::Fair { .. }
        ));
        assert!(matches!(
            e.next_now(&look(10, 1, false, Holder::Nobody)),
            Act::Step { .. }
        ));
        assert_ne!(e.spell.unwrap().kind, SpellKind::Fair);
        match e.storm_now(&look(20, 2, false, Holder::Nobody), Kind::Thunderstorm) {
            Act::Step {
                to: destination, ..
            } => assert_eq!(destination, Kind::Thunderstorm),
            a => panic!("{a:?}"),
        }
        assert_eq!(e.spell.unwrap().kind, SpellKind::StormSystem);
        assert!(matches!(
            e.new_spell_now(&look(30, 3, false, Holder::Us)),
            Act::Fair { .. }
        ));
        assert_eq!(e.next_now(&look(40, 4, true, Holder::Nobody)), Act::Nothing);
        e.storm_now(&look(50, 5, false, Holder::Nobody), Kind::Rain);
        assert_eq!(
            e.set_on(false, &look(60, 6, false, Holder::Us)),
            Act::Release
        );
        assert_eq!(
            e.set_on(true, &look(70, 7, false, Holder::Nobody)),
            Act::Nothing
        );
        assert!(e.spell.is_none());
    }

    #[test]
    fn a_forced_weather_is_held_and_comes_back() {
        let mut engine = Engine::new(tuning(Variance::High), 1, Kind::ALL.to_vec());
        engine.forced = Some(Kind::Hurricane);
        match engine.tick(&look(0, 0, false, Holder::Nobody)) {
            Act::Step {
                to: destination,
                len_ms: length_millis,
                ..
            } => assert_eq!(
                (destination, length_millis),
                (Kind::Hurricane, FORCED_BLEND_MS)
            ),
            a => panic!("{a:?}"),
        }
        assert_eq!(
            engine.tick(&look(FORCED_BLEND_MS, 10_000, false, Holder::Nobody)),
            Act::Hold(Kind::Hurricane)
        );
        // Days later it is still the hurricane.
        assert_eq!(
            engine.tick(&look(FORCED_BLEND_MS + 10, 100_000, false, Holder::Us)),
            Act::Nothing
        );
        // A mission lets go; afterwards the hurricane comes back.
        assert_eq!(
            engine.tick(&look(FORCED_BLEND_MS + 20, 100_001, true, Holder::Us)),
            Act::Release
        );
        let t = FORCED_BLEND_MS + 100_000;
        engine.tick(&look(t, 100_100, false, Holder::Other));
        match engine.tick(&look(t + SETTLE_MS, 100_200, false, Holder::Other)) {
            Act::Step {
                to: destination, ..
            } => assert_eq!(destination, Kind::Hurricane),
            a => panic!("{a:?}"),
        }
    }

    #[test]
    fn the_chapter_decides_the_fair_season() {
        // Chapter 3 reached (flags of 1 to 3 set), the save stuck on chapter 1's winter: spring.
        let set = [0x0161_2DBB, 0x63F7_F2EB, 0x35C1_167E];
        let (n, s) = chapter_season(|f| set.contains(&f), WINTER, 0xD74C_17E3).unwrap();
        assert_eq!((n, s.season, s.cycle), (3, SPRING, 0x6F9D_6D8A));
        // No flags readable: the chapter whose season it is on.
        let (n, _) = chapter_season(|_| false, SUMMER, 0xE402_EEEA).unwrap();
        assert_eq!(n, 4);
        // Before chapter 1 (start-up winter cycle): nothing to set.
        assert_eq!(chapter_season(|_| false, WINTER, 0xB0DC_B669), None);
    }

    #[test]
    fn fast_blends_are_short() {
        assert!(
            Tuning::new(Variance::Low, true, 40, (4, 48), true)
                .blend_ms
                .1
                <= 30_000
        );
    }
}
