# Changelog

Notable changes to Bilano, newest first. Each release on GitHub uses the section
below it as its description, so write these for the person deciding whether to
download: what changed for them, not which commits landed.

## [Unreleased]

## [2.3.0] - 2026-11-30

### Added

- **Use a keyboard knob to adjust the mix.** Choose **Windows first** or
  **Bilano first**, then hold Ctrl to switch what the knob controls. Turn left for Chat,
  right for Game, and press to center. Enable **Knob press mutes** to have a press
  mute or unmute the mix. **Advanced knob** lets you change the remapped bindings,
  which default to F13, F14 and F15.
- Knob turns default to 2% per notch. Adjust **Knob step** to change it for both
  knob modes.

### Changed

- The app list and tray menu use names from Windows file details when available.
  Apps without a name in their file details get a readable label from the filename.
  Hover an app to see its executable filename.

### Security

- Updated Rust dependencies for known security advisories.
- Start with Windows now writes to the Windows registry directly.
- The web demo restricts script execution and verifies its page-counter script.
- Releases validate the version tag against the source version and release notes
  before packaging.

## [2.2.0] - 2026-08-14

### Added

- **The keyboard shortcuts are yours to choose.** Click any of the three in the
  window, press the combo you want, done. `↺ Reset` puts all three back to
  `Ctrl+Alt+←` / `Ctrl+Alt+→` / `Ctrl+Alt+↓`, so there's no way to paint
  yourself into a corner. The defaults are unchanged, so if you liked them you
  won't notice anything.

  A few things it won't let you do, and says why: a combo without Ctrl, Alt or
  Win would swallow that key everywhere, and the same combo can't drive two
  actions. If Windows refuses the shortcut because another program already owns
  it, Bilano tells you rather than failing quietly.

## [2.1.0] - 2026-08-14

### Added

- **You can remove an app from the list.** Idle rows now carry an "x" that
  forgets that app (its volume, its mute and its Chat/Game tag) and the row
  disappears. Previously the only way to clear an app was to slide it back to
  exactly 100%, which nobody would guess. It's offered only on apps that aren't
  running, since a running app stays listed either way.

### Changed

- **Apps that aren't running are now greyed out in the list.** Bilano keeps
  showing an app after you've set its volume or muted it, so you can find that
  setting again. But the only thing marking those rows as "not running" was a
  small dot, which read as a bug ("why is it listing something I closed?").
  The whole row now fades, and hovering it explains: *Not running. Settings
  saved.* The row still works, so you can set an app's level before it starts.

## [2.0.2] - 2026-07-22

### Added

- **You can now tell which version you're running.** It's shown in the app header
  and the tray tooltip, and `bilano.exe` itself reports it to Explorer's Details
  tab and `(Get-Item bilano.exe).VersionInfo`. Previously the file claimed no
  version at all, which made "which version are you on?" annoyingly hard to
  answer, including on the bug report form, which has to ask.

### Changed

- Releases now come with a description of what actually changed, rather than a
  bare link to the commit list.

## [2.0.1] - 2026-07-22

The app itself is unchanged from 2.0.0. This release exists so downloads can be
verified.

### Added

- **`SHA256SUMS.txt` is published with every release.** Bilano isn't code-signed,
  so Windows and antivirus software will warn about it. Now you can at least
  confirm the file you downloaded is the one the build produced:
  `Get-FileHash .\Bilano-v2.0.1-win64.zip -Algorithm SHA256`.
- A [security policy](SECURITY.md) covering what's in scope, how to report
  something privately, and how release builds are produced.
- Issue templates, so bug reports arrive with the details that actually decide
  whether a problem can be reproduced.

## [2.0.0] - 2026-07-21

### Changed

- **Renamed from ChatMix to Bilano**, from Latin *bilanx*, "two scale-pans", the
  root of the word *balance*. Same app, new name, first public release.

### Upgrading from 1.x

Your settings carry over. On first launch Bilano moves the old
`%APPDATA%\chatmix` config to `%APPDATA%\bilano`, keeping your tags, per-app
volumes and mutes, and repoints "Start with Windows" at the new exe.

Two things to do by hand:

- **Quit the old version first.** The two use different single-instance locks, so
  a running 1.7 won't notice 2.0 starting and both will fight over app volumes.
- **Delete the old `chatmix.exe`** once you're happy. Nothing removes it for you.

## [1.7.0] - 2026-07-18

### Added

- The app list is now split into **Chat** and **Game** sections. Click a row's
  chip to move an app to the other group; it keeps its volume and mute setting.
- The window is resizable.
- "Start with Windows" now starts Bilano minimised to the tray, instead of
  opening the window on every boot.

### Changed

- Compact footer, so the app list gets the space instead.

## [1.6.0] - 2026-07-18

### Added

- **Per-app volume and mute.** Each app gets its own level that rides *under* the
  dial rather than overriding it, so one loud app can be turned down without
  disturbing the balance. Mute silences an app without losing its level.

## [1.5.0] - 2026-07-18

### Added

- Unit tests for the volume maths and config handling, run in CI on every push,
  so a broken build can't be tagged and published.

## Earlier

1.4.1 and before predate the public repository: the balance dial itself, global
hotkeys, the tray icon, and "Start with Windows".

[Unreleased]: https://github.com/TiagoNeto93/bilano/compare/v2.3.0...HEAD
[2.3.0]: https://github.com/TiagoNeto93/bilano/compare/v2.2.0...v2.3.0
[2.2.0]: https://github.com/TiagoNeto93/bilano/compare/v2.1.0...v2.2.0
[2.1.0]: https://github.com/TiagoNeto93/bilano/compare/v2.0.2...v2.1.0
[2.0.2]: https://github.com/TiagoNeto93/bilano/compare/v2.0.1...v2.0.2
[2.0.1]: https://github.com/TiagoNeto93/bilano/compare/v2.0.0...v2.0.1
[2.0.0]: https://github.com/TiagoNeto93/bilano/compare/v1.7.0...v2.0.0
[1.7.0]: https://github.com/TiagoNeto93/bilano/compare/v1.6.0...v1.7.0
[1.6.0]: https://github.com/TiagoNeto93/bilano/compare/v1.5.0...v1.6.0
[1.5.0]: https://github.com/TiagoNeto93/bilano/compare/v1.4.1...v1.5.0
