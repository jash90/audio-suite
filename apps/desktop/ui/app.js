// The tray window: renders UiState from the Rust side and calls its
// commands. No framework, no build step (Tauri's global API).
"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);

let state = null;
let selectedMac = null;
let pollTimer = null;
// While a slider is dragged, a poll must not move it back.
let dragging = null;
// The artwork key shown (the picture is fetched only when it changes).
let artworkKey = null;

// One hide timer at a time; a sticky message (the save error) has none.
let errorTimer = null;
function showError(message, sticky = false) {
  const box = $("error");
  clearTimeout(errorTimer);
  errorTimer = null;
  box.textContent = message;
  box.hidden = !message;
  if (message && !sticky) {
    errorTimer = setTimeout(() => { if (box.textContent === message) box.hidden = true; }, 6000);
  }
}

// A command that worked clears its error from the line. The save error
// stays until a write succeeds (render shows it) and replaces an older
// command error at once.
function clearError() {
  const saveError = state?.saveError ?? "";
  if ($("error").textContent !== saveError) showError(saveError, Boolean(saveError));
}

// The settings write failure from the Rust side stays on the error line
// (no auto-hide) until a write succeeds. A command's own error keeps its
// 6 s; the save error comes back after it. Not rewritten while shown, so
// the alert is not announced again on every poll.
let shownSaveError = null;
function renderSaveError(saveError) {
  const box = $("error");
  if (saveError) {
    const showing = !box.hidden && box.textContent === saveError;
    const free = box.hidden || box.textContent === shownSaveError;
    if (!showing && free) showError(saveError, true);
  } else if (shownSaveError && !box.hidden && box.textContent === shownSaveError) {
    showError("");
  }
  shownSaveError = saveError ?? null;
}

async function call(command, args = {}) {
  try {
    render(await invoke(command, args));
    clearError();
  } catch (error) {
    showError(String(error));
  }
}

function fillSelect(select, options, value) {
  const key = JSON.stringify(options);
  if (select.dataset.key !== key) {
    select.replaceChildren();
    for (const option of options) {
      if (option.group) {
        const group = document.createElement("optgroup");
        group.label = option.group;
        for (const item of option.items) group.append(new Option(item.label, item.value));
        select.append(group);
      } else {
        select.append(new Option(option.label, option.value));
      }
    }
    select.dataset.key = key;
  }
  select.value = value;
}

function setSlider(slider, output, volume, name) {
  const percent = Math.round(volume * 100);
  if (dragging !== name) slider.value = percent;
  output.textContent = `${dragging === name ? slider.value : percent}%`;
}

const fmt = (n, digits = 0) => Number(n).toFixed(digits);

function renderSender(s, settings, devices) {
  const inputs = devices.filter((d) => d.kind === "input");
  const outputs = devices.filter((d) => d.kind === "output");
  const label = (d) => (d.bridge ? `${d.name} (recommended)` : d.name);
  const options = [{ label: "Default input", value: "" }];
  if (inputs.length) options.push({ group: "Inputs", items: inputs.map((d) => ({ label: label(d), value: d.name })) });
  if (outputs.length) options.push({ group: "Outputs (what plays there)", items: outputs.map((d) => ({ label: label(d), value: d.name })) });
  // A saved device that is not connected stays selectable (and Start is
  // refused by the backend) instead of silently becoming the default input.
  if (settings.senderDevice && !devices.some((d) => d.name === settings.senderDevice)) {
    options.push({ label: `${settings.senderDevice} (not available)`, value: settings.senderDevice });
  }
  fillSelect($("device"), options, settings.senderDevice ?? "");
  const chosen = devices.find((d) => d.name === settings.senderDevice);
  $("device-hint").textContent = chosen && chosen.kind === "output"
    ? "Captures what plays on this output (asks for the System Audio Recording permission once)."
    : "";

  const receivers = [{ label: "Automatic (the phone decides)", value: "" }]
    .concat(s.receivers.map((r) => ({ label: r, value: r })));
  if (s.selectedReceiver && !s.receivers.includes(s.selectedReceiver)) {
    receivers.push({ label: `${s.selectedReceiver} (not visible)`, value: s.selectedReceiver });
  }
  fillSelect($("receiver"), receivers, s.selectedReceiver ?? "");
  // What the engine does: while it streams, only a target that is the
  // manual address (a phone's Connect picks its own receiver instead).
  const i = state.internet;
  const manual = i.manualInUse || (i.useManualAddress && !s.streamingTo);
  $("receiver-hint").textContent = manual ? `The manual address ${i.manualAddress} is used instead.` : "";
  $("receiver-hint").hidden = !manual;
  fillSelect($("quality"), state.qualities, s.quality);
  setSlider($("send-volume"), $("send-volume-value"), s.volume, "send");

  const toggle = $("send-toggle");
  toggle.textContent = s.running ? "Stop sending" : "Start sending";
  toggle.classList.toggle("stop", s.running);
  const mute = $("mute");
  mute.disabled = !s.running;
  mute.setAttribute("aria-pressed", String(s.muted));
  mute.textContent = s.muted ? "Muted" : "Mute";

  renderFollow(s);
  let headline = "Not sending";
  let detail = "Pick what to send, then Start.";
  let dot = "";
  const f = s.follow;
  if (f && !s.streamingTo) {
    // Automatic mode, not streaming: why (Swift menu's status lines).
    dot = "warn";
    if (!f.driverInstalled) {
      headline = "Audio driver missing";
      detail = "Install it above; streaming starts once iPhone (Mac Audio Bridge) is the output.";
      dot = "bad";
    } else if (f.released) {
      headline = f.usedBy ? `Paused: iPhone used by ${f.usedBy}` : "Paused by the phone";
      detail = "Resume streaming to iPhone to play there again.";
    } else if (!f.outputIsOurs) {
      headline = "Waiting: select iPhone (Mac Audio Bridge) as output";
      detail = "Use iPhone as output below, or pick it in the Sound menu. A phone's Connect switches it too.";
      dot = "";
    } else {
      headline = `Sending as ${s.name}`;
      detail = s.receivers.length
        ? "Waiting: pick a receiver below or press Connect on the phone."
        : "Looking for phones: open the app on the phone (same Wi-Fi).";
    }
  } else if (s.running) {
    if (s.streamingTo) {
      headline = `Streaming to ${s.streamingTo}`;
      detail = `${s.device} · ${s.audioPlaying ? "audio playing" : "silence"}`;
      dot = s.link === "noResponse" ? "bad" : s.link === "alive" || s.link === "idle" ? "ok" : "warn";
    } else {
      headline = `Sending as ${s.name}`;
      detail = s.receivers.length
        ? "Waiting: pick a receiver above or press Connect on the phone."
        : "Looking for phones: open the app on the phone (same Wi-Fi).";
      dot = "warn";
    }
  }
  $("send-headline").textContent = headline;
  $("send-detail").textContent = detail;
  $("send-dot").className = `dot ${dot}`;

  $("send-stats").hidden = !s.running;
  $("stat-phones").textContent = s.phones.length ? s.phones.join(", ") : "none";
  $("stat-link").textContent = s.link ?? "-";
  $("stat-packets").textContent = `${fmt(s.packetsPerSecond)}/s · ${fmt(s.kilobytesPerSecond)} kB/s`;
  $("stat-data").textContent = `${fmt(s.sessionMegabytes, 1)} MB · ≈ ${fmt(s.megabytesPerHour)} MB/h`;
  $("send-warning").textContent = s.warning ?? "";
  $("send-warning").hidden = !s.warning;
}

// Automatic mode: the toggle, the output line and the Swift menu's
// buttons. The device picker and Start / Stop belong to manual mode.
function renderFollow(s) {
  const f = s.follow;
  $("follow-row").hidden = !s.followSupported;
  $("follow-output").checked = state.settings.followOutput;
  $("follow-note").textContent = s.followNote ?? "";
  $("follow-note").hidden = !s.followNote;
  $("manual-controls").hidden = Boolean(f);
  $("follow-card").hidden = !f;
  if (!f) return;
  $("follow-output-name").textContent = f.outputName ?? "none";
  $("follow-dot").className = `dot ${f.outputIsOurs ? (f.released ? "warn" : "ok") : ""}`;
  const usedBy = $("follow-used-by");
  usedBy.textContent = f.usedBy ? `iPhone used by ${f.usedBy}` : (f.problem ?? "");
  usedBy.hidden = !f.usedBy && !f.problem;
  $("follow-resume").hidden = !(f.outputIsOurs && f.released);
  const toggle = $("follow-switch");
  toggle.textContent = f.outputIsOurs ? `Switch back to ${f.previousOutput ?? "built-in output"}` : "Use iPhone as output";
  toggle.dataset.action = f.outputIsOurs ? "switch_back_output" : "use_iphone_output";
  toggle.disabled = !f.driverInstalled;
}

function renderInternet(i) {
  const dots = { on: "ok", notRunning: "warn" };
  $("ts-dot").className = `dot ${dots[i.tailscale] ?? ""}`;
  $("ts-label").textContent = i.tailscaleLabel;
  $("path-line").hidden = !i.pathLabel;
  $("path-label").textContent = i.pathLabel ?? "";

  const input = $("manual-address");
  // A poll must not overwrite what is being typed.
  if (document.activeElement !== input && !input.dataset.dirty) input.value = i.manualAddress ?? "";
  $("manual-tag").textContent = i.manualInUse ? "in use" : i.useManualAddress ? "chosen" : "";
  $("manual-back").hidden = !i.useManualAddress;
  renderPeers(i.peers ?? [], i.tailscale);
}

// The tailnet peers: a pick fills the manual address with the peer's IP
// and applies it like a typed one. Rebuilt only when the list changes, so
// a poll cannot swallow a click.
let peersKey = null;
const NO_PEERS = {
  on: "No other devices with an address on your tailnet.",
  notRunning: "No Tailscale devices (Tailscale is not running).",
  notInstalled: "No Tailscale devices (Tailscale is not installed).",
};
function renderPeers(peers, tailscale) {
  const key = JSON.stringify([peers, tailscale]);
  if (key === peersKey) return;
  peersKey = key;
  const list = $("peers");
  list.replaceChildren();
  if (!peers.length) {
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = NO_PEERS[tailscale] ?? "No Tailscale devices.";
    list.append(li);
    return;
  }
  for (const peer of peers) {
    const li = document.createElement("li");
    li.title = peer.dnsName || peer.name;
    if (!peer.online) li.className = "offline";
    const name = document.createElement("span");
    name.textContent = peer.name;
    const tag = document.createElement("span");
    tag.className = "tag";
    tag.textContent = `${peer.address}${peer.online ? "" : " · offline"}`;
    li.append(name, tag);
    li.addEventListener("click", () => {
      $("manual-address").value = peer.address;
      useManualAddress();
    });
    list.append(li);
  }
}

// Shows the saved address again and forgets what was typed (Escape, Back,
// or leaving the field without Use).
function resetManualAddress() {
  const input = $("manual-address");
  delete input.dataset.dirty;
  input.removeAttribute("aria-invalid");
  input.value = state?.internet.manualAddress ?? "";
}

async function useManualAddress() {
  const input = $("manual-address");
  const typed = input.value;
  try {
    render(await invoke("use_manual_address", { address: typed }));
    delete input.dataset.dirty;
    input.removeAttribute("aria-invalid");
    input.value = state.internet.manualAddress ?? "";
    clearError();
  } catch (error) {
    // Not when the field was reset meanwhile (it shows the saved address).
    if (input.value === typed) input.setAttribute("aria-invalid", "true");
    showError(String(error));
  }
}

async function showArtwork(key) {
  const image = $("artwork");
  if (key === artworkKey) return;
  artworkKey = key;
  if (!key) {
    image.hidden = true;
    image.removeAttribute("src");
    return;
  }
  try {
    const url = await invoke("get_artwork", { key });
    if (artworkKey !== key) return;
    image.hidden = !url;
    if (url) image.src = url;
  } catch {
    image.hidden = true;
    // Retry on the next poll, unless a newer picture was asked for meanwhile.
    if (artworkKey === key) artworkKey = null;
  }
}

function renderMedia(m, running) {
  $("media-control").checked = m.enabled;
  const playing = m.nowPlaying;
  $("now-playing").hidden = !playing;
  if (playing) {
    $("np-title").textContent = playing.title || "Untitled";
    const by = [playing.artist, playing.app].filter(Boolean).join(" · ");
    $("np-detail").textContent = `${by}${by ? " · " : ""}${playing.playing ? "playing" : "paused"}`;
  }
  showArtwork(playing?.artworkKey ?? null);
  let text;
  if (!m.enabled) text = m.note;
  else if (!running) text = "On: once sending, the phone shows what plays here and its play / pause / next / previous control this Mac's player.";
  else if (m.forwarding) text = "The phone's play / pause / next / previous reach this Mac's player.";
  else text = "The phone's play / pause mute this Mac instead.";
  if (m.enabled && m.note) text = `${text} ${m.note}`;
  $("media-state").textContent = text ?? "";
}

// "Talk through iPhone": the status line and, while mic audio arrives, a
// level meter polled 10 times a second (only while the window is open).
const MIC_TONES = { live: "ok", muted: "warn", waiting: "warn", error: "bad", off: "" };
let micTimer = null;

function renderMicLevel(level) {
  $("mic-meter-fill").style.width = `${Math.round(level.fraction * 100)}%`;
  $("mic-meter").setAttribute("aria-valuenow", String(level.db));
}

async function refreshMicLevel() {
  try {
    renderMicLevel(await invoke("get_mic_level"));
  } catch {
    // The next status poll tells what happened.
  }
}

function setMicMeter(on) {
  if (on && !micTimer) {
    micTimer = setInterval(refreshMicLevel, 100);
  } else if (!on && micTimer) {
    clearInterval(micTimer);
    micTimer = null;
    renderMicLevel({ db: -60, fraction: 0 });
  }
}

function renderMic(m) {
  $("mic").hidden = !m.available;
  $("mic-text").textContent = m.text;
  $("mic-dot").className = `dot ${MIC_TONES[m.tone] ?? ""}`.trim();
  $("mic-meter").hidden = !m.meter;
  $("mic-note").textContent = m.note ?? "";
  $("mic-note").hidden = !m.note;
  setMicMeter(m.available && m.meter && pollTimer !== null);
}

function renderReceiver(r) {
  const list = $("macs");
  if (selectedMac === null && r.mac) selectedMac = r.mac;
  const key = JSON.stringify([r.macs, selectedMac]);
  if (list.dataset.key !== key) {
    list.replaceChildren();
    if (!r.macs.length) {
      const empty = document.createElement("li");
      empty.className = "empty";
      empty.textContent = "Looking for Macs ...";
      list.append(empty);
    }
    for (const mac of r.macs) {
      const item = document.createElement("li");
      item.textContent = mac.name;
      if (mac.thisComputer) {
        const tag = document.createElement("span");
        tag.className = "tag";
        tag.textContent = "this Mac";
        item.append(tag);
      }
      item.setAttribute("aria-selected", String(mac.name === selectedMac));
      item.addEventListener("click", () => { selectedMac = mac.name; renderReceiver(state.receiver); });
      list.append(item);
    }
    list.dataset.key = key;
  }

  const toggle = $("recv-toggle");
  const switching = r.running && selectedMac && selectedMac !== r.mac;
  toggle.textContent = r.running && !switching ? "Stop" : switching ? `Play ${selectedMac} instead` : "Play here";
  toggle.classList.toggle("stop", r.running && !switching);
  toggle.disabled = !r.running && !selectedMac;

  fillSelect($("latency"), state.latencies, r.latency);
  setSlider($("recv-volume"), $("recv-volume-value"), r.volume, "recv");

  let headline = "Not playing";
  let detail = "Pick a Mac to play here.";
  let dot = "";
  if (r.running) {
    if (!r.connected) {
      headline = `Connecting to ${r.mac ?? "a Mac"}`;
      detail = "";
      dot = "warn";
    } else if (r.streamingHere) {
      headline = `Playing ${r.mac}`;
      const latency = r.latencyMs == null ? "" : ` · ${fmt(r.latencyMs)} ms`;
      detail = `${r.outputDevice ?? "no output"}${latency}${r.receiving ? "" : " · no audio arriving"}`;
      dot = r.receiving ? "ok" : "warn";
    } else {
      headline = `Connected to ${r.mac}`;
      detail = r.macPlaying ? "The Mac streams elsewhere." : "Waiting for the Mac to stream here.";
      dot = "warn";
    }
  }
  $("recv-headline").textContent = headline;
  $("recv-detail").textContent = detail;
  $("recv-dot").className = `dot ${dot}`;
  $("recv-note").textContent = r.note ?? "";
  $("recv-note").hidden = !r.note;
}

function renderBluetoothIdle(b) {
  $("bt-idle-settings").hidden = !b.supported;
  $("bt-idle").checked = b.enabled;
  const minutes = $("bt-idle-minutes");
  if (document.activeElement !== minutes) minutes.value = String(b.minutes);
  $("bt-idle-status").textContent = b.status;
}

function render(next) {
  state = next;
  renderSender(next.sender, next.settings, next.captureDevices);
  renderInternet(next.internet);
  renderMedia(next.media, next.sender.running);
  renderMic(next.mic);
  renderReceiver(next.receiver);
  renderBluetoothIdle(next.bluetoothIdle);
  $("login").checked = next.settings.launchAtLogin;
  renderSaveError(next.saveError);
}

async function refresh() {
  try {
    render(await invoke("get_state"));
  } catch (error) {
    showError(String(error));
  }
}

async function refreshDevices() {
  try {
    render(await invoke("refresh_devices"));
  } catch (error) {
    showError(String(error));
  }
}

// The audio driver (macOS): asked when the window opens, never polled. An
// install or removal shows the administrator prompt, which hides the
// window; the state is read again when it comes back.
let removeArmed = null;
function renderDriver(d) {
  const card = $("driver");
  const shown = d && d.state !== "unsupported" && !(d.state === "notBundled" && d.installed);
  card.hidden = !shown;
  if (!shown) return;
  const texts = {
    missing: ["Audio driver not installed",
      "Needed for the \u201ciPhone (Mac Audio Bridge)\u201d output and the iPhone Mic input. Installing asks for an administrator password; sound stops for a few seconds."],
    outdated: [`Audio driver update: ${d.installed} \u2192 ${d.bundled}`,
      "Asks for an administrator password; sound stops for a few seconds while Core Audio restarts."],
    current: [`Audio driver ${d.installed}`, ""],
    notBundled: ["Audio driver not installed",
      "This build carries no driver: install it from the Audio Suite release (or apple/mac-audio-bridge/scripts/install-driver.sh in a checkout)."],
  };
  const [headline, detail] = texts[d.state] ?? ["Audio driver", ""];
  $("driver-headline").textContent = headline;
  $("driver-detail").textContent = detail;
  $("driver-detail").hidden = !detail;
  card.dataset.state = d.state;
  $("driver-dot").className = `dot ${d.state === "current" ? "ok" : d.state === "outdated" ? "warn" : "bad"}`;
  const install = $("driver-install");
  install.hidden = !d.canInstall;
  install.textContent = d.state === "outdated" ? "Update" : "Install";
  install.disabled = false;
  $("driver-remove").hidden = !d.canRemove;
  disarmRemove();
}
function disarmRemove() {
  clearTimeout(removeArmed);
  removeArmed = null;
  $("driver-remove").textContent = "Remove";
}
async function refreshDriver() {
  try {
    renderDriver(await invoke("get_driver"));
  } catch (error) {
    showError(String(error));
  }
}
async function driverAction(command) {
  try {
    renderDriver(await invoke(command));
  } catch (error) {
    showError(String(error));
  }
}

function startPolling() {
  if (pollTimer) return;
  // The device list is cached in Rust; look again whenever the window opens.
  refreshDevices();
  refreshDriver();
  pollTimer = setInterval(refresh, 1000);
}

function stopPolling() {
  clearInterval(pollTimer);
  pollTimer = null;
  setMicMeter(false);
}

// Tabs.
for (const tab of document.querySelectorAll("[role=tab]")) {
  tab.addEventListener("click", () => {
    for (const other of document.querySelectorAll("[role=tab]")) {
      const selected = other === tab;
      other.setAttribute("aria-selected", String(selected));
      $(`panel-${other.dataset.panel}`).hidden = !selected;
    }
  });
}

// Sender controls.
$("send-toggle").addEventListener("click", () => {
  if (state?.sender.running) call("stop_sending");
  else call("start_sending", { device: $("device").value || null });
});
$("device").addEventListener("change", (e) => call("set_capture_device", { device: e.target.value || null }));
$("receiver").addEventListener("change", (e) => call("select_receiver", { receiver: e.target.value || null }));
$("quality").addEventListener("change", (e) => call("set_quality", { quality: e.target.value }));
$("mute").addEventListener("click", () => call("set_sender_muted", { muted: !state?.sender.muted }));
$("manual-address").addEventListener("input", (e) => {
  e.target.dataset.dirty = "1";
  e.target.removeAttribute("aria-invalid");
});
$("manual-address").addEventListener("keydown", (e) => {
  if (e.key === "Enter") useManualAddress();
  else if (e.key === "Escape") resetManualAddress();
});
$("manual-address").addEventListener("blur", (e) => {
  // Not when the whole window lost focus (typing resumes on return), nor
  // when focus moves to Use, which applies what was typed.
  if (!document.hasFocus() || e.relatedTarget === $("manual-use")) return;
  if (e.target.dataset.dirty) resetManualAddress();
});
// A click on Use keeps the focus in the field (WebKit does not focus
// buttons on click), so the blur above cannot reset the text first.
$("manual-use").addEventListener("mousedown", (e) => e.preventDefault());
$("manual-use").addEventListener("click", useManualAddress);
// Focus that reached Use from the field (keyboard) and moves on elsewhere.
$("manual-use").addEventListener("blur", (e) => {
  if (!document.hasFocus() || e.relatedTarget === $("manual-address")) return;
  if ($("manual-address").dataset.dirty) resetManualAddress();
});
$("manual-back").addEventListener("click", () => {
  resetManualAddress();
  call("use_receivers");
});
$("media-control").addEventListener("change", (e) => call("set_media_control", { enabled: e.target.checked }));
$("follow-output").addEventListener("change", (e) => call("set_follow_output", { enabled: e.target.checked }));
$("follow-switch").addEventListener("click", (e) => call(e.target.dataset.action));
$("follow-resume").addEventListener("click", () => call("resume_streaming"));

function slider(id, name, command) {
  const input = $(id);
  input.addEventListener("input", () => {
    dragging = name;
    $(`${id}-value`).textContent = `${input.value}%`;
  });
  input.addEventListener("change", async () => {
    await call(command, { volume: Number(input.value) / 100 });
    dragging = null;
  });
}
slider("send-volume", "send", "set_sender_volume");
slider("recv-volume", "recv", "set_receiver_volume");

// Receiver controls.
$("recv-toggle").addEventListener("click", () => {
  const r = state?.receiver;
  if (r?.running && (!selectedMac || selectedMac === r.mac)) call("stop_receiving");
  else call("start_receiving", { mac: selectedMac });
});
$("latency").addEventListener("change", (e) => call("set_latency", { latency: e.target.value }));

// Audio driver.
$("driver-install").addEventListener("click", (e) => {
  e.target.disabled = true;
  driverAction("install_driver");
});
// Removal takes a second click within 4 s.
$("driver-remove").addEventListener("click", () => {
  if (!removeArmed) {
    $("driver-remove").textContent = "Click again to remove";
    removeArmed = setTimeout(disarmRemove, 4000);
    return;
  }
  disarmRemove();
  driverAction("remove_driver");
});

// App.
$("login").addEventListener("change", (e) => call("set_launch_at_login", { enabled: e.target.checked }));
function applyBluetoothIdle() {
  call("set_bt_idle", { enabled: $("bt-idle").checked, minutes: Number($("bt-idle-minutes").value) });
}
$("bt-idle").addEventListener("change", applyBluetoothIdle);
$("bt-idle-minutes").addEventListener("change", applyBluetoothIdle);
$("quit").addEventListener("click", () => invoke("quit"));

// Poll only while the window is shown (Rust emits this on show; a window
// shown before this script ran is caught by the visibility check).
listen("popover-shown", startPolling);
window.__TAURI__.window.getCurrentWindow().isVisible().then((visible) => { if (visible) startPolling(); });
window.addEventListener("blur", stopPolling);
window.addEventListener("focus", startPolling);
