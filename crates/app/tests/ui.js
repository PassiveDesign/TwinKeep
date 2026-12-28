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
  // Local time a while back, in the form the app writes it.
  const back = (mins) => { const d = new Date(Date.now() - mins * 60000), p = (n) => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`; };
  const jobs = [
    { job: { name: 'Documents', source: '/home/me/Documents', destination: '/mnt/nas/backups/Documents', enabled: true, mode: 'one-way',
        trigger: { type: 'realtime', debounce_ms: 2000, rescan_secs: 900 }, copy: 'delta', propagate_deletes: true,
        archive: { enabled: true, retention_days: 90 }, exclude: ['*.tmp'], verify: true, snapshot: { enabled: true, full_scan_hours: 12 },
        compare_contents: true, include: ['*.docx', '*.pdf'], max_delete_percent: 40, bandwidth_limit_kbps: 2500 },
      running: false, retry: null, folder: { stats: { bytes: 5 * 1024 ** 3 + 300 * 1024 ** 2, files: 18204, folders: 1312, unreadable: 0 }, error: null },
      last: { at: back(5), job: 'Documents', ok: true, text: '1 created, 1 updated, 0 deleted, 1 archived; wrote 12 of 12 bytes', details: [], changes: 2, errors: 0 } },
    { job: { name: 'Projects', source: '/home/me/Projects', destination: '/media/me/Mirror/Projects', enabled: true, mode: 'two-way',
        trigger: { type: 'cron', expression: '0 30 2 * * *' }, copy: 'whole-file', propagate_deletes: true, archive: { enabled: false }, verify: false },
      running: true, started: back(3), progress: { phase: 'syncing', percent: 42, current: 'src/engine/plan.rs', done: 118, total: 2340 }, retry: null, last: null, folder: null },
    { job: { name: 'Photos', source: '/home/me/Pictures', destination: '/media/me/Backup/Pictures', enabled: false, mode: 'one-way',
        trigger: { type: 'interval', every_secs: 300 }, copy: 'whole-file', propagate_deletes: false, archive: { enabled: false }, verify: false },
      running: false, retry: null, folder: { stats: null, error: 'reading /home/me/Pictures: not found' },
      last: { at: back(60 * 26), job: 'Photos', ok: false, text: 'the source is empty, so the backup would delete everything in the destination. Check the source is connected, or run with force to go ahead', details: [], changes: 0, errors: 1 } },
    { job: { name: 'Music', source: '/Users/me/Music', destination: '/Volumes/Backup/Music', enabled: true, mode: 'one-way',
        trigger: { type: 'realtime', debounce_ms: 2000 }, copy: 'whole-file', propagate_deletes: true, archive: { enabled: false }, verify: false },
      running: false, retry: { failures: 3, at: '15:02:00' }, folder: { stats: { bytes: 900, files: 1, folders: 0, unreadable: 2 }, error: null },
      // an entry from before runs were counted
      last: { at: back(180), job: 'Music', ok: false, text: '0 created, 0 updated, 0 deleted, 0 archived; 2 failed', details: ['Failed: a.mp3: Access is denied.', 'Failed: b.mp3: Access is denied.'] } },
  ];
  if (window.noJobs) jobs.length = 0;
  const state = { jobs, activity: jobs.map(j => j.last).filter(Boolean).concat([{ at: '2026-11-11 14:00:00', job: 'Projects', ok: true, text: '2 created, 0 updated, 0 deleted, 0 archived', details: ['Conflict: notes.txt changed on both sides. Kept the newer, saved the other.'] }]), paused: false, config_path: '/home/me/.config/twinkeep/config.toml', load_error: null,
    settings: { theme: 'system', colourway: 'classic', start_at_login: false, max_parallel_jobs: 2, low_priority: false } };
  window.calls = []; let onChanged = () => {};
  // the runs on the timeline: Documents changed files, found nothing to do, and failed once; Projects is due in an hour
  const timelineFor = () => ({ now: back(0), lanes: state.jobs.map(({ job }) => ({ name: job.name,
    marks: job.name === 'Documents' ? [{ at: back(300), started: back(302), ok: false, changes: 0, errors: 1, text: 'destination folder is not reachable' }, { at: back(60), started: back(61), ok: true, changes: 0, errors: 0, text: 'Up to date' }, { at: back(5), started: back(6), ok: true, changes: 2, errors: 0, text: '1 created, 1 updated' }] : [],
    upcoming: job.name === 'Projects' ? [back(-60)] : [] })) });
  const g = (name, files, bytes) => ({ name, files, bytes });
  window.catView = { job: 'Documents', root: '/home/me/Documents', built_at: back(3), took_ms: 4200, summary: {
    files: 18204, folders: 1312, bytes: 5 * 1024 ** 3 + 300 * 1024 ** 2, unreadable: 0, empty_files: 12, empty_folders: 3, deepest: 9,
    kinds: [g('Images', 9000, 3.1e9), g('Video', 40, 1.2e9), g('Documents', 6100, 6.5e8), g('Spreadsheets', 900, 2.1e8), g('Other', 2164, 1.2e8)],
    extensions: [g('jpg', 8000, 2.6e9), g('mov', 40, 1.2e9), g('pdf', 4100, 5e8), g('heic', 1000, 5e8), g('xlsx', 900, 2.1e8), g('', 12, 3000)],
    sizes: [g('Under 100 KB', 6000, 2e8), g('100 KB to 1 MB', 4000, 1.5e9), g('1 to 10 MB', 8100, 2.5e9), g('10 to 100 MB', 100, 9e8), g('100 MB to 1 GB', 4, 6e8), g('Over 1 GB', 0, 0)],
    ages: [g('This week', 40, 1e7), g('This month', 300, 1e8), g('This year', 4000, 1e9), g('1 to 3 years', 9000, 3e9), g('3 to 10 years', 4864, 1.3e9), g('Over 10 years', 0, 0)],
    folders_by_size: [g('Photos', 9000, 3.1e9), g('Videos', 40, 1.2e9), g('Invoices', 4100, 5e8), g('', 30, 1e6)],
    largest: [{ path: 'Videos/Holiday 2024.mov', size: 6.1e8, mtime_ms: 0 }, { path: 'Videos/Wedding.mov', size: 4.2e8, mtime_ms: 0 }],
    oldest: null, newest: null,
    duplicates: [{ size: 4.2e8, paths: ['Videos/Wedding.mov', 'Videos/Copy of Wedding.mov'] }], duplicate_bytes: 4.3e8,
    problems: { long_paths: 2, long_path_examples: ['Photos/2019/a very long folder name/another/file.jpg'], bad_names: 1, bad_name_examples: ['Invoices/what?.pdf'], case_clashes: 0, case_clash_examples: [] } } };
  window.__TAURI__ = {
    core: { invoke: async (cmd, args) => {
      window.calls.push([cmd, args]);
      if (cmd === 'snapshot') return JSON.parse(JSON.stringify(state));
      if (cmd === 'job_log' && args.name !== 'Documents') return { path: `/home/me/.config/twinkeep/logs/${args.name.toLowerCase()}.log`, entries: [{ at: '2026-11-11 09:00:00', job: args.name, ok: true, text: `only run of ${args.name}`, details: [] }] };
      if (cmd === 'job_log') return { path: '/home/me/.config/twinkeep/logs/documents.log', entries: window.logCleared ? [] : [
        { at: '2026-11-11 16:02:10', job: 'Documents', ok: true, text: '1 created, 1 updated, 0 deleted, 1 archived, 2 verified; wrote 12 of 12 bytes', details: [], folders: ['(top folder): 1 updated', 'Invoices: 1 created'] },
        { at: '2026-11-11 15:40:00', job: 'Documents', ok: false, text: '0 created, 0 updated, 0 deleted, 0 archived; 2 failed', details: ['Failed: budget.xlsx: The process cannot access the file because it is being used by another process.', 'Failed: notes.txt: checksum mismatch: the copy does not match the source'] },
        { at: '2026-11-11 15:10:00', job: 'Documents', ok: false, text: 'destination folder /mnt/nas/backups/Documents is not reachable', details: [] },
      ] };
      if (cmd === 'clear_job_log') { window.logCleared = true; return; }
      if (cmd === 'timeline') return timelineFor();
      if (cmd === 'forecast') { if (args.trigger.type === 'cron' && args.trigger.expression === 'nonsense') throw 'bad cron expression "nonsense"'; return [back(-30), back(-150), back(-270)]; }
      if (cmd === 'catalogue') return window.catBuilt ? window.catView : null;
      if (cmd === 'build_catalogue') { window.catBuilt = true; return window.catView; }
      if (cmd === 'search_catalogue') return { rows: [{ path: 'Invoices/2024/jan.pdf', size: 52000, mtime_ms: 0 }], found: args.query === '.pdf' ? 412 : 1 };
      if (cmd === 'preview') return ['copy  a.txt  (source -> destination)', 'delete  old.txt  (on destination)'];
      if (cmd === 'plugin:dialog|open') return args.options.directory ? '/home/me/Picked' : '/home/me/jobs.toml';
      if (cmd === 'plugin:dialog|save') return '/home/me/saved-jobs.toml';
      if (cmd === 'export_jobs') return state.jobs.length;
      if (cmd === 'import_jobs') {
        if (window.importFails) throw '/home/me/jobs.toml is not a TwinKeep jobs file';
        state.jobs.push({ job: { ...state.jobs[0].job, name: 'Documents 2', enabled: false }, running: false, last: null, retry: null, folder: null });
        setTimeout(onChanged, 0);
        return { added: ['Documents 2'], renamed: [['Documents', 'Documents 2']], unchanged: 1 };
      }
      if (cmd === 'save_job') {
        if (args.job.name === 'bad/name') throw 'job name "bad/name" must be letters, digits, spaces, \'-\' or \'_\'';
        const i = state.jobs.findIndex(j => j.job.name === args.original);
        const view = { job: args.job, running: false, last: null, retry: null, folder: null };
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
    event: { listen: async (n, fn) => { if (n === 'changed') onChanged = fn; else if (n === 'progress') window.fire = (payload) => fn({ payload }); else window.fireCatalogue = (payload) => fn({ payload }); } },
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
    assert(await page.locator('.job').count() === 4, 'four jobs drawn');
    const card = (n) => page.locator('.job').nth(n);
    const detail = page.locator('#job-detail'), inspector = page.locator('#inspector');
    // picking a job shows it in full under the list
    const pick = async (n) => { const name = await card(n).locator('h3').innerText(); await card(n).locator('h3').click(); await page.waitForFunction((x) => document.getElementById('detail-name')?.textContent === x, name); };
    const button = (text) => detail.locator('button', { hasText: text });
    // Delete is in the job editor.
    const deleteSelected = async () => {
      await button('Edit').click();
      await page.waitForSelector('#editor[open]');
      await page.click('#editor-delete');
      await page.click('#confirm-ok');
      await page.waitForFunction(() => !document.getElementById('editor').open);
    };
    await pick(1);
    assert((await detail.innerText()).includes('Daily at 02:30'), 'daily cron described');
    assert(await button('Run now').count() === 0 && await button('Stop').count() === 1, 'a running job offers Stop in place of Run now');
    assert(!(await inspector.innerText()).includes('Checksum verify') && !(await inspector.innerText()).includes('Direction'), 'the inspector lists only options that are on, and does not repeat the line above the name');
    assert(!(await detail.locator('.crumb').innerText()).includes('Running') && (await detail.locator('.crumb').innerText()).includes('Two-way sync'), 'the line above the name does not repeat the state');
    const order = await inspector.locator('.cap').allInnerTexts();
    assert(order[0].toLowerCase() === 'figures', 'figures come first in the inspector: ' + order);
    await button('Stop').click();
    await page.waitForFunction(() => window.calls.some(c => c[0] === 'stop_job' && c[1].name === 'Projects'));
    assert(await button('Stopping…').isDisabled(), 'stop asks the app to stop the run, and says it is stopping');
    assert(!(await inspector.innerText()).includes('snapshot'), 'snapshot is not listed for a two-way job');
    await pick(0);
    assert(await page.locator('#inspector .flags li.on', { hasText: 'Checksum verify' }).count() === 1, 'verify shown for the job');
    assert(await page.locator('#inspector .flags li.on', { hasText: 'Destination snapshot, full check every 12 hours' }).count() === 1, 'snapshot shown for the job');
    assert((await inspector.innerText()).includes('*.docx, *.pdf') && (await inspector.innerText()).includes('At most 2.5 MB/s'), 'filters and limits shown for the job');

    // the timeline: a lane per job with its runs, the run under way and runs due
    await page.waitForFunction(() => document.querySelectorAll('.job .lane').length === 4 && document.querySelector('.job .lane .b'));
    const lane = (n) => card(n).locator('.lane');
    assert(await lane(0).locator('.b.done').count() === 1 && await lane(0).locator('.b.quiet').count() === 1 && await lane(0).locator('.b.fail').count() === 1, 'lane: runs that changed files, found nothing, and failed are told apart');
    assert(await lane(1).locator('.b.run').count() === 1 && await lane(1).locator('.b.next').count() === 1, 'lane: the run under way and the run due');
    assert(await lane(0).locator('.watch').count() === 1 && await lane(1).locator('.watch').count() === 0, 'lane: a real-time job shows it is watching');
    assert(await page.locator('.job .lane .now').count() === 4 && (await page.innerText('#axis')).includes('now'), 'lane: now is marked, and the axis is labelled');
    await lane(0).locator('.b.fail').hover({ force: true });
    assert(!(await page.isHidden('#tip')) && (await page.innerText('#tip')).includes('Failed') && (await page.innerText('#tip')).includes('not reachable'), 'lane: a mark says what the run did');
    await page.mouse.move(0, 0);
    await page.click('[data-range="week"]');
    await page.waitForFunction(() => document.getElementById('ov-title').textContent === 'This week');
    assert(await page.evaluate(() => window.calls.some(c => c[0] === 'timeline' && c[1].backHours === 144 && c[1].aheadHours === 24)), 'range: a week asks for six days back and one ahead');
    await page.click('[data-range="day"]');
    assert((await page.innerText('#status-running')).includes('1 running') && (await page.innerText('#status-failing')).includes('1 needs attention') && (await page.innerText('#status-next')).includes('Projects'), 'status bar: running, failing, and next due: ' + await page.innerText('footer.status'));
    await shot(page, 'timeline');

    await page.waitForSelector('#log-list li');
    assert(await page.innerText('#log-title') === 'Log of "Documents"' && await card(0).getAttribute('aria-current') === 'true', 'first job is selected to start with');
    // the written status under each title
    const status = (n) => card(n).locator('h3 + .status').innerText();
    assert(await status(0) === 'Up to date. Watching for changes.', 'status: up to date: ' + await status(0));
    assert(await status(1) === 'Running now…', 'status: running');
    // the progress bar of a running job
    assert(await page.locator('#job-detail .progress').count() === 0, 'a job not running has no progress bar');
    await pick(1);
    const bar = detail.locator('.progress progress'), barText = () => detail.locator('.progress-text').innerText();
    assert(await page.locator('#job-detail .progress').count() === 1 && await card(1).locator('.glyph').innerText() === '42%', 'the running job has a progress bar, and its row shows the figure');
    assert(await bar.evaluate(el => el.value) === 42 && (await barText()).includes('42% · 118 of 2,340') && (await barText()).includes('src/engine/plan.rs'), 'progress: percentage, count and current file: ' + await barText());
    await page.evaluate(() => { window.marked = document.querySelectorAll('.job')[1]; window.fire({ job: 'Projects', progress: { phase: 'syncing', percent: 77, current: 'docs/guide.md', done: 1802, total: 2340 } }); });
    assert(await bar.evaluate(el => el.value) === 77 && (await barText()).includes('77% · 1,802 of 2,340') && (await barText()).includes('docs/guide.md'), 'progress: follows the run: ' + await barText());
    assert(await card(1).locator('.glyph').innerText() === '77%' && await detail.locator('.fig').innerText() === '77%', 'progress: the row and the figure follow the run');
    assert(await page.evaluate(() => window.marked === document.querySelectorAll('.job')[1]), 'progress: the list is not redrawn for it');
    await page.evaluate(() => window.fire({ job: 'Projects', progress: { phase: 'scanning', percent: 0, current: null, done: 0, total: 0 } }));
    assert(await bar.evaluate(el => el.matches(':indeterminate')) && (await barText()).includes('Checking the folders'), 'progress: undecided while the folders are read');
    await page.evaluate(() => window.fire({ job: 'Projects', progress: { phase: 'syncing', percent: 42, current: 'src/engine/plan.rs', done: 118, total: 2340 } }));
    assert((await status(2)).startsWith('Turned off'), 'status: off');
    assert((await status(3)).includes('Failed 3 times in a row. Waiting before the next try, at 15:02:00.'), 'status: back-off is shown');
    assert(await card(3).locator('h3 + .status.bad').count() === 1, 'a failing job is shown in the colour the timeline uses for failed');
    // the axis: no label is cut off at either end
    const clipped = await page.evaluate(() => { const a = document.getElementById('axis').getBoundingClientRect(); return [...document.querySelectorAll('#axis span')].filter(s => { const r = s.getBoundingClientRect(); return r.left < a.left || r.right > a.right; }).map(s => s.textContent); });
    assert(clipped.length === 0, 'axis: no label is cut off: ' + clipped);
    // compact rows
    const rowHeight = () => card(0).evaluate(el => el.getBoundingClientRect().height);
    const tall = await rowHeight();
    await page.click('#compact');
    assert(await rowHeight() < 32 && tall < 46 && await card(0).locator('.status').isHidden(), `compact: one line per job (${tall} then ${await rowHeight()} px)`);
    await page.click('#compact');
    await pick(2);
    await detail.locator('.switch input').check();
    await page.waitForFunction(() => document.querySelectorAll('.job')[2].innerText.includes('Needs attention: the source is empty'));
    assert(await page.locator('button', { hasText: 'Run anyway' }).count() === 1 && await button('Run anyway').count() === 1, 'blocked job offers override');
    assert(await page.innerText('#log-title') === 'Log of "Photos"', 'picking a job shows its log');

    // last run and folder sections
    const facts = async (n, which) => { await pick(n); return (await page.locator(`#inspector .fact.${which} li`).allInnerTexts()).join(' | '); };
    assert(await facts(0, 'last-run') === '5 minutes ago | 2 changes | 0 errors', 'last run: ' + await facts(0, 'last-run'));
    assert(await facts(1, 'last-run') === 'Not run yet', 'last run: none yet');
    assert(await facts(2, 'last-run') === '1 day ago | 0 changes | 1 error', 'last run failed: ' + await facts(2, 'last-run'));
    assert(await facts(3, 'last-run') === '3 hours ago | 0 changes | 2 errors', 'last run from an old log entry: ' + await facts(3, 'last-run'));
    assert(await facts(0, 'folder') === '5.3 GB | 18,204 files | 1,312 folders', 'folder: ' + await facts(0, 'folder'));
    assert(await facts(1, 'folder') === 'Measuring…', 'folder: being measured');
    assert(await facts(2, 'folder') === 'Cannot be read', 'folder: unreadable');
    assert(await facts(3, 'folder') === '900 bytes | 1 file | 0 folders | 2 not readable', 'folder: small, partly unreadable: ' + await facts(3, 'folder'));
    const gaps = await page.evaluate(() => { const c = [...document.querySelectorAll('.job')].map(e => e.getBoundingClientRect()); return c[1].top - c[0].bottom; });
    assert(gaps <= 1, 'jobs sit in one table: ' + gaps + 'px');

    // the log panel at the bottom follows the selected job
    await card(0).locator('h3').click();
    await page.waitForFunction(() => document.querySelectorAll('#log-list > li').length === 3);
    assert(await page.locator('#log-list > li').first().locator('.folders li').allInnerTexts().then(t => t.join('|')) === '(top folder): 1 updated|Invoices: 1 created', 'log: a line for each subfolder that changed');
    const panel = await page.evaluate(() => { const r = document.getElementById('log').getBoundingClientRect(), j = document.getElementById('jobs').getBoundingClientRect(); return { below: r.top >= j.bottom, inView: r.bottom <= innerHeight + 1, pageScrolls: document.documentElement.scrollHeight > innerHeight }; });
    assert(panel.below && panel.inView && !panel.pageScrolls, 'log panel is under the job list and stays in view: ' + JSON.stringify(panel));
    assert(await page.locator('#log-list > li').count() === 3, 'log lists every run');
    assert((await page.innerText('#log-note')).includes('3 runs logged, 2 with errors'), 'log counts errors');
    await page.check('#log-errors');
    assert(await page.locator('#log-list > li').count() === 2, 'errors-only filter');
    assert((await page.innerText('#log-list')).includes('checksum mismatch'), 'per-file errors are listed');
    await page.uncheck('#log-errors');
    await card(3).locator('h3').click();
    await page.waitForFunction(() => document.getElementById('log-list').innerText.includes('only run of Music'));
    assert(await page.innerText('#log-title') === 'Log of "Music"' && await page.locator('#log-list > li').count() === 1 && await card(3).getAttribute('aria-current') === 'true' && await card(0).getAttribute('aria-current') === 'false', 'selecting a job shows only its log');
    assert((await page.innerText('#log-path')).includes('music.log'), 'log path follows the job');
    await card(0).focus(); await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.querySelectorAll('#log-list > li').length === 3);
    assert(await page.innerText('#log-title') === 'Log of "Documents"', 'a job can be selected from the keyboard');
    await page.evaluate(() => document.activeElement.blur());
    await page.keyboard.press('j');
    await page.waitForFunction(() => document.getElementById('detail-name').textContent === 'Projects');
    await page.keyboard.press('k');
    await page.waitForFunction(() => document.getElementById('detail-name').textContent === 'Documents');
    assert(true, 'J and K move through the jobs');
    await page.keyboard.press('e');
    await page.waitForSelector('#editor[open]');
    assert(await page.inputValue('#f-name') === 'Documents', 'E edits the selected job');
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.getElementById('editor').open);
    await page.evaluate(() => document.activeElement.blur());
    await page.keyboard.press('r');
    assert(await page.evaluate(() => window.calls.some(c => c[0] === 'run_now' && c[1].name === 'Documents')), 'R runs the selected job');
    await shot(page, `log`);
    await page.click('#log-clear');
    await page.waitForFunction(() => document.querySelectorAll('#log-list li').length === 0);
    assert((await page.innerText('#log-note')).includes('Nothing logged yet'), 'log can be cleared');
    assert(await page.locator('dialog#log').count() === 0 && await page.locator('.job button', { hasText: /^Log$/ }).count() === 0, 'the log is no longer a pop-up');

    // export and import, from Preferences
    assert(await page.locator('header #import-jobs, header #export-jobs').count() === 0 && (await page.innerText('#view-prefs')).includes('/home/me/.config/twinkeep/config.toml'), 'import, export and the jobs file are in Preferences');
    await page.click('#tab-prefs');
    await page.click('#export-jobs');
    await page.waitForSelector('#banner-info:not([hidden])');
    assert(await page.innerText('#banner-info') === '4 jobs saved to /home/me/saved-jobs.toml' && await page.evaluate(() => window.calls.some(c => c[0] === 'export_jobs' && c[1].path === '/home/me/saved-jobs.toml')), 'export asks where, then saves there');
    await page.click('#import-jobs');
    await page.waitForFunction(() => document.querySelectorAll('.job').length === 5);
    await page.click('#tab-jobs');
    const told = await page.innerText('#banner-info');
    assert(told.includes('1 job added, turned off') && told.includes('so the new one is "Documents 2"') && told.includes('1 job was already here'), 'import says what it did: ' + told);
    assert(await page.innerText('#log-title') === 'Log of "Documents 2"' && (await status(4)).startsWith('Turned off'), 'imported job is selected and off');
    await shot(page, `imported`);
    await page.evaluate(() => { window.importFails = true; });
    await page.click('#tab-prefs');
    await page.click('#import-jobs');
    await page.waitForSelector('#banner-error:not([hidden])');
    assert((await page.innerText('#banner-error')).includes('Could not import: /home/me/jobs.toml is not a TwinKeep jobs file'), 'a bad import file is explained');
    await page.click('#banner-error'); await page.click('#banner-info');
    await page.click('#tab-jobs');
    assert(await button('Delete').count() === 0, 'delete is not beside the everyday actions');
    await deleteSelected();
    await page.waitForFunction(() => document.querySelectorAll('.job').length === 4);
    assert(await page.innerText('#log-title') === 'Log of "Music"', 'deleting the selected job selects a neighbour');
    await deleteSelected();
    await page.waitForFunction(() => document.querySelectorAll('.job').length === 3);

    // edit round trip keeps every setting
    await pick(0);
    await button('Edit').click();
    await page.waitForSelector('#editor[open]');
    await page.waitForFunction(() => document.getElementById('schedule').innerText.includes('Runs as soon as files change'));
    assert((await page.innerText('#schedule')).includes('checks everything every 15 minutes'), 'editor: the schedule is described: ' + await page.innerText('#schedule'));
    await shot(page, `editor`);
    await page.click('#editor-save');
    await page.waitForFunction(() => !document.getElementById('editor').open);
    let saved = await page.evaluate(() => window.calls.find(c => c[0] === 'save_job')[1]);
    assert(saved.original === 'Documents', 'edit names the original');
    assert(JSON.stringify(saved.job) === JSON.stringify({ name: 'Documents', source: '/home/me/Documents', destination: '/mnt/nas/backups/Documents', enabled: true, mode: 'one-way', trigger: { type: 'realtime', debounce_ms: 2000, rescan_secs: 900 }, copy: 'delta', propagate_deletes: true, archive: { enabled: true, retention_days: 90 }, verify: true, snapshot: { enabled: true, full_scan_hours: 12 }, compare_contents: true, exclude: ['*.tmp'], include: ['*.docx', '*.pdf'], max_delete_percent: 40, bandwidth_limit_kbps: 2500 }), 'edit round trip unchanged: ' + JSON.stringify(saved.job));

    // new job, with a bad name first
    await page.click('#new-job');
    await page.click('#editor-save');
    assert((await page.innerText('#editor-error')).includes('A name is needed'), 'empty form explains');
    await page.fill('#f-name', 'bad/name');
    await page.click('.browse[data-for="f-source"]');
    assert(await page.inputValue('#f-source') === '/home/me/Picked', 'browse fills the field');
    await page.fill('#f-destination', '/media/me/Out');
    await page.check('#f-snapshot');
    assert(await page.isVisible('#snapshot-options') && await page.inputValue('#f-snapshot-hours') === '24', 'snapshot option opens its settings, 24 hours to start');
    await page.check('input[name="mode"][value="two-way"]');
    assert(await page.isDisabled('#f-snapshot') && await page.isVisible('#snapshot-two-way') && await page.isHidden('#snapshot-options'), 'snapshot is not offered for two-way sync');
    await page.selectOption('#f-trigger', 'cron');
    await page.fill('#f-cron', 'nonsense');
    await page.waitForFunction(() => document.getElementById('schedule').innerText.includes('bad cron expression'));
    assert(true, 'editor: a schedule the app cannot read is explained before saving');
    await page.selectOption('#f-trigger', 'interval');
    await page.fill('#f-every', '2'); await page.selectOption('#f-every-unit', '3600');
    await page.waitForFunction(() => document.getElementById('schedule').innerText.includes('Runs 3 times in the next 24 hours'));
    assert(await page.locator('#schedule .lane .b.next').count() === 3 && await page.evaluate(() => window.calls.some(c => c[0] === 'forecast' && c[1].trigger.every_secs === 7200)), 'editor: the runs to come are drawn as the form changes');
    await shot(page, 'editor-schedule');
    await page.check('#f-archive');
    assert(await page.isVisible('#delete-limit-options') && await page.inputValue('#f-delete-percent') === '50' && await page.isHidden('#bandwidth-options'), 'a new job starts with a 50% deletion limit, bandwidth limit off');
    await page.check('#f-bandwidth'); await page.fill('#f-bandwidth-mb', '0');
    await page.click('#editor-save');
    assert((await page.innerText('#editor-error')).includes('bandwidth limit must be above zero'), 'bad bandwidth limit explained');
    await page.uncheck('#f-bandwidth');
    await page.click('#editor-save');
    await page.waitForSelector('#editor-error:not([hidden])');
    assert((await page.innerText('#editor-error')).includes('job name'), 'backend error shown in the form');
    await page.fill('#f-name', 'New one');
    await page.click('#editor-save');
    await page.waitForFunction(() => !document.getElementById('editor').open);
    saved = await page.evaluate(() => window.calls.filter(c => c[0] === 'save_job').pop()[1]);
    assert(saved.original === null && JSON.stringify(saved.job.trigger) === '{"type":"interval","every_secs":7200}' && saved.job.mode === 'two-way' && saved.job.archive.enabled === true && !('retention_days' in saved.job.archive) && saved.job.verify === false && saved.job.snapshot.enabled === false && !('shadow_copy' in saved.job) && saved.job.compare_contents === false && saved.job.include.length === 0 && saved.job.max_delete_percent === 50 && !('bandwidth_limit_kbps' in saved.job), 'new job built right: ' + JSON.stringify(saved.job));
    await page.waitForFunction(() => document.querySelectorAll('.job').length === 4);

    // catalogue: built on request, then searched
    await pick(0);
    await button('Catalogue').click();
    await page.waitForFunction(() => document.getElementById('cat-note').textContent.startsWith('No catalogue yet'));
    assert(await page.isHidden('#cat-body') && await page.innerText('#cat-build') === 'Build catalogue', 'catalogue: offers to build the first one');
    await page.click('#cat-build');
    await page.waitForSelector('#cat-body:not([hidden])');
    assert((await page.innerText('#cat-note')).startsWith('Built 3 minutes ago from /home/me/Documents'), 'catalogue: says when it was built: ' + await page.innerText('#cat-note'));
    assert(await page.locator('#cat-kinds tbody tr').count() === 5 && (await page.locator('#cat-kinds tbody tr').first().innerText()).includes('Images'), 'catalogue: kinds listed, biggest first');
    assert((await page.locator('#cat-exts tbody tr').last().innerText()).includes('(no extension)') && (await page.locator('#cat-exts tbody tr').first().innerText()).includes('.jpg'), 'catalogue: types listed');
    assert(await page.locator('#cat-sizes tbody tr').count() === 5, 'catalogue: empty size ranges are left out');
    const widths = await page.$$eval('#cat-kinds .cat-bar', bars => bars.map(b => b.getBoundingClientRect().width));
    assert(widths[0] > widths[1] && widths[1] > widths[4] && widths[4] > 0, 'catalogue: bars follow size: ' + widths);
    assert((await page.innerText('#cat-dupes-note')).includes('would free') && (await page.innerText('#cat-problems')).includes('1 name some drives and shares do not allow'), 'catalogue: duplicates and name problems shown');
    await page.fill('#cat-search', '.pdf');
    await page.waitForFunction(() => !document.getElementById('cat-found').hidden);
    assert((await page.innerText('#cat-found')).includes('412 found. The first 1 are shown.') && (await page.innerText('#cat-results')).includes('Invoices/2024/jan.pdf'), 'catalogue: search finds files');
    await shot(page, 'catalogue');
    await page.evaluate(() => document.querySelector('#catalogue .cat-body').scrollTop = 10000);
    await shot(page, 'catalogue-lower');
    await page.click('#catalogue [data-close]');

    // preview, pause, delete, activity
    await button('Preview').click();
    await page.waitForSelector('#preview-list li');
    assert(await page.locator('#preview-list li.op-u').count() === 1 && await page.locator('#preview-list li.op-d').count() === 1 && (await page.innerText('#preview-sum')).includes('files to copy'), 'preview: changes are counted by kind');
    await shot(page, `preview`);
    await page.click('#preview-run');
    assert(await page.evaluate(() => window.calls.some(c => c[0] === 'run_now' && c[1].name === 'Documents' && c[1].force === false)), 'preview can start the run');
    await page.click('#pause');
    await page.waitForSelector('#banner-paused:not([hidden])');
    assert(await page.innerText('#pause') === 'Resume syncing' && (await page.innerText('#status-mode')).toLowerCase() === 'paused', 'pause toggles, and the status bar says so');
    await pick(3);
    await deleteSelected();
    await page.waitForFunction(() => document.querySelectorAll('.job').length === 3);
    assert(true, 'delete asks then removes');
    // preferences
    await page.click('#tab-prefs');
    assert(await page.inputValue('#p-parallel') === '2' && await page.isVisible('#p-startup') && await page.isVisible('#p-low'), 'preferences show saved values');
    await page.selectOption('#p-theme', 'dark');
    await page.waitForFunction(() => document.documentElement.dataset.mode === 'dark');
    const darkBg = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
    assert(darkBg === 'rgb(17, 17, 19)', 'dark theme applies on a light system: ' + darkBg);
    const darkTokens = await page.evaluate(() => [...['--lane', '--done', '--quiet', '--accent']].map(n => getComputedStyle(document.documentElement).getPropertyValue(n).trim()));
    assert(darkTokens[0].includes('color-mix') && darkTokens[3] === '#4f9dff', 'dark mode keeps its own lane colour and accent: ' + JSON.stringify(darkTokens));
    await page.fill('#p-parallel', '4'); await page.locator('#p-parallel').blur();
    // colourways
    const accent = () => page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--accent').trim());
    assert(await page.locator('#p-ways input').count() === 6 && await page.isChecked('#p-ways input[value="classic"]'), 'six colourways, classic to start');
    const seen = new Set([await accent()]);
    for (const way of ['forest', 'ocean', 'ember', 'violet', 'mono']) {
      await page.locator(`.way:has(input[value="${way}"])`).click();
      await page.waitForFunction((w) => document.documentElement.dataset.colourway === w, way);
      seen.add(await accent());
      if (way === 'forest') await shot(page, 'preferences-forest-dark');
    }
    assert(seen.size === 6, 'each colourway has its own colours: ' + [...seen]);
    await page.selectOption('#p-theme', 'light');
    await page.waitForFunction(() => document.documentElement.dataset.mode === 'light');
    assert(!seen.has(await accent()), 'a colourway has a separate light form: ' + await accent());
    await page.selectOption('#p-theme', 'dark');
    await page.locator('.way:has(input[value="forest"])').click();
    await page.waitForFunction(() => document.documentElement.dataset.colourway === 'forest');
    const family = await page.evaluate(async () => { await document.fonts.ready; await document.fonts.load('400 14px "JetBrains Mono"'); return { body: getComputedStyle(document.body).fontFamily, path: getComputedStyle(document.querySelector('#config-path')).fontFamily, loaded: ['IBM Plex Sans', 'JetBrains Mono'].every(name => [...document.fonts].some(f => f.family.includes(name) && f.status === 'loaded')) }; });
    assert(family.body.includes('IBM Plex Sans') && family.path.includes('JetBrains Mono') && family.loaded, 'the page is set in Plex Sans, paths in JetBrains Mono, and both load: ' + JSON.stringify(family));
    await page.check('#p-startup');
    await page.check('#p-low');
    await page.waitForFunction(() => window.calls.filter(c => c[0] === 'save_settings').pop()[1].settings.low_priority === true);
    let prefs = await page.evaluate(() => window.calls.filter(c => c[0] === 'save_settings').pop()[1].settings);
    assert(JSON.stringify(prefs) === JSON.stringify({ theme: 'dark', colourway: 'forest', start_at_login: true, max_parallel_jobs: 4, low_priority: true }), 'every preference is saved: ' + JSON.stringify(prefs));
    await shot(page, `preferences`);
    await page.fill('#p-parallel', '0'); await page.locator('#p-parallel').blur();
    assert((await page.innerText('#prefs-error')).includes('1 to 16'), 'bad number is refused');
    await page.fill('#p-parallel', '13'); await page.locator('#p-parallel').blur();
    await page.waitForFunction(() => document.getElementById('prefs-error').textContent === 'unlucky');
    await page.waitForFunction(() => document.getElementById('p-parallel').value === '4');
    assert(true, 'a save the app rejects is shown and the control goes back');
    await page.selectOption('#p-theme', 'system');
    await page.waitForFunction(() => document.documentElement.dataset.mode === 'light');
    await page.emulateMedia({ colorScheme: 'dark' });
    await page.waitForFunction(() => document.documentElement.dataset.mode === 'dark');
    await page.emulateMedia({ colorScheme: 'light' });
    await page.waitForFunction(() => document.documentElement.dataset.mode === 'light');
    assert(true, 'theme can go back to following the system, and follows it live');
    assert(await page.evaluate(() => JSON.parse(localStorage.getItem('look')).colourway) === 'forest', 'the look is remembered for the next start');

    await page.click('#tab-activity');
    await shot(page, `activity`);
    assert(await page.locator('#activity li').count() >= 3, 'activity listed');
    assert(errors.length === 0, 'no page errors ' + errors);
    await page.close();
  }
  // forced light on a dark system
  {
    const page = await browser.newPage({ viewport: { width: 980, height: 700 }, colorScheme: 'dark' });
    await page.addInitScript(mock); await page.goto('file://' + path.join(ui, 'index.html')); await page.waitForSelector('.job');
    await page.click('#tab-prefs');
    await page.selectOption('#p-theme', 'light');
    await page.waitForFunction(() => document.documentElement.dataset.mode === 'light');
    const bg = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
    assert(bg === 'rgb(244, 243, 240)', 'light theme applies on a dark system: ' + bg);
    const lightTokens = await page.evaluate(() => { const s = getComputedStyle(document.documentElement); return { lane: s.getPropertyValue('--lane').trim(), done: s.getPropertyValue('--done').trim(), ink: s.getPropertyValue('--text').trim() }; });
    assert(lightTokens.lane === '#eae8e3' && lightTokens.done.includes('58%') && lightTokens.ink === '#15171a', 'light mode has its own ground, lane strip and greys: ' + JSON.stringify(lightTokens));
    assert(!(await page.content()).includes('administrator') && !(await page.content()).includes('Shadow copy'), 'no Windows-only options are left');
    await page.close();
  }
  // no jobs yet
  {
    const page = await browser.newPage({ viewport: { width: 980, height: 700 }, colorScheme: 'dark' });
    await page.addInitScript(() => { window.noJobs = true; });
    await page.addInitScript(mock); await page.goto('file://' + path.join(ui, 'index.html'));
    await page.waitForSelector('#no-jobs:not([hidden])');
    assert(await page.isHidden('.overview') && await page.isHidden('#inspector') && await page.isVisible('#new-job-empty') && await page.isVisible('#import-jobs-empty'), 'with no jobs, the page explains what a job is and offers to make or import one');
    await shot(page, 'empty');
    await page.keyboard.press('n');
    await page.waitForSelector('#editor[open]');
    assert(true, 'N starts a new job');
    await page.close();
  }
  // narrow windows: the parts stack and none is drawn over another
  for (const [width, height] of [[820, 700], [640, 480]]) {
    const page = await browser.newPage({ viewport: { width, height } });
    await page.addInitScript(mock); await page.goto('file://' + path.join(ui, 'index.html')); await page.waitForSelector('#log-list li');
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), `no sideways scroll at ${width}px`);
    const boxes = await page.evaluate(() => ['.overview', '#job-detail', '#log', '#inspector'].map(s => { const r = document.querySelector(s).getBoundingClientRect(); return [s, r.top, r.bottom]; }));
    const overlaps = boxes.slice(1).filter(([, top], i) => top < boxes[i][2] - 1).map(([s]) => s);
    assert(overlaps.length === 0, `at ${width}px nothing overlaps: ` + JSON.stringify(boxes));
    assert(await page.evaluate(() => document.getElementById('log-list').clientHeight >= 100), `at ${width}px the log has room`);
    assert(await page.evaluate(() => document.querySelector('header.top').getBoundingClientRect().height <= 49), `at ${width}px the top bar stays on one row`);
    if (width === 640) await shot(page, `narrow`);
    await page.close();
  }
  await browser.close();
})();
