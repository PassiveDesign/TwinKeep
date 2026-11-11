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
        archive: { enabled: true, retention_days: 90 }, exclude: ['*.tmp'] },
      running: false, last: { at: '2026-11-11 16:02:10', job: 'Documents', ok: true, text: '1 created, 1 updated, 0 deleted, 1 archived; wrote 12 of 12 bytes', details: [] } },
    { job: { name: 'Projects', source: 'C:\\Projects', destination: 'D:\\Mirror\\Projects', enabled: true, mode: 'two-way',
        trigger: { type: 'cron', expression: '0 30 2 * * *' }, copy: 'whole-file', propagate_deletes: true, archive: { enabled: false } },
      running: true, last: null },
    { job: { name: 'Photos', source: 'C:\\Photos', destination: 'E:\\Photos', enabled: false, mode: 'one-way',
        trigger: { type: 'interval', every_secs: 300 }, copy: 'whole-file', propagate_deletes: false, archive: { enabled: false } },
      running: false, last: { at: '2026-11-11 15:00:00', job: 'Photos', ok: false, text: 'the source is empty, so the backup would delete everything in the destination. Check the source is connected, or run with force to go ahead', details: [] } },
  ];
  const state = { jobs, activity: jobs.map(j => j.last).filter(Boolean).concat([{ at: '2026-11-11 14:00:00', job: 'Projects', ok: true, text: '2 created, 0 updated, 0 deleted, 0 archived', details: ['Conflict: notes.txt changed on both sides. Kept the newer, saved the other.'] }]), paused: false, config_path: 'C:\\Users\\me\\AppData\\Roaming\\PassiveSync\\config\\config.toml', load_error: null };
  window.calls = []; let onChanged = () => {};
  window.__TAURI__ = {
    core: { invoke: async (cmd, args) => {
      window.calls.push([cmd, args]);
      if (cmd === 'snapshot') return JSON.parse(JSON.stringify(state));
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

    // edit round trip keeps every setting
    await page.locator('.job').first().locator('button', { hasText: 'Edit' }).click();
    await shot(page, `editor`);
    await page.click('#editor-save');
    await page.waitForFunction(() => !document.getElementById('editor').open);
    let saved = await page.evaluate(() => window.calls.find(c => c[0] === 'save_job')[1]);
    assert(saved.original === 'Documents', 'edit names the original');
    assert(JSON.stringify(saved.job) === JSON.stringify({ name: 'Documents', source: 'C:\\Users\\me\\Documents', destination: '\\\\nas\\backups\\Documents', enabled: true, mode: 'one-way', trigger: { type: 'realtime', debounce_ms: 2000, rescan_secs: 900 }, copy: 'delta', propagate_deletes: true, archive: { enabled: true, retention_days: 90 }, exclude: ['*.tmp'] }), 'edit round trip unchanged: ' + JSON.stringify(saved.job));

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
    assert(saved.original === null && JSON.stringify(saved.job.trigger) === '{"type":"interval","every_secs":7200}' && saved.job.mode === 'two-way' && saved.job.archive.enabled === true && !('retention_days' in saved.job.archive), 'new job built right: ' + JSON.stringify(saved.job));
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
    await page.click('#tab-activity');
    await shot(page, `activity`);
    assert(await page.locator('#activity li').count() >= 3, 'activity listed');
    assert(errors.length === 0, 'no page errors ' + errors);
    await page.close();
  }
  // narrow window
  const page = await browser.newPage({ viewport: { width: 640, height: 600 } });
  await page.addInitScript(mock); await page.goto('file://' + path.join(ui, 'index.html')); await page.waitForSelector('.job');
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), 'no sideways scroll at 640px');
  await shot(page, `narrow`);
  await browser.close();
})();
