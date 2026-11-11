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

  $("jobs").replaceChildren(...snapshot.jobs.map(jobCard));
  $("no-jobs").hidden = snapshot.jobs.length > 0;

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

function detailList(details) {
  if (!details || details.length === 0) return null;
  return h("ul", { class: "details" }, ...details.map((line) => h("li", {}, line)));
}

function jobCard({ job, running, last, retry }) {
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
  if (!job.propagate_deletes) chips.push("Deletions not carried across");

  let badge = null;
  if (running) badge = h("span", { class: "badge running" }, "Running");
  else if (!job.enabled) badge = h("span", { class: "badge" }, "Off");
  else if (snapshot.paused && job.trigger.type !== "manual")
    badge = h("span", { class: "badge" }, "Paused");

  let status;
  if (running) {
    status = h("div", { class: "status" }, "Running now…");
  } else if (last) {
    // The engine refuses to run when a side has emptied. Offer the override.
    const blocked = !last.ok && /run with force/.test(last.text);
    status = h(
      "div",
      { class: `status ${last.ok ? "good" : "bad"}` },
      `${last.at}: ${last.text.replace(", or run with force to go ahead", "")}`,
      detailList(last.details.slice(0, 5)),
      last.details.length > 5 &&
        h(
          "p",
          {},
          h(
            "button",
            { class: "linkish", onclick: () => openLog(job) },
            `See all ${last.details.length} lines in the log`,
          ),
        ),
      blocked &&
        h(
          "p",
          {},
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
        ),
    );
  } else {
    status = h("div", { class: "status" }, "Not run since the app started");
  }

  return h(
    "article",
    { class: job.enabled ? "job" : "job off" },
    h(
      "div",
      { class: "job-head" },
      h("h3", {}, job.name),
      badge,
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
        h("button", { onclick: () => openLog(job) }, "Log"),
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
    ),
    h(
      "div",
      { class: "paths" },
      h("span", { class: "path" }, job.source),
      h("span", { class: "arrow", title: twoWay ? "both ways" : "one way" }, twoWay ? "⇄" : "→"),
      h("span", { class: "path" }, job.destination),
    ),
    h("div", { class: "chips" }, ...chips.map((text) => h("span", { class: "chip" }, text))),
    status,
    // A real-time job that keeps failing waits longer each time, so one
    // fault cannot make it run in a loop.
    retry &&
      !running &&
      h(
        "div",
        { class: "retry" },
        `Failed ${retry.failures} time${retry.failures === 1 ? "" : "s"} in a row. ` +
          `Waiting before the next try, at ${retry.at}.`,
      ),
  );
}

// ------------------------------------------------------------ preferences

function renderPrefs() {
  const settings = snapshot.settings;
  if (!settings) return;
  // "system" leaves the attribute off, so the page follows the system.
  if (settings.theme === "system") delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = settings.theme;

  const windows = snapshot.platform === "windows";
  $("p-theme").value = settings.theme;
  // Leave the number alone while it is being typed.
  if (document.activeElement !== $("p-parallel")) $("p-parallel").value = settings.max_parallel_jobs;
  $("p-low").checked = settings.low_priority;
  $("p-wake").checked = settings.wake_for_schedules;
  $("p-admin").checked = settings.run_as_admin;
  for (const id of ["p-wake", "p-admin"]) {
    $(id).disabled = !windows;
    $(id).closest(".pref").classList.toggle("off", !windows);
    $(`${id}-unsupported`).hidden = windows;
  }
  $("p-admin-state").hidden = !windows;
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

/** The job whose log is open, or null. */
let logJob = null;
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
  if (!logJob) return;
  try {
    const log = await invoke("job_log", { name: logJob.name });
    logEntries = log.entries;
    $("log-path").textContent = log.path;
    drawLog();
  } catch (error) {
    $("log-note").textContent = `Could not read the log: ${error}`;
  }
}

function openLog(job) {
  logJob = job;
  logEntries = [];
  $("log-title").textContent = `Log of "${job.name}"`;
  $("log-list").replaceChildren();
  $("log-note").textContent = "";
  $("log").showModal();
  loadLog();
}
$("log").addEventListener("close", () => (logJob = null));
$("log-errors").addEventListener("change", drawLog);
$("log-clear").addEventListener("click", async () => {
  if (!logJob) return;
  await act("clear_job_log", { name: logJob.name });
  loadLog();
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
  $("f-rescan").disabled = !$("f-rescan-on").checked;
}
$("f-trigger").addEventListener("change", syncEditorSections);
$("f-archive").addEventListener("change", syncEditorSections);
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
  loadLog(); // keeps an open log up to date
});
refresh();
