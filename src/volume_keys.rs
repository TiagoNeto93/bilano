//! Optional Windows volume-key capture on a dedicated message loop.

use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows::Win32::UI::Input::{RegisterRawInputDevices, RAWINPUTDEVICE, RIDEV_REMOVE};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, PeekMessageW, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, MSG, PM_NOREMOVE, WH_KEYBOARD_LL,
    WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::hotkeys::MixAction;

pub fn remove_raw_keyboard_registration() -> windows::core::Result<()> {
    // Winit registers for raw keyboard events when it creates its Windows event
    // loop. They bypass the low-level hook when Bilano has focus. Eframe uses
    // ordinary window messages for typing and only consumes raw mouse motion.
    let keyboard = RAWINPUTDEVICE {
        usUsagePage: 0x01, // Generic Desktop Controls
        usUsage: 0x06,     // Keyboard
        dwFlags: RIDEV_REMOVE,
        hwndTarget: HWND::default(),
    };
    unsafe { RegisterRawInputDevices(&[keyboard], std::mem::size_of::<RAWINPUTDEVICE>() as u32) }
}

struct Input {
    actions: Sender<MixAction>,
    ctrl_uses_bilano: bool,
    captured: [Option<bool>; 3],
}

impl Input {
    fn handle(
        &mut self,
        key: VolumeKey,
        pressed: bool,
        ctrl_is_down: impl FnOnce() -> bool,
    ) -> bool {
        let captured = &mut self.captured[key as usize];
        if !pressed {
            return captured.take() == Some(true);
        }

        // Keep the first decision through repeats and release, even if Ctrl changes.
        let repeat = captured.is_some();
        let capture = captured.get_or_insert_with(|| ctrl_is_down() == self.ctrl_uses_bilano);
        if !*capture {
            return false;
        }
        if key == VolumeKey::Mute && repeat {
            return true;
        }
        *capture = self.actions.send(key.action()).is_ok();
        *capture
    }
}

thread_local! {
    static INPUT: RefCell<Option<Input>> = const { RefCell::new(None) };
}

pub struct Listener {
    pub actions: Receiver<MixAction>,
    thread_id: u32,
    worker: Option<JoinHandle<()>>,
}

impl Listener {
    pub fn start(ctrl_uses_bilano: bool) -> Result<Self, String> {
        let (actions_tx, actions) = mpsc::channel();
        let (ready_tx, ready) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("volume-keys".into())
            .spawn(move || unsafe {
                INPUT.with_borrow_mut(|input| {
                    *input = Some(Input {
                        actions: actions_tx,
                        ctrl_uses_bilano,
                        captured: [None; 3],
                    });
                });
                let mut message = MSG::default();
                // Create the queue before publishing the ID used to stop this thread.
                let _ = PeekMessageW(&mut message, HWND::default(), 0, 0, PM_NOREMOVE);
                let hook = GetModuleHandleW(PCWSTR::null())
                    .and_then(|module| SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), module, 0));
                match hook {
                    Ok(hook) => {
                        if ready_tx.send(Ok(GetCurrentThreadId())).is_ok() {
                            // The hook is delivered as a sent message. GetMessage
                            // services it while waiting for the posted WM_QUIT.
                            while GetMessageW(&mut message, HWND::default(), 0, 0).0 > 0 {}
                        }
                        let _ = UnhookWindowsHookEx(hook);
                    }
                    Err(err) => {
                        let _ = ready_tx.send(Err(err.to_string()));
                    }
                }
            })
            .map_err(|err| err.to_string())?;
        let thread_id = ready.recv().map_err(|err| err.to_string())??;
        Ok(Self {
            actions,
            thread_id,
            worker: Some(worker),
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

unsafe extern "system" fn on_key(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let key = unsafe { (*(data.0 as *const KBDLLHOOKSTRUCT)).vkCode };
        if let Some(key) = VolumeKey::from_vk(key) {
            let handled = INPUT.with_borrow_mut(|input| {
                let Some(input) = input else { return false };
                match message.0 as u32 {
                    WM_KEYDOWN | WM_SYSKEYDOWN => {
                        // Ctrl is a different key from the current volume event.
                        input.handle(key, true, || unsafe {
                            GetAsyncKeyState(i32::from(VK_CONTROL.0)) < 0
                        })
                    }
                    WM_KEYUP | WM_SYSKEYUP => input.handle(key, false, || false),
                    _ => false,
                }
            });
            if handled {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(HHOOK::default(), code, message, data) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VolumeKey {
    Down,
    Up,
    Mute,
}

impl VolumeKey {
    fn from_vk(key: u32) -> Option<Self> {
        match key as u16 {
            k if k == VK_VOLUME_DOWN.0 => Some(Self::Down),
            k if k == VK_VOLUME_UP.0 => Some(Self::Up),
            k if k == VK_VOLUME_MUTE.0 => Some(Self::Mute),
            _ => None,
        }
    }

    fn action(self) -> MixAction {
        match self {
            Self::Down => MixAction::KnobLeft,
            Self::Up => MixAction::KnobRight,
            Self::Mute => MixAction::KnobPress,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_keys_are_consumed_and_holding_mute_sends_one_knob_press() {
        let (actions, rx) = mpsc::channel();
        let mut input = Input {
            actions,
            ctrl_uses_bilano: false,
            captured: [None; 3],
        };
        for (virtual_key, presses) in [
            (VK_VOLUME_DOWN, &[true, false][..]),
            (VK_VOLUME_UP, &[true, false][..]),
            (VK_VOLUME_MUTE, &[true, true, false, true, false][..]),
        ] {
            let key = VolumeKey::from_vk(u32::from(virtual_key.0)).unwrap();
            for &pressed in presses {
                assert!(input.handle(key, pressed, || false));
            }
        }
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [
                MixAction::KnobLeft,
                MixAction::KnobRight,
                MixAction::KnobPress,
                MixAction::KnobPress,
            ]
        );
        assert!(VolumeKey::from_vk(u32::from(b'A')).is_none());
    }

    #[test]
    fn windows_first_routes_only_ctrl_modified_presses_to_bilano() {
        let (actions, rx) = mpsc::channel();
        let mut input = Input {
            actions,
            ctrl_uses_bilano: true,
            captured: [None; 3],
        };
        assert!(!input.handle(VolumeKey::Up, true, || false));
        assert!(!input.handle(VolumeKey::Up, true, || true));
        assert!(!input.handle(VolumeKey::Up, false, || true));
        assert!(input.handle(VolumeKey::Up, true, || true));
        assert!(input.handle(VolumeKey::Up, false, || false));
        assert!(input.handle(VolumeKey::Mute, true, || true));
        assert!(input.handle(VolumeKey::Mute, true, || false));
        assert!(input.handle(VolumeKey::Mute, false, || false));
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [MixAction::KnobRight, MixAction::KnobPress]
        );
    }

    #[test]
    fn bilano_first_passes_ctrl_modified_presses_to_windows() {
        let (actions, rx) = mpsc::channel();
        let mut input = Input {
            actions,
            ctrl_uses_bilano: false,
            captured: [None; 3],
        };
        assert!(!input.handle(VolumeKey::Up, true, || true));
        assert!(!input.handle(VolumeKey::Up, true, || false));
        assert!(!input.handle(VolumeKey::Up, false, || false));
        assert!(input.handle(VolumeKey::Down, true, || false));
        assert!(input.handle(VolumeKey::Down, false, || true));
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [MixAction::KnobLeft]);
    }
}
