# Feature matrix: four feature groups × five platforms

Sources of features (MAB and BTI: read from their code, not READMEs):

| Tool | Repo (HEAD read) | Licence | What it does |
|---|---|---|---|
| **MAB** Mac Audio Bridge | `mac-audio-bridge` @ `6a854b2` (now `apple/mac-audio-bridge` in this repo, `edf4ddb`) | MIT OR Apache-2.0 (own) | Mac audio → iPhone over LAN/Tailscale, phone mic → Mac, remote control |
| **BTI** BT Audio Idle Disconnect | `bt-audio-idle-disconnect` @ `9d89ad2` | own | Disconnects BT headphones after the output has been silent for N minutes |
| **PAA** Per-app audio | new in audio-suite (M7, clean-room) | MIT OR Apache-2.0 | Per-app volume, EQ, routing, multi-output, loudness, monitor volume over DDC |
| **PH** Peripheral handoff | new in audio-suite (M8, clean-room) | MIT OR Apache-2.0 | Hands Bluetooth keyboards, trackpads and mice between computers |

## Legend

- **✅ full**: the feature can be built with public APIs and does the same job.
- **🟡 partial**: it can be built, with the limitation written in the cell.
- **❌ impossible**: no API, or the API needs privileges that a normal
  (store-distributed or user-installed) app cannot get.
- **—**: not applicable (the concept does not exist on that platform).

Every rating carries a confidence mark:

- **V** (verified) means one of two things:
  - the macOS column: read in the source repo's code, MAB and BTI only (the component is named
    in the Notes section);
  - other platforms: checked today against vendor docs (linked in the cell).
- **I** (inferred) marks pure logic with no OS API involved (crypto, DSP,
  state machines, trust rule). It is portable Rust by construction, but it
  has not been written or run in Rust yet. [Likely]
- **U** (unverified) means it comes from general knowledge of the platform API and
  was not verified during analysis. Treat U as [Likely], not [Certain].

Clean-room note: PAA (per-app audio, M7) and PH (peripheral handoff, M8) are
new features of this project, described here at product level only. They are
implemented clean-room, from vendor documentation and published standards.

One risk is flagged: on Apple Silicon there is no public API for monitor
control over DDC/CI, so that PAA feature depends on a private macOS interface.

## Summary (one row per feature group)

| Feature group | macOS | Windows | Linux | iOS | Android |
|---|---|---|---|---|---|
| Play stream (receiver) | ✅ V | ✅ U | ✅ U | ✅ V | ✅ U |
| Send system audio (sender) | ✅ V | ✅ U | ✅ U | ❌ U | 🟡 U |
| Virtual output device "send to phone" | ✅ V | 🟡 V | ✅ U | ❌ U | ❌ U |
| Phone mic → computer virtual mic | ✅ V | 🟡 V | ✅ U | — | — |
| Phone as mic source | — | — | — | 🟡 V | 🟡 U |
| Remote control + Now Playing | 🟡 V | ✅ U | ✅ U | 🟡 V | ✅ U |
| Discovery + Internet mode | ✅ V | ✅ U | ✅ U | 🟡 V | 🟡 U |
| BT disconnect on idle | ✅ V | 🟡 U | ✅ U | ❌ U | ❌ U |
| Per-app volume / mute | ✅ U | ✅ U | ✅ U | ❌ U | ❌ U |
| Per-app capture + EQ | 🟡 U | 🟡 V | ✅ U | ❌ U | ❌ U |
| Multi-output | ✅ U | 🟡 U | ✅ U | ❌ U | ❌ U |
| DDC monitor volume | 🟡 U | ✅ U | 🟡 U | — | — |
| BT peripheral handoff | 🟡 U | 🟡 U | ✅ U | ❌ U | ❌ U |
| Encrypted peer protocol (PH) | ✅ I | ✅ I | ✅ I | ✅ I | ✅ I |
| Pure DSP code (EQ, preset import, loudness, leveler, limiter)¹ | ✅ I | ✅ I | ✅ I | ✅ I | ✅ I |

¹ The DSP code is portable. On mobile it can only process the app's own
playback (for example the receiver), not other apps.

Count of the 15 groups:

| Platform | ✅ full | 🟡 partial | ❌ impossible | — n/a |
|---|---|---|---|---|
| macOS | 10 | 4 | 0 | 1 |
| Windows | 8 | 6 | 0 | 1 |
| Linux | 13 | 1 | 0 | 1 |
| iOS | 3 | 3 | 7 | 2 |
| Android | 4 | 3 | 6 | 2 |

[Certain]: mobile is a **companion**, not a peer. It can be a receiver, a mic,
a remote and a DSP host for its own playback. It cannot capture, route or
disconnect other apps' audio or devices.

## Full matrix

### MAB: Mac Audio Bridge

| Feature | macOS | Windows | Linux | iOS | Android |
|---|---|---|---|---|---|
| Receive + play datagrams (jitter buffer, PLC, Opus) | ✅ V core runs here | ✅ U WASAPI shared / `cpal` | ✅ U PipeWire / ALSA via `cpal` | ✅ V AVAudioEngine, `UIBackgroundModes audio` | ✅ U AAudio/Oboe + foreground service `mediaPlayback` |
| Capture whole system output | ✅ V process tap (CATapDescription, 14.2+) | ✅ U WASAPI loopback on the default render endpoint | ✅ U PipeWire monitor of the sink | ❌ U no API to capture other apps | 🟡 U `AudioPlaybackCapture` (API 29+): MediaProjection consent each session, only apps that allow capture, never the call stream |
| Virtual output "iPhone (MAB)" selectable by any app | ✅ V AudioServerPlugIn null sink in coreaudiod | 🟡 V kernel audio driver (SysVAD-style) **must be signed**: attestation signing needs an EV cert; retail Windows Update needs WHCP ([MS docs](https://learn.microsoft.com/windows-hardware/drivers/dashboard/code-signing-attestation)). Without the driver: loopback of the default device only | ✅ U PipeWire `null-audio-sink` node created from userspace, no root | ❌ U | ❌ U |
| Phone mic → virtual input device on computer | ✅ V same driver (mic + hidden MicFeed devices, shared ring) | 🟡 V same signed-driver requirement | ✅ U PipeWire virtual source | — | — |
| Phone captures mic and streams it | — | — | — | 🟡 V `.playAndRecord`; **mic cannot start from background** (code comment + AVAudioSession rule) | 🟡 U foreground service type `microphone`, must start while the app is visible (Android 14+) |
| Volume / mute / quality from phone | ✅ V | ✅ U endpoint volume (IAudioEndpointVolume) | ✅ U `wpctl`/PipeWire props | — (client side ✅) | — (client side ✅) |
| Now Playing read (title, artwork, app) | 🟡 V **private MediaRemote** through a perl adapter (since 15.4 MediaRemote is entitlement-gated) | ✅ U `GlobalSystemMediaTransportControlsSessionManager` (WinRT) | ✅ U MPRIS over D-Bus | 🟡 U only own app / Apple Music (`MPMusicPlayerController.systemMusicPlayer`) | ✅ U `MediaSessionManager.getActiveSessions` with notification-listener access |
| Media commands (play/pause/next) | ✅ V MRMediaRemoteSendCommand via dlsym; CGEvent media key fallback needs Accessibility | ✅ U GSMTC `TryTogglePlayPauseAsync` | ✅ U MPRIS `PlayPause` | — (sender of commands ✅) | ✅ U `MediaController.transportControls` |
| Bonjour advertise + browse | ✅ V NWListener / NWBrowser | ✅ U `DnsServiceRegister/Browse` (Win10+) or `mdns-sd` crate | ✅ U Avahi D-Bus or `mdns-sd` | ✅ V NWBrowser + local-network permission; raw multicast from Rust needs the restricted `com.apple.developer.networking.multicast` entitlement, so use Network.framework | 🟡 U `NsdManager` (flaky TXT on old versions) or `mdns-sd` + `WifiManager.MulticastLock` |
| Internet mode via Tailscale | ✅ V `tailscale status --json` | ✅ U same CLI | ✅ U same CLI | 🟡 V no CLI; detects 100.64/10 addresses only (MAB iOS does exactly this) | 🟡 U same as iOS |
| Control trust (LAN + tailnet only) | ✅ V pure logic | ✅ I | ✅ I | ✅ I | ✅ I |
| Launch at login / background agent | ✅ V SMAppService | ✅ U registry `Run` key / Task Scheduler | ✅ U XDG autostart / systemd user unit | — | 🟡 U boot receiver + foreground service; OEM battery killers |

### BTI: BT Audio Idle Disconnect

| Feature | macOS | Windows | Linux | iOS | Android |
|---|---|---|---|---|---|
| "Output silent" detection | ✅ V `kAudioDevicePropertyDeviceIsRunningSomewhere` on the default output, 6 s confirm on start, none on stop | ✅ U `IAudioSessionManager2` session states / `IAudioMeterInformation` | ✅ U PipeWire node state `running`/`idle`/`suspended` | ❌ U no view of other apps' output | 🟡 U `AudioManager.isMusicActive` / playback callback: detection only |
| List connected BT headphones | ✅ V IOBluetooth paired devices, CoD major class 0x04, `isConnected` | ✅ U `Windows.Devices.Enumeration` + BT audio endpoints | ✅ U BlueZ `org.bluez.Device1` (Connected, Class/Icon) | ❌ U CoreBluetooth sees only BLE GATT, not A2DP | 🟡 U `BluetoothA2dp.getConnectedDevices` (BLUETOOTH_CONNECT) |
| Disconnect headphones | ✅ V IOBluetooth `closeConnection` | 🟡 U no documented A2DP-disconnect API. Known workarounds: `BluetoothSetServiceState` on the audio service, or the KS "one-shot disconnect" property on the BT audio endpoint; both undocumented or fragile | ✅ U `Device1.Disconnect()` on D-Bus, no root (polkit default for the active session) | ❌ U | ❌ U `setConnectionPolicy` is a system API that needs `BLUETOOTH_PRIVILEGED` ([AOSP system API, checked](https://android.googlesource.com/platform/packages/modules/Bluetooth/+/c1a809d233/framework/api/system-current.txt)). `disconnect` is hidden and its exact permission was not confirmed. Neither is available to a normal store app [Likely] |
| App whitelist (do not disconnect while app X runs) | ✅ V NSWorkspace running apps | ✅ U process snapshot (Toolhelp32) | ✅ U `/proc` | ❌ U | ❌ U (`UsageStats` gives foreground history only, with a special permission) |
| Timeout / grace / snooze / cooldown state machine | ✅ V (600 / 30 / 300 / 60 s defaults) | ✅ I pure logic (port needs an injectable clock; BTI has no tests for it) | ✅ I | — | — |
| Pause on sleep / disconnect on sleep | ✅ V NSWorkspace sleep notifications | ✅ U `WM_POWERBROADCAST` / `PowerRegisterSuspendResumeNotification` | ✅ U logind `PrepareForSleep` | — | — |
| Notification with "Cancel" action | ✅ V UNUserNotificationCenter | ✅ U toast with button (needs AUMID / packaged app or shortcut) | ✅ U `org.freedesktop.Notifications` actions | — | — |
| Self-update (GitHub release, sha256, codesign check) | ✅ V | ✅ U MSIX/winget or own updater + Authenticode | 🟡 U distro packages / Flatpak; self-update is unusual | ❌ U store only | 🟡 U store; sideload update needs `REQUEST_INSTALL_PACKAGES` |

### PAA: per-app audio (clean-room, M7)

| Feature | macOS | Windows | Linux | iOS | Android |
|---|---|---|---|---|---|
| Per-app volume with boost above 100 %, mute | ✅ U process tap (CATapDescription, 14.2+) + re-render; TCC "audio capture" permission | ✅ U native per-session volume (`ISimpleAudioVolume`) up to 1×; boost above 1× needs capture + re-render (see next row) | ✅ U per-stream volume on PipeWire nodes, >1× allowed | ❌ U | ❌ U |
| Per-app capture → DSP → re-render | 🟡 U needs 14.2+ and TCC | 🟡 V `AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK` needs Windows 10 build 20348+ ([MS docs](https://learn.microsoft.com/windows/win32/api/audioclientactivationparams/ne-audioclientactivationparams-audioclient_activation_type)); the original still plays unless its session is muted, so it is capture + mute session + render [Likely] | ✅ U link the app's node into a filter node (pw-filter) | ❌ U | ❌ U |
| Multi-band EQ, AutoEQ preset import, loudness compensation, loudness leveler, output limiter | ✅ I pure DSP (portable Rust) | ✅ I | ✅ I | 🟡 U only on own playback (e.g. MAB receiver) | 🟡 U own playback; system-wide `Equalizer` on session 0 is deprecated |
| Route an app to a chosen device | ✅ U re-render to the chosen device | 🟡 U `IAudioPolicyConfigFactory` per-app default (undocumented, used by the Settings app) | ✅ U move stream node to sink | ❌ U | ❌ U |
| Multi-output (play to several devices at once) | ✅ U aggregate device | 🟡 U render to N endpoints ourselves (drift compensation needed) | ✅ U `combine-stream` / combine sink | ❌ U | ❌ U |
| Device priority (auto-pick default output/input), input lock | ✅ U CoreAudio default-device property | 🟡 U setting the default endpoint uses undocumented `IPolicyConfig` | ✅ U `wpctl set-default` | ❌ U (AVRoutePickerView is user-driven) | ❌ U (`setCommunicationDevice` is calls only) |
| Monitor volume over DDC/CI | 🟡 U no public API on Apple Silicon (private interface) | ✅ U Monitor Configuration API `SetVCPFeature` (dxva2) | 🟡 U `/dev/i2c-*` needs `i2c` group / udev rule (ddcutil) | — | — |
| Media keys / volume keys control the app's volume | 🟡 U CGEventTap needs Accessibility | ✅ U low-level keyboard hook / `RegisterHotKey` | 🟡 U X11 grab works; Wayland needs portal `GlobalShortcuts` (compositor support varies) | — | — |
| Global shortcuts | ✅ U | ✅ U `RegisterHotKey` | 🟡 U as above | — | — |
| URL scheme automation | ✅ U | ✅ U protocol handler in registry | ✅ U `.desktop` `x-scheme-handler` | — | — |
| BT device connect from menu | ✅ U IOBluetooth `openConnection` | 🟡 U no documented "connect audio device" API | ✅ U `Device1.Connect()` | ❌ U | ❌ U (`connect` is privileged) |

### PH: Bluetooth peripheral handoff (clean-room, M8)

| Feature | macOS | Windows | Linux | iOS | Android |
|---|---|---|---|---|---|
| Release a peripheral (unpair) | 🟡 U no public unpair API (private interface, fragile) | ✅ U `BluetoothRemoveDevice` (Win32) | ✅ U `Adapter1.RemoveDevice` | ❌ U | 🟡 U `removeBond` is hidden API (reflection, may break) |
| Adopt a peripheral (pair + connect) | ✅ U public IOBluetooth pairing + `openConnection` | 🟡 U `DeviceInformationCustomPairing`; Magic Keyboard/Trackpad on Windows work as plain HID, trackpad gestures need third-party drivers | ✅ U `Device1.Pair/Connect` + agent | ❌ U HID pairing is user-driven only | 🟡 U `createBond` is public; Apple HID quirks |
| Peer discovery between computers | ✅ U Bonjour | ✅ U mDNS as above | ✅ U mDNS (Avahi or `mdns-sd`) | 🟡 U discovery yes, but nothing to act on | 🟡 U same |
| Pairing between computers + authenticated, encrypted peer protocol (designed in M8 from published standards) | ✅ I | ✅ I pure Rust (RustCrypto) | ✅ I | ✅ I | ✅ I |
| Hand-over: one computer releases the peripherals, the other adopts them; peers keep a shared peripheral list | ✅ U | ✅ U (needs the two rows above) | ✅ U | ❌ U | ❌ U |
| Hotkey / URL scheme / auto-switch when a display connects / hand-over on sleep | ✅ U global hotkeys, display reconfiguration callback, sleep notifications | ✅ U `RegisterHotKey`, `WM_DISPLAYCHANGE`, power notifications | 🟡 U hotkeys on Wayland as above; udev DRM events | — | — |

## Notes per macOS rating (which component of the source repo)

- MAB:
  - `Packages/BridgeCore/*` (protocol, jitter buffer, Opus)
  - the driver target (`AudioServerPlugIn`, UID `dev.jash90.MacAudioBridge.Device`)
  - `Sender` (process tap + aggregate)
  - the media-remote adapter (perl + MediaRemote)
  - the iOS app (AVAudioSession `.playback` / `.playAndRecord`, `allowBluetoothA2DP`)
- BTI:
  - IdleController (state machine)
  - the BT layer: IOBluetooth paired devices, CoD 0x04, `closeConnection`
  - the updater (GitHub releases, sha256, `hdiutil`, `codesign`)
  - SMAppService

**Private / fragile APIs on macOS itself** (they could break in any macOS
update):

- MediaRemote (MAB)
- monitor control over DDC on Apple Silicon (PAA) and releasing a paired
  Bluetooth peripheral (PH) have no public API either
