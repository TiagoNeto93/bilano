//! Core Audio engine: game/chat balance by per-application session ducking.
//!
//! No virtual driver. We enumerate the audio *sessions* on the default render
//! endpoint and set each session's volume via `ISimpleAudioVolume`. Each app's
//! final volume is a gain chain:
//!
//!   effective = taper(group_level(mix)) * per-app-trim * (muted ? 0 : 1)
//!
//! The engine reads the shared `Config` and re-applies on an `Apply` wake (sent
//! whenever the UI/tray/hotkeys change something) or once a second to catch
//! newly-started apps. All COM work happens on the engine thread.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use windows::core::{Interface, Result};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    eConsole, eRender, AudioSessionStateExpired, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::core::PWSTR;

use crate::config::Config;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    Chat,
    Game,
}

/// A currently-detected audio app (deduped by exe name).
#[derive(Clone, Debug)]
pub struct AppInfo {
    pub exe: String, // lowercased basename, e.g. "discord.exe"
    pub label: String,
    pub active: bool,
}

impl AppInfo {
    pub fn remembered(exe: String) -> Self {
        Self { label: display_name(&exe), exe, active: false }
    }
}

/// Shared read-side state the UI can observe.
pub struct Shared {
    pub apps: Mutex<Vec<AppInfo>>,
}

impl Shared {
    pub fn new() -> Arc<Self> {
        Arc::new(Shared {
            apps: Mutex::new(Vec::new()),
        })
    }
}

/// Commands the UI/tray send to the engine thread.
pub enum Cmd {
    /// Re-read the config and apply immediately.
    Apply,
    /// Restore every app to full volume and stop.
    Quit,
}

/// Perceptual "level" [0,1] for a group at a given mix. 1 = full, 0 = off.
fn group_level(mix: f32, g: Group) -> f32 {
    match g {
        // mix > 0 favors Game -> Game stays full, Chat attenuates.
        Group::Game => (1.0 + mix).clamp(0.0, 1.0),
        Group::Chat => (1.0 - mix).clamp(0.0, 1.0),
    }
}

/// Floor of the dial fade in decibels; equal dial movement = equal perceived
/// loudness change (a smooth fade instead of a sudden drop near the end).
const MIN_DB: f32 = -40.0;

/// Map a perceptual level [0,1] to a linear amplitude [0,1] with a dB taper.
fn taper(level: f32) -> f32 {
    if level <= 0.001 {
        0.0
    } else if level >= 0.999 {
        1.0
    } else {
        let db = MIN_DB * (1.0 - level);
        10f32.powf(db / 20.0)
    }
}

/// The full per-app gain chain: dial group level (tapered) x per-app trim,
/// forced to 0 when muted. `trim` is a gentle linear multiplier [0,1].
fn effective(mix: f32, g: Group, trim: f32, muted: bool) -> f32 {
    if muted {
        return 0.0;
    }
    taper(group_level(mix, g)) * trim.clamp(0.0, 1.0)
}

/// A cheap snapshot of the config, taken under lock and used lock-free while the
/// (slower) COM enumeration runs.
struct Snapshot {
    mix: f32,
    mix_muted: bool,
    chat: HashSet<String>,
    volume: HashMap<String, f32>,
    muted: HashSet<String>,
}

impl Snapshot {
    fn of(cfg: &Config) -> Self {
        Snapshot {
            mix: cfg.mix,
            mix_muted: cfg.mix_muted,
            chat: cfg.chat_set(),
            volume: cfg.volume.clone(),
            muted: cfg.muted_set(),
        }
    }

    fn amplitude(&self, exe: &str) -> f32 {
        let group = if self.chat.contains(exe) {
            Group::Chat
        } else {
            Group::Game
        };
        let trim = self.volume.get(exe).copied().unwrap_or(1.0);
        effective(self.mix, group, trim, self.mix_muted || self.muted.contains(exe))
    }
}

/// Start the engine thread. Returns a sender for wake/quit commands.
pub fn spawn(shared: Arc<Shared>, cfg: Arc<Mutex<Config>>) -> Sender<Cmd> {
    let (tx, rx) = channel::<Cmd>();
    thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumr: IMMDeviceEnumerator =
            match CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) {
                Ok(e) => e,
                Err(_) => {
                    CoUninitialize();
                    return;
                }
            };

        let mut names = HashMap::new();
        loop {
            let quitting = match rx.recv_timeout(Duration::from_millis(1000)) {
                Ok(Cmd::Apply) => false,
                Ok(Cmd::Quit) => true,
                Err(RecvTimeoutError::Timeout) => false,
                Err(RecvTimeoutError::Disconnected) => break,
            };

            let snap = match cfg.lock() {
                Ok(c) => Snapshot::of(&c),
                Err(_) => continue,
            };

            if let Ok(mut apps) = apply(&enumr, &snap, quitting, &mut names) {
                if let Ok(mut guard) = shared.apps.lock() {
                    let live: HashSet<_> = apps.iter().map(|app| app.exe.as_str()).collect();
                    let remembered: Vec<_> = guard
                        .iter()
                        .filter(|app| {
                            (snap.chat.contains(&app.exe)
                                || snap.volume.contains_key(&app.exe)
                                || snap.muted.contains(&app.exe))
                                && !live.contains(app.exe.as_str())
                        })
                        .cloned()
                        .map(|mut app| {
                            app.active = false;
                            app
                        })
                        .collect();
                    apps.extend(remembered);
                    *guard = apps;
                }
            }

            if quitting {
                break;
            }
        }

        CoUninitialize();
    });
    tx
}

/// Enumerate sessions, apply the gain chain, and return the deduped app list.
/// When `force_full` is set, every session is driven to 1.0 (used on quit).
unsafe fn apply(
    enumr: &IMMDeviceEnumerator,
    snap: &Snapshot,
    force_full: bool,
    names: &mut HashMap<OsString, String>,
) -> Result<Vec<AppInfo>> {
    let device = enumr.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
    let sessions = manager.GetSessionEnumerator()?;
    let count = sessions.GetCount()?;

    let mut apps: Vec<AppInfo> = Vec::new();
    let mut previous_names = std::mem::take(names);

    for i in 0..count {
        let ctrl = match sessions.GetSession(i) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let ctrl2: IAudioSessionControl2 = match ctrl.cast() {
            Ok(c) => c,
            Err(_) => continue,
        };

        let expired = matches!(ctrl.GetState(), Ok(s) if s == AudioSessionStateExpired);
        if expired {
            continue;
        }

        let pid = ctrl2.GetProcessId().unwrap_or(0);
        if pid == 0 {
            continue; // system-sounds session; leave it alone
        }

        let path = match process_path(pid) {
            Some(path) => path,
            None => continue,
        };
        let filename = path.to_string_lossy();
        let filename = basename(&filename);
        let exe = filename.to_lowercase();

        let amplitude = if force_full {
            1.0
        } else {
            snap.amplitude(&exe)
        };

        if let Ok(vol) = ctrl.cast::<ISimpleAudioVolume>() {
            let _ = vol.SetMasterVolume(amplitude, std::ptr::null());
        }

        let active = matches!(ctrl.GetState(), Ok(s) if s != AudioSessionStateExpired);
        if let Some(existing) = apps.iter_mut().find(|a| a.exe == exe) {
            existing.active |= active;
        } else {
            let label = previous_names
                .remove(&path)
                .or_else(|| crate::app_names::from_executable(&path))
                .unwrap_or_else(|| display_name(filename));
            names.insert(path, label.clone());
            apps.push(AppInfo { exe, label, active });
        }
    }

    apps.sort_by(|a, b| a.exe.cmp(&b.exe));
    Ok(apps)
}

/// Resolve a PID to its executable path.
unsafe fn process_path(pid: u32) -> Option<OsString> {
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
    let _ = CloseHandle(handle);
    ok.ok()?;
    Some(OsString::from_wide(&buf[..len as usize]))
}

/// Last path component (executable file name) of a Windows or Unix-style path.
fn basename(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// A display label derived from the executable basename used in saved settings.
fn display_name(exe: &str) -> String {
    let stem = exe
        .rsplit_once('.')
        .filter(|(stem, extension)| !stem.is_empty() && extension.eq_ignore_ascii_case("exe"))
        .map_or(exe, |(stem, _)| stem);
    let mut label = String::with_capacity(stem.len());

    for word in stem.split(|ch: char| ch.is_whitespace() || ch == '_' || ch == '-') {
        let prefix = word.trim_end_matches(|ch: char| ch.is_ascii_digit());
        let (text, number) = if prefix.ends_with(char::is_alphabetic) {
            word.split_at(prefix.len())
        } else {
            (word, "")
        };
        let mut chars = text.chars();
        let Some(first) = chars.next() else { continue };
        if !label.is_empty() {
            label.push(' ');
        }
        label.extend(first.to_uppercase());
        let mut previous = first;
        for ch in chars {
            if previous.is_lowercase() && ch.is_uppercase() {
                label.push(' ');
            }
            label.push(ch);
            previous = ch;
        }
        if !number.is_empty() {
            label.push(' ');
            label.push_str(number);
        }
    }

    if label.is_empty() {
        exe.to_owned()
    } else {
        label
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_labels_format_basenames_without_changing_their_identity() {
        for (exe, label) in [
            ("discord.exe", "Discord"),
            ("aion2.exe", "Aion 2"),
            ("TextInputHost.exe", "Text Input Host"),
            ("some-game_64.EXE", "Some Game 64"),
            ("7zip.exe", "7zip"),
            ("élan2.exe", "Élan 2"),
            ("___.exe", "___.exe"),
        ] {
            assert_eq!(display_name(exe), label);
        }
    }

    #[test]
    fn muting_the_mix_silences_both_groups_and_restores_app_levels() {
        let mut config = Config { mix: 0.3, ..Config::default() };
        config.set_volume("discord.exe", 0.6);
        config.set_muted("music.exe", true);
        let before = Snapshot::of(&config);
        config.mix_muted = true;
        let muted = Snapshot::of(&config);
        config.mix_muted = false;
        let after = Snapshot::of(&config);

        for exe in ["discord.exe", "game.exe"] {
            assert!(before.amplitude(exe) > 0.0);
            assert_eq!(muted.amplitude(exe), 0.0);
            assert_eq!(after.amplitude(exe), before.amplitude(exe));
        }
        assert_eq!(after.amplitude("music.exe"), 0.0);
    }

    #[test]
    fn group_level_center_and_extremes() {
        assert_eq!(group_level(0.0, Group::Game), 1.0);
        assert_eq!(group_level(0.0, Group::Chat), 1.0);
        assert_eq!(group_level(1.0, Group::Game), 1.0);
        assert_eq!(group_level(1.0, Group::Chat), 0.0);
        assert_eq!(group_level(-1.0, Group::Game), 0.0);
        assert_eq!(group_level(-1.0, Group::Chat), 1.0);
        assert_eq!(group_level(0.5, Group::Chat), 0.5);
    }

    #[test]
    fn taper_endpoints_and_floor() {
        assert_eq!(taper(1.0), 1.0);
        assert_eq!(taper(0.0), 0.0);
        assert_eq!(taper(0.0005), 0.0);
    }

    #[test]
    fn taper_is_monotonic_increasing() {
        let mut prev = -1.0f32;
        let mut x = 0.0f32;
        while x <= 1.0 {
            let g = taper(x);
            assert!(g >= prev, "taper not monotonic at {}", x);
            prev = g;
            x += 0.05;
        }
    }

    #[test]
    fn taper_midpoint_matches_db_formula() {
        let expected = 10f32.powf(MIN_DB * 0.5 / 20.0);
        assert!((taper(0.5) - expected).abs() < 1e-6);
    }

    #[test]
    fn effective_full_trim_matches_dial_only() {
        // trim=1.0, unmuted -> identical to the old group-only behavior.
        assert_eq!(effective(0.0, Group::Game, 1.0, false), 1.0);
        assert_eq!(effective(1.0, Group::Chat, 1.0, false), 0.0);
        assert!((effective(0.0, Group::Game, 1.0, false) - taper(group_level(0.0, Group::Game))).abs() < 1e-6);
    }

    #[test]
    fn effective_trim_scales_linearly_and_cannot_exceed_group() {
        // Cut-only: trim scales the (tapered) group level down, never above it.
        let full = effective(0.0, Group::Game, 1.0, false); // = 1.0 at center
        let half = effective(0.0, Group::Game, 0.5, false);
        assert!((half - full * 0.5).abs() < 1e-6);
        assert!(half <= full);
    }

    #[test]
    fn muted_is_always_silent() {
        assert_eq!(effective(0.0, Group::Game, 1.0, true), 0.0);
        assert_eq!(effective(-1.0, Group::Chat, 1.0, true), 0.0);
    }

    #[test]
    fn basename_extracts_exe_name() {
        assert_eq!(basename(r"C:\Program Files\Discord\Discord.exe"), "Discord.exe");
        assert_eq!(basename("/usr/bin/foo"), "foo");
        assert_eq!(basename("bare.exe"), "bare.exe");
        assert_eq!(basename(""), "");
    }
}
