//! Persistent config: group membership (chat), per-app volume trims and mutes,
//! the mix, and autostart. Stored as JSON at %APPDATA%\bilano\config.json.

use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::hotkeys::{self, Action};

const APP_DIR: &str = "bilano";
/// Pre-2.0, when the app was called ChatMix. Only read once, by `migrate_legacy`.
const LEGACY_APP_DIR: &str = "chatmix";
pub const KNOB_STEP_PERCENT_RANGE: RangeInclusive<u8> = 1..=100;

fn default_knob_step_percent() -> u8 {
    2
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeKeyMode {
    WindowsOnly,
    WindowsFirst,
    BilanoFirst,
}

impl VolumeKeyMode {
    pub const ALL: [Self; 3] = [Self::WindowsOnly, Self::WindowsFirst, Self::BilanoFirst];

    pub fn label(self) -> &'static str {
        match self {
            Self::WindowsOnly => "Windows only",
            Self::WindowsFirst => "Windows first",
            Self::BilanoFirst => "Bilano first",
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    /// Exe basenames (lowercased) treated as Chat; everything else is Game.
    pub chat: Vec<String>,
    /// Per-app volume trim, exe(lowercased) -> [0.0, 1.0]. Absent = 1.0 (full).
    /// Only non-default trims are stored, so old configs load unchanged.
    #[serde(default)]
    pub volume: HashMap<String, f32>,
    /// Exe basenames (lowercased) that are muted.
    #[serde(default)]
    pub muted: Vec<String>,
    /// Last mix in [-1.0, 1.0].
    pub mix: f32,
    /// Start with Windows.
    pub autostart: bool,
    /// Global hotkeys, action -> binding string (see `hotkeys`). Only bindings
    /// that differ from the default are stored, so a config written before
    /// hotkeys were customisable still loads and keeps working.
    #[serde(default)]
    pub hotkeys: HashMap<String, String>,
    /// Listen for the configured remapped knob inputs.
    #[serde(default)]
    pub keyboard_knob: bool,
    #[serde(default = "hotkeys::default_knob_bindings")]
    pub knob_bindings: [String; 3],
    /// Use the standard Windows volume keys for the balance dial.
    #[serde(default)]
    pub volume_knob: bool,
    /// Use Windows first. Hold Ctrl to switch to Bilano instead.
    #[serde(default)]
    pub volume_knob_requires_ctrl: bool,
    /// Pressing the knob toggles mute when enabled, or centers the mix otherwise.
    #[serde(default)]
    pub knob_press_mutes: bool,
    /// Percentage points to move the mix per knob notch.
    #[serde(default = "default_knob_step_percent")]
    pub knob_step_percent: u8,
    /// Temporary mute of the mix. Each new launch starts unmuted.
    #[serde(skip)]
    pub mix_muted: bool,
}

/// The config key an action is stored under. Stable across renames of the
/// `Action` variants, since it ends up in a user's `config.json`.
fn hotkey_key(action: Action) -> &'static str {
    match action {
        Action::Chat => "chat",
        Action::Game => "game",
        Action::Center => "center",
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            chat: vec!["discord.exe".into()],
            volume: HashMap::new(),
            muted: Vec::new(),
            mix: 0.0,
            autostart: false,
            hotkeys: HashMap::new(),
            keyboard_knob: false,
            knob_bindings: hotkeys::default_knob_bindings(),
            volume_knob: false,
            volume_knob_requires_ctrl: false,
            knob_press_mutes: false,
            knob_step_percent: default_knob_step_percent(),
            mix_muted: false,
        }
    }
}

fn appdata_dir(name: &str) -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(base).join(name))
}

impl Config {
    pub fn volume_key_mode(&self) -> VolumeKeyMode {
        if !self.volume_knob {
            VolumeKeyMode::WindowsOnly
        } else if self.volume_knob_requires_ctrl {
            VolumeKeyMode::WindowsFirst
        } else {
            VolumeKeyMode::BilanoFirst
        }
    }

    pub fn set_volume_key_mode(&mut self, mode: VolumeKeyMode) {
        self.volume_knob = mode != VolumeKeyMode::WindowsOnly;
        self.volume_knob_requires_ctrl = mode == VolumeKeyMode::WindowsFirst;
    }

    pub fn knob_step_percent(&self) -> u8 {
        self.knob_step_percent.clamp(
            *KNOB_STEP_PERCENT_RANGE.start(),
            *KNOB_STEP_PERCENT_RANGE.end(),
        )
    }

    pub fn press_knob(&mut self) {
        if self.knob_press_mutes {
            self.mix_muted = !self.mix_muted;
        } else {
            self.mix = 0.0;
        }
    }

    pub fn path() -> Option<PathBuf> {
        Some(appdata_dir(APP_DIR)?.join("config.json"))
    }

    /// One-shot migration of a pre-2.0 ChatMix config into `%APPDATA%\bilano`.
    /// Without it the rename would silently reset every tag, trim and mute.
    ///
    /// Returns whether a legacy config was actually migrated. The caller uses
    /// that to also fix up the autostart entry, which still points at the old
    /// exe name. An existing new config prevents another migration.
    /// Call before `load()`.
    pub fn migrate_legacy() -> bool {
        let (Some(new), Some(legacy_dir)) = (Self::path(), appdata_dir(LEGACY_APP_DIR)) else {
            return false;
        };
        let legacy = legacy_dir.join("config.json");
        if new.exists() || !legacy.exists() {
            return false;
        }
        let Some(dir) = new.parent() else { return false };
        if std::fs::create_dir_all(dir).is_err() || std::fs::copy(&legacy, &new).is_err() {
            return false; // leave the old config alone so a later run can retry
        }
        let _ = std::fs::remove_file(legacy);
        let _ = std::fs::remove_dir(&legacy_dir); // Leave any other files alone.
        true
    }

    pub fn load() -> Config {
        Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Some(p) = Self::path() {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(s) = serde_json::to_string_pretty(self) {
                let _ = std::fs::write(p, s);
            }
        }
    }

    // --- group membership ---

    pub fn chat_set(&self) -> HashSet<String> {
        self.chat.iter().map(|s| s.to_lowercase()).collect()
    }

    pub fn is_chat(&self, exe: &str) -> bool {
        self.chat.iter().any(|c| c.eq_ignore_ascii_case(exe))
    }

    pub fn set_chat(&mut self, exe: &str, on: bool) {
        let e = exe.to_lowercase();
        let has = self.is_chat(&e);
        if on && !has {
            self.chat.push(e);
        } else if !on && has {
            self.chat.retain(|c| !c.eq_ignore_ascii_case(&e));
        }
    }

    // --- per-app volume trim ---

    pub fn volume_of(&self, exe: &str) -> f32 {
        self.volume
            .get(&exe.to_lowercase())
            .copied()
            .unwrap_or(1.0)
            .clamp(0.0, 1.0)
    }

    pub fn set_volume(&mut self, exe: &str, v: f32) {
        let key = exe.to_lowercase();
        let v = v.clamp(0.0, 1.0);
        if v >= 0.999 {
            self.volume.remove(&key); // default (full), so don't persist
        } else {
            self.volume.insert(key, v);
        }
    }

    // --- per-app mute ---

    pub fn is_muted(&self, exe: &str) -> bool {
        self.muted.iter().any(|m| m.eq_ignore_ascii_case(exe))
    }

    pub fn muted_set(&self) -> HashSet<String> {
        self.muted.iter().map(|s| s.to_lowercase()).collect()
    }

    pub fn set_muted(&mut self, exe: &str, on: bool) {
        let e = exe.to_lowercase();
        self.muted.retain(|m| !m.eq_ignore_ascii_case(&e));
        if on {
            self.muted.push(e);
        }
    }

    /// Drop every saved setting for an app: group tag, trim and mute. An app
    /// with nothing saved is no longer "known", so if it isn't running its row
    /// disappears from the list. This is what the row's "x" button does.
    pub fn forget(&mut self, exe: &str) {
        let e = exe.to_lowercase();
        self.chat.retain(|c| !c.eq_ignore_ascii_case(&e));
        self.muted.retain(|m| !m.eq_ignore_ascii_case(&e));
        self.volume.remove(&e);
    }

    // --- global hotkeys ---

    /// The binding for an action, or its default when nothing is stored.
    pub fn hotkey(&self, action: Action) -> String {
        self.hotkeys
            .get(hotkey_key(action))
            .cloned()
            .unwrap_or_else(|| action.default_binding().to_string())
    }

    pub fn validate_knob_bindings(&self, bindings: &[String; 3]) -> Result<[String; 3], String> {
        let mut normalized = [const { String::new() }; 3];
        let mut ids = [0; 3];
        for (index, binding) in bindings.iter().enumerate() {
            let label = hotkeys::KNOB_BINDING_LABELS[index];
            let key = hotkeys::parse_knob_binding(binding).ok_or_else(|| {
                format!("{label}: enter a function key or a shortcut such as Ctrl+F16.")
            })?;
            if ids[..index].contains(&key.id()) {
                return Err(format!("{label}: choose a different binding for each knob action."));
            }
            for action in Action::ALL {
                if hotkeys::parse_or_default(&self.hotkey(action), action).id() == key.id() {
                    return Err(format!("{label}: already used by {}.", action.label()));
                }
            }
            ids[index] = key.id();
            normalized[index] = key.into_string();
        }
        Ok(normalized)
    }

    /// Set a binding. Storing the default removes the entry instead, so a
    /// config that has never been customised stays free of hotkey noise and
    /// keeps following the defaults if they ever change.
    pub fn set_hotkey(&mut self, action: Action, binding: &str) {
        let key = hotkey_key(action);
        if binding == action.default_binding() {
            self.hotkeys.remove(key);
        } else {
            self.hotkeys.insert(key.to_string(), binding.to_string());
        }
    }

    /// Restore the factory bindings.
    pub fn reset_hotkeys(&mut self) {
        self.hotkeys.clear();
    }

    /// Whether any binding has been changed from its default (drives whether
    /// the "Reset" affordance is worth showing).
    pub fn hotkeys_customised(&self) -> bool {
        Action::ALL.iter().any(|a| !self.is_default_hotkey(*a))
    }

    fn is_default_hotkey(&self, action: Action) -> bool {
        self.hotkey(action) == action.default_binding()
    }

    /// Every exe that has any saved setting (for showing not-currently-running apps).
    pub fn known_apps(&self) -> HashSet<String> {
        let mut s = self.chat_set();
        s.extend(self.volume.keys().cloned());
        s.extend(self.muted_set());
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_centered_with_discord() {
        let c = Config::default();
        assert_eq!(c.mix, 0.0);
        assert!(!c.autostart);
        assert!(c.chat.iter().any(|x| x == "discord.exe"));
        assert!(c.volume.is_empty());
        assert!(c.muted.is_empty());
    }

    #[test]
    fn chat_set_lowercases_and_dedups() {
        let c = Config {
            chat: vec!["Discord.EXE".into(), "discord.exe".into(), "Steam.exe".into()],
            ..Default::default()
        };
        let s = c.chat_set();
        assert!(s.contains("discord.exe"));
        assert!(s.contains("steam.exe"));
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn volume_defaults_to_full_and_is_case_insensitive() {
        let mut c = Config::default();
        assert_eq!(c.volume_of("game.exe"), 1.0);
        c.set_volume("Game.exe", 0.5);
        assert_eq!(c.volume_of("game.exe"), 0.5); // stored lowercased
        // setting back to full removes the key (keeps config minimal)
        c.set_volume("game.exe", 1.0);
        assert_eq!(c.volume_of("game.exe"), 1.0);
        assert!(c.volume.is_empty());
    }

    #[test]
    fn mute_toggles_case_insensitively() {
        let mut c = Config::default();
        assert!(!c.is_muted("spotify.exe"));
        c.set_muted("Spotify.exe", true);
        assert!(c.is_muted("spotify.exe"));
        c.set_muted("spotify.exe", false);
        assert!(!c.is_muted("spotify.exe"));
    }

    #[test]
    fn forget_clears_every_saved_setting_and_unknows_the_app() {
        let mut c = Config::default();
        c.set_chat("Vlc.exe", true);
        c.set_volume("vlc.exe", 0.5);
        c.set_muted("vlc.exe", true);
        assert!(c.known_apps().contains("vlc.exe"));

        c.forget("VLC.EXE"); // case-insensitive, like every other lookup
        assert!(!c.is_chat("vlc.exe"));
        assert!(!c.is_muted("vlc.exe"));
        assert_eq!(c.volume_of("vlc.exe"), 1.0);
        assert!(!c.known_apps().contains("vlc.exe"));
        // other apps are untouched
        assert!(c.is_chat("discord.exe"));
    }

    #[test]
    fn forget_is_harmless_for_an_unknown_app() {
        let mut c = Config::default();
        c.forget("never-seen.exe");
        assert!(c.is_chat("discord.exe"));
    }

    #[test]
    fn hotkeys_default_when_nothing_is_stored() {
        let c = Config::default();
        for a in Action::ALL {
            assert_eq!(c.hotkey(a), a.default_binding());
        }
        assert!(!c.hotkeys_customised());
    }

    #[test]
    fn setting_a_hotkey_persists_it_and_setting_the_default_clears_it() {
        let mut c = Config::default();
        c.set_hotkey(Action::Chat, "control+shift+KeyQ");
        assert_eq!(c.hotkey(Action::Chat), "control+shift+KeyQ");
        assert!(c.hotkeys_customised());
        // The other two are untouched.
        assert_eq!(c.hotkey(Action::Game), Action::Game.default_binding());

        c.set_hotkey(Action::Chat, Action::Chat.default_binding());
        assert_eq!(c.hotkey(Action::Chat), Action::Chat.default_binding());
        assert!(c.hotkeys.is_empty(), "the default is not persisted");
        assert!(!c.hotkeys_customised());
    }

    #[test]
    fn reset_hotkeys_restores_the_defaults() {
        let mut c = Config::default();
        c.set_hotkey(Action::Chat, "control+shift+KeyQ");
        c.set_hotkey(Action::Center, "alt+F8");
        c.reset_hotkeys();
        for a in Action::ALL {
            assert_eq!(c.hotkey(a), a.default_binding());
        }
        assert!(!c.hotkeys_customised());
    }

    #[test]
    fn hotkeys_survive_a_json_round_trip() {
        let mut c = Config::default();
        c.set_hotkey(Action::Game, "alt+F8");
        c.keyboard_knob = true;
        c.volume_knob = true;
        c.volume_knob_requires_ctrl = true;
        c.knob_bindings[0] = "F16".to_owned();
        c.knob_press_mutes = true;
        c.knob_step_percent = 5;
        c.mix_muted = true;
        let back: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back.hotkey(Action::Game), "alt+F8");
        assert_eq!(back.hotkey(Action::Chat), Action::Chat.default_binding());
        assert!(back.keyboard_knob);
        assert!(back.volume_knob);
        assert_eq!(back.volume_key_mode(), VolumeKeyMode::WindowsFirst);
        assert_eq!(back.knob_bindings[0], "F16");
        assert!(back.knob_press_mutes);
        assert_eq!(back.knob_step_percent(), 5);
        assert!(!back.mix_muted);
    }

    #[test]
    fn a_config_written_before_hotkeys_existed_still_loads() {
        let json = r#"{"chat":["discord.exe"],"volume":{},"muted":[],"mix":0.1,"autostart":true}"#;
        let c: Config = serde_json::from_str(json).unwrap();
        assert!(c.autostart);
        assert!(!c.keyboard_knob);
        assert!(!c.volume_knob);
        assert_eq!(c.volume_key_mode(), VolumeKeyMode::WindowsOnly);
        assert_eq!(c.knob_bindings, hotkeys::default_knob_bindings());
        assert!(!c.knob_press_mutes);
        assert_eq!(c.knob_step_percent(), 2);
        for a in Action::ALL {
            assert_eq!(c.hotkey(a), a.default_binding());
        }
    }

    #[test]
    fn knob_press_centers_by_default_and_can_toggle_mute_at_the_current_mix() {
        let mut c = Config { mix: 0.5, ..Config::default() };
        c.press_knob();
        assert_eq!(c.mix, 0.0);
        assert!(!c.mix_muted);

        c.mix = 0.5;
        c.knob_press_mutes = true;
        assert!(!c.mix_muted);
        c.press_knob();
        assert!(c.mix_muted);
        assert_eq!(c.mix, 0.5);
        c.press_knob();
        assert!(!c.mix_muted);
        assert_eq!(c.mix, 0.5);
    }

    #[test]
    fn existing_enabled_volume_keys_still_capture_without_ctrl() {
        let json = r#"{"chat":[],"mix":0.0,"autostart":false,"volume_knob":true}"#;
        let mut c: Config = serde_json::from_str(json).unwrap();
        assert_eq!(c.volume_key_mode(), VolumeKeyMode::BilanoFirst);
        c.set_volume_key_mode(VolumeKeyMode::WindowsFirst);
        assert_eq!(c.volume_key_mode(), VolumeKeyMode::WindowsFirst);
        c.set_volume_key_mode(VolumeKeyMode::WindowsOnly);
        assert_eq!(c.volume_key_mode(), VolumeKeyMode::WindowsOnly);
    }

    #[test]
    fn old_pause_binding_does_not_count_as_a_custom_shortcut() {
        let json = r#"{"chat":[],"mix":0.0,"autostart":false,"hotkeys":{"toggle_knobs":"control+alt+F10"}}"#;
        let c: Config = serde_json::from_str(json).unwrap();
        assert!(!c.hotkeys_customised());
    }

    #[test]
    fn knob_bindings_accept_via_function_keys_and_reject_conflicts() {
        let c = Config::default();
        let mut bindings = ["KC_F16", "Ctrl+F17", "F18"].map(str::to_owned);
        let normalized = c.validate_knob_bindings(&bindings).unwrap();
        assert_eq!(normalized, ["F16", "control+F17", "F18"]);
        bindings[2] = "F16".into();
        assert!(c.validate_knob_bindings(&bindings).is_err());
        bindings[2] = c.hotkey(Action::Center);
        assert!(c.validate_knob_bindings(&bindings).is_err());
        bindings[2] = "A".into();
        assert!(c.validate_knob_bindings(&bindings).is_err());
    }

    #[test]
    fn old_format_json_migrates() {
        // A pre-v1.6 config with no volume/muted fields must still load.
        let json = r#"{"chat":["discord.exe"],"mix":-0.2,"autostart":true}"#;
        let c: Config = serde_json::from_str(json).unwrap();
        assert!(c.is_chat("discord.exe"));
        assert!((c.mix + 0.2).abs() < 1e-6);
        assert!(c.autostart);
        assert!(c.volume.is_empty());
        assert!(c.muted.is_empty());
        assert_eq!(c.volume_of("discord.exe"), 1.0);
    }

    #[test]
    fn json_round_trips_with_new_fields() {
        let mut c = Config {
            mix: -0.3,
            ..Default::default()
        };
        c.set_volume("game.exe", 0.4);
        c.set_muted("spotify.exe", true);
        let json = serde_json::to_string(&c).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.volume_of("game.exe"), 0.4);
        assert!(back.is_muted("spotify.exe"));
        assert!((back.mix - c.mix).abs() < 1e-6);
    }
}
