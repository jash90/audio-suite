// The "Devices" tab: handing Bluetooth devices over between the user's
// Macs. Renders PeersView from the Rust side (suite_desktop_core::handoff)
// and calls the peer_* commands. Kept apart from app.js (own scope).
"use strict";

(() => {
  const { invoke } = window.__TAURI__.core;
  const byId = (id) => document.getElementById(id);
  const panel = byId("panel-peers");
  let view = null;
  // Commands in flight, by what they act on: another action is not held
  // up by a pairing that takes seconds, and a second click on the same
  // one is not sent twice (its control is disabled meanwhile).
  const running = new Set();
  // A command's reply is the state after it ran, so it always shows and
  // retires the polls still in flight; a poll shows only if it went out
  // after everything shown so far.
  let sent = 0;
  let shown = 0;

  function report(error) {
    const message = String(error);
    if (typeof showError === "function") showError(message);
    else console.error(message);
  }

  async function fetchView(command, args, poll = false) {
    const seq = ++sent;
    const next = await invoke(command, args);
    if (poll && seq <= shown) return;
    shown = poll ? seq : sent;
    render(next);
  }

  // True when the command worked. `key` names what it acts on; `control`
  // is disabled while it runs.
  async function call(command, args = {}, key = command, control = null) {
    if (running.has(key)) return false;
    running.add(key);
    if (control) control.disabled = true;
    try {
      await fetchView(command, args);
      return true;
    } catch (error) {
      report(error);
      return false;
    } finally {
      running.delete(key);
      if (control) control.disabled = false;
    }
  }

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function button(label, onClick) {
    const b = el("button", "small", label);
    b.addEventListener("click", onClick);
    return b;
  }

  // Replaces a list's items only when the content changed (no flicker,
  // no lost clicks between polls).
  function fill(list, items, empty, make) {
    const key = JSON.stringify(items);
    if (list.dataset.key === key) return;
    list.dataset.key = key;
    list.replaceChildren();
    if (!items.length) {
      list.append(el("li", "empty", empty));
      return;
    }
    for (const item of items) list.append(make(item));
  }

  function renderDevices(v) {
    fill(byId("peer-devices"), v.devices, v.computers.length ? "No paired Bluetooth devices." : "Pair a Mac or iPhone to move devices.", (d) => {
      const li = el("li");
      li.append(el("span", "name", d.name), el("span", "where", d.location));
      if (d.actions.length) {
        const actions = el("span", "actions");
        for (const a of d.actions) {
          const move = button(a.label, () => call("peer_move", { address: d.address, computer: a.computer, plan: a.plan }, `move:${d.address}`, move));
          actions.append(move);
        }
        li.append(actions);
      }
      return li;
    });
    const hint = byId("peer-devices-hint");
    hint.textContent = v.devicesError ? `Bluetooth: ${v.devicesError}` : "";
    hint.hidden = !v.devicesError;
  }

  function renderComputers(v) {
    fill(byId("peer-computers"), v.computers, "No Mac or iPhone paired yet.", (c) => {
      const li = el("li");
      const dot = el("span", `dot ${c.state === "online" ? "ok" : c.state === "connecting" ? "warn" : ""}`);
      li.append(dot, el("span", "name", c.name));
      // Two clicks: a dialog would take the focus and hide the popover.
      const forget = button("Forget", () => {
        if (forget.dataset.armed) call("peer_forget", { computer: c.id }, `forget:${c.id}`, forget);
        else {
          forget.dataset.armed = "1";
          forget.textContent = "Forget? Click again";
        }
      });
      forget.classList.add("forget");
      li.append(forget);
      li.append(el("span", "where", c.detail));
      return li;
    });

    const pairing = Boolean(v.pairingCode);
    byId("peer-pairing").hidden = !pairing;
    byId("peer-pair").hidden = pairing;
    if (pairing) {
      byId("peer-code").textContent = v.pairingCode;
      byId("peer-seconds").textContent = `Valid for ${v.pairingSeconds} s, one try.`;
    }

    const target = byId("peer-join-target");
    const options = v.joinable.map((c) => ({ value: c.id, label: c.name }));
    const key = JSON.stringify(options);
    if (target.dataset.key !== key) {
      const keep = target.value;
      target.replaceChildren(...options.map((o) => new Option(o.label, o.value)));
      target.dataset.key = key;
      if (options.some((o) => o.value === keep)) target.value = keep;
    }
    target.hidden = options.length < 2;
  }

  function renderActivity(v) {
    fill(byId("peer-activity"), v.activity, "Nothing moved yet.", (a) => el("li", a.state, a.text));
  }

  function render(next) {
    view = next;
    // Not while a switch is in flight: the click is the newer truth.
    if (!running.has("enable")) byId("peer-enabled").checked = next.enabled;
    const dot = byId("peer-dot");
    dot.className = `dot ${next.ready ? "ok" : next.enabled ? (next.error ? "bad" : "warn") : ""}`;
    byId("peer-headline").textContent = next.status;
    const detail = next.error || next.notice || (next.ready ? "" : byId("peer-detail").dataset.idle);
    byId("peer-detail").textContent = detail || "";
    byId("peer-body").hidden = !next.ready;
    if (!next.ready) return;
    renderDevices(next);
    renderComputers(next);
    renderActivity(next);
  }

  // Polls keep going while a command runs (a pairing takes seconds), but
  // not two at once.
  async function refresh() {
    if (running.has("peer_state") || panel.hidden || !document.hasFocus()) return;
    running.add("peer_state");
    try {
      await fetchView("peer_state", {}, true);
    } catch (error) {
      report(error);
    } finally {
      running.delete("peer_state");
    }
  }

  byId("peer-detail").dataset.idle = byId("peer-detail").textContent;
  const enabled = byId("peer-enabled");
  enabled.addEventListener("change", () => {
    call("peer_set_enabled", { enabled: enabled.checked }, "enable", enabled).then((ok) => {
      // A failed switch goes back to what the app has.
      if (!ok && view) enabled.checked = view.enabled;
    });
  });
  byId("peer-pair").addEventListener("click", () => call("peer_start_pairing", {}, "pairing", byId("peer-pair")));
  byId("peer-cancel").addEventListener("click", () => call("peer_cancel_pairing", {}, "pairing", byId("peer-cancel")));

  function join() {
    const input = byId("peer-join-code");
    const target = byId("peer-join-target");
    const computer = target.hidden ? null : target.value || null;
    call("peer_join", { code: input.value, computer }, "join", byId("peer-join")).then((ok) => {
      if (ok) input.value = "";
    });
  }
  byId("peer-join").addEventListener("click", join);
  byId("peer-join-code").addEventListener("keydown", (e) => { if (e.key === "Enter") join(); });

  // Read the device list again whenever the tab is opened.
  byId("tab-peers").addEventListener("click", () => {
    if (view?.ready) call("peer_refresh", {}, "peer_refresh", null);
    else refresh();
  });
  setInterval(refresh, 1000);
})();
