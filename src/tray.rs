//! Background thread that owns the tray icon and the global hotkeys, and runs
//! its own Win32 message loop. This is deliberately independent of the eframe
//! window: eframe stops calling `update()` whenever the window is hidden, so
//! Quit / Show / hotkeys / tray-tagging must all live here to work while the
//! app is tucked in the tray (e.g. mid-game).

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowW, PeekMessageW, SetForegroundWindow, ShowWindow, TranslateMessage,
    MSG, PM_REMOVE, SW_HIDE, SW_SHOW,
};

use crate::audio::{AppInfo, Cmd, Shared};
use crate::config::{Config, VolumeKeyMode};
use crate::hotkeys::{self, Action, MixAction};
use crate::icon;
use crate::volume_keys;

const STEP: f32 = 0.1;
const WINDOW_TITLE: PCWSTR = w!("Bilano");

/// Reveal the main window. Found by title, which works across processes and
/// while hidden. Returns whether the window was found.
pub fn show_window() -> bool {
    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR::null(), WINDOW_TITLE) {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            true
        } else {
            false
        }
    }
}

/// Hide the main window to the tray (Win32, so winit keeps its own state and a
/// later SW_SHOW cleanly repaints).
pub fn hide_window() {
    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR::null(), WINDOW_TITLE) {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

struct MenuState {
    show: MenuId,
    quit: MenuId,
    tags: Vec<(MenuId, String)>,
    apps: Vec<TagApp>,
}

#[derive(PartialEq, Eq)]
struct TagApp {
    exe: String,
    label: String,
    chat: bool,
}

/// The hotkeys this thread currently holds registered with Windows.
///
/// Registration lives here rather than in the window because this thread owns
/// the manager and the message loop that receives `WM_HOTKEY`. The window only
/// writes bindings to the config; `sync` notices and acts on them.
#[derive(Default)]
struct Keys {
    /// What is registered right now: action and the live hotkey.
    live: Vec<(MixAction, HotKey)>,
    /// The set of bindings we last acted on, so the common case (nothing
    /// changed) costs one string compare per tick instead of re-registering.
    /// This records what was *asked for*, not what succeeded, so a combo the OS
    /// refuses is not retried every 30 ms for the life of the process.
    sig: Option<String>,
}

impl Keys {
    fn action_for(&self, id: u32) -> Option<MixAction> {
        self.live
            .iter()
            .find(|(_, hk)| hk.id() == id)
            .map(|(action, _)| *action)
    }

    /// Bring registration in line with the config (or release everything while
    /// the window is capturing a new combo). Cheap and safe to call every tick.
    fn sync(&mut self, mgr: &GlobalHotKeyManager, cfg: &Arc<Mutex<Config>>, bus: &Arc<hotkeys::Bus>) {
        let capturing = bus.capturing.load(Ordering::SeqCst);
        let want: Vec<(MixAction, String)> = if capturing {
            Vec::new()
        } else {
            let c = match cfg.lock() {
                Ok(c) => c,
                Err(_) => return,
            };
            let mut bindings: Vec<_> = Action::ALL
                .into_iter()
                .map(|a| (MixAction::Shortcut(a), c.hotkey(a)))
                .collect();
            if c.keyboard_knob {
                bindings.extend(hotkeys::KNOB_BINDINGS.into_iter().zip(&c.knob_bindings)
                    .map(|((action, _), binding)| (action, binding.clone())));
            }
            bindings
        };

        let sig = want
            .iter()
            .map(|(_, b)| b.as_str())
            .collect::<Vec<_>>()
            .join("|");
        if self.sig.as_deref() == Some(sig.as_str()) {
            return;
        }

        for (_, hk) in self.live.drain(..) {
            let _ = mgr.unregister(hk);
        }

        for (action, binding) in want {
            let (parsed, label) = match action {
                MixAction::Shortcut(action) => (hotkeys::parse_or_default(&binding, action), action.label()),
                _ => {
                    let Some(parsed) = hotkeys::parse_knob_binding(&binding) else {
                        bus.set_error(format!("Invalid remapped knob binding: {binding}"));
                        continue;
                    };
                    (parsed, "Remapped knob")
                }
            };
            if !self.live.iter().any(|(_, registered)| registered.id() == parsed.id())
                && mgr.register(parsed).is_ok()
            {
                self.live.push((action, parsed));
                continue;
            }

            // Windows refused it, which in practice means another application
            // already holds the combo. Say so and leave that action without a
            // shortcut until the user picks a different one.
            //
            // Deliberately *not* rewriting the config back to a working value:
            // this also runs at startup, where some other app may have grabbed
            // the combo first, and silently overwriting the binding would throw
            // away a choice the user made on purpose. Better to show it as set
            // but not working, with the reason.
            bus.set_error(format!(
                "Couldn't register {} for {}. Check whether another app is using it.",
                hotkeys::pretty(&binding),
                label
            ));
        }

        self.sig = Some(sig);
    }
}

pub fn spawn(
    tx: Sender<Cmd>,
    cfg: Arc<Mutex<Config>>,
    shared: Arc<Shared>,
    quit_flag: Arc<AtomicBool>,
    bus: Arc<hotkeys::Bus>,
) {
    thread::spawn(move || unsafe {
        let mut tray = Some(
            TrayIconBuilder::new()
                // Tooltip only. The *window* title must stay exactly "Bilano",
                // since find/show/hide and single-instance match on it.
                .with_tooltip(concat!("Bilano v", env!("CARGO_PKG_VERSION"), " · game vs chat balance"))
                .with_menu_on_left_click(false) // left-click opens UI; right-click shows menu
                .with_icon(tray_icon::Icon::from_rgba(icon::rgba(32), 32, 32).expect("icon"))
                .build()
                .expect("failed to build tray icon"),
        );

        // Hotkeys are created here so this thread's message loop delivers WM_HOTKEY.
        let hk = GlobalHotKeyManager::new().expect("hotkey manager");
        let mut keys = Keys::default();
        keys.sync(&hk, &cfg, &bus);

        let mut ms = rebuild(tray.as_ref().unwrap(), tag_apps(&shared, &cfg));
        let mut msg = MSG::default();
        let mut volume_requested = VolumeKeyMode::WindowsOnly;
        let mut volume_hook = None;

        loop {
            while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let mut want_quit = quit_flag.load(Ordering::SeqCst);

            while let Ok(ev) = MenuEvent::receiver().try_recv() {
                if ev.id == ms.show {
                    show_window();
                } else if ev.id == ms.quit {
                    want_quit = true;
                } else if let Some((_, exe)) =
                    ms.tags.iter().find(|(id, _)| *id == ev.id).cloned()
                {
                    toggle_chat(&cfg, &tx, &exe);
                    ms = rebuild(tray.as_ref().unwrap(), tag_apps(&shared, &cfg));
                }
            }

            while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = ev
                {
                    show_window();
                }
            }

            while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
                if ev.state != HotKeyState::Pressed {
                    continue;
                }
                if let Some(action) = keys.action_for(ev.id) {
                    adjust_mix(&cfg, &tx, [action]);
                }
            }
            let want_volume = cfg.lock().map_or(VolumeKeyMode::WindowsOnly, |c| c.volume_key_mode());
            if want_volume != volume_requested {
                volume_requested = want_volume;
                drop(volume_hook.take());
                volume_hook = if want_volume != VolumeKeyMode::WindowsOnly {
                    match volume_keys::Listener::start(want_volume == VolumeKeyMode::WindowsFirst) {
                        Ok(hook) => Some(hook),
                        Err(err) => {
                            bus.set_error(format!("Couldn't capture Windows volume keys: {err}"));
                            None
                        }
                    }
                } else {
                    None
                };
            }
            if let Some(hook) = &volume_hook {
                if let Ok(first) = hook.actions.try_recv() {
                    adjust_mix(&cfg, &tx, std::iter::once(first).chain(hook.actions.try_iter()));
                }
            }

            // Pick up rebinds from the window, and release every hotkey while
            // it is capturing so the combo the user presses reaches it.
            keys.sync(&hk, &cfg, &bus);

            if want_quit {
                drop(volume_hook.take());
                tx.send(Cmd::Quit).ok(); // engine restores every app to full
                thread::sleep(Duration::from_millis(250));
                drop(tray.take()); // Drop -> NIM_DELETE removes the tray icon cleanly
                std::process::exit(0);
            }

            // Keep the tray tagging menu in sync as apps start/stop.
            let apps = tag_apps(&shared, &cfg);
            if apps != ms.apps {
                ms = rebuild(tray.as_ref().unwrap(), apps);
            }

            thread::sleep(Duration::from_millis(30));
        }
    });
}

fn tag_apps(shared: &Shared, cfg: &Mutex<Config>) -> Vec<TagApp> {
    let chat = cfg.lock().map(|c| c.chat_set()).unwrap_or_default();
    let mut labels: BTreeMap<_, _> = shared
        .apps
        .lock()
        .map(|g| {
            g.iter()
                .filter(|app| app.active || chat.contains(&app.exe))
                .map(|app| (app.exe.clone(), app.label.clone()))
                .collect()
        })
        .unwrap_or_default();
    for exe in &chat {
        labels.entry(exe.clone()).or_insert_with(|| AppInfo::remembered(exe.clone()).label);
    }
    labels
        .into_iter()
        .map(|(exe, label)| TagApp { chat: chat.contains(&exe), exe, label })
        .collect()
}

fn rebuild(tray: &TrayIcon, apps: Vec<TagApp>) -> MenuState {
    let menu = Menu::new();
    let show = MenuItem::new("Open Bilano", true, None);
    menu.append(&show).ok();
    menu.append(&PredefinedMenuItem::separator()).ok();
    menu.append(&MenuItem::new("Tag voice-chat apps:", false, None))
        .ok();

    let mut tags = Vec::new();
    let mut counts = HashMap::new();
    for app in &apps {
        *counts.entry(app.label.as_str()).or_insert(0) += 1;
    }
    for app in &apps {
        let label = if counts[app.label.as_str()] > 1 {
            format!("{} ({})", app.label, app.exe)
        } else {
            app.label.clone()
        };
        let item = CheckMenuItem::new(label.replace('&', "&&"), true, app.chat, None);
        tags.push((item.id().clone(), app.exe.clone()));
        menu.append(&item).ok();
    }

    menu.append(&PredefinedMenuItem::separator()).ok();
    let quit = MenuItem::new("Quit", true, None);
    menu.append(&quit).ok();

    let ms = MenuState {
        show: show.id().clone(),
        quit: quit.id().clone(),
        tags,
        apps,
    };
    tray.set_menu(Some(Box::new(menu)));
    ms
}

fn toggle_chat(cfg: &Arc<Mutex<Config>>, tx: &Sender<Cmd>, exe: &str) {
    if let Ok(mut c) = cfg.lock() {
        let on = !c.is_chat(exe);
        c.set_chat(exe, on);
        c.save();
    }
    tx.send(Cmd::Apply).ok();
}

/// Apply input in order and save once per batch of knob detents.
fn adjust_mix(cfg: &Arc<Mutex<Config>>, tx: &Sender<Cmd>, actions: impl IntoIterator<Item = MixAction>) {
    let Ok(mut c) = cfg.lock() else { return };
    let previous_mix = c.mix;
    let previous_mute = c.mix_muted;
    for action in actions {
        apply_action(&mut c, action);
    }
    if c.mix != previous_mix {
        c.save();
    } else if c.mix_muted == previous_mute {
        return;
    }
    drop(c);
    tx.send(Cmd::Apply).ok();
}

fn apply_action(c: &mut Config, action: MixAction) {
    let knob_step = f32::from(c.knob_step_percent()) / 100.0;
    match action {
        MixAction::Shortcut(Action::Chat) => c.mix = (c.mix - STEP).clamp(-1.0, 1.0),
        MixAction::Shortcut(Action::Game) => c.mix = (c.mix + STEP).clamp(-1.0, 1.0),
        MixAction::Shortcut(Action::Center) => c.mix = 0.0,
        MixAction::KnobLeft => c.mix = (c.mix - knob_step).clamp(-1.0, 1.0),
        MixAction::KnobRight => c.mix = (c.mix + knob_step).clamp(-1.0, 1.0),
        MixAction::KnobPress => c.press_knob(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_knob_steps_are_two_percent_and_stop_at_the_end_of_the_dial() {
        let mut c = Config::default();
        apply_action(&mut c, MixAction::KnobRight);
        assert_eq!(c.mix, 0.02);
        apply_action(&mut c, MixAction::KnobLeft);
        assert_eq!(c.mix, 0.0);

        c.mix = 0.995;
        apply_action(&mut c, MixAction::KnobRight);
        assert_eq!(c.mix, 1.0);
    }

    #[test]
    fn custom_step_changes_knob_turns_and_preserves_ten_percent_shortcuts() {
        let mut c = Config {
            knob_step_percent: 5,
            ..Config::default()
        };
        apply_action(&mut c, MixAction::KnobRight);
        assert_eq!(c.mix, 0.05);
        apply_action(&mut c, MixAction::KnobLeft);
        assert_eq!(c.mix, 0.0);
        apply_action(&mut c, MixAction::Shortcut(Action::Game));
        assert_eq!(c.mix, 0.1);

        c.knob_step_percent = 0;
        assert_eq!(c.knob_step_percent(), 1);
        c.knob_step_percent = u8::MAX;
        assert_eq!(c.knob_step_percent(), 100);
    }
}
