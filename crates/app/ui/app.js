// The TwinKeep window. It holds no state of its own beyond what is on
// screen: it asks the app for a snapshot, draws it, and asks again whenever
// the app says something changed.
//
// The jobs view is one row per job, each with a lane of time: the runs it
// made, the run under way and the runs it is due to make. The job picked in
// the list is shown in full underneath, with its log and its settings.

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);

/** Builds an element. `props` are set as properties, `on*` as listeners. */
function h(tag, props = {}, ...children) {
  const el = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (key.startsWith("on")) el.addEventListener(key.slice(2), value);
    else if (key === "class") el.className = value;
    else if (key === "style") el.style.cssText = value;
    else if (key in el) el[key] = value;
    else el.setAttribute(key, value);
  }
  el.append(...children.filter((c) => c !== null && c !== undefined && c !== false));
  return el;
}

/** A button with its keyboard shortcut shown beside the label. */
function keyed(label, key, props = {}) {
  return h("button", { ...props, "aria-keyshortcuts": key }, label, h("kbd", { "aria-hidden": "true" }, key));
}

let snapshot = {
  jobs: [],
  activity: [],
  paused: false,
  config_path: "",
  load_error: null,
  settings: null,
};

async function refresh() {
  snapshot = await invoke("snapshot");
  render();
  loadTimeline();
}

/** Runs a command and shows its error, if any, in the page banner. */
async function act(command, args) {
  try {
    await invoke(command, args);
  } catch (error) {
    showError(String(error));
  }
}

function showError(message) {
  const banner = $("banner-error");
  banner.textContent = message;
  banner.hidden = false;
}

// ------------------------------------------------------------------ words

function describeTrigger(trigger) {
  switch (trigger.type) {
    case "manual":
      return "Runs by hand";
    case "realtime":
      return trigger.rescan_secs
        ? `Real-time, plus a check every ${duration(trigger.rescan_secs)}`
        : "Real-time";
    case "interval":
      return `Every ${duration(trigger.every_secs)}`;
    case "cron": {
      const daily = parseDaily(trigger.expression);
      return daily ? `Daily at ${daily}` : `Schedule: ${trigger.expression}`;
    }
  }
  return "";
}

function duration(secs) {
  const unit = (n, word) => `${n} ${word}${n === 1 ? "" : "s"}`;
  if (secs % 3600 === 0) return unit(secs / 3600, "hour");
  if (secs % 60 === 0) return unit(secs / 60, "minute");
  return unit(secs, "second");
}

/** "0 30 2 * * *" -> "02:30", or null when it is not a plain daily time. */
function parseDaily(expression) {
  const m = /^0 (\d{1,2}) (\d{1,2}) \* \* \*$/.exec(expression.trim());
  if (!m || +m[1] > 59 || +m[2] > 23) return null;
  return `${m[2].padStart(2, "0")}:${m[1].padStart(2, "0")}`;
}

const plural = (n, word) => `${n.toLocaleString()} ${word}${n === 1 ? "" : "s"}`;

/** "2026-11-11 16:02:10" (local time) -> milliseconds, or NaN. */
const parseAt = (at) => new Date(String(at).replace(" ", "T")).getTime();

/** "2026-11-11 16:02:10" (local time) -> "5 minutes ago". */
function ago(at) {
  const then = parseAt(at);
  if (Number.isNaN(then)) return at;
  const secs = Math.max(0, Math.round((Date.now() - then) / 1000));
  if (secs < 60) return "Just now";
  if (secs < 3600) return `${plural(Math.floor(secs / 60), "minute")} ago`;
  if (secs < 86400) return `${plural(Math.floor(secs / 3600), "hour")} ago`;
  return `${plural(Math.floor(secs / 86400), "day")} ago`;
}

/** A short "12m", "3h", "2d" for a span of milliseconds. */
function span(ms) {
  const mins = Math.max(0, Math.round(ms / 60000));
  if (mins < 60) return `${mins}m`;
  if (mins < 60 * 36) return `${Math.round(mins / 60)}h`;
  return `${Math.round(mins / 1440)}d`;
}

const pad2 = (n) => String(n).padStart(2, "0");
const clock = (ms) => { const d = new Date(ms); return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`; };
const DAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
function dayName(ms) {
  const d = new Date(ms), today = new Date();
  const days = Math.round((new Date(d.getFullYear(), d.getMonth(), d.getDate()) - new Date(today.getFullYear(), today.getMonth(), today.getDate())) / 86400000);
  if (days === 0) return "today";
  if (days === -1) return "yesterday";
  if (days === 1) return "tomorrow";
  return `${DAYS[d.getDay()]} ${d.getDate()}`;
}
const when = (ms) => `${dayName(ms)} ${clock(ms)}`;

function size(bytes) {
  const units = ["bytes", "KB", "MB", "GB", "TB"];
  let n = bytes;
  let unit = 0;
  while (n >= 1024 && unit < units.length - 1) {
    n /= 1024;
    unit += 1;
  }
  if (unit === 0) return plural(bytes, "byte");
  return `${n >= 100 ? Math.round(n) : n.toFixed(1)} ${units[unit]}`;
}

function formatRate(kbps) {
  return kbps >= 1000 ? `${+(kbps / 1000).toFixed(1)} MB/s` : `${kbps} KB/s`;
}

/** What the job will do next, as the second half of its status. */
function nextUp(job) {
  switch (job.trigger.type) {
    case "manual":
      return "Runs when you start it.";
    case "realtime":
      return "Watching for changes.";
    case "interval":
      return `Runs every ${duration(job.trigger.every_secs)}.`;
    case "cron": {
      const daily = parseDaily(job.trigger.expression);
      return daily ? `Runs daily at ${daily}.` : "Runs on its schedule.";
    }
  }
  return "";
}

/** How the job stands, as one word for the glyphs and colours. */
function standing({ job, running, last, retry }) {
  if (running) return "busy";
  if (!job.enabled) return "off";
  if (retry || (last && !last.ok)) return "bad";
  if (last) return "good";
  return "new";
}

/** The job's state in words. `full` adds the buttons that go with it. */
function statusLine({ job, running, last, retry }, full = false) {
  if (running) return h("div", { class: "status busy" }, "Running now…");
  if (!job.enabled) return h("div", { class: "status" }, "Turned off. Runs only when you start it.");
  if (retry) {
    // A real-time job that keeps failing waits longer each time, so one
    // fault cannot make it run in a loop.
    return h(
      "div",
      { class: "status bad" },
      `Failed ${retry.failures} time${retry.failures === 1 ? "" : "s"} in a row. ` +
        `Waiting before the next try, at ${retry.at}.`,
    );
  }
  if (last && !last.ok) {
    // The engine refuses to run when a side has emptied, or when a new
    // two-way job finds files on both sides. Offer the override.
    const blocked = /run with force/.test(last.text);
    return h(
      "div",
      { class: "status bad" },
      `Needs attention: ${last.text.replace(", or run with force to go ahead", "")}`,
      full &&
        blocked &&
        h(
          "button",
          {
            onclick: () =>
              confirmThen(
                `Run "${job.name}" anyway?`,
                /both folders already have files/.test(last.text)
                  ? "Both folders have files and the job has not synced them before. Every file " +
                    "that differs will be treated as a conflict: the newer copy wins and the other " +
                    "is kept beside it. Only continue if you mean to merge the two folders."
                  : "One side looks empty. Running will delete the matching files on the other side. " +
                    "Only continue if the folder really is meant to be empty.",
                "Run anyway",
                () => act("run_now", { name: job.name, force: true }),
              ),
          },
          "Run anyway",
        ),
    );
  }
  if (snapshot.paused && job.trigger.type !== "manual") {
    return h("div", { class: "status warn" }, "Paused. Will not run on its own until syncing is resumed.");
  }
  if (last) return h("div", { class: "status good" }, `Up to date. ${nextUp(job)}`);
  return h("div", { class: "status" }, `Not run yet. ${nextUp(job)}`);
}

// ---------------------------------------------------------------- drawing

/** Name of the job shown in full, and its place in the list. */
let selected = null;
let selectedIndex = 0;

const selectedView = () => snapshot.jobs.find((view) => view.job.name === selected) ?? null;

function render() {
  $("config-path").textContent = snapshot.config_path;
  $("banner-paused").hidden = !snapshot.paused;
  $("pause").textContent = snapshot.paused ? "Resume syncing" : "Pause syncing";
  $("pause").setAttribute("aria-pressed", String(snapshot.paused));
  document.body.classList.toggle("paused", snapshot.paused);
  if (snapshot.load_error) {
    showError(
      `The config file could not be read, so no jobs are loaded and nothing will be saved. ` +
        `Fix or remove ${snapshot.config_path}, then restart. (${snapshot.load_error})`,
    );
  }

  renderPrefs();

  // The selected job follows a rename by keeping its place in the list.
  const names = snapshot.jobs.map((view) => view.job.name);
  if (!names.includes(selected)) {
    selected = names[Math.min(selectedIndex, names.length - 1)] ?? null;
    showLogOf(selected);
  }
  selectedIndex = Math.max(0, names.indexOf(selected));

  for (const name of stopping) {
    if (!snapshot.jobs.some((view) => view.job.name === name && view.running)) stopping.delete(name);
  }

  const none = snapshot.jobs.length === 0;
  $("view-jobs").classList.toggle("none", none);
  for (const id of ["log", "inspector", "job-detail"]) $(id).hidden = none;
  document.querySelector("#view-jobs .overview").hidden = none;
  document.querySelector("#view-jobs .detail").hidden = none;
  $("no-jobs").hidden = !none;
  $("job-count").textContent = plural(snapshot.jobs.length, "job");
  $("jobs").replaceChildren(...snapshot.jobs.map(jobRow));
  renderDetail();
  renderInspector();
  drawLanes();
  renderStatusBar();
  renderActivity();
}

function glyphFor(view) {
  switch (standing(view)) {
    case "busy":
      return view.progress && view.progress.phase !== "scanning" ? `${view.progress.percent}%` : "●";
    case "off":
      return "off";
    case "bad":
      return "✕";
    case "good":
      return "✓";
  }
  return "–";
}

function jobRow(view, index) {
  const { job } = view;
  const isSelected = job.name === selected;
  const state = standing(view);
  const glyph = h("span", { class: `glyph g-${state}` }, glyphFor(view));
  glyph.dataset.job = job.name;
  const row = h(
    "article",
    {
      class: `job${job.enabled ? "" : " off"}${isSelected ? " selected" : ""}`,
      role: "listitem",
      tabIndex: 0,
      "aria-current": String(isSelected),
      onclick: (event) => {
        if (!event.target.closest("button, input, label")) select(job.name);
      },
      onkeydown: (event) => {
        if (event.target === row && (event.key === "Enter" || event.key === " ")) {
          event.preventDefault();
          select(job.name);
        }
      },
    },
    h(
      "div",
      { class: "label" },
      h("span", { class: "ix", "aria-hidden": "true" }, String(index + 1)),
      h("h3", {}, job.name),
      statusLine(view),
      glyph,
    ),
    h("div", { class: "lane-cell" }),
  );
  row.dataset.name = job.name;
  return row;
}

function select(name) {
  if (selected === name) return;
  selected = name;
  for (const row of document.querySelectorAll(".job")) {
    const on = row.dataset.name === name;
    row.classList.toggle("selected", on);
    row.setAttribute("aria-current", String(on));
  }
  selectedIndex = Math.max(0, snapshot.jobs.findIndex((view) => view.job.name === name));
  renderDetail();
  renderInspector();
  showLogOf(name);
}

/** Moves the selection up or down the list, keeping it in view. */
function step(by) {
  const n = snapshot.jobs.length;
  if (!n) return;
  const next = snapshot.jobs[(selectedIndex + by + n) % n].job.name;
  select(next);
  const row = [...document.querySelectorAll(".job")].find((el) => el.dataset.name === next);
  row?.scrollIntoView({ block: "nearest" });
}

// The selected job, in full.
function renderDetail() {
  const view = selectedView();
  const box = $("job-detail");
  if (!view) return box.replaceChildren();
  const { job, running, last, retry } = view;
  const twoWay = job.mode === "two-way";

  let figure;
  if (running) {
    const p = view.progress;
    figure = h("div", { class: "fig busy" }, p && p.phase !== "scanning" ? `${p.percent}%` : "…");
    figure.dataset.job = job.name;
    figure.classList.add("hero-pct");
  } else if (retry) {
    figure = h("div", { class: "fig bad" }, `${retry.failures}×`, h("small", {}, "failed"));
  } else if (last && !last.ok && job.enabled) {
    figure = h("div", { class: "fig bad" }, "!");
  } else if (!job.enabled) {
    figure = h("div", { class: "fig off" }, "off");
  } else if (last) {
    figure = h("div", { class: "fig" }, span(Date.now() - parseAt(last.at)), h("small", {}, "since the last run"));
  } else {
    figure = h("div", { class: "fig off" }, "—");
  }

  const due = nextDue(job.name);
  const rest = h(
    "div",
    { class: "state-rest" },
    running ? progressBlock(view) : statusLine(view, true),
    !running && due && job.enabled && h("small", { class: "due" }, `Next run ${when(due)}${snapshot.paused ? ", once syncing is resumed" : ""}.`),
  );

  box.replaceChildren(
    h(
      "div",
      { class: "crumb" },
      h("span", {}, twoWay ? "Two-way sync" : "One-way backup"),
      h("span", {}, describeTrigger(job.trigger)),
      h("span", {}, job.copy === "delta" ? "Delta copies" : "Whole-file copies"),
    ),
    h(
      "div",
      { class: "hero-title" },
      h("h2", { id: "detail-name" }, job.name),
      h(
        "label",
        { class: "switch", title: "When off, the job does not run on its own" },
        h("input", {
          type: "checkbox",
          checked: job.enabled,
          onchange: (e) => act("set_enabled", { name: job.name, enabled: e.target.checked }),
        }),
        "On",
      ),
    ),
    h(
      "div",
      { class: "route" },
      h("span", { class: "path" }, job.source),
      h("span", { class: "arrow", title: twoWay ? "both ways" : "one way" }, twoWay ? "◀──▶" : "──▶"),
      h("span", { class: "path" }, job.destination),
    ),
    h("div", { class: "state" }, figure, rest),
    h(
      "div",
      { class: "acts" },
      running
        ? keyed(stopping.has(job.name) ? "Stopping…" : "Stop", "S", {
            class: "stop",
            disabled: stopping.has(job.name),
            title: "Stops after the file it is on. The rest is left for the next run.",
            onclick: () => stopJob(job.name),
          })
        : keyed("Run now", "R", { onclick: () => act("run_now", { name: job.name, force: false }) }),
      keyed("Preview", "V", { onclick: () => openPreview(job) }),
      keyed("Catalogue", "C", { onclick: () => openCatalogue(job) }),
      keyed("Edit", "E", { onclick: () => openEditor(job) }),
    ),
  );
}

/** Jobs asked to stop that have not finished yet. */
const stopping = new Set();

async function stopJob(name) {
  stopping.add(name);
  renderDetail();
  await act("stop_job", { name });
}

function fact(title, id, lines) {
  return h(
    "section",
    { class: `fact ${id}` },
    h("h4", {}, title),
    h("ul", {}, ...lines.map((line) => (typeof line === "string" ? h("li", {}, line) : line))),
  );
}

function lastRunFact(last) {
  if (!last) return fact("Last run", "last-run", [h("li", { class: "muted" }, "Not run yet")]);
  // Logs written before runs were counted have no figures: fall back on
  // what the entry says.
  const errors =
    last.errors || (last.ok ? 0 : Math.max(1, last.details.filter((d) => d.startsWith("Failed:")).length));
  return fact("Last run", "last-run", [
    h("li", { title: last.at }, ago(last.at)),
    plural(last.changes ?? 0, "change"),
    h("li", { class: errors ? "bad" : "" }, plural(errors, "error")),
  ]);
}

function folderFact(job, folder) {
  const title = `Size of ${job.source}, leaving out anything the job does not sync`;
  let lines;
  if (!folder) lines = [h("li", { class: "muted" }, "Measuring…")];
  else if (!folder.stats) lines = [h("li", { class: "bad", title: folder.error ?? "" }, "Cannot be read")];
  else {
    lines = [size(folder.stats.bytes), plural(folder.stats.files, "file"), plural(folder.stats.folders, "folder")];
    if (folder.stats.unreadable) {
      lines.push(h("li", { class: "bad" }, `${folder.stats.unreadable.toLocaleString()} not readable`));
    }
  }
  const section = fact("Folder", "folder", lines);
  section.title = title;
  return section;
}

/** The options that are on for the job. */
function optionList(job) {
  const twoWay = job.mode === "two-way";
  const items = [
    [job.archive.enabled, job.archive.retention_days ? `Old versions kept ${job.archive.retention_days} days` : "Old versions kept"],
    [job.propagate_deletes, "Deletions mirrored"],
    [job.max_delete_percent != null, job.max_delete_percent != null ? `Deletion limit ${job.max_delete_percent}%` : "Deletion limit"],
    [Boolean(job.verify), "Checksum verify"],
    [Boolean(job.compare_contents), "Compare contents"],
  ];
  if (!twoWay) {
    items.push([Boolean(job.snapshot?.enabled), job.snapshot?.enabled ? `Destination snapshot, full check every ${job.snapshot.full_scan_hours} hours` : "Destination snapshot"]);
  }
  items.push([job.bandwidth_limit_kbps != null, job.bandwidth_limit_kbps != null ? `At most ${formatRate(job.bandwidth_limit_kbps)}` : "Bandwidth limit"]);
  const on = items.filter(([isOn]) => isOn);
  if (!on.length) return h("p", { class: "flags-none muted" }, "No extra options");
  return h("ul", { class: "flags" }, ...on.map(([, text]) => h("li", { class: "on" }, text)));
}

function renderInspector() {
  const view = selectedView();
  const box = $("inspector");
  if (!view) return box.replaceChildren();
  const { job, last, folder } = view;
  // Direction, trigger and copy method are in the line above the job's
  // name, so only what is not shown there is listed here.
  const rows = [];
  if (job.include?.length) rows.push(["Only", job.include.join(", ")]);
  if (job.exclude?.length) rows.push(["Leaves out", job.exclude.join(", ")]);
  if (job.archive.enabled && job.archive.path) rows.push(["Archive", job.archive.path]);
  box.replaceChildren(
    h("div", { class: "sect first" }, h("div", { class: "ph" }, h("span", { class: "cap" }, "Figures")), h("div", { class: "facts" }, lastRunFact(last), folderFact(job, folder))),
    h("div", { class: "sect" }, h("div", { class: "ph" }, h("span", { class: "cap" }, "Options"), h("span", { class: "muted small-note" }, "E to edit")), optionList(job)),
    ...(rows.length
      ? [h("div", { class: "sect" }, h("div", { class: "ph" }, h("span", { class: "cap" }, "Filters")), h("dl", { class: "kv" }, ...rows.flatMap(([k, v]) => [h("dt", {}, k), h("dd", { class: "mono" }, v)])))]
      : []),
  );
}

function renderStatusBar() {
  const mode = $("status-mode");
  mode.textContent = snapshot.paused ? "Paused" : "Syncing";
  mode.classList.toggle("paused", snapshot.paused);
  const running = snapshot.jobs.filter((v) => v.running).length;
  const max = snapshot.settings?.max_parallel_jobs;
  $("status-running").textContent = running ? `${running} running${max ? ` · up to ${max} at once` : ""}` : "";
  const failing = snapshot.jobs.filter((v) => standing(v) === "bad").length;
  $("status-failing").textContent = failing ? `${failing} need${failing === 1 ? "s" : ""} attention` : "";
  let soonest = null;
  for (const view of snapshot.jobs) {
    const due = nextDue(view.job.name);
    if (due && (!soonest || due < soonest.due)) soonest = { due, name: view.job.name };
  }
  $("status-next").textContent = soonest && !snapshot.paused ? `next: ${soonest.name} ${when(soonest.due)}` : "";
}

// The bar of a running job. It is rough: it follows the size of the files
// to copy, and stays undecided while the folders are being read.
function progressBlock(view) {
  const block = h(
    "div",
    { class: "progress" },
    h("progress", { max: 100, "aria-label": `Progress of ${view.job.name}` }),
    h(
      "div",
      { class: "progress-text" },
      h("span", { class: "progress-figures" }),
      h("span", { class: "progress-file" }),
    ),
  );
  block.dataset.job = view.job.name;
  paintProgress(block, view.progress);
  return block;
}

function paintProgress(block, progress) {
  const bar = block.querySelector("progress");
  const figures = block.querySelector(".progress-figures");
  const file = block.querySelector(".progress-file");
  if (!progress || progress.phase === "scanning") {
    bar.removeAttribute("value"); // undecided: the bar sweeps instead
    figures.textContent = progress ? "Checking the folders for changes…" : "Starting…";
    file.textContent = "";
    file.title = "";
    return;
  }
  bar.value = progress.percent;
  figures.textContent =
    (progress.phase === "comparing" ? "Comparing existing files: " : "") +
    `${progress.percent}% · ${progress.done.toLocaleString()} of ${progress.total.toLocaleString()}`;
  file.textContent = progress.current ?? (progress.total ? "Finishing…" : "Nothing to change");
  file.title = progress.current ?? "";
}

// A run moved along: update that job's bar and figures where they stand,
// so nothing is redrawn several times a second under someone using it.
function onProgress({ job, progress }) {
  const view = snapshot.jobs.find((v) => v.job.name === job);
  if (!view) return;
  view.progress = progress;
  const block = [...document.querySelectorAll(".progress")].find((el) => el.dataset.job === job);
  if (block) paintProgress(block, progress);
  else if (!view.running) refresh();
  const label = progress.phase === "scanning" ? null : `${progress.percent}%`;
  for (const el of document.querySelectorAll(".glyph, .hero-pct")) {
    if (el.dataset.job === job) el.textContent = label ?? (el.classList.contains("glyph") ? "●" : "…");
  }
}

// --------------------------------------------------------------- timeline

// How much time the lanes show: the last 18 hours and the next 6, or the
// last 6 days and the next one.
const RANGES = {
  day: { back: 18, ahead: 6, title: "Last 18 hours, next 6", step: 2 * 3600000 },
  week: { back: 6 * 24, ahead: 24, title: "This week", step: 86400000 },
};
let range = "day";
let timeline = null;
let timelineBusy = false;
let timelineAgain = false;

async function loadTimeline() {
  if (timelineBusy) {
    timelineAgain = true;
    return;
  }
  timelineBusy = true;
  try {
    const r = RANGES[range];
    timeline = await invoke("timeline", { backHours: r.back, aheadHours: r.ahead });
  } catch {
    timeline = null; // the lanes stay empty; everything else still works
  } finally {
    timelineBusy = false;
  }
  drawLanes();
  renderStatusBar();
  if (!$("job-detail").contains(document.activeElement)) renderDetail();
  if (timelineAgain) {
    timelineAgain = false;
    loadTimeline();
  }
}

/** The window of time the lanes show, in milliseconds. */
function windowNow() {
  const r = RANGES[range];
  const now = Date.now();
  if (range === "week") {
    const end = new Date(now + r.ahead * 3600000);
    end.setHours(24, 0, 0, 0);
    const start = new Date(now - r.back * 3600000);
    start.setHours(0, 0, 0, 0);
    return { a: start.getTime(), b: end.getTime(), now };
  }
  return { a: now - r.back * 3600000, b: now + r.ahead * 3600000, now };
}

/** Times for the grid lines and labels of a window. */
function gridTimes(w) {
  const out = [];
  if (range === "week") {
    const d = new Date(w.a);
    while (d.getTime() <= w.b) {
      out.push([d.getTime(), `${DAYS[d.getDay()]} ${d.getDate()}`]);
      d.setDate(d.getDate() + 1);
    }
  } else {
    const step = RANGES.day.step;
    const d = new Date(w.a);
    d.setMinutes(0, 0, 0);
    d.setHours(d.getHours() + (d.getHours() % 2 ? 1 : 2));
    for (let t = d.getTime(); t <= w.b; t += step) out.push([t, clock(t)]);
  }
  return out;
}

const pct = (t, w) => ((t - w.a) / (w.b - w.a)) * 100;

function drawAxis(el, w, times, laidOut = el.clientWidth) {
  // Labels are centred on their time. One too near an end would be cut off,
  // and one too near "now" would run into it. Distances are in pixels.
  const width = laidOut || 600;
  const px = (t) => (pct(t, w) / 100) * width;
  el.replaceChildren(
    ...times
      .filter(([t]) => Math.abs(px(t) - px(w.now)) > 40 && px(t) > 20 && px(t) < width - 20)
      .map(([t, text]) => h("span", { style: `left:${pct(t, w)}%` }, text)),
    h("span", { class: "now-label", style: `left:${pct(w.now, w)}%` }, "now"),
  );
}

/** A mark on a lane, with what it was for the tooltip. */
function mark(kind, from, to, w, title, text) {
  const left = Math.max(0, pct(from, w));
  const right = Math.min(100, pct(Math.max(to, from), w));
  const el = h("i", { class: `b ${kind}`, style: `left:${left}%;width:${Math.max(0, right - left)}%` });
  el.dataset.tipTitle = title;
  el.dataset.tipText = text ?? "";
  return el;
}

function markKind(m) {
  if (!m.ok) return m.changes > 0 ? "warn" : "fail";
  return m.changes > 0 ? "done" : "quiet";
}

/** One lane: runs made, the run under way, runs due. */
function laneFor({ marks = [], upcoming = [], running = null, retryAt = null, watching = false }, w, times, big = false) {
  const lane = h("div", { class: `lane${big ? " big" : ""}` });
  for (const [t] of times) lane.append(h("i", { class: "tick", style: `left:${pct(t, w)}%` }));
  if (watching) lane.append(h("i", { class: "watch", style: `left:${pct(w.now, w)}%;right:0` }));
  for (const m of marks) {
    const end = parseAt(m.at);
    if (Number.isNaN(end) || end < w.a) continue;
    const start = m.started ? parseAt(m.started) : end;
    const kind = markKind(m);
    const title = { done: "Changed files", quiet: "Nothing to do", warn: "Finished with errors", fail: "Failed" }[kind];
    const took = m.started ? `, took ${span(end - start).replace("0m", "under a minute")}` : "";
    lane.append(mark(kind, start, end, w, `${title} · ${when(end)}`, `${m.text}${took}`));
  }
  const due = upcoming.map(parseAt).filter((t) => t > w.now && t <= w.b);
  if (due.length > 48) {
    lane.append(mark("band", due[0], due[due.length - 1], w, `Due ${due.length} times`, `From ${when(due[0])} to ${when(due[due.length - 1])}`));
  } else {
    for (const t of due) lane.append(mark("next", t, t, w, `Due · ${when(t)}`, snapshot.paused ? "Paused: it will not run on its own" : ""));
  }
  if (retryAt) lane.append(mark("next", retryAt, retryAt, w, `Tries again · ${clock(retryAt)}`, "After a failed run, the wait grows each time"));
  if (running) lane.append(mark("run", running, w.now, w, `Running · since ${clock(running)}`, ""));
  lane.append(h("i", { class: "now", style: `left:${pct(w.now, w)}%` }));
  return lane;
}

/** What the timeline knows about one job, ready to draw. */
function laneData(view) {
  const lane = timeline?.lanes?.find((l) => l.name === view.job.name) ?? {};
  let retryAt = null;
  if (view.retry?.at) {
    const [hh, mm, ss] = view.retry.at.split(":").map(Number);
    const d = new Date();
    d.setHours(hh, mm, ss || 0, 0);
    if (d.getTime() < Date.now() - 60000) d.setDate(d.getDate() + 1);
    retryAt = d.getTime();
  }
  return {
    marks: lane.marks ?? [],
    upcoming: lane.upcoming ?? [],
    running: view.running ? (parseAt(view.started) || Date.now()) : null,
    retryAt,
    watching: view.job.enabled && view.job.trigger.type === "realtime" && !snapshot.paused,
  };
}

/** The soonest run the job is due to make, in milliseconds, if known. */
function nextDue(name) {
  const lane = timeline?.lanes?.find((l) => l.name === name);
  const now = Date.now();
  return (lane?.upcoming ?? []).map(parseAt).find((t) => t > now) ?? null;
}

function drawLanes() {
  const w = windowNow();
  const times = gridTimes(w);
  $("ov-title").textContent = RANGES[range].title;
  for (const button of document.querySelectorAll("[data-range]")) {
    button.setAttribute("aria-pressed", String(button.dataset.range === range));
  }
  drawAxis($("axis"), w, times);
  for (const row of document.querySelectorAll(".job")) {
    const view = snapshot.jobs.find((v) => v.job.name === row.dataset.name);
    if (!view) continue;
    const cell = row.querySelector(".lane-cell");
    cell.replaceChildren(laneFor(laneData(view), w, times));
  }
}

for (const button of document.querySelectorAll("[data-range]")) {
  button.addEventListener("click", () => {
    range = button.dataset.range;
    drawLanes();
    renderActivity();
    loadTimeline();
  });
}

// The tooltip that names a mark on a lane.
const tip = $("tip");
document.addEventListener("mousemove", (event) => {
  const target = event.target.closest?.("[data-tip-title]");
  if (!target) {
    tip.hidden = true;
    return;
  }
  tip.replaceChildren(h("b", {}, target.dataset.tipTitle), target.dataset.tipText);
  tip.hidden = false;
  const x = Math.min(event.clientX + 14, innerWidth - tip.offsetWidth - 8);
  const y = event.clientY + 18 + tip.offsetHeight > innerHeight ? event.clientY - tip.offsetHeight - 10 : event.clientY + 18;
  tip.style.left = `${x}px`;
  tip.style.top = `${y}px`;
});

// --------------------------------------------------------------- activity

// One line per subfolder of the job where the run changed something.
function folderList(folders) {
  if (!folders || folders.length === 0) return null;
  return h("ul", { class: "details folders" }, ...folders.map((line) => h("li", {}, line)));
}

function detailList(details) {
  if (!details || details.length === 0) return null;
  return h("ul", { class: "details" }, ...details.map((line) => h("li", {}, line)));
}

function renderActivity() {
  $("activity").replaceChildren(
    ...snapshot.activity.map((entry) =>
      h(
        "li",
        { class: entry.ok ? "" : "failed" },
        h("span", { class: "when" }, entry.at),
        h("span", { class: "who" }, entry.job),
        h("span", { class: entry.ok ? "" : "bad" }, entry.text),
        detailList(entry.details),
      ),
    ),
  );
  $("no-activity").hidden = snapshot.activity.length > 0;
  // The same runs over time, as bars as tall as the changes they made.
  const w = windowNow();
  const lane = h("div", { class: "lane" });
  const shown = snapshot.activity.filter((e) => parseAt(e.at) >= w.a);
  const most = Math.max(1, ...shown.map((e) => e.changes ?? 0));
  for (const [t] of gridTimes(w)) lane.append(h("i", { class: "tick", style: `left:${pct(t, w)}%` }));
  for (const e of shown) {
    const kind = markKind({ ok: e.ok, changes: e.changes ?? 0 });
    const tall = e.ok ? Math.max(10, Math.sqrt((e.changes ?? 0) / most) * 92) : 30;
    const bar = h("i", { class: `tk ${kind}`, style: `left:${pct(parseAt(e.at), w)}%;height:${tall}%` });
    bar.dataset.tipTitle = `${e.job} · ${when(parseAt(e.at))}`;
    bar.dataset.tipText = e.text;
    lane.append(bar);
  }
  lane.append(h("i", { class: "now", style: `left:${pct(w.now, w)}%` }));
  const axis = h("div", { class: "axis" });
  drawAxis(axis, w, gridTimes(w), $("act-lane").clientWidth);
  $("act-lane").replaceChildren(lane, axis);
  const failed = shown.filter((e) => !e.ok).length;
  $("act-sum").textContent = shown.length
    ? `${plural(shown.length, "run")} in this range, ${plural(shown.reduce((n, e) => n + (e.changes ?? 0), 0), "change")}, ${failed} with errors`
    : "None in this range.";
}

// ------------------------------------------------------------ preferences

const systemDark = window.matchMedia("(prefers-color-scheme: dark)");
let look = { theme: "system", colourway: "classic" };

/** Colours the page: light or dark (resolving "match the system") and the
 *  colourway. The choice is remembered so the next start has no flash. */
function applyLook(theme, colourway) {
  look = { theme, colourway };
  const root = document.documentElement;
  root.dataset.mode = theme === "system" ? (systemDark.matches ? "dark" : "light") : theme;
  root.dataset.colourway = colourway;
  try {
    localStorage.setItem("look", JSON.stringify(look));
  } catch {
    // Not remembered: the page is still right once the app answers.
  }
}
systemDark.addEventListener("change", () => applyLook(look.theme, look.colourway));
try {
  const saved = JSON.parse(localStorage.getItem("look"));
  applyLook(saved.theme, saved.colourway);
} catch {
  applyLook("system", "classic");
}

function renderPrefs() {
  const settings = snapshot.settings;
  if (!settings) return;
  applyLook(settings.theme, settings.colourway);

  $("p-theme").value = settings.theme;
  // Leave the number alone while it is being typed.
  if (document.activeElement !== $("p-parallel")) $("p-parallel").value = settings.max_parallel_jobs;
  radio("colourway", settings.colourway);
  $("p-startup").checked = settings.start_at_login;
  $("p-low").checked = settings.low_priority;
}

async function savePrefs() {
  const error = $("prefs-error");
  error.hidden = true;
  const parallel = Number($("p-parallel").value);
  if (!Number.isInteger(parallel) || parallel < 1 || parallel > 16) {
    error.textContent = "Jobs running at the same time must be a whole number from 1 to 16.";
    error.hidden = false;
    return;
  }
  const settings = {
    theme: $("p-theme").value,
    colourway: radio("colourway"),
    start_at_login: $("p-startup").checked,
    max_parallel_jobs: parallel,
    low_priority: $("p-low").checked,
  };
  try {
    await invoke("save_settings", { settings });
  } catch (problem) {
    error.textContent = String(problem);
    error.hidden = false;
    refresh(); // put the controls back to what is actually saved
  }
}
$("prefs").addEventListener("change", savePrefs);
$("prefs").addEventListener("submit", (event) => event.preventDefault());

// ---------------------------------------------------------------- dialogs

for (const button of document.querySelectorAll("[data-close]")) {
  button.addEventListener("click", () => button.closest("dialog").close());
}

function confirmThen(title, text, okLabel, action) {
  $("confirm-title").textContent = title;
  $("confirm-text").textContent = text;
  const ok = $("confirm-ok");
  ok.textContent = okLabel;
  ok.onclick = () => {
    $("confirm").close();
    action();
  };
  $("confirm").showModal();
}

/** Which kind of change a line of the preview is: c(reate), u(pdate), d(elete), or a skip. */
function changeKind(line) {
  if (line.startsWith("create folder")) return "c";
  if (line.startsWith("copy")) return "u";
  if (line.startsWith("delete")) return "d";
  return "s";
}

async function openPreview(job) {
  $("preview-title").textContent = job.name;
  $("preview-note").textContent = "Working out what a run would do…";
  $("preview-list").replaceChildren();
  $("preview-sum").hidden = true;
  $("preview-run").hidden = true;
  $("preview").showModal();
  try {
    const lines = await invoke("preview", { name: job.name });
    $("preview-note").textContent =
      lines.length === 0
        ? "Nothing to do. Both folders are already in step."
        : `A run now would make ${lines.length} change${lines.length === 1 ? "" : "s"}. Nothing is changed until you run it.`;
    const count = (k) => lines.filter((line) => changeKind(line) === k).length;
    $("preview-sum").replaceChildren(
      h("div", { class: "u" }, h("b", {}, String(count("u"))), h("span", {}, "files to copy")),
      h("div", { class: "c" }, h("b", {}, String(count("c"))), h("span", {}, "folders to create")),
      h("div", { class: "d" }, h("b", {}, String(count("d"))), h("span", {}, "to delete")),
      h("div", {}, h("b", {}, String(count("s"))), h("span", {}, "left alone")),
    );
    $("preview-sum").hidden = lines.length === 0;
    $("preview-list").replaceChildren(...lines.map((line) => h("li", { class: `op-${changeKind(line)}` }, line)));
    $("preview-run").hidden = lines.length === 0;
    $("preview-run").onclick = () => {
      $("preview").close();
      act("run_now", { name: job.name, force: false });
    };
  } catch (error) {
    $("preview-note").textContent = `Could not preview: ${error}`;
  }
}

// -------------------------------------------------------------- catalogue

// The catalogue of the job whose dialog is open.
let catalogueJob = null;

async function openCatalogue(job) {
  catalogueJob = job.name;
  $("cat-title").textContent = job.name;
  $("cat-search").value = "";
  $("cat-results").replaceChildren();
  $("cat-found").hidden = true;
  $("cat-body").hidden = true;
  $("cat-progress").hidden = true;
  $("cat-note").textContent = "Loading…";
  $("catalogue").showModal();
  let view = null;
  try {
    view = await invoke("catalogue", { name: job.name });
  } catch (error) {
    $("cat-note").textContent = `Could not load the catalogue: ${error}`;
    return;
  }
  if (view) drawCatalogue(view);
  else {
    $("cat-note").textContent =
      "No catalogue yet. Building one reads every file in the source folder, so it can take a while for a large folder.";
    $("cat-build").textContent = "Build catalogue";
  }
}

$("cat-build").addEventListener("click", async () => {
  const name = catalogueJob;
  $("cat-build").disabled = true;
  $("cat-progress").hidden = false;
  paintProgress($("cat-progress"), { phase: "scanning", percent: 0, done: 0, total: 0 });
  $("cat-progress").querySelector(".progress-figures").textContent = "Reading the folder…";
  try {
    const view = await invoke("build_catalogue", { name });
    if (catalogueJob === name) drawCatalogue(view);
  } catch (error) {
    if (catalogueJob === name) $("cat-note").textContent = `Could not build the catalogue: ${error}`;
  } finally {
    $("cat-build").disabled = false;
    $("cat-progress").hidden = true;
  }
});

function onCatalogueProgress({ job, progress }) {
  if (job !== catalogueJob) return;
  const block = $("cat-progress");
  if (progress.phase === "scanning") {
    block.querySelector("progress").removeAttribute("value");
    block.querySelector(".progress-figures").textContent = `Reading the folder: ${progress.done.toLocaleString()} files so far`;
    block.querySelector(".progress-file").textContent = progress.current ?? "";
  } else {
    block.querySelector("progress").value = progress.percent;
    block.querySelector(".progress-figures").textContent = `Looking for duplicates: ${progress.percent}%`;
    block.querySelector(".progress-file").textContent = progress.current ?? "";
  }
}

function tile(label, value, note) {
  return h("div", { class: "cat-tile" }, h("span", { class: "label" }, label), h("b", {}, value), note && h("small", {}, note));
}

// A table of groups, each with a bar showing its share of the biggest.
function groupTable(table, groups, { limit = 12, blank = "(none)" } = {}) {
  const shown = groups.filter((g) => g.files > 0).slice(0, limit);
  const most = Math.max(1, ...shown.map((g) => g.bytes));
  const total = groups.reduce((sum, g) => sum + g.bytes, 0) || 1;
  table.replaceChildren(
    h("thead", {}, h("tr", {}, h("th", {}, "Name"), h("th", { class: "bar-col" }, h("span", { class: "visually-hidden" }, "Share of space")), h("th", { class: "num" }, "Files"), h("th", { class: "num" }, "Size"))),
    h(
      "tbody",
      {},
      ...shown.map((g) => {
        const bar = h("span", { class: "cat-bar" });
        bar.style.width = `${Math.max(1, (g.bytes / most) * 100)}%`;
        return h(
          "tr",
          { title: `${Math.round((g.bytes / total) * 1000) / 10}% of the space` },
          h("td", { class: "name" }, g.name || blank),
          h("td", { class: "bar-col" }, bar),
          h("td", { class: "num" }, g.files.toLocaleString()),
          h("td", { class: "num" }, size(g.bytes)),
        );
      }),
    ),
  );
  if (shown.length === 0) table.replaceChildren(h("tbody", {}, h("tr", {}, h("td", { class: "muted" }, "Nothing here."))));
}

function fileItem(row) {
  return h("li", {}, h("span", { class: "path" }, row.path), h("span", { class: "muted" }, size(row.size)));
}

function drawCatalogue(view) {
  const s = view.summary;
  $("cat-build").textContent = "Refresh";
  $("cat-note").textContent = `Built ${ago(view.built_at)} from ${view.root}, in ${(view.took_ms / 1000).toFixed(1)} seconds.`;
  const problems = s.problems.long_paths + s.problems.bad_names + s.problems.case_clashes;
  $("cat-tiles").replaceChildren(
    tile("Files", s.files.toLocaleString(), s.empty_files ? `${s.empty_files.toLocaleString()} empty` : null),
    tile("Folders", s.folders.toLocaleString(), s.empty_folders ? `${s.empty_folders.toLocaleString()} empty` : null),
    tile("Size", size(s.bytes), s.deepest ? `${s.deepest} folders deep at most` : null),
    tile("Duplicates", size(s.duplicate_bytes), "could be freed"),
    tile("Name problems", problems.toLocaleString(), s.unreadable ? `${s.unreadable} not readable` : null),
  );
  groupTable($("cat-kinds"), s.kinds);
  groupTable($("cat-exts"), s.extensions.map((g) => ({ ...g, name: g.name ? `.${g.name}` : "" })), { blank: "(no extension)" });
  groupTable($("cat-sizes"), s.sizes, { limit: 10 });
  groupTable($("cat-ages"), s.ages, { limit: 10 });
  groupTable($("cat-folders"), s.folders_by_size, { blank: "(top folder)" });
  $("cat-largest").replaceChildren(...s.largest.slice(0, 15).map(fileItem));

  $("cat-dupes-note").textContent = s.duplicates.length
    ? `Keeping one copy of each would free ${size(s.duplicate_bytes)}. The biggest sets:`
    : "No duplicate files found (files under 4 KB are not checked).";
  $("cat-dupes").replaceChildren(
    ...s.duplicates.slice(0, 15).map((d) =>
      h("li", {}, h("span", {}, `${d.paths.length} copies of ${size(d.size)}`), h("ul", { class: "details" }, ...d.paths.map((p) => h("li", {}, p)))),
    ),
  );

  const p = s.problems;
  const problemList = (count, [one, many], examples) =>
    count > 0 && h("div", { class: "cat-problem" }, h("b", {}, `${count.toLocaleString()} ${count === 1 ? one : many}`), h("ul", { class: "details" }, ...examples.map((e) => h("li", {}, e))));
  const lists = [
    problemList(p.long_paths, ["path too long for some drives and shares", "paths too long for some drives and shares"], p.long_path_examples),
    problemList(p.bad_names, ["name some drives and shares do not allow", "names some drives and shares do not allow"], p.bad_name_examples),
    problemList(p.case_clashes, ["set of names that differ only by upper and lower case", "sets of names that differ only by upper and lower case"], p.case_clash_examples),
  ].filter(Boolean);
  $("cat-problems").replaceChildren(...(lists.length ? lists : [h("p", { class: "muted" }, "None found.")]));
  $("cat-body").hidden = false;
}

let searchTimer = null;
$("cat-search").addEventListener("input", () => {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(async () => {
    const query = $("cat-search").value.trim();
    if (!query) {
      $("cat-results").replaceChildren();
      $("cat-found").hidden = true;
      return;
    }
    try {
      const { rows, found } = await invoke("search_catalogue", { name: catalogueJob, query });
      if ($("cat-search").value.trim() !== query) return;
      $("cat-found").textContent =
        found === 0 ? "No files found." : found > rows.length ? `${found.toLocaleString()} found. The first ${rows.length} are shown.` : `${found.toLocaleString()} found.`;
      $("cat-found").hidden = false;
      $("cat-results").replaceChildren(...rows.map(fileItem));
    } catch (error) {
      $("cat-found").textContent = String(error);
      $("cat-found").hidden = false;
    }
  }, 200);
});

// -------------------------------------------------------------------- log

// The panel under the job list shows the log of the selected job.
let logEntries = [];

function drawLog() {
  const errorsOnly = $("log-errors").checked;
  const shown = logEntries.filter((entry) => !errorsOnly || !entry.ok);
  $("log-list").replaceChildren(
    ...shown.map((entry) =>
      h(
        "li",
        { class: entry.ok ? "" : "failed" },
        h("span", { class: "when" }, entry.at),
        h("span", { class: entry.ok ? "" : "bad" }, entry.text),
        folderList(entry.folders),
        detailList(entry.details),
      ),
    ),
  );
  const failed = logEntries.filter((entry) => !entry.ok).length;
  if (logEntries.length === 0) {
    $("log-note").textContent =
      "Nothing logged yet. Runs that change files, runs that fail, and runs you start by hand are logged.";
  } else if (shown.length === 0) {
    $("log-note").textContent = "No errors logged.";
  } else {
    $("log-note").textContent =
      `${logEntries.length} run${logEntries.length === 1 ? "" : "s"} logged, ${failed} with errors. Newest first.`;
  }
  $("log-clear").disabled = logEntries.length === 0;
}

async function loadLog() {
  const name = selected;
  if (!name) return;
  try {
    const log = await invoke("job_log", { name });
    if (name !== selected) return; // another job was picked meanwhile
    logEntries = log.entries;
    $("log-path").textContent = log.path;
    drawLog();
  } catch (error) {
    if (name === selected) $("log-note").textContent = `Could not read the log: ${error}`;
  }
}

/** Points the panel at a job and fetches its log. */
function showLogOf(name) {
  logEntries = [];
  $("log-list").replaceChildren();
  $("log-note").textContent = "";
  $("log-path").textContent = "";
  $("log-title").textContent = name ? `Log of "${name}"` : "Log";
  loadLog();
}
$("log-errors").addEventListener("change", drawLog);
$("log-clear").addEventListener("click", async () => {
  if (!selected) return;
  await act("clear_job_log", { name: selected });
  loadLog();
});

// ------------------------------------------------------ import and export

function showInfo(message) {
  $("banner-info").textContent = message;
  $("banner-info").hidden = false;
}
$("banner-info").addEventListener("click", () => ($("banner-info").hidden = true));

const jobsFile = [{ name: "TwinKeep jobs", extensions: ["toml"] }];

$("export-jobs").addEventListener("click", async () => {
  if (snapshot.jobs.length === 0) return showInfo("There are no jobs to export yet.");
  try {
    const path = await invoke("plugin:dialog|save", {
      options: { title: "Export jobs", defaultPath: "twinkeep-jobs.toml", filters: jobsFile },
    });
    if (!path) return;
    const count = await invoke("export_jobs", { path });
    showInfo(`${plural(count, "job")} saved to ${path}`);
  } catch (error) {
    showError(`Could not export: ${error}`);
  }
});

async function importJobs() {
  try {
    const path = await invoke("plugin:dialog|open", {
      options: { title: "Import jobs", directory: false, multiple: false, filters: jobsFile },
    });
    if (!path) return;
    const result = await invoke("import_jobs", { path });
    const parts = [];
    if (result.added.length) {
      parts.push(
        `${plural(result.added.length, "job")} added, turned off. ` +
          "Check the folders are right for this computer, then turn each one on.",
      );
    }
    for (const [from, to] of result.renamed) {
      parts.push(`There was already a different job called "${from}", so the new one is "${to}".`);
    }
    if (result.unchanged) {
      parts.push(
        result.unchanged === 1
          ? "1 job was already here and was left alone."
          : `${result.unchanged} jobs were already here and were left alone.`,
      );
    }
    showInfo(parts.join(" ") || "That file has no jobs in it.");
    if (result.added.length) {
      showTab("jobs");
      select(result.added[0]);
    }
  } catch (error) {
    showError(`Could not import: ${error}`);
  }
}
$("import-jobs").addEventListener("click", importJobs);
$("import-jobs-empty").addEventListener("click", importJobs);

// ----------------------------------------------------------------- editor

/** The job being edited, or null for a new one. */
let editing = null;

function radio(name, value) {
  if (value === undefined) return document.querySelector(`input[name="${name}"]:checked`).value;
  document.querySelector(`input[name="${name}"][value="${value}"]`).checked = true;
}

function syncEditorSections() {
  const trigger = $("f-trigger").value;
  for (const section of document.querySelectorAll("[data-trigger]")) {
    section.hidden = section.dataset.trigger !== trigger;
  }
  $("archive-options").hidden = !$("f-archive").checked;
  $("delete-limit-options").hidden = !$("f-delete-limit").checked;
  $("bandwidth-options").hidden = !$("f-bandwidth").checked;
  // A snapshot of the destination only makes sense one way.
  const twoWay = radio("mode") === "two-way";
  $("f-snapshot").disabled = twoWay;
  $("snapshot-two-way").hidden = !twoWay;
  $("snapshot-field").classList.toggle("off", twoWay);
  $("snapshot-options").hidden = twoWay || !$("f-snapshot").checked;
  $("f-rescan").disabled = !$("f-rescan-on").checked;
  schedulePreview();
}
$("f-trigger").addEventListener("change", syncEditorSections);
$("f-archive").addEventListener("change", syncEditorSections);
$("f-delete-limit").addEventListener("change", syncEditorSections);
$("f-bandwidth").addEventListener("change", syncEditorSections);
$("f-snapshot").addEventListener("change", syncEditorSections);
for (const mode of document.querySelectorAll('input[name="mode"]')) {
  mode.addEventListener("change", syncEditorSections);
}
$("f-rescan-on").addEventListener("change", syncEditorSections);

function openEditor(job) {
  editing = job;
  $("editor-kind").textContent = job ? "Edit job" : "New job";
  $("editor-title").textContent = job ? job.name : "New job";
  $("editor-error").hidden = true;
  $("editor-delete").hidden = !job;
  $("schedule").replaceChildren(); // the last job's schedule is not shown while this one is worked out
  $("editor-form").reset();
  $("editor-form").querySelector(".form-body").scrollTop = 0;

  if (job) {
    $("f-name").value = job.name;
    $("f-source").value = job.source;
    $("f-destination").value = job.destination;
    radio("mode", job.mode);
    radio("copy", job.copy);
    $("f-archive").checked = job.archive.enabled;
    $("f-retention").value = job.archive.retention_days ?? "";
    $("f-archive-path").value = job.archive.path ?? "";
    $("f-deletes").checked = job.propagate_deletes;
    $("f-verify").checked = Boolean(job.verify);
    $("f-snapshot").checked = Boolean(job.snapshot?.enabled);
    $("f-snapshot-hours").value = job.snapshot?.full_scan_hours ?? 24;
    $("f-exclude").value = (job.exclude ?? []).join("\n");
    $("f-include").value = (job.include ?? []).join("\n");
    $("f-compare").checked = Boolean(job.compare_contents);
    $("f-delete-limit").checked = job.max_delete_percent != null;
    if (job.max_delete_percent != null) $("f-delete-percent").value = job.max_delete_percent;
    $("f-bandwidth").checked = job.bandwidth_limit_kbps != null;
    if (job.bandwidth_limit_kbps != null) $("f-bandwidth-mb").value = job.bandwidth_limit_kbps / 1000;

    const t = job.trigger;
    let kind = t.type;
    if (t.type === "realtime") {
      $("f-rescan-on").checked = Boolean(t.rescan_secs);
      if (t.rescan_secs) $("f-rescan").value = Math.max(1, Math.round(t.rescan_secs / 60));
    } else if (t.type === "interval") {
      const unit = t.every_secs % 3600 === 0 ? 3600 : t.every_secs % 60 === 0 ? 60 : 1;
      $("f-every").value = t.every_secs / unit;
      $("f-every-unit").value = String(unit);
    } else if (t.type === "cron") {
      const daily = parseDaily(t.expression);
      if (daily) {
        kind = "daily";
        $("f-daily").value = daily;
      } else {
        $("f-cron").value = t.expression;
      }
    }
    $("f-trigger").value = kind;
  }
  syncEditorSections();
  $("editor").showModal();
  $("f-name").focus();
}

/** Reads the form into a job. Throws a message for the user on bad input. */
function readEditor() {
  const whole = (id, what) => {
    const n = Number($(id).value);
    if (!Number.isInteger(n) || n < 1) throw `${what} must be a whole number above zero.`;
    return n;
  };
  const need = (id, what) => {
    const value = $(id).value.trim();
    if (!value) throw `${what} is needed.`;
    return value;
  };

  let trigger;
  switch ($("f-trigger").value) {
    case "realtime":
      trigger = {
        type: "realtime",
        // Keep a hand-tuned quiet time if the config file had one.
        debounce_ms: editing?.trigger.type === "realtime" ? editing.trigger.debounce_ms : 2000,
      };
      if ($("f-rescan-on").checked) trigger.rescan_secs = whole("f-rescan", "The check time") * 60;
      break;
    case "interval":
      trigger = {
        type: "interval",
        every_secs: whole("f-every", "The timer") * Number($("f-every-unit").value),
      };
      break;
    case "daily": {
      const [hour, minute] = need("f-daily", "A time of day").split(":").map(Number);
      trigger = { type: "cron", expression: `0 ${minute} ${hour} * * *` };
      break;
    }
    case "cron":
      trigger = { type: "cron", expression: need("f-cron", "A cron expression") };
      break;
    default:
      trigger = { type: "manual" };
  }

  const archive = { enabled: $("f-archive").checked };
  if (archive.enabled) {
    if ($("f-retention").value.trim()) archive.retention_days = whole("f-retention", "Days to keep old versions");
    if ($("f-archive-path").value.trim()) archive.path = $("f-archive-path").value.trim();
  }

  const lines = (id) =>
    $(id)
      .value.split("\n")
      .map((line) => line.trim())
      .filter(Boolean);
  const job = {
    name: need("f-name", "A name"),
    source: need("f-source", "A source folder"),
    destination: need("f-destination", "A destination folder"),
    enabled: editing ? editing.enabled : true,
    mode: radio("mode"),
    trigger,
    copy: radio("copy"),
    propagate_deletes: $("f-deletes").checked,
    archive,
    verify: $("f-verify").checked,
    snapshot: {
      enabled: $("f-snapshot").checked && radio("mode") === "one-way",
      full_scan_hours: $("f-snapshot").checked
        ? whole("f-snapshot-hours", "Hours between full checks")
        : 24,
    },
    compare_contents: $("f-compare").checked,
    exclude: lines("f-exclude"),
    include: lines("f-include"),
  };
  if ($("f-delete-limit").checked) {
    const percent = Number($("f-delete-percent").value);
    if (!Number.isInteger(percent) || percent < 1 || percent > 100)
      throw "The deletion limit must be a whole number from 1 to 100.";
    job.max_delete_percent = percent;
  }
  if ($("f-bandwidth").checked) {
    const mb = Number($("f-bandwidth-mb").value);
    if (!(mb > 0)) throw "The bandwidth limit must be above zero.";
    job.bandwidth_limit_kbps = Math.max(1, Math.round(mb * 1000));
  }
  return job;
}

$("editor-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const error = $("editor-error");
  try {
    const job = readEditor();
    $("editor-save").disabled = true;
    await invoke("save_job", { original: editing ? editing.name : null, job });
    $("editor").close();
  } catch (problem) {
    error.textContent = String(problem);
    error.hidden = false;
    error.scrollIntoView({ block: "nearest" });
  } finally {
    $("editor-save").disabled = false;
  }
});

for (const button of document.querySelectorAll(".browse")) {
  button.addEventListener("click", async () => {
    const input = $(button.dataset.for);
    try {
      const picked = await invoke("plugin:dialog|open", {
        options: { directory: true, multiple: false, defaultPath: input.value || undefined },
      });
      if (picked) input.value = picked;
    } catch (problem) {
      const error = $("editor-error");
      error.textContent = `Could not open the folder picker: ${problem}`;
      error.hidden = false;
    }
  });
}

// When the job would run, drawn under "When it runs" as the form changes.
let scheduleTimer = null;
let scheduleAsked = 0;

/** The trigger the form describes, or null while it is not complete. */
function formTrigger() {
  const whole = (id) => {
    const n = Number($(id).value);
    return Number.isInteger(n) && n >= 1 ? n : null;
  };
  switch ($("f-trigger").value) {
    case "realtime": {
      const trigger = { type: "realtime", debounce_ms: 2000 };
      if ($("f-rescan-on").checked) {
        const mins = whole("f-rescan");
        if (!mins) return null;
        trigger.rescan_secs = mins * 60;
      }
      return trigger;
    }
    case "interval": {
      const n = whole("f-every");
      return n ? { type: "interval", every_secs: n * Number($("f-every-unit").value) } : null;
    }
    case "daily": {
      const [hour, minute] = ($("f-daily").value || "").split(":").map(Number);
      return Number.isInteger(hour) && Number.isInteger(minute) ? { type: "cron", expression: `0 ${minute} ${hour} * * *` } : null;
    }
    case "cron":
      return $("f-cron").value.trim() ? { type: "cron", expression: $("f-cron").value.trim() } : null;
  }
  return { type: "manual" };
}

function schedulePreview() {
  clearTimeout(scheduleTimer);
  scheduleTimer = setTimeout(drawSchedule, 200);
}

async function drawSchedule() {
  const box = $("schedule");
  const trigger = formTrigger();
  if (!trigger) return box.replaceChildren();
  if (trigger.type === "manual") return box.replaceChildren(h("div", { class: "say" }, h("b", {}, "Runs only when you start it.")));
  const asked = ++scheduleAsked;
  let times = [];
  try {
    times = trigger.type === "realtime" && !trigger.rescan_secs ? [] : await invoke("forecast", { trigger, hours: 24 });
  } catch (error) {
    if (asked === scheduleAsked) box.replaceChildren(h("div", { class: "say bad" }, String(error)));
    return;
  }
  if (asked !== scheduleAsked || !Array.isArray(times)) return;
  const now = Date.now();
  const w = { a: now - 3600000, b: now + 24 * 3600000, now };
  const grid = [];
  const d = new Date(now);
  d.setMinutes(0, 0, 0);
  for (let t = d.getTime() + 3 * 3600000; t <= w.b; t += 3 * 3600000) grid.push([t, clock(t)]);
  const due = times.map(parseAt);
  const lead =
    trigger.type === "realtime"
      ? trigger.rescan_secs
        ? `Runs as soon as files change, and checks everything every ${duration(trigger.rescan_secs)}.`
        : "Runs as soon as files change."
      : due.length
        ? `Runs ${plural(due.length, "time")} in the next 24 hours.`
        : "Does not come round in the next 24 hours.";
  const axis = h("div", { class: "axis" });
  drawAxis(axis, w, grid, box.clientWidth);
  box.replaceChildren(
    h(
      "div",
      { class: "say" },
      h("b", {}, lead),
      due.length > 0 && h("span", { class: "next" }, `next ${due.slice(0, 4).map((t, i) => (i ? clock(t) : when(t))).join(" · ")}${due.length > 4 ? " …" : ""}`),
    ),
    laneFor({ upcoming: times, watching: trigger.type === "realtime" }, w, grid, true),
    axis,
  );
}

for (const id of ["f-rescan", "f-every", "f-every-unit", "f-daily", "f-cron"]) {
  $(id).addEventListener("input", schedulePreview);
}

// ------------------------------------------------------------------ wiring

function showTab(name) {
  for (const tab of ["jobs", "activity", "prefs"]) {
    $(`view-${tab}`).hidden = tab !== name;
    $(`tab-${tab}`).setAttribute("aria-selected", String(tab === name));
  }
}
$("tab-jobs").addEventListener("click", () => showTab("jobs"));
$("tab-activity").addEventListener("click", () => showTab("activity"));
$("tab-prefs").addEventListener("click", () => showTab("prefs"));
$("new-job").addEventListener("click", () => openEditor(null));
$("new-job-empty").addEventListener("click", () => openEditor(null));
$("pause").addEventListener("click", () => act("set_paused", { paused: !snapshot.paused }));
$("banner-error").addEventListener("click", () => {
  if (!snapshot.load_error) $("banner-error").hidden = true;
});

$("editor-delete").addEventListener("click", () => {
  const job = editing;
  if (!job) return;
  confirmThen(
    `Delete "${job.name}"?`,
    "The job is removed. Files in both folders, and any old versions, are left alone.",
    "Delete job",
    async () => {
      $("editor").close();
      await act("delete_job", { name: job.name });
    },
  );
});

// The editor's section links scroll its body, not the page.
for (const link of document.querySelectorAll(".sheet-nav a")) {
  link.addEventListener("click", (event) => {
    event.preventDefault();
    document.getElementById(link.getAttribute("href").slice(1))?.scrollIntoView({ block: "start", behavior: "smooth" });
  });
}

// Compact rows: one line per job, for long lists. Remembered between starts.
function applyCompact(on) {
  document.querySelector("#view-jobs .overview").classList.toggle("compact", on);
  $("compact").setAttribute("aria-pressed", String(on));
}
$("compact").addEventListener("click", () => {
  const on = $("compact").getAttribute("aria-pressed") !== "true";
  try { localStorage.setItem("compact", on ? "1" : ""); } catch {}
  applyCompact(on);
});
try { applyCompact(localStorage.getItem("compact") === "1"); } catch {}

// Keys for the things done most. Never while typing, or with a dialog open.
document.addEventListener("keydown", (event) => {
  if (event.ctrlKey || event.metaKey || event.altKey || event.defaultPrevented) return;
  if (document.querySelector("dialog[open]")) return;
  if (event.target.closest?.("input, select, textarea, [contenteditable]")) return;
  const view = selectedView();
  const onJobs = !$("view-jobs").hidden;
  const key = event.key.length === 1 ? event.key.toLowerCase() : event.key;
  const run = {
    n: () => openEditor(null),
    p: () => act("set_paused", { paused: !snapshot.paused }),
    j: onJobs && (() => step(1)),
    ArrowDown: onJobs && event.target.closest?.(".jobs, body") && (() => step(1)),
    k: onJobs && (() => step(-1)),
    ArrowUp: onJobs && event.target.closest?.(".jobs, body") && (() => step(-1)),
    e: onJobs && view && (() => openEditor(view.job)),
    v: onJobs && view && (() => openPreview(view.job)),
    c: onJobs && view && (() => openCatalogue(view.job)),
    r: onJobs && view && !view.running && (() => act("run_now", { name: view.job.name, force: false })),
    s: onJobs && view && view.running && !stopping.has(view.job.name) && (() => stopJob(view.job.name)),
  }[key];
  if (!run) return;
  event.preventDefault();
  run();
});

listen("changed", () => {
  refresh();
  loadLog(); // keeps the log panel up to date
});
listen("progress", (event) => onProgress(event.payload));
listen("catalogue-progress", (event) => onCatalogueProgress(event.payload));
refresh();
// "5 minutes ago" and the lanes go stale on their own, so redraw now and
// then, but not under someone who is using the page.
setInterval(() => {
  if (document.querySelector("dialog[open]") || document.activeElement?.closest?.(".jobs, #job-detail")) return;
  render();
  loadTimeline();
}, 60000);
