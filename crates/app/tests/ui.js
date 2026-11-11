// Drives the window's page in Chromium against a stand-in for the Rust side,
// to check what the page draws and what it asks the app to do.
//
//   npm install --no-save playwright && npx playwright install chromium
//   node crates/app/tests/ui.js            (set SHOTS=<folder> to save screenshots)

const { chromium } = require('playwright');
const path = require('path');
const ui = path.join(__dirname, '..', 'ui');
const out = process.env.SHOTS;
const mock = () => {
  const jobs = [
    { job: { name: 'Documents', source: 'C:\\Users\\me\\Documents', destination: '\\\\nas\\backups\\Documents', enabled: true, mode: 'one-way',
        trigger: { type: 'realtime', debounce_ms: 2000, rescan_secs: 900 }, copy: 'delta', propagate_deletes: true,
        archive: { enabled: true, retention_days: 90 }, exclude: ['*.tmp'], verify: true },
      running: false, retry: null, last: { at: '2026-11-11 16:02:10', job: 'Documents', ok: true, text: '1 created, 1 updated, 0 deleted, 1 archived; wrote 12 of 12 bytes', details: [] } },
    { job: { name: 'Projects', source: 'C:\\Projects', destination: 'D:\\Mirror\\Projects', enabled: true, mode: 'two-way',
        trigger: { type: 'cron', expression: '0 30 2 * * *' }, copy: 'whole-file', propagate_deletes: true, archive: { enabled: false }, verify: false },
      running: true, retry: null, last: null },
    { job: { name: 'Photos', source: 'C:\\Photos', destination: 'E:\\Photos', enabled: false, mode: 'one-way',
        trigger: { type: 'interval', every_secs: 300 }, copy: 'whole-file', propagate_deletes: false, archive: { enabled: false }, verify: false },
      running: false, retry: { failures: 3, at: '15:02:00' }, last: { at: '2026-11-11 15:00:00', job: 'Photos', ok: false, text: 'the source is empty, so the backup would delete everything in the destination. Check the source is connected, or run with force to go ahead', details: [] } },
  ];
  const state = { jobs, activity: jobs.map(j => j.last).filter(Boolean).concat([{ at: '2026-11-11 14:00:00', job: 'Projects', ok: true, text: '2 created, 0 updated, 0 deleted, 0 archived', details: ['Conflict: notes.txt changed on both sides. Kept the newer, saved the other.'] }]), paused: false, config_path: 'C:\\Users\\me\\AppData\\Roaming\\PassiveSync\\config\\config.toml', load_error: null,
    settings: { theme: 'system', max_parallel_jobs: 2, low_priority: false, wake_for_schedules: false, run_as_admin: false }, platform: window.mockPlatform ?? 'windows', elevated: false, admin_notice: null };
  window.calls = []; let onChanged = () => {};
  window.__TAURI__ = {
    core: { invoke: async (cmd, args) => {
      window.calls.push([cmd, args]);
      if (cmd === 'snapshot') return JSON.parse(JSON.stringify(state));
      if (cmd === 'job_log') return { path: 'C:\\Users\\me\\AppData\\Roaming\\PassiveSync\\config\\logs\\documents.log', entries: window.logCleared ? [] : [
        { at: '2026-11-11 16:02:10', job: 'Documents', ok: true, text: '1 created, 1 updated, 0 deleted, 1 archived, 2 verified; wrote 12 of 12 bytes', details: [] },
        { at: '2026-11-11 15:40:00', job: 'Documents', ok: false, text: '0 created, 0 updated, 0 deleted, 0 archived; 2 failed', details: ['Failed: budget.xlsx: The process cannot access the file because it is being used by another process.', 'Failed: notes.txt: checksum mismatch: the copy does not match the source'] },
        { at: '2026-11-11 15:10:00', job: 'Documents', ok: false, text: 'destination folder \\\\nas\\backups\\Documents is not reachable', details: [] },
      ] };
      if (cmd === 'clear_job_log') { window.logCleared = true; return; }
      if (cmd === 'preview') return ['copy  a.txt  (source -> destination)', 'delete  old.txt  (on destination)'];
      if (cmd === 'plugin:dialog|open') return 'C:\\Picked\\Folder';
      if (cmd === 'save_job') {
        if (args.job.name === 'bad/name') throw 'job name "bad/name" must be letters, digits, spaces, \'-\' or \'_\'';
        const i = state.jobs.findIndex(j => j.job.name === args.original);
        const view = { job: args.job, running: false, last: null };
        if (i >= 0) state.jobs[i] = view; else state.jobs.push(view);
      }
      if (cmd === 'delete_job') state.jobs = state.jobs.filter(j => j.job.name !== args.name);
      if (cmd === 'set_paused') state.paused = args.paused;
      if (cmd === 'save_settings') {
        if (args.settings.max_parallel_jobs === 13) throw 'unlucky';
        state.settings = args.settings;
      }
      if (cmd === 'set_enabled') state.jobs.find(j => j.job.name === args.name).job.enabled = args.enabled;
      setTimeout(onChanged, 0);
    } },
    event: { listen: async (_n, fn) => { onChanged = fn; } },
  };
};
const shot = (page, name) => (out ? page.screenshot({ path: path.join(out, `${name}.png`) }) : null);
const assert = (c, m) => { if (!c) { console.error('FAIL', m); process.exitCode = 1; } else console.log('ok  ', m); };
(async () => {
  const browser = await chromium.launch();
  for (const scheme of ['light', 'dark']) {
    const page = await browser.newPage({ viewport: { width: 980, height: 700 }, colorScheme: scheme });
    const errors = []; page.on('pageerror', e => errors.push(String(e))); page.on('console', m => m.type() === 'error' && errors.push(m.text()));
    await page.addInitScript(mock);
    await page.goto('file://' + path.join(ui, 'index.html'));
    await page.waitForSelector('.job');
    await shot(page, `jobs-${scheme}`);
    if (scheme === 'dark') { assert(errors.length === 0, 'dark: no errors ' + errors); await page.close(); continue; }
    assert(await page.locator('.job').count() === 3, 'three jobs drawn');
    assert((await page.locator('.job').nth(1).innerText()).includes('Daily at 02:30'), 'daily cron described');
    assert(await page.locator('.job').nth(1).locator('button', { hasText: 'Run now' }).isDisabled(), 'running job cannot be run again');
    assert(await page.locator('button', { hasText: 'Run anyway' }).count() === 1, 'blocked job offers override');
    assert((await page.locator('.job').nth(2).innerText()).includes('Failed 3 times in a row. Waiting before the next try, at 15:02:00.'), 'back-off is shown');
    assert((await page.locator('.job').first().innerText()).includes('Checksum verified'), 'verify shown on the card');

    // the job's log
    await page.locator('.job').first().locator('button', { hasText: /^Log$/ }).click();
    await page.waitForSelector('#log-list li');
    await shot(page, `log`);
    assert(await page.locator('#log-list > li').count() === 3, 'log lists every run');
    assert((await page.innerText('#log-note')).includes('3 runs logged, 2 with errors'), 'log counts errors');
    await page.check('#log-errors');
    assert(await page.locator('#log-list > li').count() === 2, 'errors-only filter');
    assert((await page.innerText('#log-list')).includes('checksum mismatch'), 'per-file errors are listed');
    await page.click('#log-clear');
    await page.waitForFunction(() => document.querySelectorAll('#log-list li').length === 0);
    assert((await page.innerText('#log-note')).includes('Nothing logged yet'), 'log can be cleared');
    await page.click('#log [data-close]');

    // edit round trip keeps every setting
    await page.locator('.job').first().locator('button', { hasText: 'Edit' }).click();
    await shot(page, `editor`);
    await page.click('#editor-save');
    await page.waitForFunction(() => !document.getElementById('editor').open);
    let saved = await page.evaluate(() => window.calls.find(c => c[0] === 'save_job')[1]);
    assert(saved.original === 'Documents', 'edit names the original');
    assert(JSON.stringify(saved.job) === JSON.stringify({ name: 'Documents', source: 'C:\\Users\\me\\Documents', destination: '\\\\nas\\backups\\Documents', enabled: true, mode: 'one-way', trigger: { type: 'realtime', debounce_ms: 2000, rescan_secs: 900 }, copy: 'delta', propagate_deletes: true, archive: { enabled: true, retention_days: 90 }, verify: true, exclude: ['*.tmp'] }), 'edit round trip unchanged: ' + JSON.stringify(saved.job));

    // new job, with a bad name first
    await page.click('#new-job');
    await page.click('#editor-save');
    assert((await page.innerText('#editor-error')).includes('A name is needed'), 'empty form explains');
    await page.fill('#f-name', 'bad/name');
    await page.click('.browse[data-for="f-source"]');
    assert(await page.inputValue('#f-source') === 'C:\\Picked\\Folder', 'browse fills the field');
    await page.fill('#f-destination', 'D:\\Out');
    await page.check('input[name="mode"][value="two-way"]');
    await page.selectOption('#f-trigger', 'interval');
    await page.fill('#f-every', '2'); await page.selectOption('#f-every-unit', '3600');
    await page.check('#f-archive');
    await page.click('#editor-save');
    await page.waitForSelector('#editor-error:not([hidden])');
    assert((await page.innerText('#editor-error')).includes('job name'), 'backend error shown in the form');
    await page.fill('#f-name', 'New one');
    await page.click('#editor-save');
    await page.waitForFunction(() => !document.getElementById('editor').open);
    saved = await page.evaluate(() => window.calls.filter(c => c[0] === 'save_job').pop()[1]);
    assert(saved.original === null && JSON.stringify(saved.job.trigger) === '{"type":"interval","every_secs":7200}' && saved.job.mode === 'two-way' && saved.job.archive.enabled === true && !('retention_days' in saved.job.archive) && saved.job.verify === false, 'new job built right: ' + JSON.stringify(saved.job));
    await page.waitForFunction(() => document.querySelectorAll('.job').length === 4);

    // preview, pause, delete, activity
    await page.locator('.job').first().locator('button', { hasText: 'Preview' }).click();
    await page.waitForSelector('#preview-list li');
    await shot(page, `preview`);
    await page.click('#preview-run');
    assert(await page.evaluate(() => window.calls.some(c => c[0] === 'run_now' && c[1].name === 'Documents' && c[1].force === false)), 'preview can start the run');
    await page.click('#pause');
    await page.waitForSelector('#banner-paused:not([hidden])');
    assert(await page.innerText('#pause') === 'Resume syncing', 'pause toggles');
    await page.locator('.job').nth(3).locator('button', { hasText: 'Delete' }).click();
    await page.click('#confirm-ok');
    await page.waitForFunction(() => document.querySelectorAll('.job').length === 3);
    assert(true, 'delete asks then removes');
    // preferences
    await page.click('#tab-prefs');
    assert(await page.inputValue('#p-parallel') === '2' && await page.isEnabled('#p-wake') && await page.isEnabled('#p-admin'), 'preferences show saved values, all available on Windows');
    await page.selectOption('#p-theme', 'dark');
    await page.waitForFunction(() => document.documentElement.dataset.theme === 'dark');
    const darkBg = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
    assert(darkBg === 'rgb(21, 23, 28)', 'dark theme applies on a light system: ' + darkBg);
    await page.fill('#p-parallel', '4'); await page.locator('#p-parallel').blur();
    await page.check('#p-low'); await page.check('#p-wake'); await page.check('#p-admin');
    await page.waitForSelector('#p-admin-restart:not([hidden])');
    let prefs = await page.evaluate(() => window.calls.filter(c => c[0] === 'save_settings').pop()[1].settings);
    assert(JSON.stringify(prefs) === JSON.stringify({ theme: 'dark', max_parallel_jobs: 4, low_priority: true, wake_for_schedules: true, run_as_admin: true }), 'every preference is saved: ' + JSON.stringify(prefs));
    assert((await page.innerText('#p-admin-state')).includes('not running as administrator yet'), 'admin state explained');
    await shot(page, `preferences`);
    await page.click('#p-admin-restart');
    assert(await page.evaluate(() => window.calls.some(c => c[0] === 'restart_as_admin')), 'restart as administrator is offered');
    await page.fill('#p-parallel', '0'); await page.locator('#p-parallel').blur();
    assert((await page.innerText('#prefs-error')).includes('1 to 16'), 'bad number is refused');
    await page.fill('#p-parallel', '13'); await page.locator('#p-parallel').blur();
    await page.waitForFunction(() => document.getElementById('prefs-error').textContent === 'unlucky');
    await page.waitForFunction(() => document.getElementById('p-parallel').value === '4');
    assert(true, 'a save the app rejects is shown and the control goes back');
    await page.selectOption('#p-theme', 'light');
    await page.waitForFunction(() => document.documentElement.dataset.theme === 'light');
    await page.selectOption('#p-theme', 'system');
    await page.waitForFunction(() => !('theme' in document.documentElement.dataset));
    assert(true, 'theme can go back to following the system');

    await page.click('#tab-activity');
    await shot(page, `activity`);
    assert(await page.locator('#activity li').count() >= 3, 'activity listed');
    assert(errors.length === 0, 'no page errors ' + errors);
    await page.close();
  }
  // forced light on a dark system, and Windows-only options elsewhere
  {
    const page = await browser.newPage({ viewport: { width: 980, height: 700 }, colorScheme: 'dark' });
    await page.addInitScript(() => { window.mockPlatform = 'linux'; });
    await page.addInitScript(mock); await page.goto('file://' + path.join(ui, 'index.html')); await page.waitForSelector('.job');
    await page.click('#tab-prefs');
    await page.selectOption('#p-theme', 'light');
    await page.waitForFunction(() => document.documentElement.dataset.theme === 'light');
    const bg = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
    assert(bg === 'rgb(245, 246, 248)', 'light theme applies on a dark system: ' + bg);
    assert(await page.isDisabled('#p-wake') && await page.isDisabled('#p-admin') && await page.isVisible('#p-wake-unsupported'), 'Windows-only preferences are disabled and say why elsewhere');
    await page.close();
  }
  // narrow window
  const page = await browser.newPage({ viewport: { width: 640, height: 600 } });
  await page.addInitScript(mock); await page.goto('file://' + path.join(ui, 'index.html')); await page.waitForSelector('.job');
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), 'no sideways scroll at 640px');
  await shot(page, `narrow`);
  await browser.close();
})();
