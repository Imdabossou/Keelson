// The mistakes a form can let through: pressing twice, typing faster than the list, a price in the wrong currency, a lost
// signal. Usage, with a server running on a fresh demo database:
//   BASE=http://127.0.0.1:8080 EMAIL=... PASSWORD=... CHROME=/usr/bin/chromium node tests/ui/forms.cjs
// APP_JS=file runs the same checks on another copy of app.js, and every check is run so that all that fail are listed.
const { chromium } = require('playwright-core');
const assert = require('node:assert');
const fs = require('node:fs');

const BASE = process.env.BASE || 'http://127.0.0.1:8080';

(async () => {
  const browser = await chromium.launch({ executablePath: process.env.CHROME || '/usr/bin/chromium', args: ['--no-sandbox'] });
  const open = async (options = {}) => {
    const ctx = await browser.newContext({ viewport: { width: 1360, height: 860 }, serviceWorkers: 'block', ...options });
    if (process.env.APP_JS) await ctx.route('**/app.js', (r) => r.fulfill({ contentType: 'text/javascript', body: fs.readFileSync(process.env.APP_JS, 'utf8') }));
    const page = await ctx.newPage();
    page.on('dialog', (d) => d.accept());
    await page.goto(BASE + '/');
    await page.fill('input[type=email]', process.env.EMAIL);
    await page.fill('input[type=password]', process.env.PASSWORD);
    await page.click('button[type=submit]');
    // Run after smoke.cjs there are several companies to choose from; the demo company is the one with records in it.
    await page.waitForSelector('.tiles, .company-choice');
    if (await page.locator('.company-choice').count()) await page.locator('.company-choice', { hasText: 'Harbour' }).click();
    await page.waitForSelector('.tiles');
    return { ctx, page };
  };
  const { ctx, page } = await open();
  const call = (method, path, body) => page.evaluate(async ([m, p, b]) => {
    const r = await fetch('/api' + p, { method: m, headers: { 'Content-Type': 'application/json' }, body: b === undefined ? undefined : JSON.stringify(b) });
    const j = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error(`${m} ${p}: ${r.status} ${JSON.stringify(j)}`);
    return j;
  }, [method, path, body]);
  const show = async (hash, wait) => { await page.goto(BASE + '/#/'); await page.waitForSelector('.tiles'); await page.goto(BASE + hash); await page.waitForSelector(wait); };
  const field = (label) => page.locator('.field', { has: page.locator(`label:text-is("${label}"), label:has-text("${label} *")`) }).first();
  const pick = async (box, text) => { const input = box.locator('input').first(); await input.click(); await input.fill(text); await page.waitForTimeout(500); await page.locator('.picker-list button').first().click(); await page.waitForTimeout(400); };
  const cell = (n) => page.locator('table.lines tbody tr').first().locator('td').nth(n);
  const column = async (label) => (await page.locator('table.lines thead th').allInnerTexts()).findIndex((t) => t.trim().toLowerCase().startsWith(label.toLowerCase()));
  const id = async (res, q) => (await call('GET', `/r/${res}/lookup?q=${encodeURIComponent(q)}`)).rows[0].id;
  // Holds answers from the server back a while, as a slow line does.
  const slowly = async (glob, ms, fn) => { const wait = async (r) => { await new Promise((ok) => setTimeout(ok, ms)); await r.continue().catch(() => {}); }; await page.route(glob, wait); try { await fn(); } finally { await page.unroute(glob, wait); } };

  const failed = [];
  const check = async (name, fn) => { try { await fn(); console.log('ok:', name); } catch (e) { failed.push(name); console.log('FAILED:', name, '-', String(e.message).split('\n')[0]); } };

  await check('pressing Create twice makes one record', async () => {
    await show('/#/r/contacts/new', '.form-grid');
    const name = `Twice ${Date.now()}`;
    await field('Name').locator('input').fill(name);
    await slowly('**/api/r/contacts', 400, async () => { await page.locator('.bar-actions button', { hasText: 'Create' }).dblclick(); await page.waitForTimeout(1500); });
    assert.strictEqual((await call('GET', `/r/contacts?q=${encodeURIComponent(name)}`)).total, 1);
  });

  await check('an item is priced in the customer\'s currency', async () => {
    await show('/#/r/ar_invoices/new', 'table.lines');
    await pick(field('Customer'), 'Fjordhus');
    await pick(cell(0), 'FG-CAB');
    const rates = (await call('GET', '/r/exchange_rates?filter.currency=EUR&sort=rate_date&dir=desc')).rows;
    const today = new Date().toISOString().slice(0, 10);
    const rate = Number(rates.find((r) => r.rate_date <= today).rate);
    const price = cell(await column('Unit price')).locator('input');
    assert.ok(Math.abs(Number(await price.inputValue()) - 385 / rate) < 0.001, `385 in euros at ${rate}: ${await price.inputValue()}`);
    // Another customer, and what nobody typed over follows the currency back.
    await pick(field('Customer'), 'Alder');
    await page.waitForTimeout(500);
    assert.strictEqual(Number(await cell(await column('Unit price')).locator('input').inputValue()), 385);
    // A price someone typed is theirs.
    await cell(await column('Unit price')).locator('input').fill('300');
    await pick(field('Customer'), 'Fjordhus');
    await page.waitForTimeout(500);
    assert.strictEqual(Number(await cell(await column('Unit price')).locator('input').inputValue()), 300);
  });

  await check('Enter before the list has caught up picks what was typed', async () => {
    await show('/#/r/ar_invoices/new', 'table.lines');
    const box = field('Customer').locator('input').first();
    await box.click();
    await page.waitForSelector('.picker-list button');
    await box.fill('Fjordhus');
    await box.press('Enter');
    await page.waitForTimeout(900);
    assert.match(await box.inputValue(), /Fjordhus/);
  });

  await check('a slow answer to an earlier search does not replace the later one', async () => {
    await show('/#/r/customers', 'tbody tr.link');
    const slow = async (r) => { if (/q=F(&|$)/.test(r.request().url())) await new Promise((ok) => setTimeout(ok, 1200)); await r.continue().catch(() => {}); };
    await page.route('**/api/r/customers?*', slow);
    const box = page.locator('.toolbar input[type=search]');
    await box.fill('F'); await page.waitForTimeout(350);
    await box.fill('Fjordhus'); await page.waitForTimeout(1900);
    const n = await page.locator('tbody tr.link').count();
    await page.unroute('**/api/r/customers?*', slow);
    assert.strictEqual(n, 1);
  });

  await check('a pay group fills in how often it is paid and from where', async () => {
    const bank = await id('bank_accounts', '');
    await call('POST', '/r/pay_groups', { code: `FG${Date.now() % 100000}`, name: 'Fast group', periods_per_year: '26', bank_account_id: bank });
    await show('/#/r/pay_runs/new', '.form-grid');
    await pick(field('Pay group'), 'Fast group');
    await page.waitForTimeout(400);
    assert.strictEqual(await field('Pay frequency').locator('select').inputValue(), '26');
    assert.notStrictEqual(await field('Pay from').locator('input').first().inputValue(), '');
    // Which payday of the tax year it is follows the date, however often they are paid.
    const says = async (date) => { await field('Pay date').locator('input').first().fill(date); await page.waitForTimeout(150); return [await field('Tax year starts').locator('input').first().inputValue(), await field('Period number').locator('input').first().inputValue()]; };
    assert.deepStrictEqual(await says('2026-05-08'), ['2026-04-06', '3']);
    assert.deepStrictEqual(await says('2027-04-05'), ['2026-04-06', '27'], 'the payday left over');
    await field('Pay frequency').locator('select').selectOption('12');
    assert.deepStrictEqual(await says('2027-04-06'), ['2027-04-06', '1']);
  });

  await check('saving still works after an action was thought better of', async () => {
    const inv = (await call('POST', '/r/ar_invoices', { party_id: await id('customers', 'Alder'), lines: [{ description: 'Work', qty: '1', unit_price: '10' }] })).id;
    await call('POST', `/r/ar_invoices/${inv}/actions/release`, {});
    const cust = (await call('POST', '/r/customers', { code: `Z${Date.now() % 1000000}`, name: 'Second thoughts' })).id;
    const res = (await call('GET', '/meta')).resources.find((r) => r.name === 'customers');
    const action = res.actions.find((a) => (a.params.length || a.confirm) && !a.when.length && !['email', 'send_email'].includes(a.name));
    await show(`/#/r/customers/${cust}`, '.form-grid');
    await field('Name').locator('input').fill('Second thoughts Ltd');
    await page.evaluate((label) => { [...document.querySelectorAll('.bar-actions button')].find((b) => b.textContent === label).click(); }, action.label);
    await page.locator('dialog button', { hasText: 'Cancel' }).click();
    await page.waitForTimeout(600);
    await field('Name').locator('input').fill('Third thoughts Ltd');
    await page.locator('.bar-actions button', { hasText: 'Save' }).click();
    await page.waitForTimeout(700);
    assert.strictEqual((await call('GET', `/r/customers/${cust}`)).name, 'Third thoughts Ltd', await page.locator('#msg').innerText());
  });

  await check('the till sells once however often it is pressed, and asks when a code is not clear', async () => {
    const tills = (await call('GET', '/r/pos_registers?filter.active=true')).rows;
    if (!tills.length) await call('POST', '/r/pos_registers', { code: 'T1', name: 'Front', warehouse_id: await id('warehouses', 'MAIN'), bank_account_id: await id('bank_accounts', ''), customer_id: await id('customers', 'Alder') });
    const std = await id('tax_codes', 'STD');
    const code = `QX${Date.now() % 100000}-`;
    await call('POST', '/r/items', { sku: `${code}1`, name: 'Zeta polish', type: 'service', sale_price: '5', tax_code_id: std });
    await call('POST', '/r/items', { sku: `${code}10`, name: 'Alpha brush', type: 'service', sale_price: '50', tax_code_id: std });
    await show('/#/pos', '.field');
    await page.waitForTimeout(500);
    const start = page.locator('button', { hasText: 'Open till' });
    if (await start.count()) { await start.click(); await page.waitForTimeout(700); }
    const scan = page.getByLabel('Scan or search for an item');
    await scan.fill(code); await scan.press('Enter'); await page.waitForTimeout(500);
    assert.match(await page.locator('#msg').innerText(), /match QX/);
    await scan.fill(`${code}1`.toLowerCase()); await scan.press('Enter'); await page.waitForTimeout(600);
    assert.match(await page.locator('.content tbody').first().innerText(), /Zeta polish/, 'one ending in 1 is not the one ending in 10');
    await page.getByLabel('Cash handed over').fill('6');
    const before = (await call('GET', '/r/ar_invoices?limit=1')).total;
    await slowly('**/api/pos/sale', 300, async () => { await page.locator('button', { hasText: 'Complete sale' }).dblclick(); await page.waitForTimeout(1800); });
    assert.strictEqual((await call('GET', '/r/ar_invoices?limit=1')).total, before + 1);
  });

  await check('scans made with no signal are kept until they are sent', async () => {
    const sku = `SC${Date.now() % 100000}`;
    await call('POST', '/r/items', { sku, name: 'Scanned', type: 'stock' });
    const count = (await call('POST', '/r/stock_counts', { warehouse_id: await id('warehouses', 'MAIN') })).id;
    await call('POST', `/r/stock_counts/${count}/actions/start`, {});
    await show('/#/scan', '.scan-row');
    await page.waitForTimeout(500);
    await page.locator('.scan-row select').selectOption(count);
    const queued = () => page.evaluate(() => JSON.parse(localStorage.getItem('ks-scan-queue') || '[]').length);
    const box = page.getByLabel('Barcode or SKU');
    // The device believes it is online, and nothing gets through.
    const cut = (r) => r.abort();
    await page.route('**/api/**', cut);
    try {
    await box.fill(sku); await box.press('Enter'); await page.waitForTimeout(500);
    assert.strictEqual(await queued(), 1, 'it is kept');
    await page.evaluate(() => window.dispatchEvent(new Event('online'))); await page.waitForTimeout(500);
    assert.strictEqual(await queued(), 1, 'and still kept when sending it fails');
    } finally { await page.unroute('**/api/**', cut); }
    await page.evaluate(() => window.dispatchEvent(new Event('online'))); await page.waitForTimeout(900);
    assert.strictEqual(await queued(), 0, 'then sent');
    const line = (await call('GET', `/r/stock_counts/${count}`)).lines.find((l) => (l.item_id__label || '').includes(sku));
    assert.strictEqual(Number(line.counted_qty ?? line.counted), 1, JSON.stringify(line));
  });

  await check('taking away one set of data leaves the others\' columns their own', async () => {
    const definition = { dataset: 'screen:sales_orders', title: 'Orders', joins: [
      { dataset: 'screen:customers', left: 'party_id', right: '_id', keep_unmatched: true },
      { dataset: 'screen:contacts', left: 'j1._id', right: 'account_id', keep_unmatched: true },
      { dataset: 'screen:warehouses', left: 'warehouse_id', right: '_id', keep_unmatched: true }],
    calcs: [{ key: 'double', label: 'Twice', left: 'total', op: 'mul', right: null, value: '2', kind: null, of_totals: false }],
    columns: [{ key: 'number' }, { key: 'j1.name' }, { key: 'j2.name' }, { key: 'j3.name' }, { key: '=double' }], filters: [{ key: 'j3.name', op: 'ne', value: 'x' }], sorts: [{ key: 'j3.name', descending: true }], group_by: ['j3.name'] };
    const made = (await call('POST', '/r/custom_reports', { name: `Joined ${Date.now()}`, dataset: definition.dataset, definition })).id;
    await show(`/#/designer/${made}`, 'details.design');
    await page.locator('details.design summary').first().click();
    const act = async (fn) => { await fn(); await page.locator('.bar-actions button', { hasText: 'Save' }).click(); await page.waitForTimeout(900); return (await call('GET', `/r/custom_reports/${made}`)).definition; };
    // The customers go, and the contacts were matched through them.
    let d = await act(() => page.getByRole('button', { name: 'Remove Customers' }).click());
    assert.deepStrictEqual(d.joins.map((j) => j.dataset), ['screen:warehouses']);
    assert.deepStrictEqual(d.columns.map((c) => c.key), ['number', 'j1.name', '=double']);
    assert.deepStrictEqual([d.filters[0].key, d.sorts[0].key, d.group_by[0]], ['j1.name', 'j1.name', 'j1.name']);
    // A grouped column taken out of the report is no longer what it is grouped by.
    d = await act(() => page.locator('.col-pick', { has: page.locator('label', { hasText: /^Name$/ }) }).locator('input:checked').first().click());
    assert.deepStrictEqual([d.columns.length, d.sorts.length, d.group_by.length], [2, 0, 0]);
  });

  await check('a file is not saved from a company this tab is not showing', async () => {
    await show('/#/r/customers', 'tbody tr.link');
    const press = () => page.locator('.toolbar button', { hasText: 'Export CSV' }).click();
    const [file] = await Promise.all([page.waitForEvent('download', { timeout: 5000 }), press()]);
    assert.strictEqual(file.suggestedFilename(), 'customers.csv');
    assert.match(fs.readFileSync(await file.path(), 'utf8'), /Fjordhus/);
    const here = (await call('GET', '/me')).tenant.id;
    // Another tab starts a second company, which moves this sign-in on.
    await call('POST', '/auth/company', { company: `Elsewhere ${Date.now()}`, kind: 'test', base_currency: 'GBP' });
    let saved = false;
    page.once('download', () => { saved = true; });
    await press();
    await page.waitForTimeout(2500);
    assert.strictEqual(saved, false, 'nothing is saved');
    assert.match(await page.locator('#msg').innerText(), /This tab was showing/);
    // Back to the first company for whatever comes next.
    const me = await call('GET', '/me');
    await call('POST', '/admin/company/delete', { name: me.tenant.name });
    await call('POST', '/auth/switch', { tenant_id: here });
  });

  await check('a waiting scan is kept when another tab has moved to a different company', async () => {
    const count = (await call('POST', '/r/stock_counts', { warehouse_id: await id('warehouses', 'MAIN') })).id;
    await show('/#/scan', '.scan-row');
    await page.waitForTimeout(500);
    const here = (await call('GET', '/me')).tenant.id;
    await page.evaluate(([target, company]) => localStorage.setItem('ks-scan-queue', JSON.stringify([{ id: crypto.randomUUID(), target, code: 'FG-CAB', company }])), [count, here]);
    await call('POST', '/auth/company', { company: `Away ${Date.now()}`, kind: 'test', base_currency: 'GBP' });
    await page.evaluate(() => window.dispatchEvent(new Event('online')));
    await page.waitForTimeout(2000);
    assert.strictEqual(await page.evaluate(() => JSON.parse(localStorage.getItem('ks-scan-queue') || '[]').length), 1);
    await page.evaluate(() => localStorage.removeItem('ks-scan-queue'));
    const me = await call('GET', '/me');
    await call('POST', '/admin/company/delete', { name: me.tenant.name });
    await call('POST', '/auth/switch', { tenant_id: here });
  });

  await check('a dark theme prints in dark ink on white paper', async () => {
    await page.reload(); // The check before this moved to another company and back, which redraws the page once.
    await show('/#/report/trial_balance', '.panel.report td');
    const look = () => page.evaluate(() => { const s = (q) => getComputedStyle(document.querySelector(q)); return [s('.panel.report td').color, s('.panel.report').backgroundColor]; });
    const was = await page.evaluate(() => document.documentElement.dataset.theme);
    // As a company's own theme does it: the colours are set on the page itself.
    await page.evaluate(() => { document.documentElement.dataset.theme = 'dark'; document.documentElement.style.setProperty('--ink', '#eeeeee'); });
    const screen = await look();
    await page.emulateMedia({ media: 'print' });
    const paper = await look();
    await page.emulateMedia({ media: null });
    await page.evaluate((t) => { document.documentElement.dataset.theme = t; document.documentElement.style.removeProperty('--ink'); }, was);
    assert.strictEqual(screen[0], 'rgb(238, 238, 238)');
    assert.deepStrictEqual(paper, ['rgb(20, 20, 20)', 'rgb(255, 255, 255)']);
  });

  await check('a screen left before it arrived does not draw over the next one', async () => {
    await show('/#/r/customers', 'tbody tr.link');
    await slowly('**/api/admin/users', 900, async () => {
      await page.evaluate(() => { location.hash = '#/users'; });
      await page.waitForTimeout(200);
      await page.evaluate(() => { location.hash = '#/r/items'; });
      await page.waitForTimeout(2000);
    });
    assert.match(await page.locator('.bar-title h1').first().innerText(), /Items/);
  });

  await check('a screen left before it failed does not take the next one away', async () => {
    await show('/#/r/customers', 'tbody tr.link');
    const fail = async (r) => { await new Promise((ok) => setTimeout(ok, 700)); await r.fulfill({ status: 500, contentType: 'application/json', body: '{"error":"no"}' }).catch(() => {}); };
    await page.route('**/api/admin/users', fail);
    await page.evaluate(() => { location.hash = '#/users'; });
    await page.waitForTimeout(150);
    await page.evaluate(() => { location.hash = '#/r/items'; });
    await page.waitForTimeout(1300);
    await page.unroute('**/api/admin/users', fail);
    assert.match(await page.locator('.bar-title h1').first().innerText({ timeout: 2000 }), /Items/);
  });

  await check('a password being typed is not readable, nor offered to the browser to keep', async () => {
    await show('/#/email-accounts', '.panel');
    await page.getByRole('button', { name: 'Add an account' }).click();
    const box = page.locator('dialog input[aria-label="Client secret"]');
    assert.deepStrictEqual([await box.getAttribute('type'), await box.getAttribute('autocomplete')], ['password', 'new-password']);
    await page.locator('dialog button', { hasText: 'Cancel' }).click();
  });

  await check('a chart that leaves rows out says so', async () => {
    const rows = [...Array(75)].map((_, i) => ({ c0: `Row ${i}`, c1: String(i + 1) }));
    const run = (r) => r.fulfill({ contentType: 'application/json', body: JSON.stringify({ title: 'Long', columns: [{ key: 'c0', label: 'Name', kind: 'text' }, { key: 'c1', label: 'Amount', kind: 'money' }], rows, chart: { kind: 'bar', x: 'c0', y: 'c1' } }) });
    await page.route('**/api/designer/run', run);
    await show('/#/designer/new', 'select[aria-label="Data"]');
    await page.locator('.bar-actions button', { hasText: 'Run' }).click();
    await page.waitForSelector('.chart svg');
    assert.match(await page.locator('.chart').innerText(), /The first 60 of 75 rows/);
    await page.unroute('**/api/designer/run', run);
  });

  await check('what one person asked is gone when the next signs in', async () => {
    const meta = async (r) => { const got = await r.fetch(); const j = await got.json(); j.features = { ...(j.features || {}), assistant: true }; await r.fulfill({ response: got, json: j }); };
    const answer = (r) => r.fulfill({ json: { answer: 'Look under Payroll.', links: [] } });
    await page.route('**/api/meta', meta); await page.route('**/api/assistant', answer);
    await page.reload(); await page.waitForSelector('.ask-open');
    await page.locator('.ask-open').click();
    await page.locator('.ask-foot textarea').fill('What is Sam paid?');
    await page.locator('.ask-foot textarea').press('Enter');
    await page.waitForSelector('.ask-q');
    await page.evaluate(() => { [...document.querySelectorAll('button')].find((b) => b.textContent === 'Sign out').click(); });
    await page.waitForSelector('input[type=password]');
    await page.fill('input[type=email]', process.env.EMAIL);
    await page.fill('input[type=password]', process.env.PASSWORD);
    await page.click('button[type=submit]');
    await page.waitForSelector('.tiles, .company-choice');
    if (await page.locator('.company-choice').count()) await page.locator('.company-choice', { hasText: 'Harbour' }).click();
    await page.waitForSelector('.ask-open, .ask-panel');
    if (await page.locator('.ask-open').isVisible()) await page.locator('.ask-open').click();
    await page.waitForSelector('.ask-panel');
    assert.strictEqual(await page.locator('.ask-q').count(), 0);
  });
  await ctx.close();

  await check('an answer cut off part way is told as a lost connection', async () => {
    const cut = await open();
    try {
      await cut.page.goto(BASE + '/#/r/customers');
      const csv = cut.page.locator('button', { hasText: 'Export CSV' });
      await csv.waitFor();
      // The server starts to answer, and the connection goes before it has finished.
      await cut.page.evaluate(() => {
        window.fetch = async () => new Response(new ReadableStream({ start(c) { c.enqueue(new TextEncoder().encode('{"rows":[')); setTimeout(() => c.error(new DOMException('The operation was aborted.', 'AbortError')), 50); } }), { status: 200 });
      });
      const lost = 'Could not reach the server. Check your connection and try again.';
      await csv.click();
      await cut.page.locator('#msg', { hasText: lost }).waitFor({ timeout: 5000 });
      await cut.page.evaluate(() => { location.hash = '#/r/items'; });
      await cut.page.locator('h1', { hasText: 'Items' }).waitFor({ timeout: 5000 });
      await cut.page.locator('#msg', { hasText: lost }).waitFor({ timeout: 5000 });
    } finally { await cut.ctx.close(); }
  });

  await check('the boards move a week at a time west of Greenwich too', async () => {
    const west = await open({ timezoneId: 'America/New_York', locale: 'en-US' });
    try {
      await west.page.goto(BASE + '/#/board/2026-12-21');
      const next = west.page.locator('a', { hasText: 'Next week' });
      await next.waitFor();
      assert.strictEqual(await next.getAttribute('href'), '#/board/2026-12-28');
    } finally { await west.ctx.close(); }
  });

  await browser.close();
  if (failed.length) { console.log(`${failed.length} FAILED`); process.exit(1); }
  console.log('UI FORMS PASSED');
})().catch((e) => { console.error(e); process.exit(1); });
