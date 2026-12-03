// The "Apps" tab: per-app volume, mute and EQ preset. Renders AppsView from
// the Rust side (`get_apps`) and calls its commands. Separate from app.js;
// it shares the tab switching (generic over [role=tab]) and the error line:
// app.js's global showError (6 s auto-hide) and clearError (restores the
// save error), since app.js is loaded first.
"use strict";

(() => {
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;
  const $ = (id) => document.getElementById(id);

  let view = null;
  let timer = null;
  // The key whose slider is being dragged: a poll must not move it back.
  let dragging = null;
  // Rows by key, reused between renders so focus and open menus survive a poll.
  const rows = new Map();

  async function call(command, args = {}) {
    try {
      render(await invoke(command, args));
      clearError();
    } catch (error) {
      showError(String(error));
    }
  }

  const percent = (volume) => Math.round(volume * 100);

  function isNeutral(app) {
    return !app.muted && app.preset === "flat" && percent(app.volume) >= 100;
  }

  function makeRow(app) {
    const li = document.createElement("li");
    li.className = "app";
    li.innerHTML = `
      <div class="line">
        <span class="dot"></span>
        <span class="name"></span>
        <button class="small reset" title="Back to 100 % and Flat">Reset</button>
      </div>
      <div class="line">
        <input type="range" min="0" max="100" step="1" aria-label="Volume">
        <output></output>
        <button class="small mute" aria-pressed="false">Mute</button>
      </div>
      <div class="line">
        <select aria-label="EQ preset"></select>
      </div>
      <p class="error" hidden></p>`;
    const slider = li.querySelector("input");
    const output = li.querySelector("output");
    // Live while dragging, throttled; the final value always goes out on change.
    let last = 0;
    slider.addEventListener("input", () => {
      dragging = app.key;
      output.textContent = `${slider.value} %`;
      const now = Date.now();
      if (now - last > 60) {
        last = now;
        call("set_app_volume", { key: app.key, volume: slider.value / 100 });
      }
    });
    slider.addEventListener("change", () => {
      dragging = null;
      call("set_app_volume", { key: app.key, volume: slider.value / 100 });
    });
    li.querySelector(".mute").addEventListener("click", (event) => {
      const muted = event.currentTarget.getAttribute("aria-pressed") !== "true";
      call("set_app_muted", { key: app.key, muted });
    });
    li.querySelector("select").addEventListener("change", (event) => {
      call("set_app_preset", { key: app.key, preset: event.currentTarget.value });
    });
    li.querySelector(".reset").addEventListener("click", () => call("reset_app", { key: app.key }));
    return li;
  }

  function updateRow(li, app, presets) {
    li.querySelector(".name").textContent = app.name;
    li.querySelector(".name").title = app.key;
    const dot = li.querySelector(".dot");
    dot.className = `dot${app.error ? " bad" : app.processing ? " ok" : app.playing ? " warn" : ""}`;
    dot.title = app.error ? "Not processed" : app.processing ? "Processed" : app.playing ? "Playing" : "Silent";
    if (dragging !== app.key) {
      li.querySelector("input").value = percent(app.volume);
      li.querySelector("output").textContent = `${percent(app.volume)} %`;
    }
    const mute = li.querySelector(".mute");
    mute.setAttribute("aria-pressed", String(app.muted));
    mute.textContent = app.muted ? "Muted" : "Mute";
    const select = li.querySelector("select");
    const key = JSON.stringify(presets);
    if (select.dataset.key !== key) {
      select.replaceChildren(...presets.map((p) => new Option(p.label, p.id)));
      select.dataset.key = key;
    }
    select.value = app.preset;
    li.querySelector(".reset").hidden = isNeutral(app);
    const error = li.querySelector(".error");
    error.textContent = app.error ?? "";
    error.hidden = !app.error;
  }

  function render(next) {
    view = next;
    $("tab-apps").hidden = !view.supported;
    if (!view.supported) {
      if (!$("panel-apps").hidden) $("tab-send").click();
      return;
    }
    $("apps-notice").textContent = view.notice ?? "";
    $("apps-notice").hidden = !view.notice;
    $("apps-retry").hidden = !view.needsRetry;

    const list = $("apps-list");
    const keys = new Set(view.apps.map((a) => a.key));
    for (const [key, li] of rows) {
      if (!keys.has(key)) {
        li.remove();
        rows.delete(key);
      }
    }
    for (const app of view.apps) {
      let li = rows.get(app.key);
      if (!li) {
        li = makeRow(app);
        rows.set(app.key, li);
      }
      updateRow(li, app, view.presets);
      list.append(li); // keeps the server's order
    }
    list.querySelector(".empty")?.toggleAttribute("hidden", view.apps.length > 0);
  }

  async function refresh() {
    try {
      render(await invoke("get_apps"));
    } catch (error) {
      // The section stays as it was; app.js shows the core's errors.
    }
  }

  function start() {
    if (timer) return;
    refresh();
    timer = setInterval(refresh, 1000);
  }

  function stop() {
    clearInterval(timer);
    timer = null;
  }

  $("apps-retry").addEventListener("click", () => call("retry_apps"));

  listen("popover-shown", start);
  window.__TAURI__.window.getCurrentWindow().isVisible().then((visible) => { if (visible) start(); });
  window.addEventListener("blur", stop);
  window.addEventListener("focus", start);
  refresh();
})();
