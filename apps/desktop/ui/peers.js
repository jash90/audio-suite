// The "Devices" tab: handing Bluetooth devices over between the user's
// Macs. Renders PeersView from the Rust side (suite_desktop_core::peers)
// and calls the peer_* commands. Kept apart from app.js (own scope).
"use strict";

(() => {
  const { invoke } = window.__TAURI__.core;
  const byId = (id) => document.getElementById(id);
  const panel = byId("panel-peers");
  let view = null;
  let busy = false;

  function report(error) {
    const message = String(error);
    if (typeof showError === "function") showError(message);
    else console.error(message);
  }

  // True when the command worked.
  async function call(command, args = {}) {
    if (busy) return false;
    busy = true;
    try {
      render(await invoke(command, args));
      return true;
    } catch (error) {
      report(error);
      return false;
    } finally {
      busy = false;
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
    fill(byId("peer-devices"), v.devices, v.computers.length ? "No paired Bluetooth devices." : "Pair a Mac to move devices.", (d) => {
      const li = el("li");
      li.append(el("span", "name", d.name), el("span", "where", d.location));
      if (d.actions.length) {
        const actions = el("span", "actions");
        for (const a of d.actions) {
          actions.append(button(a.label, () => call("peer_move", { address: d.address, computer: a.computer, plan: a.plan })));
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
    fill(byId("peer-computers"), v.computers, "No Mac paired yet.", (c) => {
      const li = el("li");
      const dot = el("span", `dot ${c.state === "online" ? "ok" : c.state === "connecting" ? "warn" : ""}`);
      li.append(dot, el("span", "name", c.name));
      // Two clicks: a dialog would take the focus and hide the popover.
      const forget = button("Forget", () => {
        if (forget.dataset.armed) call("peer_forget", { computer: c.id });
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
    byId("peer-enabled").checked = next.enabled;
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

  async function refresh() {
    if (busy || panel.hidden || !document.hasFocus()) return;
    try {
      render(await invoke("peer_state"));
    } catch (error) {
      report(error);
    }
  }

  byId("peer-detail").dataset.idle = byId("peer-detail").textContent;
  byId("peer-enabled").addEventListener("change", (e) => call("peer_set_enabled", { enabled: e.target.checked }));
  byId("peer-pair").addEventListener("click", () => call("peer_start_pairing"));
  byId("peer-cancel").addEventListener("click", () => call("peer_cancel_pairing"));

  function join() {
    const input = byId("peer-join-code");
    const target = byId("peer-join-target");
    const computer = target.hidden ? null : target.value || null;
    call("peer_join", { code: input.value, computer }).then((ok) => {
      if (ok) input.value = "";
    });
  }
  byId("peer-join").addEventListener("click", join);
  byId("peer-join-code").addEventListener("keydown", (e) => { if (e.key === "Enter") join(); });

  // Read the device list again whenever the tab is opened.
  byId("tab-peers").addEventListener("click", () => {
    if (view?.ready) call("peer_refresh");
    else refresh();
  });
  setInterval(refresh, 1000);
})();
