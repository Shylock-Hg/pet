use serde::{Deserialize, Serialize};
use std::fmt;

/// The visual species of the pet.  It only changes ears/colours, never behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Species {
    #[default]
    Cat,
    Fox,
    Slime,
}

impl Species {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "cat" | "kitty" => Some(Self::Cat),
            "fox" => Some(Self::Fox),
            "slime" | "blob" => Some(Self::Slime),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cat => "cat",
            Self::Fox => "fox",
            Self::Slime => "slime",
        }
    }
}

/// A pet's current visual/emotional state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mood {
    Sleeping,
    Hungry,
    Sleepy,
    Grumpy,
    Dirty,
    Excited,
    Happy,
    Curious,
}

impl Mood {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sleeping => "sleeping",
            Self::Hungry => "hungry",
            Self::Sleepy => "sleepy",
            Self::Grumpy => "grumpy",
            Self::Dirty => "dirty",
            Self::Excited => "excited",
            Self::Happy => "happy",
            Self::Curious => "curious",
        }
    }

    /// A short piece of copy shown in the pet's nameplate.
    pub fn quip(self) -> &'static str {
        match self {
            Self::Sleeping => "zzz...",
            Self::Hungry => "snack?",
            Self::Sleepy => "so sleepy",
            Self::Grumpy => "hmph",
            Self::Dirty => "need a bath",
            Self::Excited => "best day!",
            Self::Happy => "purr",
            Self::Curious => "hello!",
        }
    }
}

impl fmt::Display for Mood {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Interactions accepted by the model and by `POST /v1/interact/:action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Feed,
    Play,
    Cuddle,
    Sleep,
    Wake,
    Clean,
    Dance,
}

impl Action {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "feed" | "food" | "eat" => Some(Self::Feed),
            "play" => Some(Self::Play),
            "cuddle" | "pet" | "pat" => Some(Self::Cuddle),
            "sleep" | "nap" => Some(Self::Sleep),
            "wake" | "wakeup" | "wake-up" => Some(Self::Wake),
            "clean" | "bathe" | "bath" => Some(Self::Clean),
            "dance" | "party" => Some(Self::Dance),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Feed => "feed",
            Self::Play => "play",
            Self::Cuddle => "cuddle",
            Self::Sleep => "sleep",
            Self::Wake => "wake",
            Self::Clean => "clean",
            Self::Dance => "dance",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Feed => "Feed",
            Self::Play => "Play",
            Self::Cuddle => "Cuddle",
            Self::Sleep => "Nap",
            Self::Wake => "Wake",
            Self::Clean => "Clean",
            Self::Dance => "Dance",
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Persistent pet state.  All values are 0..=100 and are clamped after every
/// tick/interaction, which makes malformed persisted state harmless.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pet {
    pub name: String,
    #[serde(default)]
    pub species: Species,
    pub level: u32,
    pub xp: u64,
    /// 0 = full, 100 = starving.
    pub hunger: f32,
    /// 0 = exhausted, 100 = fully rested.
    pub energy: f32,
    /// 0 = sad, 100 = delighted.
    pub happiness: f32,
    /// 0 = muddy, 100 = squeaky clean.
    pub cleanliness: f32,
    pub asleep: bool,
    /// Most recent interaction, used by the renderer to choose an animation.
    #[serde(default)]
    pub last_action: Option<Action>,
    #[serde(default)]
    pub last_action_ms: u64,
    /// When the pet last fell asleep.  The renderer uses this as the sleep
    /// animation's loop origin so passive exhaustion does not freeze it.
    #[serde(default)]
    pub sleep_since_ms: u64,
    pub created_at_ms: u64,
    pub last_tick_ms: u64,
}

impl Pet {
    pub fn new(name: impl Into<String>, now_ms: u64) -> Self {
        let mut pet = Self {
            name: sanitize_name(name.into()),
            species: Species::Cat,
            level: 1,
            xp: 0,
            hunger: 18.0,
            energy: 82.0,
            happiness: 70.0,
            cleanliness: 88.0,
            asleep: false,
            last_action: None,
            last_action_ms: 0,
            sleep_since_ms: 0,
            created_at_ms: now_ms,
            last_tick_ms: now_ms,
        };
        pet.recompute_level();
        pet
    }

    pub fn default_at(now_ms: u64) -> Self {
        Self::new(crate::DEFAULT_PET_NAME, now_ms)
    }

    pub fn with_species(mut self, species: Species) -> Self {
        self.species = species;
        self
    }

    /// Advance the simulation to `now_ms`.  Offline time is capped at eight
    /// hours so reopening the app after a holiday does not produce a pet in a
    /// permanently terrible state.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        if now_ms <= self.last_tick_ms {
            return false;
        }
        let elapsed_ms = now_ms - self.last_tick_ms;
        if elapsed_ms < 1_000 {
            return false;
        }
        // Advance in the same one-second steps regardless of polling rate.
        // Skip only time beyond the offline cap, preserving subsecond time
        // and the wall-clock origin of any new sleep cycle.
        let seconds = (elapsed_ms / 1_000).min(8 * 3_600);
        self.last_tick_ms = now_ms - elapsed_ms % 1_000 - seconds * 1_000;
        for _ in 0..seconds {
            self.last_tick_ms += 1_000;
            self.tick_second();
        }
        self.recompute_level();
        true
    }

    fn tick_second(&mut self) {
        if self.asleep {
            self.energy += 1.8;
            self.hunger += 0.010;
            self.happiness += 0.004;
            self.cleanliness -= 0.002;
            if self.energy >= 100.0 {
                self.asleep = false;
                self.sleep_since_ms = 0;
            }
        } else {
            self.energy -= 0.018;
            self.hunger += 0.011;
            self.happiness -= 0.004;
            self.cleanliness -= 0.006;
            if self.hunger > 80.0 {
                self.happiness -= 0.010;
            }
            if self.energy <= 0.0 {
                self.asleep = true;
                self.sleep_since_ms = self.last_tick_ms;
            }
        }
        self.clamp();
    }

    pub fn apply(&mut self, action: Action, now_ms: u64) -> bool {
        // Apply any pending passive changes first so an interaction always
        // acts on up-to-date values.
        self.tick(now_ms);
        match action {
            Action::Feed => {
                self.hunger -= 34.0;
                self.happiness += 4.0;
                self.cleanliness -= 2.0;
                self.xp += 3;
            }
            Action::Play => {
                if self.asleep {
                    self.asleep = false;
                    self.sleep_since_ms = 0;
                }
                self.happiness += 14.0;
                self.energy -= 10.0;
                self.hunger += 4.0;
                self.cleanliness -= 4.0;
                self.xp += 6;
            }
            Action::Cuddle => {
                if self.asleep {
                    self.asleep = false;
                    self.sleep_since_ms = 0;
                }
                self.happiness += 9.0;
                self.xp += 2;
            }
            Action::Sleep => {
                self.asleep = true;
                self.sleep_since_ms = now_ms;
                self.xp += 1;
            }
            Action::Wake => {
                self.asleep = false;
                self.sleep_since_ms = 0;
                self.xp += 1;
            }
            Action::Clean => {
                self.cleanliness += 38.0;
                self.happiness += 2.0;
                self.xp += 3;
            }
            Action::Dance => {
                if self.asleep {
                    self.asleep = false;
                    self.sleep_since_ms = 0;
                }
                self.happiness += 11.0;
                self.energy -= 6.0;
                self.hunger += 2.0;
                self.xp += 5;
            }
        }
        self.last_action = Some(action);
        self.last_action_ms = now_ms;
        self.clamp();
        self.recompute_level();
        true
    }

    pub fn mood(&self) -> Mood {
        if self.asleep {
            Mood::Sleeping
        } else if self.hunger >= 75.0 {
            Mood::Hungry
        } else if self.energy <= 20.0 {
            Mood::Sleepy
        } else if self.happiness <= 25.0 {
            Mood::Grumpy
        } else if self.cleanliness <= 22.0 {
            Mood::Dirty
        } else if self.happiness >= 85.0 {
            Mood::Excited
        } else if self.happiness >= 62.0 {
            Mood::Happy
        } else {
            Mood::Curious
        }
    }

    /// Progress towards the next level, 0.0..=1.0.
    pub fn level_progress(&self) -> f32 {
        let needed = xp_per_level(self.level.max(1));
        let base = xp_at_level(self.level.max(1));
        if needed == 0 {
            1.0
        } else {
            ((self.xp.saturating_sub(base)) as f32 / needed as f32).clamp(0.0, 1.0)
        }
    }

    pub fn age_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.created_at_ms)
    }

    /// Snapshot the pet as if it were observed at `now_ms`, without mutating
    /// the stored state.  Used by read-only API endpoints.
    pub fn snapshot_at(&self, now_ms: u64) -> Self {
        let mut copy = self.clone();
        copy.tick(now_ms);
        copy
    }

    fn recompute_level(&mut self) {
        let mut level = self.level.max(1);
        while self.xp >= xp_at_level(level + 1) {
            level += 1;
        }
        self.level = level;
    }

    fn clamp(&mut self) {
        self.hunger = self.hunger.clamp(0.0, 100.0);
        self.energy = self.energy.clamp(0.0, 100.0);
        self.happiness = self.happiness.clamp(0.0, 100.0);
        self.cleanliness = self.cleanliness.clamp(0.0, 100.0);
    }
}

fn xp_per_level(level: u32) -> u64 {
    40 + u64::from(level.saturating_sub(1)) * 15
}

fn xp_at_level(level: u32) -> u64 {
    (1..level.max(1)).map(xp_per_level).sum()
}

fn sanitize_name(name: String) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(32).collect();
    let trimmed = name.trim();
    if trimmed.is_empty() {
        crate::DEFAULT_PET_NAME.to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_pet_starts_healthy() {
        let pet = Pet::new("  Mochi  ", 1_000);
        assert_eq!(pet.name, "Mochi");
        assert_eq!(pet.level, 1);
        assert!(!pet.asleep);
        assert!(pet.hunger < 20.0);
        assert!(pet.energy > 80.0);
    }

    #[test]
    fn empty_name_gets_default() {
        assert_eq!(Pet::new(" \n ", 0).name, crate::DEFAULT_PET_NAME);
    }

    #[test]
    fn sleeping_restores_energy_and_wakes_at_full() {
        let mut pet = Pet::new("Mochi", 0);
        pet.energy = 10.0;
        pet.asleep = true;
        assert!(pet.tick(60_000));
        // After waking, the remaining seconds consume energy again.
        assert!(pet.energy > 99.0 && pet.energy < 100.0);
        assert!(!pet.asleep);
    }

    #[test]
    fn natural_sleep_records_its_onset_and_wakes() {
        let mut pet = Pet::new("Mochi", 0);
        pet.energy = 0.1;
        assert!(pet.tick(10_000));
        assert!(pet.asleep);
        assert!((pet.energy - 7.2).abs() < 0.001);
        assert_eq!(pet.sleep_since_ms, 6_000);

        // Further ticks must not move the animation's loop origin.
        assert!(pet.tick(20_000));
        assert_eq!(pet.sleep_since_ms, 6_000);

        assert!(pet.tick(120_000));
        assert!(!pet.asleep);
        assert_eq!(pet.sleep_since_ms, 0);
    }

    #[test]
    fn tick_carries_remainders_through_polls_and_actions() {
        let mut regular = Pet::new("Mochi", 0);
        let mut irregular = regular.clone();
        for t in (1_000..=60_000).step_by(1_000) {
            regular.tick(t);
        }
        for t in (1_500..=60_000).step_by(1_500) {
            irregular.tick(t);
        }
        assert_eq!(irregular.energy, regular.energy);
        assert_eq!(irregular.hunger, regular.hunger);
        irregular.apply(Action::Cuddle, 60_750);
        assert!(irregular.tick(61_000));
        assert_eq!(irregular.last_tick_ms, 61_000);
    }

    #[test]
    fn offline_tick_matches_regular_ticks_through_sleep_and_wake() {
        let mut regular = Pet::new("Mochi", 0);
        regular.apply(Action::Sleep, 0);
        let mut offline = regular.clone();
        for t in (1_000..=8 * 3_600_000).step_by(1_000) {
            regular.tick(t);
        }
        offline.tick(8 * 3_600_000);
        assert_eq!(
            serde_json::to_value(offline).unwrap(),
            serde_json::to_value(regular).unwrap()
        );
    }

    #[test]
    fn offline_tick_is_capped() {
        let mut pet = Pet::new("Mochi", 0);
        let mut capped = pet.clone();
        capped.tick(8 * 3_600_000);
        let year = 365 * 24 * 3_600_000;
        pet.tick(year + 500);
        assert_eq!(pet.last_tick_ms, year);
        assert_eq!(pet.energy, capped.energy);
        assert_eq!(pet.asleep, capped.asleep);
        assert_eq!(pet.happiness, capped.happiness);
        assert!(pet.tick(year + 1_000));
    }

    #[test]
    fn feeding_reduces_hunger_and_clamps() {
        let mut pet = Pet::new("Mochi", 0);
        pet.hunger = 90.0;
        pet.apply(Action::Feed, 1_000);
        assert!(pet.hunger < 60.0);
        for _ in 0..20 {
            pet.apply(Action::Feed, 1_000);
        }
        assert_eq!(pet.hunger, 0.0);
        assert!(pet.cleanliness >= 0.0);
    }

    #[test]
    fn levels_follow_xp() {
        let mut pet = Pet::new("Mochi", 0);
        pet.xp = 39;
        pet.recompute_level();
        assert_eq!(pet.level, 1);
        pet.xp = 40;
        pet.recompute_level();
        assert_eq!(pet.level, 2);
        assert!(pet.level_progress() < 0.01);
        pet.xp = 100;
        pet.recompute_level();
        assert_eq!(pet.level, 3);
    }

    #[test]
    fn mood_priority_and_actions() {
        let mut pet = Pet::new("Mochi", 0);
        pet.asleep = true;
        assert_eq!(pet.mood(), Mood::Sleeping);
        pet.asleep = false;
        pet.hunger = 90.0;
        assert_eq!(pet.mood(), Mood::Hungry);
        pet.hunger = 10.0;
        pet.energy = 10.0;
        assert_eq!(pet.mood(), Mood::Sleepy);
        pet.energy = 80.0;
        pet.happiness = 95.0;
        assert_eq!(pet.mood(), Mood::Excited);
        pet.apply(Action::Sleep, 1_000);
        assert!(pet.asleep);
        pet.apply(Action::Wake, 2_000);
        assert!(!pet.asleep);
    }

    #[test]
    fn actions_parse_aliases() {
        assert_eq!(Action::parse("PET"), Some(Action::Cuddle));
        assert_eq!(Action::parse("bath"), Some(Action::Clean));
        assert_eq!(Action::parse("unknown"), None);
        assert_eq!(Species::parse("kitty"), Some(Species::Cat));
    }

    #[test]
    fn snapshot_does_not_mutate() {
        let pet = Pet::new("Mochi", 0);
        let snap = pet.snapshot_at(3_600_000);
        assert_eq!(pet.last_tick_ms, 0);
        assert!(snap.hunger > pet.hunger);
    }

    #[test]
    fn actions_record_the_last_animation_trigger() {
        let mut pet = Pet::new("Mochi", 0);
        assert_eq!(pet.last_action, None);
        pet.apply(Action::Dance, 5_000);
        assert_eq!(pet.last_action, Some(Action::Dance));
        assert_eq!(pet.last_action_ms, 5_000);
    }

    #[test]
    fn json_roundtrip_keeps_state() {
        let mut pet = Pet::new("Mochi", 0);
        pet.apply(Action::Play, 1_000);
        let json = serde_json::to_string(&pet).unwrap();
        let back: Pet = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, pet.name);
        assert_eq!(back.xp, pet.xp);
        assert_eq!(back.last_action, Some(Action::Play));
        assert_eq!(back.last_action_ms, 1_000);
    }
}
