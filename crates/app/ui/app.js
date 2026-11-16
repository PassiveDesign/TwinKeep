// The PassiveSync window. It holds no state of its own beyond what is on
// screen: it asks the app for a snapshot, draws it, and asks again whenever
// the app says something changed.

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);

/** Builds an element. `props` are set as properties, `on*` as listeners. */
function h(tag, props = {}, ...children) {
  const el = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (key.startsWith("on")) el.addEventListener(key.slice(2), value);
    else if (key === "class") el.className = value;
    else if (key in el) el[key] = value;
    else el.setAttribute(key, value);
  }
  el.append(...children.filter((c) => c !== null && c !== undefined && c !== false));
  return el;
}

let snapshot = {
  jobs: [],
  activity: [],
  paused: false,
  config_path: "",
  load_error: null,
  settings: null,
  platform: "",
  elevated: false,
  admin_notice: null,
};

async function refresh() {
  snapshot = await invoke("snapshot");
  render();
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

// ---------------------------------------------------------------- drawing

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

function render() {
  $("config-path").textContent = snapshot.config_path;
  $("banner-paused").hidden = !snapshot.paused;
  $("pause").textContent = snapshot.paused ? "Resume syncing" : "Pause syncing";
  $("pause").setAttribute("aria-pressed", String(snapshot.paused));
  if (snapshot.load_error) {
    showError(
      `The config file could not be read, so no jobs are loaded and nothing will be saved. ` +
        `Fix or remove ${snapshot.config_path}, then restart. (${snapshot.load_error})`,
    );
  }

  $("banner-admin").textContent = snapshot.admin_notice ?? "";
  $("banner-admin").hidden = !snapshot.admin_notice;
  renderPrefs();

  // The selected job follows a rename by keeping its place in the list.
  const names = snapshot.jobs.map((view) => view.job.name);
  if (!names.includes(selected)) {
    selected = names[Math.min(selectedIndex, names.length - 1)] ?? null;
    showLogOf(selected);
  }
  selectedIndex = Math.max(0, names.indexOf(selected));
  $("jobs").hidden = snapshot.jobs.length === 0;
  $("jobs").replaceChildren(...snapshot.jobs.map(jobCard));
  $("no-jobs").hidden = snapshot.jobs.length > 0;
  $("log").hidden = snapshot.jobs.length === 0;

  $("activity").replaceChildren(
    ...snapshot.activity.map((entry) =>
      h(
        "li",
        {},
        h("span", { class: "when" }, entry.at),
        h("span", { class: "who" }, entry.job),
        h("span", { class: entry.ok ? "" : "bad" }, entry.text),
        detailList(entry.details),
      ),
    ),
  );
  $("no-activity").hidden = snapshot.activity.length > 0;
}

// One line per subfolder of the job where the run changed something.
function folderList(folders) {
  if (!folders || folders.length === 0) return null;
  return h("ul", { class: "details folders" }, ...folders.map((line) => h("li", {}, line)));
}

function detailList(details) {
  if (!details || details.length === 0) return null;
  return h("ul", { class: "details" }, ...details.map((line) => h("li", {}, line)));
}

/** Name of the job whose log is shown, and its place in the list. */
let selected = null;
let selectedIndex = 0;

function select(name) {
  if (selected === name) return;
  selected = name;
  for (const card of document.querySelectorAll(".job")) {
    const on = card.dataset.name === name;
    card.classList.toggle("selected", on);
    card.setAttribute("aria-current", String(on));
  }
  selectedIndex = Math.max(0, snapshot.jobs.findIndex((view) => view.job.name === name));
  showLogOf(name);
}

const plural = (n, word) => `${n.toLocaleString()} ${word}${n === 1 ? "" : "s"}`;

/** "2026-11-11 16:02:10" (local time) -> "5 minutes ago". */
function ago(at) {
  const then = new Date(at.replace(" ", "T")).getTime();
  if (Number.isNaN(then)) return at;
  const secs = Math.max(0, Math.round((Date.now() - then) / 1000));
  if (secs < 60) return "Just now";
  if (secs < 3600) return `${plural(Math.floor(secs / 60), "minute")} ago`;
  if (secs < 86400) return `${plural(Math.floor(secs / 3600), "hour")} ago`;
  return `${plural(Math.floor(secs / 86400), "day")} ago`;
}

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

/** The job's state in words, shown under its name. */
function statusLine({ job, running, last, retry }) {
  if (running) return h("div", { class: "status busy" }, "Running now…");
  if (!job.enabled) return h("div", { class: "status" }, "Turned off. Runs only when you start it.");
  if (retry) {
    // A real-time job that keeps failing waits longer each time, so one
    // fault cannot make it run in a loop.
    return h(
      "div",
      { class: "status warn" },
      `Failed ${retry.failures} time${retry.failures === 1 ? "" : "s"} in a row. ` +
        `Waiting before the next try, at ${retry.at}.`,
    );
  }
  if (last && !last.ok) {
    // The engine refuses to run when a side has emptied. Offer the override.
    const blocked = /run with force/.test(last.text);
    return h(
      "div",
      { class: "status bad" },
      `Needs attention: ${last.text.replace(", or run with force to go ahead", "")}`,
      blocked &&
        h(
          "button",
          {
            onclick: () =>
              confirmThen(
                `Run "${job.name}" anyway?`,
                "One side looks empty. Running will delete the matching files on the other side. " +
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

// The bar under a running job's status. It is rough: it follows the size of
// the files to copy, and stays undecided while the folders are being read.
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
    `${progress.percent}% · ${progress.done.toLocaleString()} of ${progress.total.toLocaleString()}`;
  file.textContent = progress.current ?? (progress.total ? "Finishing…" : "Nothing to change");
  file.title = progress.current ?? "";
}

// A run moved along: update that job's bar where it stands, so the list is
// not redrawn several times a second under someone using it.
function onProgress({ job, progress }) {
  const view = snapshot.jobs.find((v) => v.job.name === job);
  if (!view) return;
  view.progress = progress;
  const block = [...document.querySelectorAll(".progress")].find((el) => el.dataset.job === job);
  if (block) paintProgress(block, progress);
  else if (!view.running) refresh();
}

function jobCard(view) {
  const { job, running, last, folder } = view;
  const twoWay = job.mode === "two-way";
  const chips = [
    twoWay ? "Two-way sync" : "One-way backup",
    describeTrigger(job.trigger),
    job.copy === "delta" ? "Delta copies" : "Whole-file copies",
  ];
  if (job.archive.enabled) {
    chips.push(
      job.archive.retention_days
        ? `Old versions kept ${job.archive.retention_days} days`
        : "Old versions kept",
    );
  }
  if (job.verify) chips.push("Checksum verified");
  if (job.snapshot?.enabled && !twoWay) chips.push("Destination snapshot");
  if (job.shadow_copy && snapshot.platform === "windows") chips.push("Shadow copy");
  if (!job.propagate_deletes) chips.push("Deletions not mirrored");

  const isSelected = job.name === selected;
  const card = h(
    "article",
    {
      class: `job${job.enabled ? "" : " off"}${isSelected ? " selected" : ""}`,
      tabIndex: 0,
      "aria-current": String(isSelected),
      title: "Select to show this job's log below",
      onclick: () => select(job.name),
      onkeydown: (event) => {
        if (event.target === card && (event.key === "Enter" || event.key === " ")) {
          event.preventDefault();
          select(job.name);
        }
      },
    },
    h(
      "div",
      { class: "job-main" },
      h("h3", {}, job.name),
      statusLine(view),
      running && progressBlock(view),
      h(
        "div",
        { class: "paths" },
        h("span", { class: "path" }, job.source),
        h("span", { class: "arrow", title: twoWay ? "both ways" : "one way" }, twoWay ? "⇄" : "→"),
        h("span", { class: "path" }, job.destination),
      ),
      h("div", { class: "chips" }, ...chips.map((text) => h("span", { class: "chip" }, text))),
    ),
    h(
      "div",
      { class: "job-side" },
      h(
        "div",
        { class: "job-actions" },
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
        h(
          "button",
          { disabled: running, onclick: () => act("run_now", { name: job.name, force: false }) },
          "Run now",
        ),
        h("button", { onclick: () => openPreview(job) }, "Preview"),
        h("button", { onclick: () => openEditor(job) }, "Edit"),
        h(
          "button",
          {
            onclick: () =>
              confirmThen(
                `Delete "${job.name}"?`,
                "The job is removed. Files in both folders, and any old versions, are left alone.",
                "Delete job",
                () => act("delete_job", { name: job.name }),
              ),
          },
          "Delete",
        ),
      ),
      h("div", { class: "facts" }, lastRunFact(last), folderFact(job, folder)),
    ),
  );
  card.dataset.name = job.name;
  return card;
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

  const windows = snapshot.platform === "windows";
  $("p-theme").value = settings.theme;
  // Leave the number alone while it is being typed.
  if (document.activeElement !== $("p-parallel")) $("p-parallel").value = settings.max_parallel_jobs;
  radio("colourway", settings.colourway);
  $("p-startup").checked = settings.start_at_login;
  $("p-low").checked = settings.low_priority;
  $("p-wake").checked = settings.wake_for_schedules;
  $("p-admin").checked = settings.run_as_admin;
  // Windows-only preferences are left out elsewhere. Their values are kept,
  // so a config brought over from Windows is saved back unchanged.
  $("p-wake-section").hidden = !windows;
  $("p-admin-section").hidden = !windows;
  $("p-admin-state").textContent = snapshot.elevated
    ? settings.run_as_admin
      ? "PassiveSync is running as administrator."
      : "PassiveSync is running as administrator now. It will start normally next time."
    : settings.run_as_admin
      ? "PassiveSync is not running as administrator yet."
      : "";
  $("p-admin-restart").hidden = !(windows && settings.run_as_admin && !snapshot.elevated);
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
    wake_for_schedules: $("p-wake").checked,
    run_as_admin: $("p-admin").checked,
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
$("p-admin-restart").addEventListener("click", async () => {
  try {
    await invoke("restart_as_admin");
  } catch (problem) {
    $("prefs-error").textContent = String(problem);
    $("prefs-error").hidden = false;
  }
});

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

async function openPreview(job) {
  $("preview-title").textContent = `Preview of "${job.name}"`;
  $("preview-note").textContent = "Working out what a run would do…";
  $("preview-list").replaceChildren();
  $("preview-run").hidden = true;
  $("preview").showModal();
  try {
    const lines = await invoke("preview", { name: job.name });
    $("preview-note").textContent =
      lines.length === 0
        ? "Nothing to do. Both folders are already in step."
        : `A run now would make ${lines.length} change${lines.length === 1 ? "" : "s"}:`;
    $("preview-list").replaceChildren(...lines.map((line) => h("li", {}, line)));
    $("preview-run").hidden = lines.length === 0;
    $("preview-run").onclick = () => {
      $("preview").close();
      act("run_now", { name: job.name, force: false });
    };
  } catch (error) {
    $("preview-note").textContent = `Could not preview: ${error}`;
  }
}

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

const jobsFile = [{ name: "PassiveSync jobs", extensions: ["toml"] }];

$("export-jobs").addEventListener("click", async () => {
  if (snapshot.jobs.length === 0) return showInfo("There are no jobs to export yet.");
  try {
    const path = await invoke("plugin:dialog|save", {
      options: { title: "Export jobs", defaultPath: "passivesync-jobs.toml", filters: jobsFile },
    });
    if (!path) return;
    const count = await invoke("export_jobs", { path });
    showInfo(`${plural(count, "job")} saved to ${path}`);
  } catch (error) {
    showError(`Could not export: ${error}`);
  }
});

$("import-jobs").addEventListener("click", async () => {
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
});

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
  // A snapshot of the destination only makes sense one way.
  const twoWay = radio("mode") === "two-way";
  $("f-snapshot").disabled = twoWay;
  $("snapshot-two-way").hidden = !twoWay;
  $("snapshot-field").classList.toggle("off", twoWay);
  $("snapshot-options").hidden = twoWay || !$("f-snapshot").checked;
  $("shadow-field").hidden = snapshot.platform !== "windows";
  $("f-rescan").disabled = !$("f-rescan-on").checked;
}
$("f-trigger").addEventListener("change", syncEditorSections);
$("f-archive").addEventListener("change", syncEditorSections);
$("f-snapshot").addEventListener("change", syncEditorSections);
for (const mode of document.querySelectorAll('input[name="mode"]')) {
  mode.addEventListener("change", syncEditorSections);
}
$("f-rescan-on").addEventListener("change", syncEditorSections);

function openEditor(job) {
  editing = job;
  $("editor-title").textContent = job ? `Edit "${job.name}"` : "New job";
  $("editor-error").hidden = true;
  $("editor-form").reset();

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
    $("f-shadow").checked = Boolean(job.shadow_copy);
    $("f-exclude").value = (job.exclude ?? []).join("\n");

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

  return {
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
    shadow_copy: $("f-shadow").checked && snapshot.platform === "windows",
    exclude: $("f-exclude")
      .value.split("\n")
      .map((line) => line.trim())
      .filter(Boolean),
  };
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

listen("changed", () => {
  refresh();
  loadLog(); // keeps the log panel up to date
});
listen("progress", (event) => onProgress(event.payload));
refresh();
// "5 minutes ago" goes stale on its own, so redraw the list now and then,
// but not under someone who is using it.
setInterval(() => {
  if (!document.querySelector("dialog[open]") && !$("jobs").contains(document.activeElement)) render();
}, 30000);
