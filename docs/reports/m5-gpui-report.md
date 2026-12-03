# M5 report: native GPUI window for the macOS menu-bar app (stage 0 and 1)

Branch `m5-gpui-p3`. The macOS UI moves from Tauri (webview) to native Rust:
GPUI with gpui-component. The new crate `apps/desktop-gpui`
(`suite-desktop-gpui`) sits next to the Tauri app, which is unchanged and
still ships. Both use `suite-desktop-core` and the same settings file.
The default look is the "P3 · Command centre" design.

## Stage 0: spike findings

### Packages and provenance
- crates.io `gpui` (0.2.2) is stale; it is not used.
- `gpui-component` 0.12.0 pins `gpui-pre =0.3.15` exactly. That crate is a
  weekly snapshot of Zed's GPUI, republished on crates.io by the
  gpui-component authors.
- The app depends on the umbrella `gpui-kit` 0.12 (`default-features = false`,
  features `gpui-pre`, `component`, `assets`). It re-exports GPUI, the
  macOS platform layer, `gpui-component` and the test tools.
- `gpui` is also a direct dependency, renamed from `gpui-pre`, because the
  `Action` derive names it.
- Everything comes from crates.io. There are no git dependencies and no
  `[patch]`.
- The lockfile gains 510 packages and no existing package changes version.
  All new licences are permissive. `self_cell` is "Apache-2.0 OR
  GPL-2.0-only", and the Apache option applies.

### MSRV
- `gpui-pre-macros` calls `str::trim_prefix`, which is stable from Rust
  1.97. On 1.96 it fails with E0658. The GPUI crates are edition 2024.
  `tray-icon` 0.27 and `muda` 0.22 declare 1.92.
- The crate sets `rust-version = "1.97"`. The workspace MSRV (1.80) and
  every other crate are unchanged.
- CI uses the latest stable, so it is not affected. Locally, a toolchain
  older than 1.97 needs `RUSTUP_TOOLCHAIN=stable` (or a newer one), and
  `scripts/run-desktop-gpui.sh` does this.
- CI builds, tests and lints the crate on the macOS job only. It is
  excluded on Linux and Windows the same way as `suite-desktop`, and in the
  Android check of `scripts/check-targets.sh`.

### Tray and run loop
- `tray-icon` (with `muda` for the menu) is created on the main thread
  inside `Application::run`.
- The menu's event handler only sends the command into an
  `async-channel`. A GPUI foreground task receives it and runs it. No
  AppKit callback re-enters GPUI.
- The tray object lives in a GPUI `Global`. It observes the app model and
  changes the icon, tooltip, status line and Stop item only when they
  change.
- The icon is a template image with three variants: idle, active, and
  problem. The problem variant is the active icon with a cut-out warning
  triangle, drawn at start by a pure, tested function.

### Observed on a running app
- The release binary was started once with `--demo --background`: the
  demo backend, no window. It was killed after 4 s.
- LaunchServices listed it as `type="UIElement"`. That is the Accessory
  policy: no Dock icon.
- The tray installed in the run loop with nothing on stderr. The
  frontmost app did not change, so the launch took no focus.
- The window, the tray menu clicks and show/hide were not exercised on the
  running app. The headless tests cover the window; the menu path is read
  from the code.

### Menu-bar lifecycle
- `cx.set_activation_policy(ActivationPolicy::Accessory)` runs first in
  the launch callback, before any window opens. There is no Dock icon and
  no app menu.
- `QuitMode` stays at the macOS default (explicit), so closing the window
  does not quit.
- GPUI has no per-window hide, only the app-level `cx.hide()`. The window
  is therefore closed (⌘W or the close button) and opened again from the
  tray. All state lives in an app-level entity (`AppModel`) that outlives
  the window. Opening brings an existing window forward
  (`activate_window` and `cx.activate`).
- Quit stops sending and receiving on a background thread first, because
  the core lock can block. Then it calls `cx.quit()`. After the shutdown
  the backend refuses every call, so a poll or command still in flight
  cannot start the automatic-mode sender again.
- While the window is closed, the model polls only `(sending, receiving)`
  for the tray. While it is open, it polls the full state once a second.

### Accessibility
- **Yes, there is an AX tree.** `gpui-pre` integrates AccessKit 0.25 with
  the `accesskit_macos` adapter. Elements with an id expose `.role()`,
  `.aria_label()`, `.aria_selected()` and focus. gpui-component controls
  (Button, Switch, Slider, Input) carry accessible names.
- `Application::new_inaccessible` exists to turn the tree off.
  `gpui_kit::application()` does not use it.
- The headless tests query the tree through `gpui_kit::test`
  (`find_all_by_role`, `try_find_by_label`, element labels). These are the
  native accessibility properties, not rendered text.
- Every row, tab, status line, banner and control in both looks has a role
  and a name. Status is never conveyed by colour alone: each status has its
  own glyph shape, and the word is part of the accessible label.
- What has not been checked: a live VoiceOver pass on the running app. The
  tests prove the tree's content, not what VoiceOver announces.

### Build time and size
- Measured on this Mac (M-series) under heavy load from other builds
  (load average about 300), with `CARGO_BUILD_JOBS=6` and `nice -n 15`.
- Cold debug build without debuginfo, all GPUI dependencies: 129 s wall
  time, 305 s CPU time.
- Debug binary without debuginfo: 118 MB.
- The gates ran on two toolchains:
  - `cargo test --workspace`, `cargo clippy --workspace` and
    `compat-check.sh --no-regen` ran on Rust 1.100, as they must for this
    crate;
  - `check-targets.sh` ran on the default 1.96 toolchain, because 1.100
    has no iOS or Windows targets installed here. Its Android step
    excludes this crate.
  - On a machine whose stable is older than 1.97, the workspace gates need
    `rustup update stable`.
- Release binary: 32.6 MB (not stripped, no LTO; the Tauri binary was not
  built for comparison). A clean cold release build was not timed: the
  dependencies were already compiled, and the last step took 62 s.
- 555 crates in the dependency tree.

### Documentation used
- Current gpui-kit 0.12 docs (via Context7), for switching theme modes
  (`Theme::change`, then `Theme::update` for colours) and for the headless
  UI test tools (`#[gpui::test]`, `TestWindowExt`, accessibility queries).
- The crate sources in the registry (`gpui-pre` 0.3.15,
  `gpui-component`, `gpui-base` and `gpui-kit` 0.12.0, `tray-icon` 0.27,
  `muda` 0.22), for:
  - the APIs that are not documented: `WindowingRequest`, `QuitMode`, the
    Input key context, slider events and the dialog layer;
  - checking the documented behaviour against the code that ships.

## Stage 1: what was built

| Part | Where | What |
|---|---|---|
| Crate | `apps/desktop-gpui` | Library `suite_desktop_gpui` plus binary `suite-desktop-gpui` (`--demo`, `--background`). |
| Layer 1: core | `src/core/` | No GPUI types, everything unit-tested. `backend` (an object-safe `Backend` over `AppCore` plus the driver, under its own lock), `command` (the registry: every action, its target, the palette entries), `keymap`, `view_model` (Send, driver, status bar), `activity` (the feed, derived from snapshot diffs and command errors), `fallback` (the list fallback), `tray_model`, `look_id` (the look choice and its settings file), `status` (statuses and glyph shapes), `demo` (a stand-in engine, store and driver). |
| Layer 2: shared UI | `src/ui/` | `model` (the app model: runs every command, polls, persists the look), `shell` (hosts the look, the palette, keys, theme, driver sheet, error notices), `palette` (⌘K), `keys` (one action, `RunKey`, for every binding), `theme` (tokens, mapping onto gpui-component, contrast tests), `widgets` (status glyphs, key hints, banners, fallback rows), `tray`, `app` (lifecycle). |
| Layer 3: looks | `src/looks/` | The `Look` trait and registry. `command_centre` (P3) and `plain_list`. |
| Dev run | `scripts/run-desktop-gpui.sh` | Demo backend by default; `--live` for the real engine (quit the Tauri app first); `--background`. |
| CI | `.github/workflows/ci.yml`, `scripts/check-targets.sh` | Built, tested and linted on macOS only. |

### P3 command centre (default look)
- **Title bar** (46 px): "Audio Suite / <area>", a filter field, "Commands
  ⌘K", and the primary "Start sending / Stop sending ⌘↩".
- **Sidebar** (212 px): Activity ⌘1, Stream ⌘2, Listen ⌘3, Apps ⌘4,
  Devices ⌘5, Network ⌘6 and Settings ⌘7, with a "needs a look" count and
  the worst status glyph. Below them, "Running now" and the key hint.
- **Activity**: events grouped Problems › Needs attention › In progress ›
  OK › Off › Info.
  - J/K or ↑/↓ move. Space peeks. ↩ runs the primary action and ⌥↩ the
    secondary one. E marks done, and "Mark all done" marks every line.
    Escape closes the peek, then clears the filter, then clears the
    selection.
  - Lasting conditions (driver missing, phone not answering, settings not
    saved, Tailscale off) replace their earlier line instead of piling up,
    and they go away when the condition ends.
- **Stream (Send area, fully working)**, in both of the core's modes:
  - **automatic mode** (the default since #28): the sender follows the
    Mac's output. The primary button and ⌘↩ become "Use iPhone as output"
    or "Switch back to …"; an output card shows the current output, which
    Mac took the phone over, and "Resume streaming to iPhone". The
    inspector has the "Stream when the output is iPhone" switch. When
    automatic mode cannot run (no driver, failed start), a banner says why
    and manual mode applies;
  - **manual mode**: a status card with Start/Stop;
  - a problem banner with recovery copy;
  - the driver card (install, update or remove, with a confirmation sheet
    before the administrator prompt);
  - "Send from": Default input, then the bridge marked "recommended", then
    the other devices.
  - The inspector holds:
    - "Stream to" (Automatic or a receiver; a saved receiver that is away
      stays listed);
    - Quality;
    - Volume (committed on release, because the core writes the settings
      on every change);
    - Mute ⌘M (only while sending);
    - the media-control switch;
    - link stats: phones, link, packets, data;
    - "Talk through iPhone" (#29): the phone mic's status line, with a
      glyph for its state, and the level meter while mic audio arrives
      (stage 2).
- **Inspector** (344 px, ⌘I): the selected line's detail and actions, or a
  summary (open counts, live stats, now) when nothing is selected.
- **Status bar** (30 px): Send, Listen, Path, Network (Tailscale) and
  Driver with status glyphs; while sending, the live bitrate, packets per
  second and session data; Activity and Inspector toggles.
- **Every other area places its shared forms** (`ui::forms`) in the main
  column: Listen and Network (stage 2), Apps the per-app volume and EQ,
  Devices the Bluetooth handoff between Macs, and Settings the driver
  card, launch at login, the latency and Bluetooth idle disconnect. The
  "coming to this window" banner is left for an area added later.

### Plain list (second look)
One column made from the list fallback. Every row shows a status
glyph, a title, a detail and its action buttons. Pick lists (device,
receiver, quality) offer "Change… ⌘K", which opens the palette. J/K, ↩,
⌥↩, Escape and the ⌘1…⌘7 jumps work here too. It proves the seam: the
look is about 200 lines and uses nothing but layers 1 and 2. Stage 2 added
the shared mic meter under its rows; in its Now Playing, Apps, Devices and
Settings sections it places the same shared forms as the command centre
instead of rows.

### One command registry
- `Command` (in `core::command`) is the single list of actions.
- The tray menu, the ⌘K palette, every key binding and every button run a
  `Command` through `AppModel::run`. Backend commands go to a background
  thread. Driver actions ask first. Shell and look commands become
  `ModelEvent::Intent`s.
- The palette is state-dependent: Start or Stop, Mute only while sending,
  one entry per device, receiver and quality (the current one checked),
  driver actions only when possible, and "Switch look: …" for each look.
  Look switching persists to `desktop-gpui.json`, next to the shared
  `desktop.json`.

### Keyboard map
| Keys | Scope | Command |
|---|---|---|
| ⌘K | window | palette |
| ⌘↩ | window | start / stop sending |
| ⌘M | window | mute / unmute |
| ⌘I | window | inspector |
| ⌘1…⌘7 | window | areas |
| ⌘R | window | look for devices again |
| ⌘W / ⌘Q | window | close window / quit |
| ⌥↩ | window | secondary action |
| J K ↓ ↑ | list | move |
| Space | list | peek |
| E | list | mark done |
| ↩ | list | primary action |
| Esc | list | back out |
| / | list | filter |

Single letters and Space are bound only while the list has focus. A text
field inside a list (the Network form's address) binds them to nothing in
its own context (`ui::keys`), so they are typed; ↩ in that field submits
the field and is not also taken as the list's ↩.

## Stage 2 (G2): Listen, Network, Talk through iPhone, sender parity

| Part | Where | What |
|---|---|---|
| Listen | `core/listen.rs`, `ui/forms/listen.rs` | View model (status, headline, Macs with Play here / Play here instead / Stop, volume; the latency is in Settings), palette group "Listen", list rows, feed lines (the receiver's note, no audio for two polls, the Mac streaming elsewhere). |
| Network | `core/network.rs`, `ui/forms/network.rs` | Tailscale state, the path, the manual address (typed in the form, or "Stream to an address…" from the palette, a sheet in any look), Use receivers, the tailnet peers (neutral "No Tailscale devices." while the state is unknown), the Internet quality and the profile line. |
| Mic meter | `core/mic_meter.rs`, `ui/forms/mic_meter.rs` | Its own entity: reads `Backend::mic_level` every 100 ms only while mic audio arrives and the window is open, so only the meter redraws. AccessKit `Meter` with the dB value. |
| Permissions | `suite-desktop-core` `permissions.rs`, `core/permission.rs`, `ui/forms/permission.rs` | A banner, a palette entry, a list row and a feed line with "Open System Settings" (only `x-apple.systempreferences:` URLs are opened). |
| App Nap | `suite-desktop-core` `app_nap.rs`, `ui/model.rs` | The app model holds the activity while it sends or listens. |
| Forms | `src/ui/forms/` | Each area's controls, look-independent, driven by the view models. The command centre places the Listen and Network forms in its main panel and the meter in the inspector; the plain list keeps its rows and adds the meter. |

## How to add a look

1. **Name it.** Add a variant to `LookId` in `src/core/look_id.rs`. Give it
   a `key` (stored in the settings), a `name` and a `description`, and add
   it to `LookId::ALL`.
2. **Write the module.** Create `src/looks/<your_look>.rs`, or a folder if
   the look is large, and declare it in `src/looks/mod.rs`.
3. **Implement `Look`** (`src/looks/mod.rs`):
   - `id()` returns your `LookId`;
   - `tokens(dark)` is optional; the standard palette is the default;
   - `window_size()` is optional: the default size the window opens with
     the first time in your look, and its minimum (`WindowSize::WIDE`
     unless you say otherwise; the plain list is `NARROW`). The window
     comes back at the size and place it was left in each look;
   - `build(model, window, cx)` creates your root view and returns
     `LookView { view, focus }`, where `focus` is the element that gets
     focus back after the palette closes.
4. **Register it** in `looks::look()`.
5. **In your root view:**
   - read `model.read(cx).snapshot()` and `.feed()` only through the view
     models (`send_vm`, `driver_vm`, `status_bar_vm`, `fallback_sections`,
     the `ActivityFeed`);
   - re-render with `cx.observe(&model, …)`;
   - run actions with `model.update(cx, |m, cx| m.run(command, cx))`, or
     `widgets::run_command`;
   - subscribe to `ModelEvent::Intent` for the look commands you support
     (`Navigate`, `ListNext`, `ListPrevious`, `Peek`, `MarkDone`,
     `RunPrimary`, `RunSecondary`, `Cancel`, `ToggleDetails`,
     `FocusSearch`) and ignore the others;
   - put `key_context("AudioSuiteList")` on your focusable list so the
     single-letter keys reach it;
   - **place the shared forms** (`src/ui/forms/`) for each area instead of
     building controls. `forms::listen::ListenForm`,
     `forms::network::NetworkForm`, `forms::mic_meter::MicMeter` and
     `forms::apps::AppsForm` are entities your view creates once and
     keeps; forward J/K and ↩ to the Listen and Network forms' `move_row`
     / `run_row`. `forms::now_playing`, `forms::devices`,
     `forms::settings`, `forms::bt_idle` and
     `forms::permission::permission_banner` are functions. A look chooses
     where they go and how wide they are, never what is in them.
6. **Do not import `suite_desktop_core` or `bridge_*`.** The test
   `looks::tests::looks_do_not_use_desktop_core` checks this; add your
   files to its list.
7. **Add your look to the tests.** `window_tests.rs`, `forms_tests.rs`,
   `form_window_tests.rs` and `coverage_tests.rs` loop over
   `LookId::ALL`, so the palette, "every command runs" and coverage tests
   cover the new look automatically: `coverage_tests` fails unless the
   look shows every available area's view model, renders every form in
   `forms::FORMS` when its area is shown, and reaches every command and
   every App, Handoff and Preference action. Add a render test for its
   own elements.

**What you get for free:**
- the window, the theme (light and dark following the system), and the
  mapping of your tokens onto every gpui-component control;
- the ⌘K palette with every command for the current state, and every key
  binding;
- the driver confirmation sheet and the error notices;
- the tray icon and menu, Quit and the window lifecycle;
- the activity feed, polling and look persistence;
- "Switch look" in the palette;
- the status glyphs, banners, key hints and the whole list fallback, which
  is a complete working UI on its own;
- the area forms (Now Playing, Apps, Devices, Settings, Bluetooth idle),
  the text prompt (a pairing code) and the confirmation sheets;
- the window's place and size per look.

## Tests
133 tests in the crate (73 from stage 1), and 169 in `suite-desktop-core`:
- **Core (pure):**
  - the command registry: every command is reachable in every look, the
    palette alone runs everything a look could show, the
    state-dependent entries, search;
  - the keymap: no duplicates per scope, letters only in the list scope,
    display symbols;
  - the view models: Send states, the bridge default, a receiver that is
    away, the driver states, the status bar;
  - the activity feed: first poll, transitions, keyed replacement, problem
    clear, automatic mode paused by another Mac, grouping and order, done
    marks, the cap;
  - the list fallback, the tray model, the look settings file, and the
    backend over the demo engine (manual and automatic mode, the tray's
    Stop switching the output back).
  - the area models: Apps (rows per app state, volume clamping, the
    unsupported and empty states), Devices (devices, Macs, pairing with
    one join per Mac and a code), Settings (launch at login, latency,
    Bluetooth idle with an odd saved time, no row without the listener),
    Now Playing (the track line, untitled, paused, nothing), each with its
    palette entries;
  - window placement: first open centred, a saved place restored, an
    unplugged display, clamping to the minimum and the largest display,
    a resize after a look switch keeping the saved place;
  - the default services refuse and say why; the demo apps and handoff.
- **Theme:**
  - WCAG contrast of text, muted text, button labels, status glyphs (3:1
    on window and sidebar), focus ring and check-mark ink, in light and
    dark;
  - the token mapping onto gpui-component's `ThemeColor`.
- **GPUI, headless (`#[gpui::test]`):**
  - the app model: backend runs, failures, confirmation, look persistence;
  - both looks render the same view models, checked by switching looks in
    one window;
  - ⌘K opens the palette in both looks, typing filters it, ↩ runs the
    entry and Esc closes it;
  - every palette command runs in each look, with the sender stopped and
    running, and the window survives;
  - the feed rows and the J, E, Space, Esc, ⌘1 and ⌘2 keys;
  - automatic mode: the waiting headline, the output card and switch, and
    ⌘↩ switching the output to the iPhone;
  - the driver sheet;
  - the accessible names of the tabs, the volume slider and the switch.
  - the area forms: muting and resetting an app, pairing with a code
    through the text prompt, the Bluetooth idle and login switches, Now
    Playing while sending;
  - the plain list scrolls to the area it goes to, each look gets its own
    window size back, and a look switch keeps the new look's saved place.
- **Stage 2 (forms, `forms_tests.rs`, `coverage_tests.rs`):**
  - Listen: J and ↩ play a Mac, "Play here instead", no latency control
    of its own (it is in Settings),
    the same state in the plain list;
  - Network: J and ↩ stream to a peer, a typed tailnet name in the field
    (E is typed, ↩ submits the field only), an unknown name refused into
    the Network feed, Use receivers, the Internet quality;
  - the "Stream to an address" sheet in both looks;
  - the mic meter reads about ten times a second only while mic audio
    arrives, in both looks, with its `Meter` role and dB value;
  - a permission banner and its fix in both looks, cleared when it ends;
  - App Nap held once while either side streams;
  - coverage: every look shows every available area's view
    model, renders every form when its area is shown, and reaches every
    command kind and every App, Handoff and Preference action, over states
    the demo cannot make.
- **Tray:** the bundled icons decode, and the problem badge changes only
  its corner.

## Remaining areas (checklist for the next PRs)
- [x] **Listen** (Receive): the Mac list, Play here / Stop / switch,
  volume, receiver status lines in the feed (stage 2). Its latency picker
  was dropped when Settings got one: one control for one setting.
- [x] **Network** (stage 2):
  - the Internet section: manual address, `use_receivers`, Internet
    quality;
  - Tailscale peers: the picker from `peers.rs`, as in the Tauri tray
    (#23), and typed MagicDNS names.
- [x] **Apps**: per-app volume and EQ (`app-audio`). The logic moved from
  the Tauri app's `apps.rs` into `suite-desktop-core::apps::AppsPanel`;
  the Tauri app wraps it. A headset or Bluetooth output is still refused
  before a tap is made.
- [x] **Devices**: Bluetooth handoff between Macs (`peer-link`), through
  `suite-desktop-core::handoff::system_panel` (moved from the Tauri app's
  `peers.rs`). The code from the other Mac is asked for in a text prompt;
  forgetting a Mac asks first.
- [x] **Bluetooth idle disconnect**: the switch, the idle time and the
  status in Settings, and the disabled line above Quit in the tray menu
  (only where the listener exists).
- [x] **Now Playing**: the track line and the artwork, fetched by key off
  the main thread (the bytes stay out of the polled snapshot).
- [x] **Settings**:
  - launch at login: `suite-desktop-core::login_item`. From an `.app`
    bundle it registers the bundle's login agent with
    `SMAppService.agent(plistName: "dev.audiosuite.desktop.login.plist")`,
    which starts the app with `--background`; an unbundled binary gets a
    LaunchAgent plist (`dev.audiosuite.desktop-gpui`, also started with
    `--background`). The switch shows this app's own item; while macOS
    waits for the user to allow it (`requiresApproval`), the switch is on,
    and the Settings form, the plain list row and the feed say so, with an
    "Open Login Items" button (`SMAppService.openSystemSettingsLoginItems`).
    The login item is read again on every state read while the window is open, so allowing or removing it in System Settings shows without a restart. The setting is the
    shared `launch_at_login`;
  - latency defaults.
- [x] **Talk through iPhone**: the mic level meter (`AppCore::mic_level`,
  read ten times a second only while mic audio arrives; stage 2).
- [x] **Sender parity follow-ups** (stage 2): Local Network and System
  Audio Recording warnings, App Nap while streaming (unmeasured), the
  Internet quality picker, MagicDNS names, the tailnet address book. See
  `m5-sender-parity.md` rows 9–11 and 16–18.
- [x] **Activity finish (J1)**: the feed diffs against an empty baseline
  when there is no earlier snapshot, so a stream or a listener that already
  runs at the first poll (automatic streaming at launch, or a command that
  answers first) gets its "Sending started" / "Connecting to …" line. The
  empty-state hint and the Summary follow the real state (`empty_hint`:
  while sending it says lines appear as things change, never "Start
  sending"). Tests: `activity.rs` (first poll, automatic start later and
  stop, hint) and `ui/model.rs` (a model built on a running sender).
- [x] **Stats log, tap rate and receiver count (J1)**: `Settings::stats_log`
  (off by default) reaches `SenderRequest::stats_log`; `live.rs` then sets
  `stats_path` / `events_path` to `sender-stats.jsonl` / `sender-events.jsonl`
  in `<config dir>/audio-suite/logs`, as `suite send --log-dir`. It is read
  at the next start: the switch does not restart a running sender (no gap
  in the audio for a diagnostics option). Switch in the Send inspector
  ("Stats log"), command palette ("Stats log: turn on …") and the
  plain list. The live stats gain "Receivers" ("Looking for receivers" /
  "N receivers found") and "Tap" (capture frames per second, from the
  sender's frame counter like packets/s). Not ported: a tray menu item.
  The Tauri tray never had a stats toggle (the Swift Sender did), and
  the tray menu here is a stateless native menu, so a toggle there would
  hide whether it is on; the switch lives in the window and the palette.
- [x] **Packaging**: `scripts/release-macos-tray.sh --gpui` builds the
  release binary (paths remapped, stripped) and assembles
  `Audio Suite.app`. Signing and nested code are shared with the Tauri
  build: the HAL driver, MediaRemoteAdapter, hardened runtime, timestamp,
  `apps/desktop/Entitlements.plist`, and notarization plus stapling when
  `NOTARY_PROFILE` works (`--no-notarize` skips it). It makes a DMG by
  default; `--zip` and `--app-only` are the other formats. The signed
  `.app` is also left in `OUT_DIR` (default `target/release-gpui`).
  - **Same bundle id** as the Tauri app, `dev.audiosuite.desktop`, and the
    same name. Only one of the two runs at a time anyway: they share the
    Bonjour name, ports and settings file. macOS keys microphone, system
    audio, Local Network and Bluetooth permissions to the bundle id plus
    the signing team, and both apps have the same designated requirement.
    So permissions granted to the Tauri app carry over, and retiring
    Tauri asks nothing again. Info.plist merges `apps/desktop/Info.plist`,
    so the usage strings, `LSUIElement` and Bonjour services have one
    source.
  - **The executable is `suite-desktop-gpui`, not `audio-suite`.** The
    Tauri login item is a LaunchAgent written by the autostart plugin
    (`~/Library/LaunchAgents/<app name>.plist`). It starts
    `…/MacOS/audio-suite` with no arguments. With the same executable
    name, that leftover agent would start the GPUI app at login with its
    window open, beside the GPUI app's own login item. When Tauri is
    retired, also delete that leftover agent.
  - **Starting hidden at login.** The bundle carries
    `Contents/Library/LaunchAgents/dev.audiosuite.desktop.login.plist`
    (source: `apps/desktop-gpui/bundle/`), an agent that runs the bundled
    binary with `--background`. "Launch at login" registers that agent
    (`login_item::BundledAgent`), so a login launch stays in the menu bar
    while opening the app from Finder still shows the window.
    - Why not `mainApp`: `SMAppService.mainApp` cannot pass `--background`,
      so a login launch would open the window. Detecting a login launch at
      run time (`keyAELaunchedAsLogInItem`) is not used.
    - Migration: a build between #33 and this change registered
      `SMAppService.mainApp`. At start, after the instance guard,
      `SystemLoginItem::migrate` registers the agent and then withdraws
      the main-app item, so the user's choice stays. If the agent cannot be
      registered, the old item is kept. Turning the switch on or off also
      withdraws a main-app item that is still there.
    - Two copies: registering an agent most likely loads it at once (not
      verified), and `RunAtLoad` then starts a `--background` copy beside
      the running app. The single-instance guard below makes that copy
      exit (`instance::tests::a_background_launch_beside_a_running_one_exits_quietly`).
    - Development builds keep their own LaunchAgent with `--background`.
      System Settings then lists the bundled item under "Allow in the
      Background", as it does the Tauri LaunchAgent today.
    - Not yet checked live (the app is not launched here): that
      registering loads the agent at once, the approval flow on a Mac that
      asks for it, and the move from a main-app item.
  - **One app per user** (`apps/desktop-gpui/src/instance.rs`). The first
    live launch takes an exclusive lock on `desktop-gpui.lock` and listens
    on `desktop-gpui.sock`, both beside the settings file. A later launch
    finds the lock taken and exits before it starts the engine:
    - a window launch (`open -n`, a development build started beside the
      bundle) first sends `show` on the socket, so the running app shows
      its window;
    - a `--background` launch (the login agent) exits without a message.

    The lock is released when the process ends, so a crash leaves nothing
    stale; the next first instance replaces the old socket file. If the
    lock cannot be taken at all, the app starts anyway with a warning.
    `--demo` skips the guard, because it writes no files. The decision is
    behind the `Instances` trait and tested with a fake; the lock and
    socket are tested in a temp dir. The Tauri app is not covered: it
    takes no such lock.
  - **Reopen**: opening the running app from Finder, Spotlight or the Dock
    shows the window (`Application::on_reopen`, macOS
    `applicationShouldHandleReopen`). Not yet checked on a running bundle.
  - Checked by the script: `codesign --verify --deep --strict`, `spctl`
    and the stapled ticket when notarized, the Info.plist keys, and the
    login agent's `BundleProgram`. It also checks that no home path
    appears in any binary. Not yet checked: a launch of the bundle itself
    (hardened runtime, permission prompts, the login item). That is the
    live test.
  - Next: retire the Tauri shell after the live tests. Move
    `apps/desktop/{Info.plist,Entitlements.plist,icons}` first, because
    the GPUI build and `tray.rs` read them.
- [ ] **A live VoiceOver pass** and a check with Reduce Motion on.
- [x] **Window placement**: each look has its default and minimum size
  (`Look::window_size`); the size and place are kept per look in the
  window settings file and clamped to the displays on open.

## Gaps and risks
- **GPUI snapshot churn.** `gpui-pre` is a weekly snapshot and
  gpui-component pins it exactly. An upgrade moves both together and may
  break APIs. Keep the pin, and upgrade both deliberately.
- **Not running beside the Tauri app.** `--live` and the Tauri app would
  both claim the same Bonjour name, control port and settings file. Run
  only one of them. The demo backend is the default for development.
- **Window position on a look switch.** GPUI can resize an open window
  but not move it, so a look switch restores that look's size at once and
  its place the next time the window opens. Until then the window stays
  where the previous look left it, so only size changes are noted for the
  new look; its saved place is kept (a look with no saved place takes the
  window's current one). GPUI also sets the minimum
  size only when the window opens, so the window's minimum is the
  smallest of the looks' minimums; a look's own minimum applies to the
  size it opens or switches to.
- **Launch at login, until the Tauri app retires.** The setting is shared
  with the Tauri app, but the switch shows this app's own login item
  (`LoginItem::is_enabled`, read at start, after each change and on every
  state read while the window is open), so the Tauri app's choice does not show it as on. The
  Tauri autostart plugin's LaunchAgent
  (`~/Library/LaunchAgents/Audio Suite.plist`) is left as it is, because
  the Tauri app still uses it. **Note for the Tauri retirement PR:**
  delete that leftover agent there (it starts `…/MacOS/audio-suite`
  without `--background`), for example once at start of the GPUI app
  when the file starts the bundle's old executable.
- **Latency is set in Settings only** (`PreferenceAction::SetLatency`).
  Listen shows the measured latency in its status line but has no picker
  of its own.
- **The feed is derived from polls.** An event shorter than the poll
  interval (one second) can be missed. `suite-desktop-core` has no event
  stream yet.
