// A brand new company, from signing up to its first VAT return, done only through the screens.
// It finds what the tests on a ready-made demo can't: the gaps a business meets on day one.
// Every step runs even when an earlier one fails, and the run ends with a list of what went wrong.
// Usage, with a server running that allows sign-up:
//   BASE=http://127.0.0.1:8080 CHROME=/usr/bin/chromium OUT=/tmp/walk node tests/ui/new_company.cjs
const { chromium, firefox, webkit } = require('playwright-core');
const assert = require('node:assert');
const fs = require('node:fs');

const BASE = process.env.BASE || 'http://127.0.0.1:8080';
const OUT = process.env.OUT || '/tmp/keelson-walk';
fs.mkdirSync(OUT, { recursive: true });
const today = new Date().toISOString().slice(0, 10);

(async () => {
  // BROWSER=firefox or BROWSER=webkit (Safari's engine) picks that browser; otherwise Chromium, or Chrome where CHROME points.
  const browser = process.env.BROWSER === 'firefox' ? await firefox.launch() : process.env.BROWSER === 'webkit' ? await webkit.launch() : await chromium.launch({ executablePath: process.env.CHROME || '/usr/bin/chromium', args: ['--no-sandbox'] });
  const ctx = await browser.newContext({ viewport: { width: 1360, height: 900 }, colorScheme: 'light' });
  const page = await ctx.newPage();
  const scriptErrors = [];
  const where = () => page.url().replace(BASE, '');
  page.on('pageerror', (e) => scriptErrors.push(`${e.message} (on ${where()})`));
  // Taking a screenshot in WebKit adds Playwright's own stylesheet, which the page's policy refuses: not the app's.
  let shooting = 0;
  const shot = page.screenshot.bind(page);
  page.screenshot = async (o) => { shooting += 1; try { return await shot(o); } finally { await page.waitForTimeout(100); shooting -= 1; } };
  const ours = (m) => !(shooting && /^Refused to apply a stylesheet/.test(m.text()));
  page.on('console', (m) => { if (m.type() === 'error' && ours(m) && !/the server responded with a status of (4\d\d)/.test(m.text())) scriptErrors.push(`${m.text()} (on ${where()})`); });
  const failures = [];
  let n = 0;

  // ---------- helpers: everything a person does, by what the screen calls it
  const msg = async () => {
    const m = page.locator('#msg');
    return (await m.count()) ? { text: (await m.innerText()).trim(), error: /error/.test(await m.getAttribute('class') || '') } : { text: '', error: false };
  };
  const noError = async (what) => {
    await page.waitForTimeout(350);
    const m = await msg();
    if (m.error) throw new Error(`${what}: "${m.text}"`);
    return m.text;
  };
  async function step(name, fn) {
    n += 1;
    try {
      await fn();
      console.log('ok   ', name);
    } catch (e) {
      const m = await msg().catch(() => ({ text: '' }));
      const why = e.message.split('\n')[0] + (m.text && !e.message.includes(m.text) ? ` [screen says: ${m.text}]` : '');
      failures.push(`${name}: ${why}`);
      console.log('FAIL ', name, '-', why);
      await page.screenshot({ path: `${OUT}/fail-${String(n).padStart(2, '0')}.png` }).catch(() => {});
    }
  }
  const go = async (hash, ready = '.bar-title') => {
    await page.goto(BASE + '/#' + hash);
    await page.waitForSelector(ready, { timeout: 15000 });
    await page.waitForTimeout(250);
  };
  // Sets a field the way a person would: types into a box, chooses from a list, ticks a box, or searches and picks.
  async function set(scope, label, value) {
    const el = scope.locator(`[aria-label="${label}"]`).first();
    if (!(await el.count())) {
      const box = scope.locator('.field', { has: page.locator(`label:text-is("${label}")`) }).locator('input[type=checkbox]').first();
      if (await box.count()) { await box.setChecked(!!value); return; }
      throw new Error(`no field called "${label}"`);
    }
    const [tag, role, type] = await el.evaluate((e) => [e.tagName, e.getAttribute('role'), e.getAttribute('type')]);
    if (role === 'combobox') {
      await el.click();
      await el.fill(String(value));
      await page.waitForSelector('.picker-list button', { timeout: 8000 });
      await page.waitForTimeout(350);
      const exact = page.locator('.picker-list button', { hasText: String(value) });
      await ((await exact.count()) ? exact.first() : page.locator('.picker-list button').first()).click();
    } else if (tag === 'SELECT') {
      const byLabel = await el.locator('option', { hasText: String(value) }).count();
      await el.selectOption(byLabel ? { label: await el.locator('option', { hasText: String(value) }).first().innerText() } : String(value));
    } else if (type === 'checkbox') {
      await el.setChecked(!!value);
    } else {
      await el.fill(String(value));
    }
  }
  const form = async (values) => { for (const [k, v] of Object.entries(values)) await set(page.locator('main'), k, v); };
  // Lines: the first is there on a new record; Add line makes the rest.
  async function lines(rows) {
    for (let i = 0; i < rows.length; i += 1) {
      if (i > 0 || !(await page.locator('table.lines tbody tr').count())) await page.locator('.panel-head button', { hasText: 'Add line' }).click();
      const row = page.locator('table.lines tbody tr').nth(i);
      for (const [k, v] of Object.entries(rows[i])) await set(row, k, v);
      await page.waitForTimeout(300);
    }
  }
  const create = async () => {
    const before = page.url();
    await page.locator('.bar-actions button', { hasText: /^Create$/ }).click();
    await page.waitForFunction((u) => location.href !== u, before, { timeout: 10000 }).catch(() => {});
    await noError('Create');
    if (page.url() === before || /\/new/.test(page.url())) throw new Error('the record was not created');
    await page.waitForSelector('.bar-title');
    await page.waitForTimeout(300);
  };
  // Presses an action, from the bar or from More, fills in what its dialog asks, and agrees to any confirmation.
  async function act(label, params = {}) {
    const more = page.locator('.bar-actions .more-menu');
    if (await more.count() && await more.locator('button', { hasText: label }).count()) await more.evaluate((d) => { d.open = true; });
    const before = page.url();
    await page.locator('.bar-actions button, .toolbar button', { hasText: label }).first().click();
    await page.waitForTimeout(300);
    const dlg = page.locator('dialog[open]');
    if (await dlg.count()) {
      for (const [k, v] of Object.entries(params)) await set(dlg, k, v);
      await dlg.locator('button[type=submit], button.primary').last().click();
    }
    await page.waitForTimeout(600);
    await noError(label);
    return page.url() !== before;
  }
  const status = async () => (await page.locator('.bar-title .tag').first().innerText()).trim();
  const api = (path) => page.evaluate((p) => fetch('/api' + p, { headers: { 'x-requested-with': 'keelson' } }).then((r) => r.json()), path);
  const report = async (name, qs = '') => (await api(`/reports/${name}?${qs}`)).rows;
  const gl = async (code, asOf = '') => {
    const row = (await report('trial_balance', asOf ? `as_of=${asOf}` : '')).find((r) => r.code === code);
    return row ? Number(row.debit || 0) - Number(row.credit || 0) : 0;
  };
  const near = (a, b, what) => assert.ok(Math.abs(Number(a) - Number(b)) < 0.005, `${what}: ${a}, expected ${b}`);
  const openFirst = async (list) => {
    await go(`/r/${list}?sort=number&dir=desc`, 'tbody tr.link');
    await page.locator('tbody tr.link').first().click();
    await page.waitForSelector('.bar-title .tag');
    await page.waitForTimeout(300);
  };

  // ---------- day one
  const email = `owner-${Date.now()}@tidewater.example`;
  await step('sign up a new company', async () => {
    await page.goto(BASE + '/#/signup');
    await page.waitForSelector('.auth-box');
    await page.locator('.auth-box input[autocomplete=name]').fill('Morwenna Hale');
    await page.locator('.auth-box input[autocomplete=organization]').fill('Tidewater Joinery Ltd');
    await page.locator('.auth-box input[autocomplete=username]').fill(email);
    await page.locator('.auth-box input[type=password]').fill('tidewater-pass-1');
    await page.locator('.auth-box button[type=submit]').click();
    await page.waitForSelector('.side-head', { timeout: 15000 });
  });
  await step('getting started lists what to do first', async () => {
    await go('/');
    await page.waitForSelector('.getting-started');
    const items = await page.locator('.getting-started li').count();
    assert.ok(items >= 6, `only ${items} steps`);
    await page.screenshot({ path: `${OUT}/01-getting-started.png` });
  });
  await step('company details for documents', async () => {
    await go('/settings', 'text=Your documents');
    const panel = page.locator('.panel', { has: page.locator('h2', { hasText: 'Your documents' }) });
    await set(panel, 'Address', 'Unit 2, Ropewalk Yard\nPenryn TR10 8AA');
    await set(panel, 'Phone', '01326 555 300');
    await set(panel, 'Email', 'accounts@tidewater.example');
    await set(panel, 'VAT or tax number', 'GB 987 6543 21');
    await set(panel, 'How customers pay you', 'Bank transfer, sort code 00-00-00, account 87654321');
    await panel.locator('button', { hasText: /^Save$/ }).click();
    await noError('Save document details');
  });
  await step('a bank account', async () => {
    await go('/r/bank_accounts/new', 'main form, main .form-grid');
    await form({ Code: 'BANK', Name: 'Business account', 'Ledger account': '1000' });
    await create();
  });
  await step('a customer, by hand', async () => {
    await go('/r/customers/new', 'main .form-grid');
    await form({ Code: 'C-PEN', Name: 'Pendennis Hotel', Email: 'accounts@pendennis.example', 'Payment terms': 'NET30' });
    await create();
  });
  await step('customers, from a file', async () => {
    await go('/r/customers', '.toolbar');
    const file = `${OUT}/customers.csv`;
    fs.writeFileSync(file, 'code,name,email\nC-GYL,Gyllyngvase Cafe,hello@gyllyngvase.example\nC-TRU,Truro Cathedral Shop,shop@trurocathedral.example\n');
    await page.locator('.toolbar input[type=file], input[type=file][accept*=csv]').first().setInputFiles(file);
    await page.waitForTimeout(800);
    await noError('Import customers');
    const rows = await api('/r/customers?limit=10');
    assert.strictEqual(rows.rows.length, 3, 'three customers');
  });
  await step('a vendor', async () => {
    await go('/r/vendors/new', 'main .form-grid');
    await form({ Code: 'V-TIM', Name: 'Kernow Timber', Email: 'sales@kernowtimber.example', 'Payment terms': 'NET30' });
    await create();
  });
  await step('items to make, buy and sell', async () => {
    await go('/r/items/new', 'main .form-grid');
    await form({ SKU: 'ASH', Name: 'Ash board', Unit: 'board', 'Last cost': '12', 'Reorder point': '20' });
    await create();
    await go('/r/items/new', 'main .form-grid');
    await form({ SKU: 'STOOL', Name: 'Ash stool', 'Sale price': '95' });
    await create();
    await go('/r/items/new', 'main .form-grid');
    await form({ SKU: 'FIT', Name: 'Fitting, per hour', Type: 'service', 'Sale price': '45' });
    await create();
  });

  // Opening balances: 1,200 owed by a customer, 600 owed to the vendor, 40 boards at 12, and 10,000 in the bank.
  // So capital is 10,000 + 1,200 + 480 - 600 = 11,080.
  await step('opening balances from the old system agree', async () => {
    await go('/opening', 'text=Opening balances');
    const load = async (title, csv) => {
      const panel = page.locator('.panel', { has: page.locator('h2', { hasText: title }) });
      await panel.locator('textarea').fill(csv);
      await panel.locator('button', { hasText: 'Load' }).click();
      await page.waitForTimeout(700);
      await noError(`Load ${title}`);
    };
    await load('What customers owe', 'customer,reference,due_date,amount\nC-PEN,OLD-1041,' + today + ',1200\n');
    await load('What you owe vendors', 'vendor,reference,due_date,amount\nV-TIM,KT-5520,' + today + ',600\n');
    await load('What is on the shelves', 'sku,warehouse,qty,unit_cost\nASH,MAIN,40,12\n');
    await load('Everything else in the ledger', 'account,debit,credit\n1000,10000,0\n3000,0,11080\n');
    await page.waitForSelector('text=Opening balances agree');
    near(await gl('1000'), 10000, 'bank');
    near(await gl('1100'), 1200, 'receivables');
    near(await gl('2000'), -600, 'payables');
    near(await gl('1200'), 480, 'stock');
  });
  await step('getting started is all done', async () => {
    const g = await api('/getting-started');
    const left = g.steps.filter((s) => !s.done).map((s) => s.key);
    assert.deepStrictEqual(left, ['team'], `still to do: ${left}`);
  });

  // ---------- selling: a quote for 4 stools at 95 is 380 + 76 VAT = 456
  await step('a quote, accepted into an order', async () => {
    await go('/r/sales_quotes/new', 'table.lines');
    await form({ Customer: 'Pendennis', 'Ship from': 'MAIN' });
    await lines([{ Item: 'STOOL', Quantity: '4' }]);
    await create();
    assert.match(await page.locator('.totals .grand').innerText(), /456\.00/);
    await act('Mark as sent');
    await act('Accept and make order');
    assert.match(page.url(), /sales_orders/);
  });
  await step('the order can only ship what is in stock', async () => {
    await act('Confirm order');
    assert.strictEqual(await status(), 'Open');
  });
  await step('make the stools: a bill of material and a production order', async () => {
    await go('/r/boms/new', 'table.lines');
    await form({ Code: 'BOM-STOOL', 'Makes item': 'STOOL' });
    await lines([{ Component: 'ASH', Quantity: '2' }]);
    await create();
    await go('/r/production_orders/new', 'main .form-grid');
    await form({ 'Bill of material': 'BOM-STOOL', 'Quantity to make': '6', Warehouse: 'MAIN' });
    await create();
    await act('Complete production');
    // 12 boards at 12 become 6 stools carrying 144.
    near(await gl('1200'), 480, 'stock value is unchanged by making');
  });
  await step('ship and invoice the order', async () => {
    await openFirst('sales_orders');
    await act('Create shipment');
    assert.match(page.url(), /shipments/);
    await act('Release');
    await openFirst('sales_orders');
    await act('Create invoice');
    assert.match(page.url(), /ar_invoices/);
    await act('Release');
    near(await gl('2100'), -76, 'output VAT');
    // 4 stools at 24 each go to cost of sales.
    near(await gl('5000'), 96, 'cost of sales');
  });
  await step('the invoice prints as a PDF', async () => {
    const id = page.url().split('/').pop();
    const res = await page.evaluate((i) => fetch(`/api/pdf/ar_invoices/${i}`).then((r) => [r.status, r.headers.get('content-type')]), id);
    assert.strictEqual(res[0], 200, 'pdf status');
    assert.match(res[1], /pdf/);
  });
  await step('the customer pays, taking in the old invoice too', async () => {
    await go('/r/ar_payments/new', 'table.lines');
    await form({ Customer: 'Pendennis', 'Bank account': 'BANK', Amount: '1656' });
    await create();
    await act('Release');
    // Applied to the oldest first: 1,200 brought forward, then 456 new, which is all of it.
    await go('/r/ar_payments', '.toolbar');
    await act('Apply to oldest automatically');
    near(await gl('1100'), 0, 'receivables cleared');
    near(await gl('1000'), 11656, 'bank');
  });
  await step('a credit note for a goodwill gesture, set against a new invoice', async () => {
    await go('/r/ar_invoices/new', 'table.lines');
    await form({ Customer: 'Gyllyngvase', Type: 'credit' });
    await lines([{ Description: 'Goodwill, scratched seat', Quantity: '1', 'Unit price': '20', Account: '4000' }]);
    await create();
    await act('Release');
    const credit = page.url().split('/').pop();
    await go('/r/ar_invoices/new', 'table.lines');
    await form({ Customer: 'Gyllyngvase' });
    await lines([{ Item: 'FIT', Quantity: '2' }]);
    await create();
    await act('Release');
    const inv = page.url().split('/').pop();
    await go(`/r/ar_invoices/${credit}`, '.bar-title .tag');
    await act('Apply credit', { 'Open invoice': '', Amount: '24' });
    // A slower browser can still be waiting on the answer, so give the change a few seconds to land.
    let after;
    for (let i = 0; i < 20; i += 1) {
      after = await api(`/r/ar_invoices/${inv}`);
      if (Math.abs(Number(after.open_balance) - 84) < 0.005) break;
      await page.waitForTimeout(250);
    }
    near(after.open_balance, 108 - 24, 'invoice less the credit');
  });

  // ---------- buying: 50 boards at 12.50 is 625 + 125 VAT = 750
  await step('order, receive and bill timber', async () => {
    await go('/r/purchase_orders/new', 'table.lines');
    await form({ Vendor: 'Kernow', 'Deliver to': 'MAIN' });
    await lines([{ Item: 'ASH', Quantity: '50', 'Unit price': '12.50' }]);
    await create();
    await act('Approve order');
    await act('Create receipt');
    assert.match(page.url(), /receipts/);
    await act('Release');
    near(await gl('2010'), -625, 'received, not yet billed');
    await openFirst('purchase_orders');
    await act('Create bill');
    await form({ 'Vendor reference': 'KT-5601' });
    await page.locator('.bar-actions button', { hasText: /^Save$/ }).click().catch(() => {});
    await page.waitForTimeout(400);
    await act('Release');
    near(await gl('2010'), 0, 'received-not-billed cleared');
    near(await gl('2000'), -1350, 'payables: 600 brought forward and 750');
  });
  await step('a payment run pays what is due', async () => {
    await go('/r/payment_runs', '.toolbar');
    await act('Propose a run', { 'Pay from': 'BANK', 'Due by': today });
    await openFirst('payment_runs');
    await act('Release');
    near(await gl('2000'), -750, 'the old 600 bill, due today, is paid');
  });

  // ---------- the bank: a card payment for software, 36 including 6 VAT, and the statement
  await step('a bank transaction with VAT taken out', async () => {
    await go('/r/cash_txns/new', 'main .form-grid');
    await form({ 'Bank account': 'BANK', Direction: 'out', Amount: '36', 'Offset account': '6300', Tax: 'STD', Description: 'Drawing software' });
    await create();
    await act('Release');
    near(await gl('6300'), 30, 'software, net');
  });
  await step('a statement imported and matched', async () => {
    await go('/r/bank_statement_lines', '.toolbar');
    const csv = `date,description,amount\n${today},Pendennis Hotel,1656.00\n${today},Drawing software,-36.00\n${today},BANK CHARGE,-4.00\n`;
    await act('Import statement', { 'Bank account': 'BANK', 'Paste the statement: OFX, camt.053, MT940, or CSV of date, description, amount': csv });
    await act('Match automatically', { 'Bank account': 'BANK' });
    const lines = await api('/r/bank_statement_lines?limit=10');
    const matched = lines.rows.filter((r) => r.status === 'matched').length;
    assert.ok(matched >= 2, `${matched} of ${lines.rows.length} matched`);
  });

  // ---------- stock: two boards split, written off
  await step('a stock adjustment', async () => {
    await go('/r/stock_docs/new', 'table.lines');
    await form({ Type: 'issue', Warehouse: 'MAIN' });
    await lines([{ Item: 'ASH', Quantity: '2' }]);
    await create();
    await act('Release');
  });
  await step('a stock count', async () => {
    await go('/r/stock_counts/new', 'table.lines');
    await form({ Warehouse: 'MAIN' });
    await lines([{ Item: 'ASH' }]);
    await create();
    await act('Start count');
    const rec = await api(`/r/stock_counts/${page.url().split('/').pop()}`);
    // 40 + 50 - 12 - 2 = 76 on the books.
    near(rec.lines[0].expected, 76, 'expected boards');
  });

  // ---------- people: one employee on salary, a month's pay
  await step('payroll: UK rates, an employee, a pay run', async () => {
    await go('/r/payroll_rates', '.toolbar');
    await act('Load UK 2026 to 2027 rates');
    await go('/r/payroll_employees/new', 'main .form-grid');
    await form({ Code: 'E-1', Name: 'Jory Pascoe', Paid: 'salary', 'Annual salary': '30000', 'Tax code': '1257L', 'National Insurance number': 'QQ123456C', 'Date of birth': '1990-05-01' });
    await create();
    await go('/r/pay_runs/new', 'main .form-grid');
    await form({ 'Pay from': 'BANK' });
    await create();
    await act('Calculate');
    await act('Release');
    await act('Record payment');
    assert.strictEqual(await status(), 'Paid');
    const p32 = await report('p32');
    assert.ok(p32.some((r) => Number(r.due) > 0), 'something is due to HMRC');
  });

  // ---------- VAT and the books
  await step('a VAT return for the quarter', async () => {
    await go('/r/tax_returns/new', 'main .form-grid');
    const d = new Date(); const q = Math.floor(d.getMonth() / 3) * 3;
    const from = new Date(Date.UTC(d.getFullYear(), q, 1)).toISOString().slice(0, 10);
    const to = new Date(Date.UTC(d.getFullYear(), q + 3, 0)).toISOString().slice(0, 10);
    await form({ From: from, To: to });
    await create();
    await act('Calculate');
    const r = await api(`/r/tax_returns/${page.url().split('/').pop()}`);
    // Output: 76 + 18 on fitting - 4 credited = 90. Input: 125 + 6 = 131.
    near(r.box1, 90, 'box 1');
    near(r.box4, 131, 'box 4');
    near(r.box5, 41, 'box 5, a repayment');
  });
  // ---------- after the return, so its figures stand: an asset, an expense claim and billed project time
  await step('a fixed asset bought and depreciated', async () => {
    await go('/r/asset_classes/new', 'main .form-grid');
    await form({ Code: 'TOOLS', Name: 'Workshop tools', Method: 'straight_line', 'Useful life, months': '36', 'Asset account': '1500', 'Accumulated depreciation account': '1510', 'Depreciation expense account': '7000' });
    await create();
    await go('/r/cash_txns/new', 'main .form-grid');
    await form({ 'Bank account': 'BANK', Direction: 'out', Amount: '3600', 'Offset account': '1500', Description: 'Bandsaw' });
    await create();
    await act('Release');
    const first = today.slice(0, 8) + '01';
    const d = new Date(); const end = new Date(Date.UTC(d.getFullYear(), d.getMonth() + 1, 0)).toISOString().slice(0, 10);
    await go('/r/assets/new', 'main .form-grid');
    await form({ Code: 'FA-1', Name: 'Bandsaw', Class: 'TOOLS', Acquired: first, Cost: '3600', 'Residual value': '0' });
    await create();
    await go('/r/assets', '.toolbar');
    await act('Run depreciation', { 'Through date': end });
    // 3,600 over 36 months is 100 for this month, dated its last day.
    near(await gl('7000', end), 100, 'depreciation');
    near(await gl('1510', end), -100, 'accumulated depreciation');
  });
  await step('an expense claim, paid', async () => {
    await go('/r/expense_claims/new', 'table.lines');
    await form({ Employee: 'E-1' });
    await lines([{ 'Expense type': '6400', Description: 'Train to a site survey', 'Amount before tax': '50', Tax: 'STD' }]);
    await create();
    await act('Release');
    await act('Pay', { 'Pay from': 'BANK' });
    near(await gl('6400'), 50, 'travel, net');
    near(await gl('2230'), 0, 'nothing left owed to the employee');
  });
  await step('project time billed to the customer', async () => {
    const emp = (await api('/r/employees?q=E-1')).rows[0];
    await go(`/r/employees/${emp.id}`, 'main .form-grid');
    await form({ 'Hourly bill rate': '60' });
    await page.locator('.bar-actions button', { hasText: /^Save$/ }).click();
    await noError('Save the bill rate');
    await go('/r/projects/new', 'main .form-grid');
    await form({ Code: 'P-1', Name: 'Cathedral shop counter', Customer: 'C-TRU' });
    await create();
    await go('/r/time_entries/new', 'main .form-grid');
    await form({ Employee: 'E-1', Project: 'P-1', Hours: '3', Billable: true });
    await create();
    await act('Release');
    await go('/r/projects?sort=code', 'tbody tr.link');
    await page.locator('tbody tr.link', { hasText: 'P-1' }).first().click();
    await page.waitForSelector('.bar-title');
    await act('Bill unbilled time');
    assert.match(page.url(), /ar_invoices/);
    // 3 hours at 60 is 180, and the imported customer takes the usual 20%: 216.
    assert.match(await page.locator('.totals .grand').innerText(), /216\.00/);
  });
  await step('the books balance and every report opens', async () => {
    const tb = await report('trial_balance');
    const total = tb.filter((r) => r.code).reduce((s, r) => s + Number(r.debit || 0) - Number(r.credit || 0), 0);
    near(total, 0, 'trial balance');
    const meta = await api('/meta');
    for (const r of meta.reports) {
      if (r.params.some((p) => p.required && p.kind === 'ref')) continue;
      await go(`/report/${r.name}`, '.bar-title');
      await noError(`report ${r.title}`);
    }
  });
  await step('every screen opens without a script error', async () => {
    const meta = await api('/meta');
    for (const r of meta.resources.filter((x) => x.nav)) {
      await go(`/r/${r.name}`, '.bar-title');
      await noError(`list ${r.title}`);
    }
    assert.deepStrictEqual(scriptErrors, [], 'script errors');
  });
  await step('a phone-sized screen', async () => {
    await page.setViewportSize({ width: 390, height: 844 });
    for (const hash of ['/', '/r/sales_orders', '/r/ar_invoices/new', '/report/trial_balance']) {
      await go(hash, '.bar-title');
      const wide = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
      assert.ok(wide <= 1, `${hash} scrolls sideways by ${wide}px`);
    }
    await page.screenshot({ path: `${OUT}/02-phone.png` });
  });

  console.log(`\n${failures.length ? 'FAILED' : 'PASSED'}: ${n - failures.length} of ${n} steps`);
  failures.forEach((f) => console.log(' - ' + f));
  if (scriptErrors.length) console.log('script errors:', scriptErrors.slice(0, 10));
  fs.writeFileSync(`${OUT}/email.txt`, email);
  await browser.close();
  process.exit(failures.length ? 1 : 0);
})();
