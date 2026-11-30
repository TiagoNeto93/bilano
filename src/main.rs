#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_names;
mod audio;
mod config;
mod hotkeys;
mod icon;
mod single;
mod tray;
mod volume_keys;

use std::collections::BTreeMap;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use eframe::egui;
use egui::epaint::{Mesh, Vertex};
use egui::{pos2, vec2, Color32, Rect, RichText, Sense, Shape, Stroke};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};

use audio::{Cmd, Shared};
use config::{Config, VolumeKeyMode, KNOB_STEP_PERCENT_RANGE};

const BLUE: Color32 = Color32::from_rgb(74, 137, 255);
const GREEN: Color32 = Color32::from_rgb(52, 205, 130);
const RED: Color32 = Color32::from_rgb(196, 66, 66);
/// For notes that aren't failures, e.g. a shortcut another app already holds.
const AMBER: Color32 = Color32::from_rgb(214, 158, 78);
const STEP: f32 = 0.1;

/// App-row card background. An *idle* row is an app that isn't running, listed
/// only because its settings are remembered (`Config::known_apps`). It sits a
/// shade darker and has all of its colors faded toward that background, so the
/// whole card reads as greyed out instead of relying on the small status dot.
const ROW_BG: Color32 = Color32::from_gray(28);
const ROW_BG_IDLE: Color32 = Color32::from_gray(24);
const IDLE_FADE: f32 = 0.55;

/// Blend `c` toward the idle row background. `idle == false` returns it
/// unchanged, so a call site can just wrap the color it would draw anyway.
fn faded(c: Color32, idle: bool) -> Color32 {
    if !idle {
        return c;
    }
    let mix = |from: u8, to: u8| (from as f32 + (to as f32 - from as f32) * IDLE_FADE).round() as u8;
    Color32::from_rgb(
        mix(c.r(), ROW_BG_IDLE.r()),
        mix(c.g(), ROW_BG_IDLE.g()),
        mix(c.b(), ROW_BG_IDLE.b()),
    )
}

fn main() -> eframe::Result<()> {
    let _instance = match single::acquire() {
        Some(i) => i,
        None => return Ok(()),
    };

    // Carry a pre-2.0 ChatMix config over before the first load; if one moved,
    // its autostart entry still names the old exe, so repair that too.
    let migrated = Config::migrate_legacy();
    let loaded = Config::load();
    let bus = hotkeys::Bus::new();
    if migrated {
        if let Err(err) = migrate_autostart_reg(loaded.autostart) {
            bus.set_error(format!("Couldn't migrate Start with Windows: {err}"));
        }
    }

    let cfg = Arc::new(Mutex::new(loaded));
    let shared = Shared::new();
    let tx = audio::spawn(shared.clone(), cfg.clone());
    let quit_flag = Arc::new(AtomicBool::new(false));

    tx.send(Cmd::Apply).ok(); // apply saved settings immediately
    tray::spawn(
        tx.clone(),
        cfg.clone(),
        shared.clone(),
        quit_flag.clone(),
        bus.clone(),
    );

    // Launched by the autostart entry (`bilano.exe --tray`) -> start hidden in
    // the tray instead of popping the window on every login.
    let start_hidden = std::env::args().any(|a| a == "--tray");

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([384.0, 640.0])
            .with_min_inner_size([340.0, 460.0])
            .with_resizable(true)
            .with_title("Bilano")
            .with_icon(Arc::new(egui::IconData {
                rgba: icon::rgba(64),
                width: 64,
                height: 64,
            })),
        ..Default::default()
    };
    eframe::run_native(
        "Bilano",
        options,
        Box::new(move |cc| {
            if let Err(err) = volume_keys::remove_raw_keyboard_registration() {
                bus.set_error(format!("Couldn't prepare keyboard volume keys: {err}"));
            }
            Ok(Box::new(App::new(
                cc,
                tx,
                shared,
                cfg,
                quit_flag,
                bus,
                start_hidden,
            )))
        }),
    )
}

struct App {
    tx: Sender<Cmd>,
    shared: Arc<Shared>,
    cfg: Arc<Mutex<Config>>,
    quit_flag: Arc<AtomicBool>,
    bus: Arc<hotkeys::Bus>,
    icon_tex: egui::TextureHandle,
    new_app: String,
    hide_ticks: u8,
    /// The action whose new combo we're waiting for, if any.
    capturing: Option<hotkeys::Action>,
    /// Why the last rebind attempt didn't take, shown under the hotkey row.
    hotkey_note: Option<String>,
    knob_binding_draft: [String; 3],
    knob_binding_note: Option<String>,
}

impl App {
    fn new(
        cc: &eframe::CreationContext<'_>,
        tx: Sender<Cmd>,
        shared: Arc<Shared>,
        cfg: Arc<Mutex<Config>>,
        quit_flag: Arc<AtomicBool>,
        bus: Arc<hotkeys::Bus>,
        start_hidden: bool,
    ) -> Self {
        load_fonts(&cc.egui_ctx);
        setup_style(&cc.egui_ctx);
        let icon_tex = cc.egui_ctx.load_texture(
            "app-icon",
            egui::ColorImage::from_rgba_unmultiplied([48, 48], &icon::rgba(48)),
            egui::TextureOptions::LINEAR,
        );
        let knob_binding_draft = cfg.lock().map(|c| c.knob_bindings.clone())
            .unwrap_or_else(|_| hotkeys::default_knob_bindings());
        App {
            tx,
            shared,
            cfg,
            quit_flag,
            bus,
            icon_tex,
            new_app: String::new(),
            // eframe shows the window after the first painted frame, so we hide
            // over the next few frames (spinning fast) to send it to the tray.
            hide_ticks: if start_hidden { 3 } else { 0 },
            capturing: None,
            hotkey_note: None,
            knob_binding_draft,
            knob_binding_note: None,
        }
    }

    fn apply(&self) {
        self.tx.send(Cmd::Apply).ok();
    }

    fn mix(&self) -> f32 {
        self.cfg.lock().map(|c| c.mix).unwrap_or(0.0)
    }

    fn set_mix(&self, mix: f32) {
        if let Ok(mut c) = self.cfg.lock() {
            c.mix = mix.clamp(-1.0, 1.0);
            c.save();
        }
        self.apply();
    }

    fn trim_of(&self, exe: &str) -> f32 {
        self.cfg.lock().map(|c| c.volume_of(exe)).unwrap_or(1.0)
    }

    fn is_muted(&self, exe: &str) -> bool {
        self.cfg.lock().map(|c| c.is_muted(exe)).unwrap_or(false)
    }

    fn set_chat(&self, exe: &str, on: bool) {
        if let Ok(mut c) = self.cfg.lock() {
            c.set_chat(exe, on);
            c.save();
        }
        self.apply();
    }

    fn set_trim(&self, exe: &str, v: f32) {
        if let Ok(mut c) = self.cfg.lock() {
            c.set_volume(exe, v);
            c.save();
        }
        self.apply();
    }

    /// Clear an app's saved settings, dropping its row from the list (only
    /// offered on idle rows, where nothing is playing to keep the row alive).
    fn forget(&self, exe: &str) {
        if let Ok(mut c) = self.cfg.lock() {
            c.forget(exe);
            c.save();
        }
        self.apply();
    }

    fn set_mute(&self, exe: &str, on: bool) {
        if let Ok(mut c) = self.cfg.lock() {
            c.set_muted(exe, on);
            c.save();
        }
        self.apply();
    }

    fn autostart(&self) -> bool {
        self.cfg.lock().map(|c| c.autostart).unwrap_or(false)
    }

    fn set_autostart(&self, on: bool) {
        if let Ok(mut c) = self.cfg.lock() {
            match set_autostart_reg(on) {
                Ok(()) => {
                    c.autostart = on;
                    c.save();
                }
                Err(err) => self.bus.set_error(format!("Couldn't change Start with Windows: {err}")),
            }
        }
    }

    /// Merge detected apps with any app that has saved settings.
    fn rows(&self) -> Vec<audio::AppInfo> {
        let mut map = BTreeMap::new();
        if let Ok(live) = self.shared.apps.lock() {
            for a in live.iter() {
                map.insert(a.exe.clone(), a.clone());
            }
        }
        if let Ok(c) = self.cfg.lock() {
            for exe in c.known_apps() {
                map.entry(exe.clone()).or_insert_with(|| audio::AppInfo::remembered(exe));
            }
        }
        map.into_values().collect()
    }

    // --- global hotkeys ---

    /// Start waiting for a combo. The tray thread releases every registered
    /// hotkey while this is set, which is what lets the user press the combo
    /// they are replacing (otherwise the OS would swallow it before we saw it).
    fn start_capture(&mut self, action: hotkeys::Action) {
        self.capturing = Some(action);
        self.hotkey_note = None;
        self.bus.clear_error();
        self.bus.capturing.store(true, Ordering::SeqCst);
    }

    fn stop_capture(&mut self) {
        self.capturing = None;
        self.bus.capturing.store(false, Ordering::SeqCst);
    }

    /// Watch for the key press that ends a capture.
    fn read_capture(&mut self, ctx: &egui::Context) {
        let Some(action) = self.capturing else { return };

        // Losing focus mid-capture would otherwise leave every hotkey released.
        if !ctx.input(|i| i.focused) {
            self.stop_capture();
            return;
        }

        let mut pressed = None;
        ctx.input(|i| {
            for ev in &i.events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = ev
                {
                    // Bare Esc backs out; Ctrl+Esc and friends are bindable.
                    if *key == egui::Key::Escape && modifiers.is_none() {
                        pressed = Some(None);
                        return;
                    }
                    // Modifier keys don't arrive as `Key` events, so holding
                    // Ctrl on its own can't end the capture.
                    if let Some(binding) = hotkeys::from_key_press(*key, *modifiers) {
                        pressed = Some(Some(binding));
                        return;
                    }
                }
            }
        });

        let Some(outcome) = pressed else { return };
        self.stop_capture();
        let Some(binding) = outcome else { return }; // cancelled

        let current: Vec<(hotkeys::Action, String)> = match self.cfg.lock() {
            Ok(c) => hotkeys::Action::ALL.iter().map(|a| (*a, c.hotkey(*a))).collect(),
            Err(_) => return,
        };
        let lookup = |a: hotkeys::Action| {
            current
                .iter()
                .find(|(x, _)| *x == a)
                .map(|(_, b)| b.clone())
                .unwrap_or_default()
        };

        match hotkeys::check(&binding, action, lookup) {
            Err(reason) => self.hotkey_note = Some(reason.message()),
            Ok(()) => {
                if let Ok(mut c) = self.cfg.lock() {
                    let key = hotkeys::parse(&binding).expect("validated shortcut");
                    if c.keyboard_knob && c.knob_bindings.iter().any(|other| {
                        hotkeys::parse_knob_binding(other).is_some_and(|other| other.id() == key.id())
                    }) {
                        self.hotkey_note = Some("Already used by the remapped knob.".into());
                        return;
                    }
                    c.set_hotkey(action, &binding);
                    c.save();
                }
                // Whether Windows grants it is the tray thread's answer; it
                // reports back through the bus and we show it next frame.
                self.hotkey_note = None;
            }
        }
    }

    fn hotkey_chip(&mut self, ui: &mut egui::Ui, action: hotkeys::Action, label: &str) {
        let live = self.capturing == Some(action);
        let (text, fill, fg) = if live {
            ("press keys…", BLUE, Color32::WHITE)
        } else {
            (label, Color32::from_gray(38), Color32::from_gray(185))
        };
        let chip = ui.add(
            egui::Button::new(RichText::new(text).size(10.0).color(fg))
                .fill(fill)
                .min_size(vec2(0.0, 18.0)),
        );
        if chip.clicked() {
            if live {
                self.stop_capture();
            } else {
                self.start_capture(action);
            }
        }
        chip.on_hover_text(format!("Click to change the {} shortcut", action.label()));
    }

    fn advanced_knob(&mut self, ui: &mut egui::Ui, mut enabled: bool) {
        egui::CollapsingHeader::new("Advanced knob").show(ui, |ui| {
            let toggle = ui.checkbox(&mut enabled, "Remapped knob");
            egui::Grid::new("remapped_knob_bindings").show(ui, |ui| {
                for (label, draft) in hotkeys::KNOB_BINDING_LABELS.into_iter().zip(&mut self.knob_binding_draft) {
                    ui.label(label);
                    ui.add(egui::TextEdit::singleline(draft).desired_width(105.0));
                    ui.end_row();
                }
            });
            ui.label(RichText::new("Function keys or shortcuts, such as F16 or Ctrl+F16.").size(10.0));
            let (apply, reset) = ui.horizontal(|ui| {
                (ui.small_button("Apply").clicked(), ui.small_button("Reset defaults").clicked())
            }).inner;
            if reset {
                self.knob_binding_draft = hotkeys::default_knob_bindings();
            }
            if toggle.changed() || apply || reset {
                self.stop_capture();
                self.knob_binding_note = None;
                if let Ok(mut c) = self.cfg.lock() {
                    let draft = if apply || reset { &self.knob_binding_draft } else { &c.knob_bindings };
                    let validated = if enabled || apply || reset {
                        c.validate_knob_bindings(draft)
                    } else {
                        Ok(c.knob_bindings.clone())
                    };
                    match validated {
                        Ok(bindings) => {
                            if apply || reset {
                                self.knob_binding_draft = bindings.clone();
                                c.knob_bindings = bindings;
                            }
                            c.keyboard_knob = enabled;
                            c.save();
                        }
                        Err(message) => self.knob_binding_note = Some(message),
                    }
                }
            }
            if let Some(note) = &self.knob_binding_note {
                ui.label(RichText::new(note).size(10.0).color(AMBER));
            }
        });
    }

    /// The hotkey line: each binding is clickable to rebind in place.
    fn hotkey_row(&mut self, ui: &mut egui::Ui) {
        // Registration only happens on the tray thread, so a refused combo
        // reaches us here rather than at the moment of the key press.
        if let Some(err) = self.bus.take_error() {
            self.hotkey_note = Some(err);
        }
        self.read_capture(ui.ctx());

        let (
            labels,
            customised,
            keyboard_knob,
            mut volume_mode,
            mut knob_press_mutes,
            mut knob_step,
            mix_muted,
        ) = match self.cfg.lock() {
            Ok(c) => (
                hotkeys::Action::ALL.map(|a| hotkeys::pretty(&c.hotkey(a))),
                c.hotkeys_customised(),
                c.keyboard_knob,
                c.volume_key_mode(),
                c.knob_press_mutes,
                c.knob_step_percent(),
                c.mix_muted,
            ),
            Err(_) => return,
        };

        ui.vertical_centered(|ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                for (action, label) in hotkeys::Action::ALL.into_iter().zip(&labels) {
                    self.hotkey_chip(ui, action, label);
                    ui.label(
                        RichText::new(action.label())
                            .size(10.0)
                            .color(Color32::from_gray(120)),
                    );
                }

                if customised {
                    ui.add_space(4.0);
                    // Default button styling on purpose: a real fill plus egui's
                    // hover response, the same language as the footer buttons.
                    // A transparent one read as a label rather than a control.
                    let reset = ui.add(
                        egui::Button::new(
                            RichText::new("↺ Reset").size(10.0).color(Color32::from_gray(200)),
                        )
                        .min_size(vec2(0.0, 18.0)),
                    );
                    if reset.clicked() {
                        self.stop_capture();
                        if let Ok(mut c) = self.cfg.lock() {
                            c.reset_hotkeys();
                            c.save();
                        }
                        self.hotkey_note = None;
                    }
                    reset.on_hover_text("Restore the default shortcuts");
                }
            });

            ui.horizontal_wrapped(|ui| {
                let previous_mode = volume_mode;
                egui::ComboBox::from_id_salt("volume_key_mode")
                    .selected_text(RichText::new(format!("Volume keys · {}", volume_mode.label())).size(10.0))
                    .width(112.0)
                    .show_ui(ui, |ui| {
                        for mode in VolumeKeyMode::ALL {
                            ui.selectable_value(&mut volume_mode, mode, mode.label());
                        }
                    }).response.on_hover_text(
                        "Choose what the knob normally controls. Hold Ctrl to switch between Windows and Bilano in either First mode.",
                    );
                let press = ui.checkbox(&mut knob_press_mutes, RichText::new("Knob press mutes").size(10.0))
                    .on_hover_text("Press the knob to mute or unmute when checked, or to center the mix when unchecked.");
                if volume_mode != previous_mode || press.changed() {
                    self.stop_capture();
                    self.hotkey_note = None;
                    if let Ok(mut c) = self.cfg.lock() {
                        c.set_volume_key_mode(volume_mode);
                        c.knob_press_mutes = knob_press_mutes;
                        c.save();
                    }
                }
                if mix_muted && ui.small_button("Unmute mix").clicked() {
                    if let Ok(mut c) = self.cfg.lock() {
                        c.mix_muted = false;
                    }
                    self.apply();
                }
            });

            if volume_mode != VolumeKeyMode::WindowsOnly || keyboard_knob {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Knob step").size(10.0));
                    let step = ui
                        .add(
                            egui::DragValue::new(&mut knob_step)
                                .range(KNOB_STEP_PERCENT_RANGE)
                                .suffix("%")
                                .update_while_editing(false),
                        )
                        .on_hover_text("Mix change per notch in either knob mode. Click to type or drag to adjust.");
                    if step.changed() {
                        if let Ok(mut c) = self.cfg.lock() {
                            c.knob_step_percent = knob_step;
                            c.save();
                        }
                    }
                });
            }

            self.advanced_knob(ui, keyboard_knob);

            if self.capturing.is_some() {
                ui.label(
                    RichText::new("Esc cancels")
                        .size(10.0)
                        .color(Color32::from_gray(110)),
                );
            } else if let Some(note) = &self.hotkey_note {
                ui.label(RichText::new(note).size(10.0).color(AMBER));
            }
        });
    }

    /// Render one group section: a header + its app rows (or an empty hint).
    fn section(&self, ui: &mut egui::Ui, title: &str, color: Color32, is_chat: bool, rows: &[audio::AppInfo]) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).size(11.0).strong().color(color));
            ui.label(RichText::new(format!("· {}", rows.len())).size(11.0).color(Color32::from_gray(110)));
        });
        ui.add_space(3.0);
        if rows.is_empty() {
            ui.label(
                RichText::new("   (none)")
                    .size(11.0)
                    .italics()
                    .color(Color32::from_gray(95)),
            );
        } else {
            for app in rows {
                let exe = &app.exe;
                let trim = self.trim_of(exe);
                let muted = self.is_muted(exe);
                let act = app_row(ui, app, is_chat, trim, muted);
                if act.forget {
                    // Drops the row entirely, so don't also act on this frame's
                    // other inputs, which would write the app straight back in.
                    self.forget(exe);
                } else {
                    if let Some(c) = act.chat {
                        self.set_chat(exe, c);
                    }
                    if let Some(t) = act.trim {
                        self.set_trim(exe, t);
                    }
                    if let Some(m) = act.mute {
                        self.set_mute(exe, m);
                    }
                }
                ui.add_space(5.0);
            }
        }
        ui.add_space(10.0);
    }
}

impl eframe::App for App {
    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] {
        [0.086, 0.090, 0.102, 1.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));

        // Autostarted with --tray: eframe force-shows the window after the first
        // painted frame, so hide it over the next few (fast) frames into the tray.
        if self.hide_ticks > 0 {
            self.hide_ticks -= 1;
            tray::hide_window();
            ctx.request_repaint(); // spin quickly so the flash is minimal
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            tray::hide_window();
        }

        // Partition detected apps into the two groups. Re-derived each frame, so
        // re-tagging an app moves it between sections while keeping its trim/mute.
        let rows = self.rows();
        let chat_set = self.cfg.lock().map(|c| c.chat_set()).unwrap_or_default();
        let (chat_rows, game_rows): (Vec<_>, Vec<_>) =
            rows.into_iter().partition(|app| chat_set.contains(&app.exe));

        // ---- Compact footer, pinned to the bottom (so the app list fills the rest) ----
        egui::TopBottomPanel::bottom("footer")
            .frame(
                egui::Frame::none()
                    .fill(Color32::from_rgb(22, 23, 26))
                    .inner_margin(egui::Margin::symmetric(16.0, 9.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Add app").size(11.0).color(Color32::from_gray(150)));
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.new_app)
                            .desired_width(150.0)
                            .hint_text("app.exe"),
                    );
                    let submit = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.button("+ Chat").clicked() || submit {
                        let mut name = self.new_app.trim().to_lowercase();
                        if !name.is_empty() {
                            if !name.ends_with(".exe") {
                                name.push_str(".exe");
                            }
                            self.set_chat(&name, true);
                            self.new_app.clear();
                        }
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let mut autostart = self.autostart();
                    if ui.checkbox(&mut autostart, "Start with Windows").changed() {
                        self.set_autostart(autostart);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Quit").clicked() {
                            self.quit_flag.store(true, Ordering::SeqCst);
                        }
                        if ui.button("Hide").clicked() {
                            tray::hide_window();
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).inner_margin(egui::Margin::symmetric(16.0, 12.0)))
            .show(ctx, |ui| {
                // ---- Header ----
                ui.horizontal(|ui| {
                    ui.image(egui::load::SizedTexture::new(self.icon_tex.id(), vec2(36.0, 36.0)));
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Bilano").size(21.0).strong());
                        // Version sits next to the tagline so a user can answer
                        // "which version are you on?" without hunting for the zip.
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("game ↔ voice balance")
                                    .size(11.0)
                                    .color(Color32::from_gray(140)),
                            );
                            ui.label(
                                RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                                    .size(11.0)
                                    .color(Color32::from_gray(105)),
                            );
                        });
                    });
                });

                ui.add_space(14.0);

                let mut mix = self.mix();
                let pct = (mix * 100.0).round() as i32;
                let (txt, col) = if pct == 0 {
                    ("Balanced".to_string(), Color32::from_gray(200))
                } else if pct > 0 {
                    (format!("{}%  →  Game", pct), GREEN)
                } else {
                    (format!("Chat  ←  {}%", -pct), BLUE)
                };
                ui.vertical_centered(|ui| ui.label(RichText::new(txt).size(16.0).strong().color(col)));
                ui.add_space(6.0);

                if balance_slider(ui, &mut mix).changed() {
                    self.set_mix(mix);
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Chat").size(12.0).strong().color(BLUE));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new("Game").size(12.0).strong().color(GREEN));
                    });
                });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let bw = (ui.available_width() - 12.0) / 3.0;
                    if ui.add_sized([bw, 26.0], egui::Button::new("◀ Chat")).clicked() {
                        self.set_mix(mix - STEP);
                    }
                    if ui.add_sized([bw, 26.0], egui::Button::new("Center")).clicked() {
                        self.set_mix(0.0);
                    }
                    if ui.add_sized([bw, 26.0], egui::Button::new("Game ▶")).clicked() {
                        self.set_mix(mix + STEP);
                    }
                });
                ui.add_space(4.0);
                self.hotkey_row(ui);

                ui.add_space(10.0);
                ui.label(
                    RichText::new("slider = per-app volume · M = mute · click a chip to switch group")
                        .size(10.0)
                        .color(Color32::from_gray(115)),
                );
                ui.add_space(8.0);

                // Sectioned, fills the remaining (resizable) height.
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.section(ui, "CHAT", BLUE, true, &chat_rows);
                        self.section(ui, "GAME", GREEN, false, &game_rows);
                    });
            });
    }
}

#[derive(Default)]
struct RowAction {
    chat: Option<bool>,
    trim: Option<f32>,
    mute: Option<bool>,
    /// The row's "x" was clicked: forget this app's saved settings.
    forget: bool,
}

/// Two-line app row: dot name [group-chip] / [M] volume-slider %.
///
/// `active == false` means no live audio session: the app isn't running and the
/// row exists only because its settings are saved. Such a row is drawn greyed
/// out (see `faded`); it stays fully interactive, so a trim can be pre-set or
/// cleared before the app next starts.
fn app_row(ui: &mut egui::Ui, app: &audio::AppInfo, is_chat: bool, trim: f32, muted: bool) -> RowAction {
    let mut act = RowAction::default();
    let exe = app.exe.as_str();
    let active = app.active;
    let idle = !active;
    let display_name = app.label.as_str();
    egui::Frame::none()
        .fill(if idle { ROW_BG_IDLE } else { ROW_BG })
        .rounding(7.0_f32)
        .inner_margin(egui::Margin::symmetric(9.0, 6.0))
        .show(ui, |ui| {
            // Line 1: status dot, name, clickable group chip (click to switch group).
            ui.horizontal(|ui| {
                let dot_col = if active { GREEN } else { Color32::from_gray(72) };
                ui.label(RichText::new("●").size(9.0).color(dot_col));
                let name = ui.label(
                    RichText::new(display_name)
                        .size(13.0)
                        .color(faded(Color32::from_gray(225), idle)),
                );
                if idle {
                    name.on_hover_text(format!("{exe}\nNot running. Settings saved."));
                } else {
                    name.on_hover_text(exe);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (bg, fg, label, other) = if is_chat {
                        (BLUE, Color32::WHITE, "CHAT", "Game")
                    } else {
                        (Color32::from_gray(60), Color32::from_gray(200), "GAME", "Chat")
                    };
                    let chip = ui.add(
                        egui::Button::new(
                            RichText::new(label).size(10.0).strong().color(faded(fg, idle)),
                        )
                        .fill(faded(bg, idle))
                        .min_size(vec2(46.0, 18.0)),
                    );
                    if chip.clicked() {
                        act.chat = Some(!is_chat);
                    }
                    chip.on_hover_text(format!("Move to {}", other));

                    // Idle rows only: with nothing playing, clearing the saved
                    // settings is what actually removes the row. A live app
                    // would stay listed regardless, so the "x" would mislead.
                    // It sits left of the chip so chips stay aligned everywhere.
                    if idle {
                        let x = forget_button(ui);
                        if x.clicked() {
                            act.forget = true;
                        }
                        x.on_hover_text(format!(
                            "Forget {}: clears its saved volume, mute and group",
                            display_name
                        ));
                    }
                });
            });

            // Line 2: mute toggle, volume slider, percent.
            ui.horizontal(|ui| {
                let (fill, fg) = if muted {
                    (RED, Color32::WHITE)
                } else {
                    (Color32::from_gray(55), Color32::from_gray(175))
                };
                let mb = ui.add(
                    egui::Button::new(RichText::new("M").size(11.0).strong().color(faded(fg, idle)))
                        .fill(faded(fill, idle))
                        .min_size(vec2(26.0, 18.0)),
                );
                if mb.clicked() {
                    act.mute = Some(!muted);
                }
                mb.on_hover_text(if muted { "Un-mute" } else { "Mute" });

                ui.add_space(6.0);
                let mut t = trim;
                let width = (ui.available_width() - 42.0).max(60.0);
                let sr = volume_slider(ui, &mut t, width, is_chat, muted, idle);
                if sr.changed() {
                    act.trim = Some(t);
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("{}%", (t * 100.0).round() as i32))
                        .size(11.0)
                        .color(faded(Color32::from_gray(170), idle)),
                );
            });
        });
    act
}

/// The small "x" on an idle row. Hand-painted (like the sliders) so it can stay
/// quiet until hovered, and so the glyph is two strokes rather than a font
/// character. Returns the response; the caller decides what clicking means.
fn forget_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
    let hot = resp.hovered();
    if hot {
        ui.painter().rect_filled(rect, 5.0_f32, Color32::from_gray(52));
    }
    let col = if hot { Color32::from_gray(235) } else { Color32::from_gray(92) };
    let c = rect.center();
    let (r, stroke) = (3.5_f32, Stroke::new(1.6_f32, col));
    ui.painter()
        .line_segment([pos2(c.x - r, c.y - r), pos2(c.x + r, c.y + r)], stroke);
    ui.painter()
        .line_segment([pos2(c.x + r, c.y - r), pos2(c.x - r, c.y + r)], stroke);
    resp
}

/// Compact draggable per-app volume slider, tinted by group (dimmed if muted,
/// and faded further on an idle row).
fn volume_slider(
    ui: &mut egui::Ui,
    value: &mut f32,
    width: f32,
    chat: bool,
    muted: bool,
    idle: bool,
) -> egui::Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(width, 16.0), Sense::click_and_drag());
    if resp.dragged() || resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            let t = ((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
            if (t - *value).abs() > f32::EPSILON {
                *value = t;
                resp.mark_changed();
            }
        }
    }

    let h = 6.0;
    let ty = rect.center().y;
    let track = Rect::from_min_max(pos2(rect.left(), ty - h / 2.0), pos2(rect.right(), ty + h / 2.0));
    ui.painter()
        .rect_filled(track, 3.0_f32, faded(Color32::from_gray(50), idle));

    let base = if chat { BLUE } else { GREEN };
    let col = if muted { Color32::from_gray(90) } else { base };
    let fill = Rect::from_min_max(track.min, pos2(track.left() + *value * track.width(), track.max.y));
    ui.painter().rect_filled(fill, 3.0_f32, faded(col, idle));

    let kx = rect.left() + *value * rect.width();
    ui.painter().circle_filled(pos2(kx, ty + 1.0), 6.0, Color32::from_black_alpha(60));
    ui.painter()
        .circle_filled(pos2(kx, ty), 6.0, faded(Color32::from_rgb(245, 245, 248), idle));
    resp
}

/// Custom Chat↔Game slider with a gradient track and a knob.
fn balance_slider(ui: &mut egui::Ui, value: &mut f32) -> egui::Response {
    let w = ui.available_width();
    let (rect, mut resp) = ui.allocate_exact_size(vec2(w, 40.0), Sense::click_and_drag());

    if resp.dragged() || resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            let t = ((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
            let mut v = (t * 2.0 - 1.0).clamp(-1.0, 1.0);
            if v.abs() < 0.04 {
                v = 0.0;
            }
            if v != *value {
                *value = v;
                resp.mark_changed();
            }
        }
    }

    let painter = ui.painter();
    let track_h = 12.0;
    let ty = rect.center().y;
    let track = Rect::from_min_max(
        pos2(rect.left() + 6.0, ty - track_h / 2.0),
        pos2(rect.right() - 6.0, ty + track_h / 2.0),
    );

    let mut mesh = Mesh::default();
    let uv = egui::epaint::WHITE_UV;
    mesh.vertices.push(Vertex { pos: track.left_top(), uv, color: BLUE });
    mesh.vertices.push(Vertex { pos: track.left_bottom(), uv, color: BLUE });
    mesh.vertices.push(Vertex { pos: track.right_top(), uv, color: GREEN });
    mesh.vertices.push(Vertex { pos: track.right_bottom(), uv, color: GREEN });
    mesh.indices.extend_from_slice(&[0, 1, 2, 2, 1, 3]);
    painter.add(Shape::mesh(mesh));

    let cx = rect.center().x;
    painter.line_segment(
        [pos2(cx, ty - track_h / 2.0 - 4.0), pos2(cx, ty + track_h / 2.0 + 4.0)],
        Stroke::new(1.5_f32, Color32::from_white_alpha(70)),
    );

    let t = (*value * 0.5 + 0.5).clamp(0.0, 1.0);
    let kx = track.left() + t * track.width();
    let kc = pos2(kx, ty);
    let kr = 11.0;
    painter.circle_filled(pos2(kx, ty + 1.5), kr, Color32::from_black_alpha(70));
    painter.circle_filled(kc, kr, Color32::from_rgb(250, 250, 252));
    painter.circle_stroke(kc, kr, Stroke::new(1.0_f32, Color32::from_black_alpha(50)));
    let accent = if *value > 0.0 {
        GREEN
    } else if *value < 0.0 {
        BLUE
    } else {
        Color32::from_gray(150)
    };
    painter.circle_filled(kc, 3.5, accent);
    resp
}

/// Load Windows' Segoe UI (+ Segoe UI Symbol for arrows) as primary fonts.
fn load_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        ("segoeui", r"C:\Windows\Fonts\segoeui.ttf"),
        ("seguisym", r"C:\Windows\Fonts\seguisym.ttf"),
    ];
    let mut loaded = Vec::new();
    for (name, path) in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(name.to_string(), egui::FontData::from_owned(bytes));
            loaded.push(name.to_string());
        }
    }
    if !loaded.is_empty() {
        let prop = fonts.families.entry(egui::FontFamily::Proportional).or_default();
        for name in loaded.iter().rev() {
            prop.insert(0, name.clone());
        }
        ctx.set_fonts(fonts);
    }
}

fn setup_style(ctx: &egui::Context) {
    use egui::{FontFamily::Proportional, FontId, TextStyle};
    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::dark();
    style.visuals.panel_fill = Color32::from_rgb(22, 23, 26);
    style.visuals.window_fill = Color32::from_rgb(22, 23, 26);
    style.visuals.override_text_color = Some(Color32::from_gray(225));
    style.visuals.widgets.noninteractive.rounding = 7.0_f32.into();
    style.visuals.widgets.inactive.rounding = 7.0_f32.into();
    style.visuals.widgets.hovered.rounding = 7.0_f32.into();
    style.visuals.widgets.active.rounding = 7.0_f32.into();
    style.visuals.selection.bg_fill = BLUE;
    style.visuals.widgets.inactive.bg_fill = Color32::from_gray(40);
    style.visuals.widgets.hovered.bg_fill = Color32::from_gray(52);
    style.spacing.item_spacing = vec2(8.0, 6.0);
    style.spacing.button_padding = vec2(10.0, 4.0);
    style.text_styles = [
        (TextStyle::Heading, FontId::new(21.0, Proportional)),
        (TextStyle::Body, FontId::new(13.5, Proportional)),
        (TextStyle::Button, FontId::new(13.0, Proportional)),
        (TextStyle::Small, FontId::new(11.0, Proportional)),
        (TextStyle::Monospace, FontId::new(12.5, egui::FontFamily::Monospace)),
    ]
    .into();
    ctx.set_style(style);
}

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: PCWSTR = w!("Bilano");
/// Pre-2.0 Run entry, named for the old product and pointing at `chatmix.exe`.
const LEGACY_RUN_VALUE: PCWSTR = w!("ChatMix");

fn set_autostart_reg(on: bool) -> Result<(), String> {
    if !on {
        return delete_autostart_value(RUN_VALUE);
    }
    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    // Keep the native path intact and quote it so an earlier path component
    // containing a space cannot be interpreted as an executable.
    let value: Vec<u16> = std::iter::once(u16::from(b'"'))
        .chain(exe.as_os_str().encode_wide())
        .chain("\" --tray\0".encode_utf16())
        .collect();
    let bytes = std::mem::size_of_val(value.as_slice()) as u32;
    unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, REG_SZ.0, Some(value.as_ptr().cast()), bytes)
            .ok().map_err(|err| err.to_string())
    }
}

fn delete_autostart_value(name: PCWSTR) -> Result<(), String> {
    let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, name) };
    match status {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
        _ => status.ok().map_err(|err| err.to_string()),
    }
}

/// Repair autostart after the 2.0 rename: the old entry points at `chatmix.exe`,
/// which no longer exists, so drop it and re-register under the current name and
/// path if the user still wants autostart. Runs once, right after the config moves.
fn migrate_autostart_reg(enabled: bool) -> Result<(), String> {
    if enabled {
        set_autostart_reg(true)?;
    }
    delete_autostart_value(LEGACY_RUN_VALUE)
}
