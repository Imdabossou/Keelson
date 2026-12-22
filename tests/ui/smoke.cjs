// Drives real business flows through the browser. Usage, with a server running on a fresh demo database:
//   BASE=http://127.0.0.1:8080 EMAIL=... PASSWORD=... CHROME=/usr/bin/chromium node tests/ui/smoke.cjs
const { chromium, firefox, webkit } = require('playwright-core');
const assert = require('node:assert');

const BASE = process.env.BASE || 'http://127.0.0.1:8080';

async function pick(page, container, text) {
  const input = container.locator('input').first();
  await input.click();
  await input.fill(text);
  await page.waitForSelector('.picker-list button');
  await page.waitForTimeout(250);
  await page.locator('.picker-list button').first().click();
}

const field = (page, label) => page.locator('.field', { has: page.locator(`label:has-text("${label}")`) }).first();
const status = (page) => page.locator('.bar-title .tag').innerText();
// Less common actions sit behind More, so open it if that's where this one is.
async function openMore(page, label) {
  const menu = page.locator('.bar-actions .more-menu');
  if (await menu.count() && await menu.locator('button, a', { hasText: label }).count()) await menu.evaluate((d) => { d.open = true; });
}

async function act(page, label, { dialog = false } = {}) {
  await openMore(page, label);
  await page.locator('.bar-actions button', { hasText: label }).first().click();
  if (dialog) await page.locator('dialog button[type=submit]').click();
  await page.waitForTimeout(450);
}

(async () => {
  // BROWSER=firefox or BROWSER=webkit (Safari's engine) picks that browser; otherwise Chromium, or Chrome where CHROME points.
  const browser = process.env.BROWSER === 'firefox' ? await firefox.launch() : process.env.BROWSER === 'webkit' ? await webkit.launch() : await chromium.launch({ executablePath: process.env.CHROME || '/usr/bin/chromium', args: ['--no-sandbox'] });
  const ctx = await browser.newContext({ viewport: { width: 1360, height: 860 }, colorScheme: 'dark' });
  const page = await ctx.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push('page error: ' + e.message));
  // Firefox says only that an object was logged, so the message is asked for, and where it came from.
  page.on('console', async (m) => {
    if (m.type() !== 'error' || /401|422/.test(m.text())) return;
    const at = errors.push(m.text()) - 1;
    const said = await Promise.all(m.args().map((x) => x.evaluate((e) => (e && e.stack ? `${e.message} ${e.stack}` : String(e))).catch(() => '')));
    errors[at] = `${m.text()} ${said.join(' ')} (${page.url()}, ${m.location().url}:${m.location().lineNumber})`;
  });

  await page.goto(BASE + '/');
  await page.fill('input[type=email]', process.env.EMAIL);
  await page.fill('input[type=password]', process.env.PASSWORD);
  await page.click('button[type=submit]');
  await page.waitForSelector('.tiles');
  console.log('signed in, dashboard drawn');
  // Every section of the menu has a drawn icon, and the logo is there whatever fonts are installed.
  const undrawn = await page.evaluate(() => [...document.querySelectorAll('.nav summary, .nav .nav-area')].filter((s) => !s.querySelector('svg.nav-icon path')).map((s) => s.textContent));
  assert.deepStrictEqual(undrawn, [], 'menu sections with no icon');
  assert.ok(await page.locator('.side-head svg.logo path').count() >= 3, 'the logo is drawn');

  // Sales order: pick customer and item, price and tax fill in by themselves.
  await page.goto(BASE + '/#/r/sales_orders/new');
  await page.waitForSelector('table.lines');
  await pick(page, field(page, 'Customer'), 'Alder');
  await pick(page, field(page, 'Ship from'), 'MAIN');
  const row = page.locator('table.lines tbody tr').first();
  await pick(page, row.locator('td').nth(0), 'FG-CAB');
  await page.waitForTimeout(400);
  const fresh = page.locator('table.lines tbody tr').first();
  assert.strictEqual(await fresh.locator('td').nth(1).locator('input').inputValue(), 'Oak wall cabinet', 'description fills from the item');
  assert.strictEqual(Number(await fresh.locator('td').nth(4).locator('input').inputValue()), 385, 'price fills from the item');
  assert.match(await fresh.locator('td').nth(6).locator('input').inputValue(), /STD/, 'tax fills from the item');
  await fresh.locator('td').nth(2).locator('input').fill('2');
  await page.locator('.bar-actions button', { hasText: 'Create' }).click();
  await page.waitForSelector('.totals');
  const grand = await page.locator('.totals .grand').innerText();
  assert.match(grand, /924\.00/, '2 at 385 plus 20% tax: ' + grand);
  assert.strictEqual(await status(page), 'Draft');
  console.log('sales order created:', grand.replace(/\s+/g, ' '));

  // Primary button stays in the same place through the flow.
  const slot = async () => (await page.locator('.bar-actions button.primary').boundingBox());
  const before = await slot();
  await act(page, 'Confirm order');
  assert.strictEqual(await status(page), 'Open');
  const after = await slot();
  assert.ok(Math.abs(before.x + before.width - (after.x + after.width)) < 1, 'primary button keeps its right edge');

  await act(page, 'Create shipment');
  await page.waitForSelector('table.lines');
  assert.match(page.url(), /shipments/);
  await page.waitForTimeout(200);
  await act(page, 'Release');
  assert.strictEqual(await status(page), 'Released');
  console.log('shipped');

  await page.goBack(); await page.waitForTimeout(400);
  await page.goto(BASE + '/#/r/sales_orders?sort=number&dir=desc');
  await page.waitForSelector('tbody tr.link');
  await page.locator('tbody tr.link').first().click();
  await page.waitForSelector('.bar-title .tag');
  await page.waitForTimeout(300);
  await act(page, 'Create invoice');
  assert.match(page.url(), /ar_invoices/);
  await page.waitForTimeout(300);
  await act(page, 'Release');
  assert.strictEqual(await status(page), 'Open');
  console.log('invoiced');

  // Pay it from the payment screen, applying through the invoice picker.
  await page.goto(BASE + '/#/r/ar_payments/new');
  await page.waitForSelector('table.lines');
  await pick(page, field(page, 'Customer'), 'Alder');
  await pick(page, field(page, 'Bank account'), 'CUR');
  await field(page, 'Amount').locator('input').fill('924');
  await pick(page, page.locator('table.lines tbody tr').first().locator('td').nth(0), '');
  await page.waitForTimeout(300);
  await page.locator('table.lines tbody tr').first().locator('td').nth(1).locator('input').fill('924');
  await page.locator('.bar-actions button', { hasText: 'Create' }).click();
  await page.waitForSelector('.bar-title .tag');
  await page.waitForTimeout(300);
  await act(page, 'Release');
  assert.strictEqual(await status(page), 'Released');
  console.log('paid');

  // A rule failure shows in the message strip and does not move the toolbar.
  await page.goto(BASE + '/#/r/journals/new');
  await page.waitForSelector('table.lines');
  const l = page.locator('table.lines tbody tr').first();
  await pick(page, l.locator('td').nth(0), '6100');
  await l.locator('td').nth(2).locator('input').fill('10');
  await page.locator('.bar-actions button', { hasText: 'Create' }).click();
  await page.waitForSelector('.bar-title .tag');
  await page.waitForTimeout(300);
  const y1 = (await page.locator('.bar-actions').boundingBox()).y;
  const contentY1 = (await page.locator('.content').boundingBox()).y;
  await page.locator('.bar-actions button.primary').click();
  await page.waitForSelector('.msg.error');
  assert.match(await page.locator('#msg').innerText(), /out of balance/);
  assert.strictEqual((await page.locator('.bar-actions').boundingBox()).y, y1, 'toolbar does not jump');
  assert.strictEqual((await page.locator('.content').boundingBox()).y, contentY1, 'content does not jump');
  console.log('rule error shown without layout shift');

  // Reports and every list screen open with no script errors.
  const meta = await page.evaluate(() => fetch('/api/meta').then((r) => r.json()));
  for (const r of meta.resources.filter((x) => x.nav)) {
    await page.goto(BASE + `/#/r/${r.name}`);
    await page.waitForSelector('table');
    await page.waitForTimeout(40);
  }
  for (const r of meta.reports) {
    await page.goto(BASE + `/#/report/${r.name}`);
    await page.waitForSelector('form.params');
    await page.waitForTimeout(40);
  }
  console.log(`opened ${meta.resources.filter((x) => x.nav).length} screens and ${meta.reports.length} reports`);

  // Each heading has a menu to filter by, and a column can be dragged wider and stays that way.
  await page.goto(BASE + '/#/r/customers');
  await page.waitForSelector('th[data-col="name"] .col-menu');
  await page.waitForTimeout(400);
  assert.strictEqual(await page.locator('thead tr').count(), 1, 'the headings are one row, with no row of boxes under them');
  const rowsNow = () => page.locator('table.cards tbody tr').count();
  const allCustomers = await rowsNow();
  const nameMenu = page.locator('th[data-col="name"] .col-menu');
  await nameMenu.click();
  assert.deepStrictEqual(await page.locator('.col-pop select option').allInnerTexts(), ['Contains', 'Does not contain', 'Equals', 'Does not equal', 'Starts with', 'Ends with', 'Is empty', 'Is not empty']);
  await page.locator('.col-pop select').selectOption('starts');
  await page.locator('.col-pop input').fill('alder');
  await page.keyboard.press('Enter');
  await page.waitForTimeout(500);
  const narrowed = await rowsNow();
  assert.ok(narrowed > 0 && narrowed < allCustomers, 'a test on a column narrows the list');
  assert.ok(page.url().includes('where.name=starts'), 'and is kept in the address');
  assert.ok(await nameMenu.evaluate((b) => b.classList.contains('on') && b === document.activeElement), 'the heading shows it is filtered, and the cursor is back on it');
  assert.ok(!page.url().includes('sort='), 'filtering does not sort');
  await page.reload();
  await page.waitForSelector('th[data-col="name"] .col-menu.on');
  await page.waitForTimeout(400);
  assert.strictEqual(await rowsNow(), narrowed, 'a filtered list comes back as it was');
  // The opposite test gives the rest.
  await page.locator('th[data-col="name"] .col-menu').click();
  assert.strictEqual(await page.locator('.col-pop input').inputValue(), 'alder', 'the menu opens on what is set');
  await page.locator('.col-pop select').selectOption('not_contains');
  await page.locator('.col-pop button[type=submit]').click();
  await page.waitForTimeout(500);
  assert.strictEqual(await rowsNow(), allCustomers - narrowed);
  await page.locator('th[data-col="name"] .col-menu').click();
  await page.keyboard.press('Escape');
  assert.strictEqual(await page.locator('.col-pop').count(), 0, 'Escape closes the menu');
  await page.getByRole('button', { name: 'Clear filters' }).click();
  await page.waitForTimeout(500);
  assert.strictEqual(await rowsNow(), allCustomers);
  assert.strictEqual(await page.locator('.col-menu.on').count(), 0);
  // Sorting from the menu.
  await page.locator('th[data-col="name"] .col-menu').click();
  await page.locator('.col-pop button', { hasText: 'Sort descending' }).click();
  await page.waitForTimeout(400);
  assert.strictEqual(await page.locator('th[data-col="name"]').getAttribute('aria-sort'), 'descending');
  // A link made before columns had menus still filters, and shows on its column.
  await page.goto(BASE + '/#/r/customers?has.name=alder');
  await page.waitForSelector('th[data-col="name"] .col-menu.on');
  await page.waitForTimeout(400);
  assert.ok((await rowsNow()) < allCustomers);
  await page.goto(BASE + '/#/r/customers');
  await page.waitForSelector('th[data-col="name"] .col-grip');
  await page.waitForTimeout(400);
  const drag = async (head, by) => {
    const grip = await head.locator('.col-grip').boundingBox();
    await page.mouse.move(grip.x + 4, grip.y + 8);
    await page.mouse.down();
    await page.mouse.move(grip.x + 4 + by, grip.y + 8, { steps: 4 });
    await page.mouse.up();
    await page.waitForTimeout(400);
  };
  const nameHead = page.locator('th[data-col="name"]');
  const w0 = (await nameHead.boundingBox()).width;
  await drag(nameHead, 90);
  assert.ok(Math.abs((await nameHead.boundingBox()).width - w0 - 90) < 3, 'the column follows the drag');
  assert.ok(!page.url().includes('sort='), 'dragging does not sort');
  await page.reload();
  await page.waitForSelector('table.sized th[data-col="name"] .col-grip');
  await page.waitForTimeout(400);
  assert.ok(Math.abs((await page.locator('th[data-col="name"]').boundingBox()).width - w0 - 90) < 3, 'and stays that way');
  await page.getByRole('button', { name: 'Reset columns' }).click();
  await page.waitForTimeout(300);
  assert.strictEqual(await page.locator('table.sized').count(), 0, 'Reset columns fits the table to the page again');
  // The same on any other table: the lines inside a record, kept for every record of that kind.
  await page.goto(BASE + '/#/r/sales_orders');
  await page.waitForSelector('table.cards tbody tr.link');
  await page.locator('table.cards tbody tr.link').first().click();
  await page.waitForSelector('table.lines .col-grip');
  await page.waitForTimeout(400);
  const lineHead = () => page.locator('table.lines th', { hasText: 'Description' }).first();
  const l0 = (await lineHead().boundingBox()).width;
  await drag(lineHead(), 80);
  assert.ok(Math.abs((await lineHead().boundingBox()).width - l0 - 80) < 3, 'a column of lines follows the drag');
  await page.goto(BASE + '/#/r/sales_orders');
  await page.waitForSelector('table.cards tbody tr.link');
  await page.locator('table.cards tbody tr.link').nth(1).click();
  await page.waitForSelector('table.lines.sized .col-grip');
  await page.waitForTimeout(400);
  assert.ok(Math.abs((await lineHead().boundingBox()).width - l0 - 80) < 3, 'and is the same on the next order');
  await lineHead().locator('.col-grip').dblclick({ modifiers: ['Shift'] });
  await page.waitForTimeout(300);
  assert.strictEqual(await page.locator('table.lines.sized').count(), 0, 'Shift and double-click puts the columns back');
  // Every table has the same menu on its headings, not only the lists: here, the lines of an order.
  const lineRows = () => page.locator('table.lines tbody tr:not([hidden])').count();
  const allLines = await lineRows();
  const lineMenu = lineHead().locator('.col-menu');
  await lineMenu.click();
  assert.deepStrictEqual((await page.locator('.col-pop select option').allInnerTexts()).slice(0, 3), ['Contains', 'Does not contain', 'Equals'], 'the same tests as on a list');
  await page.locator('.col-pop input').fill('no line says this');
  await page.keyboard.press('Enter');
  await page.waitForTimeout(200);
  assert.strictEqual(await lineRows(), 0, 'lines are narrowed where they stand');
  assert.ok((await page.locator('table.lines .filter-note').innerText()).includes(`Showing 0 of ${allLines}`));
  await page.locator('table.lines .filter-note button').click();
  await page.waitForTimeout(200);
  assert.strictEqual(await lineRows(), allLines);
  assert.strictEqual(await page.locator('table.lines .filter-note').count(), 0);
  await page.goto(BASE + '/#/users');
  await page.waitForSelector('text=Add someone');
  await page.waitForSelector('.content table th .col-menu');
  await page.waitForTimeout(200);
  assert.ok(await page.locator('.content table th .col-menu').count() > 3, 'and the same on a settings page');
  assert.ok(await page.locator('.content table th .col-grip').count() > 3);

  // Clicking a heading sorts one way and then the other, and says which.
  await page.goto(BASE + '/#/r/ar_invoices');
  await page.waitForSelector('th[data-col="date"] .col-menu');
  await page.waitForTimeout(500);
  const firstDate = () => page.locator('table.cards tbody tr').first().locator('td[data-label="Date"]').innerText();
  const dateHead = page.locator('th[data-col="date"]');
  assert.strictEqual(await dateHead.getAttribute('aria-sort'), 'descending', 'the usual order shows on the heading');
  const newest = await firstDate();
  await dateHead.locator('.th-label').click();
  await page.waitForTimeout(500);
  assert.strictEqual(await dateHead.getAttribute('aria-sort'), 'ascending');
  assert.notStrictEqual(await firstDate(), newest, 'oldest first');
  await dateHead.locator('.th-label').click();
  await page.waitForTimeout(500);
  assert.strictEqual(await dateHead.getAttribute('aria-sort'), 'descending');
  assert.strictEqual(await firstDate(), newest, 'and back to newest first');
  // A document shows its figures without scrolling, and doesn't waste the top of the screen.
  await page.locator('table.cards tbody tr').first().click();
  await page.waitForSelector('.doc-summary');
  assert.ok((await page.locator('.doc-top').boundingBox()).height < 270, 'the top of a document stays compact');

  // The menu is one line per area; an area's pages open as tiles beside it, and choosing one closes them.
  await page.goto(BASE + '/#/r/sales_orders');
  await page.waitForSelector('.nav .nav-area');
  assert.ok((await page.locator('.nav').evaluate((n) => n.scrollHeight)) < 900, 'the whole menu fits on a screen');
  assert.strictEqual(await page.locator('.crumb').innerText(), 'Sales', 'the page says which area it is in');
  // Everything a company makes for itself is in one area, and no longer scattered through Administration.
  await page.locator('.nav-area[data-area=admin]').click();
  await page.waitForSelector('.area-panel .area-tile');
  const adminTiles = await page.locator('.area-panel .area-tile').allInnerTexts();
  assert.ok(adminTiles.some((t) => t.includes('Users')) && !adminTiles.some((t) => /Email templates|Workflows|Custom fields|Themes/.test(t)), `${adminTiles}`);
  await page.keyboard.press('Escape');
  assert.strictEqual((await page.locator('.nav-area[data-area=reports]').innerText()).trim(), 'Customise');
  await page.locator('.nav-area[data-area=reports]').click();
  await page.waitForSelector('.area-panel .area-tile');
  const makerTiles = await page.locator('.area-panel .area-tile').allInnerTexts();
  for (const want of ['New report', 'New dashboard', 'Printed documents', 'Home screen', 'Themes', 'Custom fields', 'Email templates', 'Workflows', 'Approval rules', 'Triggers', 'Data imports']) assert.ok(makerTiles.some((t) => t.includes(want)), `${want} is under Customise: ${makerTiles}`);
  await page.locator('.area-panel .area-tile', { hasText: 'Email templates' }).click();
  await page.waitForFunction(() => location.hash === '#/r/email_templates' && !document.querySelector('.area-panel'));
  await page.waitForSelector('.nav-area[data-area=reports].on'); // and the area you are in is marked
  assert.strictEqual(await page.locator('.crumb').innerText(), 'Customise');
  await page.locator('.crumb').click();
  await page.waitForSelector('.area-panel .area-tile.on');
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => !document.querySelector('.area-panel') && document.activeElement.dataset.area === 'reports');
  console.log('the menu opens areas as tiles');

  // Every page in one list is still there for those who want it, and stays put when a link far down is clicked.
  await page.evaluate(() => fetch('/api/auth/menu-style', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ style: 'list' }) }));
  await page.goto(BASE + '/#/r/sales_orders');
  await page.reload();
  await page.waitForSelector('.nav');
  await page.waitForTimeout(400);
  const adminMenu = page.locator('.nav details', { has: page.locator('summary', { hasText: 'Customise' }) });
  if (await adminMenu.getAttribute('open') === null) await adminMenu.locator('summary').click();
  await page.locator('.nav').evaluate((n) => { n.scrollTop = n.scrollHeight; });
  await page.waitForTimeout(100);
  const low = page.locator('.nav a', { hasText: 'Email templates' }).first();
  const yBefore = (await low.boundingBox()).y;
  await low.click();
  await page.waitForTimeout(500);
  assert.ok(Math.abs((await page.locator('.nav a', { hasText: 'Email templates' }).first().boundingBox()).y - yBefore) < 1, 'the menu stays where it was scrolled to');
  await page.evaluate(() => fetch('/api/auth/menu-style', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ style: null }) }));

  // Theme override is remembered and does not flash.
  await page.goto(BASE + '/#/settings');
  await page.waitForSelector('select[aria-label=Appearance]');
  await page.selectOption('select[aria-label=Appearance]', 'light');
  await page.reload();
  await page.waitForSelector('.side');
  assert.strictEqual(await page.evaluate(() => document.documentElement.dataset.theme), 'light');
  await page.selectOption('select[aria-label=Appearance]', 'system');

  // An invoice says how far it has been settled, from its balance and due date.
  {
    const call = (method, url, body) => page.evaluate(async ([m, u, b]) => {
      const res = await fetch('/api' + u, { method: m, headers: { 'Content-Type': 'application/json' }, body: b ? JSON.stringify(b) : undefined });
      const out = await res.json();
      if (!res.ok) throw new Error(`${m} ${u}: ${JSON.stringify(out)}`);
      return out;
    }, [method, url, body]);
    const customer = (await call('GET', '/r/customers?limit=1')).rows[0].id;
    const bank = (await call('GET', '/r/bank_accounts?limit=1')).rows[0].id;
    const invoice = async (date, due) => {
      const made = await call('POST', '/r/ar_invoices', { party_id: customer, date, due_date: due, reference: 'SETTLE', lines: [{ description: 'Test', qty: '1', unit_price: '1000' }] });
      await call('POST', `/r/ar_invoices/${made.id}/actions/release`, {});
      return call('GET', `/r/ar_invoices/${made.id}`);
    };
    const pay = async (inv, share) => {
      const amount = (Number(inv.total) * share).toFixed(2);
      const made = await call('POST', '/r/ar_payments', { party_id: customer, bank_account_id: bank, date: inv.date, amount });
      await call('POST', `/r/ar_payments/${made.id}/actions/release`, {});
      await call('POST', `/r/ar_payments/${made.id}/actions/apply`, { invoice_id: inv.id, amount });
    };
    const future = new Date(Date.now() + 20 * 86400000).toISOString().slice(0, 10);
    const past = new Date(Date.now() - 12 * 86400000).toISOString().slice(0, 10);
    const open = await invoice(past, future);
    const part = await invoice(past, future);
    await pay(part, 0.6);
    const late = await invoice(past, past);
    const lateAndPart = await invoice(past, past);
    await pay(lateAndPart, 0.25);
    const paid = await invoice(past, past);
    await pay(paid, 1);
    const look = async (inv) => {
      await page.goto(BASE + `/#/r/ar_invoices/${inv.id}`);
      await page.waitForFunction((no) => document.querySelector('.bar-title h1')?.textContent === no && document.querySelector('.doc-summary'), inv.number);
      return { tag: await status(page), steps: (await page.locator('.doc-steps').innerText()).replace(/\n/g, ' > '), summary: (await page.locator('.doc-summary').innerText()).replace(/\s+/g, ' '), meter: await page.locator('.doc-summary .meter').count() };
    };
    const a = await look(open);
    assert.strictEqual(a.tag, 'Open');
    assert.strictEqual(a.meter, 0, 'no meter until something is paid');
    const b = await look(part);
    assert.strictEqual(b.tag, 'Part paid');
    assert.ok(b.steps.includes('Part paid, 60%'), b.steps);
    assert.strictEqual(b.meter, 1);
    assert.ok(/paid or credited/.test(b.summary), b.summary);
    const c = await look(late);
    assert.strictEqual(c.tag, 'Overdue');
    assert.ok(c.summary.includes('12 days overdue'), c.summary);
    const d = await look(lateAndPart);
    assert.strictEqual(d.tag, 'Overdue', 'being late matters more than having paid some');
    assert.strictEqual(d.meter, 1);
    const e = await look(paid);
    assert.strictEqual(e.tag, 'Paid');
    assert.ok(e.steps.endsWith('Paid'), e.steps);
    assert.ok(!e.summary.includes('overdue') && !e.summary.includes('Due'), 'paid is never late');
    // And the same in the list.
    await page.goto(BASE + '/#/r/ar_invoices?q=SETTLE');
    await page.waitForSelector('.owed');
    await page.waitForFunction(() => document.querySelectorAll('table.cards tbody tr a.rec-link').length === 5);
    const rows = await page.locator('table.cards tbody tr').allInnerTexts();
    const row = (inv) => rows.find((t) => t.includes(inv.number));
    assert.ok(row(late).includes('12 days late') && row(late).includes('Overdue'), row(late));
    assert.ok(!row(paid).includes('late') && row(paid).includes('Paid'), row(paid));
    assert.ok(!row(open).includes('late') && row(open).includes('Open'), row(open));
    assert.strictEqual(await page.locator('table.cards tbody .meter').count(), 2, 'a meter only where part is paid');
  }

  // A theme changes how things look and nothing else: the same words, statuses, links and icons in each.
  const readList = async () => {
    await page.goto(BASE + '/#/r/ar_invoices');
    await page.waitForSelector('.owed');
    await page.waitForSelector('table.cards tbody tr a.rec-link');
    await page.waitForTimeout(200);
    return page.evaluate(() => ({
      text: document.querySelector('.main').innerText.replace(/\s+/g, ' '),
      statusIcons: [...document.querySelectorAll('.tag .tag-icon')].filter((e) => e.getBoundingClientRect().width > 0).length,
      menuIcons: [...document.querySelectorAll('.side .nav-icon')].filter((e) => e.getBoundingClientRect().width > 0).length,
      links: [...document.querySelectorAll('.rec-link, .rec-linkq')].filter((e) => e.getBoundingClientRect().width > 0).length,
      skin: document.documentElement.dataset.skin,
      menu: getComputedStyle(document.documentElement).getPropertyValue('--side').trim().toLowerCase(),
    }));
  };
  const useTheme = async (name) => {
    await page.goto(BASE + '/#/themes');
    const card = page.locator(`[data-theme-card="${name}"]`);
    await card.locator('button', { hasText: 'Use this theme' }).click();
    await page.waitForSelector(`[data-theme-card="${name}"].in-use`);
  };
  const harbour = await readList();
  assert.strictEqual(harbour.skin, 'harbour', 'Harbour is the default');
  assert.ok(harbour.statusIcons > 0 && harbour.menuIcons > 5 && harbour.links > 0);
  assert.ok(harbour.text.includes('Owed to you') && harbour.text.includes('Of which late'));
  await useTheme('Basic');
  const basic = await readList();
  assert.strictEqual(basic.skin, 'basic');
  assert.notStrictEqual(basic.menu, harbour.menu, 'Basic looks different');
  for (const k of ['text', 'statusIcons', 'menuIcons', 'links']) assert.deepStrictEqual(basic[k], harbour[k], `${k} is the same in every theme`);
  await page.reload();
  await page.waitForSelector('.side');
  assert.strictEqual(await page.evaluate(() => document.documentElement.dataset.skin), 'basic', 'the choice is remembered');

  // The sign-in screen follows the theme: the sea for Harbour, plain black and white for Basic.
  const signInPage = async () => {
    const state = await ctx.storageState();
    const away = await browser.newContext({ viewport: { width: 1360, height: 860 }, colorScheme: 'light', storageState: { cookies: [], origins: state.origins } });
    const p = await away.newPage();
    await p.goto(BASE + '/#/login');
    await p.waitForSelector('.auth-box form, .auth-box');
    return { p, away };
  };
  {
    const { p, away } = await signInPage();
    assert.strictEqual(await p.locator('.sea').count(), 0, 'Basic has no sea');
    assert.strictEqual(await p.evaluate(() => document.documentElement.dataset.skin), 'basic');
    await away.close();
  }

  // Both included themes pass the checks a company's own theme has to pass, in light and in dark.
  for (const from of ['basic', 'harbour']) {
    await page.goto(BASE + `/#/themes/new/${from}`);
    await page.waitForSelector('.maker');
    assert.strictEqual(await page.locator('.legible .bad-pair').count(), 0, `${from} is easy to read`);
    await page.fill('#theme-name', `Copy of ${from}`);
    await page.locator('.bar-actions button', { hasText: 'Save theme' }).click();
    await page.waitForSelector(`[data-theme-card="Copy of ${from}"]`);
  }

  // The maker shows a colour change straight away, warns about one that can't be read, and won't save it.
  await page.goto(BASE + '/#/themes/new/harbour');
  await page.waitForSelector('.maker');
  await page.fill('#theme-name', 'Forest');
  await page.selectOption('#login-style', 'plain');
  await page.fill('#login-heading', 'Welcome to Forest');
  await page.fill('#login-message', 'Sign in with your work email.');
  await page.fill('input[aria-label="Links"]', '#111111');
  await page.waitForSelector('.legible .bad-pair');
  await page.locator('.bar-actions button', { hasText: 'Save theme' }).click();
  await page.waitForFunction(() => document.getElementById('msg').textContent.includes('Links on tiles'));
  assert.ok(await page.locator('.maker').count(), 'still on the maker, nothing lost');
  await page.fill('input[aria-label="Links"]', '#6fd08f');
  await page.waitForFunction(() => !document.querySelector('.legible .bad-pair'));
  await page.fill('input[aria-label="Background"] >> nth=0', '#143d23');
  assert.strictEqual(await page.locator('.tp.big').evaluate((el) => el.style.getPropertyValue('--side')), '#143d23', 'the preview follows');
  const saveBox = await page.locator('.bar-actions button', { hasText: 'Save theme' }).boundingBox();
  await page.locator('.mode-switch button', { hasText: 'Light' }).click();
  assert.deepStrictEqual(await page.locator('.bar-actions button', { hasText: 'Save theme' }).boundingBox(), saveBox, 'switching modes moves nothing');
  assert.notStrictEqual(await page.locator('.tp.big').evaluate((el) => el.style.getPropertyValue('--side')), '#143d23', 'light has its own colours');
  await page.locator('.mode-switch button', { hasText: 'Dark' }).click();
  await page.locator('.bar-actions button', { hasText: 'Save theme' }).click();
  await page.waitForSelector('[data-theme-card="Forest"]');
  await useTheme('Forest');
  const forest = await readList();
  assert.strictEqual(forest.menu, '#143d23', 'the company now uses its own colours');
  for (const k of ['text', 'statusIcons', 'menuIcons', 'links']) assert.deepStrictEqual(forest[k], harbour[k], `${k} is the same in a company's own theme`);
  {
    const { p, away } = await signInPage();
    assert.strictEqual(await p.locator('.auth-welcome h2').innerText(), 'Welcome to Forest', "a company's own words");
    assert.strictEqual(await p.locator('.sea').count(), 0, 'its chosen background');
    await away.close();
  }
  // Before the first paint on the next visit, and for the sign-in page too.
  await page.reload({ waitUntil: 'commit' });
  await page.waitForSelector('html[data-skin]');
  assert.strictEqual(await page.evaluate(() => document.documentElement.style.getPropertyValue('--side')), '#143d23', 'no flash of another theme');

  // Back to the default, tidying up what was made.
  await useTheme('Harbour');
  page.once('dialog', (d) => d.accept());
  await page.locator('[data-theme-card="Forest"] button', { hasText: 'Delete' }).click();
  await page.waitForFunction(() => !document.querySelector('[data-theme-card="Forest"]'));
  assert.strictEqual(await page.evaluate(() => document.documentElement.style.getPropertyValue('--side')), '', 'nothing of the old theme is left behind');
  {
    const { p, away } = await signInPage();
    assert.strictEqual(await p.locator('.sea .sea-layer').count(), 4, 'Harbour has the sea');
    const fills = await p.locator('.sea .sea-top').evaluateAll((els) => els.map((e) => getComputedStyle(e).stopColor));
    assert.strictEqual(new Set(fills).size, 4, 'each layer its own shade');
    await away.close();
  }

  // Group accounts need two companies, so add one, look, and go back.
  await page.evaluate(() => fetch('/api/auth/company', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ company: 'Second Co', base_currency: 'GBP' }) }));
  await page.reload();
  await page.waitForSelector('.tiles, .panel');
  // Found in the ledger's area, with the ledger's reports, not on its own.
  await page.locator('.nav-area[data-area=gl]').click();
  await page.locator('.area-panel .area-tile', { hasText: 'Group accounts and intercompany' }).click();
  await page.waitForFunction(() => location.hash === '#/group');
  await page.waitForSelector('.report table');
  assert.match(await page.locator('.report').innerText(), /Total assets/);
  const firstCo = await page.evaluate(() => fetch('/api/me').then((r) => r.json()).then((m) => m.companies.find((c) => c.name !== 'Second Co').id));
  await page.evaluate((id) => fetch('/api/auth/switch', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ tenant_id: id }) }), firstCo);
  await page.reload();
  await page.waitForTimeout(400);
  console.log('group report drawn');

  // A role is made by choosing, with one Save for all of it, and nothing typed from memory.
  await page.goto(BASE + '/#/r/roles/new');
  await page.waitForSelector('.role-work');
  assert.strictEqual(await page.locator('input[placeholder*="gl.read"]').count(), 0, 'no typing in rights');
  await page.fill('#role-name', 'Smoke clerk');
  await page.locator('.role-area', { hasText: 'Sales' }).click();
  await page.locator('.role-level', { hasText: 'View and edit' }).locator('input').check();
  assert.ok((await page.locator('.role-area', { hasText: 'Sales' }).innerText()).includes('View and edit'), 'the side shows what was chosen');
  await page.selectOption('select[aria-label="Rights on Sales orders"]', 'view');
  const saveRoleBox = await page.locator('.bar-actions button.primary').boundingBox();
  await page.locator('button', { hasText: 'Next area' }).click();
  assert.strictEqual(await page.locator('.role-pane-title').innerText(), 'Purchasing', 'stepping through the areas in order');
  assert.deepStrictEqual(await page.locator('.bar-actions button.primary').boundingBox(), saveRoleBox, 'Save stays put');
  assert.strictEqual(await page.evaluate(() => fetch('/api/r/roles?q=Smoke%20clerk').then((r) => r.json()).then((d) => d.total)), 0, 'nothing is kept until Save');
  await page.locator('.bar-actions button.primary').click();
  await page.waitForFunction(() => location.hash.match(/roles\/[0-9a-f-]{36}/));
  await page.waitForSelector('.role-work');
  const saved = await page.evaluate(() => fetch('/api/r/roles?q=Smoke%20clerk').then((r) => r.json()).then((d) => d.rows[0].perms));
  assert.deepStrictEqual(saved.sort(), ['sales.read', 'sales.write', 'screen:sales_orders=view'].sort());
  assert.strictEqual(await page.locator('.bar-actions button.primary').isDisabled(), true, 'nothing to save yet');
  await page.locator('.role-area', { hasText: 'Sales' }).click();
  assert.strictEqual(await page.locator('select[aria-label="Rights on Sales orders"]').inputValue(), 'view', 'opens as it was saved');
  await page.locator('.bar-actions button', { hasText: 'Delete' }).waitFor();
  // Standard roles can't be deleted, and the one that can do everything can't be narrowed.
  await page.goto(BASE + '/#/r/roles');
  await page.waitForSelector('table.cards tbody tr');
  await page.locator('table.cards tbody a.rec-link', { hasText: 'Administrator' }).click();
  await page.waitForSelector('.role-work');
  assert.strictEqual(await page.locator('.bar-actions button', { hasText: 'Delete' }).count(), 0);
  assert.strictEqual(await page.locator('.bar-actions button', { hasText: 'Save role' }).count(), 0);
  assert.strictEqual(await page.locator('#role-everything').isDisabled(), true);
  console.log('roles are made by choosing');

  // Someone on the company's own domain is ready the moment they're added; anyone else gets an invitation.
  await page.goto(BASE + '/#/identity');
  await page.waitForSelector('.panel');
  await field(page, 'Domain, like').locator('input').fill('smoke-managed.test');
  await page.locator('button', { hasText: 'Add domain' }).click();
  await page.locator('.domain-row button', { hasText: 'Check now' }).click();
  await page.waitForFunction(() => document.getElementById('msg').textContent.includes('is proved'));
  await page.goto(BASE + '/#/users');
  await page.waitForSelector('.person-kind');
  const addButton = page.locator('.panel', { hasText: 'Add someone' }).locator('button.primary');
  await field(page, 'Name').locator('input').first().fill('Mo Managed');
  await field(page, 'Email').locator('input').first().fill('friend@personal.test');
  assert.strictEqual(await addButton.innerText(), 'Send invitation');
  assert.ok((await page.locator('.person-kind').innerText()).startsWith('Guest'));
  assert.ok(!(await page.locator('#person-signin').isVisible()), 'a guest chooses for themselves');
  const addBox = await addButton.boundingBox();
  await field(page, 'Email').locator('input').first().fill('mo@smoke-managed.test');
  assert.strictEqual(await addButton.innerText(), 'Add person');
  assert.ok((await page.locator('.person-kind').innerText()).startsWith('Managed'));
  assert.deepStrictEqual(await addButton.boundingBox(), addBox, 'typing an address moves nothing');
  await pick(page, field(page, 'Role'), 'Sales');
  await page.selectOption('#person-signin', 'password');
  await page.fill('#person-password', 'given-by-admin-1');
  await addButton.click();
  await page.waitForFunction(() => document.getElementById('msg').textContent.includes('can sign in now'));
  await page.waitForSelector('tr:has-text("mo@smoke-managed.test")');
  assert.ok((await page.locator('tr', { hasText: 'mo@smoke-managed.test' }).innerText()).includes('Managed'));
  assert.strictEqual(await page.locator('tr', { hasText: 'mo@smoke-managed.test' }).getByRole('button', { name: 'Set password for Mo Managed', exact: true }).count(), 1);
  const moCtx = await browser.newContext({ viewport: { width: 1360, height: 860 }, colorScheme: 'light' });
  const mo = await moCtx.newPage();
  await mo.goto(BASE + '/#/login');
  await mo.fill('input[type=email]', 'mo@smoke-managed.test');
  await mo.fill('input[type=password]', 'given-by-admin-1');
  await mo.keyboard.press('Enter');
  await mo.waitForSelector('text=Choose your own password');
  assert.strictEqual(await mo.locator('.side').count(), 0, 'nothing else until then');
  const moBoxes = mo.locator('input[type=password]');
  await moBoxes.nth(0).fill('given-by-admin-1');
  await moBoxes.nth(1).fill('mo-chose-this-one');
  await mo.locator('button.primary').click();
  await mo.waitForSelector('.nav');
  assert.ok(await mo.locator('.nav .nav-area', { hasText: 'Sales' }).count(), 'in, with the access decided in advance');
  assert.strictEqual(await mo.locator('.nav .nav-area', { hasText: 'Payroll' }).count(), 0);
  await moCtx.close();
  console.log('managed people are ready at once');

  // A test company can't be mistaken for production, on any screen, in any theme.
  await page.goto(BASE + '/#/companies');
  await page.waitForSelector('#new-company-name');
  assert.strictEqual(await page.locator('.company-switch .env-production').count(), 1, 'production says so');
  assert.strictEqual(await page.locator('.env-strip').count(), 0, 'and has no test warning');
  await page.fill('#new-company-name', 'Smoke Test Co');
  await page.selectOption('#new-company-kind', 'test');
  await page.locator('button', { hasText: 'Start company' }).click();
  await page.waitForSelector('.env-strip');
  assert.strictEqual(await page.locator('.company-switch .env-test').count(), 1);
  assert.ok((await page.locator('.env-strip').innerText()).includes('nothing is sent'));
  assert.ok((await page.title()).startsWith('TEST: '), 'the browser tab says so too');
  await page.goto(BASE + '/#/r/ar_invoices');
  await page.waitForSelector('.env-strip');
  await page.waitForSelector('.owed');
  assert.strictEqual(await page.locator('table.cards tbody tr a.rec-link').count(), 0, "production's invoices aren't here");
  const stripBox = await page.locator('.env-strip').boundingBox();
  assert.ok(stripBox.height >= 20 && stripBox.y <= 1, 'the warning is at the very top');
  await page.locator('.main').evaluate((m) => { m.scrollTop = 500; });
  await page.waitForTimeout(100);
  assert.ok((await page.locator('.env-strip').boundingBox()).y <= 1, 'and stays there when scrolling');

  // Signing in with a choice of companies asks which, and shows which is which.
  const chooser = await browser.newContext({ viewport: { width: 1360, height: 860 }, colorScheme: 'light' });
  const cp = await chooser.newPage();
  await cp.goto(BASE + '/#/login');
  await cp.waitForTimeout(1000);
  // The sea carries on from one step of signing in to the next, rather than starting again.
  const seaAt = () => cp.locator('.sea-1').evaluate((el) => ({ time: el.getAnimations()[0].effect.getComputedTiming().progress * 70000, at: performance.now() }));
  await cp.fill('input[type=email]', process.env.EMAIL);
  await cp.fill('input[type=password]', process.env.PASSWORD);
  const seaBefore = await seaAt();
  await cp.keyboard.press('Enter');
  await cp.waitForSelector('.company-choice');
  const seaAfter = await seaAt();
  const drift = Math.abs(((seaAfter.time - seaBefore.time) - (seaAfter.at - seaBefore.at)) % 70000);
  assert.ok(drift < 200 || drift > 69800, `the waves jumped by ${drift}ms`);
  assert.strictEqual(await cp.locator('.side').count(), 0, 'no way in until one is chosen');
  const choices = await cp.locator('.company-choice').allInnerTexts();
  assert.ok(choices.length >= 3 && choices.some((t) => t.includes('Smoke Test Co') && t.includes('Test')) && /Production/.test(choices[0]), choices.join(' | '));
  await cp.locator('.company-choice', { hasText: 'Smoke Test Co' }).click();
  await cp.waitForSelector('.env-strip');

  // One tab switching doesn't let another write to the wrong company.
  const main = await page.evaluate(() => fetch('/api/me').then((r) => r.json()).then((m) => m.companies.find((c) => c.kind === 'production' && c.name !== 'Second Co').id));
  await page.goto(BASE + '/#/r/customers/new');
  await page.waitForSelector('.env-strip');
  await page.waitForSelector('.form-grid');
  const errorsBefore = errors.length;
  // The refusal shows on whichever request meets it first: the save below, or anything the page asks for by itself
  // in between, which redraws the form before the save is pressed. So the message is watched for from here on.
  await page.evaluate(() => {
    window.sawSwitched = false;
    new MutationObserver(() => { const m = document.getElementById('msg'); if (m && m.textContent.includes('another tab')) window.sawSwitched = true; }).observe(document.body, { childList: true, characterData: true, subtree: true });
  });
  await page.evaluate((id) => fetch('/api/auth/switch', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ tenant_id: id }) }), main);
  await field(page, 'Code').locator('input').first().fill('WRONG');
  await field(page, 'Name').locator('input').first().fill('Meant for test');
  await page.locator('.bar-actions button.primary').click();
  await page.waitForFunction(() => window.sawSwitched);
  await page.waitForFunction(() => !document.querySelector('.env-strip'));
  const wrong = await page.evaluate(() => fetch('/api/r/customers?q=WRONG').then((r) => r.json()).then((r) => r.total));
  assert.strictEqual(wrong, 0, 'nothing landed in production');
  // The refusals this set up on purpose show as failed requests in the browser's log, and only those.
  const staged = errors.splice(errorsBefore);
  assert.ok(staged.every((e) => e.includes('409')), staged.join(' | '));

  // The switcher moves between them, and the warning goes.
  await page.goto(BASE + '/#/');
  await page.waitForSelector('select[aria-label=Company]');
  const testCo = await page.locator('select[aria-label=Company] option', { hasText: 'Smoke Test Co' }).getAttribute('value');
  await page.selectOption('select[aria-label=Company]', testCo);
  // A wave washes across carrying the company's name, so the change can't go unnoticed, and is soon gone.
  await page.waitForSelector('.tide .tide-company');
  assert.ok((await page.locator('.tide-company').innerText()).includes('Smoke Test Co'));
  await page.waitForSelector('.env-strip');
  await page.waitForFunction(() => !document.querySelector('.tide'));
  assert.ok((await page.locator('#msg').innerText()).includes('You are now in Smoke Test Co'));
  await page.selectOption('select[aria-label=Company]', main);
  await page.waitForFunction(() => !document.querySelector('.env-strip'));
  assert.strictEqual(await page.locator('.company-switch .env-production').count(), 1);

  // Each person puts their companies in their own order, and the menu follows.
  await page.goto(BASE + '/#/companies');
  await page.waitForSelector('[data-move]');
  const menuOrder = () => page.locator('select[aria-label=Company] option').allInnerTexts();
  const firstBefore = (await menuOrder())[0];
  const secondBefore = (await menuOrder())[1];
  await page.getByRole('button', { name: `Move ${firstBefore} down`, exact: true }).click();
  await page.waitForFunction((n) => document.querySelector('select[aria-label=Company] option').textContent === n, secondBefore);
  assert.strictEqual((await menuOrder())[1], firstBefore);
  await page.reload();
  await page.waitForSelector('select[aria-label=Company]');
  assert.strictEqual((await menuOrder())[0], secondBefore, 'remembered');
  assert.ok(await page.locator('.company-arrange').count(), 'and easy to find from the menu');

  // Who gets into which: an administrator sees every company they look after, side by side.
  await page.goto(BASE + '/#/companies');
  await page.waitForSelector('.access-grid');
  const heads = await page.locator('.access-grid thead th').allInnerTexts();
  assert.ok(heads.some((t) => t.includes('Smoke Test Co')) && heads.some((t) => t.includes('Second Co')), heads.join(' | '));
  await chooser.close();

  // Copy this company to a test company: its figures come across, and it can be deleted again.
  const owedHere = await page.evaluate(() => fetch('/api/outstanding/ar_invoices').then((r) => r.json()).then((d) => d.total));
  await page.fill('#copy-name', 'Smoke Copy');
  await page.locator('button', { hasText: 'Copy to a test company' }).click();
  await page.waitForSelector('.env-strip', { timeout: 30000 });
  assert.strictEqual(await page.evaluate(() => fetch('/api/outstanding/ar_invoices').then((r) => r.json()).then((d) => d.total)), owedHere, 'the same amount owed in the copy');
  await page.goto(BASE + '/#/companies');
  await page.waitForSelector('.danger-row button');
  assert.ok((await page.locator('.panel', { hasText: 'Copied from' }).first().innerText()).includes('stays a test company'));
  page.once('dialog', (d) => d.accept('Smoke Copy'));
  await page.locator('.danger-row button').click();
  await page.waitForSelector('.company-choice');
  assert.ok(!(await page.locator('.company-choice').allInnerTexts()).some((t) => t.includes('Smoke Copy')), 'gone');
  await page.locator('.company-choice', { hasText: 'Second Co' }).waitFor();
  const mainName = await page.evaluate((id) => fetch('/api/me').then((r) => r.json()).then((m) => m.companies.find((c) => c.id === id).name), main);
  await page.locator('.company-choice', { hasText: mainName }).click();
  await page.waitForSelector('.side');
  console.log('test and production companies are kept apart');

  // Settings shows the connected-service panels without script errors.
  await page.goto(BASE + '/#/settings');
  // Running it yourself there is no plan to show, so only a hosted service has this panel.
  const selfHosted = await page.evaluate(() => fetch('/api/me').then((r) => r.json()).then((m) => m.self_hosted));
  if (selfHosted) assert.equal(await page.locator('text=Plan and billing').count(), 0, 'no billing when running it yourself');
  else await page.waitForSelector('text=Plan and billing');
  await page.waitForSelector('text=Two-factor sign-in');
  await page.waitForSelector('text=Single sign-on');
  await page.waitForTimeout(400);

  // A company's own field shows on the form and in the list.
  await page.goto(BASE + '/#/r/customers');
  await page.waitForSelector('th:has-text("Sector")');
  await page.goto(BASE + '/#/r/customers/new');
  await page.waitForSelector('label:has-text("Sector")');

  // The report designer builds and runs a report without writing anything by hand.
  await page.goto(BASE + '/#/designer/new');
  await page.waitForSelector('text=Columns');
  await page.selectOption('select[aria-label="Data"]', 'stock');
  await page.locator('label', { hasText: 'SKU' }).click();
  await page.locator('label', { hasText: /^Value$/ }).click();
  await page.locator('.bar-actions button.primary').click();
  await page.waitForSelector('.report tbody tr td');
  assert.match(await page.locator('.report').innerText(), /FG-CAB/);
  const savedId = await page.evaluate(() => fetch('/api/meta').then((r) => r.json()).then((m) => m.custom_reports[0].id));
  await page.goto(BASE + `/#/designer/${savedId}`);
  await page.waitForSelector('.report tbody tr td');
  // A chart, subtotals, a question, a drill through to the record, and the file outputs.
  const built = await page.evaluate(async () => {
    const send = (m, u, b) => fetch(u, { method: m, headers: { 'content-type': 'application/json', 'x-requested-with': 'keelson' }, body: JSON.stringify(b) }).then((r) => r.json());
    const def = { dataset: 'sales_invoices', title: 'Sales by customer', columns: [{ key: 'customer' }, { key: 'net_base', agg: 'sum' }], chart: { kind: 'bar', x: 'customer', y: 'net_base' }, filters: [{ key: 'customer', op: 'contains', value: '', ask: true }] };
    const a = await send('POST', '/api/r/custom_reports', { name: 'Sales by customer', dataset: 'sales_invoices', definition: def });
    const b = await send('POST', '/api/r/custom_reports', { name: 'Customer list', dataset: 'screen:customers', definition: { dataset: 'screen:customers', columns: [{ key: 'code' }, { key: 'name' }] } });
    return [a.id, b.id];
  });
  await page.goto(BASE + `/#/designer/${built[0]}`);
  await page.waitForSelector('.report .chart svg path.bar-rev');
  const bars = await page.locator('.report .chart svg path.bar-rev').count();
  assert.ok(bars >= 1, 'a bar for each customer, not one for the total');
  assert.equal(await page.locator('.report tr.total').count(), 1);
  assert.equal(await page.locator('details.design[open]').count(), 0, 'a saved report opens as a report');
  await page.locator('details.design > summary').click();
  assert.equal(await page.locator('details.design select[aria-label="Filter column"], details.design .toolbar').count() > 0, true, 'its filter is listed');
  assert.ok(!(await page.locator('details.design').innerText()).includes('[object'), 'nothing renders as an object');
  await page.locator('details.design > summary').click();
  await page.fill('input[aria-label="Question: Customer"]', 'no such customer');
  await page.keyboard.press('Enter');
  await page.waitForSelector('.report >> text=No rows.');
  const [dl] = await Promise.all([page.waitForEvent('download'), page.locator('.bar-actions button', { hasText: 'Excel' }).click()]);
  assert.match(dl.suggestedFilename(), /\.xlsx$/);
  await page.goto(BASE + `/#/designer/${built[1]}`);
  await page.waitForSelector('.report tbody tr.link');
  await page.locator('.report tbody tr.link').first().click();
  await page.waitForFunction(() => /#\/r\/customers\//.test(location.hash));
  // A report combines data from several places, guessing how each relates, and prints on a page laid out by hand.
  await page.goto(BASE + '/#/designer/new');
  await page.waitForSelector('select[aria-label="Data"]');
  await page.selectOption('select[aria-label="Data"]', 'lines:sales_orders');
  await page.getByRole('button', { name: 'Combine with more data' }).click();
  assert.strictEqual(await page.locator('select[aria-label="More data 1"]').inputValue(), 'screen:sales_orders', 'lines are first combined with the document they belong to');
  assert.strictEqual(await page.locator('select[aria-label^="Match 1, in"]').inputValue(), '_id');
  await page.getByRole('button', { name: 'Combine with more data' }).click();
  await page.selectOption('select[aria-label="More data 2"]', 'screen:customers');
  assert.strictEqual(await page.locator('select[aria-label^="Match 2, from"]').inputValue(), 'j1.party_id', 'and customers by the order\'s customer');
  for (const l of ['Sales order', 'Quantity']) await page.locator(`.col-pick:has(label:text-is("${l}")) input`).first().check();
  await page.locator('.col-picks').nth(2).locator('.col-pick:has(label:text-is("Name")) input').check();
  assert.ok(!(await page.locator('.content').innerText()).includes('[object'), 'nothing renders as an object');
  await page.getByRole('button', { name: 'Run', exact: true }).click();
  await page.waitForSelector('.report table tbody tr');
  assert.strictEqual(await page.locator('.report table thead th').count(), 3);
  await page.getByRole('button', { name: 'Lay out the printed page' }).click();
  await page.waitForSelector('.lay-page .lay-item');
  const laid = page.locator('.lay-item', { hasText: '[Report title]' });
  const at0 = await laid.boundingBox();
  await page.mouse.move(at0.x + 20, at0.y + 8);
  await page.mouse.down();
  await page.mouse.move(at0.x + 70, at0.y + 8, { steps: 4 });
  await page.mouse.up();
  assert.ok(Math.abs((await page.locator('.lay-item.on').boundingBox()).x - at0.x - 50) < 3, 'what is on the page is dragged to where it should print');
  assert.strictEqual(await page.locator('.lay-props input[aria-label="From the left"]').inputValue(), '40', 'in points');
  await page.getByRole('button', { name: 'Add words' }).click();
  await page.fill('.lay-props input[aria-label="Says"]', 'Checked by the smoke test');
  await page.fill('input[aria-label="Report name"]', `Laid out ${Date.now()}`);
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await page.waitForFunction(() => /#\/designer\/[0-9a-f-]{36}/.test(location.hash));
  const laidPdf = await page.context().request.get(BASE + `/api/designer/${page.url().split('/').pop()}/export.pdf`);
  assert.strictEqual(laidPdf.status(), 200);
  const laidText = (await laidPdf.body()).toString('latin1');
  assert.ok(laidText.startsWith('%PDF') && laidText.includes(Buffer.from('Checked by the smoke test').toString('hex').toUpperCase()), 'and the page prints what was put on it');
  // A column worked out from two others: an average from the totals, which the total row then leaves alone.
  // The report just saved stays on show until the new one arrives, and it has the same boxes, so go by its empty name.
  await page.goto(BASE + '/#/designer/new');
  await page.waitForFunction(() => document.querySelector('input[aria-label="Report name"]')?.value === '');
  await page.selectOption('select[aria-label="Data"]', 'sales_invoices');
  for (const l of ['Customer', 'Quantity', 'Net, base currency']) await page.locator(`.col-pick:has(label:text-is("${l}")) input`).first().check();
  await page.selectOption('select[aria-label="How to show Quantity"]', 'sum');
  await page.selectOption('select[aria-label="How to show Net, base currency"]', 'sum');
  await page.getByRole('button', { name: 'Add a worked-out column' }).click();
  await page.fill('input[aria-label="Worked-out column 1 name"]', 'Average price');
  await page.keyboard.press('Tab');
  await page.selectOption('select[aria-label="Worked-out column 1 first figure"]', 'net_base');
  await page.selectOption('select[aria-label="Worked-out column 1 sum"]', 'div');
  await page.selectOption('select[aria-label="Worked-out column 1 second figure"]', 'qty');
  await page.locator('.calc-row .keep-check input').check();
  assert.ok(!(await page.locator('.content').innerText()).includes('[object'));
  await page.getByRole('button', { name: 'Run', exact: true }).click();
  await page.waitForSelector('.report table tbody tr');
  assert.strictEqual((await page.locator('.report table thead th').allInnerTexts()).map((t) => t.trim())[3], 'Average price');
  const worked = (await page.locator('.report table tbody tr').first().locator('td').allInnerTexts()).map((t) => Number(t.replace(/,/g, '')));
  assert.ok(Math.abs(worked[3] - worked[2] / worked[1]) < 0.01, `net over quantity: ${worked}`);
  assert.strictEqual((await page.locator('.report table tbody tr.total td').nth(3).innerText()).trim(), '', 'an average isn\'t added up');
  // A dashboard is made from saved reports: a figure, a chart and a table, and it is then in the menu.
  await page.goto(BASE + `/#/designer/${built[0]}`);
  await page.waitForSelector('.report table');
  await page.locator('.bar-actions button', { hasText: 'Add to a dashboard' }).click();
  await page.fill('dialog input[aria-label="New dashboard name"]', 'Smoke overview');
  assert.strictEqual(await page.locator('dialog select[aria-label="Dashboard"]').inputValue(), '', 'a name typed means a new dashboard, even with others there');
  await page.selectOption('dialog select[aria-label="Shown as"]', 'chart');
  await page.locator('dialog button[type=submit]').click();
  await page.waitForFunction(() => /#\/dash\/[0-9a-f-]{36}/.test(location.hash));
  await page.waitForSelector('.dash-edit-row');
  await page.getByRole('button', { name: 'Add a panel' }).click();
  await page.selectOption('select[aria-label="Panel 2 report"]', built[0]);
  await page.waitForFunction(() => document.querySelectorAll('select[aria-label="Panel 2 figure"] option').length > 1, null, { timeout: 10000 });
  const figureChoices = await page.locator('select[aria-label="Panel 2 figure"] option').allInnerTexts();
  assert.ok(figureChoices.length > 1 && figureChoices[0] === 'Number of rows', `${figureChoices}`);
  await page.selectOption('select[aria-label="Panel 2 figure"]', { index: 1 });
  await page.fill('input[aria-label="Panel 2 title"]', 'Sales so far');
  await page.getByRole('button', { name: 'Add a panel' }).click();
  await page.selectOption('select[aria-label="Panel 3 shown as"]', 'table');
  await page.selectOption('select[aria-label="Panel 3 width"]', 'full');
  assert.strictEqual(await page.locator('.dash-grid .dash-w').count(), 3, 'it shows how it will look as it is put together');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await page.waitForFunction(() => !document.querySelector('.dash-edit-row') && document.querySelectorAll('.dash-grid .dash-w').length === 3);
  assert.ok(/\d/.test(await page.locator('.dash-figure strong').innerText()), 'the figure is drawn');
  assert.ok(await page.locator('.dash-chart svg').count() === 1 && await page.locator('.dash-table table').count() === 1);
  assert.ok(!(await page.locator('.content').innerText()).includes('[object'));
  assert.strictEqual(await page.locator('.nav-favs a', { hasText: 'Smoke overview' }).count(), 1, 'and it is in the menu');
  // A company lays out its own invoice, and the invoice then prints on it; taking it away puts the standard page back.
  await page.goto(BASE + '/#/doc-layouts');
  await page.locator('.content table tbody tr', { hasText: 'Invoices and credit notes' }).waitFor();
  assert.strictEqual(await page.locator('.content table tbody tr').count(), 11);
  // The page each kind starts from is one the server will take, and long descriptions are set to grow.
  for (const kind of ['delivery_note', 'statement', 'reminder_letter', 'remittance', 'receipt', 'payslip', 'pension_letter']) {
    await page.goto(BASE + `/#/doc-layouts/${kind}`);
    await page.getByRole('button', { name: 'Lay out your own page' }).click();
    await page.waitForSelector('.lay-page .lay-item');
    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await page.waitForFunction(() => document.getElementById('msg').textContent.includes('Saved'));
    assert.strictEqual(await page.evaluate((k) => fetch(`/api/admin/document-layouts/${k}`, { method: 'DELETE', headers: { 'X-Requested-With': 'fetch' } }).then((r) => r.status), kind), 200);
  }
  await page.goto(BASE + '/#/doc-layouts');
  await page.locator('.content table tbody tr', { hasText: 'Invoices and credit notes' }).locator('a').click();
  await page.getByRole('button', { name: 'Lay out your own page' }).click();
  await page.waitForSelector('.lay-page .lay-item');
  assert.deepStrictEqual(await page.locator('.lay-band-head span').allInnerTexts(), ['Top of every page', 'Before the first line, once', 'Each line', 'After the last line', 'Foot of every page']);
  assert.ok(await page.locator('.lay-item', { hasText: '[Customer]' }).count() >= 1 && await page.locator('.lay-item', { hasText: '[Total]' }).count() >= 1, 'it starts from the standard look, to be moved about');
  await page.locator('.lay-band[data-band="detail"] .lay-item', { hasText: '[Description]' }).click();
  assert.ok(await page.locator('.lay-props label', { hasText: 'Grows to fit long words' }).locator('input').isChecked(), 'a long description takes the lines it needs');
  await page.locator('.lay-band[data-band="report_header"]').evaluate((b) => b.previousElementSibling.querySelector('input').focus());
  await page.keyboard.press('Control+A');
  await page.keyboard.type('20');
  await page.keyboard.press('Tab');
  await page.locator('.lay-band[data-band="report_header"]').click({ position: { x: 200, y: 6 } });
  await page.getByRole('button', { name: 'Add words' }).click();
  await page.fill('.lay-props input[aria-label="Says"]', 'Thank you for your order');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await page.waitForFunction(() => document.getElementById('msg').textContent.includes('Saved'));
  const anInvoice = await page.evaluate(() => fetch('/api/r/ar_invoices?limit=1').then((r) => r.json()).then((d) => d.rows[0].id));
  const pdfSays = async (words) => (await (await page.context().request.get(BASE + `/api/pdf/ar_invoices/${anInvoice}`)).body()).toString('latin1').includes(Buffer.from(words).toString('hex').toUpperCase());
  assert.ok(await pdfSays('Thank you for your order'), 'the invoice prints on the company\'s own page');
  await page.locator('.bar-actions button', { hasText: 'Use the standard page' }).click();
  await page.locator('dialog button[type=submit]').click();
  await page.waitForFunction(() => location.hash === '#/doc-layouts');
  assert.ok(!(await pdfSays('Thank you for your order')) && await pdfSays('Bill to'), 'and on the standard page again once that is taken away');
  // A vendor's statement is set against the bills on the books, from the statement itself.
  const aStatement = await page.evaluate(() => fetch('/api/r/vendor_statements?limit=1').then((r) => r.json()).then((d) => d.rows[0].id));
  await page.goto(BASE + `/#/r/vendor_statements/${aStatement}`);
  const check = page.locator('a.btn', { hasText: 'Check against our books' });
  await check.waitFor();
  assert.ok((await check.getAttribute('href')).includes(`#/report/vendor_statement_check?statement_id=${aStatement}`));
  await page.goto(BASE + `/#/report/vendor_statement_check?statement_id=${aStatement}`);
  await page.locator('.content td', { hasText: 'Not on our books' }).first().waitFor();
  assert.ok((await page.locator('.content').innerText()).includes('Paid or settled on our books'), 'what was paid and what never arrived are told apart');
  await page.goto(BASE + '/#/r/vendor_statements/new');
  await page.getByRole('button', { name: 'Read a document' }).waitFor();
  // The monitor opens, and a role can be narrowed screen by screen.
  await page.goto(BASE + '/#/system');
  await page.waitForSelector('text=Signed in');
  console.log('report designer works');

  // A till sale, by keyboard, from opening the drawer to counting it.
  await page.goto(BASE + '/#/pos');
  await page.waitForSelector('text=Float in the drawer');
  await page.locator('button', { hasText: 'Open till' }).click();
  await page.waitForSelector('input[aria-label="Scan or search for an item"]');
  await page.fill('input[aria-label="Scan or search for an item"]', 'SV-CARE');
  await page.keyboard.press('Enter');
  await page.waitForSelector('text=Annual care plan');
  await page.waitForFunction(() => document.querySelector('.till-bar .big-figure').textContent.includes('60') || document.querySelector('.till-bar .big-figure').textContent.includes('72'));
  const due = await page.locator('.till-bar .big-figure').innerText();
  await page.fill('input[aria-label="Cash handed over"]', '100');
  await page.locator('.till-bar button.primary').click();
  await page.waitForSelector('text=/Change:/');
  assert.ok(due, 'a total was shown');
  // The receipt, then bringing it back.
  const saleNumber = (await page.locator('.msg').innerText()).split(' ')[0];
  await page.locator('a.btn', { hasText: 'Receipt for' }).click();
  await page.waitForSelector('.receipt');
  assert.match(await page.locator('.receipt').innerText(), /Annual care plan/);
  await page.goBack();
  await page.waitForSelector('input[aria-label="Scan or search for an item"]');
  await page.locator('summary', { hasText: 'Give a refund' }).click();
  await page.locator('.field', { hasText: 'Number on the receipt' }).locator('input').fill(saleNumber);
  await page.locator('button', { hasText: 'Find sale' }).click();
  await page.fill('input[aria-label^="Coming back"]', '1');
  await page.locator('button', { hasText: 'Give refund' }).click();
  await page.waitForSelector('text=/refunded/');
  await page.locator('summary', { hasText: 'Close the till' }).click();
  await page.locator('button', { hasText: 'Count and close' }).scrollIntoViewIfNeeded();
  console.log('till works');

  // A configured product, added to an order.
  const cfg = await page.evaluate(async () => {
    const list = await fetch('/api/r/configurators').then((r) => r.json());
    const order = await fetch('/api/r/sales_orders', { method: 'POST', headers: { 'content-type': 'application/json', 'x-requested-with': 'keelson' }, body: JSON.stringify({ party_id: (await fetch('/api/r/customers?limit=1').then((r) => r.json())).rows[0].id }) }).then((r) => r.json());
    const name = await fetch('/api/r/sales_orders/' + order.id).then((r) => r.json());
    return { id: list.rows[0].id, order: order.id, number: name.number };
  });
  await page.goto(BASE + `/#/configure/${cfg.id}`);
  await page.waitForSelector('select[aria-label="Finish"]');
  const priceBefore = await page.locator('.big-figure').innerText();
  await page.selectOption('select[aria-label="Doors"]', { label: await page.locator('select[aria-label="Doors"] option').nth(1).innerText() });
  assert.notEqual(await page.locator('.big-figure').innerText(), priceBefore, 'the price follows the choice');
  console.log('configurator opens');

  // An action that asks you to choose a record from a list, in its dialog.
  const openRfq = await page.evaluate(async () => {
    const send = (u, b) => fetch(u, { method: 'POST', headers: { 'content-type': 'application/json', 'x-requested-with': 'keelson' }, body: JSON.stringify(b) }).then((r) => r.json());
    const item = (await fetch('/api/r/items?limit=1').then((r) => r.json())).rows[0].id;
    return (await send('/api/r/rfqs', { description: 'Picker in a dialog', lines: [{ item_id: item, qty: '1' }] })).id;
  });
  await page.goto(BASE + `/#/r/rfqs/${openRfq}`);
  await page.locator('.bar-actions button', { hasText: 'Ask a vendor' }).click();
  await pick(page, page.locator('dialog[open] .field', { hasText: 'Vendor' }), 'V-OAK');
  await page.locator('dialog[open] button.primary').click();
  await page.waitForFunction(() => /#\/r\/vendor_quotes\//.test(location.hash));
  console.log('choosing from a list in a dialog works');

  // Ticking areas off tidies the menu, but screens still needed stay, and it can all come back.
  await page.goto(BASE + '/#/settings');
  await page.waitForSelector('text=Areas in the menu');
  const navText = async () => page.locator('nav.nav').innerText();
  assert.match(await navText(), /Payables/);
  // Two quick ticks both count, and the page stays where it is.
  await page.locator('#area-ap').scrollIntoViewIfNeeded();
  const whereAmI = () => page.evaluate(() => { const m = document.querySelector('.main'); return Math.round(document.scrollingElement.scrollTop + (m ? m.scrollTop : 0)); });
  const scrolledTo = await whereAmI();
  assert.ok(scrolledTo > 100, 'Settings is long enough to be scrolled');
  await page.evaluate(() => { document.querySelector('#area-ap').click(); document.querySelector('#area-payroll').click(); });
  await page.waitForFunction(() => !/Payroll/.test(document.querySelector('nav.nav').innerText));
  await page.waitForTimeout(300);
  assert.ok(!(await page.locator('#area-ap').isChecked()) && !(await page.locator('#area-payroll').isChecked()), 'both stayed unticked');
  assert.ok(Math.abs((await whereAmI()) - scrolledTo) < 5, 'saving does not send the page back to the top');
  const tidy = await page.evaluate(async () => {
    const out = [];
    for (const row of document.querySelectorAll('nav.nav .nav-area')) { row.click(); out.push(...[...document.querySelectorAll('.area-panel .area-tile')].map((a) => a.textContent)); }
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    return out;
  });
  assert.ok(tidy.includes('Vendors'), 'purchasing still needs vendors');
  assert.ok(!tidy.includes('Vendor payments'), 'but not vendor payments');
  assert.ok(!tidy.includes('Payslips'), 'nor payroll reports');
  await page.goto(BASE + '/#/r/vendors');
  await page.waitForSelector('table tbody tr');
  await page.goto(BASE + '/#/settings');
  await page.waitForSelector('#area-ap');
  // On a slow connection the second tick lands while the page is still refreshing from the first. A refresh
  // that started before a save must not be taken as the result of that save.
  await page.route('**/api/meta', async (route) => { const held = await route.fetch(); await new Promise((ok) => setTimeout(ok, 500)); await route.fulfill({ response: held }); });
  await page.evaluate(() => document.querySelector('#area-ap').click());
  await page.waitForTimeout(150);
  await page.evaluate(() => document.querySelector('#area-payroll').click());
  await page.waitForFunction(() => /Payroll/.test(document.querySelector('nav.nav').innerText), null, { timeout: 8000 });
  await page.unroute('**/api/meta');
  console.log('areas tidy the menu');

  // The home screen: move a panel, add a saved report, and find it the same after a reload.
  await page.goto(BASE + '/#/');
  await page.waitForSelector('.tiles');
  await page.getByRole('button', { name: 'Arrange' }).click();
  await page.waitForSelector('.arrange-row');
  await page.getByRole('button', { name: 'Move Revenue and expenses up' }).click();
  await page.selectOption('select[aria-label="Add a panel"]', { label: 'Sales by month' });
  await page.getByRole('button', { name: 'Save' }).click();
  await page.waitForSelector('.tiles');
  await page.waitForSelector('.content >> text=Sales by month');
  await page.reload();
  await page.waitForSelector('.content >> text=Sales by month');
  const firstPanel = await page.evaluate(() => { const c = document.querySelector('.content'); return c.firstElementChild.classList.contains('tiles'); });
  assert.strictEqual(firstPanel, false, 'the chart moved above the figures');
  console.log('home screen arranged');

  // A scanner types and presses Enter; the box is ready for the next one.
  await page.goto(BASE + '/#/scan');
  await page.waitForSelector('.scan-row input');
  await page.fill('.scan-row input', 'RM-OAK');
  await page.keyboard.press('Enter');
  await page.waitForSelector('text=RM-OAK Oak board');
  assert.strictEqual(await page.locator('.scan-row input').inputValue(), '');
  assert.ok(await page.evaluate(() => document.activeElement.matches('.scan-row input')), 'focus stays for the next scan');
  assert.ok(!(await page.locator('.content').innerText()).includes('null'), 'nothing prints the word null');
  console.log('scanning works');

  // Installable: the manifest loads, its icons exist, and the worker takes charge without touching company data.
  const pwa = await page.evaluate(async () => {
    const m = await fetch('manifest.webmanifest').then((r) => r.json());
    const icons = await Promise.all(m.icons.map((i) => fetch(i.src).then((r) => r.ok)));
    const reg = await navigator.serviceWorker.ready;
    return { name: m.name, icons, active: !!reg.active };
  });
  assert.strictEqual(pwa.name, 'Keelson');
  assert.ok(pwa.icons.every(Boolean), 'all icons load');
  assert.ok(pwa.active, 'the worker runs');
  console.log('installable');

  // No signal on the warehouse floor: scans wait on the device, and arrive once, when it returns.
  const counted = await page.evaluate(async () => {
    const wh = (await fetch('/api/r/warehouses?limit=1').then((r) => r.json())).rows[0].id;
    const made = await fetch('/api/r/stock_counts', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ warehouse_id: wh }) }).then((r) => r.json());
    await fetch(`/api/r/stock_counts/${made.id}/actions/start`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' });
    return made.id;
  });
  await page.reload();
  await page.waitForSelector(`.scan-row select option[value="${counted}"]`, { state: 'attached' });
  await page.selectOption('.scan-row select', counted);
  await page.context().setOffline(true);
  for (let i = 0; i < 2; i++) {
    await page.fill('.scan-row input', 'RM-OAK');
    await page.keyboard.press('Enter');
  }
  await page.waitForSelector('text=2 scans waiting to send');
  await page.context().setOffline(false);
  await page.waitForFunction(() => !document.querySelector('.scan-waiting').textContent);
  const countLine = await page.evaluate(async (id) => (await fetch(`/api/r/stock_counts/${id}`).then((r) => r.json())).lines.find((l) => l.counted != null), counted);
  assert.strictEqual(Number(countLine.counted), 2, 'both scans arrived, once each');
  console.log('offline scanning works');

  // A company draws its own flow, and records then show where they are.
  const flowId = await page.evaluate(async () => {
    const post = (p, b) => fetch(p, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(b) }).then((r) => r.json());
    const flow = await post('/api/r/workflows', { name: 'Lead review', resource: 'leads', lines: [{ name: 'New' }, { name: 'Checked' }, { name: 'Done' }] });
    const row = await fetch(`/api/r/workflows/${flow.id}`).then((r) => r.json());
    const [a, b, c] = row.lines;
    await post('/api/r/workflow_transitions', { workflow_id: flow.id, from_state: a.id, to_state: b.id, label: 'Check it' });
    await post('/api/r/workflow_transitions', { workflow_id: flow.id, from_state: b.id, to_state: c.id, label: 'Finish' });
    await post('/api/r/workflow_transitions', { workflow_id: flow.id, from_state: b.id, to_state: a.id, label: 'Send back' });
    return flow.id;
  });
  await page.goto(BASE + `/#/r/workflows/${flowId}`);
  await page.waitForSelector('svg.flow text.flow-name');
  assert.strictEqual(await page.locator('svg.flow text.flow-name').count(), 3, 'the stages are drawn');
  assert.strictEqual(await page.locator('svg.flow path.flow-line').count(), 3, 'the moves are drawn');
  // Drag a stage somewhere else, and find it there after a reload.
  const node = page.locator('.flow-node[data-stage="Done"] rect');
  await node.scrollIntoViewIfNeeded();
  const nodeStart = await node.boundingBox();
  await page.mouse.move(nodeStart.x + 40, nodeStart.y + 20);
  await page.mouse.down();
  await page.mouse.move(nodeStart.x + 40, nodeStart.y + 120, { steps: 5 });
  await page.mouse.up();
  await page.waitForTimeout(300);
  await page.reload();
  await page.waitForSelector('.flow-node[data-stage="Done"]');
  const moved = await page.locator('.flow-node[data-stage="Done"] rect').boundingBox();
  assert.ok(moved.y - nodeStart.y > 40 || moved.y > nodeStart.y, `stayed where it was put: ${nodeStart.y} to ${moved.y}`);
  // Draw a move by dragging from one stage's dot to another stage.
  const dot = await page.locator('.flow-node[data-stage="New"] circle').boundingBox();
  const goal = await page.locator('.flow-node[data-stage="Done"] rect').boundingBox();
  await page.mouse.move(dot.x + dot.width / 2, dot.y + dot.height / 2);
  await page.mouse.down();
  await page.mouse.move(goal.x + goal.width / 2, goal.y + goal.height / 2, { steps: 8 });
  await page.mouse.up();
  await page.waitForSelector('dialog[open]');
  await page.locator('dialog[open] input').fill('Skip ahead');
  await page.locator('dialog[open] button[type=submit]').click();
  await page.waitForSelector('.flow-label:text("Skip ahead")');
  assert.strictEqual(await page.locator('svg.flow path.flow-line').count(), 4, 'the drawn move exists');
  // Click a move to take it away again.
  await page.locator('.flow-label:text("Skip ahead")').click();
  await page.waitForSelector('dialog[open]');
  await page.locator('dialog[open] button[type=submit]').click();
  await page.waitForFunction(() => document.querySelectorAll('svg.flow path.flow-line').length === 3);
  const leadId = await page.evaluate(async () => (await fetch('/api/r/leads?limit=1').then((r) => r.json())).rows[0].id);
  // Changing page while the session is still loading must still draw everything. This raced once, so the gap is forced open.
  await page.route('**/api/meta', async (route) => { await new Promise((r) => setTimeout(r, 800)); await route.continue(); });
  const metaAsked = page.waitForRequest('**/api/meta');
  await page.reload({ waitUntil: 'commit' });
  await metaAsked;
  await page.evaluate((id) => { location.hash = `#/r/leads/${id}`; }, leadId);
  await page.waitForSelector('.stages li.on');
  await page.unroute('**/api/meta');
  assert.strictEqual(await page.locator('.stages li.on').innerText(), 'New');
  await page.getByRole('button', { name: 'Check it' }).click();
  await page.waitForFunction(() => document.querySelector('.stages li.on').textContent === 'Checked');
  await page.evaluate((id) => fetch(`/api/r/workflows/${id}`, { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ active: false }) }), flowId);
  console.log('workflow works');

  // Duplicate is a message-free redirect; a held approval shows its message and leaves the screen in place.
  await page.goto(BASE + '/#/r/expense_claims');
  await page.waitForSelector('tbody tr.link');
  await page.locator('tbody tr.link').first().click();
  await page.waitForSelector('table.lines');

  // A payroll run through the screens.
  await page.goto(BASE + '/#/r/pay_runs');
  await page.waitForSelector('tbody tr.link');
  await page.locator('tbody tr.link').first().click();
  await page.waitForSelector('table.lines');
  assert.match(await page.locator('table.lines').innerText(), /Employee/);
  console.log('pay run opened');

  // Help beside a page, in the same place as on every page, and the page of every guide.
  await page.goto(BASE + '/#/r/cash_txns');
  await page.waitForSelector('.bar-title .help-btn');
  await page.locator('.bar-title .help-btn').click();
  await page.waitForSelector('dialog.help-drawer[open]');
  assert.match(await page.locator('dialog.help-drawer h2').innerText(), /Bank accounts/);
  assert.ok(await page.locator('dialog.help-drawer .help-pages a[href="#/r/bank_rules"]').count(), 'the guide links its pages');
  await page.keyboard.press('Escape');
  await page.waitForSelector('dialog.help-drawer', { state: 'detached' });
  await page.goto(BASE + '/#/help');
  await page.fill('.help-search input', 'budget financial year');
  await page.waitForTimeout(200);
  assert.ok(await page.locator('.help-card', { hasText: 'Budgets' }).count(), 'search finds the budgets guide');
  await page.locator('.help-card', { hasText: 'Budgets' }).first().click();
  await page.waitForSelector('.help-read');
  console.log('help works');

  // An email template written with formatting: bold carries into a variable, lists come out as lists, and the preview shows the email.
  await page.goto(BASE + '/#/r/email_templates/new');
  await page.waitForSelector('.rich-text[contenteditable="true"]');
  await page.fill('input[aria-label="Name"]', 'Smoke invoice ' + Date.now());
  await page.selectOption('select[aria-label="For"]', 'ar_invoices');
  await page.fill('input[aria-label="Subject"]', 'Your bill {{number}}');
  await page.waitForSelector('.var-buttons button[aria-label="Add total"]');
  await page.locator('.rich-text[contenteditable]').click();
  await page.keyboard.type('Please pay ');
  await page.locator('.rt-btn[aria-label="Bold"]').click();
  await page.locator('.var-buttons button[aria-label="Add total"]').first().click();
  await page.locator('.rt-btn[aria-label="Bold"]').click();
  await page.keyboard.type('.');
  await page.keyboard.press('Enter');
  await page.locator('.rt-btn[aria-label="Bulleted list"]').click();
  await page.keyboard.type('By bank transfer');
  // Firefox holds the space before the bold word as a non-breaking one while editing; it is saved as a plain space.
  const written = (await page.locator('.rich-text[contenteditable]').innerHTML()).replace('pay&nbsp;<b>', 'pay <b>');
  assert.ok(written.startsWith('<p>Please pay <b>{{total}}</b>.</p><ul><li>By bank transfer</li></ul>'), written);
  await page.locator('.bar-actions button', { hasText: 'Create' }).click();
  await page.waitForURL(/email_templates\/[0-9a-f-]{36}/);
  const savedBody = await page.evaluate((id) => fetch('/api/r/email_templates/' + id).then((r) => r.json()).then((x) => x.body), page.url().split('/').pop());
  assert.ok(savedBody.includes('Please pay <b>{{total}}</b>'), `saved with a plain space in every browser: ${savedBody}`);
  await page.locator('button', { hasText: 'Preview with the latest record' }).click();
  await page.frameLocator('iframe.mail-page').locator('li').waitFor();
  assert.ok(/Please pay \d/.test(await page.frameLocator('iframe.mail-page').locator('body').innerText()), 'the preview fills in the record');
  // The HTML itself can be changed, and what an email can't carry is taken out when saved.
  await page.locator('.rt-html').click();
  const source = page.locator('textarea.rich-source');
  await source.press('Control+End');
  await source.type('<p style="color:#c4281c">Late fees apply</p><script>alert(1)</script>');
  await page.locator('.bar-actions button', { hasText: 'Save' }).click();
  await page.waitForFunction(() => { const t = document.querySelector('textarea.rich-source'); return t && !t.hidden && t.value.includes('Late fees') && !t.value.includes('<script'); });
  assert.ok((await page.locator('textarea.rich-source').inputValue()).includes('<p style="color:#c4281c">Late fees apply</p>'), 'styles that set how it looks are kept');
  await page.locator('.rt-html').click();
  assert.ok(await page.locator('.bar-actions button', { hasText: 'Save' }).isDisabled(), 'switching views alone changes nothing');
  console.log('email templates format');

  // The customer portal, in its own browser session.
  const portalLink = await page.evaluate(async () => {
    const customers = await fetch('/api/r/customers?limit=1').then((r) => r.json());
    const r = await fetch('/api/admin/portal-invite', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ customer_id: customers.rows[0].id, email: 'buyer' + Date.now() + '@customer.example' }) });
    return (await r.json()).path;
  });
  const portalCtx = await browser.newContext({ viewport: { width: 1200, height: 800 } });
  const portal = await portalCtx.newPage();
  portal.on('pageerror', (e) => errors.push('portal page error: ' + e.message));
  await portal.goto(BASE + portalLink);
  await portal.locator('input[type=text]').first().fill('Buyer');
  await portal.locator('input[type=password]').first().fill('correct-horse-battery');
  await portal.click('button[type=submit]');
  await portal.waitForSelector('text=Your balance');
  assert.strictEqual(await portal.locator('.side').count(), 0, 'no staff menu in the portal');
  const invoiceRow = portal.locator('tbody tr.link').first();
  if (await invoiceRow.count()) {
    await invoiceRow.click();
    await portal.waitForSelector('.paper');
    await portal.goBack();
    await portal.waitForSelector('text=Your balance');
  }
  await portal.getByLabel('What is this about?').fill('The door hinge is stiff');
  await portal.getByRole('button', { name: 'Send', exact: true }).click();
  await portal.waitForSelector('text=The door hinge is stiff');
  await portalCtx.close();
  console.log('portal works');

  // Phone layout.
  await page.setViewportSize({ width: 390, height: 780 });
  await page.goto(BASE + '/#/');
  await page.waitForSelector('.tiles');
  const overflow = await page.evaluate(() => document.querySelector('.main').scrollWidth > window.innerWidth + 1);
  assert.ok(!overflow, 'no sideways scrolling on a phone');
  await page.click('.menu-btn');
  await page.waitForTimeout(250);
  assert.ok((await page.locator('#side').boundingBox()).x >= 0, 'menu opens');

  assert.deepStrictEqual(errors, [], 'no script errors');
  console.log('UI SMOKE PASSED');
  await browser.close();
})().catch((e) => { console.error(e); process.exit(1); });
