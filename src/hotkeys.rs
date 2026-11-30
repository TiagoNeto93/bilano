//! Global hotkey bindings: what they are, how they're stored, and how a key
//! press in the window turns into one.
//!
//! Everything here is pure so it can be unit-tested. Registration itself lives
//! on the tray thread (`tray.rs`), which owns the `GlobalHotKeyManager` and the
//! message loop that receives `WM_HOTKEY`.
//!
//! Bindings are stored in the config as strings like `"control+alt+ArrowLeft"`.
//! That is `global_hotkey`'s own format: `HotKey::into_string` produces it and
//! `HotKey::from_str` parses it, so it round-trips, and it stays readable if
//! anyone edits `config.json` by hand.

use std::str::FromStr;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use eframe::egui;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};

/// Shared between the window and the tray thread, which owns the hotkey
/// manager and is the only place registration may happen (see `tray.rs`).
#[derive(Default)]
pub struct Bus {
    /// Set by the window while it waits for the user to press a combo. The
    /// tray thread releases every hotkey for as long as it's true, otherwise a
    /// registered combo is swallowed by the OS and never reaches our window,
    /// making the current bindings impossible to re-enter.
    pub capturing: AtomicBool,
    /// The last registration failure, for the window to show. Windows refuses
    /// a combo another application already holds, and that's only knowable at
    /// registration time.
    pub error: Mutex<Option<String>>,
}

impl Bus {
    pub fn new() -> Arc<Self> {
        Arc::new(Bus::default())
    }

    pub fn set_error(&self, msg: String) {
        if let Ok(mut e) = self.error.lock() {
            *e = Some(msg);
        }
    }

    pub fn take_error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|mut e| e.take())
    }

    pub fn clear_error(&self) {
        if let Ok(mut e) = self.error.lock() {
            *e = None;
        }
    }
}

/// The configurable shortcuts, ordered as they read in the window.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    Chat,
    Game,
    Center,
}

impl Action {
    pub const ALL: [Action; 3] = [Action::Chat, Action::Game, Action::Center];

    /// The word shown next to the binding in the window.
    pub fn label(self) -> &'static str {
        match self {
            Action::Chat => "Chat",
            Action::Game => "Game",
            Action::Center => "Center",
        }
    }

    /// The factory binding, used on a fresh install and by "Reset".
    pub fn default_binding(self) -> &'static str {
        match self {
            Action::Chat => "control+alt+ArrowLeft",
            Action::Game => "control+alt+ArrowRight",
            Action::Center => "control+alt+ArrowDown",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MixAction {
    Shortcut(Action),
    KnobLeft,
    KnobRight,
    KnobPress,
}

/// Additional bindings for keyboards that can remap their knob.
pub const KNOB_BINDINGS: [(MixAction, &str); 3] = [
    (MixAction::KnobLeft, "F13"),
    (MixAction::KnobRight, "F14"),
    (MixAction::KnobPress, "F15"),
];
pub const KNOB_BINDING_LABELS: [&str; 3] = ["Toward Chat", "Toward Game", "Press"];

pub fn default_knob_bindings() -> [String; 3] {
    KNOB_BINDINGS.map(|(_, key)| key.to_owned())
}

pub fn parse_knob_binding(binding: &str) -> Option<HotKey> {
    let binding = binding.trim().to_ascii_uppercase();
    let key = parse(binding.strip_prefix("KC_").unwrap_or(&binding))?;
    if matches!(key.key, Code::F12 | Code::AudioVolumeDown | Code::AudioVolumeUp | Code::AudioVolumeMute) {
        return None;
    }
    let function_key = key.key.to_string().strip_prefix('F')
        .and_then(|number| number.parse::<u8>().ok())
        .is_some_and(|number| (1..=24).contains(&number));
    let modifier = Modifiers::CONTROL | Modifiers::ALT | Modifiers::SUPER;
    (function_key || key.mods.intersects(modifier)).then_some(key)
}

/// Parse a stored binding. `None` means the string is unusable (hand-edited to
/// nonsense, or written by a future version), in which case callers fall back
/// to the default rather than leaving the action dead.
pub fn parse(binding: &str) -> Option<HotKey> {
    HotKey::from_str(binding).ok()
}

/// Parse, falling back to the action's default if the stored value is broken.
pub fn parse_or_default(binding: &str, action: Action) -> HotKey {
    parse(binding).unwrap_or_else(|| {
        parse(action.default_binding()).expect("built-in default binding must parse")
    })
}

/// Render a binding the way it's shown in the window: `Ctrl+Alt+←`.
///
/// Deliberately not `HotKey`'s own `Display`, which prints the storage form
/// (`control+alt+ArrowLeft`). Arrows become glyphs because Segoe UI has them
/// and the window is narrow.
pub fn pretty(binding: &str) -> String {
    let Some(hk) = parse(binding) else {
        return "unset".to_string();
    };
    let mut out = String::new();
    // Fixed order, so the same combo always reads the same way.
    if hk.mods.contains(Modifiers::CONTROL) {
        out.push_str("Ctrl+");
    }
    if hk.mods.contains(Modifiers::ALT) {
        out.push_str("Alt+");
    }
    if hk.mods.contains(Modifiers::SHIFT) {
        out.push_str("Shift+");
    }
    if hk.mods.contains(Modifiers::SUPER) {
        out.push_str("Win+");
    }
    out.push_str(&pretty_key(&hk.key.to_string()));
    out
}

/// The key half of a binding, shortened for display.
fn pretty_key(code: &str) -> String {
    match code {
        "ArrowLeft" => "←".into(),
        "ArrowRight" => "→".into(),
        "ArrowUp" => "↑".into(),
        "ArrowDown" => "↓".into(),
        "PageUp" => "PgUp".into(),
        "PageDown" => "PgDn".into(),
        "Escape" => "Esc".into(),
        "Delete" => "Del".into(),
        "Insert" => "Ins".into(),
        "Backslash" => "\\".into(),
        "BracketLeft" => "[".into(),
        "BracketRight" => "]".into(),
        "Semicolon" => ";".into(),
        "Quote" => "'".into(),
        "Backquote" => "`".into(),
        "Comma" => ",".into(),
        "Period" => ".".into(),
        "Slash" => "/".into(),
        "Minus" => "-".into(),
        "Equal" => "=".into(),
        // "KeyA" -> "A", "Digit1" -> "1", "Numpad5" -> "Num5".
        other => other
            .strip_prefix("Key")
            .or_else(|| other.strip_prefix("Digit"))
            .map(str::to_string)
            .or_else(|| other.strip_prefix("Numpad").map(|n| format!("Num{n}")))
            .unwrap_or_else(|| other.to_string()),
    }
}

/// Why a proposed binding was rejected before we ever tried to register it.
#[derive(Debug, PartialEq, Eq)]
pub enum Rejected {
    /// No Ctrl/Alt/Win. A bare key would swallow that keystroke system-wide.
    NeedsModifier,
    /// Already bound to another action, which would make one of them dead.
    AlreadyUsed(Action),
}

impl Rejected {
    pub fn message(&self) -> String {
        match self {
            Rejected::NeedsModifier => {
                "Needs Ctrl, Alt or Win, otherwise it would swallow that key everywhere.".into()
            }
            Rejected::AlreadyUsed(a) => format!("Already used by {}.", a.label()),
        }
    }
}

/// Check a proposed binding against the rules that don't need the OS: it must
/// carry a real modifier, and it can't collide with another shortcut.
/// Whether Windows will actually grant it is a separate question, answered by
/// `tray.rs` when it registers.
pub fn check(
    proposed: &str,
    for_action: Action,
    current: impl Fn(Action) -> String,
) -> Result<(), Rejected> {
    let Some(hk) = parse(proposed) else {
        return Err(Rejected::NeedsModifier);
    };
    // Shift alone doesn't count: Shift+A is just "A" to most of Windows.
    let real = Modifiers::CONTROL | Modifiers::ALT | Modifiers::SUPER;
    if !hk.mods.intersects(real) {
        return Err(Rejected::NeedsModifier);
    }
    for other in Action::ALL {
        if other != for_action {
            if let Some(existing) = parse(&current(other)) {
                if existing.id() == hk.id() {
                    return Err(Rejected::AlreadyUsed(other));
                }
            }
        }
    }
    Ok(())
}

/// Build a storage-format binding from a key press in our own window.
///
/// `None` for keys we refuse to bind: modifiers on their own (they arrive as
/// key presses too), and anything without a `global_hotkey` equivalent.
pub fn from_key_press(key: egui::Key, mods: egui::Modifiers) -> Option<String> {
    let code = code_for(key)?;
    let mut out = String::new();
    if mods.ctrl {
        out.push_str("control+");
    }
    if mods.alt {
        out.push_str("alt+");
    }
    if mods.shift {
        out.push_str("shift+");
    }
    if mods.command && !mods.ctrl {
        out.push_str("super+"); // Windows key; egui folds Ctrl into `command`
    }
    out.push_str(code);
    Some(out)
}

/// egui's key names to `global_hotkey`'s `Code` names. Only keys that exist on
/// both sides are offered; anything missing here simply can't be bound.
fn code_for(key: egui::Key) -> Option<&'static str> {
    use egui::Key::*;
    Some(match key {
        ArrowLeft => "ArrowLeft",
        ArrowRight => "ArrowRight",
        ArrowUp => "ArrowUp",
        ArrowDown => "ArrowDown",
        Home => "Home",
        End => "End",
        PageUp => "PageUp",
        PageDown => "PageDown",
        Insert => "Insert",
        Delete => "Delete",
        Backspace => "Backspace",
        Enter => "Enter",
        Space => "Space",
        Tab => "Tab",
        Minus => "Minus",
        Equals => "Equal",
        OpenBracket => "BracketLeft",
        CloseBracket => "BracketRight",
        Backslash => "Backslash",
        Semicolon => "Semicolon",
        Quote => "Quote",
        Backtick => "Backquote",
        Comma => "Comma",
        Period => "Period",
        Slash => "Slash",
        Num0 => "Digit0",
        Num1 => "Digit1",
        Num2 => "Digit2",
        Num3 => "Digit3",
        Num4 => "Digit4",
        Num5 => "Digit5",
        Num6 => "Digit6",
        Num7 => "Digit7",
        Num8 => "Digit8",
        Num9 => "Digit9",
        A => "KeyA",
        B => "KeyB",
        C => "KeyC",
        D => "KeyD",
        E => "KeyE",
        F => "KeyF",
        G => "KeyG",
        H => "KeyH",
        I => "KeyI",
        J => "KeyJ",
        K => "KeyK",
        L => "KeyL",
        M => "KeyM",
        N => "KeyN",
        O => "KeyO",
        P => "KeyP",
        Q => "KeyQ",
        R => "KeyR",
        S => "KeyS",
        T => "KeyT",
        U => "KeyU",
        V => "KeyV",
        W => "KeyW",
        X => "KeyX",
        Y => "KeyY",
        Z => "KeyZ",
        F1 => "F1",
        F2 => "F2",
        F3 => "F3",
        F4 => "F4",
        F5 => "F5",
        F6 => "F6",
        F7 => "F7",
        F8 => "F8",
        F9 => "F9",
        F10 => "F10",
        F11 => "F11",
        F12 => "F12",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_and_knob_bindings_parse_and_are_all_different() {
        let mut ids = Vec::new();
        let defaults = Action::ALL.map(Action::default_binding);
        for binding in defaults.into_iter().chain(KNOB_BINDINGS.map(|(_, key)| key)) {
            let hk = parse(binding).expect("built-in binding must parse");
            ids.push(hk.id());
        }
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 6);
    }

    #[test]
    fn storage_form_round_trips() {
        // What we write must be what we can read back, or a saved binding
        // would quietly revert to the default on the next launch.
        for a in Action::ALL {
            let hk = parse(a.default_binding()).unwrap();
            let written = hk.into_string();
            let back = parse(&written).expect("round trip");
            assert_eq!(back.id(), hk.id(), "{written} did not round trip");
        }
    }

    #[test]
    fn pretty_renders_the_defaults_as_shown_in_the_window() {
        assert_eq!(pretty(Action::Chat.default_binding()), "Ctrl+Alt+←");
        assert_eq!(pretty(Action::Game.default_binding()), "Ctrl+Alt+→");
        assert_eq!(pretty(Action::Center.default_binding()), "Ctrl+Alt+↓");
    }

    #[test]
    fn pretty_shortens_key_names() {
        assert_eq!(pretty("control+KeyM"), "Ctrl+M");
        assert_eq!(pretty("alt+Digit4"), "Alt+4");
        assert_eq!(pretty("control+shift+F5"), "Ctrl+Shift+F5");
        assert_eq!(pretty("super+KeyG"), "Win+G");
        assert_eq!(pretty("control+alt+PageUp"), "Ctrl+Alt+PgUp");
    }

    #[test]
    fn pretty_orders_modifiers_consistently() {
        // Same combo, written either way round, reads the same.
        assert_eq!(pretty("alt+control+KeyQ"), pretty("control+alt+KeyQ"));
    }

    #[test]
    fn pretty_says_unset_for_junk() {
        assert_eq!(pretty("not a hotkey"), "unset");
        assert_eq!(pretty(""), "unset");
    }

    #[test]
    fn broken_binding_falls_back_to_the_default() {
        let hk = parse_or_default("garbage", Action::Game);
        assert_eq!(hk.id(), parse(Action::Game.default_binding()).unwrap().id());
    }

    fn defaults(a: Action) -> String {
        a.default_binding().to_string()
    }

    #[test]
    fn check_requires_a_real_modifier() {
        assert_eq!(check("KeyM", Action::Chat, defaults), Err(Rejected::NeedsModifier));
        // Shift alone is not enough: Shift+A is just "A" to most of Windows.
        assert_eq!(
            check("shift+KeyM", Action::Chat, defaults),
            Err(Rejected::NeedsModifier)
        );
        assert!(check("control+KeyM", Action::Chat, defaults).is_ok());
        assert!(check("alt+KeyM", Action::Chat, defaults).is_ok());
        assert!(check("super+KeyM", Action::Chat, defaults).is_ok());
    }

    #[test]
    fn check_rejects_a_combo_another_action_already_has() {
        // Game's default, offered for Chat.
        assert_eq!(
            check(Action::Game.default_binding(), Action::Chat, defaults),
            Err(Rejected::AlreadyUsed(Action::Game))
        );
        // Re-confirming an action's own current binding is fine.
        assert!(check(Action::Chat.default_binding(), Action::Chat, defaults).is_ok());
    }

    #[test]
    fn check_rejects_junk() {
        assert_eq!(check("", Action::Chat, defaults), Err(Rejected::NeedsModifier));
    }

    #[test]
    fn key_press_builds_a_binding_that_parses_back() {
        let mods = egui::Modifiers {
            ctrl: true,
            alt: true,
            ..Default::default()
        };
        let s = from_key_press(egui::Key::ArrowLeft, mods).unwrap();
        assert_eq!(s, Action::Chat.default_binding());
        assert!(parse(&s).is_some());
    }

    #[test]
    fn key_press_covers_letters_digits_and_function_keys() {
        let ctrl = egui::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        for (key, want) in [
            (egui::Key::M, "control+KeyM"),
            (egui::Key::Num7, "control+Digit7"),
            (egui::Key::F9, "control+F9"),
            (egui::Key::Space, "control+Space"),
        ] {
            let s = from_key_press(key, ctrl).unwrap();
            assert_eq!(s, want);
            assert!(parse(&s).is_some(), "{s} must parse back");
        }
    }

    #[test]
    fn every_mapped_key_parses_back() {
        // A name that egui and global_hotkey disagree on would produce a
        // binding we could store but never register.
        use egui::Key;
        for key in Key::ALL {
            if let Some(code) = code_for(*key) {
                let binding = format!("control+{code}");
                assert!(
                    parse(&binding).is_some(),
                    "{key:?} maps to {code}, which global_hotkey cannot parse"
                );
            }
        }
    }
}
