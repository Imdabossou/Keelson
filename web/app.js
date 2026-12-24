// Keelson web client. Screens are drawn from the server's definitions, with no build step.
// All text reaches the page through textContent, so records can never inject markup.

const $app = document.getElementById('app');
const state = { me: null, meta: null, dirty: false, picker: null };

// ---------- helpers
// A button does one thing at a time: pressed again while it is still working, it does nothing, so a double click can't
// make two of anything.
function once(fn) {
  let busy = false;
  const free = () => { busy = false; };
  return function (...a) {
    if (busy) return undefined;
    const out = fn.apply(this, a);
    if (out && typeof out.then === 'function') { busy = true; out.then(free, free); }
    return out;
  };
}
function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === false || v == null) continue;
    if (k.startsWith('on')) el.addEventListener(k.slice(2), k === 'onclick' && tag === 'button' ? once(v) : v);
    else if (k === 'class') el.className = v;
    else if (k === 'value') el.value = v;
    else if (k === 'checked' || k === 'disabled' || k === 'selected' || k === 'open' || k === 'hidden' || k === 'required') el[k] = !!v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const kid of kids.flat(Infinity)) {
    if (kid == null || kid === false) continue;
    el.append(kid.nodeType ? kid : document.createTextNode(String(kid)));
  }
  return el;
}

class ApiError extends Error { constructor(msg, status) { super(msg); this.status = status; } }

// Waits for the server. A connection can go before it answers or part way through the answer, and both are said the same.
async function reached(answer) {
  try { return await answer; } catch { throw new ApiError('Could not reach the server. Check your connection and try again.', 0); }
}

async function api(method, path, body, raw) {
  const opts = { method, headers: {}, credentials: 'same-origin' };
  // Says which company this tab is showing, so nothing lands in another one switched to elsewhere.
  if (state.shownCompany && !path.startsWith('/auth/') && path !== '/me') opts.headers['X-Company'] = state.shownCompany;
  if (raw instanceof Blob) { opts.body = raw; opts.headers['Content-Type'] = raw.type || 'application/octet-stream'; }
  else if (raw !== undefined) { opts.body = raw; opts.headers['Content-Type'] = 'text/csv'; }
  else if (body !== undefined) { opts.body = JSON.stringify(body); opts.headers['Content-Type'] = 'application/json'; }
  const res = await reached(fetch('/api' + path, opts));
  const text = await reached(res.text());
  let data = null;
  try { data = text ? JSON.parse(text) : null; } catch { data = text; }
  if (!res.ok) {
    if (res.status === 401 && !path.startsWith('/auth/') && path !== '/me') { state.me = null; go('#/login'); }
    const why = (data && data.error) || 'The server could not do that.';
    if (res.status === 409 && why.startsWith('This tab was showing')) {
      state.shownCompany = null;
      await loadSession();
      await render();
      setMsg(why, 'error');
    }
    throw new ApiError(why, res.status);
  }
  return data;
}

const go = (hash) => { state.dirty = false; if (location.hash === hash) render(); else location.hash = hash; };
const qs = (o) => { const p = new URLSearchParams(); for (const [k, v] of Object.entries(o)) if (v !== '' && v != null) p.set(k, v); const s = p.toString(); return s ? '?' + s : ''; };
const num = (v) => (v == null || v === '' ? null : Number(v));
const moneyFmts = {};
const moneyFmt = (dp) => (moneyFmts[dp] ??= new Intl.NumberFormat(undefined, { minimumFractionDigits: dp, maximumFractionDigits: dp }));
// Decimal places by currency: none for yen, three for dinars.
const dpOf = (cur) => (state.meta && state.meta.currencies && cur in state.meta.currencies ? state.meta.currencies[cur] : (state.me && state.me.tenant ? state.me.tenant.base_decimals : 2));
const qtyFmt = new Intl.NumberFormat(undefined, { maximumFractionDigits: 4 });
const money = (v, cur) => (num(v) == null ? '' : moneyFmt(dpOf(cur)).format(num(v)));
const qty = (v) => (num(v) == null ? '' : qtyFmt.format(num(v)));
const dateFmt = new Intl.DateTimeFormat(undefined, { day: 'numeric', month: 'short', year: 'numeric', timeZone: 'UTC' });
const fmtDate = (v) => { if (!v) return ''; const d = new Date(String(v).slice(0, 10) + 'T00:00:00Z'); return isNaN(d) ? v : dateFmt.format(d); };
const fmtDateTime = (v) => { if (!v) return ''; const d = new Date(v); return isNaN(d) ? v : d.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' }); };
const nice = (s) => (s == null ? '' : String(s).replace(/_/g, ' ').replace(/^./, (c) => c.toUpperCase()));
const today = () => { const d = new Date(); return new Date(d - d.getTimezoneOffset() * 60000).toISOString().slice(0, 10); };
const res = (n) => state.meta.resources.find((r) => r.name === n);
const NUMERIC = new Set(['money', 'qty', 'decimal', 'int']);
// A company's own fields on a screen, shaped like built-in ones, reading and writing rec.custom.
const customFields = (r) => (state.meta.custom_fields || []).filter((c) => c.resource === r.name).map((c) => ({
  name: c.name, label: c.label, required: c.required && !c.readonly, readonly: !!c.readonly, list: c.show_in_list, custom: true,
  kind: { number: 'decimal', bool: 'bool', date: 'date', enum: 'enum' }[c.kind] || 'text',
  options: (c.options || '').split(',').map((x) => x.trim()).filter(Boolean),
}));

function can(perm) {
  if (state.meta && state.meta.read_only && !perm.endsWith('.read')) return false;
  const perms = (state.me && state.me.perms) || [];
  const mod = perm.split('.')[0];
  return perms.includes('*') || perms.includes(perm) || perms.includes(mod + '.*');
}

// The same rule as the server: a right set for a screen beats the module's, and can only narrow administration and the portal.
function screenRight(kind, name) {
  const prefix = `${kind}:${name}=`;
  const found = ((state.me && state.me.perms) || []).find((p) => p.startsWith(prefix));
  return found ? found.slice(prefix.length) : null;
}
function canRes(r, op) {
  if (state.meta && state.meta.read_only && op !== 'read') return false;
  const module = can(`${r.module}.${op}`);
  const widen = r.module !== 'admin' && !state.me.portal;
  const right = screenRight('screen', r.name);
  if (right === 'none') return false;
  if (right === 'view') return op === 'read' && (module || widen);
  if (right === 'edit') return (op === 'read' || op === 'write') && (module || widen);
  if (right === 'full') return module || widen;
  return module;
}
// An action is only offered when it could work on this record, so nobody is left trying buttons to find out.
function actionFits(a, rec) {
  const f = (state.meta && state.meta.features) || {};
  const n = (k) => Number(rec[k] || 0);
  switch (a.name) {
    case 'apply_credit': case 'refund': return rec.doc_type === 'credit';
    case 'send_to_printer': return !!f.printers;
    case 'send_email': return f.email !== false;
    case 'submit': return !!state.meta.timesheet_approval;
    case 'release': return !(state.meta.timesheet_approval && 'billable' in rec);
    case 'deduct_cis': return rec.doc_type === 'invoice' && n('open_balance') > 0;
    case 'release_retention': return n('retained') > 0;
    case 'write_off': return n('open_balance') > 0;
    case 'undo': return 'unapplied' in rec ? n('unapplied') !== n('amount') : n('open_balance') !== n('total');
    case 'void': return !('open_balance' in rec) || n('open_balance') === n('total');
    case 'bill_subcontract': return n('subcontract_cost') > 0;
    case 'email': return f.email !== false;
    case 'pay_link': return f.card_payments !== false && rec.doc_type !== 'credit' && n('open_balance') > 0;
    default: return true;
  }
}

function canAct(r, a) {
  if (state.meta && state.meta.read_only) return false;
  const right = screenRight('screen', r.name);
  if (right === 'none' || right === 'view' || right === 'edit') return false;
  if (right === 'full' && r.module !== 'admin' && !state.me.portal) return true;
  return can(a.perm);
}

function defaultValue(f) {
  if (f.name === 'warehouse_id' && state.meta && state.meta.only_warehouse) return state.meta.only_warehouse;
  if (f.default === 'today') return today();
  // A quote is usually good for thirty days.
  if (f.default === 'in_30_days') { const d = new Date(); d.setDate(d.getDate() + 30); return new Date(d - d.getTimezoneOffset() * 60000).toISOString().slice(0, 10); }
  if (f.default === 'company_tax') return (state.meta && state.meta.default_tax_code) || '';
  if (f.default === 'base') return (state.me && state.me.tenant && state.me.tenant.base_currency) || '';
  // A budget's year is named by the year the financial year starts in.
  if (f.default === 'fy_now') {
    const now = new Date();
    const m = (state.meta && state.meta.year_start_month) || 1;
    return String(now.getMonth() + 1 >= m ? now.getFullYear() : now.getFullYear() - 1);
  }
  if (f.default === 'year_start') {
    const now = new Date();
    const m = (state.meta && state.meta.year_start_month) || 1;
    const y = now.getMonth() + 1 >= m ? now.getFullYear() : now.getFullYear() - 1;
    return `${y}-${String(m).padStart(2, '0')}-01`;
  }
  // The UK tax year starts on 6 April, and tax month one runs to 5 May.
  if (f.default === 'tax_year_now' || f.default === 'tax_year_last' || f.default === 'tax_month_now' || f.default === 'tax_quarter_end') {
    const now = new Date();
    const [mo, day] = [now.getMonth() + 1, now.getDate()];
    const started = mo > 4 || (mo === 4 && day >= 6);
    if (f.default === 'tax_year_now') return `${started ? now.getFullYear() : now.getFullYear() - 1}-04-06`;
    // A P60 is for the year that has ended.
    if (f.default === 'tax_year_last') return `${started ? now.getFullYear() - 1 : now.getFullYear() - 2}-04-06`;
    // Income Tax quarters end on 5 July, 5 October, 5 January and 5 April: the latest one that has ended.
    if (f.default === 'tax_quarter_end') {
      const ends = [[now.getFullYear(), 0, 5], [now.getFullYear(), 3, 5], [now.getFullYear(), 6, 5], [now.getFullYear(), 9, 5], [now.getFullYear() - 1, 9, 5]]
        .map(([y, mi, d]) => new Date(y, mi, d)).filter((x) => x <= now).sort((x, y) => y - x);
      const e = ends[0];
      return `${e.getFullYear()}-${String(e.getMonth() + 1).padStart(2, '0')}-05`;
    }
    const inMonth = day >= 6 ? mo : mo - 1;
    return String(((inMonth - 4 + 12) % 12) + 1);
  }
  if (f.default === 'this_year') return String(new Date().getFullYear());
  if (f.default === 'true') return true;
  if (f.default === 'false') return false;
  return f.default ?? (f.kind === 'bool' ? false : '');
}

function displayCell(f, row) {
  const v = row[f.name];
  if (f.kind === 'ref') return row[f.name + '__label'] ?? (v == null ? '' : String(v));
  if (f.kind === 'money') return money(v, ['subtotal', 'tax_total', 'total', 'open_balance'].includes(f.name) ? row.currency : undefined);
  if (f.kind === 'qty' || f.kind === 'decimal') return qty(v);
  if (f.kind === 'date') return fmtDate(v);
  if (f.kind === 'datetime' || f.kind === 'datetime_edit') return fmtDateTime(v);
  if (f.kind === 'bool') return v ? 'Yes' : 'No';
  if (f.kind === 'enum') return nice(v);
  if (f.kind === 'tags') return (v || []).join(', ');
  return v == null ? '' : String(v);
}

// A status is always an icon and a word, in every theme, so colour is never the only sign.
const STATUS_ICONS = {
  check: [['M5 12.5l4.5 4.5L19 7']],
  open: [['M12 5a7 7 0 1 0 0 14a7 7 0 1 0 0-14']],
  half: [['M12 5a7 7 0 1 0 0 14a7 7 0 1 0 0-14'], ['M12 5a7 7 0 0 1 0 14z', { fill: 'currentColor', stroke: 'none' }]],
  wait: [['M12 5a7 7 0 1 0 0 14a7 7 0 1 0 0-14'], ['M12 8.5V12l2.5 1.5']],
  alert: [['M12 4.5l8.5 15h-17z'], ['M12 10v4.5'], ['M12 17v.5']],
  stop: [['M6.5 6.5l11 11'], ['M17.5 6.5l-11 11']],
  dash: [['M6 12h12']],
};
const STATUS_LOOK = {};
for (const [tone, shape, words] of [
  ['good', 'check', 'verified paid used posted completed complete won matched approved done sent printed accepted resolved converted received filed billed invoiced credited ok final picked'],
  ['info', 'open', 'open released active in_transit counting submitted ordered quoted answered qualified contacted scheduled planned proposal negotiation prospect new invited imported'],
  ['warn', 'half', 'part_paid part_used'],
  ['warn', 'wait', 'on_hold waiting pending queued requested unmatched accrued'],
  ['bad', 'alert', 'overdue failed refused rejected declined lost'],
  ['', 'stop', 'void cancelled reversed superseded disposed'],
  ['', 'dash', 'draft closed ended fully_depreciated'],
]) words.split(' ').forEach((w) => { STATUS_LOOK[w] = { tone, shape }; });

function statusTag(v) {
  if (!v) return null;
  const look = STATUS_LOOK[v] || { tone: '', shape: 'dash' };
  return h('span', { class: `tag ${look.tone}`.trim() },
    svg('0 0 24 24', STATUS_ICONS[look.shape], { class: 'tag-icon', 'aria-hidden': 'true', 'stroke-width': '2.4', 'stroke-linecap': 'round', 'stroke-linejoin': 'round' }), nice(v));
}

// Invoices and bills are "released" for as long as they are on the books. What people need to know is how far
// they have been settled, worked out here from the balance and the due date. Null for anything not yet released.
const SETTLED = new Set(['ar_invoices', 'ap_bills']);
const daysSince = (date) => Math.floor((new Date(today() + 'T00:00:00Z') - new Date(String(date).slice(0, 10) + 'T00:00:00Z')) / 86400000);
function settlement(r, row) {
  if (!SETTLED.has(r.name) || row.status !== 'released' || row.open_balance == null) return null;
  // Money held back until the work is signed off isn't due yet, and hasn't been paid either.
  const total = Number(row.total) - Number(row.retained || 0), open = Number(row.open_balance);
  if (!(total > 0)) return null;
  const credit = row.doc_type === 'credit';
  const late = !credit && row.due_date && open > 0 ? Math.max(0, daysSince(row.due_date)) : 0;
  const part = open > 0 && open < total;
  const word = open <= 0 ? (credit ? 'used' : 'paid') : late > 0 ? 'overdue' : part ? (credit ? 'part_used' : 'part_paid') : 'open';
  return { word, late, part, credit, open, total, share: Math.max(0, Math.min(1, (total - open) / total)) };
}
const meter = (share, extra = '') => {
  const fill = h('span', {});
  fill.style.width = `${(share * 100).toFixed(1)}%`;
  return h('span', { class: `meter ${extra}`.trim(), role: 'img', 'aria-label': `${Math.round(share * 100)}% settled` }, fill);
};
const lateWords = (n) => `${n} day${n === 1 ? '' : 's'} late`;

// Somewhere a reference can take you: a screen that exists and this person may open.
const refScreen = (f) => {
  if (!f.target || f.target === 'currencies' || !state.meta) return null;
  const to = (state.meta.resources || []).find((x) => x.name === f.target);
  return to && canRes(to, 'read') ? to : null;
};

// One cell of a list. The same information in every theme; only the colours change.
function listCell(r, f, row, first) {
  const source = f.custom ? (row.custom || {}) : row;
  const s = settlement(r, row);
  if (f.name === 'status' || f.name === 'stage') return statusTag(s ? s.word : row[f.name]);
  const text = displayCell(f, source);
  const stay = (e) => e.stopPropagation();
  if (first && text !== '') return h('a', { class: 'rec-link', href: `#/r/${r.name}/${row.id}`, tabindex: -1, onclick: stay }, text);
  if (f.kind === 'ref' && source[f.name] && !f.custom && refScreen(f)) return h('a', { class: 'rec-linkq', href: `#/r/${f.target}/${source[f.name]}`, onclick: stay, onkeydown: stay }, text);
  if (s && f.name === 'due_date') {
    if (s.word === 'paid' || s.word === 'used') return h('span', { class: 'quiet' }, text);
    if (s.late > 0) return h('span', {}, text, h('span', { class: 'late-flag' }, lateWords(s.late)));
  }
  if (s && f.name === 'open_balance') {
    if (s.open <= 0) return h('span', { class: 'quiet' }, text);
    if (s.part) return h('span', {}, meter(s.share, 'cell-meter'), text);
  }
  return text;
}

// The aged report's own totals, so this and the report always agree.
function owedPanel(r, d) {
  const parts = [['current', 'Not due yet'], ['d30', '1 to 30 days late'], ['d60', '31 to 60 days late'], ['d90', '61 to 90 days late'], ['over90', 'Over 90 days late']]
    .map(([key, label], i) => ({ label, i, value: Number(d[key]) })).filter((p) => p.value !== 0);
  const bar = h('div', { class: 'owed-bar', role: 'img', 'aria-label': parts.map((p) => `${p.label}: ${money(p.value)}`).join(', ') },
    parts.filter((p) => p.value > 0).map((p) => { const seg = h('span', { class: `age-${p.i}`, title: `${p.label}: ${money(p.value)}` }); seg.style.flexGrow = String(p.value); return seg; }));
  const hasReport = (state.meta.reports || []).some((x) => x.name === d.report);
  return h('div', { class: 'panel owed' },
    h('div', { class: 'owed-figs' },
      h('div', { class: 'doc-figure' }, h('span', { class: 'muted' }, `${r.name === 'ar_invoices' ? 'Owed to you' : 'You owe'}${state.me.tenant && state.me.tenant.base_currency ? ` ${state.me.tenant.base_currency}` : ''}`), h('strong', {}, money(d.total))),
      h('div', { class: 'doc-figure' }, h('span', { class: 'muted' }, 'Of which late'), h('strong', { class: Number(d.late) > 0 ? 'late' : '' }, money(d.late))),
      hasReport ? h('a', { class: 'rec-linkq owed-report', href: `#/report/${d.report}` }, 'Open the aged report') : null),
    bar,
    h('div', { class: 'owed-legend' }, parts.map((p) => h('span', {}, h('span', { class: `owed-swatch age-${p.i}` }), p.label, h('b', {}, money(p.value))))));
}

// Where a document has got to, from what is actually on file.
const STEP_ENDS = new Set(['cancelled', 'void', 'rejected', 'lost', 'declined', 'refused', 'reversed', 'superseded', 'failed']);
function docSteps(r, rec, groups) {
  const steps = [];
  if (SETTLED.has(r.name)) {
    if (rec.doc_type === 'credit' || rec.status === 'void') return null;
    const has = (res) => groups.some((g) => g.res === res);
    const s = settlement(r, rec);
    if (has(r.name === 'ar_invoices' ? 'sales_orders' : 'purchase_orders')) steps.push({ label: 'Ordered', state: 'done' });
    if (r.name === 'ar_invoices' && has('shipments')) steps.push({ label: 'Shipped', state: 'done' });
    const issued = r.name === 'ar_invoices' ? 'Invoiced' : 'Billed';
    if (rec.status === 'draft') {
      steps.push({ label: 'Draft', state: 'now' }, { label: issued, state: 'next' }, { label: 'Paid', state: 'next' });
    } else if (s) {
      const paid = s.word === 'paid';
      if (s.part) {
        steps.push({ label: issued, state: 'done' }, { label: `Part paid, ${Math.floor(s.share * 100)}%`, state: 'now', tone: s.late ? 'bad' : 'warn' });
      } else {
        steps.push({ label: issued, state: paid ? 'done' : 'now', tone: s.late ? 'bad' : 'info' });
      }
      steps.push({ label: 'Paid', state: paid ? 'done' : 'next' });
    } else return null;
  } else {
    const field = r.fields.find((f) => f.name === 'status');
    if (!field || !field.options || STEP_ENDS.has(rec.status)) return null;
    const path = field.options.filter((o) => !STEP_ENDS.has(o));
    const at = path.indexOf(rec.status);
    if (path.length < 3 || at < 0) return null;
    path.forEach((o, i) => steps.push({ label: nice(o), state: i < at || at === path.length - 1 ? 'done' : i === at ? 'now' : 'next' }));
  }
  return h('ol', { class: 'doc-steps', 'aria-label': 'Progress' }, steps.map((x) => {
    const li = h('li', { class: x.state, 'aria-current': x.state === 'now' ? 'step' : null }, h('span', { class: 'dot' }), x.label);
    if (x.tone) li.style.setProperty('--tone', `var(--${x.tone})`);
    return li;
  }));
}

function connectedPanel(groups) {
  const single = (g) => ((state.meta.resources || []).find((x) => x.name === g.res) || {}).singular || g.title;
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Connected')),
    h('div', { class: 'panel-body related-chips' }, groups.flatMap((g) => [
      ...g.rows.map((x) => h('a', { class: 'chip', href: `#/r/${g.res}/${x.id}` }, single(g), h('span', { class: 'chip-label' }, x.label || ''), x.status ? statusTag(x.status) : null)),
      ...(g.total > g.rows.length ? [h('span', { class: 'chip-more' }, `and ${g.total - g.rows.length} more`)] : []),
    ])));
}

function setMsg(text, kind) {
  const m = document.getElementById('msg');
  if (!m) return;
  m.textContent = text || '';
  m.className = 'msg' + (kind ? ' ' + kind : '');
}

// Reports failures in the reserved message strip.
function guard(fn) {
  return async (...a) => {
    try { return await fn(...a); } catch (e) {
      if (!(e instanceof ApiError)) console.error(e);
      setMsg(e.message, 'error');
    }
  };
}

// ---------- reference picker
function closePicker() { if (state.picker) { state.picker.remove(); state.picker = null; } }
document.addEventListener('click', (e) => { if (state.picker && !e.target.closest('.picker') && !e.target.closest('.picker-list')) closePicker(); });
document.addEventListener('scroll', (e) => { if (state.picker && !(e.target.closest && e.target.closest('.picker-list'))) closePicker(); }, true);

function refPicker(f, value, label, onChange, opts = {}) {
  if (opts.disabled && value && label && refScreen(f)) {
    return h('div', { class: 'ref-read' }, h('a', { class: 'rec-linkq', href: `#/r/${f.target}/${value}`, 'aria-label': `${f.label}: ${label}` }, label));
  }
  const input = h('input', { type: 'text', value: label || '', autocomplete: 'off', role: 'combobox', 'aria-label': f.label, disabled: opts.disabled, placeholder: opts.disabled ? '' : 'Search' });
  let current = value || null, currentLabel = label || '', items = [], active = -1, timer = null, mine = null, asked = 0, shownFor = null;
  const show = (rows) => {
    closePicker();
    items = rows; active = rows.length ? 0 : -1;
    const r = input.getBoundingClientRect();
    const list = h('div', { class: 'picker-list', role: 'listbox' });
    list.style.left = r.left + 'px';
    list.style.width = Math.max(r.width, 240) + 'px';
    const below = window.innerHeight - r.bottom > 250 || r.top < 250;
    if (below) list.style.top = r.bottom + 2 + 'px'; else list.style.bottom = window.innerHeight - r.top + 2 + 'px';
    if (!rows.length) list.append(h('div', { class: 'picker-empty' }, 'Nothing matches.'));
    rows.forEach((row, i) => list.append(h('button', { type: 'button', role: 'option', class: i === 0 ? 'on' : '', onmousedown: (e) => { e.preventDefault(); choose(row); } }, row.label)));
    // A dialog sits above everything else on the page, so a list opened from one has to live inside it.
    (input.closest('dialog') || document.body).append(list);
    state.picker = list;
    mine = list;
  };
  // Only the latest answer counts: a slow one for the first letters must not replace the list for the whole word.
  const search = async () => {
    const mineIs = ++asked;
    const typed = input.value;
    try {
      const extra = opts.params ? opts.params() : {};
      const d = await api('GET', `/r/${f.target}/lookup` + qs({ q: typed === currentLabel ? '' : typed, ...extra }));
      if (mineIs !== asked || document.activeElement !== input) return null;
      shownFor = typed;
      show(d.rows);
      return d.rows;
    } catch (e) { setMsg(e.message, 'error'); return null; }
  };
  const choose = (row) => {
    clearTimeout(timer); asked += 1; shownFor = row.label;
    current = row.id; currentLabel = row.label; input.value = row.label; closePicker();
    onChange(row.id, row);
  };
  input.addEventListener('focus', search);
  input.addEventListener('input', () => { clearTimeout(timer); timer = setTimeout(search, 160); });
  input.addEventListener('keydown', (e) => {
    // Enter before the list has caught up with the typing: the list on show is for something else, so ask first, and
    // choose only when there is no doubt which one was meant.
    if (e.key === 'Enter' && input.value.trim() && input.value !== currentLabel && input.value !== shownFor) {
      e.preventDefault();
      clearTimeout(timer);
      const typed = input.value;
      search().then((rows) => { if (rows && rows.length && input.value === typed && (rows.length === 1 || rows[0].exact)) choose(rows[0]); });
      return;
    }
    if (!state.picker) return;
    const buttons = [...state.picker.querySelectorAll('button')];
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      if (!buttons.length) return;
      active = (active + (e.key === 'ArrowDown' ? 1 : -1) + buttons.length) % buttons.length;
      buttons.forEach((b, i) => b.classList.toggle('on', i === active));
      buttons[active].scrollIntoView({ block: 'nearest' });
    } else if (e.key === 'Enter' && active >= 0 && items[active]) { e.preventDefault(); choose(items[active]); }
    else if (e.key === 'Escape') { closePicker(); }
  });
  input.addEventListener('blur', () => {
    setTimeout(() => {
      if (input.value.trim() === '' && current) { current = null; currentLabel = ''; onChange(null, null); }
      else if (input.value !== currentLabel) input.value = currentLabel;
      if (document.activeElement !== input && state.picker === mine) closePicker();
    }, 120);
  });
  return h('div', { class: 'picker' }, input);
}

// ---------- form fields
function fieldInput(f, rec, disabled, onChange, opts = {}) {
  const set = (v) => { rec[f.name] = v; onChange && onChange(f, v); };
  const v = rec[f.name];
  if (f.kind === 'ref') {
    return refPicker(f, v, rec[f.name + '__label'] ?? (f.target === 'currencies' ? v : ''), (id, row) => {
      rec[f.name + '__label'] = row ? row.label : null;
      set(id);
      if (row && f.fill) opts.onFill && opts.onFill(f, row);
    }, { disabled, params: opts.pickerParams });
  }
  if (f.kind === 'bool') return h('input', { type: 'checkbox', id: opts.id, checked: !!v, disabled, onchange: (e) => set(e.target.checked) });
  // A choice of kinds of record, such as what an email template is for, reads as the screens' own names, by area.
  const screens = f.kind === 'enum' && f.name === 'resource' && state.meta ? f.options.map((o) => state.meta.resources.find((x) => x.name === o)) : [];
  if (screens.length && screens.every(Boolean)) {
    const areas = state.meta.modules.filter((m) => screens.some((x) => x.module === m.key));
    return h('select', { disabled, id: opts.id, 'aria-label': f.label, onchange: (e) => set(e.target.value || null) },
      v ? null : h('option', { value: '' }, ''),
      areas.map((m) => h('optgroup', { label: m.title }, screens.filter((x) => x.module === m.key).map((x) => h('option', { value: x.name, selected: x.name === v }, x.title)))));
  }
  if (f.kind === 'enum') {
    return h('select', { disabled, id: opts.id, 'aria-label': f.label, onchange: (e) => set(e.target.value || null) },
      (f.required && v) || f.default ? null : h('option', { value: '' }, ''),
      f.options.map((o) => h('option', { value: o, selected: String(o) === String(v) }, f.name === 'periods_per_year' ? ({ 12: 'Monthly', 52: 'Weekly', 26: 'Every two weeks', 13: 'Every four weeks' })[o] : nice(o))));
  }
  if (f.kind === 'longtext' && opts.rich) return richEditor(f, rec, disabled, set, opts);
  if (f.kind === 'longtext') return h('textarea', { disabled, id: opts.id, 'aria-label': f.label, oninput: (e) => set(e.target.value) }, v ?? '');
  if (f.kind === 'tags') return h('input', { type: 'text', disabled, id: opts.id, value: (v || []).join(', '), placeholder: 'For example: gl.read, sales.*', onchange: (e) => set(e.target.value.split(',').map((s) => s.trim()).filter(Boolean)) });
  // An empty date that can't be changed shows nothing, rather than a pattern to type into.
  if (f.kind === 'date' && disabled && !v) return h('input', { type: 'text', disabled, id: opts.id, 'aria-label': f.label, value: '' });
  if (f.kind === 'date') return h('input', { type: 'date', disabled, id: opts.id, 'aria-label': f.label, value: v ? String(v).slice(0, 10) : '', onchange: (e) => set(e.target.value) });
  if (f.kind === 'datetime') return h('input', { type: 'text', disabled: true, value: fmtDateTime(v) });
  if (f.kind === 'datetime_edit') {
    const local = v ? new Date(new Date(v) - new Date(v).getTimezoneOffset() * 60000).toISOString().slice(0, 16) : '';
    return h('input', { type: 'datetime-local', disabled, id: opts.id, 'aria-label': f.label, value: local, onchange: (e) => set(e.target.value ? new Date(e.target.value).toISOString() : null) });
  }
  if (NUMERIC.has(f.kind)) return h('input', { type: 'text', inputmode: 'decimal', class: 'num', disabled, id: opts.id, 'aria-label': f.label, value: v ?? '', oninput: (e) => set(e.target.value) });
  // A password or key is not left readable on the screen, nor offered to a browser to remember.
  return h('input', { type: f.secret ? 'password' : 'text', autocomplete: f.secret ? 'new-password' : null, disabled, id: opts.id, 'aria-label': f.label, value: v ?? '', oninput: (e) => set(e.target.value) });
}

let uid = 0;
function field(f, rec, disabled, onChange, opts = {}) {
  const id = 'f' + (++uid);
  const wide = f.kind === 'longtext';
  const check = f.kind === 'bool';
  return h('div', { class: 'field' + (wide ? ' wide' : '') + (check ? ' check' : '') },
    h('label', { for: id }, f.label, f.required && !disabled ? h('span', { class: 'req' }, ' *') : null),
    fieldInput(f, rec, disabled, onChange, { ...opts, id }));
}

// ---------- dialogs
function dialog(title, bodyFn, submitLabel, onSubmit) {
  return new Promise((resolve) => {
    const msg = h('div', { class: 'dlg-msg' });
    let working = false;
    const cancel = h('button', { type: 'button', onclick: () => { if (working) return; d.close(); resolve(false); } }, 'Cancel');
    const submit = h('button', { class: 'primary', type: 'submit' }, submitLabel);
    const form = h('form', { method: 'dialog', onsubmit: async (e) => {
      e.preventDefault();
      if (working) return;
      working = true; submit.disabled = true; msg.textContent = '';
      try { const r = onSubmit ? await onSubmit() : true; d.close(); resolve(r === undefined ? true : r); }
      catch (err) { msg.textContent = err.message; submit.disabled = false; }
      finally { working = false; }
    } },
      h('div', { class: 'dlg-head' }, title),
      h('div', { class: 'dlg-body' }, bodyFn()),
      msg,
      h('div', { class: 'dlg-foot' }, cancel, submit));
    const d = h('dialog', {}, form);
    // Escape can't stop what has already been sent, so it waits for the answer.
    d.addEventListener('cancel', (e) => { if (working) e.preventDefault(); });
    d.addEventListener('close', () => { closePicker(); d.remove(); resolve(false); });
    document.body.append(d);
    d.showModal();
  });
}

// HMRC asks for these with every filing, to help it spot fraud. They go with the filing and nowhere else.
function clientDetails() {
  let device = null;
  try {
    device = localStorage.getItem('ks-device');
    if (!device) {
      device = [...crypto.getRandomValues(new Uint8Array(16))].map((b) => b.toString(16).padStart(2, '0')).join('');
      localStorage.setItem('ks-device', device);
    }
  } catch { /* private mode: left out rather than made up */ }
  const off = -new Date().getTimezoneOffset();
  const abs = Math.abs(off);
  const pad = (n) => String(n).padStart(2, '0');
  return {
    device_id: device,
    user_agent: navigator.userAgent,
    do_not_track: String(navigator.doNotTrack === '1'),
    screens: `width=${screen.width}&height=${screen.height}&scaling-factor=${window.devicePixelRatio}&colour-depth=${screen.colorDepth}`,
    window_size: `width=${window.innerWidth}&height=${window.innerHeight}`,
    timezone: `UTC${off < 0 ? '-' : '+'}${pad(Math.floor(abs / 60))}:${pad(abs % 60)}`,
  };
}

function runAction(r, a, id, rec) {
  const vals = {};
  a.params.forEach((p) => { vals[p.name] = defaultValue(p); });
  const needDialog = a.params.length || a.confirm;
  const perform = async () => {
    const path = id ? `/r/${r.name}/${id}/actions/${a.name}` : `/r/${r.name}/actions/${a.name}`;
    return api('POST', path, ['file', 'send_update', 'tax_estimate'].includes(a.name) ? { ...vals, ...clientDetails() } : vals);
  };
  if (!needDialog) return perform();
  const pickerParams = (p) => (['ar_invoices', 'ap_bills'].includes(p.target) ? () => ({ open: 1, party: rec && rec.party_id }) : undefined);
  return dialog(a.label, () => [
    a.confirm ? h('div', {}, a.confirm) : null,
    a.params.map((p) => field(p, vals, false, null, { pickerParams: pickerParams(p) })),
  ], a.label, perform);
}

// ---------- shell
// ---------- drawn marks
const SVG_NS = 'http://www.w3.org/2000/svg';
function svg(viewBox, parts, attrs) {
  const el = document.createElementNS(SVG_NS, 'svg');
  el.setAttribute('viewBox', viewBox);
  el.setAttribute('fill', 'none');
  el.setAttribute('stroke', 'currentColor');
  for (const [k, v] of Object.entries(attrs || {})) el.setAttribute(k, v);
  for (const [d, a] of parts) {
    const p = document.createElementNS(SVG_NS, 'path');
    p.setAttribute('d', d);
    for (const [k, v] of Object.entries(a || {})) p.setAttribute(k, v);
    el.append(p);
  }
  return el;
}

// The word sits in a hull: the keel, with the keelson laid along it, rising into the bow. Drawn, so it looks the same whatever fonts a device has.
function logo() {
  return svg('-3 -26 123.5 40', [
    ['M1.55 -24V0 M12.15 -15L1.55 -5.6 M5.75 -8.9L12.950000000000001 0 M18.55 -7.5H30.75C30.75 -11.4 28.150000000000002 -15 24.55 -15C21.05 -15 18.35 -11.4 18.35 -7.5C18.35 -3.6 21.05 0 24.55 0C27.150000000000002 0 29.15 -1.1 30.05 -3.3 M36.35000000000001 -7.5H48.550000000000004C48.550000000000004 -11.4 45.95000000000001 -15 42.35000000000001 -15C38.85000000000001 -15 36.150000000000006 -11.4 36.150000000000006 -7.5C36.150000000000006 -3.6 38.85000000000001 0 42.35000000000001 0C44.95000000000001 0 46.95 -1.1 47.85 -3.3 M53.95 -24V0 M69.25 -11.7C68.25 -14 66.45 -15 64.55 -15C61.65 -15 59.85 -13 59.85 -10.9C59.85 -9.2 62.15 -8.2 64.65 -7.5C67.35 -6.8 69.75 -5.9 69.75 -3.9C69.75 -1.6 67.35 0 64.55 0C62.15 0 60.15 -1 59.35 -3.3 M81.85000000000001 -15C85.85000000000001 -15 88.55000000000001 -11.4 88.55000000000001 -7.5C88.55000000000001 -3.6 85.85000000000001 0 81.85000000000001 0C77.85000000000001 0 75.15 -3.6 75.15 -7.5C75.15 -11.4 77.85000000000001 -15 81.85000000000001 -15Z M93.95 -15V0 M93.95 -9.4C94.65 -13.2 96.95 -15 99.75 -15C102.95 -15 104.95 -13 104.95 -9.6V0', { 'stroke-width': '2.7', 'stroke-linejoin': 'round' }],
    ['M-1.5 0.9C-.8 4.0 1 5.4 4 5.4H103.5C112.5 5.4 115.5 -1.6 117.5 -15', { 'stroke-width': '2.3', 'stroke-linecap': 'round' }],
    ['M6 9.6H103.0C111.1 9.6 115.0 5.1 116.7 0.1', { 'stroke-width': '1.5', 'stroke-linecap': 'round' }],
  ], { role: 'img', 'aria-label': 'Keelson', class: 'logo' });
}

const ICONS = {
  home: ['M4 11l8-7 8 7', 'M6 9.5V20h12V9.5', 'M10 20v-6h4v6'],
  gl: ['M5 4.5h12a2 2 0 0 1 2 2V20H7a2 2 0 0 1-2-2z', 'M5 18a2 2 0 0 1 2-2h12', 'M9 8h6', 'M9 11.5h6'],
  ar: ['M12 3.5v10', 'M8 10l4 4 4-4', 'M4 14v4.5A1.5 1.5 0 0 0 5.5 20h13a1.5 1.5 0 0 0 1.5-1.5V14'],
  ap: ['M12 14V3.5', 'M8 7.5l4-4 4 4', 'M4 14v4.5A1.5 1.5 0 0 0 5.5 20h13a1.5 1.5 0 0 0 1.5-1.5V14'],
  cash: ['M3 7h18v10H3z', 'M12 9.5a2.5 2.5 0 1 1 0 5 2.5 2.5 0 0 1 0-5', 'M6.5 12h.01', 'M17.5 12h.01'],
  sales: ['M4 4h8l8 8-8 8-8-8z', 'M8.5 8.5h.01'],
  purchasing: ['M3 4h2.5l2.3 11h10l1.9-8H6.4', 'M10 19.5a1 1 0 1 1-2 0 1 1 0 0 1 2 0', 'M18 19.5a1 1 0 1 1-2 0 1 1 0 0 1 2 0'],
  inventory: ['M12 3l8 4.5v9L12 21l-8-4.5v-9z', 'M4 7.5l8 4.5 8-4.5', 'M12 12v9'],
  projects: ['M8 5H6a1 1 0 0 0-1 1v14a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1V6a1 1 0 0 0-1-1h-2', 'M9 3.5h6v3H9z', 'M9 14l2 2 4-4.5'],
  crm: ['M9 11a3.5 3.5 0 1 0 0-7 3.5 3.5 0 0 0 0 7', 'M3 20c0-3.5 2.5-6 6-6s6 2.5 6 6', 'M16 4.5a3.5 3.5 0 0 1 0 6.5', 'M17.5 14.4c2.2.7 3.5 2.8 3.5 5.6'],
  manufacturing: ['M3 20V10l6 4v-4l6 4V4h6v16z', 'M7 17h2', 'M12 17h2', 'M17 17h1'],
  payroll: ['M4 7.5h15a1 1 0 0 1 1 1V19a1 1 0 0 1-1 1H5.5A1.5 1.5 0 0 1 4 18.5V6a2 2 0 0 1 2-2h11v3.5', 'M20 12h-4a2 2 0 0 0 0 4h4'],
  service: ['M20 7.5a5 5 0 0 1-6.6 5.4L7 19.3a2 2 0 0 1-2.8-2.8l6.4-6.4A5 5 0 0 1 16.5 3.5l-3 3 .7 3 3 .7z'],
  assets: ['M5 21V4h10v17', 'M15 10h4v11', 'M3 21h18', 'M8.5 8h3', 'M8.5 12h3', 'M8.5 16h3'],
  reports: ['M4 20h16', 'M7 20v-6', 'M12 20V5', 'M17 20v-9'],
  approvals: ['M12 3l7 3v5.5c0 4.5-3 7.5-7 9.5-4-2-7-5-7-9.5V6z', 'M8.8 12l2.3 2.3 4.2-4.6'],
  expenses: ['M6 3v18l2-1.3 2 1.3 2-1.3 2 1.3 2-1.3 2 1.3V3l-2 1.3L14 3l-2 1.3L10 3 8 4.3z', 'M9.5 9h5', 'M9.5 13h5'],
  star: ['M12 3.6l2.6 5.3 5.8.8-4.2 4.1 1 5.8L12 16.9l-5.2 2.7 1-5.8-4.2-4.1 5.8-.8z'],
  bullets: ['M9.5 6.5H20', 'M9.5 12H20', 'M9.5 17.5H20', 'M5 6.5h.01', 'M5 12h.01', 'M5 17.5h.01'],
  numbers: ['M10.5 6.5H20', 'M10.5 12H20', 'M10.5 17.5H20', 'M4 5l1.5-1v5', 'M3.5 14.2a1.4 1.4 0 0 1 2.8.3c0 1-2.8 2-2.8 3.5h2.9'],
  link: ['M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1', 'M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1'],
  clear: ['M5 7V5h11v2', 'M10.5 5L8 15', 'M14 14l6 6', 'M20 14l-6 6'],
  help: ['M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z', 'M9.5 9.2a2.5 2.5 0 1 1 3.3 2.4c-.5.2-.8.6-.8 1.1v.6', 'M12 16.6h.01'],
  ask: ['M5 5h14a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1h-8l-4 3.5V16H5a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1z', 'M9.5 9a2.5 2.5 0 1 1 3.2 2.4c-.5.2-.7.6-.7 1.1', 'M12 14.2h.01'],
  admin: ['M4 7h9', 'M17 7h3', 'M15 5a2 2 0 1 1 0 4 2 2 0 0 1 0-4', 'M4 17h3', 'M11 17h9', 'M9 15a2 2 0 1 1 0 4 2 2 0 0 1 0-4'],
};
const icon = (name) => svg('0 0 24 24', (ICONS[name] || []).map((d) => [d]), { class: 'nav-icon', 'aria-hidden': 'true', 'stroke-width': '1.7', 'stroke-linecap': 'round', 'stroke-linejoin': 'round' });
const navTitle = (name, title) => h('span', { class: 'nav-title' }, icon(name), h('span', {}, title));

// Hiding an area only tidies the menus. A screen an area still in use can't work without stays put, so someone
// using just Purchasing keeps Vendors, even with Payables hidden. Each screen it brings along can bring others.
function shownScreens(meta) {
  const hidden = new Set(meta.hidden_modules || []);
  const byName = new Map(meta.resources.map((r) => [r.name, r]));
  const shown = new Set(meta.resources.filter((r) => !hidden.has(r.module)).map((r) => r.name));
  const queue = [...shown];
  while (queue.length) {
    const r = byName.get(queue.pop());
    const fields = [...r.fields, ...(r.lines ? r.lines.fields : [])];
    for (const f of fields) {
      if (f.required && f.kind === 'ref' && byName.has(f.target) && !shown.has(f.target)) {
        shown.add(f.target);
        queue.push(f.target);
      }
    }
  }
  return shown;
}

function navLink(href, label, cur) { return h('a', { href, class: cur === href ? 'on' : '' }, label); }

// A star beside a page's title pins it to the top of the menu. Pins follow the person, not the device.
function saveFavourites(list) {
  return api('PUT', '/favourites', list).then((d) => { state.meta.favourites = d.favourites; });
}
function favouriteStar(title) {
  const path = (location.hash || '#/').split('?')[0];
  if (path === '#/' || !/^#\/[A-Za-z0-9/_-]*$/.test(path) || typeof title !== 'string') return null;
  const list = () => state.meta.favourites || [];
  const on = list().some((f) => f.path === path);
  return h('button', { class: 'star' + (on ? ' on' : ''), 'aria-pressed': String(on), 'aria-label': on ? 'Remove from favourites' : 'Add to favourites', title: on ? 'Remove from favourites' : 'Add to favourites', onclick: guard(async () => {
    await saveFavourites(on ? list().filter((f) => f.path !== path) : [...list(), { path, label: title }]);
    await render();
  }) }, icon('star'));
}

// The menu's areas and, in each, its pages: the day's work first, then the records and settings behind it, then reports.
// Only what this person's role can reach is here at all, because the server leaves the rest out.
function menuSections(m, term = '') {
  const cur = location.hash || '#/';
  const curPath = cur.split('?')[0];
  const shown = shownScreens(m);
  const off = new Set(m.hidden_modules || []);
  const match = (t) => !term || t.toLowerCase().includes(term);
  const out = [];
  // Screens for making things of the company's own are gathered under Customise, whichever area's rights they need.
  const maker = new Set((m.maker || []).flatMap((g) => g[1]));
  for (const mod of m.modules) {
    if (mod.key === 'reports') continue;
    const rs = m.resources.filter((r) => shown.has(r.name) && r.module === mod.key && r.nav && !maker.has(r.name) && match(r.title));
    const reps = off.has(mod.key) ? [] : m.reports.filter((r) => r.module === mod.key && match(r.title));
    const tools = [];
    const tool = (href, label) => { if (match(label)) tools.push({ href, label }); };
    // Figures across every company someone belongs to, and payments between them: only once there is more than one.
    if (mod.key === 'gl' && !off.has('gl') && can('gl.read') && state.me && state.me.companies.length > 1) tool('#/group', 'Group accounts and intercompany');
    if (mod.key === 'inventory' && !off.has('inventory') && can('inventory.read')) { tool('#/scan', 'Scan'); tool('#/pick', 'Pick'); tool('#/put-away', 'Put away'); }
    if (mod.key === 'service' && !off.has('service') && can('service.read')) tool('#/board', 'Technicians\u2019 board');
    if (mod.key === 'sales' && !off.has('sales') && can('sales.post')) tool('#/pos', 'Till');
    if (mod.key === 'manufacturing' && !off.has('manufacturing') && can('manufacturing.read')) tool('#/shop-board', 'Schedule board');
    if (mod.key === 'admin' && can('admin.read')) { tool('#/users', 'Users'); tool('#/identity', 'Sign-in and directory'); tool('#/email-accounts', 'Email accounts'); tool('#/companies', 'Companies and access'); tool('#/assistant', 'Assistant'); tool('#/system', 'System monitor'); }
    if (mod.key === 'admin' && can('admin.write')) tool('#/opening', 'Opening balances');
    const isWork = (r) => r.fields.some((x) => x.name === 'number');
    const page = (r) => ({ href: `#/r/${r.name}`, label: r.title });
    const work = [...tools, ...rs.filter(isWork).map(page)];
    const setup = rs.filter((r) => !isWork(r)).map(page);
    const reports = reps.map((r) => ({ href: `#/report/${r.name}`, label: r.title }));
    const groups = [
      { label: 'Daily work', links: work },
      { label: 'Records and setup', links: setup },
      { label: 'Reports', links: reports },
    ].filter((g) => g.links.length);
    if (!groups.length) continue;
    for (const g of groups) for (const l of g.links) l.on = curPath === l.href || (l.href.startsWith('#/r/') && curPath.startsWith(l.href + '/'));
    const current = groups.some((g) => g.links.some((l) => l.on || (!l.href.startsWith('#/r/') && curPath.startsWith(l.href + '/'))));
    out.push({ key: mod.key, title: mod.title, groups, current });
  }
  // Customise: everything a company makes for itself, in one place. Each link is only there for someone who may open it.
  const reportsOn = can('reports.read') && !off.has('reports');
  const page = (r) => ({ href: `#/r/${r.name}`, label: r.title });
  const made = reportsOn ? (m.custom_reports || []).filter((x) => match(x.name)).map((x) => ({ href: `#/designer/${x.id}`, label: x.name })) : [];
  const screens = [reportsOn ? { href: '#/designer/new', label: 'New report' } : null, reportsOn && can('reports.write') ? { href: '#/dash/new', label: 'New dashboard' } : null, { href: '#/arrange', label: 'Home screen' }, can('admin.read') && !off.has('admin') ? { href: '#/doc-layouts', label: 'Printed documents' } : null, can('admin.read') && !off.has('admin') ? { href: '#/themes', label: 'Themes' } : null].filter((l) => l && match(l.label));
  const groups = [
    { label: 'Saved reports', links: made },
    { label: 'Reports and screens', links: screens },
    ...(m.maker || []).map(([label, names]) => ({ label, links: names.map((n) => m.resources.find((r) => r.name === n && r.nav && shown.has(n))).filter((r) => r && match(r.title)).map(page) })),
  ].filter((g) => g.links.length);
  if (groups.length) {
    for (const g of groups) for (const l of g.links) l.on = curPath === l.href || (l.href.startsWith('#/r/') && curPath.startsWith(l.href + '/'));
    out.push({ key: 'reports', title: 'Customise', groups, current: curPath.startsWith('#/designer') || groups.some((g) => g.links.some((l) => l.on)) });
  }
  return out;
}

// Tiles or the full list. A company can decide for everyone in it; otherwise it is each person's choice, kept on their account.
const companyMenu = () => (state.meta && state.meta.menu_style) || 'choice';
function menuStyle() {
  const rule = companyMenu();
  if (rule !== 'choice') return rule;
  return state.me && state.me.menu_style === 'list' ? 'list' : 'tiles';
}
// Animations follow the company's theme unless this person has said otherwise. Kept on their account, and on this
// device too, so the sign-in screen knows before they have signed in.
function motionControl() {
  const cur = (state.me && state.me.motion) || 'theme';
  return h('select', { 'aria-label': 'Animations', onchange: guard(async (e) => {
    const motion = e.target.value === 'theme' ? null : e.target.value;
    await api('PUT', '/auth/motion', { motion });
    state.me.motion = motion;
    rememberMotion();
  }) }, [['theme', 'As the theme has them'], ['on', 'On'], ['off', 'Off']].map(([v, t]) => h('option', { value: v, selected: v === cur }, t)));
}
function rememberMotion() {
  try { if (state.me && state.me.motion) localStorage.setItem('ks-motion', state.me.motion); else localStorage.removeItem('ks-motion'); } catch { /* private mode */ }
  if (window.ksApplyLook) window.ksApplyLook();
}
const MENU_STYLES = [['tiles', 'Areas, opening as tiles'], ['list', 'Every page in one list']];
function menuControl() {
  const set = companyMenu() !== 'choice';
  const pick = h('select', { 'aria-label': 'Menu', disabled: set, onchange: guard(async (e) => {
    const style = e.target.value;
    await api('PUT', '/auth/menu-style', { style });
    state.me.menu_style = style;
    await render();
  }) }, MENU_STYLES.map(([v, t]) => h('option', { value: v, selected: v === menuStyle() }, t)));
  return set ? h('div', {}, pick, h('div', { class: 'when' }, 'Set for everyone by your administrator.')) : pick;
}

// An area's pages as tiles, over the page beside the menu. Esc, a click outside, or choosing a page closes it.
function closeArea() {
  const open = document.querySelector('.area-panel');
  if (!open) return;
  const row = document.querySelector('.nav-area[aria-expanded="true"]');
  if (row) row.setAttribute('aria-expanded', 'false');
  open.remove();
  document.querySelectorAll('.area-scrim').forEach((x) => x.remove());
  document.removeEventListener('keydown', areaKeys, true);
  document.removeEventListener('pointerdown', areaOutside, true);
}
function areaKeys(e) {
  if (e.key !== 'Escape') return;
  const row = document.querySelector('.nav-area[aria-expanded="true"]');
  e.stopPropagation();
  closeArea();
  if (row) row.focus();
}
function areaOutside(e) {
  if (!e.target.closest('.area-panel, .nav-area, .crumb')) closeArea();
}
function openArea(sec, row) {
  const wasOpen = row.getAttribute('aria-expanded') === 'true';
  closeArea();
  if (wasOpen) return;
  row.setAttribute('aria-expanded', 'true');
  const count = sec.groups.reduce((n, g) => n + g.links.length, 0);
  const panel = h('section', { class: 'area-panel', role: 'dialog', 'aria-label': sec.title },
    h('div', { class: 'area-head' },
      h('span', { class: 'area-mark' }, icon(sec.key)),
      h('div', { class: 'area-name' }, h('h2', {}, sec.title), h('div', { class: 'when' }, `${count} page${count === 1 ? '' : 's'}`)),
      h('button', { type: 'button', class: 'mini', onclick: () => { closeArea(); row.focus(); } }, 'Close')),
    h('div', { class: 'area-body' }, sec.groups.map((g, i) => h('div', { class: 'area-group' + (i === 0 ? ' first' : '') },
      h('h3', {}, g.label, h('span', { class: 'area-count' }, g.links.length)),
      h('div', { class: 'area-tiles' }, g.links.map((l) => h('a', { class: 'area-tile' + (l.on ? ' on' : ''), href: l.href, 'aria-current': l.on ? 'page' : null, onclick: () => closeArea() }, h('span', {}, l.label))))))));
  document.querySelector('.shell').append(h('div', { class: 'area-scrim', 'aria-hidden': 'true' }), panel);
  document.addEventListener('keydown', areaKeys, true);
  document.addEventListener('pointerdown', areaOutside, true);
  (panel.querySelector('.area-tile.on') || panel.querySelector('.area-tile')).focus({ preventScroll: true });
}

function shell(content, { title, tag, actions, back }) {
  state.navOpen = state.navOpen || new Set();
  const cur = location.hash || '#/';
  const m = state.meta;
  const side = h('aside', { class: 'side', id: 'side' });
  // Never a login field, whatever a browser or password manager guesses from a password box elsewhere on the page.
  const search = h('input', { type: 'search', name: 'find-a-screen', autocomplete: 'off', placeholder: 'Find a screen', 'aria-label': 'Find a screen', 'data-1p-ignore': 'true', 'data-lpignore': 'true', 'data-form-type': 'other' });
  // Only what the person puts in counts: typing, pasting, dictating or dropping text all come with beforeinput, which a
  // browser filling the box by itself doesn't send. Its text is cleared before it can hide the menu.
  let typed = false;
  search.addEventListener('beforeinput', () => { typed = true; });
  search.addEventListener('keydown', () => { typed = true; });
  const nav = h('nav', { class: 'nav', 'aria-label': 'Main' });
  const drawNav = () => {
    nav.replaceChildren();
    const term = search.value.trim().toLowerCase();
    if (!term) nav.append(h('a', { href: '#/', class: cur === '#/' ? 'on' : '' }, navTitle('home', 'Home')));
    if (!term) nav.lastChild.classList.add('home');
    if (!term || 'help'.includes(term)) nav.append(h('a', { href: '#/help', class: 'home' + (cur.startsWith('#/help') ? ' on' : '') }, navTitle('help', 'Help')));
    const favs = (m.favourites || []).filter((f) => !term || f.label.toLowerCase().includes(term));
    if (favs.length) nav.append(h('div', { class: 'nav-favs' }, h('div', { class: 'nav-group' }, 'Favourites'), favs.map((f) => h('a', { href: f.path, class: cur === f.path ? 'on' : '' }, f.label))));
    const dashes = (m.dashboards || []).filter((x) => !term || x.name.toLowerCase().includes(term));
    if (dashes.length) nav.append(h('div', { class: 'nav-favs' }, h('div', { class: 'nav-group' }, 'Dashboards'), dashes.map((x) => h('a', { href: `#/dash/${x.id}`, class: cur === `#/dash/${x.id}` ? 'on' : '' }, x.name))));
    const off = new Set(m.hidden_modules || []);
    const sections = menuSections(m, term);
    // Tiles: one line per area, its pages open as tiles beside the menu. Typing a search, or choosing the full list, shows pages in sections.
    if (menuStyle() === 'tiles' && !term) {
      for (const sec of sections) {
        const row = h('button', { type: 'button', class: 'nav-area' + (sec.current ? ' on' : ''), 'data-area': sec.key, 'aria-haspopup': 'true', 'aria-expanded': 'false', 'aria-current': sec.current ? 'true' : null, onclick: () => openArea(sec, row) }, navTitle(sec.key, sec.title));
        nav.append(row);
      }
    } else {
      for (const sec of sections) {
        const key = 'ks-nav-' + sec.key;
        let saved = null; try { saved = localStorage.getItem(key); } catch { /* private mode */ }
        // A section that opened because you went there stays open for this visit: closing it as you move on would shift everything below.
        if (sec.current) state.navOpen.add(key);
        const det = h('details', { open: !!term || sec.current || saved === '1' || state.navOpen.has(key) });
        // Remembered from clicks only: opening a section because you navigated there should not stick after a reload.
        det.append(h('summary', { onclick: () => { if (det.open) state.navOpen.delete(key); try { localStorage.setItem(key, det.open ? '0' : '1'); } catch { /* private mode */ } } }, navTitle(sec.key, sec.title)));
        for (const g of sec.groups) {
          if (g.label && (g !== sec.groups[0])) det.append(h('div', { class: 'sub' }, g.label));
          g.links.forEach((l) => det.append(navLink(l.href, l.label, l.on ? l.href : null)));
        }
        nav.append(det);
      }
    }
  };
  // Typing also finds records: an invoice number or a customer's name goes straight there.
  let finding;
  search.addEventListener('input', () => {
    if (!typed) { search.value = ''; return; }
    drawNav();
    clearTimeout(finding);
    const term = search.value.trim();
    if (term.length < 2) return;
    finding = setTimeout(guard(async () => {
      const { rows } = await api('GET', '/search' + qs({ q: term }));
      if (search.value.trim() !== term || !rows.length) return;
      nav.append(h('div', { class: 'sub' }, 'Records'), ...rows.map((x) => h('a', { href: `#/r/${x.res}/${x.id}` }, `${x.label || ''}`, h('span', { class: 'nav-kind' }, ` ${x.title}`))));
    }), 220);
  });
  drawNav();
  const kind = state.me.tenant ? state.me.tenant.kind : 'production';
  const company = state.me.companies.length > 1
    ? h('select', { 'aria-label': 'Company', onchange: guard(async (e) => { await switchCompany(e.target.value); }) },
        state.me.companies.map((c) => h('option', { value: c.id, selected: state.me.tenant && c.id === state.me.tenant.id }, `${c.name}${c.kind === 'test' ? ' (Test)' : ''}`)))
    : h('div', { class: 'company-name', title: state.me.tenant ? state.me.tenant.name : '' }, state.me.tenant ? state.me.tenant.name : '');
  side.append(
    h('div', { class: 'side-head' }, h('a', { class: 'wordmark', href: '#/', 'aria-label': 'Keelson, home' }, logo())),
    h('div', { class: 'company-switch' }, company, h('div', { class: 'company-under' }, envBadge(kind), state.me.companies.length > 1 ? h('a', { class: 'company-arrange', href: '#/companies' }, 'Arrange') : null)),
    h('div', { class: 'side-search' }, search),
    nav,
    h('div', { class: 'side-foot' },
      h('div', { class: 'who', title: state.me.email }, state.me.name),
      h('div', { class: 'foot-row' }, h('a', { class: 'btn', href: '#/settings' }, 'Settings'),
        h('button', { onclick: guard(async () => { await signOut(); }) }, 'Sign out'))));
  // Which area this page is in, and a way back to its other pages, without opening the menu.
  const area = menuStyle() === 'tiles' && cur !== '#/' ? menuSections(m).find((x) => x.current) : null;
  const crumb = area ? h('button', { type: 'button', class: 'crumb', 'aria-haspopup': 'true', onclick: () => { const row = nav.querySelector(`.nav-area[data-area="${area.key}"]`); if (row) row.click(); } }, area.title) : null;
  document.title = `${kind === 'test' ? 'TEST: ' : ''}${title || 'Keelson'}`;
  const bar = h('div', { class: 'bar' }, envStrip(kind),
    h('div', { class: 'bar-row' },
      h('button', { class: 'menu-btn', 'aria-label': 'Menu', onclick: () => side.classList.toggle('open') }, 'Menu'),
      back ? h('a', { class: 'btn', href: back }, 'Back') : null,
      h('div', { class: 'bar-title' }, crumb, h('h1', {}, title), tag || null, favouriteStar(title), helpButton()),
      h('div', { class: 'bar-actions' }, actions || [])),
    h('div', { id: 'msg', class: 'msg', role: 'status' }));
  const main = h('main', { class: 'main' }, bar, h('div', { class: 'content' }, content));
  const ask = askKeelson();
  main.addEventListener('click', (e) => { if (!e.target.closest('.menu-btn')) side.classList.remove('open'); });
  // The page changes and the menu is drawn afresh, but it stays where it was scrolled to.
  const oldNav = document.querySelector('.nav');
  const navTop = oldNav ? oldNav.scrollTop : 0;
  // Redrawing the page you're on, after saving something, leaves you where you were. Going to another page starts at its top.
  const samePage = state.drawnPage === cur;
  state.drawnPage = cur;
  const pageScroller = document.scrollingElement;
  const pageTop = samePage ? pageScroller.scrollTop : 0;
  const oldMain = document.querySelector('.main');
  const mainTop = samePage && oldMain ? oldMain.scrollTop : 0;
  // Some panels fill in a moment later, so the page holds its height until they have, and stays put.
  const oldContent = samePage ? document.querySelector('.main .content') : null;
  const heldHeight = oldContent ? oldContent.offsetHeight : 0;
  $app.replaceChildren(h('div', { class: 'shell' }, side, main, ask));
  nav.scrollTop = navTop;
  if (!samePage) main.querySelector('.content').classList.add('arrive');
  // A message that belongs to the page just arrived at, from the step that led here.
  if (state.flash) { const [text, kind] = state.flash; state.flash = null; setMsg(text, kind); }
  if (heldHeight) {
    const fresh = main.querySelector('.content');
    fresh.style.minHeight = `${heldHeight}px`;
    setTimeout(() => { fresh.style.minHeight = ''; }, 1500);
  }
  main.scrollTop = mainTop;
  pageScroller.scrollTop = pageTop;
  // Reaching a page some other way, the current link is brought into sight, moving the menu no further than that.
  const here = [...nav.querySelectorAll('a.on')];
  if (here.length) {
    const box = nav.getBoundingClientRect();
    const seen = (a) => { const r = a.getBoundingClientRect(); return r.top >= box.top && r.bottom <= box.bottom; };
    if (!here.some(seen)) {
      const r = here[here.length - 1].getBoundingClientRect();
      nav.scrollTop += r.top < box.top ? r.top - box.top : r.bottom - box.bottom;
    }
  }
  if (m.read_only) setMsg('The trial for this company has ended, so it is read-only. Your data is safe and can still be exported.', 'error');
}

// ---------- column widths
// Any table with headings can have its columns dragged wider or narrower, wherever it is. Widths are each person's own
// and kept table by table. Until someone drags one, a table fits itself to the page.
const sizers = new WeakMap();
const pageKey = () => {
  const seg = location.hash.replace(/^#\/?/, '').split('?')[0].split('/').filter(Boolean);
  if (seg[0] === 'r' && seg.length > 2) seg[2] = 'id';
  return seg.map((x) => (/^[0-9a-f-]{8,}$|^\d+$|^new$/i.test(x) ? 'id' : x.toLowerCase().replace(/[^a-z0-9_-]/g, '_'))).join('.').slice(0, 90) || 'home';
};
function sizeTable(table) {
  const row = table.tHead && table.tHead.rows[0];
  if (!row || !state.meta || !state.me) return;
  const ths = [...row.cells];
  if (!ths.length || [...table.tHead.querySelectorAll('th, td')].some((c) => c.colSpan > 1 || c.rowSpan > 1)) return;
  const was = sizers.get(table);
  if (was && was.ths.length === ths.length && was.ths.every((t, i) => t === ths[i])) { was.refresh(); return; }
  if (!table.dataset.widths) {
    const inDialog = table.closest('dialog');
    const all = [...document.querySelectorAll(inDialog ? 'dialog table' : '.content table')];
    table.dataset.widths = `${pageKey()}.${inDialog ? 'd' : 't'}${all.indexOf(table)}`;
  }
  const store = table.dataset.widths;
  // Sideways room of its own, so a wide table never pushes the page out.
  if (!table.parentElement.classList.contains('table-wrap')) { const wrap = h('div', { class: 'table-wrap' }); table.replaceWith(wrap); wrap.append(table); }
  const seen = new Map();
  const named = ths.map((th) => !!(th.dataset.col || th.textContent.trim()) && !th.classList.contains('pick-col'));
  const keys = ths.map((th, i) => {
    const k = (named[i] ? th.dataset.col || th.textContent.trim() : `#${i}`).slice(0, 70);
    const n = (seen.get(k) || 0) + 1;
    seen.set(k, n);
    return n > 1 ? `${k}~${n}` : k;
  });
  table.querySelectorAll(':scope > colgroup').forEach((c) => c.remove());
  const cols = ths.map(() => h('col', {}));
  table.prepend(h('colgroup', {}, cols));
  const saved = () => (state.meta.list_widths || {})[store] || {};
  const loosen = (width) => { table.classList.remove('sized'); table.style.width = width; cols.forEach((c) => { c.style.width = ''; }); };
  const measure = () => Object.fromEntries(ths.map((th, i) => { const px = Math.round(th.offsetWidth); return [keys[i], px ? Math.min(2000, Math.max(40, px)) : 140]; }));
  const apply = (w) => {
    const sized = keys.some((k) => w[k]);
    let full = w;
    if (sized && keys.some((k) => !w[k])) { loosen(''); full = { ...measure(), ...w }; }
    if (!sized) { loosen(''); return; }
    table.classList.add('sized');
    let total = 0;
    cols.forEach((c, i) => { c.style.width = `${full[keys[i]]}px`; total += full[keys[i]]; });
    table.style.width = `${total}px`;
  };
  const current = () => { const w = saved(); return keys.some((k) => w[k]) ? { ...measure(), ...w } : measure(); };
  const keep = guard(async (w) => {
    // Columns that only show on some records keep the widths they were given.
    const all = Object.keys(w).length ? Object.fromEntries(Object.entries({ ...saved(), ...w }).slice(-100)) : {};
    state.meta.list_widths = { ...(state.meta.list_widths || {}), [store]: all };
    table.dispatchEvent(new CustomEvent('widths'));
    await api('PUT', `/list-widths/${encodeURIComponent(store)}`, all);
  });
  const reset = () => { apply({}); return keep({}); };
  const grip = (th, i) => h('span', { class: 'col-grip', role: 'separator', tabindex: 0, 'aria-orientation': 'vertical', 'aria-label': `Resize ${th.textContent.trim()}`, title: 'Drag to resize. Double-click to fit. Shift and double-click puts every column back.',
    onclick: (e) => e.stopPropagation(),
    onpointerdown: (e) => {
      e.preventDefault(); e.stopPropagation();
      const g = e.currentTarget;
      const w = current();
      apply(w);
      const x0 = e.clientX;
      const w0 = w[keys[i]];
      let moved = false;
      g.setPointerCapture(e.pointerId);
      const move = (m) => { moved = true; w[keys[i]] = Math.min(2000, Math.max(50, Math.round(w0 + m.clientX - x0))); apply(w); };
      const up = () => { g.removeEventListener('pointermove', move); g.removeEventListener('pointerup', up); g.removeEventListener('pointercancel', up); if (moved) keep(w); else apply(saved()); };
      g.addEventListener('pointermove', move);
      g.addEventListener('pointerup', up);
      g.addEventListener('pointercancel', up);
    },
    ondblclick: (e) => {
      e.stopPropagation();
      if (e.shiftKey) { reset(); return; }
      const w = current();
      loosen('auto');
      w[keys[i]] = Math.min(2000, measure()[keys[i]] + 8);
      apply(w);
      keep(w);
    },
    onkeydown: (e) => {
      if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
      e.preventDefault(); e.stopPropagation();
      const w = current();
      w[keys[i]] = Math.min(2000, Math.max(50, w[keys[i]] + (e.key === 'ArrowRight' ? 16 : -16)));
      apply(w);
      keep(w);
    },
  });
  ths.forEach((th, i) => {
    th.querySelectorAll(':scope > .col-grip').forEach((g) => g.remove());
    if (!named[i]) return;
    th.classList.add('resizable');
    th.append(grip(th, i));
  });
  // A list from the server has menus of its own, which ask the server. Any other table is sorted and filtered here.
  const tests = new Map();
  const judged = new WeakSet();
  let note = null;
  const bodyRows = () => [...table.tBodies].flatMap((b) => [...b.rows]);
  const plain = (tr) => !SPECIAL_ROW.test(tr.className) && tr.cells.length === ths.length;
  const kindOf = (i) => {
    const cells = bodyRows().filter(plain).slice(0, 200).map((tr) => tr.cells[i]);
    const select = cells.map((td) => td.querySelector('select')).find(Boolean);
    if (select) return ['choice', [...select.options].map((o) => o.textContent.trim()).filter(Boolean).map((x) => [x, x])];
    if (cells.some((td) => td.querySelector('input[type=checkbox]'))) return ['choice', [['Yes', 'Yes'], ['No', 'No']]];
    if (cells.some((td) => td.querySelector('.tag'))) return ['choice', [...new Set(cells.map(cellText).filter(Boolean))].sort().map((x) => [x, x])];
    const texts = cells.map(cellText).filter(Boolean);
    if (cells.some((td) => td.querySelector('input[type=date]')) || (texts.length && texts.every(asDay))) return ['date'];
    // Figures are the columns set to the right. A code made of digits is still a code, and is tested as words.
    if (/(^|\s)(n|num)(\s|$)/.test(ths[i].className) || cells.some((td) => /(^|\s)(n|num)(\s|$)/.test(td.className) || td.querySelector('input.num'))) return ['number'];
    return ['text'];
  };
  const refresh = () => {
    const rows = bodyRows();
    const on = tests.size > 0;
    let shown = 0;
    let all = 0;
    rows.forEach((tr) => {
      let hide = false;
      if (!plain(tr)) hide = on && SPECIAL_ROW.test(tr.className);
      else {
        all += 1;
        // A line being typed into, or a new blank one, stays where it is.
        const fresh = !judged.has(tr) && (tr.contains(document.activeElement) || ([...tr.querySelectorAll('input:not([type=checkbox]):not(:disabled)')].length > 0 && [...tr.querySelectorAll('input:not([type=checkbox]):not(:disabled)')].every((x) => !x.value)));
        hide = on && !fresh && [...tests].some(([i, t]) => !passesTest(t.kind, t.value, cellText(tr.cells[i])));
        if (on && !fresh) judged.add(tr);
        if (!hide) shown += 1;
      }
      if (tr.hidden !== hide) tr.hidden = hide;
    });
    if (!on) { if (note) { note.remove(); note = null; } return; }
    const text = `Showing ${shown} of ${all}`;
    if (!note) {
      note = h('tfoot', { class: 'filter-note' }, h('tr', {}, h('td', { colspan: ths.length }, h('span', {}, text), h('button', { type: 'button', class: 'mini', onclick: () => { tests.clear(); drawMenus(); refresh(); } }, 'Clear filters'))));
      table.append(note);
    } else if (note.querySelector('span').textContent !== text) note.querySelector('span').textContent = text;
  };
  const rejudge = () => { bodyRows().forEach((tr) => judged.add(tr)); refresh(); };
  const buttons = new Map();
  const drawMenus = () => buttons.forEach((b, i) => { const t = tests.get(i); drawMenuButton(b, ths[i].textContent.trim(), t ? describeTest(t.kind, t.value, t.choices, t.kind === 'date' ? fmtDate : null) : ''); });
  let sorted = null;
  const sortRows = (i, dir) => {
    const [kind] = kindOf(i);
    const key = (tr) => { const t = cellText(tr.cells[i]); return kind === 'date' ? asDay(t) : kind === 'number' ? asNumber(t) : t.toLowerCase(); };
    const empty = (k) => k === '' || Number.isNaN(k);
    [...table.tBodies].forEach((body) => {
      const rows = [...body.rows];
      const keyed = rows.filter(plain).map((tr) => [key(tr), tr]);
      keyed.sort(([a], [b]) => (empty(a) || empty(b) ? empty(a) - empty(b) : (a < b ? -1 : a > b ? 1 : 0) * (dir === 'asc' ? 1 : -1)));
      body.append(...keyed.map(([, tr]) => tr), ...rows.filter((tr) => !plain(tr)));
    });
    sorted = { i, dir };
    ths.forEach((th, n) => { th.classList.toggle('sorted', n === i); th.classList.toggle('asc', n === i && dir === 'asc'); if (th.classList.contains('sort')) th.setAttribute('aria-sort', n === i ? (dir === 'asc' ? 'ascending' : 'descending') : 'none'); });
  };
  // Rows grouped under headings with subtotals only make sense in the order they came in.
  const sortable = () => !bodyRows().some((tr) => /(^|\s)(subtotal|heading)(\s|$)/.test(tr.className));
  const openMenu = (i, anchor) => popover(anchor, `${ths[i].textContent.trim()}: sort and filter`, (close) => {
    const had = tests.get(i);
    const [kind, choices] = had ? [had.kind, had.choices] : kindOf(i);
    return columnForm(close, { label: ths[i].textContent.trim(), kind, choices, value: had ? had.value : '', sorted: sorted && sorted.i === i ? sorted.dir : null,
      onSort: sortable() ? (dir) => sortRows(i, dir) : null,
      onSet: (v) => { if (v) tests.set(i, { kind, choices, value: v }); else tests.delete(i); drawMenus(); rejudge(); } });
  });
  ths.forEach((th, i) => {
    if (!named[i] || th.querySelector('.col-menu') || table.dataset.menus === 'off') return;
    if ([...th.childNodes].every((n) => n.nodeType === 3 || (n.classList && n.classList.contains('col-grip')))) {
      const label = h('span', { class: 'th-label' }, th.textContent.trim());
      [...th.childNodes].filter((n) => n.nodeType === 3).forEach((n) => n.remove());
      th.prepend(label);
    }
    const b = h('button', { type: 'button', class: 'col-menu', 'aria-haspopup': 'dialog', 'aria-expanded': 'false', onclick: (e) => { e.stopPropagation(); openMenu(i, b); } }, funnel());
    const grip = th.querySelector(':scope > .col-grip');
    const label = th.querySelector(':scope > .th-label');
    if (label && /(^|\s)(n|num)(\s|$)/.test(th.className)) label.before(b); else if (grip) grip.before(b); else th.append(b);
    th.classList.add('has-menu', 'sort');
    th.setAttribute('aria-sort', 'none');
    th.addEventListener('click', (e) => { if (e.target.closest('button, input, select, a, .col-grip') || !sortable()) return; sortRows(i, sorted && sorted.i === i && sorted.dir === 'asc' ? 'desc' : 'asc'); });
    buttons.set(i, b);
  });
  drawMenus();
  sizers.set(table, { ths, reset, refresh });
  apply(saved());
}
let sizeQueued = false;
new MutationObserver(() => {
  if (sizeQueued) return;
  sizeQueued = true;
  requestAnimationFrame(() => { sizeQueued = false; document.querySelectorAll('.content table, dialog table').forEach(sizeTable); });
}).observe(document.body, { childList: true, subtree: true });

// ---------- a little window that opens beside what was pressed
let popNow = null;
function popover(anchor, label, build) {
  if (popNow) popNow(false);
  const box = h('div', { class: 'col-pop', role: 'dialog', 'aria-label': label });
  const away = (e) => { if (!box.contains(e.target) && e.target !== anchor && !anchor.contains(e.target)) close(false); };
  const keys = (e) => { if (e.key === 'Escape') { e.stopPropagation(); close(true); } };
  const shut = () => close(false);
  const close = (refocus) => {
    if (popNow !== close) return;
    popNow = null;
    box.remove();
    document.removeEventListener('pointerdown', away, true);
    document.removeEventListener('keydown', keys, true);
    window.removeEventListener('resize', shut);
    window.removeEventListener('hashchange', shut);
    anchor.setAttribute('aria-expanded', 'false');
    if (refocus && anchor.isConnected) anchor.focus();
  };
  popNow = close;
  box.append(...[build(close)].flat(Infinity).filter(Boolean));
  document.body.append(box);
  anchor.setAttribute('aria-expanded', 'true');
  const a = anchor.getBoundingClientRect();
  box.style.left = `${Math.max(8, Math.min(a.left - 8, innerWidth - box.offsetWidth - 8))}px`;
  box.style.top = `${Math.max(8, Math.min(a.bottom + 6, innerHeight - box.offsetHeight - 8))}px`;
  document.addEventListener('pointerdown', away, true);
  document.addEventListener('keydown', keys, true);
  window.addEventListener('resize', shut);
  window.addEventListener('hashchange', shut);
  const first = box.querySelector('[data-first]') || box.querySelector('input, select, button');
  if (first) first.focus();
  return close;
}

// The tests each kind of column can be put to.
const TESTS = {
  text: [['contains', 'Contains'], ['not_contains', 'Does not contain'], ['eq', 'Equals'], ['ne', 'Does not equal'], ['starts', 'Starts with'], ['ends', 'Ends with'], ['empty', 'Is empty'], ['not_empty', 'Is not empty']],
  number: [['eq', 'Equals'], ['ne', 'Does not equal'], ['gt', 'Is more than'], ['ge', 'Is at least'], ['lt', 'Is less than'], ['le', 'Is at most'], ['between', 'Is between'], ['empty', 'Is empty'], ['not_empty', 'Is not empty']],
  date: [['eq', 'Is on'], ['ne', 'Is not on'], ['lt', 'Is before'], ['gt', 'Is after'], ['le', 'Is on or before'], ['ge', 'Is on or after'], ['between', 'Is between'], ['empty', 'Is empty'], ['not_empty', 'Is not empty']],
  choice: [['in', 'Is any of'], ['not_in', 'Is none of']],
};
const funnel = () => svg('0 0 24 24', [['M4 5h16l-6.2 7.4v5.2l-3.6 1.9v-7.1z']], { class: 'col-menu-icon', 'aria-hidden': 'true', 'stroke-width': '1.8', 'stroke-linecap': 'round', 'stroke-linejoin': 'round' });
// What a column's menu holds: which way to sort, and one test to narrow by. The same wherever a table is.
// `value` is the test as it is kept, like `starts:SO`; `onSet` is given the new one, or nothing to clear it.
const splitTest = (v) => { const i = (v || '').indexOf(':'); return i < 0 ? [v || '', ''] : [v.slice(0, i), v.slice(i + 1)]; };
function describeTest(kind, value, choices, show) {
  const [op, val] = splitTest(value);
  const word = ((TESTS[kind] || []).find(([o]) => o === op) || [])[1];
  if (!word) return '';
  const shown = show || ((x) => x);
  if (op === 'empty' || op === 'not_empty') return word;
  if (kind === 'choice') { const names = new Map(choices || []); return `${word} ${val.split(',').map((x) => names.get(x) || x).join(', ')}`; }
  if (op === 'between') { const [a, b] = val.split(','); return `${word} ${shown(a)} and ${shown(b)}`; }
  return `${word} ${kind === 'text' ? `“${val}”` : shown(val)}`;
}
function columnForm(close, o) {
  const kind = o.kind;
  let [op, val] = splitTest(o.value);
  if (!TESTS[kind].some(([t]) => t === op)) { op = TESTS[kind][0][0]; val = ''; }
  const vals = op === 'between' ? [val.split(',')[0] || '', val.split(',')[1] || ''] : [kind === 'choice' || op === 'empty' || op === 'not_empty' ? '' : val, ''];
  const chosen = new Set(kind === 'choice' ? val.split(',').filter(Boolean) : []);
  const type = kind === 'date' ? 'date' : kind === 'number' ? 'number' : 'text';
  const box = h('div', { class: 'col-pop-values' });
  const one = (i, word) => h('input', { type, step: 'any', 'aria-label': word, placeholder: type === 'text' ? '' : word, title: word, value: vals[i], 'data-first': i === 0, oninput: (e) => { vals[i] = e.target.value; } });
  const drawValues = () => {
    if (kind === 'choice') box.replaceChildren(h('div', { class: 'col-pop-choices' }, o.choices.map(([v, l]) => h('label', {}, h('input', { type: 'checkbox', checked: chosen.has(v), onchange: (e) => { if (e.target.checked) chosen.add(v); else chosen.delete(v); } }), l))));
    else if (op === 'empty' || op === 'not_empty') box.replaceChildren();
    else if (op === 'between') box.replaceChildren(h('div', { class: 'col-pop-pair' }, one(0, 'From'), one(1, 'To')));
    else box.replaceChildren(one(0, 'Value'));
  };
  drawValues();
  const set = (v) => { close(true); o.onSet(v); };
  const apply = () => {
    const [a, b] = vals.map((x) => String(x).trim());
    if (kind === 'choice') return set(chosen.size ? `${op}:${o.choices.map(([v]) => v).filter((v) => chosen.has(v)).join(',')}` : '');
    if (op === 'empty' || op === 'not_empty') return set(op);
    if (op === 'between') {
      const swap = a && b && (kind === 'number' ? Number(a) > Number(b) : a > b);
      return set(a && b ? `between:${swap ? b : a},${swap ? a : b}` : a ? `ge:${a}` : b ? `le:${b}` : '');
    }
    return set(a ? `${op}:${a}` : '');
  };
  const sortButton = (dir, word) => h('button', { type: 'button', class: 'mini', 'aria-pressed': String(o.sorted === dir), onclick: () => { close(true); o.onSort(dir); } }, word);
  return h('form', { onsubmit: (e) => { e.preventDefault(); apply(); } },
    h('div', { class: 'col-pop-title' }, o.label),
    o.onSort ? h('div', { class: 'col-pop-sort' }, sortButton('asc', 'Sort ascending'), sortButton('desc', 'Sort descending')) : null,
    h('div', { class: 'col-pop-filter' },
      h('select', { 'aria-label': `How to filter ${o.label}`, 'data-first': kind === 'choice', onchange: (e) => { op = e.target.value; drawValues(); const i = box.querySelector('input'); if (i && kind !== 'choice') i.focus(); } }, TESTS[kind].map(([t, w]) => h('option', { value: t, selected: t === op }, w))),
      box),
    h('div', { class: 'col-pop-foot' }, h('button', { type: 'button', disabled: !o.value, onclick: () => set('') }, 'Clear'), h('button', { class: 'primary', type: 'submit' }, 'Apply')));
}
const drawMenuButton = (b, label, on) => {
  b.classList.toggle('on', !!on);
  b.setAttribute('aria-label', on ? `${label}, filtered: ${on}. Sort and filter` : `${label}: sort and filter`);
  b.title = on ? `${label} ${on.charAt(0).toLowerCase()}${on.slice(1)}` : 'Sort and filter';
};

// Tables that aren't a list from the server are sorted and filtered where they stand, from what their rows show.
const SPECIAL_ROW = /(^|\s)(total|subtotal|heading)(\s|$)/;
const MONTHS = ['jan', 'feb', 'mar', 'apr', 'may', 'jun', 'jul', 'aug', 'sep', 'oct', 'nov', 'dec'];
const cellText = (td) => {
  if (!td) return '';
  const c = td.querySelector('input, select, textarea');
  if (!c) return td.textContent.trim();
  if (c.type === 'checkbox') return c.checked ? 'Yes' : 'No';
  if (c.tagName === 'SELECT') return c.selectedOptions[0] ? c.selectedOptions[0].textContent.trim() : '';
  return String(c.value).trim();
};
const asDay = (s) => {
  let m = /^(\d{4})-(\d{2})-(\d{2})/.exec(s);
  if (m) return `${m[1]}-${m[2]}-${m[3]}`;
  m = /^(\d{1,2}) ([A-Za-z]{3})[a-z]*\.? (\d{4})\b/.exec(s);
  if (m && MONTHS.includes(m[2].toLowerCase())) return `${m[3]}-${String(MONTHS.indexOf(m[2].toLowerCase()) + 1).padStart(2, '0')}-${m[1].padStart(2, '0')}`;
  m = /^([A-Za-z]{3})[a-z]*\.? (\d{1,2}), (\d{4})\b/.exec(s);
  if (m && MONTHS.includes(m[1].toLowerCase())) return `${m[3]}-${String(MONTHS.indexOf(m[1].toLowerCase()) + 1).padStart(2, '0')}-${m[2].padStart(2, '0')}`;
  m = /^(\d{1,2})\/(\d{1,2})\/(\d{4})$/.exec(s);
  return m ? `${m[3]}-${m[2].padStart(2, '0')}-${m[1].padStart(2, '0')}` : '';
};
// Figures are shown the way this device writes them, so they are read back the same way: 1.234,56 in Germany.
const POINT = (new Intl.NumberFormat().formatToParts(1.5).find((p) => p.type === 'decimal') || { value: '.' }).value;
const asNumber = (s) => {
  if (!/\d/.test(s) || /[a-z]{4,}/i.test(s)) return NaN;
  const n = parseFloat([...s].filter((c) => /\d/.test(c) || c === POINT).join('').replace(POINT, '.'));
  return /^\s*[(\-−]/.test(s) ? -n : n;
};
function passesTest(kind, value, text) {
  const [op, val] = splitTest(value);
  if (op === 'empty') return text === '';
  if (op === 'not_empty') return text !== '';
  if (kind === 'choice') { const hit = val.split(',').includes(text); return op === 'in' ? hit : !hit; }
  if (kind === 'text') {
    const t = text.toLowerCase(); const v = val.trim().toLowerCase();
    return { contains: t.includes(v), not_contains: !t.includes(v), eq: t === v, ne: t !== v, starts: t.startsWith(v), ends: t.endsWith(v) }[op] ?? true;
  }
  const read = kind === 'date' ? asDay : asNumber;
  const x = read(text);
  const blank = kind === 'date' ? !x : Number.isNaN(x);
  const [a, b] = op === 'between' ? val.split(',').map((y) => (kind === 'date' ? y : Number(y))) : [kind === 'date' ? val : Number(val)];
  if (op === 'ne') return blank || x !== a;
  if (blank) return false;
  return { eq: x === a, gt: x > a, ge: x >= a, lt: x < a, le: x <= a, between: x >= a && x <= b }[op] ?? true;
}


// ---------- list screen
async function listScreen(r, query) {
  const params = { q: query.get('q') || '', sort: query.get('sort') || '', dir: query.get('dir') || '', offset: Number(query.get('offset') || 0) };
  // Narrowing a list: by each choice it shows, and by date. Kept in the address, so a filtered list can be shared or come back to.
  const extras = customFields(r).filter((c) => c.list);
  const cols = [...r.fields.filter((f) => f.list), ...extras];
  const isDateKind = (f) => ['date', 'datetime', 'datetime_edit'].includes(f.kind);
  // What each column is narrowed by, as a test from its own menu. Kept in the address, so a filtered list can be shared or come back to.
  const testKind = (f) => (f.custom ? 'text' : f.kind === 'enum' || f.kind === 'bool' ? 'choice' : isDateKind(f) ? 'date' : NUMERIC.has(f.kind) ? 'number' : 'text');
  const whereKey = (f) => `${f.custom ? 'cwhere' : 'where'}.${f.name}`;
  const filterKeys = [...new Set([...cols.map(whereKey), ...r.fields.filter((f) => f.kind === 'ref').map((f) => `filter.${f.name}`)])];
  filterKeys.forEach((k) => { if (query.get(k)) params[k] = query.get(k); });
  // Links made before columns had menus still narrow the list, and show on the column they belong to.
  cols.forEach((f) => {
    const key = whereKey(f);
    const kind = testKind(f);
    const old = (p) => query.get(`${p}.${f.name}`);
    if (params[key]) return;
    if (f.custom) { if (old('customhas')) params[key] = `contains:${old('customhas')}`; return; }
    if (kind === 'choice') { if (old('filter')) params[key] = `in:${old('filter')}`; return; }
    if (kind === 'text') { if (old('has')) params[key] = `contains:${old('has')}`; return; }
    const [lo, hi] = kind === 'date' ? [old('from'), old('to')] : [old('min'), old('max')];
    if (lo && hi) params[key] = `between:${lo},${hi}`; else if (lo) params[key] = `ge:${lo}`; else if (hi) params[key] = `le:${hi}`;
  });
  const filtersOnly = () => Object.fromEntries(filterKeys.filter((k) => params[k]).map((k) => [k, params[k]]));
  // Column widths are each person's own. Until someone drags one, the table fits itself to the page.
  const table = h('table', { class: 'cards', 'data-widths': r.name });
  const resetWidths = h('button', { onclick: () => { const s = sizers.get(table); if (s) s.reset(); } }, 'Reset columns');
  const drawReset = () => { resetWidths.disabled = !Object.keys((state.meta.list_widths || {})[r.name] || {}).length; };
  table.addEventListener('widths', drawReset);
  const selected = new Set();
  const bulkActions = r.actions.filter((a) => canAct(r, a) && !['email', 'pay_link', 'duplicate', 'make_recurring'].includes(a.name));
  // A few at once, one field at a time. The server checks each record just as if it were edited by hand.
  const massFields = r.can_edit && screenRight('screen', r.name) !== 'view' && (can(`${r.module}.write`) || can(`${r.module}.*`) || screenRight('screen', r.name) === 'full') ? r.fields.filter((f) => !f.readonly && ['ref', 'enum', 'bool', 'date'].includes(f.kind) && !f.name.endsWith('_currency') && f.name !== 'status') : [];
  const canBulk = (bulkActions.length > 0 && r.fields.some((f) => f.name === 'status')) || massFields.length > 0;
  const limit = 50;
  const tbody = h('tbody');
  const bulkBar = h('div', { class: 'toolbar bulk-bar' });
  const allBox = canBulk ? h('input', { type: 'checkbox', 'aria-label': 'Select all on this page', onchange: (e) => {
    tbody.querySelectorAll('input.pick').forEach((box) => { box.checked = e.target.checked; if (e.target.checked) selected.add(box.value); else selected.delete(box.value); });
    drawBulk();
  } }) : null;
  const menuButtons = new Map();
  const menuButton = (f) => { const b = h('button', { type: 'button', class: 'col-menu', 'aria-haspopup': 'dialog', 'aria-expanded': 'false', onclick: (e) => { e.stopPropagation(); openColumn(f, b); } }, funnel()); menuButtons.set(f.name, b); return b; };
  const sortBy = (f, dir) => { update({ sort: f.name, dir, offset: 0 }); drawSort(); };
  const head = h('tr', {}, canBulk ? h('th', { class: 'pick-col' }, allBox) : null, cols.map((f) => {
    const inside = NUMERIC.has(f.kind) ? [menuButton(f), h('span', { class: 'th-label' }, f.label)] : [h('span', { class: 'th-label' }, f.label), menuButton(f)];
    if (f.custom) return h('th', { class: 'has-menu' + (NUMERIC.has(f.kind) ? ' n' : ''), scope: 'col', 'data-col': f.name }, inside);
    return h('th', { 'data-col': f.name, class: 'has-menu sort' + (NUMERIC.has(f.kind) ? ' n' : ''), scope: 'col',
      onclick: () => { const now = sortNow(); sortBy(f, now.col === f.name && now.dir === 'asc' ? 'desc' : 'asc'); } }, inside);
  }));
  // What the list is in order of, whether someone chose it or it's the list's usual order, so the arrow is always telling the truth.
  const sortNow = () => {
    if (params.sort) return { col: params.sort, dir: params.dir === 'desc' ? 'desc' : 'asc' };
    const [col, dir] = (r.order || '').split(',')[0].trim().split(/\s+/);
    return { col, dir: dir === 'desc' ? 'desc' : 'asc' };
  };
  const drawSort = () => {
    const now = sortNow();
    head.querySelectorAll('th[data-col]').forEach((th) => {
      const on = th.dataset.col === now.col;
      th.classList.toggle('sorted', on);
      th.classList.toggle('asc', on && now.dir === 'asc');
      if (th.classList.contains('sort')) th.setAttribute('aria-sort', on ? (now.dir === 'asc' ? 'ascending' : 'descending') : 'none');
    });
  };
  drawSort();
  // Each heading has a menu: which way to sort, and one test to narrow the list by.
  const choicesOf = (f) => (f.kind === 'bool' ? [['true', 'Yes'], ['false', 'No']] : (f.options || []).map((o) => [o, nice(o)]));
  // What a column is narrowed by, in words.
  const describe = (f) => describeTest(testKind(f), params[whereKey(f)], choicesOf(f), testKind(f) === 'date' ? fmtDate : null);
  const drawFilters = () => {
    cols.forEach((f) => drawMenuButton(menuButtons.get(f.name), f.label, describe(f)));
    clearFilters.disabled = !Object.keys(filtersOnly()).length;
    phoneFilters.textContent = cols.some(describe) ? `Filters (${cols.filter(describe).length})` : 'Filters';
  };
  const openColumn = (f, anchor) => popover(anchor, `${f.label}: sort and filter`, (close) => {
    const now = sortNow();
    return columnForm(close, { label: f.label, kind: testKind(f), choices: choicesOf(f), value: params[whereKey(f)], sorted: now.col === f.name ? now.dir : null,
      onSort: f.custom ? null : (dir) => sortBy(f, dir),
      onSet: (v) => { if (v) params[whereKey(f)] = v; else delete params[whereKey(f)]; update({ offset: 0 }); drawFilters(); } });
  });
  // On a phone the headings aren't shown, so the same menus are reached from one button.
  const phoneFilters = h('button', { type: 'button', class: 'phone-filters', 'aria-haspopup': 'dialog', 'aria-expanded': 'false', onclick: () => popover(phoneFilters, 'Filters', () => [
    h('div', { class: 'col-pop-title' }, 'Filters'),
    h('div', { class: 'col-pop-list' }, cols.map((f) => h('button', { type: 'button', onclick: () => openColumn(f, phoneFilters) }, h('span', {}, f.label), h('span', { class: 'muted' }, describe(f) || 'Any')))),
  ]) }, 'Filters');
  const clearFilters = h('button', { onclick: () => { filterKeys.forEach((k) => { delete params[k]; }); update({ offset: 0 }); drawFilters(); } }, 'Clear filters');
  drawFilters();
  const info = h('span', {}, '');
  const prev = h('button', { class: 'mini', onclick: () => update({ offset: Math.max(0, params.offset - limit) }) }, 'Previous');
  const next = h('button', { class: 'mini', onclick: () => update({ offset: params.offset + limit }) }, 'Next');
  const update = (o) => { Object.assign(params, o); selected.clear(); history.replaceState(null, '', `#/r/${r.name}` + qs({ q: params.q, sort: params.sort, dir: params.dir, offset: params.offset || '', ...filtersOnly() })); load(); };
  let rowsNow = [];
  let loads = 0;
  const nameOfRow = (row) => row.number || row.code || row.sku || row.name || row.id;
  // Each record is done on its own: one that is refused does not stop the rest, and says why.
  const runBulk = (a) => guard(async () => {
    const ids = [...selected];
    const vals = {};
    a.params.forEach((p) => { vals[p.name] = defaultValue(p); });
    const go2 = await dialog(`${a.label}: ${ids.length} selected`, () => [a.confirm ? h('div', {}, a.confirm) : null, h('div', {}, `Runs on each one in turn. Any that are refused are listed afterwards.`), a.params.map((p) => field(p, vals, false))], a.label, async () => true);
    if (!go2) return;
    let done = 0;
    const refused = [];
    for (const id of ids) {
      try { await api('POST', `/r/${r.name}/${id}/actions/${a.name}`, vals); done += 1; } catch (e) {
        const row = rowsNow.find((x) => x.id === id);
        refused.push(`${row ? nameOfRow(row) : id}: ${e.message}`);
      }
    }
    selected.clear();
    await load();
    setMsg(refused.length ? `${done} done, ${refused.length} refused. ${refused.slice(0, 3).join(' ')}${refused.length > 3 ? ' And others.' : ''}` : `${done} done.`, refused.length ? 'error' : 'ok');
  });
  const runMass = guard(async () => {
    const ids = [...selected];
    const pick = { field: massFields[0].name, value: '' };
    const box = h('div', {});
    const drawValue = () => { const f = massFields.find((x) => x.name === pick.field); pick.value = f.kind === 'bool' ? false : ''; box.replaceChildren(field({ ...f, name: 'value', required: false }, pick, false)); };
    drawValue();
    const ok = await dialog(`Change a field: ${ids.length} selected`, () => [
      h('div', { class: 'field' }, h('label', {}, 'Field'), h('select', { 'aria-label': 'Field to change', onchange: (e) => { pick.field = e.target.value; drawValue(); } }, massFields.map((f) => h('option', { value: f.name }, f.label)))),
      box,
    ], 'Change them');
    if (!ok) return;
    let done = 0;
    const refused = [];
    for (const id of ids) {
      try { await api('PUT', `/r/${r.name}/${id}`, { [pick.field]: pick.value === '' ? null : pick.value }); done += 1; } catch (e) {
        const row = rowsNow.find((x) => x.id === id);
        refused.push(`${row ? nameOfRow(row) : id}: ${e.message}`);
      }
    }
    selected.clear();
    await load();
    setMsg(refused.length ? `${done} changed, ${refused.length} refused. ${refused.slice(0, 3).join(' ')}${refused.length > 3 ? ' And others.' : ''}` : `${done} changed.`, refused.length ? 'error' : 'ok');
  });
  const drawBulk = () => {
    const rows = rowsNow.filter((x) => selected.has(x.id));
    const fit = bulkActions.filter((a) => rows.length && rows.some((x) => (!a.when.length || a.when.includes(x.status)) && actionFits(a, x)));
    bulkBar.replaceChildren(h('span', { class: 'muted' }, selected.size ? `${selected.size} selected` : 'Select rows to act on several at once'), ...fit.map((a) => h('button', { class: 'mini', onclick: runBulk(a) }, a.label)), ...(selected.size && massFields.length ? [h('button', { class: 'mini', onclick: runMass }, 'Change a field')] : []));
  };
  const load = guard(async () => {
    const mine = ++loads;
    const d = await api('GET', `/r/${r.name}` + qs({ q: params.q, sort: params.sort, dir: params.dir, limit, offset: params.offset, ...filtersOnly() }));
    if (mine !== loads) return; // A later search has been asked since.
    rowsNow = d.rows;
    if (allBox) allBox.checked = false;
    tbody.replaceChildren(...d.rows.map((row) => {
      return h('tr', { class: 'link', tabindex: 0, onclick: () => go(`#/r/${r.name}/${row.id}`), onkeydown: (e) => { if (e.key === 'Enter' && e.target.tagName !== 'INPUT') go(`#/r/${r.name}/${row.id}`); } },
        canBulk ? h('td', { class: 'pick-col', onclick: (e) => e.stopPropagation() }, h('input', { type: 'checkbox', class: 'pick', value: row.id, 'aria-label': `Select ${nameOfRow(row)}`, checked: selected.has(row.id), onchange: (e) => { if (e.target.checked) selected.add(row.id); else selected.delete(row.id); drawBulk(); } })) : null,
        cols.map((f, i) => h('td', { class: NUMERIC.has(f.kind) ? 'n' : '', 'data-label': f.label }, listCell(r, f, row, i === 0))));
    }));
    if (canBulk) drawBulk();
    if (!d.rows.length) {
      tbody.append(h('tr', {}, h('td', { colspan: cols.length + (canBulk ? 1 : 0) }, h('div', { class: 'empty' },
        params.q || Object.keys(filtersOnly()).length ? 'Nothing matches that.' : (r.can_create && canRes(r, 'write') ? `No ${r.title.toLowerCase()} yet. Choose New to add the first one.` : `No ${r.title.toLowerCase()} yet.`)))));
    }
    const end = params.offset + d.rows.length;
    info.textContent = d.total ? `${params.offset + 1}-${end} of ${d.total}` : '0';
    prev.disabled = params.offset === 0;
    next.disabled = end >= d.total;
  });
  const search = h('input', { type: 'search', placeholder: `Search ${r.title.toLowerCase()}`, 'aria-label': 'Search', value: params.q });
  let t; search.addEventListener('input', () => { clearTimeout(t); t = setTimeout(() => update({ q: search.value, offset: 0 }), 220); });
  const importFile = h('input', { type: 'file', accept: '.csv,text/csv', hidden: true, onchange: guard(async (e) => {
    const f = e.target.files[0]; if (!f) return;
    const text = await f.text(); e.target.value = '';
    const d = await api('POST', `/r/${r.name}/import`, undefined, text);
    setMsg(`Imported ${d.imported} ${r.title.toLowerCase()}.`, 'ok'); load();
  }) });
  // A collection action can belong to one company setting, like leaving cash accounting: shown only while it holds.
  const applies = (a) => (a.when || []).every((w) => { const [k, v] = w.split(':'); return String(state.meta[k]) === v; });
  const collection = r.collection_actions.filter((a) => canAct(r, a) && applies(a)).map((a) => h('button', { onclick: guard(async () => {
    const d = await runAction(r, a);
    if (!d) return;
    if (a.when?.length) { await loadSession(); await render(); } else load();
    setMsg(d.message || 'Done.', 'ok');
  }) }, a.label));
  table.append(h('thead', {}, head), tbody);
  drawReset();
  const toolbar = h('div', { class: 'toolbar' }, search, phoneFilters, clearFilters, resetWidths, h('div', { class: 'grow' }), collection,
    r.importable && canRes(r, 'write') ? [importFile, h('button', { onclick: () => importFile.click(), title: 'Import from a CSV file with a heading row' }, 'Import')] : null,
    h('button', { onclick: guard(() => download(`/r/${r.name}/export.csv` + qs({ q: params.q, ...filtersOnly() }))), title: 'Download this list, with its filters, to open in a spreadsheet' }, 'Export CSV'));
  const actions = [r.can_create && canRes(r, 'write') ? h('button', { class: 'primary', onclick: () => go(`#/r/${r.name}/new`) }, 'New') : null];
  // Fetched before the page is drawn, so the list never moves down to make room for it.
  const owedToken = renderToken;
  const owed = SETTLED.has(r.name) ? await api('GET', `/outstanding/${r.name}`).catch(() => null) : null;
  if (owedToken !== renderToken) return;
  shell([owed ? owedPanel(r, owed) : null, toolbar, canBulk ? bulkBar : null, h('div', { class: 'panel' }, h('div', { class: 'table-wrap' }, table), h('div', { class: 'pager' }, info, prev, next))], { title: r.title, actions });
  load();
}

// ---------- record screen
// Where a record is in the company's own workflow, and where it can go next. Takes the same space while it loads, so nothing below jumps.
function stagePanel(r, id) {
  const row = h('div', { class: 'stage-row' }, h('span', { class: 'muted' }, 'Stage'));
  const load = guard(async () => {
    const d = await api('GET', `/workflow/${r.name}/${id}`);
    if (!d.stage) { row.replaceChildren(); return; }
    row.replaceChildren(
      h('ol', { class: 'stages' }, d.stages.map((s) => h('li', { class: s === d.stage ? 'on' : '', 'aria-current': s === d.stage ? 'step' : null }, s))),
      h('span', { class: 'stage-moves' }, d.moves.map((m) => h('button', { onclick: guard(async () => { await api('POST', `/workflow/${r.name}/${id}`, { transition_id: m.id }); setMsg(`Moved to ${m.to}.`, 'ok'); load(); }) }, m.label))));
  });
  load();
  return h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, row));
}

// The canvas: drag a stage to place it, and drag from a stage's dot to another stage to draw a move. Clicking a move offers to remove it.
// Everything here can also be done without a mouse, through the stages above and the Workflow moves screen.
function workflowDiagram(rec) {
  const box = h('div', { class: 'panel-body' }, 'Loading');
  const NS = 'http://www.w3.org/2000/svg';
  const el = (tag, attrs, text) => { const e = document.createElementNS(NS, tag); Object.entries(attrs || {}).forEach(([k, v]) => e.setAttribute(k, v)); if (text != null) e.textContent = text; return e; };
  const W = 150, H = 44;
  const load = guard(async () => {
    const row = await api('GET', `/r/workflows/${rec.id}`);
    const stages = (row.lines || []).filter((s) => s.id);
    const moves = (await api('GET', `/r/workflow_transitions?filter.workflow_id=${rec.id}&limit=200`)).rows;
    if (!stages.length) { box.replaceChildren('Add stages above, save, and they appear here to arrange.'); return; }
    // Stages nobody has placed line up left to right.
    const place = new Map(stages.map((s, i) => [s.id, { x: s.x ?? 30 + i * 270, y: s.y ?? 120 }]));
    const height = () => Math.max(300, ...[...place.values()].map((p) => p.y + H + 60));
    const width = () => Math.max(900, ...[...place.values()].map((p) => p.x + W + 40));
    const svg = el('svg', { class: 'flow canvas', role: 'group', 'aria-label': `${rec.name} workflow` });
    const defs = el('defs');
    const marker = el('marker', { id: 'flow-head', viewBox: '0 0 8 8', refX: '7', refY: '4', markerWidth: '7', markerHeight: '7', orient: 'auto' });
    marker.append(el('path', { d: 'M0 0L8 4L0 8Z', fill: 'currentColor' }));
    defs.append(marker);
    const lines = el('g'), nodes = el('g'), rubber = el('path', { class: 'flow-rubber', fill: 'none', 'marker-end': 'url(#flow-head)', visibility: 'hidden' });
    svg.append(defs, lines, nodes, rubber);
    const toSvg = (e) => { const m = svg.getScreenCTM().inverse(); return new DOMPoint(e.clientX, e.clientY).matrixTransform(m); };
    const edge = (from, to) => {
      // Leaves each box on the side that faces the other.
      const a = { x: from.x + W / 2, y: from.y + H / 2 }, b = { x: to.x + W / 2, y: to.y + H / 2 };
      const dx = b.x - a.x, dy = b.y - a.y;
      const clip = (c, sx, sy) => { const t = Math.min(sx ? W / 2 / Math.abs(sx) : 1e9, sy ? H / 2 / Math.abs(sy) : 1e9); return { x: c.x + sx * t, y: c.y + sy * t }; };
      return [clip(a, dx, dy), clip(b, -dx, -dy)];
    };
    const drawLines = () => {
      svg.setAttribute('viewBox', `0 0 ${width()} ${height()}`);
      lines.replaceChildren();
      const seen = new Map();
      moves.forEach((m) => {
        const a = place.get(m.from_state), b = place.get(m.to_state);
        if (!a || !b) return;
        const [s, e] = edge(a, b);
        // Moves between the same two stages bow apart, so both can be read and clicked.
        const key = [m.from_state, m.to_state].sort().join('-');
        const n = seen.get(key) || 0; seen.set(key, n + 1);
        const mx = (s.x + e.x) / 2, my = (s.y + e.y) / 2;
        const len = Math.hypot(e.x - s.x, e.y - s.y) || 1;
        // A move that passes other stages arcs well clear of them.
        const bow = 22 + n * 24 + (len > W + 200 ? 90 : 0);
        const cx = mx - ((e.y - s.y) / len) * bow, cy = my + ((e.x - s.x) / len) * bow;
        const lx = (s.x + 2 * cx + e.x) / 4, ly = (s.y + 2 * cy + e.y) / 4;
        const g = el('g', { class: 'flow-move', tabindex: '0', role: 'button', 'aria-label': `Remove the move ${m.label}` });
        const remove = guard(async () => {
          const ok = await dialog('Remove this move?', () => [h('div', {}, `${m.label} will no longer be offered.`)], 'Remove', async () => { await api('DELETE', `/r/workflow_transitions/${m.id}`); return true; });
          if (ok) load();
        });
        g.addEventListener('click', remove);
        g.addEventListener('keydown', (ev) => { if (ev.key === 'Enter' || ev.key === ' ') { ev.preventDefault(); remove(); } });
        g.append(el('path', { d: `M${s.x} ${s.y}Q${cx} ${cy} ${e.x} ${e.y}`, fill: 'none', class: 'flow-hit' }));
        g.append(el('path', { d: `M${s.x} ${s.y}Q${cx} ${cy} ${e.x} ${e.y}`, fill: 'none', stroke: 'currentColor', 'stroke-width': '1.4', 'marker-end': 'url(#flow-head)', class: 'flow-line' }));
        const label = el('text', { x: lx, y: ly + 4, 'text-anchor': 'middle', class: 'flow-label' }, m.label);
        g.append(label);
        lines.append(g);
      });
    };
    const save = guard(async () => { await api('PUT', `/workflow-layout/${rec.id}`, [...place].map(([id, p]) => ({ id, x: Math.round(p.x), y: Math.round(p.y) }))); });
    const nodeOf = new Map();
    const position = (id) => { const p = place.get(id); nodeOf.get(id).setAttribute('transform', `translate(${p.x} ${p.y})`); };
    stages.forEach((s) => {
      const g = el('g', { class: 'flow-node', 'data-stage': s.name, tabindex: '0', role: 'img', 'aria-label': s.name });
      g.append(el('rect', { width: W, height: H, rx: 6, class: 'flow-box' }));
      g.append(el('text', { x: W / 2, y: H / 2 + 5, 'text-anchor': 'middle', class: 'flow-name' }, s.name));
      const dot = el('circle', { cx: W, cy: H / 2, r: 7, class: 'flow-dot', 'aria-hidden': 'true' });
      g.append(dot);
      nodes.append(g);
      nodeOf.set(s.id, g);
      position(s.id);
      // Dragging the box moves it.
      g.addEventListener('pointerdown', (e) => {
        if (e.target === dot) return;
        e.preventDefault();
        const start = toSvg(e), from = { ...place.get(s.id) };
        const move = (ev) => { const p = toSvg(ev); place.set(s.id, { x: Math.max(0, from.x + p.x - start.x), y: Math.max(0, from.y + p.y - start.y) }); position(s.id); drawLines(); };
        const up = () => { window.removeEventListener('pointermove', move); window.removeEventListener('pointerup', up); const p = place.get(s.id); if (p.x !== from.x || p.y !== from.y) save(); };
        window.addEventListener('pointermove', move);
        window.addEventListener('pointerup', up);
      });
      // Arrow keys move it too.
      g.addEventListener('keydown', (e) => {
        const step = { ArrowLeft: [-10, 0], ArrowRight: [10, 0], ArrowUp: [0, -10], ArrowDown: [0, 10] }[e.key];
        if (!step) return;
        e.preventDefault();
        const p = place.get(s.id);
        place.set(s.id, { x: Math.max(0, p.x + step[0]), y: Math.max(0, p.y + step[1]) });
        position(s.id); drawLines(); save();
      });
      // Dragging the dot draws a new move.
      dot.addEventListener('pointerdown', (e) => {
        e.preventDefault(); e.stopPropagation();
        const here = place.get(s.id);
        const sx = here.x + W, sy = here.y + H / 2;
        rubber.setAttribute('visibility', 'visible');
        const move = (ev) => { const p = toSvg(ev); rubber.setAttribute('d', `M${sx} ${sy}L${p.x} ${p.y}`); };
        const up = guard(async (ev) => {
          window.removeEventListener('pointermove', move);
          window.removeEventListener('pointerup', up);
          rubber.setAttribute('visibility', 'hidden');
          const p = toSvg(ev);
          const target = stages.find((t) => { const q = place.get(t.id); return t.id !== s.id && p.x >= q.x && p.x <= q.x + W && p.y >= q.y && p.y <= q.y + H; });
          if (!target) return;
          const v = { label: `To ${target.name}` };
          const made = await dialog(`${s.name} to ${target.name}`, () => [field({ name: 'label', label: 'Button says', kind: 'text' }, v, false)], 'Add move', async () => {
            await api('POST', '/r/workflow_transitions', { workflow_id: rec.id, from_state: s.id, to_state: target.id, label: v.label });
            return true;
          });
          if (made) load();
        });
        window.addEventListener('pointermove', move);
        window.addEventListener('pointerup', up);
      });
    });
    drawLines();
    box.replaceChildren(h('div', { class: 'table-wrap' }, svg), h('p', { class: 'muted flow-help' }, 'Drag a stage to place it, or use the arrow keys. Drag from its dot to another stage to add a move. Click a move to remove it.'));
  });
  load();
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'The flow')), box);
}

async function recordScreen(r, id) {
  const isNew = id === 'new';
  const started = renderToken;
  const rec = isNew ? {} : await api('GET', `/r/${r.name}/${id}`);
  if (started !== renderToken) return; // The user has moved on: never draw over the newer screen.
  if (isNew) {
    r.fields.forEach((f) => { const d = defaultValue(f); if (d !== '' && !f.readonly) rec[f.name] = d; });
    // A reference filled in for them needs its name to show, not just its id.
    await Promise.all(r.fields.filter((f) => f.kind === 'ref' && rec[f.name] && f.target !== 'currencies').map(async (f) => { rec[`${f.name}__label`] = await resolveLabel(f.target, rec[f.name]); }));
    if (r.lines) rec.lines = [];
  }
  // A bill read from a document: what was found goes in, to be checked, and the document is attached when it is created.
  const fromDoc = isNew && state.prefill && state.prefill.res === r.name && state.prefill.read ? state.prefill : null;
  // A record Ask Keelson drafted: what it filled in goes in, marked, with each doubt it has, for them to check.
  const fromAsk = isNew && state.prefill && state.prefill.res === r.name && state.prefill.draft ? state.prefill.draft : null;
  state.prefill = null;
  if (fromDoc) {
    Object.assign(rec, fromDoc.read.fields);
    if (r.lines) rec.lines = fromDoc.read.lines.map((l) => ({ ...l }));
  }
  const review = fromAsk ? draftReview(fromAsk) : null;
  if (fromAsk) {
    Object.assign(rec, fromAsk.fields);
    if (r.lines) rec.lines = fromAsk.lines.map((l) => ({ ...l }));
    review.lines = (rec.lines || []).slice();
    // What picking each record by hand fills in, like an item's price and tax, so the draft is checked as it will be saved.
    await fillFromPicks(r.fields, rec);
    if (r.lines) for (const l of rec.lines) await fillFromPicks(r.lines.fields, l, moneyOf(rec));
    if (started !== renderToken) return;
  }
  const readNames = new Set(fromDoc ? fromDoc.read.found.map((x) => x.field) : []);
  const writable = canRes(r, 'write');
  const statusOk = !rec.status || !r.edit_when.length || r.edit_when.includes(rec.status);
  const editable = writable && statusOk && (isNew ? r.can_create : r.can_edit);
  const lockStatus = !!(r.edit_when.length);
  const dirty = () => { state.dirty = true; if (review) review.refresh(rec); if (saveBtn) saveBtn.disabled = !!(review && review.blocked(rec)); };

  let syncLines = () => {};
  const helper = r.name === 'email_templates' ? templateHelper(rec) : null;
  const onHeaderChange = (f, v) => {
    if (review && f) review.changed(f.name, null);
    dirty();
    syncLines();
    if (helper && f && f.name === 'resource') helper.refresh();
    // A template's wording follows it between formatted and plain text, keeping its words, and the editor changes to suit.
    if (helper && f && f.name === 'format' && helper.body) {
      const b = helper.body;
      if (v === 'plain' && /<(h[1-4]|ul|ol|b|strong|i|em|u|s|a|blockquote|table|img|hr|span)\b/i.test(rec.body || '') && !confirm('Plain text keeps the words but not the headings, bold, lists or links. Carry on?')) {
        rec.format = 'formatted';
        const pick = document.querySelector('select[aria-label="Sent as"]');
        if (pick) pick.value = 'formatted';
        return;
      }
      rec.body = v === 'plain' ? htmlToText(rec.body || '') : textToHtml(rec.body || '');
      const next = field(b.f, rec, b.disabled, onHeaderChange, { rich: v !== 'plain' });
      b.box.replaceWith(next);
      b.box = next;
    }
    if (f && (f.name === 'currency' || ((f.name === 'rate' || f.name === 'date') && itemMoney().currency))) repriceLines();
    if (f && ['name', 'email', 'phone'].includes(f.name)) checkSimilar();
    // The pay date and how often people are paid decide the tax year and the period, so they can't drift apart while a
    // run is being set up. Only for a tax year that starts on 6 April.
    if (r.name === 'pay_runs' && f && ['pay_date', 'periods_per_year'].includes(f.name) && rec.pay_date && /-04-06$/.test(rec.tax_year_start || '')) {
      const due = payPeriod(rec.pay_date, Number(rec.periods_per_year) || 12);
      for (const [name, value] of Object.entries(due)) {
        const old = boxes.get(name);
        if (rec[name] === value || !old) continue;
        rec[name] = value;
        const next = field(r.fields.find((x) => x.name === name), rec, !editable, onHeaderChange);
        old.replaceWith(next);
        boxes.set(name, next);
      }
    }
  };
  // Only ever a warning, in its own spot so nothing on the form moves.
  const similarNote = h('div', { class: 'when similar-note', 'aria-live': 'polite' });
  const checkSimilar = guard(async () => {
    if (!isNew || !['customers', 'vendors', 'contacts', 'leads'].includes(r.name)) return;
    const d = await api('GET', `/similar/${r.name}` + qs({ name: rec.name, email: rec.email, phone: rec.phone }));
    similarNote.replaceChildren(...(d.rows.length ? ['Already on file: ', ...d.rows.flatMap((x, i) => [i ? ', ' : '', h('a', { href: `#/r/${r.name}/${x.id}` }, x.name)])] : []));
  });
  const isDoc = !!r.lines && r.fields.some((f) => f.name === 'total');
  const grid = h('div', { class: 'form-grid' + (isDoc ? ' doc-grid' : '') });
  const pickerFor = (f) => {
    if (['ar_invoices', 'ap_bills'].includes(f.target)) return () => ({ open: 1, party: rec.party_id });
    if (f.target === 'customer_sites') return () => ({ party: rec.party_id });
    // An item's price and cost are in the company's own currency, so a document in another asks for them in that.
    if (f.target === 'items' && inOther()) return itemMoney;
    return undefined;
  };
  const inOther = () => r.fields.some((x) => x.name === 'currency');
  const itemMoney = () => moneyOf(rec);
  // What choosing an item filled in as its price, so a change of currency can put right the ones nobody has touched.
  const priced = new WeakMap();
  const lineRedraw = new WeakMap();
  const repriceLines = guard(async () => {
    for (const line of rec.lines || []) {
      const was = priced.get(line);
      if (!was || line[was.to] !== was.value) continue;
      const { rows } = await api('GET', '/r/items/lookup' + qs({ id: was.item, ...itemMoney() }));
      if (!rows[0] || line[was.to] !== was.value) continue;
      line[was.to] = rows[0][was.from];
      priced.set(line, { ...was, value: line[was.to] });
      if ('amount' in line) line.amount = (Number(line.qty) || 0) * (Number(line[was.to]) || 0);
      lineRedraw.get(line)?.();
    }
  });
  // The fields most people need, with the rest a click away. Anything that has a value stays in sight.
  const extraGrid = h('div', { class: 'form-grid' });
  const isSet = (v) => v != null && v !== '' && v !== false && Number(v) !== 0;
  const boxes = new Map();
  // Choosing one record can fill in others on the form, as a pay group does its frequency and bank account.
  const fillHeader = guard(async (fld, picked) => {
    for (const [to, from] of fld.fill) {
      const target = r.fields.find((x) => x.name === to);
      // A customer or vendor with no currency of their own deals in the company's.
      const value = picked[from] ?? (to === 'currency' ? state.me.tenant.base_currency : null);
      if (!target || value == null || rec[to] === value) continue;
      rec[to] = value;
      if (target.kind === 'ref') rec[`${to}__label`] = target.target === 'currencies' ? value : await resolveLabel(target.target, value);
      onHeaderChange(target, value);
      const old = boxes.get(to);
      if (!old) continue;
      const next = field(target, rec, !editable || target.readonly, onHeaderChange, { pickerParams: pickerFor(target), onFill: fillHeader });
      old.replaceWith(next);
      boxes.set(to, next);
    }
  });
  r.fields.forEach((f) => {
    if (f.name === 'status' && lockStatus) return;
    if (isNew && f.readonly) return;
    if (['subtotal', 'tax_total', 'total'].includes(f.name)) return;
    if (f.name === 'open_balance' && rec.status === 'draft') return;
    // A document's title already says its number, and its figures have their own place beside the details.
    if (isDoc && !isNew && (f.name === 'number' || f.name === 'open_balance')) return;
    if (isDoc && !editable && f.name === 'doc_type' && rec.doc_type === 'invoice') return;
    const quiet = isDoc && !isSet(rec[f.name]) && (f.kind === 'longtext' || !editable);
    const target = quiet || (f.more && !(f.name !== 'rate' && isSet(rec[f.name]))) ? extraGrid : grid;
    const rich = !!helper && f.name === 'body' && rec.format !== 'plain';
    const box = field(f, rec, !editable || f.readonly, onHeaderChange, { pickerParams: pickerFor(f), rich, onFill: fillHeader });
    boxes.set(f.name, box);
    if (helper && f.name === 'body') helper.body = { box, f, disabled: !editable || f.readonly };
    if (readNames.has(f.name)) box.classList.add('was-read');
    if (review) review.mark(box, f.name, null);
    target.append(box);
  });
  const moreDetails = extraGrid.children.length ? h('details', { class: 'more-details' }, h('summary', {}, 'More details'), extraGrid) : null;

  rec.custom ??= {};
  customFields(r).forEach((f) => grid.append(field(f, rec.custom, !editable, onHeaderChange)));

  // Lines
  let linesPanel = null;
  if (r.lines) {
    const L = r.lines;
    // A figure the system fills in only takes up a column once a line has one.
    const cols = L.fields.filter((f) => !f.readonly || rec.lines.some((l) => l[f.name] != null));
    const lineEditable = editable;
    // How much room a column of lines asks for, by what it holds.
    const firstRef = cols.find((f) => f.kind === 'ref');
    const lineCol = (f) => (f === firstRef || ['description', 'name', 'notes', 'label'].includes(f.name) ? 'wide-col' : NUMERIC.has(f.kind) ? 'fig-col' : f.kind === 'bool' ? 'tick-col' : f.kind === 'date' ? 'day-col' : f.kind === 'ref' || f.kind === 'enum' ? 'pick-one-col' : 'short-col');
    const tbody = h('tbody');
    const row = (line) => {
      const inputs = {};
      const tr = h('tr');
      // Redrawn a moment after choosing an item, when someone may already be typing in the next box, so it stays with them.
      const redraw = () => {
        const at = [...tr.cells].findIndex((td) => td.contains(document.activeElement));
        const typing = at >= 0 && document.activeElement.matches('input:not([role=combobox]):not([type=checkbox])');
        const nr = row(line);
        tr.replaceWith(nr);
        const box = typing && nr.cells[at] && nr.cells[at].querySelector('input');
        if (box) { box.focus(); if (box.type === 'text') box.setSelectionRange(box.value.length, box.value.length); }
      };
      lineRedraw.set(line, redraw);
      cols.forEach((f) => {
        const dis = !lineEditable || f.readonly;
        const node = fieldInput(f, line, dis, () => {
          if (review) review.changed(f.name, line);
          dirty();
          // A price is per unit, so changing the unit clears it for the server to work out again.
          if (f.name === 'uom' && 'unit_price' in line) { line.unit_price = null; if (inputs.unit_price) inputs.unit_price.value = ''; }
          if (inputs.amount && (f.name === 'qty' || f.name === 'unit_price')) {
            const a = (Number(line.qty) || 0) * (Number(line.unit_price) || 0);
            line.amount = a;
            inputs.amount.value = money(a, rec.currency);
          }
        }, { pickerParams: pickerFor(f), onFill: (fld, picked) => {
          for (const [to, from] of fld.fill) {
            if (picked[from] !== undefined && picked[from] !== null) { line[to] = picked[from]; if (to.endsWith('_id')) line[to + '__label'] = null; }
            // No rate to work it out at: blank, for the price to be typed, and not the last item's.
            else if (from === 'sale_price' || from === 'last_cost') line[to] = null;
            if (from === 'sale_price' || from === 'last_cost') priced.set(line, { to, from, item: picked.id, value: line[to] });
          }
          if ('qty' in line && 'unit_price' in line) line.amount = (Number(line.qty) || 0) * (Number(line.unit_price) || 0);
          if (fld.fill.some(([to]) => to === 'tax_code_id') && picked.tax_code_id) { resolveLabel('tax_codes', picked.tax_code_id).then((lbl) => { line.tax_code_id__label = lbl; redraw(); }); }
          else redraw();
        } });
        // Money that can't be typed into reads as money, like the amount.
        if (f.name === 'amount' || f.name === 'tax_amount' || (dis && f.kind === 'money' && line[f.name] != null)) { node.value = money(line[f.name], rec.currency); }
        inputs[f.name] = node;
        const cell = h('td', { class: lineCol(f), 'data-label': f.label }, node);
        if (review) review.mark(cell, f.name, line);
        tr.append(cell);
      });
      if (lineEditable && L.whole) tr.append(h('td', { class: 'del' }));
      else if (lineEditable) tr.append(h('td', { class: 'del' }, h('button', { class: 'mini', type: 'button', 'aria-label': 'Remove line', onclick: () => { rec.lines.splice(rec.lines.indexOf(line), 1); tr.remove(); dirty(); } }, '×')));
      return tr;
    };
    rec.lines.forEach((l) => tbody.append(row(l)));
    const addLine = () => {
      const l = {};
      cols.forEach((f) => { if (f.default) l[f.name] = defaultValue(f); });
      rec.lines.push(l);
      const tr = row(l);
      tbody.append(tr);
      dirty();
      const first = tr.querySelector('input'); if (first) first.focus();
    };
    const canAdd = lineEditable && !L.fixed;
    linesPanel = h('div', { class: 'panel' },
      h('div', { class: 'panel-head' }, h('h2', {}, L.title), canAdd ? h('button', { class: 'mini', type: 'button', onclick: addLine }, 'Add line') : null),
      h('div', { class: 'table-wrap' }, h('table', { class: 'lines', 'data-widths': `lines.${r.name}` },
        h('thead', {}, h('tr', {}, cols.map((f) => h('th', { class: lineCol(f) + (NUMERIC.has(f.kind) ? ' n' : '') }, f.label)), lineEditable ? h('th', { class: 'del' }) : null)),
        tbody)));
    if (isNew && canAdd) addLine();
    // Lines that only mean something for one kind of record, such as a kit's contents.
    if (L.show_when) {
      syncLines = () => { linesPanel.hidden = rec[L.show_when[0]] !== L.show_when[1]; };
      syncLines();
    }
    state.dirty = false;
  }

  const totals = r.fields.some((f) => f.name === 'total') && !isNew
    ? h('div', { class: 'totals' }, h('div', {}, h('span', {}, 'Subtotal'), h('span', {}, money(rec.subtotal, rec.currency))), h('div', {}, h('span', {}, 'Tax'), h('span', {}, money(rec.tax_total, rec.currency))),
        h('div', { class: 'grand' }, h('span', {}, 'Total' + (rec.currency ? ' ' + rec.currency : '')), h('span', {}, money(rec.total, rec.currency)))) : null;

  // Saving
  // A line nobody has filled in is not a line. New records start with one, ready to type into.
  const payload = () => {
    const drafted = review ? { _drafted: review.record(rec) } : {};
    if (!r.lines || !rec.lines) return { ...rec, ...drafted };
    const untouched = (l) => !l.id && r.lines.fields.every((f) => {
      const v = l[f.name];
      return v == null || v === '' || (f.default && String(v) === String(defaultValue(f)));
    });
    const lines = rec.lines.filter((l) => !untouched(l) || (review && review.lines.includes(l)));
    // A payment left blank is what is being applied, which is usually the whole story.
    const fromLines = r.fields.some((f) => f.name === 'amount') && (rec.amount === '' || rec.amount == null) && lines.length ? lines.reduce((sum, l) => sum + Number(l.amount || 0), 0) : null;
    return { ...rec, lines, ...(fromLines ? { amount: fromLines.toFixed(2) } : {}), ...drafted };
  };
  const save = async () => {
    if (review && review.blocked(rec)) throw new Error('Deal with each check Ask Keelson marked before creating this.');
    if (isNew) {
      const d = await api('POST', `/r/${r.name}`, payload());
      if (r.name === 'workflows') await loadSession();
      if (fromDoc) {
        // The bill is made by now. A document that won't attach must not leave the form there, inviting a second one.
        const attached = await api('POST', `/r/${r.name}/${d.id}/attachments` + qs({ name: fromDoc.file.name }), undefined, fromDoc.file).then(() => null, (e) => e.message);
        const withIt = attached == null ? 'with the document attached' : `but the document could not be attached (${attached}), so attach it under Files`;
        const saved = await api('GET', `/r/${r.name}/${d.id}`);
        const want = fromDoc.read.total;
        state.flash = want != null && Number(saved.total) !== Number(want)
          ? [`Created, ${withIt}. The bill comes to ${money(saved.total, saved.currency)} but the document says ${money(want, saved.currency)}: check the lines and tax.`, 'error']
          : [`Created, ${withIt}.`, attached == null ? 'ok' : 'error'];
      }
      state.dirty = false;
      location.hash = `#/r/${r.name}/${d.id}`;
      return d;
    }
    const d = await api('PUT', `/r/${r.name}/${id}`, payload());
    if (r.name === 'workflows') await loadSession();
    state.dirty = false;
    return d;
  };

  // Actions: one primary slot, one save slot, then the rest. Slots hold their place across states.
  const avail = isNew ? [] : r.actions.filter((a) => (!a.when.length || a.when.includes(rec.status)) && canAct(r, a) && actionFits(a, rec));
  const primary = avail.find((a) => a.primary);
  const others = avail.filter((a) => a !== primary);
  const act = (a) => guard(async () => {
    const saved = state.dirty && editable;
    if (saved) await save();
    // Saved but then refused or thought better of: the page is drawn again, or its next save would be turned away as out of date.
    let out;
    try { out = await runAction(r, a, id, rec); } catch (e) { if (saved) await render(); throw e; }
    if (out === false) { if (saved) { await render(); setMsg('Saved.', 'ok'); } return; }
    if (out && out.redirect) { go(`#/r/${out.redirect.res}/${out.redirect.id}`); return; }
    if (a.name === 'email') { if (saved) await render(); setMsg('Email sent.', 'ok'); return; }
    if (out && out.go && out.url) { location.href = out.url; return; }
    if (out && out.message) { state.dirty = false; await render(); setMsg(out.message, 'ok'); return; }
    state.dirty = false;
    await render();
    setMsg(`${a.label}: done.`, 'ok');
  });
  var saveBtn = editable ? h('button', { disabled: !isNew, onclick: guard(async () => { await save(); if (!isNew) { await render(); setMsg('Saved.', 'ok'); } }) }, isNew ? 'Create' : 'Save') : null;
  const docLinks = !isNew ? (r.links || []).filter((l) => l.when.includes(rec.status || '') && (l.label !== 'Pro forma' || rec.doc_type === 'invoice') && (l.label !== 'EDI file' || (state.meta.features || {}).edi) && (l.label !== 'CIS statement' || rec.cis_status)).map((l) => h('a', { class: 'btn', href: l.path.replace('{id}', id), target: '_blank', rel: 'noopener' }, l.label)) : null;
  const secondary = [...others.map((a) => h('button', { onclick: act(a) }, a.label)), ...(Array.isArray(docLinks) ? docLinks : [])];
  // A long row would wrap and move the main button, so past a couple they go behind More.
  const moreMenu = secondary.length > 2 ? h('details', { class: 'more-menu', onclick: (e) => { if (e.target.closest('button, a')) e.currentTarget.open = false; } }, h('summary', { class: 'btn' }, 'More'), h('div', { class: 'more-items' }, secondary)) : null;
  const actions = [
    moreMenu || secondary,
    !isNew && r.can_delete && writable && (!r.delete_when.length || r.delete_when.includes(rec.status)) ? h('button', { class: 'danger', onclick: guard(async () => {
      const ok = await dialog(`Delete this ${r.singular.toLowerCase()}?`, () => h('div', {}, 'This cannot be undone.'), 'Delete', () => api('DELETE', `/r/${r.name}/${id}`));
      if (ok) go(`#/r/${r.name}`);
    }) }, 'Delete') : null,
    saveBtn,
    primary ? h('button', { class: 'primary', onclick: act(primary) }, primary.label) : null,
  ];
  if (isNew && saveBtn) saveBtn.classList.add('primary');
  if (review && saveBtn) { review.saveBtn = saveBtn; saveBtn.disabled = review.blocked(rec); }
  // Bills can be read from a photo or PDF of the paper one.
  const readable = isNew && editable && (r.name === 'ap_bills' || r.name === 'vendor_statements');
  if (readable) {
    const pick = h('input', { type: 'file', accept: 'application/pdf,image/*', hidden: true, onchange: guard(async (e) => {
      const file = e.target.files[0];
      if (!file) return;
      readBtn.disabled = true;
      readBtn.textContent = 'Reading\u2026';
      try {
        const read = await api('POST', `/read/${r.name}`, undefined, file);
        state.prefill = { res: r.name, file, read };
        state.dirty = false;
        await render();
      } finally { readBtn.disabled = false; readBtn.textContent = 'Read a document'; }
    }) });
    var readBtn = h('button', { type: 'button', title: `Fill this ${r.singular.toLowerCase()} in from a photo, scan or PDF of it`, onclick: () => pick.click() }, 'Read a document');
    actions.unshift(pick, readBtn);
  }

  // What matters most about a document, at the top where it's seen without scrolling past the lines.
  const settled = isNew ? null : settlement(r, rec);
  // The heading has no room for the status on a phone, so it sits with the figures there.
  const phoneStatus = () => h('div', { class: 'phone-status' }, statusTag(settled ? settled.word : rec.status));
  const docSummary = !isDoc || isNew ? null : settled ? h('div', { class: 'panel doc-summary' },
    phoneStatus(),
    h('div', { class: 'doc-figure' }, h('span', { class: 'muted' }, `${settled.credit ? 'Credit left' : 'Still to pay'}${rec.currency ? ` ${rec.currency}` : ''}`), h('strong', {}, money(rec.open_balance, rec.currency))),
    h('div', { class: 'doc-note' }, `of ${money(rec.total, rec.currency)} total`),
    settled.part ? meter(settled.share) : null,
    settled.part ? h('div', { class: 'doc-note' }, `${money(settled.total - settled.open, rec.currency)} paid or credited`) : null,
    rec.due_date && settled.open > 0 && !settled.credit ? h('div', { class: 'doc-note' }, `Due ${fmtDate(rec.due_date)}`) : null,
    settled.late > 0 ? h('div', { class: 'doc-late' }, `${settled.late} day${settled.late === 1 ? '' : 's'} overdue`) : null)
    : h('div', { class: 'panel doc-summary' }, phoneStatus(), h('div', { class: 'doc-figure' }, h('span', { class: 'muted' }, `Total${rec.currency ? ` ${rec.currency}` : ''}`), h('strong', {}, money(rec.total, rec.currency))));
  // Fetched before the page is drawn: progress and links are part of the document, and nothing shifts when they arrive.
  const relatedToken = renderToken;
  const related = isDoc && !isNew ? (await api('GET', `/r/${r.name}/${id}/related`).catch(() => ({ groups: [] }))).groups : [];
  if (relatedToken !== renderToken) return;
  const staged = (state.meta.staged || []).includes(r.name);
  const steps = isDoc && !isNew && !staged ? docSteps(r, rec, related) : null;
  const headerPanel = h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, grid, similarNote, moreDetails), steps);
  const readPanel = fromDoc ? readNotice(fromDoc) : review ? review.panel(r, rec) : null;
  const headerTitle = isNew ? `New ${r.singular.toLowerCase()}` : (rec.number || rec.code || rec.sku || rec.name || rec.subject || r.singular);
  const parts = [
    readPanel,
    docSummary ? h('div', { class: 'doc-top' }, headerPanel, docSummary) : headerPanel,
    related.length ? connectedPanel(related) : null,
    helper ? helper.panel : null,
    linesPanel, totals,
  ];
  if (!isNew && r.name === 'workflows') parts.push(workflowDiagram(rec));
  if (!isNew && r.name === 'sales_orders') parts.push(orderStockPanel(id));
  if (!isNew) parts.push(isDoc ? null : relatedPanel(r, id), activityPanel(r, id), h('div', { class: 'files-gap' }, filesPanel(r, id)));
  if (!isNew && staged) parts.unshift(stagePanel(r, id));
  shell(parts, { title: headerTitle, tag: statusTag(settled ? settled.word : rec.status || rec.stage), back: `#/r/${r.name}`, actions });
}

// What to ask for an item's price in: nothing special in the company's own currency.
const moneyOf = (rec) => (rec.currency && state.me.tenant && rec.currency !== state.me.tenant.base_currency ? { currency: rec.currency, on: rec.date, rate: rec.rate } : {});

// Fills in what choosing a record fills in by hand (a field's `fill`), for references set some other way. Only empty
// fields are filled: what was already there stays.
async function fillFromPicks(fields, obj, money = {}) {
  for (const f of fields.filter((x) => x.kind === 'ref' && x.fill && x.fill.length && obj[x.name])) {
    const d = await api('GET', `/r/${f.target}/lookup` + qs({ id: obj[f.name], ...(f.target === 'items' ? money : {}) })).catch(() => ({ rows: [] }));
    const picked = d.rows.find((x) => String(x.id) === String(obj[f.name]));
    if (!picked) continue;
    for (const [to, from] of f.fill) {
      if ((obj[to] != null && obj[to] !== '') || picked[from] == null) continue;
      obj[to] = picked[from];
      const target = fields.find((x) => x.name === to);
      if (target && target.kind === 'ref' && target.target) obj[`${to}__label`] = await resolveLabel(target.target, picked[from]);
    }
  }
}

// A form Ask Keelson filled in. It never saves anything: this keeps its doubts beside the form, marks what it filled
// in, and keeps Create off until each doubt marked Stop is changed or confirmed. A stop on a line is settled by changing
// that line or removing it.
function draftReview(draft) {
  const checks = draft.checks.map((c, i) => ({ ...c, i, done: null }));
  const filled = new Set(draft.filled || []);
  const rv = { lines: [], saveBtn: null, body: null };
  const lineOf = (c) => (c.line == null ? null : rv.lines[c.line]);
  const open = (rec) => checks.filter((c) => c.level === 'stop' && !c.done && !(c.line != null && !(rec.lines || []).includes(lineOf(c))));
  rv.blocked = (rec) => open(rec).length > 0;
  rv.changed = (field, line) => {
    checks.forEach((c) => {
      if (c.done || c.level !== 'stop') return;
      const here = line ? lineOf(c) === line : c.line == null;
      if (here && (c.field === field || (line && c.field == null))) c.done = 'changed';
    });
  };
  rv.mark = (box, field, line) => {
    const mine = checks.filter((c) => c.field === field && (line ? lineOf(c) === line : c.line == null));
    if (!line && filled.has(field)) box.classList.add('was-drafted');
    if (line && rv.lines.includes(line) && (draft.lines[rv.lines.indexOf(line)] || {})[field] != null) box.classList.add('was-drafted');
    if (mine.some((c) => c.level === 'stop')) { box.classList.add('needs-check'); rv.marked.push({ box, mine }); }
  };
  rv.marked = [];
  rv.record = (rec) => ({ request: draft.request, confirmed: checks.filter((c) => c.done === 'confirmed').map((c) => c.says), changed: checks.filter((c) => c.done === 'changed' || (c.line != null && !(rec.lines || []).includes(lineOf(c)))).map((c) => c.says) });
  rv.refresh = (rec) => {
    rv.marked.forEach(({ box, mine }) => box.classList.toggle('needs-check', mine.some((c) => c.level === 'stop' && !c.done)));
    if (!rv.body) return;
    const left = open(rec).length;
    const item = (c) => {
      const gone = c.line != null && !(rec.lines || []).includes(lineOf(c));
      const settled = c.done || gone;
      return h('li', { class: 'draft-check ' + (c.level === 'stop' ? (settled ? 'settled' : 'stop') : 'note') },
        h('span', { class: 'draft-tag' }, c.level === 'stop' ? (settled ? (c.done === 'confirmed' ? 'Confirmed' : gone ? 'Removed' : 'Changed') : 'Stop') : 'Note'),
        h('span', { class: 'draft-says' }, c.says),
        c.level === 'stop' && !settled ? h('button', { type: 'button', class: 'mini', onclick: () => { c.done = 'confirmed'; rv.refresh(rec); if (rv.saveBtn) rv.saveBtn.disabled = rv.blocked(rec); } }, "It's right") : null);
    };
    const stops = checks.filter((c) => c.level === 'stop');
    const notes = checks.filter((c) => c.level !== 'stop');
    rv.body.replaceChildren(...[
      h('p', { class: 'read-warn' }, h('strong', {}, `Check every value before you create this ${draft.title.toLowerCase()}.`), ' Ask Keelson can get things wrong, and nothing is saved until you create it. What it filled in is marked.'),
      h('p', { class: 'draft-asked' }, h('span', { class: 'when' }, 'You asked: '), `\u201c${draft.request}\u201d`),
      stops.length || notes.length ? h('ul', { class: 'draft-checks' }, [...stops, ...notes].map(item)) : null,
      h('p', { class: 'when draft-left', 'aria-live': 'polite' }, left ? `Create stays off until ${left === 1 ? 'the check marked Stop is' : `the ${left} checks marked Stop are`} changed or confirmed.` : stops.length ? 'Every check is dealt with. Create it when the rest looks right too.' : '')].filter(Boolean));
  };
  rv.panel = (r, rec) => {
    rv.body = h('div', { class: 'panel-body' });
    rv.refresh(rec);
    return h('div', { class: 'panel read-note draft-note', role: 'status' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Drafted by Ask Keelson')), rv.body);
  };
  return rv;
}

// What the reader found, laid out to check against the document. It never saves anything by itself.
function readNotice({ file, read, res }) {
  const what = res === 'vendor_statements' ? 'statement' : 'bill';
  const url = URL.createObjectURL(file);
  window.addEventListener('hashchange', () => URL.revokeObjectURL(url), { once: true });
  return h('div', { class: 'panel read-note', role: 'status' },
    h('div', { class: 'panel-head' }, h('h2', {}, `Read from ${file.name}`), h('a', { class: 'btn', href: url, target: '_blank', rel: 'noopener' }, 'Open the document')),
    h('div', { class: 'panel-body' },
      h('p', { class: 'read-warn' }, h('strong', {}, `Check every value against the document before you create the ${what}.`), what === 'statement' ? ' Reading a statement is less sure than reading a bill: layouts vary and a row can be missed. The first ten pages are read, or the first four of a scan. Count the lines against the document.' : ' Reading gets most bills right, but not all of them, and a wrong figure is easy to miss. What was filled in is marked.'),
      read.adds_up === false ? h('p', { class: 'read-warn' }, h('strong', {}, 'What was read does not come to the balance the statement shows.'), ' A row has probably been missed or misread, so go through the lines one by one.') : null,
      read.found.length ? h('dl', { class: 'read-found' }, read.found.flatMap((x) => [h('dt', {}, x.label), h('dd', {}, x.value)])) : null,
      read.missing.length ? h('p', { class: 'when' }, `Not found, so fill these in yourself: ${read.missing.join(', ').toLowerCase()}.`) : null));
}

const labelCache = {};
async function resolveLabel(target, id) {
  const key = target + ':' + id;
  if (labelCache[key]) return labelCache[key];
  const d = await api('GET', `/r/${target}/lookup` + qs({ id }));
  d.rows.forEach((x) => { labelCache[target + ':' + x.id] = x.label; });
  return labelCache[key] || '';
}

// Where an open order's lines stand in the queue for stock.
function orderStockPanel(id) {
  const body = h('div', { class: 'table-wrap' });
  const panel = h('div', { class: 'panel', hidden: true }, h('div', { class: 'panel-head' }, h('h2', {}, 'Stock for this order')), body);
  guard(async () => {
    const { rows } = await api('GET', `/r/sales_orders/${id}/stock`);
    if (!rows.length) return;
    body.replaceChildren(h('table', {}, h('thead', {}, h('tr', {}, ['Item', 'Still to ship', 'Reserved', 'On back order'].map((t, i) => h('th', { class: i ? 'n' : '', scope: 'col' }, t)))),
      h('tbody', {}, rows.map((x) => h('tr', {}, h('td', {}, x.item), h('td', { class: 'n' }, qty(x.open)), h('td', { class: 'n' }, qty(x.reserved)), h('td', { class: 'n' }, qty(x.short)))))));
    panel.hidden = false;
  })();
  return panel;
}

// What else is connected to this record, one click away.
function relatedPanel(r, id) {
  const body = h('div', { class: 'panel-body related' });
  const panel = h('div', { class: 'panel', hidden: true }, h('div', { class: 'panel-head' }, h('h2', {}, 'Connected')), body);
  guard(async () => {
    const { groups } = await api('GET', `/r/${r.name}/${id}/related`);
    if (!groups.length) return;
    body.replaceChildren(...groups.map((g) => h('div', { class: 'related-group' }, h('h3', {}, `${g.title} (${g.total})`),
      g.rows.map((x) => h('a', { href: `#/r/${g.res}/${x.id}`, class: 'related-row' }, h('span', {}, x.label || ''), x.status ? statusTag(x.status) : null)))));
    panel.hidden = false;
  })();
  return panel;
}

function filesPanel(r, id) {
  const box = h('div', { class: 'log' });
  const writable = canRes(r, 'write');
  const load = guard(async () => {
    const d = await api('GET', `/r/${r.name}/${id}/attachments`);
    box.replaceChildren(...(d.rows.length ? d.rows.map((f) => h('div', { class: 'file-row' },
      h('a', { href: `/api/attachments/${f.id}` }, f.filename), h('span', { class: 'when' }, `${Math.ceil(f.size / 1024)} KB`),
      writable ? h('button', { class: 'link', onclick: guard(async () => { await api('DELETE', `/attachments/${f.id}`); load(); }) }, 'Remove') : null)) : [h('div', { class: 'when' }, 'No files yet.')]));
  });
  const input = h('input', { type: 'file', hidden: true, onchange: guard(async (e) => {
    const f = e.target.files[0]; if (!f) return;
    e.target.value = '';
    await api('POST', `/r/${r.name}/${id}/attachments` + qs({ name: f.name }), undefined, f);
    setMsg(`Attached ${f.name}.`, 'ok'); load();
  }) });
  load();
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Files'), writable ? [input, h('button', { class: 'mini', onclick: () => input.click() }, 'Attach file')] : null), h('div', { class: 'panel-body' }, box));
}

function activityPanel(r, id) {
  const notesBox = h('div', { class: 'log' });
  const histBox = h('div', { class: 'log' });
  const input = h('input', { type: 'text', placeholder: 'Add a note', 'aria-label': 'Add a note' });
  const load = guard(async () => {
    const d = await api('GET', `/r/${r.name}/${id}/history`);
    notesBox.replaceChildren(...(d.notes.length ? d.notes.map((n) => h('div', {}, n.body, h('div', { class: 'when' }, `${n.who || ''}, ${fmtDateTime(n.at)}`))) : [h('div', { class: 'when' }, 'No notes yet.')]));
    histBox.replaceChildren(...d.history.map((x) => h('div', {}, nice(x.action), h('div', { class: 'when' }, `${x.who || ''}, ${fmtDateTime(x.at)}`))));
  });
  const add = once(guard(async () => {
    if (!input.value.trim()) return;
    await api('POST', `/r/${r.name}/${id}/notes`, { body: input.value });
    input.value = ''; load();
  }));
  input.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); add(); } });
  load();
  return h('div', { class: 'two' },
    h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Notes')), h('div', { class: 'panel-body' },
      canRes(r, 'write') ? h('div', { class: 'note-add' }, input, h('button', { onclick: add }, 'Add')) : null, notesBox)),
    h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'History')), h('div', { class: 'panel-body' }, histBox)));
}

// ---------- reports
function reportScreen(name, query) {
  const rep = state.meta.reports.find((r) => r.name === name);
  if (!rep) return notFound();
  const vals = {};
  rep.params.forEach((p) => { vals[p.name] = query.get(p.name) || defaultValue(p); });
  const holder = h('div', {}, h('div', { class: 'empty' }, 'Choose the options and run the report.'));
  let runs = 0;
  const run = guard(async () => {
    const mine = ++runs;
    const d = await api('GET', `/reports/${name}` + qs(vals));
    if (mine !== runs) return;
    const cols = d.columns;
    const cell = (c, row) => {
      const v = row[c.key];
      if (v == null) return '';
      if (c.kind === 'money') return money(v);
      if (c.kind === 'qty') return qty(v);
      if (c.kind === 'date') return fmtDate(v);
      if (c.key === 'stage' || c.key === 'status' || c.key === 'type') return nice(v);
      return String(v);
    };
    holder.replaceChildren(h('div', { class: 'panel report' }, h('div', { class: 'table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, cols.map((c) => h('th', { class: c.kind === 'money' || c.kind === 'qty' ? 'n' : '', scope: 'col' }, c.label)))),
      h('tbody', {}, d.rows.length ? d.rows.map((row) => h('tr', { class: row._style || '' }, cols.map((c) => {
        const neg = (c.kind === 'money') && Number(row[c.key]) < 0;
        return h('td', { class: (c.kind === 'money' || c.kind === 'qty' ? 'n' : '') + (neg ? ' neg' : '') }, cell(c, row));
      }))) : h('tr', {}, h('td', { colspan: cols.length }, h('div', { class: 'empty' }, 'Nothing to report for these options.'))))))));
  });
  const form = h('form', { class: 'params', onsubmit: (e) => { e.preventDefault(); run(); } },
    rep.params.map((p) => field(p, vals, false, null)),
    h('button', { class: 'primary', type: 'submit' }, 'Run'));
  const canRunNow = rep.params.every((p) => !p.required || vals[p.name]);
  shell([form, holder], { title: rep.title, actions: [
    h('button', { onclick: () => window.print() }, 'Print'),
    h('button', { onclick: guard(() => download(`/reports/${name}/export.pdf` + qs(vals))) }, 'PDF'),
    h('button', { onclick: guard(() => download(`/reports/${name}/export.xlsx` + qs(vals))) }, 'Excel'),
    h('button', { onclick: guard(() => download(`/reports/${name}/export.csv` + qs(vals))), title: 'Download this report to open in a spreadsheet, for pivot tables and charts' }, 'Export CSV'),
  ] });
  if (canRunNow) run();
}

// ---------- dashboard
function chart(rows) {
  const w = 760, ht = 240, left = 58, bottom = 24, top = 8;
  const maxV = Math.max(1, ...rows.flatMap((r) => [Number(r.revenue), Number(r.expenses)]));
  const pow = Math.pow(10, Math.floor(Math.log10(maxV)));
  const nice10 = [1, 2, 2.5, 5, 10].map((m) => m * pow).find((m) => m >= maxV / 4) || pow;
  const ticks = []; for (let t = 0; t <= maxV + nice10 * 0.001; t += nice10) ticks.push(t);
  const scaleMax = ticks[ticks.length - 1] < maxV ? ticks[ticks.length - 1] + nice10 : ticks[ticks.length - 1];
  if (ticks[ticks.length - 1] < scaleMax) ticks.push(scaleMax);
  const y = (v) => top + (ht - top - bottom) * (1 - v / scaleMax);
  const band = (w - left) / rows.length;
  const NS = 'http://www.w3.org/2000/svg';
  const s = (tag, attrs, text) => { const e = document.createElementNS(NS, tag); for (const k in attrs) e.setAttribute(k, attrs[k]); if (text != null) e.textContent = text; return e; };
  const svg = s('svg', { viewBox: `0 0 ${w} ${ht}`, role: 'img', 'aria-label': 'Revenue and expenses for the last 12 months. The table below the chart has the same figures.' });
  ticks.forEach((t) => {
    svg.append(s('line', { x1: left, x2: w, y1: y(t), y2: y(t), class: 'grid-line' }));
    svg.append(s('text', { x: left - 8, y: y(t) + 4, 'text-anchor': 'end', class: 'axis' }, t >= 1000 ? (t / 1000) + 'k' : t));
  });
  const wrap = h('div', { class: 'chart-wrap' });
  const tip = h('div', { class: 'tip', hidden: true });
  const barW = Math.min(16, band * 0.32);
  const rounded = (x, top2, bw) => {
    const y0 = y(0), r = Math.min(3, bw / 2, Math.max(0, y0 - top2));
    return `M${x},${y0}V${top2 + r}Q${x},${top2} ${x + r},${top2}H${x + bw - r}Q${x + bw},${top2} ${x + bw},${top2 + r}V${y0}Z`;
  };
  rows.forEach((r, i) => {
    const x = left + band * i + band / 2;
    const rev = Math.max(0, Number(r.revenue)), exp = Math.max(0, Number(r.expenses));
    const hit = s('rect', { x: left + band * i, y: top, width: band, height: ht - top - bottom, class: 'hit' });
    svg.append(hit);
    svg.append(s('path', { d: rounded(x - barW - 1, y(rev), barW), class: 'bar-rev', 'pointer-events': 'none' }));
    svg.append(s('path', { d: rounded(x + 1, y(exp), barW), class: 'bar-exp', 'pointer-events': 'none' }));
    const [yy, mm] = r.month.split('-');
    const lab = new Date(Date.UTC(+yy, +mm - 1, 1)).toLocaleString(undefined, { month: 'short', timeZone: 'UTC' });
    svg.append(s('text', { x, y: ht - 7, 'text-anchor': 'middle', class: 'axis' }, lab));
    const place = (e) => {
      tip.hidden = false;
      tip.replaceChildren(h('strong', {}, `${lab} ${yy}`), h('div', {}, `Revenue ${money(r.revenue)}`), h('div', {}, `Expenses ${money(r.expenses)}`));
      const b = wrap.getBoundingClientRect();
      const px = e.clientX - b.left, tw = tip.offsetWidth;
      tip.style.left = Math.min(Math.max(4, px + 12), b.width - tw - 4) + 'px';
      tip.style.top = Math.max(4, e.clientY - b.top - tip.offsetHeight - 10) + 'px';
    };
    hit.addEventListener('mousemove', place);
    hit.addEventListener('mouseleave', () => { tip.hidden = true; });
  });
  wrap.append(h('div', { class: 'chart' }, svg), tip);
  return wrap;
}

async function dashboard(opts) {
  const started = renderToken;
  const [d, setup] = await Promise.all([api('GET', '/dashboard'), api('GET', '/getting-started')]);
  if (started !== renderToken) return;
  const code = state.me.tenant ? state.me.tenant.base_currency : '';
  const off = new Set(state.meta.hidden_modules || []);
  const openTiles = d.tiles.filter((t) => !off.has((res(t.link) || {}).module));
  const tiles = h('div', { class: 'tiles' }, openTiles.map((t) => h('a', { class: 'tile' + (t.alert ? ' alert' : ''), href: `#/r/${t.link}` },
    h('div', { class: 'k' }, t.label), h('div', { class: 'v' }, t.kind === 'count' ? t.value : money(t.value)), t.note ? h('div', { class: 'k' }, t.note) : null)));
  const panels = { tiles: openTiles.length ? tiles : h('div', { class: 'panel' }, h('div', { class: 'empty' }, 'Use the menu to get to your work.')) };
  if (Array.isArray(d.chart)) {
    let showTable = false;
    const body = h('div');
    const toggle = h('button', { class: 'mini', onclick: () => { showTable = !showTable; draw(); } }, 'Show table');
    const draw = () => {
      toggle.textContent = showTable ? 'Show chart' : 'Show table';
      body.replaceChildren(showTable
        ? h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, h('th', {}, 'Month'), h('th', { class: 'n' }, 'Revenue'), h('th', { class: 'n' }, 'Expenses'))),
            h('tbody', {}, d.chart.map((r) => h('tr', {}, h('td', {}, r.month), h('td', { class: 'n' }, money(r.revenue)), h('td', { class: 'n' }, money(r.expenses)))))))
        : chart(d.chart));
    };
    draw();
    panels.chart = (h('div', { class: 'panel' },
      h('div', { class: 'panel-head' }, h('h2', {}, `Revenue and expenses, last 12 months (${code})`),
        h('div', { class: 'legend' }, h('span', {}, h('span', { class: 'swatch bar-rev' }), 'Revenue'), h('span', {}, h('span', { class: 'swatch bar-exp' }), 'Expenses'), toggle)),
      body));
  }
  const overdue = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Overdue invoices')),
    d.overdue.length ? h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, h('th', {}, 'Invoice'), h('th', {}, 'Customer'), h('th', {}, 'Due'), h('th', { class: 'n' }, 'Open'))),
      h('tbody', {}, d.overdue.map((o) => h('tr', { class: 'link', onclick: () => go(`#/r/ar_invoices/${o.id}`) }, h('td', {}, h('a', { class: 'rec-link', href: `#/r/ar_invoices/${o.id}`, onclick: (e) => e.stopPropagation() }, o.number)), h('td', {}, o.customer), h('td', {}, fmtDate(o.due)), h('td', { class: 'n' }, `${money(o.open, o.currency)} ${o.currency}`))))))
      : h('div', { class: 'empty' }, 'Nothing is overdue.'));
  const acts = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Upcoming activities')),
    d.activities.length ? h('div', { class: 'table-wrap' }, h('table', {}, h('tbody', {}, d.activities.map((a) => h('tr', { class: 'link', onclick: () => go(`#/r/activities/${a.id}`) }, h('td', {}, nice(a.type)), h('td', {}, a.subject), h('td', { class: 'n' }, fmtDate(a.due)))))))
      : h('div', { class: 'empty' }, 'Nothing is scheduled.'));
  panels.overdue = off.has('ar') ? null : overdue;
  panels.activities = off.has('crm') ? null : acts;
  if (off.has('gl')) panels.chart = null;
  const saved = (state.meta.custom_reports || []);
  const NAMES = { tiles: 'Key figures', chart: 'Revenue and expenses', overdue: 'Overdue invoices', activities: 'Upcoming activities' };
  const nameOf = (k) => { if (!k.startsWith('report:')) return NAMES[k]; const x = saved.find((r) => r.id === k.slice(7)); return x ? x.name : null; };
  const layout = (d.layout || ['tiles', 'chart', 'overdue', 'activities']).filter(nameOf).filter((k) => panels[k] || k.startsWith('report:'));
  const reportPanel = (k) => {
    const id = k.slice(7);
    const body = h('div', { class: 'panel-body' }, 'Loading');
    guard(async () => {
      const out = await api('GET', `/designer/${id}/run`);
      // One figure shows as a number, a report with a chart as its chart, and anything else as its first rows.
      const real = out.rows.filter((r) => !r._style);
      if (real.length === 1 && out.columns.length === 1) {
        body.replaceChildren(h('div', { class: 'big-figure' }, asFigure(out.columns[0], real[0][out.columns[0].key])), h('div', { class: 'muted' }, out.columns[0].label));
      } else if (out.chart && real.length) {
        body.replaceChildren(reportChart(out.rows, out.chart, out.columns, nameOf(k)));
      } else {
        body.replaceChildren(...reportResults(out, 10));
      }
    })();
    return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, nameOf(k))), body);
  };
  // Two short lists side by side when they sit together, as they do by default.
  const parts = [];
  for (let i = 0; i < layout.length; i++) {
    const k = layout[i];
    const nxt = layout[i + 1];
    if ((k === 'overdue' && nxt === 'activities') || (k === 'activities' && nxt === 'overdue')) { parts.push(h('div', { class: 'two' }, panels[k], panels[nxt])); i++; continue; }
    parts.push(k.startsWith('report:') ? reportPanel(k) : panels[k]);
  }
  const arrange = () => {
    let keys = layout.slice();
    const listBox = h('div', { class: 'arrange' });
    const adder = h('select', { 'aria-label': 'Add a panel' });
    const draw = () => {
      const all = [...Object.keys(NAMES).filter((k) => panels[k]), ...saved.map((r) => `report:${r.id}`)];
      adder.replaceChildren(h('option', { value: '' }, 'Add a panel'), ...all.filter((k) => !keys.includes(k)).map((k) => h('option', { value: k }, nameOf(k))));
      listBox.replaceChildren(...keys.map((k, n) => h('div', { class: 'arrange-row' }, h('span', {}, nameOf(k)),
        h('button', { class: 'mini', disabled: n === 0, 'aria-label': `Move ${nameOf(k)} up`, onclick: () => { [keys[n - 1], keys[n]] = [keys[n], keys[n - 1]]; draw(); } }, 'Up'),
        h('button', { class: 'mini', disabled: n === keys.length - 1, 'aria-label': `Move ${nameOf(k)} down`, onclick: () => { [keys[n + 1], keys[n]] = [keys[n], keys[n + 1]]; draw(); } }, 'Down'),
        h('button', { class: 'mini', 'aria-label': `Remove ${nameOf(k)}`, onclick: () => { keys = keys.filter((x) => x !== k); draw(); } }, 'Remove'))));
    };
    adder.addEventListener('change', () => { if (adder.value) { keys.push(adder.value); draw(); } });
    draw();
    shell(h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, listBox, h('p', {}, adder))), { title: 'Arrange your home screen', actions: [
      can('admin.write') ? h('button', { onclick: guard(async () => {
        const pick = { role_id: null };
        const ok = await dialog('Make this the home screen for a role', () => [field({ name: 'role_id', label: 'Role', kind: 'ref', target: 'roles' }, pick, false), h('p', { class: 'muted' }, 'Everyone in that role sees this until they arrange their own.')], 'Set', async () => { await api('PUT', '/dashboard/role-layout', { role_id: pick.role_id, widgets: keys }); return true; });
        if (ok) setMsg('Saved for that role.', 'ok');
      }) }, 'Set for a role') : null,
      h('button', { onclick: () => render() }, 'Cancel'),
      h('button', { class: 'primary', onclick: guard(async () => { await api('PUT', '/dashboard/layout', keys); render(); }) }, 'Save'),
    ] });
  };
  // A new company's first things to do, until they are done or someone says not to show them.
  if (setup.show) {
    parts.unshift(h('div', { class: 'panel getting-started' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Getting started'), h('button', { class: 'mini', onclick: guard(async () => { await api('POST', '/getting-started/dismiss', {}); render(); }) }, 'Hide this')),
      h('ul', { class: 'steps' }, setup.steps.map((x) => h('li', { class: x.done ? 'done' : '' }, h('a', { href: x.href }, x.label), x.done ? h('span', { class: 'muted' }, ' Done') : null)))));
  }
  shell(parts, { title: state.me.tenant ? state.me.tenant.name : 'Home', actions: [h('button', { onclick: arrange }, 'Arrange')] });
  // Reached from Customise, the home screen opens ready to be arranged.
  if (opts && opts.arrange) arrange();
}

// ---------- print view
// ---------- settings
function themeControl() {
  let cur = 'system'; try { cur = localStorage.getItem('ks-theme') || 'system'; } catch { /* private mode */ }
  return h('select', { 'aria-label': 'Appearance', onchange: (e) => {
    const v = e.target.value;
    try { if (v === 'system') localStorage.removeItem('ks-theme'); else localStorage.setItem('ks-theme', v); } catch { /* private mode */ }
    window.ksApplyLook();
  } }, ['system', 'light', 'dark'].map((o) => h('option', { value: o, selected: o === cur }, o === 'system' ? 'Match this device' : nice(o))));
}

function signInsPanel() {
  const body = h('div', { class: 'log' });
  const WORDS = { signed_in: 'Signed in', wrong_password: 'Wrong password', wrong_code: 'Wrong code', password_changed: 'Password changed', signed_out_everywhere: 'Signed out everywhere' };
  guard(async () => {
    const d = await api('GET', '/auth/events');
    body.replaceChildren(...(d.rows.length ? d.rows.slice(0, 10).map((e) => h('div', {}, WORDS[e.kind] || nice(e.kind), h('div', { class: 'when' }, `${fmtDateTime(e.at)}${e.ip && e.ip !== 'direct' ? ', from ' + e.ip : ''}`))) : [h('div', { class: 'when' }, 'Nothing yet.')]));
  })();
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Recent sign-ins'),
    h('button', { class: 'mini', onclick: guard(async () => { await signOut('/auth/logout-all'); }) }, 'Sign out everywhere')), h('div', { class: 'panel-body' }, body));
}

function twoFactorPanel() {
  const body = h('div', { class: 'panel-body' });
  const showOff = () => {
    const v = { code: '' };
    body.replaceChildren(h('p', {}, 'Off. Turn it on so a stolen password alone cannot open your account.'),
      h('button', { onclick: guard(async () => {
        const d = await api('POST', '/auth/2fa/setup', {});
        body.replaceChildren(
          h('p', {}, 'Add this key to your authenticator app, then enter the code it shows.'),
          h('p', {}, h('div', { class: 'secret' }, d.secret)), h('p', {}, h('a', { href: d.uri }, 'Open in an authenticator app on this device')),
          h('div', { class: 'form-grid' }, field({ name: 'code', label: 'Code', kind: 'text' }, v, false),
            h('div', { class: 'field' }, h('label', {}, '\u00a0'), h('button', { onclick: guard(async () => {
              const r = await api('POST', '/auth/2fa/enable', v);
              state.me.two_factor = true;
              body.replaceChildren(h('p', {}, 'On. Keep these recovery codes somewhere safe. Each works once if you lose your device, and they are not shown again.'), h('div', { class: 'secret' }, r.recovery_codes.join('  ')));
            }) }, 'Turn on'))));
      }) }, 'Set up two-factor sign-in'));
  };
  const showOn = () => {
    const v = { password: '', code: '' };
    body.replaceChildren(h('p', {}, 'On.'), h('div', { class: 'form-grid' },
      field({ name: 'password', label: 'Password', kind: 'text' }, v, false), field({ name: 'code', label: 'Code', kind: 'text' }, v, false),
      h('div', { class: 'field' }, h('label', {}, '\u00a0'), h('button', { onclick: guard(async () => { await api('POST', '/auth/2fa/disable', v); state.me.two_factor = false; showOff(); setMsg('Two-factor sign-in is off.', 'ok'); }) }, 'Turn off'))));
    body.querySelector('input[aria-label="Password"]').type = 'password';
  };
  if (state.me.two_factor) showOn(); else showOff();
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Two-factor sign-in')), body);
}

// ---------- report designer
// One series, so no legend: the title names it. Bars for comparing, a line for change over time. The table underneath is the same figures in words.
function reportChart(rows, ch, columns, title) {
  const NS = 'http://www.w3.org/2000/svg';
  const el = (tag, attrs, text) => { const e = document.createElementNS(NS, tag); Object.entries(attrs).forEach(([k, v]) => e.setAttribute(k, v)); if (text != null) e.textContent = text; return e; };
  const all = rows.filter((r) => !r._style);
  const data = all.slice(0, 60).map((r) => ({ x: String(r[ch.x] ?? ''), y: Number(r[ch.y]) || 0 }));
  const yCol = columns.find((c) => c.key === ch.y) || {};
  const w = 760, ht = 240, left = 64, bottom = 34, top = 10;
  // Round steps, so the gridlines read as 10k, 20k, 30k rather than whatever a quarter of the largest happens to be.
  const rawHi = Math.max(0, ...data.map((d) => d.y)), rawLo = Math.min(0, ...data.map((d) => d.y));
  const rough = (rawHi - rawLo || 1) / 4, mag = 10 ** Math.floor(Math.log10(rough));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * mag).find((m) => m >= rough);
  const minV = Math.floor(rawLo / step) * step, maxV = Math.ceil(rawHi / step) * step || step;
  const span = maxV - minV;
  const yOf = (v) => top + (ht - top - bottom) * (1 - (v - minV) / span);
  const svg = el('svg', { viewBox: `0 0 ${w} ${ht}`, role: 'img', 'aria-label': `${title || 'Chart'}: ${columns.find((c) => c.key === ch.y)?.label || ''} by ${columns.find((c) => c.key === ch.x)?.label || ''}` });
  for (let v = minV; v <= maxV + step / 2; v += step) {
    svg.append(el('line', { x1: left, x2: w - 6, y1: yOf(v), y2: yOf(v), class: 'grid-line' }), el('text', { x: left - 8, y: yOf(v) + 4, 'text-anchor': 'end', class: 'axis' }, v >= 1000 || v <= -1000 ? `${(v / 1000).toFixed(v % 1000 ? 1 : 0)}k` : String(Math.round(v * 100) / 100)));
  }
  const band = (w - left - 6) / Math.max(1, data.length);
  const every = Math.ceil(data.length / 12);
  const fit = Math.max(4, Math.floor((band * every) / 6.5));
  const tip = (d) => `${d.x}: ${yCol.kind === 'money' ? money(d.y) : qty(d.y)}`;
  if (ch.kind === 'line') {
    const pts = data.map((d, i) => `${left + band * (i + 0.5)} ${yOf(d.y)}`);
    if (pts.length) svg.append(el('path', { d: `M${pts.join('L')}`, fill: 'none', class: 'chart-line' }));
    data.forEach((d, i) => { const c = el('circle', { cx: left + band * (i + 0.5), cy: yOf(d.y), r: 4, class: 'chart-dot' }); c.append(el('title', {}, tip(d))); svg.append(c); });
  } else {
    data.forEach((d, i) => {
      const bw = Math.min(40, band * 0.62), x = left + band * (i + 0.5) - bw / 2;
      // Rounded at the data end, square on the baseline.
      const base = yOf(0), tip2 = yOf(d.y), dir = d.y >= 0 ? 1 : -1, r = Math.min(4, Math.abs(base - tip2), bw / 2);
      const b = el('path', { d: `M${x} ${base}V${tip2 + dir * r}Q${x} ${tip2} ${x + r} ${tip2}H${x + bw - r}Q${x + bw} ${tip2} ${x + bw} ${tip2 + dir * r}V${base}Z`, class: 'bar-rev' });
      b.append(el('title', {}, tip(d)));
      svg.append(b);
    });
  }
  data.forEach((d, i) => { if (i % every === 0) svg.append(el('text', { x: left + band * (i + 0.5), y: ht - 12, 'text-anchor': 'middle', class: 'axis' }, d.x.length > fit ? `${d.x.slice(0, fit - 1)}…` : d.x)); });
  return h('div', { class: 'chart chart-wrap' }, svg, all.length > data.length ? h('p', { class: 'muted' }, `The first ${data.length} of ${qty(all.length)} rows. Group the report to chart it all.`) : null);
}

const asFigure = (c, v) => (v == null ? '' : c.kind === 'money' ? money(v) : c.kind === 'qty' ? qty(v) : c.kind === 'date' ? fmtDate(v) : String(v));

// A report's results: its chart if it has one, then its rows, each opening its record where it can.
function reportResults(out, limit) {
  const num = (k) => (k === 'money' || k === 'qty' ? 'n' : '');
  const rows = limit ? out.rows.slice(0, limit) : out.rows;
  const table = h('div', { class: 'table-wrap' }, h('table', {},
    h('thead', {}, h('tr', {}, out.columns.map((c) => h('th', { class: num(c.kind), scope: 'col' }, c.label)))),
    h('tbody', {}, rows.length ? rows.map((row) => h('tr', { class: [row._style === 'total' ? 'total' : '', out.link && row._id ? 'link' : ''].join(' ').trim(), tabindex: out.link && row._id ? 0 : null, onclick: out.link && row._id ? () => go(`#/r/${out.link}/${row._id}`) : null, onkeydown: out.link && row._id ? (e) => { if (e.key === 'Enter') go(`#/r/${out.link}/${row._id}`); } : null },
      out.columns.map((c) => h('td', { class: num(c.kind) }, asFigure(c, row[c.key]))))) : h('tr', {}, h('td', { colspan: out.columns.length }, 'No rows.')))));
  return out.chart && out.rows.length ? [reportChart(out.rows, out.chart, out.columns, out.title), table] : [table];
}

// ---------- laying out a printed page
// The page is a stack of bands. Words, fields and lines are dragged to where they should print, in points, and the
// server draws the same places into the PDF. A field is kept by its column's own name in the report.
const LAY_BANDS = [['page_header', 'Top of every page'], ['report_header', 'Start of the report, once'], ['group_header', 'Before each group'], ['detail', 'Each row'], ['group_footer', 'After each group, with its totals'], ['report_footer', 'End of the report, with its totals'], ['page_footer', 'Foot of every page']];
const LAY_SPECIAL = [['@title', 'Report title'], ['@company', 'Company name'], ['@date', 'Date printed'], ['@page', 'Page number'], ['@count', 'Number of rows']];
const LAY_SCALE = 1.25;
const layInner = (L) => (L.landscape ? 842 : 595) - 2 * L.margin;
// A page to start from: the report's columns across the page, a heading over each, and totals under the figures.
function layStart(cols, grouped, landscape) {
  const L = { landscape: !!landscape, margin: 36, bands: {} };
  const W = layInner(L);
  const weight = (c) => (c.kind === 'text' ? 2 : 1.1);
  const sum = cols.reduce((a, c) => a + weight(c), 0) || 1;
  let x = 0;
  const at = cols.map((c) => { const w = Math.floor((W * weight(c)) / sum); const o = { c, x, w: w - 6 }; x += w; return o; });
  const fig = (c) => c.kind === 'money' || c.kind === 'qty';
  const fields = (y, bold, only) => at.filter((o) => !only || only(o.c)).map((o) => ({ kind: 'field', key: o.c.key, x: o.x, y, w: o.w, h: 12, size: 9, bold, align: fig(o.c) ? 'right' : 'left' }));
  L.bands.page_header = { height: 62, items: [
    { kind: 'field', key: '@title', x: 0, y: 0, w: Math.floor(W * 0.6), h: 18, size: 14, bold: true, align: 'left' },
    { kind: 'field', key: '@company', x: Math.floor(W * 0.6), y: 0, w: Math.floor(W * 0.4), h: 12, size: 9, bold: false, align: 'right' },
    { kind: 'field', key: '@date', x: Math.floor(W * 0.6), y: 14, w: Math.floor(W * 0.4), h: 12, size: 9, bold: false, align: 'right' },
    ...at.map((o) => ({ kind: 'text', text: o.c.label, x: o.x, y: 42, w: o.w, h: 12, size: 9, bold: true, align: fig(o.c) ? 'right' : 'left' })),
    { kind: 'line', x: 0, y: 58, w: W, h: 0 }] };
  L.bands.report_header = { height: 0, items: [] };
  L.bands.group_header = { height: grouped ? 20 : 0, items: grouped ? [{ kind: 'field', key: grouped, x: 0, y: 4, w: Math.floor(W * 0.6), h: 13, size: 10, bold: true, align: 'left' }] : [] };
  L.bands.detail = { height: 16, items: fields(2, false) };
  L.bands.group_footer = { height: grouped ? 22 : 0, items: grouped ? [{ kind: 'line', x: 0, y: 1, w: W, h: 0 }, ...fields(5, true, fig)] : [] };
  L.bands.report_footer = { height: 26, items: [{ kind: 'line', x: 0, y: 3, w: W, h: 0 }, ...(at.length && !fig(at[0].c) ? [{ kind: 'text', text: 'Total', x: 0, y: 8, w: at[0].w, h: 12, size: 9, bold: true, align: 'left' }] : []), ...fields(8, true, fig)] };
  L.bands.page_footer = { height: 18, items: [{ kind: 'field', key: '@page', x: Math.floor(W * 0.6), y: 4, w: Math.floor(W * 0.4), h: 12, size: 8, bold: false, align: 'right' }] };
  return L;
}
// `cols()` gives the report's chosen columns as { key, label, kind }; `preview()` opens the page as it stands.
function layoutEditor(L, cols, preview, restart, opts) {
  // A report's bands and fields unless told otherwise: a document has bands and fields of its own.
  const BANDS = (opts && opts.bands) || LAY_BANDS;
  const SPECIAL = (opts && opts.specials) || LAY_SPECIAL;
  const root = h('div', { class: 'lay' });
  let sel = null; // { band, item }
  let into = 'detail';
  const snap = (n) => Math.round(n);
  const px = (n) => `${n * LAY_SCALE}px`;
  const fieldName = (key) => (SPECIAL.find(([k]) => k === key) || [])[1] || (cols().find((c) => c.key === key) || {}).label || 'A column no longer in the report';
  const page = h('div', { class: 'lay-page' });
  const props = h('div', { class: 'lay-props' });
  const place = (el, i) => {
    el.style.left = px(i.x); el.style.top = px(i.y); el.style.width = px(Math.max(i.w, 2)); el.style.height = px(Math.max(i.h, i.kind === 'line' ? 4 : 2));
    if (i.kind === 'text' || i.kind === 'field') { el.style.fontSize = px(i.size); el.style.fontWeight = i.bold ? '700' : '400'; el.style.textAlign = i.align || 'left'; }
  };
  const drawProps = () => {
    if (!sel) {
      props.replaceChildren(h('h3', { class: 'builder-head' }, 'Nothing chosen'), h('p', { class: 'when' }, 'Press something on the page to change it, or drag it to where it should print. New things are added to the band last pressed.'));
      return;
    }
    const i = sel.item;
    const num = (key, label, min, max) => h('div', { class: 'field' }, h('label', {}, label), h('input', { type: 'number', min, max, step: 1, 'aria-label': label, value: Math.round(i[key] * 10) / 10, oninput: (e) => { const v = Number(e.target.value); if (Number.isFinite(v) && v >= min && v <= max) { i[key] = v; redrawItem(); } } }));
    const band = L.bands[sel.band];
    const W = layInner(L);
    props.replaceChildren(...[
      h('h3', { class: 'builder-head' }, { text: 'Words', field: 'A field', line: 'A line', logo: 'The logo' }[i.kind]),
      i.kind === 'text' ? h('div', { class: 'field' }, h('label', {}, 'Says'), h('input', { type: 'text', maxlength: 500, 'aria-label': 'Says', value: i.text || '', oninput: (e) => { i.text = e.target.value; redrawItem(); } })) : null,
      i.kind === 'field' ? h('div', { class: 'field' }, h('label', {}, 'Shows'), h('select', { 'aria-label': 'Shows', onchange: (e) => { i.key = e.target.value; redrawItem(); } },
        h('optgroup', { label: (opts && opts.columnsLabel) || 'Columns' }, cols().map((c) => h('option', { value: c.key, selected: c.key === i.key }, c.label))), h('optgroup', { label: (opts && opts.specialsLabel) || 'About the report' }, SPECIAL.map(([k, t]) => h('option', { value: k, selected: k === i.key }, t))))) : null,
      i.kind === 'text' || i.kind === 'field' ? h('div', { class: 'lay-pair' }, num('size', 'Size', 5, 48),
        h('div', { class: 'field' }, h('label', {}, 'Sits'), h('select', { 'aria-label': 'Sits', onchange: (e) => { i.align = e.target.value; redrawItem(); } }, [['left', 'Left'], ['center', 'Centre'], ['right', 'Right']].map(([k, t]) => h('option', { value: k, selected: (i.align || 'left') === k }, t))))) : null,
      i.kind === 'text' || i.kind === 'field' ? h('label', { class: 'keep-check' }, h('input', { type: 'checkbox', checked: !!i.bold, onchange: (e) => { i.bold = e.target.checked; redrawItem(); } }), ' Bold') : null,
      // The top and foot of the page stay one size, so nothing in them can grow.
      (i.kind === 'text' || i.kind === 'field') && sel.band !== 'page_header' && sel.band !== 'page_footer' ? h('label', { class: 'keep-check', title: 'Long words take as many lines as they need, and what is below moves down' }, h('input', { type: 'checkbox', checked: !!i.grow, onchange: (e) => { i.grow = e.target.checked; redrawItem(); } }), ' Grows to fit long words') : null,
      h('div', { class: 'lay-pair' }, num('x', 'From the left', 0, W), num('y', 'From the top', 0, band.height)),
      h('div', { class: 'lay-pair' }, num('w', 'Width', 0, W), i.kind === 'line' ? null : num('h', 'Height', 0, band.height)),
      h('button', { type: 'button', class: 'danger', onclick: () => remove() }, 'Take off the page')].filter(Boolean));
  };
  let redrawItem = () => {};
  const remove = () => { if (!sel) return; const b = L.bands[sel.band]; b.items.splice(b.items.indexOf(sel.item), 1); sel = null; draw(); };
  const clampItem = (i, band) => {
    const W = layInner(L);
    i.w = Math.min(Math.max(i.w, i.kind === 'line' ? 0 : 6), W); i.h = Math.min(Math.max(i.h, i.kind === 'line' ? 0 : 6), band.height);
    i.x = Math.min(Math.max(0, i.x), W - i.w); i.y = Math.min(Math.max(0, i.y), Math.max(0, band.height - i.h));
  };
  const draw = () => {
    const W = layInner(L);
    page.style.width = px(W);
    page.replaceChildren(...BANDS.map(([key, title]) => {
      const band = (L.bands[key] ||= { height: 0, items: [] });
      const area = h('div', { class: 'lay-band' + (into === key ? ' on' : ''), 'data-band': key, onpointerdown: (e) => { if (e.target !== area) return; into = key; sel = null; draw(); } });
      area.style.height = px(band.height);
      band.items.forEach((i) => {
        const chosen = sel && sel.item === i;
        const el = h('div', { class: `lay-item lay-${i.kind}` + (chosen ? ' on' : ''), tabindex: 0, role: 'button', 'aria-label': i.kind === 'text' ? `Words: ${i.text}` : i.kind === 'field' ? `Field: ${fieldName(i.key)}` : i.kind === 'line' ? 'Line' : 'Logo' },
          i.kind === 'text' ? (i.text || 'Words') : i.kind === 'field' ? `[${fieldName(i.key)}]` : i.kind === 'logo' ? 'Logo' : '');
        place(el, i);
        const choose = () => { if (sel && sel.item === i) return; sel = { band: key, item: i }; into = key; draw(); page.querySelector('.lay-item.on')?.focus(); };
        const dragging = (e, change) => {
          e.preventDefault(); e.stopPropagation();
          const start = { x: e.clientX, y: e.clientY, ix: i.x, iy: i.y, iw: i.w, ih: i.h };
          const target = e.currentTarget;
          target.setPointerCapture(e.pointerId);
          const move = (m) => { change(start, (m.clientX - start.x) / LAY_SCALE, (m.clientY - start.y) / LAY_SCALE); clampItem(i, band); place(page.querySelector('.lay-item.on') || el, i); };
          const up = () => { target.removeEventListener('pointermove', move); target.removeEventListener('pointerup', up); target.removeEventListener('pointercancel', up); drawProps(); };
          target.addEventListener('pointermove', move); target.addEventListener('pointerup', up); target.addEventListener('pointercancel', up);
        };
        el.addEventListener('pointerdown', (e) => {
          if (e.target.classList.contains('lay-size')) return;
          const was = sel && sel.item === i;
          if (!was) { sel = { band: key, item: i }; into = key; draw(); }
          const live = page.querySelector('.lay-item.on');
          if (!live) return;
          live.focus();
          // Pressing chose it; the drag carries on from the same press on the box as it is now drawn.
          e.preventDefault();
          const start = { x: e.clientX, y: e.clientY, ix: i.x, iy: i.y };
          live.setPointerCapture(e.pointerId);
          const move = (m) => { i.x = snap(start.ix + (m.clientX - start.x) / LAY_SCALE); i.y = snap(start.iy + (m.clientY - start.y) / LAY_SCALE); clampItem(i, band); place(live, i); };
          const up = () => { live.removeEventListener('pointermove', move); live.removeEventListener('pointerup', up); live.removeEventListener('pointercancel', up); drawProps(); };
          live.addEventListener('pointermove', move); live.addEventListener('pointerup', up); live.addEventListener('pointercancel', up);
        });
        el.addEventListener('focus', choose);
        el.addEventListener('keydown', (e) => {
          const step = e.shiftKey ? 10 : 1;
          const by = { ArrowLeft: [-step, 0], ArrowRight: [step, 0], ArrowUp: [0, -step], ArrowDown: [0, step] }[e.key];
          if (by) { e.preventDefault(); i.x += by[0]; i.y += by[1]; clampItem(i, band); place(el, i); drawProps(); }
          if (e.key === 'Delete' || e.key === 'Backspace') { e.preventDefault(); remove(); }
        });
        if (chosen) {
          el.append(h('span', { class: 'lay-size', title: 'Drag to resize', onpointerdown: (e) => dragging(e, (s, dx, dy) => { i.w = snap(s.iw + dx); if (i.kind !== 'line') i.h = snap(s.ih + dy); }) }));
          redrawItem = () => { clampItem(i, band); place(el, i); if (i.kind === 'text') el.firstChild.textContent = i.text || 'Words'; if (i.kind === 'field') el.firstChild.textContent = `[${fieldName(i.key)}]`; };
        }
        area.append(el);
      });
      const tall = h('input', { type: 'number', min: 0, max: 700, step: 1, 'aria-label': `Height of ${title.toLowerCase()}`, value: band.height, onchange: (e) => { band.height = Math.min(700, Math.max(0, Number(e.target.value) || 0)); band.items.forEach((i) => clampItem(i, band)); draw(); } });
      return h('div', { class: 'lay-row' }, h('div', { class: 'lay-band-head' }, h('span', {}, title), h('label', {}, 'Height ', tall)), area);
    }));
    drawProps();
  };
  const add = (item) => { const band = L.bands[into]; if (band.height < 14) band.height = 16; const i = { x: 0, y: 2, w: 120, h: 12, size: 9, bold: false, align: 'left', ...item }; clampItem(i, band); band.items.push(i); sel = { band: into, item: i }; draw(); page.querySelector('.lay-item.on')?.focus(); };
  const tools = h('div', { class: 'toolbar' },
    h('button', { type: 'button', class: 'mini', onclick: () => add({ kind: 'text', text: 'Words' }) }, 'Add words'),
    h('button', { type: 'button', class: 'mini', onclick: () => add({ kind: 'field', key: (cols()[0] || {}).key || '@title' }) }, 'Add a field'),
    h('button', { type: 'button', class: 'mini', onclick: () => add({ kind: 'line', w: layInner(L), h: 0 }) }, 'Add a line'),
    h('button', { type: 'button', class: 'mini', onclick: () => add({ kind: 'logo', w: 90, h: 36 }) }, 'Add the logo'),
    h('select', { 'aria-label': 'Which way up the page is', onchange: (e) => { L.landscape = e.target.value === 'landscape'; BANDS.forEach(([k]) => L.bands[k].items.forEach((i) => clampItem(i, L.bands[k]))); draw(); } }, h('option', { value: 'portrait', selected: !L.landscape }, 'Upright page'), h('option', { value: 'landscape', selected: !!L.landscape }, 'Page on its side')),
    h('div', { class: 'grow' }),
    h('button', { type: 'button', class: 'mini', onclick: restart }, (opts && opts.restartLabel) || 'Start again from the columns'),
    h('button', { type: 'button', onclick: preview }, 'Preview the page'));
  root.append(tools, h('div', { class: 'lay-main' }, h('div', { class: 'lay-scroll' }, page), props));
  draw();
  return root;
}

// Saves a file the server makes. It is asked for as any other page's figures are, saying which company this tab shows, so
// one left open after a switch elsewhere can't quietly save another company's.
async function download(path) {
  const res = await reached(fetch('/api' + path, { credentials: 'same-origin', headers: state.shownCompany ? { 'X-Company': state.shownCompany } : {} }));
  if (!res.ok) { let why = 'The file could not be made.'; try { why = (await res.json()).error || why; } catch { /* not JSON */ } throw new ApiError(why, res.status); }
  const name = /filename="([^"]+)"/.exec(res.headers.get('Content-Disposition') || '');
  const url = URL.createObjectURL(await reached(res.blob()));
  h('a', { href: url, download: name ? name[1] : 'download' }).click();
  setTimeout(() => URL.revokeObjectURL(url), 60000);
}

// Asks the server for a PDF made from what is on screen, and opens it in a new tab.
async function openPdf(path, body) {
  const res = await reached(fetch('/api' + path, { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json', ...(state.shownCompany ? { 'X-Company': state.shownCompany } : {}) }, body: JSON.stringify(body) }));
  if (!res.ok) { let why = 'The page could not be made.'; try { why = (await res.json()).error || why; } catch { /* not JSON */ } throw new ApiError(why, res.status); }
  const url = URL.createObjectURL(await reached(res.blob()));
  h('a', { href: url, target: '_blank', rel: 'noopener' }).click();
  setTimeout(() => URL.revokeObjectURL(url), 60000);
}

// ---------- the company's own page for the documents it sends
const DOC_BANDS = [['page_header', 'Top of every page'], ['report_header', 'Before the first line, once'], ['detail', 'Each line'], ['report_footer', 'After the last line'], ['page_footer', 'Foot of every page']];
// A page to start from, set out much like the standard one, for the company to move about.
function docStart(doc) {
  const L = { landscape: false, margin: 40, bands: { group_header: { height: 0, items: [] }, group_footer: { height: 0, items: [] }, report_header: { height: 0, items: [] } } };
  const W = layInner(L);
  const has = (k) => doc.fields.some(([key]) => key === k);
  const t = (text, x, y, w, more) => ({ kind: 'text', text, x, y, w, h: 12, size: 9, bold: false, align: 'left', ...more });
  const f = (key, x, y, w, more) => ({ kind: 'field', key, x, y, w, h: 12, size: 9, bold: false, align: 'left', ...more });
  const facts = [[doc.key === 'payslip' ? 'Pay date' : 'Date', '@doc.date'], ['Period', '@doc.period'], ['Tax code', '@doc.tax_code'], ['NI number', '@doc.ni_number'], ['Due', '@doc.due_date'], ['Valid until', '@doc.valid_until'], ['From', '@doc.from'], ['To', '@doc.to'], [doc.key === 'delivery_note' ? 'Your order' : 'Reference', '@doc.reference'],
    ['Sent from', '@doc.warehouse'], ['Currency', '@doc.currency']].filter(([, k]) => has(k)).slice(0, 5);
  // Where each column of lines sits: the figures take a fixed share and the words share what is left.
  const figures = doc.columns.filter((c) => c.kind !== 'text');
  const words = doc.columns.filter((c) => c.kind === 'text');
  const fw = Math.min(doc.key === 'reminder_letter' ? 95 : 70, Math.floor((W * 0.55) / Math.max(1, figures.length)));
  const weight = (c) => (c.key === 'description' ? 3 : c.key === 'place' || c.key === 'kind' || c.key === 'reference' ? 1.6 : 1);
  const left = W - figures.length * fw;
  const share = words.reduce((a, c) => a + weight(c), 0) || 1;
  let wx = 0;
  let x = left;
  const at = doc.columns.map((c) => {
    if (c.kind === 'text') { const w = Math.floor((left * weight(c)) / share); const o = { c, x: wx, w: w - 8 }; wx += w; return o; }
    const o = { c, x, w: fw - 6 }; x += fw; return o;
  });
  const heads = (y) => !at.length ? [] : [...at.map((o) => t(o.c.label, o.x, y, o.w, { bold: true, align: o.c.kind === 'text' ? 'left' : 'right' })), { kind: 'line', x: 0, y: y + 15, w: W, h: 0 }];
  // A letter says its piece before the list, so the headings over the list come after the words, once.
  const letter = has('@doc.body');
  const to = { purchase_order: 'To', reminder_letter: 'To', pension_letter: 'To', ar_invoice: 'Bill to', delivery_note: 'Deliver to', statement: 'Account', remittance: 'Paid to', receipt: 'Received from', payslip: 'Employee' }[doc.key] || 'For';
  L.bands.page_header = { height: letter ? 196 : 214, items: [
    { kind: 'logo', x: 0, y: 0, w: 150, h: 48 },
    f('@doc.title', W - 240, 2, 240, { h: 24, size: 20, bold: true, align: 'right' }),
    f('@doc.number', W - 240, 28, 240, { size: 10, align: 'right' }),
    f('@co.name', 0, 54, 280, { size: 8.5, bold: true }), f('@co.address', 0, 65, 280, { h: 34, size: 8.5 }),
    f('@co.phone', W - 240, 54, 240, { size: 8.5, align: 'right' }), f('@co.email', W - 240, 65, 240, { size: 8.5, align: 'right' }), f('@co.tax_number', W - 240, 76, 240, { size: 8.5, align: 'right' }),
    { kind: 'line', x: 0, y: 104, w: W, h: 0 },
    t(to, 0, 114, 120, { size: 8.5 }),
    f('@doc.party', 0, 126, 290, { h: 14, size: 11, bold: true }), f('@doc.address', 0, 142, 290, { h: 48, size: 9.5 }),
    ...facts.flatMap(([label, key], i) => [t(label, W - 215, 114 + i * 14, 90, { size: 9.5 }), f(key, W - 120, 114 + i * 14, 120, { size: 9.5, bold: true, align: 'right' })]),
    ...(letter ? [] : heads(196))] };
  if (letter) L.bands.report_header = { height: 72, items: [f('@doc.subject', 0, 0, W, { h: 14, size: 11, bold: true }), f('@doc.body', 0, 20, W, { h: 24, size: 9.5, grow: true }), ...heads(54)] };
  // A long description takes the lines it needs and the row gets taller for it.
  L.bands.detail = { height: at.length ? 16 : 0, items: at.map((o) => f(o.c.key, o.x, 2, o.w, { align: o.c.kind === 'text' ? 'left' : 'right', ...(o.c.key === 'description' || o.c.key === 'place' ? { grow: true } : {}) })) };
  const foot = at.length ? [{ kind: 'line', x: 0, y: 4, w: W, h: 0 }] : [];
  let y = 12;
  if (has('@doc.subtotal')) {
    foot.push(t('Subtotal', W - 215, 12, 90), f('@doc.subtotal', W - 120, 12, 120, { align: 'right' }), t('VAT', W - 215, 26, 90), f('@doc.tax_total', W - 120, 26, 120, { align: 'right' }), { kind: 'line', x: W - 215, y: 42, w: 215, h: 0 },
      t('Total', W - 215, 47, 50, { h: 14, size: 11, bold: true }), f('@doc.currency', W - 165, 47, 40, { h: 14, size: 11, bold: true }), f('@doc.total', W - 120, 47, 120, { h: 14, size: 11, bold: true, align: 'right' }));
    y = 66;
    if (has('@doc.still_to_pay')) { foot.push(f('@doc.still_to_pay', W - 215, y, 215, { bold: true, align: 'right' })); }
    y = 88;
  } else if (has('@doc.total')) {
    foot.push(t({ statement: 'Balance due', remittance: 'Paid', receipt: 'Received', payslip: 'Net pay' }[doc.key] || 'Total overdue', W - 255, 12, 90, { h: 14, size: 11, bold: true }), ...(has('@doc.currency') ? [f('@doc.currency', W - 165, 12, 40, { h: 14, size: 11, bold: true })] : []), f('@doc.total', W - 120, 12, 120, { h: 14, size: 11, bold: true, align: 'right' }));
    y = 38;
    if (has('@doc.employer_paid')) { foot.push(f('@doc.employer_paid', 0, y, W, { h: 12, grow: true })); y += 18; }
    if (has('@doc.unapplied')) { foot.push(f('@doc.unapplied', W - 300, y - 6, 300, { align: 'right' })); y += 14; }
  }
  if (has('@doc.notes')) { foot.push(f('@doc.notes', 0, y, W, { h: 24, grow: true })); y += 30; }
  if (has('@co.bank_details') && ['ar_invoice', 'statement', 'reminder_letter'].includes(doc.key)) { foot.push(t('How to pay', 0, y, 200, { bold: true }), f('@co.bank_details', 0, y + 14, W, { h: 24, grow: true })); y += 44; }
  if (doc.key === 'delivery_note') { foot.push(t('Received by: ______________________________', 0, y + 22, 300, { size: 9.5 }), t('Date: ______________', W - 180, y + 22, 180, { size: 9.5 })); y += 44; }
  L.bands.report_footer = { height: Math.max(y, 24), items: foot };
  L.bands.page_footer = { height: 28, items: [f('@co.footer', 0, 4, W - 120, { h: 22, size: 8 }), f('@page', W - 110, 4, 110, { size: 8, align: 'right' })] };
  return L;
}
async function docLayoutsScreen(key) {
  const started = renderToken;
  if (!can('admin.read')) return notFound();
  const { documents } = await api('GET', '/admin/document-layouts');
  if (started !== renderToken) return;
  const writable = can('admin.write');
  if (!key) {
    shell([h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, h('p', { class: 'when' }, 'Each kind of document prints on a standard page until you lay out your own. Your page is then used wherever that document is printed, emailed or downloaded.')),
      h('div', { class: 'table-wrap' }, h('table', { 'data-menus': 'off' }, h('thead', {}, h('tr', {}, h('th', {}, 'Document'), h('th', {}, 'Prints on'), h('th', {}))),
        h('tbody', {}, documents.map((d) => h('tr', {}, h('td', {}, d.title), h('td', {}, d.layout ? 'Your own page' : 'The standard page'), h('td', { class: 'n' }, h('a', { class: 'btn mini', href: `#/doc-layouts/${d.key}` }, d.layout ? 'Change' : writable ? 'Lay out your own' : 'Look'))))))))], { title: 'Printed documents' });
    return;
  }
  const doc = documents.find((d) => d.key === key);
  if (!doc) return notFound();
  const own = { layout: doc.layout ? JSON.parse(JSON.stringify(doc.layout)) : null };
  const box = h('div', {});
  const specials = [...doc.fields, ['@page', 'Page number'], ['@date', 'Date printed']];
  const draw = () => {
    if (!own.layout) {
      box.replaceChildren(h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, h('p', {}, `${doc.title} print on the standard page.`),
        writable ? h('p', {}, h('button', { class: 'primary', type: 'button', onclick: () => { own.layout = docStart(doc); draw(); } }, 'Lay out your own page')) : null)));
      return;
    }
    // Bands a document has no use for are kept empty, so the page reads the same to the server.
    for (const k of ['group_header', 'group_footer', 'report_header']) own.layout.bands[k] ||= { height: 0, items: [] };
    box.replaceChildren(h('div', { class: 'panel' }, h('div', { class: 'panel-body' },
      layoutEditor(own.layout, () => doc.columns, guard(() => openPdf(`/admin/document-layouts/${doc.key}/preview.pdf`, { layout: own.layout })), () => { own.layout = docStart(doc); draw(); },
        { bands: DOC_BANDS, specials, specialsLabel: 'About the document', columnsLabel: 'Each line', restartLabel: 'Start again from the standard look' }),
      h('p', { class: 'when' }, ['remittance', 'receipt'].includes(doc.key) ? 'Preview uses your newest released payment. A payment that was reversed always says so at the top of each page, unless you place that notice yourself.' : doc.key === 'pension_letter' ? 'Preview uses your newest pension letter. What the letter says is set by the pension rules and stays the same on any page; add words of your own around it.' : doc.key === 'payslip' ? 'Preview uses your newest released pay run, with a page for each person in it.' : doc.key === 'statement' ? 'Preview shows the last three months for the customer you invoiced most recently.' : doc.key === 'delivery_note' ? 'Preview uses your newest shipment. A shipment still being picked prints as a pick list on the standard page; your page is used once it has shipped.' : 'Preview uses your newest document of this kind. A draft or pro forma always says so at the top of each page, unless you place that notice yourself.'))));
  };
  draw();
  shell([box], { title: doc.title, back: '#/doc-layouts', actions: [
    writable && doc.layout ? h('button', { class: 'danger', onclick: guard(async () => { if (!(await dialog('Go back to the standard page?', () => [h('div', {}, `Your own page for ${doc.title.toLowerCase()} is removed, and they print on the standard page again.`)], 'Use the standard page'))) return; await api('DELETE', `/admin/document-layouts/${doc.key}`); go('#/doc-layouts'); setMsg('Back on the standard page.', 'ok'); }) }, 'Use the standard page') : null,
    writable ? h('button', { class: 'primary', onclick: guard(async () => { if (!own.layout) return; await api('PUT', `/admin/document-layouts/${doc.key}`, { layout: own.layout }); await render(); setMsg('Saved. This page is now used for every copy.', 'ok'); }) }, 'Save') : null,
  ] });
}

// ---------- dashboards
// Any number of dashboards, each a set of panels drawn from saved reports: a single figure, a chart or a table.
// Every panel is the report run for whoever is looking, so a dashboard shows nobody more than the reports would.
const DASH_WIDTHS = [['quarter', 'A quarter'], ['third', 'A third'], ['half', 'Half'], ['full', 'Full width']];
const DASH_KINDS = [['figure', 'One figure'], ['chart', 'A chart'], ['table', 'A table']];
const realRows = (out) => (out.rows || []).filter((r) => !r._style);
function dashPanel(w, out) {
  const title = w.title || (out && out.name) || 'Panel';
  const head = h('div', { class: 'panel-head' }, h('h2', {}, title), out && !out.error ? h('a', { class: 'btn mini', href: `#/designer/${w.report_id}`, 'aria-label': `Open the report behind ${title}` }, 'Open') : null);
  const wrap = (body) => h('div', { class: `panel dash-w w-${w.width || 'half'} dash-${w.kind}` }, head, body);
  if (!out) return wrap(h('div', { class: 'panel-body when' }, 'This panel has no report yet.'));
  if (out.error) return wrap(h('div', { class: 'panel-body when' }, out.error));
  const rows = realRows(out);
  if (w.kind === 'figure') {
    const col = out.columns.find((c) => c.key === w.column && (c.kind === 'money' || c.kind === 'qty') && !c.no_total);
    const value = col ? rows.reduce((a, r) => a + (Number(r[col.key]) || 0), 0) : rows.length;
    return wrap(h('div', { class: 'panel-body dash-figure' }, h('strong', {}, col ? asFigure(col, value) : String(value)), h('span', { class: 'muted' }, col ? col.label : rows.length === 1 ? 'row' : 'rows'), out.cut ? h('span', { class: 'muted' }, `${out.cut} of the report`) : null));
  }
  if (w.kind === 'chart') {
    // The report's own chart if it has one; otherwise its first words against its first figure.
    const x = out.columns.find((c) => c.kind !== 'money' && c.kind !== 'qty');
    const y = out.columns.find((c) => c.kind === 'money' || c.kind === 'qty');
    const ch = out.chart || (x && y ? { kind: x.kind === 'date' ? 'line' : 'bar', x: x.key, y: y.key } : null);
    if (ch && rows.length) return wrap(reportChart(out.rows, ch, out.columns, title));
    return wrap(h('div', { class: 'panel-body when' }, rows.length ? 'This report has nothing to chart: it needs a column of words and a column of figures.' : 'No rows.'));
  }
  return wrap(reportResults({ ...out, chart: null }, w.rows || 8)[0]);
}
async function dashboardScreen(id) {
  const started = renderToken;
  const writable = can('reports.write');
  const fresh = id === 'new';
  if (fresh && !writable) return notFound();
  const d = fresh ? { name: '', role_id: null, widgets: [], reports: {} } : await api('GET', `/dashboards/${id}/data`);
  if (started !== renderToken) return;
  const editing = writable && (fresh || state.dashEdit === id);
  state.dashEdit = null;
  if (!editing) {
    const grid = h('div', { class: 'dash-grid' }, d.widgets.map((w) => dashPanel(w, d.reports[w.report_id])));
    shell([d.widgets.length ? grid : h('div', { class: 'panel' }, h('div', { class: 'empty' }, writable ? 'Nothing on this dashboard yet. Choose Edit to add panels from your saved reports.' : 'Nothing on this dashboard yet.'))],
      { title: d.name, actions: [writable ? h('button', { onclick: () => { state.dashEdit = id; render(); } }, 'Edit') : null] });
    return;
  }
  const v = { name: d.name, role_id: d.role_id };
  const widgets = d.widgets.map((w) => ({ ...w }));
  const saved = state.meta.custom_reports || [];
  // What each report's columns are, for choosing the figure to show. Asked for when a report is first chosen.
  const known = Object.fromEntries(Object.entries(d.reports).filter(([, o]) => !o.error).map(([k, o]) => [k, o.columns]));
  const list = h('div', { class: 'dash-edit' });
  const preview = h('div', { class: 'dash-grid' });
  const outs = { ...d.reports };
  const learn = guard(async (rid) => { if (outs[rid]) return; try { outs[rid] = await api('GET', `/designer/${rid}/run`); outs[rid].name = (saved.find((x) => x.id === rid) || {}).name; known[rid] = outs[rid].columns; } catch (e) { outs[rid] = { error: e.message }; } draw(); });
  const draw = () => {
    list.replaceChildren(...widgets.map((w, i) => {
      const figures = (known[w.report_id] || []).filter((c) => (c.kind === 'money' || c.kind === 'qty') && !c.no_total);
      const move = (by) => () => { widgets.splice(i + by, 0, widgets.splice(i, 1)[0]); draw(); };
      return h('div', { class: 'dash-edit-row' },
        h('div', { class: 'field' }, h('label', {}, 'Report'), h('select', { 'aria-label': `Panel ${i + 1} report`, onchange: (e) => { w.report_id = e.target.value; w.column = ''; learn(w.report_id); draw(); } }, saved.some((x) => x.id === w.report_id) ? null : h('option', { value: w.report_id, selected: true }, 'A report that has gone'), saved.map((x) => h('option', { value: x.id, selected: x.id === w.report_id }, x.name)))),
        h('div', { class: 'field' }, h('label', {}, 'Shown as'), h('select', { 'aria-label': `Panel ${i + 1} shown as`, onchange: (e) => { w.kind = e.target.value; if (w.kind === 'figure' && w.width === 'full') w.width = 'quarter'; draw(); } }, DASH_KINDS.map(([k, t]) => h('option', { value: k, selected: k === w.kind }, t)))),
        w.kind === 'figure' ? h('div', { class: 'field' }, h('label', {}, 'Figure'), h('select', { 'aria-label': `Panel ${i + 1} figure`, onchange: (e) => { w.column = e.target.value; draw(); } }, h('option', { value: '', selected: !w.column }, 'Number of rows'), figures.map((c) => h('option', { value: c.key, selected: c.key === w.column }, `Total ${c.label.toLowerCase()}`))))
          : w.kind === 'table' ? h('div', { class: 'field' }, h('label', {}, 'Rows shown'), h('input', { type: 'number', min: 1, max: 100, 'aria-label': `Panel ${i + 1} rows shown`, value: w.rows || 8, oninput: (e) => { const n = Math.round(Number(e.target.value)); if (n >= 1 && n <= 100) { w.rows = n; drawPreview(); } } }))
          : h('div', { class: 'field' }),
        h('div', { class: 'field' }, h('label', {}, 'Width'), h('select', { 'aria-label': `Panel ${i + 1} width`, onchange: (e) => { w.width = e.target.value; drawPreview(); } }, DASH_WIDTHS.map(([k, t]) => h('option', { value: k, selected: k === (w.width || 'half') }, t)))),
        h('div', { class: 'field' }, h('label', {}, 'Title, blank for the report’s name'), h('input', { type: 'text', maxlength: 80, 'aria-label': `Panel ${i + 1} title`, value: w.title || '', oninput: (e) => { w.title = e.target.value; drawPreview(); } })),
        h('div', { class: 'dash-edit-moves' },
          h('button', { class: 'mini', type: 'button', disabled: i === 0, 'aria-label': `Move panel ${i + 1} earlier`, onclick: move(-1) }, 'Earlier'),
          h('button', { class: 'mini', type: 'button', disabled: i === widgets.length - 1, 'aria-label': `Move panel ${i + 1} later`, onclick: move(1) }, 'Later'),
          h('button', { class: 'mini', type: 'button', 'aria-label': `Remove panel ${i + 1}`, onclick: () => { widgets.splice(i, 1); draw(); } }, 'Remove')));
    }));
    drawPreview();
  };
  const drawPreview = () => preview.replaceChildren(...widgets.map((w) => dashPanel(w, outs[w.report_id])));
  const add = h('button', { type: 'button', disabled: !saved.length || widgets.length >= 40, onclick: () => { const rid = saved[0].id; widgets.push({ kind: 'figure', report_id: rid, column: '', width: 'quarter', title: '' }); learn(rid); draw(); } }, 'Add a panel');
  draw();
  const body = () => ({ name: v.name, role_id: v.role_id || null, widgets: widgets.map((w) => ({ kind: w.kind, report_id: w.report_id, width: w.width || 'half', ...(w.title ? { title: w.title } : {}), ...(w.kind === 'figure' && w.column ? { column: w.column } : {}), ...(w.kind === 'table' ? { rows: w.rows || 8 } : {}) })) });
  const save = guard(async () => {
    if (fresh) { const r = await api('POST', '/r/dashboards', body()); await loadSession(); go(`#/dash/${r.id}`); return; }
    await api('PUT', `/r/dashboards/${id}`, body()); await loadSession(); await render(); setMsg('Dashboard saved.', 'ok');
  });
  shell([
    h('div', { class: 'panel' }, h('div', { class: 'panel-body' },
      h('div', { class: 'form-grid' }, field({ name: 'name', label: 'Dashboard name', kind: 'text', required: true }, v, false), can('admin.read') ? field({ name: 'role_id', label: 'Only for this role', kind: 'ref', target: 'roles' }, v, false) : null),
      h('h3', { class: 'builder-head' }, 'Panels'),
      saved.length ? null : h('p', { class: 'when' }, 'A panel shows a saved report. Make and save a report first, under New report.'),
      list, h('p', {}, add))),
    h('h3', { class: 'builder-head dash-preview-head' }, 'How it will look'),
    preview,
  ], { title: fresh ? 'New dashboard' : `Edit ${d.name}`, actions: [
    !fresh ? h('button', { class: 'danger', onclick: guard(async () => { if (!(await dialog(`Delete ${d.name}?`, () => [h('div', {}, 'The dashboard is removed for everyone. The reports it shows are kept.')], 'Delete'))) return; await api('DELETE', `/r/dashboards/${id}`); await loadSession(); go('#/'); }) }, 'Delete') : null,
    h('button', { onclick: () => (fresh ? go('#/') : render()) }, 'Cancel'),
    h('button', { class: 'primary', onclick: save }, 'Save'),
  ] });
}

async function designerScreen(id) {
  const started = renderToken;
  const { rows: sets } = await api('GET', '/designer/datasets');
  const saved = id && id !== 'new' ? await api('GET', `/r/custom_reports/${id}`) : null;
  if (started !== renderToken) return;
  const writable = can('reports.write');
  if (!sets.length) return notFound();
  // A report the assistant drafted arrives here unsaved, to be looked over like any other.
  const drafted = !saved && state.draftReport && sets.some((x) => x.key === state.draftReport.dataset) ? state.draftReport : null;
  state.draftReport = null;
  const d = saved ? saved.definition : drafted || { dataset: sets[0].key, columns: [], filters: [] };
  const v = { name: saved ? saved.name : drafted ? (drafted.title || '') : '', role_id: saved ? saved.role_id : null };
  const holder = h('div', {}, h('div', { class: 'empty' }, 'Choose columns, then run the report.'));
  const builder = h('div', { class: 'panel-body' });
  const OPS = [['eq', 'is'], ['ne', 'is not'], ['contains', 'contains'], ['not_contains', 'does not contain'], ['starts', 'starts with'], ['ends', 'ends with'], ['gt', 'above'], ['ge', 'from'], ['lt', 'below'], ['le', 'up to'], ['between', 'is between'], ['empty', 'is empty'], ['not_empty', 'is not empty']];
  const AGGS = [['', 'Show each'], ['sum', 'Total'], ['avg', 'Average'], ['min', 'Lowest'], ['max', 'Highest'], ['count', 'Count']];
  d.joins ||= [];
  d.filters ||= [];
  // One list of what to order by. A report saved before there could be several is read the same way.
  if (!(d.sorts || []).length && d.sort) d.sorts = [{ key: d.sort, descending: !!d.descending }];
  d.sorts ||= [];
  d.sort = null; d.descending = false;
  // The data a report draws on: the first set, then any set beside it. A column of a later one is named j1.key, j2.key.
  const setOf = (key) => sets.find((x) => x.key === key);
  const sources = () => [{ alias: '', set: setOf(d.dataset) || sets[0] }, ...d.joins.map((j, n) => ({ alias: `j${n + 1}`, set: setOf(j.dataset) })).filter((x) => x.set)];
  const named = (src, key) => (src.alias ? `${src.alias}.${key}` : key);
  d.calcs ||= [];
  const dataCols = (upTo) => sources().slice(0, upTo).flatMap((src) => src.set.columns.map((c) => ({ ...c, key: named(src, c.key), own: c.key, src })));
  // Columns worked out from others. Each is named =key wherever a column is named, and takes the kind its sum would.
  const WORKED = { alias: '=', set: { title: 'Worked out' } };
  const isFigure = (c) => c && (c.kind === 'money' || c.kind === 'qty');
  const calcCols = () => {
    const out = [];
    d.calcs.forEach((c) => {
      const part = (key) => [...dataCols(), ...out].find((x) => x.key === key);
      const l = part(c.left), r = part(c.right);
      const guess = c.op === 'mul' ? ((l && l.kind === 'money') || (r && r.kind === 'money') ? 'money' : 'qty') : c.op === 'div' || c.op === 'pct' ? 'qty' : (l ? l.kind : 'qty');
      out.push({ key: `=${c.key}`, own: c.key, label: c.label || 'Worked out', kind: c.kind || guess, calc: c, src: WORKED });
    });
    return out;
  };
  const allCols = (upTo) => (upTo === undefined ? [...dataCols(), ...calcCols()] : dataCols(upTo));
  const colOf = (key) => allCols().find((c) => c.key === key);
  const labelOf = (key) => { const c = colOf(key); return c ? (d.joins.length ? `${c.src.set.title}: ${c.label}` : c.label) : key; };
  const groupedOptions = (cols, chosen, extra) => {
    const bySource = sources().map((src) => [src, cols.filter((c) => c.src.alias === src.alias)]).filter(([, l]) => l.length);
    const opt = (c) => h('option', { value: c.key, selected: c.key === chosen }, c.label);
    const worked = cols.filter((c) => c.src === WORKED);
    if (worked.length) bySource.push([WORKED, worked]);
    return [extra || null, ...(bySource.length > 1 ? bySource.map(([src, l]) => h('optgroup', { label: src.set.title }, l.map(opt))) : cols.map(opt))];
  };
  // What rows can be matched by: any column, or the record itself where the data is a list of records.
  const matchCols = (src) => [...(src.set.record ? [{ key: named(src, '_id'), own: '_id', label: 'The record itself', src }] : []), ...src.set.columns.map((c) => ({ ...c, key: named(src, c.key), own: c.key, src }))];
  // The likeliest way new data relates to what is there: a column that points at it, either way round.
  const guessMatch = (n) => {
    const j = d.joins[n];
    const mine = { alias: `j${n + 1}`, set: setOf(j.dataset) };
    const earlier = sources().slice(0, n + 1);
    for (const src of earlier) { const c = src.set.columns.find((x) => x.points_to === j.dataset); if (c && mine.set.record) { j.left = named(src, c.key); j.right = '_id'; return; } }
    for (const src of earlier) { const c = mine.set.columns.find((x) => x.points_to === src.set.key); if (c && src.set.record) { j.left = named(src, '_id'); j.right = c.key; return; } }
    j.left = named(earlier[0], earlier[0].set.columns[0].key); j.right = mine.set.columns[0].key;
  };
  // Leaves out whatever names a column that is no longer there, and any worked-out column made from one.
  const tidy = () => {
    for (let n = -1; n !== d.calcs.length;) {
      n = d.calcs.length;
      const there = new Set([...dataCols(), ...calcCols()].map((c) => c.key));
      d.calcs = d.calcs.filter((c) => there.has(c.left) && (c.right == null || c.right === '' || there.has(c.right)));
    }
    const there = new Set(allCols().map((c) => c.key));
    d.columns = d.columns.filter((c) => there.has(c.key));
    d.filters = d.filters.filter((f) => there.has(f.key));
    if (d.pivot && !(there.has(d.pivot.row) && there.has(d.pivot.column) && there.has(d.pivot.value))) d.pivot = null;
    const shown = new Set(d.columns.map((c) => c.key));
    d.sorts = d.sorts.filter((x) => shown.has(x.key));
    d.group_by = (d.group_by || []).filter((g) => shown.has(g));
    if (d.chart && !(shown.has(d.chart.x) && shown.has(d.chart.y))) d.chart = null;
  };
  // Takes a set of data away, or puts another in its place. Any matched through it goes too, and what was chosen from
  // those with it. The sets after them move up, and everything that names one of those moves with it.
  const dropJoin = (n, instead) => {
    const at = (key) => { const m = /^j(\d+)\./.exec(key || ''); return m ? Number(m[1]) - 1 : -1; };
    const gone = new Set([n]);
    d.joins.forEach((j, i) => { if (i > n && gone.has(at(j.left))) gone.add(i); });
    const to = new Map();
    d.joins.forEach((j, i) => { if (!gone.has(i) || (i === n && instead)) to.set(i, to.size + 1); });
    const keep = (key) => !gone.has(at(key));
    const moved = (key) => (at(key) < 0 ? key : `j${to.get(at(key))}.${key.slice(key.indexOf('.') + 1)}`);
    const named2 = (list) => list.filter((x) => keep(x.key)).map((x) => ({ ...x, key: moved(x.key) }));
    d.joins = d.joins.flatMap((j, i) => (i === n && instead ? [instead] : gone.has(i) ? [] : [{ ...j, left: moved(j.left) }]));
    d.calcs = d.calcs.filter((c) => keep(c.left) && keep(c.right)).map((c) => ({ ...c, left: moved(c.left), right: c.right ? moved(c.right) : c.right }));
    d.columns = named2(d.columns); d.filters = named2(d.filters); d.sorts = named2(d.sorts);
    d.group_by = (d.group_by || []).filter(keep).map(moved);
    if (d.chart) d.chart = keep(d.chart.x) && keep(d.chart.y) ? { ...d.chart, x: moved(d.chart.x), y: moved(d.chart.y) } : null;
    if (d.pivot) { const p = d.pivot; d.pivot = [p.row, p.column, p.value].every(keep) ? { ...p, row: moved(p.row), column: moved(p.column), value: moved(p.value) } : null; }
    // Fields on a page laid out by hand are named the same way, and one left behind is taken off when it is next drawn.
    if (d.layout) Object.values(d.layout.bands).forEach((band) => { band.items = band.items.filter((i) => i.kind !== 'field' || keep(i.key)).map((i) => (i.kind === 'field' ? { ...i, key: moved(i.key) } : i)); });
  };
  const sourceOptions = (chosen) => [['Reports', sets.filter((x) => !x.screen)], ['Screens', sets.filter((x) => x.screen)]].filter(([, l]) => l.length).map(([label, l]) => h('optgroup', { label }, l.map((x) => h('option', { value: x.key, selected: x.key === chosen }, x.title))));
  // The printed page, if one has been laid out. Its fields name the report's columns, so a column taken out of the
  // report is taken off the page with it.
  const pageBox = h('div', {});
  const pageCols = () => d.columns.map((c) => { const col = colOf(c.key); const word = (AGGS.find(([a]) => a === (c.agg || '')) || [])[1]; return col ? { key: c.key, kind: c.agg === 'count' ? 'qty' : col.kind, label: c.agg ? `${word} ${col.label.toLowerCase()}` : col.label } : null; }).filter(Boolean);
  const previewPage = guard(() => openPdf('/designer/preview.pdf', d));
  const drawPage = () => {
    if (d.layout) {
      const have = new Set(d.columns.map((c) => c.key));
      LAY_BANDS.forEach(([k]) => { const b = (d.layout.bands[k] ||= { height: 0, items: [] }); b.items = b.items.filter((i) => i.kind !== 'field' || i.key.startsWith('@') || have.has(i.key)); });
    }
    if (d.pivot) { pageBox.replaceChildren(h('p', { class: 'when' }, 'A pivot prints as a table. Take the pivot off to lay out a page by hand.')); return; }
    const fresh = () => { d.layout = layStart(pageCols(), (d.group_by || [])[0], d.layout && d.layout.landscape); drawPage(); };
    if (!d.layout) {
      pageBox.replaceChildren(h('p', { class: 'when' }, 'This report prints as a plain table. Lay out a page of your own to decide exactly what prints where: headings, fields, lines, totals and the logo.'),
        h('p', {}, h('button', { class: 'mini', type: 'button', disabled: !d.columns.length, onclick: fresh }, 'Lay out the printed page')));
      return;
    }
    pageBox.replaceChildren(layoutEditor(d.layout, pageCols, previewPage, fresh),
      h('p', {}, h('button', { class: 'mini danger', type: 'button', onclick: () => { d.layout = null; drawPage(); } }, 'Go back to a plain table')));
  };
  const draw = () => {
    const set = setOf(d.dataset) || sets[0];
    d.dataset = set.key;
    d.joins = d.joins.filter((j) => setOf(j.dataset));
    const cols = allCols();
    drawPage();
    const pick = (c) => {
      const chosen = d.columns.find((x) => x.key === c.key);
      const id2 = 'dc' + (++uid);
      return h('div', { class: 'col-pick' }, h('span', { class: 'col-name' }, h('input', { type: 'checkbox', id: id2, checked: !!chosen, onchange: (e) => {
        if (e.target.checked) d.columns.push({ key: c.key }); else { d.columns = d.columns.filter((x) => x.key !== c.key); tidy(); }
        draw();
      } }), h('label', { for: id2 }, c.label)),
      chosen && !(c.calc && c.calc.of_totals) ? h('select', { 'aria-label': `How to show ${c.label}`, onchange: (e) => { chosen.agg = e.target.value || null; } },
        AGGS.filter(([a]) => c.kind !== 'text' || a === '' || a === 'count').map(([a, t]) => h('option', { value: a, selected: (chosen.agg || '') === a }, t))) : null);
    };
    const colRows = sources().map((src) => [d.joins.length || d.calcs.length ? h('h4', { class: 'source-head' }, src.set.title) : null, h('div', { class: 'col-picks' }, cols.filter((c) => c.src.alias === src.alias).map(pick))]);
    if (d.calcs.length) colRows.push([h('h4', { class: 'source-head' }, 'Worked out'), h('div', { class: 'col-picks' }, cols.filter((c) => c.src === WORKED).map(pick))]);
    // Each worked-out column: a figure, what is done to it, and a second figure or a plain number.
    const CALC_OPS = [['mul', 'times'], ['add', 'plus'], ['sub', 'less'], ['div', 'divided by'], ['pct', 'as a % of']];
    const dropCalc = (key) => { d.calcs = d.calcs.filter((c) => c.key !== key); tidy(); };
    const calcRows = d.calcs.map((c, i) => {
      // Figures from the data, and worked-out ones that come before this one and aren't already from totals.
      const figures = [...dataCols().filter(isFigure), ...calcCols().slice(0, i).filter((x) => isFigure(x) && !x.calc.of_totals)];
      if (!figures.some((x) => x.key === c.left)) c.left = (figures[0] || {}).key || '';
      const byNumber = c.right == null || c.right === '';
      return h('div', { class: 'calc-row' },
        h('div', { class: 'field' }, h('label', {}, 'Called'), h('input', { type: 'text', maxlength: 60, 'aria-label': `Worked-out column ${i + 1} name`, value: c.label || '', oninput: (e) => { c.label = e.target.value; }, onchange: () => draw() })),
        h('div', { class: 'field' }, h('label', {}, 'Take'), h('select', { 'aria-label': `Worked-out column ${i + 1} first figure`, onchange: (e) => { c.left = e.target.value; draw(); } }, groupedOptions(figures, c.left))),
        h('div', { class: 'field' }, h('label', {}, 'And'), h('select', { 'aria-label': `Worked-out column ${i + 1} sum`, onchange: (e) => { c.op = e.target.value; draw(); } }, CALC_OPS.map(([k, t]) => h('option', { value: k, selected: k === c.op }, t)))),
        h('div', { class: 'field' }, h('label', {}, 'This'), h('select', { 'aria-label': `Worked-out column ${i + 1} second figure`, onchange: (e) => { if (e.target.value === '') { c.right = null; c.value = c.value || '1'; } else { c.right = e.target.value; c.value = null; } draw(); } }, groupedOptions(figures, byNumber ? '' : c.right, h('option', { value: '', selected: byNumber }, 'A number')))),
        byNumber ? h('div', { class: 'field' }, h('label', {}, 'Number'), h('input', { type: 'number', step: 'any', 'aria-label': `Worked-out column ${i + 1} number`, value: c.value ?? '', oninput: (e) => { c.value = e.target.value; } })) : h('div', { class: 'field' }),
        h('div', { class: 'field' }, h('label', {}, 'Shown as'), h('select', { 'aria-label': `Worked-out column ${i + 1} shown as`, onchange: (e) => { c.kind = e.target.value || null; draw(); } }, [['', 'Whatever fits'], ['money', 'Money'], ['qty', 'A number']].map(([k, t]) => h('option', { value: k, selected: (c.kind || '') === k }, t)))),
        h('label', { class: 'keep-check', title: 'Works it out from the totals of the two figures, as an average price or a margin percentage needs, in place of adding up each row’s answer' }, h('input', { type: 'checkbox', checked: !!c.of_totals, onchange: (e) => { c.of_totals = e.target.checked; draw(); } }), ' From the totals'),
        h('button', { class: 'mini', type: 'button', 'aria-label': `Remove ${c.label || 'worked-out column'}`, onclick: () => { dropCalc(c.key); draw(); } }, 'Remove'));
    });
    const pivotPick = (part, none) => h('select', { 'aria-label': `Pivot ${part}`, onchange: (e) => {
      if (part === 'row' && !e.target.value) { d.pivot = null; draw(); return; }
      const figure = cols.find((c) => c.kind !== 'text') || cols[0];
      d.pivot = { row: cols[0].key, column: cols[0].key, value: figure.key, agg: figure.kind === 'text' ? 'count' : 'sum', ...(d.pivot || {}), [part]: e.target.value };
      draw();
    } }, groupedOptions(cols.filter((c) => part !== 'value' || c.kind !== 'text'), d.pivot && d.pivot[part], none ? h('option', { value: '' }, none) : null));
    const joinRows = d.joins.map((j, n) => {
      const mine = { alias: `j${n + 1}`, set: setOf(j.dataset) };
      const earlier = sources().slice(0, n + 1);
      return h('div', { class: 'join-row' },
        h('div', { class: 'field' }, h('label', {}, n ? 'And with' : 'Combined with'), h('select', { 'aria-label': `More data ${n + 1}`, onchange: (e) => { dropJoin(n, { dataset: e.target.value, keep_unmatched: j.keep_unmatched }); guessMatch(n); tidy(); draw(); } }, sourceOptions(j.dataset))),
        h('div', { class: 'field' }, h('label', {}, 'Matched where'), h('select', { 'aria-label': `Match ${n + 1}, from the data already there`, onchange: (e) => { j.left = e.target.value; } },
          earlier.map((src) => h('optgroup', { label: src.set.title }, matchCols(src).map((c) => h('option', { value: c.key, selected: c.key === j.left }, c.label)))))),
        h('div', { class: 'field' }, h('label', {}, `is the same as, in ${mine.set.title.toLowerCase()}`), h('select', { 'aria-label': `Match ${n + 1}, in the new data`, onchange: (e) => { j.right = e.target.value; } },
          matchCols(mine).map((c) => h('option', { value: c.own, selected: c.own === j.right }, c.label)))),
        h('label', { class: 'keep-check' }, h('input', { type: 'checkbox', checked: !!j.keep_unmatched, onchange: (e) => { j.keep_unmatched = e.target.checked; } }), ' Keep rows with no match'),
        h('button', { class: 'mini', type: 'button', 'aria-label': `Remove ${mine.set.title}`, onclick: () => { dropJoin(n); tidy(); draw(); } }, 'Remove'));
    });
    const valueBox = (f) => {
      if (f.op === 'empty' || f.op === 'not_empty') return h('span', { class: 'filter-novalue' });
      const kind = (colOf(f.key) || {}).kind;
      const type = kind === 'date' ? 'date' : 'text';
      if (f.op !== 'between') return h('input', { type, 'aria-label': 'Filter value', value: f.value || '', oninput: (e) => { f.value = e.target.value; } });
      const parts = String(f.value || '').split(',');
      const part = (i, word) => h('input', { type, 'aria-label': `Filter ${word} value`, placeholder: word, value: (parts[i] || '').trim(), oninput: (e) => { parts[i] = e.target.value; f.value = `${parts[0] || ''},${parts[1] || ''}`; } });
      return [part(0, 'first'), part(1, 'last')];
    };
    const filterRows = d.filters.map((f, i) => h('div', { class: 'toolbar' },
      h('select', { 'aria-label': 'Filter column', onchange: (e) => { f.key = e.target.value; draw(); } }, groupedOptions(cols, f.key)),
      h('select', { 'aria-label': 'Filter test', onchange: (e) => { f.op = e.target.value; draw(); } }, OPS.map(([o, t]) => h('option', { value: o, selected: o === f.op }, t))),
      valueBox(f),
      h('label', { class: 'ask-when' }, h('input', { type: 'checkbox', checked: !!f.ask, onchange: (e) => { f.ask = e.target.checked; } }), ' Ask when run'),
      h('button', { class: 'mini', type: 'button', onclick: () => { d.filters.splice(i, 1); draw(); } }, 'Remove')));
    const shownCols = d.columns.map((c) => colOf(c.key)).filter(Boolean);
    const sortRows = d.sorts.map((x, i) => h('div', { class: 'toolbar' },
      h('select', { 'aria-label': `Sort ${i + 1}`, onchange: (e) => { x.key = e.target.value; } }, shownCols.map((c) => h('option', { value: c.key, selected: c.key === x.key }, labelOf(c.key)))),
      h('select', { 'aria-label': `Sort ${i + 1} direction`, onchange: (e) => { x.descending = e.target.value === 'desc'; } }, h('option', { value: 'asc', selected: !x.descending }, 'Smallest or earliest first'), h('option', { value: 'desc', selected: !!x.descending }, 'Largest or latest first')),
      h('button', { class: 'mini', type: 'button', onclick: () => { d.sorts.splice(i, 1); draw(); } }, 'Remove')));
    builder.replaceChildren(...[
      h('h3', { class: 'builder-head' }, 'Data'),
      h('div', { class: 'form-grid' },
        h('div', { class: 'field' }, h('label', {}, 'Start from'), h('select', { 'aria-label': 'Data', onchange: (e) => { d.dataset = e.target.value; d.joins = []; d.columns = []; d.calcs = []; d.filters = []; d.sorts = []; d.group_by = []; d.pivot = null; d.chart = null; draw(); } }, sourceOptions(d.dataset)))),
      ...joinRows,
      h('p', {}, h('button', { class: 'mini', type: 'button', disabled: d.joins.length >= 6, onclick: () => {
        // Starts with whatever the data already there points at, if anything does.
        const pointed = sources().flatMap((src) => src.set.columns.map((c) => c.points_to)).find((k) => k && setOf(k) && !sources().some((src) => src.set.key === k));
        d.joins.push({ dataset: pointed || sets.find((x) => x.key !== d.dataset).key, keep_unmatched: false });
        guessMatch(d.joins.length - 1);
        draw();
      } }, 'Combine with more data')),
      h('h3', { class: 'builder-head' }, 'Columns'),
      ...colRows,
      h('h3', { class: 'builder-head' }, 'Worked-out columns'),
      ...calcRows,
      h('p', {}, h('button', { class: 'mini', type: 'button', disabled: d.calcs.length >= 20 || !dataCols().some(isFigure), onclick: () => {
        const first = dataCols().find(isFigure);
        const key = 'k' + Math.random().toString(36).slice(2, 9);
        d.calcs.push({ key, label: `Worked out ${d.calcs.length + 1}`, left: first.key, op: 'mul', right: null, value: '1', kind: null, of_totals: false });
        d.columns.push({ key: `=${key}` });
        draw();
      } }, 'Add a worked-out column')),
      h('h3', { class: 'builder-head' }, 'Only rows where'),
      ...filterRows,
      h('p', { class: 'toolbar' }, h('button', { class: 'mini', type: 'button', onclick: () => { d.filters.push({ key: cols[0].key, op: 'eq', value: '' }); draw(); } }, 'Add filter'),
        d.filters.length > 1 ? h('select', { 'aria-label': 'How filters combine', onchange: (e) => { d.match_any = e.target.value === 'any'; } }, h('option', { value: 'all', selected: !d.match_any }, 'Rows must pass every filter'), h('option', { value: 'any', selected: !!d.match_any }, 'Rows must pass any one filter')) : null),
      h('h3', { class: 'builder-head' }, 'Order'),
      ...sortRows,
      h('p', {}, h('button', { class: 'mini', type: 'button', disabled: !shownCols.length || d.sorts.length >= 5, onclick: () => { d.sorts.push({ key: (shownCols.find((c) => !d.sorts.some((x) => x.key === c.key)) || shownCols[0]).key, descending: false }); draw(); } }, d.sorts.length ? 'Then sort by' : 'Sort by')),
      h('h3', { class: 'builder-head' }, 'Layout'),
      h('div', { class: 'form-grid' },
        h('div', { class: 'field' }, h('label', {}, 'Title on the page'), h('input', { type: 'text', 'aria-label': 'Title on the page', value: d.title || '', oninput: (e) => { d.title = e.target.value; } })),
        h('div', { class: 'field' }, h('label', {}, 'Group with subtotals by'), h('select', { 'aria-label': 'Group by', onchange: (e) => { d.group_by = e.target.value ? [e.target.value] : []; } }, h('option', { value: '' }, 'No groups'), d.columns.filter((x) => !x.agg).map((x) => h('option', { value: x.key, selected: (d.group_by || [])[0] === x.key }, labelOf(x.key))))),
        h('div', { class: 'field' }, h('label', {}, 'Chart'), h('select', { 'aria-label': 'Chart kind', onchange: (e) => { d.chart = e.target.value ? { ...(d.chart || {}), kind: e.target.value, x: (d.chart && d.chart.x) || (d.columns[0] && d.columns[0].key) || '', y: (d.chart && d.chart.y) || (d.columns[1] && d.columns[1].key) || '' } : null; draw(); } }, [['', 'No chart'], ['bar', 'Bars'], ['line', 'Line']].map(([k, t]) => h('option', { value: k, selected: ((d.chart && d.chart.kind) || '') === k }, t)))),
        d.chart ? h('div', { class: 'field' }, h('label', {}, 'Along the bottom'), h('select', { 'aria-label': 'Chart along the bottom', onchange: (e) => { d.chart.x = e.target.value; } }, d.columns.map((x) => h('option', { value: x.key, selected: d.chart.x === x.key }, labelOf(x.key))))) : null,
        d.chart ? h('div', { class: 'field' }, h('label', {}, 'Height of each'), h('select', { 'aria-label': 'Chart height', onchange: (e) => { d.chart.y = e.target.value; } }, d.columns.map((x) => h('option', { value: x.key, selected: d.chart.y === x.key }, labelOf(x.key))))) : null),
      can('admin.read') ? h('div', { class: 'form-grid' }, field({ name: 'role_id', label: 'Only for this role', kind: 'ref', target: 'roles' }, v, !writable)) : null,
      h('h3', { class: 'builder-head' }, 'Printed page'),
      pageBox,
      h('h3', { class: 'builder-head' }, 'Pivot, in place of the columns above'),
      h('div', { class: 'form-grid' },
        h('div', { class: 'field' }, h('label', {}, 'Rows'), pivotPick('row', 'No pivot')),
        d.pivot ? h('div', { class: 'field' }, h('label', {}, 'Across'), pivotPick('column')) : null,
        d.pivot ? h('div', { class: 'field' }, h('label', {}, 'Figure'), pivotPick('value')) : null)].flat(Infinity).filter(Boolean));
  };
  draw();
  const show = (out) => { holder.replaceChildren(h('div', { class: 'panel report' }, reportResults(out))); };
  // A question left blank is sent as blank, so the file leaves that filter off as the screen does.
  const answers = () => { const p = new URLSearchParams(); (d.filters || []).forEach((f, i) => { if (f.ask) p.set(`f${i}`, f.value || ''); }); return String(p) ? `?${p}` : ''; };
  const run = guard(async () => show(await api('POST', '/designer/run', d)));
  const save = guard(async () => {
    const body = { name: v.name, dataset: d.dataset, definition: d, role_id: v.role_id || null };
    if (saved) { await api('PUT', `/r/custom_reports/${id}`, body); await loadSession(); setMsg('Report saved.', 'ok'); }
    else { const r = await api('POST', '/r/custom_reports', body); await loadSession(); location.hash = `#/designer/${r.id}`; }
  });
  const actions = [
    saved ? h('button', { onclick: guard(() => download(`/designer/${id}/export.pdf` + answers())) }, 'PDF') : null,
    saved ? h('button', { onclick: guard(() => download(`/designer/${id}/export.xlsx` + answers())) }, 'Excel') : null,
    saved ? h('button', { onclick: guard(() => download(`/designer/${id}/export.csv` + answers())), title: 'Download this report to open in a spreadsheet' }, 'Export CSV') : null,
    saved && writable ? h('button', { onclick: guard(async () => {
      // Onto a dashboard that is already there, or the first panel of a new one.
      const all = state.meta.dashboards || [];
      const pick = { dash: all.length ? all[0].id : '', name: '', kind: 'table' };
      // Typing a name means a new one, so a name is never quietly dropped onto a dashboard already there.
      const which = h('select', { 'aria-label': 'Dashboard', onchange: (e) => { pick.dash = e.target.value; } }, all.map((x) => h('option', { value: x.id }, x.name)), h('option', { value: '' }, 'A new dashboard'));
      const ok = await dialog('Add to a dashboard', () => [
        h('div', { class: 'field' }, h('label', {}, 'Dashboard'), which),
        h('div', { class: 'field' }, h('label', {}, 'Name, for a new one'), h('input', { type: 'text', 'aria-label': 'New dashboard name', oninput: (e) => { pick.name = e.target.value; if (pick.name.trim()) { pick.dash = ''; which.value = ''; } } })),
        h('div', { class: 'field' }, h('label', {}, 'Shown as'), h('select', { 'aria-label': 'Shown as', onchange: (e) => { pick.kind = e.target.value; } }, DASH_KINDS.map(([k, t]) => h('option', { value: k, selected: k === pick.kind }, t))))], 'Add', async () => {
        const panel = { kind: pick.kind, report_id: id, width: pick.kind === 'figure' ? 'quarter' : 'half' };
        if (pick.dash) { const cur2 = await api('GET', `/r/dashboards/${pick.dash}`); await api('PUT', `/r/dashboards/${pick.dash}`, { name: cur2.name, role_id: cur2.role_id || null, widgets: [...(cur2.widgets || []), panel] }); return pick.dash; }
        if (!pick.name.trim()) throw new Error('Give the new dashboard a name.');
        return (await api('POST', '/r/dashboards', { name: pick.name.trim(), widgets: [panel] })).id;
      });
      if (ok) { await loadSession(); state.dashEdit = ok; go(`#/dash/${ok}`); }
    }) }, 'Add to a dashboard') : null,
    saved && writable ? h('button', { class: 'danger', onclick: guard(async () => { if (!(await dialog(`Delete ${saved.name}?`, () => [h('div', {}, 'The report is removed for everyone, and any dashboard panel that shows it is left empty.')], 'Delete'))) return; await api('DELETE', `/r/custom_reports/${id}`); await loadSession(); go('#/designer/new'); }) }, 'Delete') : null,
    writable ? h('button', { onclick: save }, 'Save') : null,
    h('button', { class: 'primary', onclick: run }, 'Run'),
  ];
  // A saved report opens as a report: its questions and its results, with the design folded away.
  const questions = (d.filters || []).map((f) => ({ f, c: colOf(f.key) })).filter((q) => q.f.ask && q.c);
  const strip = (saved || drafted) && questions.length ? h('div', { class: 'panel' }, h('form', { class: 'panel-body form-grid', onsubmit: (e) => { e.preventDefault(); run(); } },
    questions.map(({ f, c }) => {
      const type = c.kind === 'date' ? 'date' : 'text';
      if (f.op !== 'between') return h('div', { class: 'field' }, h('label', {}, c.label), h('input', { type, 'aria-label': `Question: ${c.label}`, value: f.value || '', oninput: (e) => { f.value = e.target.value; } }));
      // A range is asked as its two ends. One left blank leaves it open at that end; both, and the filter isn't applied.
      const parts = String(f.value || '').split(',');
      const end = (i, word) => h('div', { class: 'field' }, h('label', {}, `${c.label}, ${word}`), h('input', { type, 'aria-label': `Question: ${c.label}, ${word}`, value: (parts[i] || '').trim(), oninput: (e) => { parts[i] = e.target.value; f.value = parts[0] || parts[1] ? `${parts[0] || ''},${parts[1] || ''}` : ''; } }));
      return [end(0, 'from'), end(1, 'to')];
    }),
    h('button', { type: 'submit', class: 'sr-submit', tabindex: -1, 'aria-hidden': 'true' }, 'Run'))) : null;
  const design = h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, field({ name: 'name', label: 'Report name', kind: 'text' }, v, !writable)), builder);
  const draftNote = drafted ? h('div', { class: 'panel' }, h('div', { class: 'panel-body when' }, 'Drafted by Ask Keelson from your request, and not saved. Check that it shows what you meant: the design is below, and Save keeps it.')) : null;
  shell([draftNote, strip, saved || drafted ? h('details', { class: 'design' }, h('summary', {}, 'Design'), design) : design, h('div', { class: 'files-gap' }, holder)], { title: saved ? ((d.title) || saved.name) : drafted ? (d.title || 'New report') : 'New report', actions });
  if (saved || drafted) run();
}

// ---------- group reports
// One choice for each feature, with the price worked out as they go. The server checks it all again when it is added.
async function configureScreen(id) {
  const started = renderToken;
  const d = await api('GET', `/configurators/${id}/options`);
  if (started !== renderToken) return;
  const features = [...new Set(d.options.map((o) => o.feature))];
  const picks = Object.fromEntries(features.map((f) => [f, d.options.find((o) => o.feature === f).id]));
  const v = { order_id: null, qty: '1' };
  const priceBox = h('div', { class: 'big-figure' });
  const showPrice = () => { priceBox.textContent = money(Number(d.base_price) + Object.values(picks).reduce((sum, p) => sum + Number(d.options.find((o) => o.id === p).price_add), 0)); };
  showPrice();
  const panel = h('div', { class: 'panel' }, h('div', { class: 'panel-body form-grid' },
    features.map((f) => h('div', { class: 'field' }, h('label', {}, f), h('select', { 'aria-label': f, onchange: (e) => { picks[f] = e.target.value; showPrice(); } },
      d.options.filter((o) => o.feature === f).map((o) => h('option', { value: o.id }, Number(o.price_add) ? `${o.choice}, adds ${money(o.price_add)}` : o.choice))))),
    field({ name: 'qty', label: 'Quantity', kind: 'qty' }, v, false),
    field({ name: 'order_id', label: 'Draft order to add it to', kind: 'ref', target: 'sales_orders', required: true }, v, false)),
    h('div', { class: 'panel-body' }, h('div', { class: 'muted' }, 'Price each, before any discount or tax'), priceBox));
  shell([panel], { title: d.name, actions: [h('button', { class: 'primary', onclick: guard(async () => {
    if (!v.order_id) { setMsg('Choose a draft order first.', 'error'); return; }
    await api('POST', `/configurators/${id}/build`, { order_id: v.order_id, qty: v.qty, choices: Object.values(picks) });
    go(`#/r/sales_orders/${v.order_id}`);
  }) }, 'Add to order')] });
}

// Moving in from another system. Each file loads whole or not at all, and the difference shows what is left to agree.
async function openingScreen() {
  const started = renderToken;
  const st = await api('GET', '/opening/status');
  if (started !== renderToken) return;
  const v = { date: today() };
  const KINDS = [
    ['customers', 'What customers owe', 'customer,reference,due_date,amount', 'One row for each open invoice. A credit is a negative amount. Add currency and rate columns for other currencies.'],
    ['vendors', 'What you owe vendors', 'vendor,reference,due_date,amount', 'One row for each unpaid bill. A credit is a negative amount.'],
    ['stock', 'What is on the shelves', 'sku,warehouse,qty,unit_cost', 'Add lots or bin columns where they apply.'],
    ['ledger', 'Everything else in the ledger', 'account,debit,credit', 'Your closing trial balance, leaving out receivables, payables and stock, which the files above build.'],
  ];
  const agree = Number(st.difference) === 0;
  const panels = KINDS.map(([kind, title, heading, help]) => {
    const text = { body: '' };
    const done = st.batches.filter((b) => b.kind === kind);
    return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, title)), h('div', { class: 'panel-body' },
      h('p', { class: 'muted' }, help),
      h('p', { class: 'muted' }, 'Heading row: ', h('code', {}, heading)),
      h('textarea', { rows: 5, 'aria-label': `${title} as CSV`, oninput: (e) => { text.body = e.target.value; } }),
      h('p', {}, h('input', { type: 'file', accept: '.csv,text/csv', 'aria-label': `${title} from a file`, onchange: guard(async (e) => { const f = e.target.files[0]; if (f) { text.body = await f.text(); e.target.closest('.panel-body').querySelector('textarea').value = text.body; } }) }),
        ' ', h('button', { onclick: guard(async () => {
          const d = await api('POST', `/opening/${kind}?date=${v.date}`, undefined, text.body);
          await render();
          setMsg(`${title}: ${d.rows} rows loaded.`, 'ok');
        }) }, 'Load')),
      done.length ? h('p', { class: 'muted' }, done.map((b) => `${b.rows} rows at ${fmtDate(b.date)}`).join(', ')) : null));
  });
  shell([
    h('div', { class: 'panel' }, h('div', { class: 'panel-body form-grid' },
      field({ name: 'date', label: 'Balances are as at', kind: 'date' }, v, false),
      h('div', { class: 'field' }, h('label', {}, agree ? 'Opening balances agree' : 'Still to agree'), h('div', { class: 'big-figure' }, money(st.difference))))),
    ...panels,
  ], { title: 'Opening balances' });
}

// A till receipt, narrow enough for a receipt printer, with the menus left off the paper.
async function receiptScreen(id) {
  const started = renderToken;
  const r = await api('GET', `/pos/receipt/${id}`);
  if (started !== renderToken) return;
  const row = (a, b) => h('div', { class: 'receipt-row' }, h('span', {}, a), h('span', {}, b));
  const slip = h('div', { class: 'receipt' },
    h('h2', {}, r.company),
    r.address ? h('p', {}, r.address) : null,
    r.tax_number ? h('p', {}, `VAT number ${r.tax_number}`) : null,
    h('p', {}, `${r.refund ? 'Refund' : 'Sale'} ${r.number}, ${fmtDateTime(r.at)}`),
    r.lines.map((l) => row(`${qty(l.qty)} x ${l.description}${l.tax ? ` (${l.tax})` : ''}`, money(l.amount))),
    h('hr', {}),
    row('Net', money(r.subtotal)), row('VAT', money(r.tax_total)), h('div', { class: 'receipt-total' }, row(r.refund ? 'Refunded' : 'Total', money(r.total))),
    Number(r.cash) ? row(r.refund ? 'In cash' : 'Cash', money(Number(r.cash) + Number(r.change))) : null,
    Number(r.card) ? row(r.refund ? 'To card' : 'Card', money(r.card)) : null,
    Number(r.change) ? row('Change', money(r.change)) : null,
    r.footer ? h('p', {}, r.footer) : null);
  shell([slip], { title: 'Receipt', back: '#/pos', actions: [h('button', { class: 'primary', onclick: () => window.print() }, 'Print')] });
}

// The till. The things pressed all day sit at the bottom, and stay where they are as the basket grows.
async function posScreen() {
  const started = renderToken;
  const { rows: tills } = await api('GET', '/r/pos_registers?limit=50&filter.active=true');
  if (started !== renderToken) return;
  if (!tills.length) { shell([h('div', { class: 'empty' }, h('p', {}, 'No tills are set up yet.'), h('a', { class: 'btn', href: '#/r/pos_registers/new' }, 'Add a till'))], { title: 'Till' }); return; }
  const remembered = localStorage.getItem('ks-till');
  let till = tills.find((t) => t.id === remembered) || tills[0];
  const basket = [];
  let lastSale = null;
  const pay = { cash: '', card: '' };
  let total = null;
  const body = h('div', {});
  const sum = h('div', { class: 'big-figure' }, money(0));
  let priced = 0;
  const preview = async (session) => {
    const mine = ++priced;
    if (!basket.length) { total = 0; sum.textContent = money(0); return; }
    const r = await api('POST', '/pos/sale', { session_id: session, lines: basket.map((l) => ({ item_id: l.id, qty: String(l.qty) })), preview: true });
    if (mine !== priced) return; // The basket has changed since.
    total = r.total;
    sum.textContent = money(total);
  };
  const draw = async () => {
    const st = await api('GET', `/pos/registers/${till.id}`);
    if (!st.session_id) {
      const open = { opening_float: '0' };
      body.replaceChildren(h('div', { class: 'panel' }, h('div', { class: 'panel-body form-grid' }, field({ name: 'opening_float', label: 'Float in the drawer', kind: 'money' }, open, false),
        h('div', { class: 'field' }, h('label', {}, ' '), h('button', { class: 'primary', onclick: guard(async () => { await api('POST', '/r/pos_sessions', { register_id: till.id, opening_float: open.opening_float }); await draw(); }) }, 'Open till')))));
      return;
    }
    const scan = h('input', { type: 'text', 'aria-label': 'Scan or search for an item', placeholder: 'Scan or type a code, then Enter', autocomplete: 'off' });
    const rows = h('tbody', {});
    const drawRows = () => {
      rows.replaceChildren(...(basket.length ? basket.map((l, i) => h('tr', {}, h('td', {}, l.label),
        h('td', { class: 'n' }, h('input', { type: 'number', min: '0', step: 'any', 'aria-label': `Quantity of ${l.label}`, class: 'qty-input', value: l.qty, onchange: guard(async (e) => { l.qty = Number(e.target.value) || 1; await preview(st.session_id); }) })),
        h('td', {}, h('button', { class: 'mini', 'aria-label': `Remove ${l.label}`, onclick: guard(async () => { basket.splice(i, 1); drawRows(); await preview(st.session_id); }) }, 'Remove')))) : [h('tr', {}, h('td', { colspan: 3 }, 'Nothing yet.'))]));
    };
    drawRows();
    scan.addEventListener('keydown', guard(async (e) => {
      if (e.key !== 'Enter' || !scan.value.trim()) return;
      const { rows: found } = await api('GET', `/r/items/lookup?q=${encodeURIComponent(scan.value.trim())}`);
      if (!found.length) { setMsg(`Nothing matches ${scan.value.trim()}.`, 'error'); return; }
      if (found.length > 1 && !found[0].exact) { setMsg(`${found.length === 20 ? 'Many' : found.length} items match ${scan.value.trim()}. Type more of the code.`, 'error'); return; }
      const hit = basket.find((l) => l.id === found[0].id);
      if (hit) hit.qty += 1; else basket.push({ id: found[0].id, label: found[0].label, qty: 1 });
      scan.value = '';
      drawRows();
      await preview(st.session_id);
    }));
    const cash = h('input', { type: 'number', min: '0', step: '0.01', 'aria-label': 'Cash handed over', oninput: (e) => { pay.cash = e.target.value; } });
    const card = h('input', { type: 'number', min: '0', step: '0.01', 'aria-label': 'Paid by card', oninput: (e) => { pay.card = e.target.value; } });
    const finish = guard(async () => {
      if (!basket.length) { setMsg('Add an item first.', 'error'); return; }
      const r = await api('POST', '/pos/sale', { session_id: st.session_id, lines: basket.map((l) => ({ item_id: l.id, qty: String(l.qty) })), cash: pay.cash || '0', card: pay.card || '0' });
      basket.length = 0;
      pay.cash = ''; pay.card = '';
      sum.textContent = money(0);
      lastSale = r;
      await draw();
      setMsg(`${r.number} done. Change: ${money(r.change)}.`, 'ok');
    });
    const counted = { counted: '' };
    // Back over the counter: find the sale, say what came back and how the money goes.
    const backBox = h('div', {});
    const back = { number: '', method: 'cash' };
    const findSale = guard(async () => {
      const found = await api('GET', `/pos/sales/${encodeURIComponent(back.number.trim())}`);
      const qtys = found.lines.map(() => '0');
      backBox.replaceChildren(h('table', { class: 'access' }, h('tbody', {}, found.lines.map((l, i) => h('tr', {}, h('td', {}, l.label), h('td', { class: 'n' }, h('input', { type: 'number', min: '0', max: l.qty, step: 'any', class: 'qty-input', 'aria-label': `Coming back: ${l.label}`, value: '0', oninput: (e) => { qtys[i] = e.target.value; } })), h('td', {}, `of ${qty(l.qty)}`))))),
        h('div', { class: 'form-grid' }, h('div', { class: 'field' }, h('label', {}, 'Money goes back by'), h('select', { 'aria-label': 'Refund by', onchange: (e) => { back.method = e.target.value; } }, h('option', { value: 'cash' }, 'Cash'), h('option', { value: 'card' }, 'Card'))),
          h('div', { class: 'field' }, h('label', {}, ' '), h('button', { onclick: guard(async () => {
            const lines = found.lines.map((l, i) => ({ item_id: l.item_id, qty: qtys[i] })).filter((l) => Number(l.qty) > 0);
            const r = await api('POST', '/pos/refund', { session_id: st.session_id, sale_id: found.sale_id, lines, method: back.method });
            lastSale = { invoice_id: r.invoice_id, number: r.number };
            await draw();
            setMsg(`${r.number}: ${money(r.total)} refunded.`, 'ok');
          }) }, 'Give refund'))));
    });
    body.replaceChildren(
      lastSale ? h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, h('a', { class: 'btn', href: `#/receipt/${lastSale.invoice_id}` }, `Receipt for ${lastSale.number}`))) : null,
      h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, h('div', { class: 'field' }, h('label', {}, 'Item'), scan))),
      h('div', { class: 'panel' }, h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, h('th', { scope: 'col' }, 'Item'), h('th', { class: 'n', scope: 'col' }, 'Quantity'), h('th', { scope: 'col' }, ''))), rows))),
      h('details', { class: 'design' }, h('summary', {}, 'Give a refund'),
        h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, h('div', { class: 'form-grid' }, field({ name: 'number', label: 'Number on the receipt', kind: 'text' }, back, false), h('div', { class: 'field' }, h('label', {}, ' '), h('button', { onclick: findSale }, 'Find sale'))), backBox))),
      h('details', { class: 'design' }, h('summary', {}, `Close the till (${money(st.takings)} taken, ${money(st.expected_cash)} should be in the drawer)`),
        h('div', { class: 'panel' }, h('div', { class: 'panel-body form-grid' }, field({ name: 'counted', label: 'Cash counted', kind: 'money' }, counted, false),
          h('div', { class: 'field' }, h('label', {}, ' '), h('button', { onclick: guard(async () => { await api('POST', `/r/pos_sessions/${st.session_id}/actions/close`, counted); setMsg('Till closed.', 'ok'); await draw(); }) }, 'Count and close'))))),
      h('div', { class: 'panel till-bar' }, h('div', { class: 'panel-body form-grid' },
        h('div', { class: 'field' }, h('label', {}, 'To pay'), sum),
        h('div', { class: 'field' }, h('label', {}, 'Cash'), cash),
        h('div', { class: 'field' }, h('label', {}, 'Card'), card),
        h('div', { class: 'field' }, h('label', {}, ' '), h('button', { class: 'primary', onclick: finish }, 'Complete sale')))));
    scan.focus();
  };
  const chooser = tills.length > 1 ? h('select', { 'aria-label': 'Till', onchange: guard(async (e) => { till = tills.find((t) => t.id === e.target.value); localStorage.setItem('ks-till', till.id); basket.length = 0; await draw(); }) }, tills.map((t) => h('option', { value: t.id, selected: t.id === till.id }, t.name))) : null;
  shell([body], { title: 'Till', actions: chooser ? [chooser] : [] });
  await guard(draw)();
}

// A scanner types the code and presses Enter, so the box keeps focus and the result stays put.
// ---------- guided warehouse work
async function pickQueueScreen() {
  const started = renderToken;
  const { rows } = await api('GET', '/guided/queue');
  if (started !== renderToken) return;
  shell([h('div', { class: 'panel' }, rows.length ? h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, ['Shipment', 'Customer', 'Warehouse', 'Lines', 'Who has it'].map((t) => h('th', {}, t)))),
    h('tbody', {}, rows.map((r) => h('tr', { class: 'link', tabindex: 0, onclick: () => go(`#/pick/${r.id}`), onkeydown: (e) => { if (e.key === 'Enter') go(`#/pick/${r.id}`); } }, h('td', {}, r.number), h('td', {}, r.customer), h('td', {}, r.warehouse), h('td', {}, String(r.lines)), h('td', {}, r.picker || '')))))) : h('div', { class: 'empty' }, 'Nothing is waiting to be picked.'))], { title: 'Pick' });
}

async function pickScreen(id) {
  const started = renderToken;
  const big = h('div', { class: 'guide-where' });
  const what = h('div', { class: 'guide-what' });
  const v = { bin: '', code: '', lot: '', qty: '' };
  const boxes = {
    bin: h('input', { type: 'text', autocomplete: 'off', 'aria-label': 'Bin', placeholder: 'Scan the bin', oninput: (e) => { v.bin = e.target.value; } }),
    code: h('input', { type: 'text', autocomplete: 'off', 'aria-label': 'Item', placeholder: 'Scan the item', oninput: (e) => { v.code = e.target.value; } }),
    lot: h('input', { type: 'text', autocomplete: 'off', 'aria-label': 'Lot or serial', placeholder: 'Scan the lot or serial', oninput: (e) => { v.lot = e.target.value; } }),
    qty: h('input', { type: 'number', min: 0, step: 'any', 'aria-label': 'How many' , oninput: (e) => { v.qty = e.target.value; } }),
  };
  const lotField = h('div', { class: 'field' }, h('label', {}, 'Lot or serial'), boxes.lot);
  const done = h('div', {});
  const form = h('div', { class: 'form-grid' });
  const draw = (t, left) => {
    if (!t) { big.textContent = 'All picked'; what.textContent = ''; form.hidden = true; done.replaceChildren(h('p', {}, 'Nothing left on this shipment.'), h('a', { class: 'btn', href: '#/pick' }, 'Back to the queue')); return; }
    big.textContent = t.bin ? `Go to ${t.bin}` : 'Not on a shelf';
    what.textContent = `${t.sku} ${t.name}: ${qty(t.qty)} ${t.uom || ''}${t.lot ? `, lot ${t.lot}` : ''}. ${left} left to do.`;
    lotField.hidden = t.tracking === 'none';
    boxes.qty.value = String(Number(t.qty)); v.qty = boxes.qty.value;
    boxes.bin.value = ''; v.bin = ''; boxes.code.value = ''; v.code = ''; boxes.lot.value = ''; v.lot = '';
    boxes.bin.focus();
  };
  const submit = once(guard(async () => {
    const r = await api('POST', `/guided/pick/${id}`, { bin: v.bin, code: v.code, lot: v.lot, qty: v.qty || null });
    setMsg(`Picked ${qty(r.picked)} of ${r.sku}.`, 'ok');
    draw(r.next, r.left);
  }));
  const enterGoes = (from, to) => from.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); if (to) to.focus(); else submit(); } });
  enterGoes(boxes.bin, boxes.code); enterGoes(boxes.code, null); enterGoes(boxes.lot, null); enterGoes(boxes.qty, null);
  form.append(h('div', { class: 'field' }, h('label', {}, 'Bin'), boxes.bin), h('div', { class: 'field' }, h('label', {}, 'Item'), boxes.code), lotField, h('div', { class: 'field' }, h('label', {}, 'How many'), boxes.qty), h('div', { class: 'field' }, h('label', {}, '\u00a0'), h('button', { class: 'primary', onclick: submit }, 'Confirm pick')));
  const d = await api('GET', `/guided/pick/${id}`);
  if (started !== renderToken) return;
  shell([h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, big, what, form, done))], { title: `Pick ${d.number} for ${d.customer}`, back: '#/pick' });
  draw(d.next, d.left);
}

async function putAwayScreen() {
  const started = renderToken;
  const { rows } = await api('GET', '/guided/put-away');
  if (started !== renderToken) return;
  const row = (r) => {
    const v = { to: r.suggested || '' };
    const box = h('input', { type: 'text', autocomplete: 'off', 'aria-label': `Put ${r.sku} in which bin`, value: v.to, oninput: (e) => { v.to = e.target.value; } });
    const q = h('input', { type: 'number', min: 0, step: 'any', 'aria-label': `How many of ${r.sku}`, value: Number(r.qty), class: 'qty-input' });
    return h('tr', {}, h('td', {}, `${r.sku} ${r.name}`), h('td', {}, r.warehouse), h('td', {}, r.bin), h('td', {}, r.lot || ''), h('td', { class: 'num' }, q), h('td', {}, box), h('td', {}, h('button', { class: 'mini', onclick: guard(async () => { const m = await api('POST', '/guided/move', { location_id: r.id, to_bin: v.to, qty: q.value || null }); await render(); setMsg(`Moved ${qty(m.moved)} to ${m.to}.`, 'ok'); }) }, 'Move')));
  };
  shell([h('div', { class: 'panel' }, rows.length ? h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, ['Item', 'Warehouse', 'In', 'Lot', 'How many', 'To', ''].map((t) => h('th', {}, t)))), h('tbody', {}, rows.map(row)))) : h('div', { class: 'empty' }, 'Nothing is waiting to be put away. Mark a bin as where goods arrive, and what lands there shows here.'))], { title: 'Put away' });
}

// ---------- technicians' board
async function boardScreen(fromArg) {
  const started = renderToken;
  const monday = (() => { const n = new Date(`${fromArg || today()}T00:00:00Z`); n.setUTCDate(n.getUTCDate() - ((n.getUTCDay() + 6) % 7)); return n; })();
  const iso = (d) => d.toISOString().slice(0, 10);
  const from = iso(monday);
  const d = await api('GET', `/service/board${qs({ from })}`);
  if (started !== renderToken) return;
  const days = [...Array(7)].map((_, i) => { const x = new Date(monday); x.setUTCDate(x.getUTCDate() + i); return iso(x); });
  const clock = (t) => new Date(t).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  const localDay = (t) => { const x = new Date(t); return iso(new Date(x - x.getTimezoneOffset() * 60000)); };
  const onDay = (t, day) => { const x = new Date(t); const [y, m, dd] = day.split('-').map(Number); x.setFullYear(y, m - 1, dd); return x.toISOString(); };
  const refresh = (done) => guard(async () => { try { await done(); await render(); } catch (e) { await render(); throw e; } })();
  const card = (a) => h('a', { class: 'board-card', href: `#/r/service_appointments/${a.id}`, draggable: 'true', ondragstart: (e) => { e.dataTransfer.setData('text/plain', JSON.stringify({ appointment: a })); } },
    h('div', { class: 'board-time' }, `${clock(a.starts_at)} to ${clock(a.ends_at)}`), h('div', {}, a.number), h('div', { class: 'muted' }, a.customer), a.registration ? h('div', { class: 'muted' }, a.registration) : null);
  const drop = (employee, day) => (e) => {
    e.preventDefault();
    e.currentTarget.classList.remove('drop-on');
    const got = JSON.parse(e.dataTransfer.getData('text/plain') || '{}');
    if (got.appointment) {
      const a = got.appointment;
      refresh(() => api('PUT', `/r/service_appointments/${a.id}`, { employee_id: employee, starts_at: onDay(a.starts_at, day), ends_at: onDay(a.ends_at, day) }));
    } else if (got.order) {
      const start = new Date(`${day}T09:00:00`);
      refresh(() => api('POST', '/r/service_appointments', { order_id: got.order, employee_id: employee, starts_at: start.toISOString(), ends_at: new Date(start.getTime() + 2 * 3600000).toISOString() }));
    }
  };
  const cell = (employee, day) => h('td', { class: 'board-cell', 'data-day': day, 'data-employee': employee, ondragover: (e) => { e.preventDefault(); e.currentTarget.classList.add('drop-on'); }, ondragleave: (e) => e.currentTarget.classList.remove('drop-on'), ondrop: drop(employee, day) },
    d.appointments.filter((a) => a.employee_id === employee && localDay(a.starts_at) === day).map(card));
  const step = (n) => { const x = new Date(monday); x.setUTCDate(x.getUTCDate() + n); return `#/board/${iso(x)}`; };
  const waiting = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Waiting for someone')), h('div', { class: 'panel-body board-waiting' },
    d.waiting.length ? d.waiting.map((o) => h('a', { class: 'board-card', href: `#/r/service_orders/${o.id}`, draggable: 'true', ondragstart: (e) => { e.dataTransfer.setData('text/plain', JSON.stringify({ order: o.id })); } }, h('div', {}, o.number), h('div', { class: 'muted' }, o.customer), o.skill ? h('div', { class: 'muted' }, `Needs ${o.skill}`) : null)) : h('p', { class: 'when' }, 'Every open job has someone.')));
  const table = d.technicians.length ? h('div', { class: 'table-wrap' }, h('table', { class: 'board' }, h('thead', {}, h('tr', {}, h('th', {}, 'Technician'), days.map((x) => h('th', {}, new Date(`${x}T12:00:00`).toLocaleDateString([], { weekday: 'short', day: 'numeric', month: 'short' }))))),
    h('tbody', {}, d.technicians.map((t) => h('tr', {}, h('th', { scope: 'row' }, t.name), days.map((x) => cell(t.id, x))))))) : h('div', { class: 'empty' }, 'Nobody is on the board yet. Tick the box on an employee to add them.');
  shell([h('div', { class: 'toolbar' }, h('a', { class: 'btn', href: step(-7) }, 'Last week'), h('a', { class: 'btn', href: step(7) }, 'Next week')), waiting, h('div', { class: 'panel' }, table)], { title: 'Technicians\u2019 board' });
}

// ---------- schedule board: what each work center is doing, a fortnight at a time
async function shopBoardScreen(fromArg) {
  const started = renderToken;
  const monday = (() => { const n = new Date(`${fromArg || today()}T00:00:00Z`); n.setUTCDate(n.getUTCDate() - ((n.getUTCDay() + 6) % 7)); return n; })();
  const iso = (d) => d.toISOString().slice(0, 10);
  const d = await api('GET', `/manufacturing/board${qs({ from: iso(monday), days: 14 })}`);
  if (started !== renderToken) return;
  const days = [...Array(d.days)].map((_, i) => { const x = new Date(monday); x.setUTCDate(x.getUTCDate() + i); return iso(x); });
  const refresh = (done, said) => guard(async () => { try { const r = await done(); await render(); setMsg((r && r.message) || said, 'ok'); } catch (e) { await render(); throw e; } })();
  const drag = (id, number) => (d.can_plan ? { draggable: 'true', ondragstart: (e) => { e.dataTransfer.setData('text/plain', JSON.stringify({ order: id, number })); } } : {});
  const card = (j) => h('a', { class: 'board-card', href: `#/r/production_orders/${j.order_id}`, ...(j.draft ? drag(j.order_id, j.number) : {}) },
    h('div', { class: 'board-time' }, `${qty(j.hours)} h`, j.late ? h('span', { class: 'late-flag' }, 'Late') : null), h('div', {}, j.number), h('div', { class: 'muted' }, [j.sku, j.step].filter(Boolean).join(', ')));
  // A whole order moves together: its steps follow one another from the day it is dropped on, each at the first free hours.
  const drop = (day) => (e) => {
    e.preventDefault();
    e.currentTarget.classList.remove('drop-on');
    const got = JSON.parse(e.dataTransfer.getData('text/plain') || '{}');
    if (got.order) refresh(() => api('POST', `/r/production_orders/${got.order}/actions/schedule`, { start: day }), `${got.number} planned from ${fmtDate(day)}.`);
  };
  const cell = (c, day, i) => {
    const here = d.jobs.filter((j) => j.work_center_id === c.id && j.date === day);
    const used = here.reduce((t, j) => t + Number(j.hours), 0);
    const open = Number(c.hours[i]);
    const on = d.can_plan && open > 0 ? { ondragover: (e) => { e.preventDefault(); e.currentTarget.classList.add('drop-on'); }, ondragleave: (e) => e.currentTarget.classList.remove('drop-on'), ondrop: drop(day) } : {};
    return h('td', { class: `board-cell${open > 0 ? '' : ' board-shut'}`, 'data-day': day, 'data-center': c.id, ...on },
      h('div', { class: 'board-load muted' }, open > 0 ? `${qty(used)} of ${qty(open)} h` : 'Closed'), here.map(card));
  };
  const step = (n) => { const x = new Date(monday); x.setUTCDate(x.getUTCDate() + n); return `#/shop-board/${iso(x)}`; };
  const waiting = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Not planned yet')), h('div', { class: 'panel-body board-waiting' },
    d.waiting.length ? d.waiting.map((o) => h('a', { class: 'board-card', href: `#/r/production_orders/${o.order_id}`, ...drag(o.order_id, o.number) }, h('div', {}, o.number), h('div', { class: 'muted' }, `${qty(o.qty)} of ${o.sku}`), o.due_date ? h('div', { class: 'muted' }, `Due ${fmtDate(o.due_date)}`) : null)) : h('p', { class: 'when' }, 'Every open order with a routing has its hours booked.')));
  const table = d.centers.length ? h('div', { class: 'table-wrap' }, h('table', { class: 'board' }, h('thead', {}, h('tr', {}, h('th', {}, 'Work center'), days.map((x) => h('th', {}, new Date(`${x}T12:00:00`).toLocaleDateString([], { weekday: 'short', day: 'numeric', month: 'short' }))))),
    h('tbody', {}, d.centers.map((c) => h('tr', {}, h('th', { scope: 'row' }, `${c.code} ${c.name}`), days.map((x, i) => cell(c, x, i))))))) : h('div', { class: 'empty' }, 'There are no work centers yet. Add them, and routings on your bills of material, to plan work here.');
  const everything = d.can_plan ? h('button', { class: 'btn', onclick: () => { if (confirm('Replan every open production order from today, most urgent first? Dates on open orders will change.')) refresh(() => api('POST', '/r/production_orders/actions/schedule_plant', { start: iso(new Date(Date.now() - new Date().getTimezoneOffset() * 60000)) }), 'Planned.'); } }, 'Plan everything') : null;
  shell([h('div', { class: 'toolbar' }, h('a', { class: 'btn', href: step(-14) }, 'Earlier'), h('a', { class: 'btn', href: step(14) }, 'Later'), everything),
    h('p', { class: 'when' }, d.can_plan ? 'Drag an order onto a day to plan it from that day. All its steps move together, each to the first free hours at its own work center.' : 'What each work center has booked, day by day.'),
    waiting, h('div', { class: 'panel' }, table)], { title: 'Schedule board' });
}

// Counting and packing keep working with no signal: scans wait on this device, and each carries an id so a resend cannot count twice.
const scanQueue = {
  shown: () => {},
  sending: false,
  read: () => { try { return JSON.parse(localStorage.getItem('ks-scan-queue') || '[]'); } catch { return []; } },
  write: (q) => { try { localStorage.setItem('ks-scan-queue', JSON.stringify(q)); } catch { /* private mode */ } },
  uuid: () => { const b = crypto.getRandomValues(new Uint8Array(16)); b[6] = (b[6] & 15) | 64; b[8] = (b[8] & 63) | 128; const x = [...b].map((v) => v.toString(16).padStart(2, '0')).join(''); return `${x.slice(0, 8)}-${x.slice(8, 12)}-${x.slice(12, 16)}-${x.slice(16, 20)}-${x.slice(20)}`; },
  path: (target) => (target.startsWith('pack:') ? `/shipments/${target.slice(5)}/pack` : `/stock-counts/${target}/scan`),
  async flush() {
    if (scanQueue.sending || !state.me) return;
    scanQueue.sending = true;
    try {
      for (const q of scanQueue.read()) {
        // One made in another company waits until that company is open again.
        if (q.company && q.company !== state.shownCompany) continue;
        try { await api('POST', scanQueue.path(q.target), { code: q.code, scan_id: q.id }); } catch (e) {
          // No signal, signed out, or the server is in trouble: they all keep, for another try. Only a refusal is final.
          // So does one refused only because another tab has moved on to a different company.
          if (!e.status || e.status === 401 || e.status === 429 || e.status >= 500 || (e.status === 409 && e.message.startsWith('This tab was showing'))) break;
          setMsg(`${q.code}: ${e.message}`, 'error');
        }
        scanQueue.write(scanQueue.read().filter((x) => x.id !== q.id));
      }
    } finally { scanQueue.sending = false; }
    scanQueue.shown();
  },
};
window.addEventListener('online', () => scanQueue.flush());

function scanScreen() {
  const box = h('input', { type: 'text', 'aria-label': 'Barcode or SKU', autocomplete: 'off', placeholder: 'Scan or type a code' });
  const picker = h('select', { 'aria-label': 'What the scans are for' }, h('option', { value: '' }, 'Look up only'));
  const addShipment = (x) => { if (!known.has(x.id)) { known.add(x.id); picker.append(h('option', { value: `pack:${x.id}` }, `Pack ${x.number}`)); } };
  const result = h('div', { class: 'panel-body' }, 'Nothing scanned yet.');
  const known = new Set();
  const show = (d, counted, packedNote) => {
    (d.counts || []).forEach((x) => { if (!known.has(x.id)) { known.add(x.id); picker.append(h('option', { value: x.id }, `Count ${x.number}`)); } });
    (d.shipments || []).forEach(addShipment);
    const line = counted != null ? [h('p', {}, `Counted so far: ${qty(counted)} ${d.uom || ''}`)] : packedNote ? [h('p', {}, packedNote)] : [];
    result.replaceChildren(h('div', { class: 'big' }, `${d.sku} ${d.name}`), ...line,
      (d.places || []).length
        ? h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, h('th', {}, 'Warehouse'), h('th', {}, 'Bin'), h('th', {}, 'Lot'), h('th', { class: 'n' }, 'On hand'))),
            h('tbody', {}, d.places.map((p) => h('tr', {}, h('td', {}, p.warehouse), h('td', {}, p.bin || ''), h('td', {}, p.lot || ''), h('td', { class: 'n' }, qty(p.qty)))))))
        : h('p', { class: 'muted' }, 'None in stock.'));
  };
  const waiting = h('p', { class: 'muted scan-waiting' });
  const showWaiting = () => { const n = scanQueue.read().length; waiting.textContent = n ? `${n} scan${n === 1 ? '' : 's'} waiting to send.` : ''; };
  const scan = guard(async () => {
    const code = box.value.trim();
    box.value = '';
    box.focus();
    if (!code) return;
    const target = picker.value;
    const one = { id: scanQueue.uuid(), target, code, company: state.shownCompany };
    const later = () => {
      scanQueue.write([...scanQueue.read(), one]);
      showWaiting();
      result.replaceChildren(h('div', { class: 'big' }, code), h('p', {}, 'Saved. It will send when the signal returns.'));
    };
    if (target && !navigator.onLine) { later(); return; }
    // The device can think it has a signal when it hasn't. The id means a scan that did arrive isn't counted again.
    const reach = async (method, path, body) => { try { return await api(method, path, body); } catch (e) { if (target && e.status === 0) { later(); return null; } throw e; } };
    const d = await reach('GET', `/scan/${encodeURIComponent(code)}`);
    if (!d) return;
    let counted = null;
    let packedNote = null;
    if (target.startsWith('pack:')) {
      const r = await reach('POST', scanQueue.path(target), { code, scan_id: one.id });
      if (!r) return;
      packedNote = `Packed ${qty(r.packed)} of ${qty(r.of)}. ${Number(r.left) ? `${qty(r.left)} left on this shipment.` : 'This shipment is fully packed.'}`;
    } else if (target) {
      const r = await reach('POST', scanQueue.path(target), { code, scan_id: one.id });
      if (!r) return;
      counted = r.counted;
    }
    show(d, counted, packedNote);
  });
  box.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); scan(); } });
  guard(async () => { const c = await api('GET', '/r/stock_counts?filter.status=counting'); c.rows.forEach((x) => { known.add(x.id); picker.append(h('option', { value: x.id }, `Count ${x.number}`)); }); const w = await api('GET', '/r/shipments?filter.status=draft'); w.rows.forEach(addShipment); })();
  // The camera, on devices whose browser can read barcodes. Those without one still have the box.
  const video = h('video', { class: 'scan-video', hidden: true, playsinline: true, muted: true });
  let stream = null;
  const stopCamera = () => { if (stream) stream.getTracks().forEach((t) => t.stop()); stream = null; video.hidden = true; };
  const cameraButton = 'BarcodeDetector' in window ? h('button', { onclick: guard(async () => {
    if (stream) { stopCamera(); return; }
    const detector = new window.BarcodeDetector();
    stream = await navigator.mediaDevices.getUserMedia({ video: { facingMode: 'environment' } });
    video.srcObject = stream;
    video.hidden = false;
    await video.play();
    let last = '';
    const look = async () => {
      if (!stream) return;
      const found = await detector.detect(video).catch(() => []);
      const value = found[0] && found[0].rawValue;
      if (value && value !== last) { last = value; box.value = value; await scan(); setTimeout(() => { last = ''; }, 1500); }
      setTimeout(look, 250);
    };
    look();
  }) }, 'Use camera') : null;
  window.addEventListener('hashchange', stopCamera, { once: true });
  shell([h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, h('div', { class: 'scan-row' }, box, picker, cameraButton), video, waiting)), h('div', { class: 'panel' }, result)], { title: 'Scan' });
  scanQueue.shown = showWaiting;
  showWaiting();
  scanQueue.flush();
  box.focus();
}

// The system monitor: is everything running, what is waiting, and who is signed in. One company's view only.
// ---------- companies
// Production and test always look different, whatever theme is on: these colours are a warning, not decoration.
const envBadge = (kind) => h('span', { class: `env-badge env-${kind}` }, kind === 'test' ? 'Test' : 'Production');
const envStrip = (kind) => (kind === 'test'
  ? h('div', { class: 'env-strip', role: 'status' }, h('strong', {}, 'Test company'), ' Changes here stay here, and nothing is sent to customers or suppliers.')
  : h('div', { class: 'env-line' }));
// The UK tax year a pay date falls in, and which payday of it this is: months from the 6th, or weeks counted from 6 April.
function payPeriod(date, every) {
  const [y, m, d] = date.split('-').map(Number);
  const start = m > 4 || (m === 4 && d >= 6) ? y : y - 1;
  const month = ((d >= 6 ? m : m - 1) - 4 + 12) % 12 + 1;
  const week = Math.floor((Date.UTC(y, m - 1, d) - Date.UTC(start, 3, 6)) / 604800000);
  return { tax_year_start: `${start}-04-06`, period_no: every === 12 ? month : Math.floor(week / (52 / every)) + 1 };
}
async function switchCompany(id) {
  const to = state.me.companies.find((c) => c.id === id) || { name: 'the company', kind: 'production' };
  // The switch is made while the sea comes in; the new company is only drawn, in its own theme, once the screen is covered.
  await tideWash(to, () => api('POST', '/auth/switch', { tenant_id: id }), () => arriveIn(to));
}
// Signing out gets the same wave, so it is as clear as arriving: it drains away to the sign-in screen.
async function signOut(path = '/auth/logout') {
  const first = ((state.me && state.me.name) || '').trim().split(/\s+/)[0];
  await tideWash({ label: 'Signed out', name: first ? `See you soon, ${first}` : 'See you soon' }, () => api('POST', path, {}), async () => {
    state.me = null;
    state.ask = undefined;
    state.help = undefined;
    state.whose = undefined;
    state.dirty = false;
    history.pushState(null, '', '#/login');
    lastHash = '#/login';
    await render();
  });
}
async function arriveIn(to) {
  await loadSession();
  state.dirty = false;
  if (location.hash !== '#/') { history.pushState(null, '', '#/'); lastHash = '#/'; }
  await render();
  setMsg(`You are now in ${to.name}${to.kind === 'test' ? ', a test company' : ''}.`, 'ok');
}

// Changing company takes about a second, too quick for people to notice it happened. So a wave washes across,
// the new company is drawn while the screen is covered, and the wave carries its name past as it goes.
// It runs alongside the switch rather than before it, so it adds very little time. With reduced motion, there is no wave.
// One breaking wave, seen from the side, that rolls in from the left. Drawn 300% of the screen wide: the gentle back of
// the wave, then 100% of solid water that covers the screen, then the steep face with its lip curling over ahead of it.
function breaker() {
  // The water, with the crest curling forward over a solid face, and nothing showing through underneath it.
  const body = 'M0 1000C380 1000 560 -40 900 -40L1850 -40C1990 -40 2100 20 2150 120C2175 170 2160 215 2120 228'
    + 'C2070 245 2030 300 2005 400C1985 500 1978 640 1985 780C1990 880 2000 950 2010 1000Z';
  // A lighter band down the face, where the light comes through the water.
  const face = 'M1880 -38C1995 -30 2095 30 2140 120C2160 165 2148 205 2118 214C2068 232 2024 290 1998 392C1978 492 1970 640 1977 780'
    + 'C1981 870 1990 945 2000 1000L1945 1000C1932 900 1925 780 1930 640C1936 470 1975 330 2040 250C2075 205 2080 160 2050 110C2010 45 1950 -10 1880 -38Z';
  const crest = 'M1860 -36C1995 -30 2100 25 2146 120C2168 168 2152 212 2116 224';
  const foamAt = [1918, 1956, 1994, 2032, 2068];
  const foam = 'M1890 1000' + foamAt.map((x, i) => `Q${x} ${958 - (i % 2) * 14} ${x + 38} ${975 - (i % 3) * 6}`).join('') + 'L2106 1000Z';
  return svg('0 0 3000 1000', [
    [body, { class: 'tide-body', stroke: 'none' }],
    [face, { class: 'tide-face', stroke: 'none' }],
    [crest, { class: 'tide-lip' }],
    [foam, { class: 'tide-froth', stroke: 'none' }],
  ], { preserveAspectRatio: 'none' });
}
async function tideWash(to, work, redraw, opts = {}) {
  // With animations turned off, by the person or by their theme, the change simply happens and the message says so.
  if (!opts.force && document.documentElement.dataset.motion === 'off') { await work(); return redraw(); }
  const calm = matchMedia('(prefers-reduced-motion: reduce)').matches;
  const name = h('div', { class: 'tide-card' }, h('div', { class: 'tide-now' }, to.label || 'Now in'), h('div', { class: 'tide-company' }, to.name), to.kind === 'test' ? h('span', { class: 'tide-kind' }, 'Test company') : null);
  const water = calm ? h('div', { class: 'tide-still' }) : h('div', { class: 'tide-water' }, breaker());
  const tide = h('div', { class: 'tide', 'aria-hidden': 'true' }, water, name);
  // A theme being made shows its own colours, before it is saved.
  for (const [k, v] of Object.entries(opts.vars || {})) tide.style.setProperty(k, v);
  document.body.append(tide);
  // Units of the drawing: 1000 is the screen's width. Covered when the solid water lines up with the screen.
  const slide = (from, toX, ms, easing) => water.animate([{ transform: `translateX(${from}vw)` }, { transform: `translateX(${toX}vw)` }], { duration: ms, easing, fill: 'forwards' }).finished;
  const fade = (el, a, b, ms) => el.animate([{ opacity: a }, { opacity: b }], { duration: ms, easing: 'ease-out', fill: 'forwards' }).finished;
  const arrive = calm ? fade(water, 0, 1, 160) : slide(-215, -90, 620, 'cubic-bezier(.25,.75,.35,1)');
  const leave = () => (calm ? fade(water, 1, 0, 160) : slide(-90, 100, 620, 'cubic-bezier(.55,0,.75,.35)'));
  const nameIn = new Promise((r) => setTimeout(r, calm ? 80 : 420)).then(() => fade(name, 0, 1, 200));
  try {
    await Promise.all([arrive, work()]);
    // Covered: the new company is drawn underneath, and its name stays long enough to read.
    await Promise.all([redraw(), nameIn, new Promise((r) => setTimeout(r, 850))]);
  } catch (e) {
    fade(name, 1, 0, 120);
    leave().finally(() => tide.remove());
    throw e;
  }
  await fade(name, 1, 0, 160);
  await leave();
  tide.remove();
}
function chooseCompanyScreen() {
  const msg = h('div', { class: 'msg', role: 'alert' });
  const pick = (c) => async () => {
    try { await switchCompany(c.id); } catch (err) { msg.textContent = err.message; msg.className = 'msg error'; }
  };
  const list = state.me.companies;
  showAuth(authPage(h('div', { class: 'auth-box' }, h('div', {}, h('span', { class: 'wordmark' }, logo())),
    h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, h('h1', {}, 'Choose a company'),
      h('div', { class: 'company-list' }, list.map((c) => h('button', { class: 'company-choice', type: 'button', onclick: pick(c) }, h('span', { class: 'company-choice-name' }, c.name), envBadge(c.kind)))), msg)),
    h('div', { class: 'auth-alt' }, h('button', { class: 'link', type: 'button', onclick: guard(async () => { await signOut(); }) }, 'Sign out')))));
}

async function companiesScreen() {
  const started = renderToken;
  const d = can('admin.read') ? await api('GET', '/admin/access').catch(() => null) : null;
  if (started !== renderToken) return;
  const here = state.me.tenant;
  const move = (i, by) => guard(async () => {
    const order = state.me.companies.map((c) => c.id);
    const [id] = order.splice(i, 1);
    order.splice(i + by, 0, id);
    await api('PUT', '/auth/company-order', { order });
    await loadSession();
    await render();
    // Keep the keyboard on the company that moved, ready to move it again.
    document.querySelector(`[data-move="${id}${by < 0 ? 'up' : 'down'}"]:not(:disabled)`)?.focus();
  });
  const many = state.me.companies.length > 1;
  const yours = h('div', { class: 'panel', id: 'your-companies' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Your companies')), many ? h('p', { class: 'doc-note company-order-note' }, 'This is the order they appear in at the top of the menu and when you sign in. It is only your own order.') : null, h('div', { class: 'table-wrap' }, h('table', {}, h('tbody', {},
    state.me.companies.map((c, i) => h('tr', {}, h('td', {}, c.name), h('td', {}, envBadge(c.kind)),
      many ? h('td', { class: 'company-move' },
        h('button', { class: 'mini', 'data-move': `${c.id}up`, 'aria-label': `Move ${c.name} up`, disabled: i === 0, onclick: move(i, -1) }, 'Up'),
        h('button', { class: 'mini', 'data-move': `${c.id}down`, 'aria-label': `Move ${c.name} down`, disabled: i === state.me.companies.length - 1, onclick: move(i, 1) }, 'Down')) : null,
      h('td', { class: 'n' }, h('button', { class: 'mini', disabled: c.id === here.id, onclick: guard(() => switchCompany(c.id)) }, c.id === here.id ? 'You are here' : 'Switch to this')))))))); 
  const fresh = { kind: 'test', base_currency: here.base_currency };
  const create = state.me.can_create_company ? h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Start a new company')), h('div', { class: 'panel-body' },
    h('p', { class: 'doc-note' }, 'A company is completely separate: its own records, settings, people and numbering. You become its administrator. Make a test company to try things safely, or a production one for another part of the business.'),
    h('div', { class: 'form-grid' },
      h('div', { class: 'field' }, h('label', { for: 'new-company-name' }, 'Name'), h('input', { type: 'text', id: 'new-company-name', oninput: (e) => { fresh.company = e.target.value; } })),
      h('div', { class: 'field' }, h('label', { for: 'new-company-kind' }, 'Type'), h('select', { id: 'new-company-kind', onchange: (e) => { fresh.kind = e.target.value; } }, h('option', { value: 'test', selected: true }, 'Test'), h('option', { value: 'production' }, 'Production'))),
      h('div', { class: 'field' }, h('label', { for: 'new-company-currency' }, 'Base currency'), h('select', { id: 'new-company-currency', onchange: (e) => { fresh.base_currency = e.target.value; } }, CURRENCIES.map((c) => h('option', { value: c, selected: c === here.base_currency }, c)))),
      h('div', { class: 'field' }, h('label', {}, ' '), h('button', { class: 'primary', onclick: guard(async () => { if (!(fresh.company || '').trim()) { document.getElementById('new-company-name').focus(); setMsg('Give the new company a name.', 'error'); return; } const to = { name: fresh.company.trim(), kind: fresh.kind }; await tideWash(to, () => api('POST', '/auth/company', fresh), () => arriveIn(to)); }) }, 'Start company'))))) : null;
  const kindPanel = can('admin.write') && !state.meta.read_only ? h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'This company')), h('div', { class: 'panel-body' },
    h('p', { class: 'doc-note' }, 'A test company is clearly marked on every screen and sends nothing outside Keelson: no email to customers or suppliers, no web shop updates, connections to other systems or tax filings.'),
    h('div', { class: 'field' }, h('label', { for: 'company-kind' }, `${here.name} is`), h('select', { id: 'company-kind', onchange: guard(async (e) => {
      const to = e.target.value;
      const warn = to === 'production' ? 'Make this a production company? It will start sending email and updates to the outside world for real.' : 'Make this a test company? It will stop sending anything outside Keelson, including email to customers.';
      if (!confirm(warn)) { e.target.value = here.kind; return; }
      await api('POST', '/admin/company', { kind: to });
      await loadSession();
      await render();
    }) }, h('option', { value: 'production', selected: here.kind === 'production' }, 'Production'), h('option', { value: 'test', selected: here.kind === 'test' }, 'Test'))),
    here.copied_from ? h('p', { class: 'doc-note' }, `Copied from ${here.copied_from} on ${fmtDate(here.copied_at)}. It stays a test company, as it holds real customers' details from that day.`) : null,
    here.kind === 'test' ? h('div', { class: 'danger-row' }, h('button', { class: 'danger', onclick: guard(async () => {
      const typed = prompt(`This deletes ${here.name} and everything in it, for everyone, and can't be undone. Type the company's name to confirm.`);
      if (typed === null) return;
      await api('POST', '/admin/company/delete', { name: typed });
      await loadSession();
      go('#/');
    }) }, 'Delete this test company')) : null)) : null;
  const copyBox = h('input', { type: 'text', id: 'copy-name', value: `${here.name} Test`, maxlength: 120 });
  const copyBtn = h('button', { class: 'primary', onclick: guard(async () => {
    copyBtn.disabled = true;
    copyBtn.textContent = 'Copying...';
    try {
      await api('POST', '/admin/company/copy', { name: copyBox.value });
      await loadSession();
      go('#/');
    } catch (err) { copyBtn.disabled = false; copyBtn.textContent = 'Copy to a test company'; throw err; }
  }) }, 'Copy to a test company');
  const copyPanel = can('admin.write') && !state.meta.read_only && !state.me.sso ? h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, `Copy ${here.name} to a test company`)), h('div', { class: 'panel-body' },
    h('p', { class: 'doc-note' }, 'Makes a new test company holding this company\'s records, settings and figures as they are right now, to try changes on real data. Only you can get in until you give others access above. Nothing in it can reach the outside world, and changes in either company never affect the other.'),
    h('p', { class: 'doc-note' }, 'Left out: bank and tax details, staff pay and personal details, pay runs, attached files, email accounts and connections to other systems, and the history log. It does hold customers\' and suppliers\' names and contact details, so delete it when you are finished. To start again from fresh data, delete it and copy again.'),
    h('div', { class: 'form-grid' }, h('div', { class: 'field' }, h('label', { for: 'copy-name' }, 'Name of the test company'), copyBox), h('div', { class: 'field' }, h('label', {}, ' '), copyBtn)))) : null;
  const accessPanel2 = d && d.people.length ? (() => {
    const cell = (p, c) => {
      const has = p.access[c.id];
      if (!c.can_edit) return h('td', {}, has ? has.role : 'No access');
      const box = h('select', { 'aria-label': `${p.name}, ${c.name}`, onchange: guard(async (e) => {
        try {
          await api('PUT', '/admin/access', { user_id: p.id, tenant_id: c.id, role_id: e.target.value || null });
          if (p.id === state.me.id) await loadSession();
          await render();
          setMsg('Access changed.', 'ok');
        } catch (err) { e.target.value = has ? has.role_id : ''; throw err; }
      }) }, h('option', { value: '', selected: !has }, 'No access'), c.roles.map((r) => h('option', { value: r.id, selected: has && has.role_id === r.id }, r.name)));
      return h('td', {}, box);
    };
    return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Who can use which company')), h('div', { class: 'panel-body' },
      h('p', { class: 'doc-note' }, 'Give someone a role in a company to let them in, with whatever that role allows there, or choose No access to keep them out. This lists people from the companies you administer. To add someone new, invite them on the Users page.')),
    h('div', { class: 'table-wrap' }, h('table', { class: 'access-grid' },
      h('thead', {}, h('tr', {}, h('th', {}, 'Person'), d.companies.map((c) => h('th', {}, h('div', { class: 'access-head' }, c.name, envBadge(c.kind)))))),
      h('tbody', {}, d.people.map((p) => h('tr', {}, h('td', {}, h('div', {}, p.name), h('div', { class: 'when' }, p.email)), d.companies.map((c) => cell(p, c))))))));
  })() : null;
  shell([yours, kindPanel, accessPanel2, copyPanel, create].filter(Boolean), { title: 'Companies and access' });
}

// ---------- themes
// Appearance only. A theme is colours and a font; every screen shows the same things whichever is chosen.
const COLOUR_VARS = { bg: '--bg', surface: '--surface', ink: '--ink', muted: '--muted', line: '--line', side: '--side', side_ink: '--side-ink', side_on: '--side-on', link: '--link', primary: '--primary', on_primary: '--on-primary', good: '--good', info: '--info', warn: '--warn', bad: '--bad' };
const COLOUR_GROUPS = [
  ['Menu', [['side', 'Background'], ['side_ink', 'Text and icons'], ['side_on', 'Selected page']]],
  ['Workspace', [['bg', 'Page background'], ['surface', 'Tiles and tables'], ['line', 'Lines']]],
  ['Text', [['ink', 'Main text'], ['muted', 'Quiet text'], ['link', 'Links']]],
  ['Main button', [['primary', 'Background'], ['on_primary', 'Text']]],
  ['Status', [['good', 'Good: paid, done'], ['info', 'In progress: open'], ['warn', 'Needs attention: part paid'], ['bad', 'Bad: late, failed']]],
];
const SYSTEM_FONT = 'system-ui, -apple-system, "Segoe UI", Roboto, "Noto Sans", "Helvetica Neue", Arial, sans-serif';
const isHex = (s) => /^#[0-9a-f]{6}$/i.test(s);
const mixHex = (a, b, t) => '#' + [1, 3, 5].map((i) => Math.round(parseInt(a.slice(i, i + 2), 16) * (1 - t) + parseInt(b.slice(i, i + 2), 16) * t).toString(16).padStart(2, '0')).join('');
function contrastRatio(a, b) {
  const lum = (x) => { const part = (i) => { const v = parseInt(x.slice(i, i + 2), 16) / 255; return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; }; return 0.2126 * part(1) + 0.7152 * part(3) + 0.0722 * part(5); };
  const [p, q] = [lum(a), lum(b)];
  return (Math.max(p, q) + 0.05) / (Math.min(p, q) + 0.05);
}
// Everything a screen needs, worked out from the colours a company chose.
function lookVars(c, font) {
  const out = {};
  for (const [key, name] of Object.entries(COLOUR_VARS)) out[name] = c[key];
  Object.assign(out, {
    '--raised': c.surface, '--faint': mixHex(c.muted, c.surface, 0.3), '--line-strong': mixHex(c.line, c.ink, 0.25),
    '--hover': mixHex(c.surface, c.ink, 0.05), '--select': mixHex(c.surface, c.ink, 0.12),
    '--link-q': mixHex(c.link, c.ink, 0.5), '--btn': c.primary, '--on-btn': c.on_primary,
    '--error': c.bad, '--error-bg': mixHex(c.surface, c.bad, 0.12), '--ok': mixHex(c.good, c.ink, 0.25),
    '--side-muted': mixHex(c.side_ink, c.side, 0.2), '--side-faint': mixHex(c.side_ink, c.side, 0.4), '--side-line': mixHex(c.side, c.side_ink, 0.18),
    '--side-on-ink': c.side_ink, '--side-hover': mixHex(c.side, c.side_ink, 0.08), '--side-input': mixHex(c.side, c.side_ink, 0.06),
  });
  if (font === 'system') out['--sans'] = SYSTEM_FONT;
  return out;
}
function applyCompanyLook(theme) {
  if (!theme || !window.ksHoldSkin) return;
  const c = theme.custom;
  const login = c ? { style: c.login_style, heading: c.login_heading, message: c.login_message, image: c.login_image_url } : { style: theme.key === 'basic' ? 'plain' : 'waves' };
  state.loginLook = login;
  const motion = c ? c.motion !== false : theme.key !== 'basic';
  window.ksHoldSkin(c ? { base: 'harbour', light: lookVars(c.light, c.font), dark: lookVars(c.dark, c.font), login, motion } : { base: theme.key, login, motion });
}
// The included themes' colours live in one place, the style sheet, and are read from it here.
function includedColours(key, mode) {
  const probe = h('div', { hidden: true });
  probe.dataset.skin = key;
  probe.dataset.theme = mode;
  document.body.append(probe);
  const cs = getComputedStyle(probe);
  const out = {};
  for (const [k, name] of Object.entries(COLOUR_VARS)) out[k] = cs.getPropertyValue(name).trim().toLowerCase();
  probe.remove();
  return out;
}
function paintPreview(el, c, font) {
  for (const [name, v] of Object.entries(lookVars(c, font))) el.style.setProperty(name, v);
  if (font !== 'system') el.style.removeProperty('--sans');
}
// A small working picture of the app, drawn with the same parts the real screens use.
function themePreview(mode, big) {
  const row = (no, who, status) => h('div', { class: 'tp-row' }, h('span', { class: 'linkish' }, no), big ? h('span', { class: 'muted-word' }, who) : null, statusTag(status));
  const el = h('div', { class: 'tp' + (big ? ' big' : ''), 'aria-hidden': 'true' },
    h('div', { class: 'tp-side' }, [['home', 'Home'], ['ar', 'Receivables'], ['sales', 'Sales'], ['inventory', 'Inventory'], ...(big ? [['payroll', 'Payroll'], ['admin', 'Administration']] : [])].map(([k, label], i) => h('div', { class: 'tp-nav' + (i === 1 ? ' on' : '') }, icon(k), h('span', { class: 'tp-word' }, label)))),
    h('div', { class: 'tp-main' },
      h('div', { class: 'tp-tile' }, h('div', { class: 'tp-row' }, h('span', { class: 'muted-word' }, big ? 'Owed to you' : 'Owed'), h('strong', {}, '45,204.00'))),
      h('div', { class: 'tp-tile' }, row('INV-000034', 'Walk-in customer', 'paid'), row('INV-000028', 'Alder Street', 'part_paid'), row('INV-000026', 'Cornfield Trust', 'overdue'), big ? row('INV-000033', 'Brook & Tide', 'open') : null),
      h('div', { class: 'tp-btn' }, 'New invoice')));
  el.dataset.skin = 'harbour';
  el.dataset.theme = mode;
  return el;
}

// A small sign-in screen, drawn with the same parts as the real one.
function loginPreview(look, mode, big) {
  const el = h('div', { class: `tp-login auth-${look.style}${big ? ' big' : ''}`, 'aria-hidden': 'true' }, loginBackdrop(look),
    h('div', { class: 'tp-login-card' },
      big && look.heading ? h('strong', {}, look.heading) : null,
      big && look.message ? h('div', { class: 'tp-login-note' }, look.message) : null,
      h('div', { class: 'tp-login-title' }, 'Sign in'), h('div', { class: 'tp-login-input' }), h('div', { class: 'tp-login-input' }), h('div', { class: 'tp-login-btn' })));
  el.dataset.skin = 'harbour';
  el.dataset.theme = mode;
  return el;
}

async function themesScreen() {
  const started = renderToken;
  const d = await api('GET', '/admin/themes');
  if (started !== renderToken) return;
  const write = can('admin.write') && !state.meta.read_only;
  const pair = (key, custom) => h('div', { class: 'theme-pair' }, ['light', 'dark'].map((mode) => {
    const p = themePreview(mode);
    if (custom) paintPreview(p, custom[mode], custom.font); else p.dataset.skin = key;
    return p;
  }));
  const use = (key, name) => guard(async () => {
    await api('POST', '/admin/company', { theme: key });
    await loadSession();
    await render();
    setMsg(`${name} is now the theme for everyone in this company.`, 'ok');
  });
  const loginPair = (key, custom) => h('div', { class: 'theme-pair' }, ['light', 'dark'].map((mode) => {
    const look = custom ? { style: custom.login_style, heading: custom.login_heading, message: custom.login_message, image: custom.login_image_url } : { style: key === 'basic' ? 'plain' : 'waves' };
    const p = loginPreview(look, mode);
    if (custom) paintPreview(p, custom[mode], custom.font); else p.dataset.skin = key;
    return p;
  }));
  const linkBox = h('input', { type: 'text', id: 'login-link', maxlength: 41, value: d.login_link || '', placeholder: 'your-company' });
  const card = (key, name, about, custom) => {
    const inUse = d.current === key;
    return h('div', { class: 'panel theme-card' + (inUse ? ' in-use' : ''), 'data-theme-card': name },
      h('div', { class: 'theme-card-head' }, h('h2', {}, name), inUse ? statusTag('active') : null),
      about ? h('div', { class: 'doc-note' }, about) : null,
      pair(key, custom),
      loginPair(key, custom),
      write ? h('div', { class: 'theme-tools' },
        h('button', { class: 'mini', disabled: inUse, onclick: use(key, name) }, inUse ? 'In use' : 'Use this theme'),
        h('a', { class: 'btn mini', href: `#/themes/new/${key}` }, 'Copy'),
        ...(custom ? [
          h('a', { class: 'btn mini', href: `#/themes/${key}` }, 'Edit'),
          h('button', { class: 'mini danger', disabled: inUse, title: inUse ? 'Choose another theme first' : null, onclick: guard(async () => {
            if (!confirm(`Delete the theme ${name}?`)) return;
            await api('DELETE', `/admin/themes/${key}`);
            render();
          }) }, 'Delete'),
        ] : [])) : null);
  };
  shell([
    h('p', { class: 'muted' }, 'This changes how Keelson looks for everyone in this company. Every theme shows the same information and works the same way. People choose light or dark for themselves in Settings.'),
    h('div', { class: 'theme-cards' },
      card('harbour', 'Harbour', 'A deep navy menu and white tiles on a soft blue page. The default.'),
      card('basic', 'Basic', 'Plain and monochrome, in this device\'s own font.'),
      d.custom.map((t) => card(t.id, t.name, null, t))),
    write ? h('div', { class: 'panel login-link' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Sign-in link')), h('div', { class: 'panel-body' },
      h('p', { class: 'doc-note' }, 'A browser remembers the look of the last company used on it. Share this link so people see your theme the first time too.'),
      h('div', { class: 'login-link-row' }, h('label', { for: 'login-link', class: 'login-link-base' }, `${location.origin}/#/login/`), linkBox,
        h('button', { class: 'mini', onclick: guard(async () => { await api('PUT', '/admin/login-link', { slug: linkBox.value }); setMsg(linkBox.value.trim() ? 'Sign-in link saved.' : 'Sign-in link removed.', 'ok'); }) }, 'Save')))) : null,
  ], { title: 'Themes', actions: write ? [h('button', { class: 'primary', onclick: () => go('#/themes/new/harbour') }, 'New theme')] : [] });
}

async function themeMaker(which, from) {
  const started = renderToken;
  const d = await api('GET', '/admin/themes');
  if (started !== renderToken) return;
  const isNew = which === 'new';
  const source = d.custom.find((t) => t.id === (isNew ? from : which));
  if (!isNew && !source) return shell(h('div', { class: 'panel panel-body' }, 'That theme no longer exists.'), { title: 'Themes', back: '#/themes' });
  const included = !source && ['harbour', 'basic'].includes(from) ? from : !source ? 'harbour' : null;
  const theme = source
    ? { name: isNew ? `${source.name} copy` : source.name, font: source.font, light: { ...source.light }, dark: { ...source.dark }, login_style: source.login_style, login_heading: source.login_heading, login_message: source.login_message, motion: source.motion !== false }
    : { name: '', font: included === 'basic' ? 'system' : 'plex', light: includedColours(included, 'light'), dark: includedColours(included, 'dark'), login_style: included === 'basic' ? 'plain' : 'waves', login_heading: '', login_message: '', motion: included !== 'basic' };
  // A copy starts without the original's picture, which belongs to that theme, unless one is chosen.
  let pictureUrl = source && !isNew ? source.login_image_url : null;
  let mode = document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light';
  const preview = themePreview(mode, true);
  const loginHolder = h('div', {});
  const legible = h('div', { class: 'legible', 'aria-live': 'polite' });
  const inputs = {};
  const refresh = () => {
    preview.dataset.theme = mode;
    paintPreview(preview, theme[mode], theme.font);
    const loginView = loginPreview({ style: theme.login_style, heading: theme.login_heading, message: theme.login_message, image: pictureUrl }, mode, true);
    paintPreview(loginView, theme[mode], theme.font);
    loginHolder.replaceChildren(loginView);
    for (const [key, pair] of Object.entries(inputs)) {
      pair[0].value = theme[mode][key];
      if (document.activeElement !== pair[1]) pair[1].value = theme[mode][key];
    }
    const failing = ['light', 'dark'].flatMap((m) => d.checks.map(([fg, bg, need, what]) => ({ m, what, need, ratio: contrastRatio(theme[m][fg], theme[m][bg]) })).filter((x) => x.ratio < x.need));
    legible.replaceChildren(...(failing.length
      ? failing.map((x) => h('div', { class: 'bad-pair' }, `${nice(x.m)}: ${x.what}, ${x.ratio.toFixed(1)} to 1, needs ${x.need.toFixed(1)}`))
      : [statusTag('ok'), h('div', { class: 'doc-note' }, 'Everything is easy to read in light and dark.')]));
  };
  const switchBtns = ['light', 'dark'].map((m) => h('button', { type: 'button', 'aria-pressed': String(m === mode), onclick: () => {
    mode = m;
    switchBtns.forEach((b, i) => b.setAttribute('aria-pressed', String(['light', 'dark'][i] === m)));
    refresh();
  } }, nice(m)));
  const colourRow = (key, label) => {
    const set = (v) => { theme[mode][key] = v.toLowerCase(); refresh(); };
    const pick = h('input', { type: 'color', 'aria-label': `${label} colour picker`, oninput: (e) => set(e.target.value) });
    const text = h('input', { type: 'text', 'aria-label': label, maxlength: 7, spellcheck: 'false', oninput: (e) => { if (isHex(e.target.value)) set(e.target.value); }, onblur: (e) => { e.target.value = theme[mode][key]; } });
    inputs[key] = [pick, text];
    return h('div', { class: 'colour-row' }, h('span', {}, label), pick, text);
  };
  const loginText = (id, key, label, max, tag = 'input') => h('div', { class: 'field' }, h('label', { for: id }, label),
    h(tag, { id, maxlength: max, ...(tag === 'input' ? { type: 'text', value: theme[key] } : {}), oninput: (e) => { theme[key] = e.target.value; refresh(); } }, tag === 'textarea' ? theme[key] : null));
  const pictureInput = h('input', { type: 'file', id: 'login-picture', accept: 'image/png,image/jpeg,image/webp', onchange: guard(async (e) => {
    const f = e.target.files[0];
    if (!f) return;
    if (f.size > 1536 * 1024) { e.target.value = ''; throw new Error('That picture is too big. Use one under 1.5 MB.'); }
    const url = await new Promise((ok, no) => { const rd = new FileReader(); rd.onload = () => ok(rd.result); rd.onerror = () => no(new Error('That picture could not be read.')); rd.readAsDataURL(f); });
    theme.login_image = url;
    pictureUrl = url;
    refresh();
  }) });
  const nameBox = h('input', { type: 'text', id: 'theme-name', maxlength: 60, value: theme.name, oninput: (e) => { theme.name = e.target.value; } });
  const save = h('button', { class: 'primary', onclick: guard(async () => {
    if (isNew) await api('POST', '/admin/themes', theme); else await api('PUT', `/admin/themes/${which}`, theme);
    await loadSession();
    go('#/themes');
  }) }, 'Save theme');
  const body = [h('div', { class: 'maker' },
    h('div', { class: 'panel panel-body' },
      h('div', { class: 'field' }, h('label', { for: 'theme-name' }, 'Name'), nameBox),
      h('div', { class: 'field' }, h('label', { for: 'theme-font' }, 'Font'), h('select', { id: 'theme-font', onchange: (e) => { theme.font = e.target.value; refresh(); } },
        h('option', { value: 'plex', selected: theme.font === 'plex' }, 'IBM Plex Sans'), h('option', { value: 'system', selected: theme.font === 'system' }, 'This device\'s own font'))),
      COLOUR_GROUPS.map(([title, rows]) => h('div', { class: 'colour-group' }, h('h3', {}, title), rows.map(([k, label]) => colourRow(k, label)))),
      h('div', { class: 'colour-group login-group' }, h('h3', {}, 'Sign-in screen'),
        h('div', { class: 'field' }, h('label', { for: 'login-style' }, 'Background'), h('select', { id: 'login-style', onchange: (e) => { theme.login_style = e.target.value; refresh(); } },
          [['waves', 'Waves in the theme\'s colours'], ['plain', 'Plain'], ['picture', 'A picture']].map(([v, label]) => h('option', { value: v, selected: theme.login_style === v }, label)))),
        h('div', { class: 'field' }, h('label', { for: 'login-picture' }, 'Picture: PNG, JPEG or WebP, under 1.5 MB. Anyone can see it, as it shows before signing in.'), pictureInput),
        loginText('login-heading', 'login_heading', 'Heading', 60), loginText('login-message', 'login_message', 'Message', 200, 'textarea')),
      h('div', { class: 'colour-group' }, h('h3', {}, 'Movement'),
        h('div', { class: 'field' }, h('label', { for: 'theme-motion' }, 'Animations'), h('select', { id: 'theme-motion', onchange: (e) => { theme.motion = e.target.value === 'on'; } },
          [['on', 'On: waves and slides between screens'], ['off', 'Off: everything changes at once']].map(([v, label]) => h('option', { value: v, selected: (theme.motion ? 'on' : 'off') === v }, label)))),
        h('p', { class: 'when' }, 'The wave takes its colours from the menu and links above. Anyone can still turn animations off for themselves in Settings.'),
        h('button', { type: 'button', onclick: guard(async () => {
          await tideWash({ name: theme.name || 'Your company', label: 'Now in' }, async () => {}, async () => {}, { vars: lookVars(theme[mode], theme.font), force: true });
        }) }, 'Preview the company switch'))),
    h('div', { class: 'maker-side' },
      h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Preview'), h('div', { class: 'mode-switch', role: 'group', 'aria-label': 'Which colours to edit' }, switchBtns)), h('div', { class: 'panel-body maker-previews' }, preview, loginHolder)),
      h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Easy to read?')), h('div', { class: 'panel-body' }, legible))))];
  refresh();
  shell(body, { title: isNew ? 'New theme' : theme.name, back: '#/themes', actions: [save] });
}

// ---------- Ask Keelson
// A side panel that answers "where do I..." with links to pages this person can open. It can't change anything, and it
// stays open, with what was asked, while they follow its links. Nothing is kept once they sign out or close the tab.
// ---------- help: the guides in docs/help, to read beside the page or on their own

async function helpGuides() {
  if (!state.help || state.help.company !== (state.me.tenant && state.me.tenant.id)) {
    state.help = { company: state.me.tenant && state.me.tenant.id, guides: (await api('GET', '/help')).guides };
  }
  return state.help.guides;
}

// The guides about a page, the one most about it first: a guide lists the pages it is about, the main ones first.
function guidesFor(guides, path) {
  if (path === '#/') return guides.filter((g) => g.key === 'getting-started');
  const seg = path.split('/');
  const ids = [];
  if (seg[1] === 'r' && seg[2]) ids.push(`r:${seg[2]}`);
  else if (seg[1] === 'report' && seg[2]) ids.push(`report:${seg[2]}`);
  // Otherwise the page whose address this one starts with, the longest that does.
  const pages = guides.flatMap((g) => g.pages).filter((p) => p.href === path || path.startsWith(p.href + '/'));
  pages.sort((a, b) => b.href.length - a.href.length);
  if (pages.length) ids.push(pages[0].id);
  if (seg[1] === 'designer') ids.push('page:designer');
  if (seg[1] === 'dash') ids.push('page:dash-new');
  // A guide about the page before one that only mentions it; then how near the front of its list the page is, for
  // the length of the list, since a guide names what it is mostly about first.
  const at = (g) => Math.min(...ids.map((id) => { const i = g.pages.findIndex((p) => p.id === id); return i < 0 ? Infinity : (g.pages[i].mention ? 1 : 0) + i / g.pages.length; }));
  return guides.filter((g) => at(g) < Infinity).sort((a, b) => at(a) - at(b) || a.pages.length - b.pages.length);
}

function guideBody(g, onLink) {
  return [
    ...g.body.split('\n').filter((p) => p.trim()).map((p) => h('p', {}, p)),
    h('h3', {}, 'Pages in this guide'),
    h('div', { class: 'help-pages' }, g.pages.map((p) => h('a', { class: 'btn', href: p.href, onclick: onLink }, p.title, h('span', { class: 'ask-area' }, p.area)))),
  ];
}

function helpButton() {
  if ((location.hash || '').startsWith('#/help')) return null;
  return h('button', { type: 'button', class: 'help-btn', 'aria-label': 'How this page works', title: 'How this page works', onclick: guard(async () => { await openHelp((location.hash || '#/').split('?')[0]); }) }, icon('help'));
}

async function openHelp(path, key) {
  const guides = await helpGuides();
  const about = guidesFor(guides, path);
  const g = (key && guides.find((x) => x.key === key)) || about[0];
  document.querySelector('dialog.help-drawer')?.remove();
  const close = () => { d.close(); d.remove(); };
  const d = h('dialog', { class: 'help-drawer', 'aria-label': g ? g.title : 'Help' },
    h('div', { class: 'help-head' }, h('h2', {}, g ? g.title : 'Help'), h('button', { type: 'button', 'aria-label': 'Close help', onclick: close }, 'Close')),
    h('div', { class: 'help-text' },
      g ? guideBody(g, close) : h('p', {}, 'There is no guide for this page yet.'),
      about.length > 1 ? [h('h3', {}, 'Also about this page'), h('div', { class: 'help-also' }, about.filter((x) => x !== g).map((x) => h('button', { type: 'button', class: 'link', onclick: guard(async () => { await openHelp(path, x.key); }) }, x.title)))] : null),
    h('div', { class: 'help-foot' }, h('a', { class: 'btn', href: '#/help', onclick: close }, 'All help')));
  d.addEventListener('close', () => d.remove());
  d.addEventListener('click', (e) => { if (e.target === d) close(); });
  document.body.append(d);
  d.showModal();
  d.querySelector('.help-head button').focus();
}

async function helpScreen(key) {
  const started = renderToken;
  const guides = await helpGuides();
  if (started !== renderToken) return;
  const g = key && guides.find((x) => x.key === key);
  if (g) {
    shell([h('div', { class: 'panel help-read' }, h('div', { class: 'panel-body help-text' }, guideBody(g)))], { title: g.title, back: '#/help' });
    return;
  }
  const find = h('input', { type: 'search', placeholder: 'Search the help', 'aria-label': 'Search the help', autocomplete: 'off' });
  const list = h('div', { class: 'help-list' });
  const draw = () => {
    const words = find.value.toLowerCase().split(/\s+/).filter(Boolean);
    const hits = guides.filter((x) => words.every((w) => (x.title + ' ' + x.body).toLowerCase().includes(w)));
    list.replaceChildren(...(hits.length ? hits.map((x) => h('a', { class: 'help-card', href: `#/help/${encodeURIComponent(x.key)}` }, h('strong', {}, x.title), h('span', {}, x.body.split(/(?<=\.)\s/)[0])))
      : [h('div', { class: 'empty' }, 'No guide mentions that. Try fewer or other words.')]));
  };
  find.addEventListener('input', draw);
  draw();
  shell([h('div', { class: 'help-search' }, find), list], { title: 'Help' });
}

function askKeelson() {
  if (!state.meta || !(state.meta.features || {}).assistant) return null;
  state.ask ??= { open: false, log: [] };
  const a = state.ask;
  const wrap = h('div', { class: 'ask' });
  const draw = () => {
    wrap.replaceChildren();
    if (!a.open) {
      wrap.append(h('button', { type: 'button', class: 'ask-open', 'aria-label': 'Ask Keelson', title: 'Ask Keelson where to find something', onclick: () => { a.open = true; a.opening = true; draw(); wrap.querySelector('textarea').focus(); } }, icon('ask'), h('span', {}, 'Ask')));
      return;
    }
    const box = h('textarea', { rows: 2, maxlength: 500, placeholder: can('reports.read') ? 'Where do I…? Show me…? Or: invoice Alder Street for 2 cabinets' : 'Where do I…? How do I…? Or: quote Alder Street for 2 cabinets', 'aria-label': 'Your question', onkeydown: (e) => { if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); send(); } } });
    const log = h('div', { class: 'ask-log', 'aria-live': 'polite' });
    const entry = (x) => h('div', { class: 'ask-turn' },
      h('div', { class: 'ask-q' }, x.q),
      x.waiting ? h('div', { class: 'ask-a ask-wait' }, 'Looking…')
        : x.error ? h('div', { class: 'ask-a ask-error' }, x.error)
        : h('div', { class: 'ask-a' }, h('p', {}, x.answer),
          // A drafted report opens in the designer, unsaved, where it runs as them and can be checked and changed.
          x.report ? h('div', { class: 'ask-links' }, h('button', { type: 'button', class: 'primary', onclick: () => { state.draftReport = JSON.parse(JSON.stringify(x.report)); if (matchMedia('(max-width: 860px)').matches) a.open = false; if ((location.hash || '').split('?')[0] === '#/designer/new') render(); else go('#/designer/new'); } }, 'Open the report')) : null,
          // A drafted record opens on its own new form, unsaved, with Ask Keelson's doubts beside it.
          x.draft ? h('div', { class: 'ask-links' }, h('button', { type: 'button', class: 'primary', onclick: () => { state.prefill = { res: x.draft.res, draft: JSON.parse(JSON.stringify(x.draft)) }; a.open = false; if ((location.hash || '').split('?')[0] === `#/r/${x.draft.res}/new`) render(); else go(`#/r/${x.draft.res}/new`); } }, `Open the draft ${x.draft.title.toLowerCase()}`)) : null,
          x.report && x.links.length ? h('p', { class: 'when' }, 'Already made, and may be what you are after:') : null,
          x.links.length ? h('div', { class: 'ask-links' }, x.links.map((l) => h('a', { class: 'btn', href: l.href, onclick: () => { if (matchMedia('(max-width: 860px)').matches) { a.open = false; } } }, l.title, h('span', { class: 'ask-area' }, l.area)))) : null,
          x.sure || x.draft ? null : h('p', { class: 'when' }, 'Not sure about this one. Check it, or ask your administrator.')));
    if (!a.log.length) {
      log.append(h('div', { class: 'ask-empty' }, h('p', {}, 'Ask where to find something or how to do it, in your own words.'),
        ['How do I pay a supplier?', 'Where do I see who owes us money?', ...(can('reports.read') ? ['Show me sales by customer this month'] : ['How do I do a stocktake?'])].map((q) => h('button', { type: 'button', class: 'link', onclick: () => { box.value = q; send(); } }, q))));
    } else a.log.forEach((x) => log.append(entry(x)));
    const send = async () => {
      const q = box.value.trim();
      if (!q || a.log.some((x) => x.waiting)) return;
      const x = { q, waiting: true };
      a.log.push(x);
      if (a.log.length > 20) a.log.shift();
      box.value = '';
      draw();
      try {
        Object.assign(x, await api('POST', '/assistant', { question: q, page: (location.hash || '#/').split('?')[0] }));
      } catch (e) { x.error = e.message; }
      x.waiting = false;
      // Only redrawn if it is still the panel on screen: a page change meanwhile draws it afresh with the answer.
      if (document.body.contains(wrap) && a.open) { draw(); const l = wrap.querySelector('.ask-log'); l.scrollTop = l.scrollHeight; wrap.querySelector('textarea').focus(); }
    };
    // It slides in when opened, and holds still when it redraws with an answer or on another page.
    const opening = a.opening;
    a.opening = false;
    wrap.append(h('section', { class: 'ask-panel' + (opening ? ' opening' : ''), role: 'dialog', 'aria-label': 'Ask Keelson', onkeydown: (e) => { if (e.key === 'Escape') { a.open = false; draw(); wrap.querySelector('.ask-open').focus(); } } },
      h('div', { class: 'ask-head' }, h('span', { class: 'area-mark' }, icon('ask')), h('div', { class: 'area-name' }, h('h2', {}, 'Ask Keelson'), h('div', { class: 'when' }, can('reports.read') ? 'Suggests pages, drafts reports and fills in forms for you to check. It never saves or changes anything.' : 'Suggests pages and fills in forms for you to check. It never saves or changes anything.')),
        h('button', { type: 'button', class: 'mini', onclick: () => { a.open = false; draw(); } }, 'Close')),
      log,
      h('div', { class: 'ask-foot' }, box, h('button', { type: 'button', class: 'primary', onclick: send }, 'Ask'))));
    requestAnimationFrame(() => { log.scrollTop = log.scrollHeight; });
  };
  draw();
  return wrap;
}

// The assistant's settings: the engine on this server, the model it uses, and whether this company has it on.
async function assistantScreen() {
  const started = renderToken;
  const d = await api('GET', '/admin/assistant');
  if (started !== renderToken) return;
  const gb = (b) => `${(b / 1e9).toFixed(1)} GB`;
  const write = can('admin.write');
  const panels = [h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Ask Keelson')), h('div', { class: 'panel-body' },
    h('p', {}, 'An assistant that answers questions like “how do I pay a supplier?” with links to the right pages. It runs on this server, so questions never leave it. It only knows the pages each person’s role can open, it never sees records, and it can’t change anything.'),
    d.configured ? h('div', { class: 'col-pick' }, h('span', { class: 'col-name' }, h('input', { type: 'checkbox', id: 'assistant-on', checked: d.on, disabled: !write || (!d.chosen && !d.on), onchange: guard(async (e) => {
      await api('PUT', '/admin/assistant', { on: e.target.checked });
      await loadSession();
      await render();
      setMsg(e.target.checked ? 'Ask Keelson is on for everyone here.' : 'Ask Keelson is off.', 'ok');
    }) }), h('label', { for: 'assistant-on' }, 'On for everyone in this company'))) : null,
    !d.configured ? h('p', { class: 'when' }, 'This server has no model engine yet. Whoever runs it can add one: see “The assistant” in the README.') :
      h('p', { class: 'when' }, d.engine ? 'The engine on this server is running.' : 'The engine isn’t answering. Check the ai service is running.'),
    d.configured && !d.keyed ? h('p', { class: 'read-warn' }, 'The engine has no key, so anything that can reach it could use it. Set AI_KEY in .env and restart.') : null))];
  if (d.configured) {
    const busy = d.models.some((m) => m.download && !m.download.error);
    panels.push(h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Model')), h('div', { class: 'table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, h('th', {}, 'Model'), h('th', {}, 'Good for'), h('th', { class: 'n' }, 'Size'), h('th', {}, 'Here'), d.manage ? h('th', {}) : null)),
      h('tbody', {}, d.models.map((m) => {
        const dl = m.download;
        const here = dl && !dl.error ? `Downloading, ${Math.floor((100 * dl.done) / dl.total)}%` : dl && dl.error ? dl.error : m.present ? (d.chosen === m.key ? 'In use' : 'Downloaded') : 'Not downloaded';
        return h('tr', {}, h('td', {}, m.name), h('td', {}, m.needs), h('td', { class: 'n' }, gb(m.bytes)), h('td', {}, here),
          d.manage ? h('td', { class: 'n' },
            !m.present && !(dl && !dl.error) ? h('button', { class: 'mini', onclick: guard(async () => { await api('POST', '/admin/assistant/download', { model: m.key }); await render(); }) }, 'Download') : null,
            m.present && d.chosen !== m.key ? h('button', { class: 'mini', onclick: guard(async () => { await api('POST', '/admin/assistant/choose', { model: m.key }); await render(); }) }, 'Use this') : null,
            m.present ? h('button', { class: 'mini', onclick: guard(async () => {
              if (!confirm(`Remove ${m.name}? Its ${gb(m.bytes)} file is deleted; it can be downloaded again.`)) return;
              await api('DELETE', `/admin/assistant/models/${m.key}`); await render();
            }) }, 'Remove') : null) : null);
      })))), h('p', { class: 'doc-note' }, d.manage ? 'Each file is checked against the one Keelson was tested with before it is used. Nothing is downloaded until you choose to.' : 'Models are managed by whoever runs this server.')));
    if (busy) setTimeout(() => { if (location.hash === '#/assistant') render(); }, 2000);
  }
  shell(panels, { title: 'Assistant' });
}

// The machine Keelson runs on, refreshed every few seconds while this page is open. Only on someone's own server.
function machinePanel() {
  // In the 1,024s that memory and system tools use, so an 8 GB card reads as 8 GB.
  const gb = (b) => (b >= 2 ** 30 ? `${(b / 2 ** 30).toFixed(1)} GB` : `${Math.round(b / 2 ** 20)} MB`);
  const body = h('div', { class: 'tiles machine-tiles' }, ['Processor', 'Memory', 'Disk', 'Graphics'].map((k) => h('div', { class: 'tile' }, h('div', { class: 'k' }, k), h('div', { class: 'v' }, '–'))));
  const gauge = (k, v, share, note, alert) => h('div', { class: 'tile' + (alert ? ' alert' : '') }, h('div', { class: 'k' }, k), h('div', { class: 'v' }, v),
    share == null ? null : meter(Math.min(1, Math.max(0, share)), share > 0.9 ? 'meter-high' : ''), note ? h('div', { class: 'machine-note' }, note) : null);
  const fill = (m) => {
    const t = [];
    const c = m.cpu;
    t.push(gauge('Processor', c.percent == null ? '–' : `${Math.round(c.percent)}%`, c.percent == null ? null : c.percent / 100, [c.cores ? `${c.cores} cores` : null, c.load.length ? `load ${c.load[0].toFixed(2)}` : null].filter(Boolean).join(' · ')));
    if (m.memory.total) t.push(gauge('Memory', `${gb(m.memory.used)} of ${gb(m.memory.total)}`, m.memory.used / m.memory.total, m.memory.keelson ? `Keelson itself ${gb(m.memory.keelson)}` : null, m.memory.used / m.memory.total > 0.9));
    if (m.disk) t.push(gauge('Disk', `${gb(m.disk.free)} free`, (m.disk.total - m.disk.free) / m.disk.total, `of ${gb(m.disk.total)} · database ${gb(m.database)}`, m.disk.free / m.disk.total < 0.1));
    for (const card of m.cards) {
      const name = `Graphics, ${card.maker}${card.built_in ? ' built-in' : ''}`;
      if (card.memory_total == null) { t.push(gauge(name, 'Present', null, `${card.maker}’s driver doesn’t share its figures here yet`)); continue; }
      const extra = [card.busy != null ? `busy ${card.busy}%` : null, card.temperature != null ? `${card.temperature}°C` : null, card.watts != null ? `${card.watts} W` : null].filter(Boolean).join(' · ');
      t.push(gauge(name, `${gb(card.memory_used)} of ${gb(card.memory_total)}`, card.memory_used / card.memory_total, extra));
    }
    if (m.assistant) t.push(gauge('Assistant', m.assistant === 'loaded' ? 'On the card' : 'Asleep', null, m.assistant === 'loaded' ? 'Answering straight away' : 'Loads on the next question, in a few seconds'));
    body.replaceChildren(...t);
  };
  const panel = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'This machine'), h('span', { class: 'when' }, 'Updates every 5 seconds')), h('div', { class: 'panel-body' }, body));
  const tick = guard(async () => {
    if (!document.body.contains(panel)) return;
    fill(await api('GET', '/system/machine'));
    setTimeout(() => { if (document.body.contains(panel) && location.hash.startsWith('#/system')) tick(); }, 5000);
  });
  setTimeout(tick, 0);
  return panel;
}

async function systemScreen() {
  const started = renderToken;
  const [d, signIns] = await Promise.all([api('GET', '/system/status'), api('GET', '/system/sessions')]);
  if (started !== renderToken) return;
  const hours = Math.floor(d.uptime_seconds / 3600);
  const ok = (good) => (good ? 'Running' : 'Not set up');
  const tile = (k, v, alert) => h('div', { class: 'tile' + (alert ? ' alert' : '') }, h('div', { class: 'k' }, k), h('div', { class: 'v' }, String(v)));
  const failing = d.queues.some((q) => q.failed > 0);
  const tiles = h('div', { class: 'tiles' },
    tile('Version', d.version), tile('Up for', hours ? `${hours} h` : `${Math.floor(d.uptime_seconds / 60)} min`), tile('Database answers in', `${d.database_ms} ms`),
    tile('Background work', ok(d.background_work), !d.background_work), tile('Email', ok(d.mail), !d.mail), tile('Failed sign-ins, 24 h', d.failed_sign_ins, d.failed_sign_ins > 10));
  const table = (title, heads, rows, empty) => h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, title)),
    rows.length ? h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, heads.map(([t, n]) => h('th', { class: n ? 'n' : '', scope: 'col' }, t)))), h('tbody', {}, rows))) : h('div', { class: 'empty' }, empty));
  const queues = table('Waiting to go out', [['Queue'], ['Waiting', true], ['Gave up', true]], d.queues.map((q) => h('tr', {}, h('td', {}, q.name), h('td', { class: 'n' }, String(q.waiting)), h('td', { class: 'n' }, String(q.failed)))), 'Nothing is queued.');
  const c = d.counts;
  const held = table('What this company holds', [['Records'], ['Count', true]], [['People', c.staff], ['Customers in the portal', c.portal_users], ['Journals', c.journals], ['Invoices and bills', c.invoices], ['Sales orders', c.sales_orders], ['Items', c.items], ['Customers and vendors', c.accounts], ['Audit entries', c.audit_entries], ['Approvals waiting', c.approvals_waiting], ['Files, MB', (c.file_bytes / 1048576).toFixed(1)]].map(([k, v]) => h('tr', {}, h('td', {}, k), h('td', { class: 'n' }, String(v)))), '');
  const jobs = table('Background work, latest first', [['When'], ['Kind'], ['What'], ['Result'], ['Said']], d.jobs.map((j) => h('tr', {}, h('td', {}, fmtDateTime(j.at)), h('td', {}, nice(j.kind)), h('td', {}, j.name), h('td', {}, statusTag(j.status)), h('td', {}, j.message || ''))), 'Nothing has run yet.');
  const idle = { minutes: signIns.idle_minutes == null ? '' : String(signIns.idle_minutes) };
  const sessions = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, `Signed in now (${signIns.rows.length})`)),
    h('div', { class: 'panel-body form-grid' }, field({ name: 'minutes', label: 'Sign people out after this many idle minutes, blank for never', kind: 'int' }, idle, !can('admin.write')),
      can('admin.write') ? h('div', { class: 'field' }, h('label', {}, ' '), h('button', { onclick: guard(async () => { await api('PUT', '/system/idle', { minutes: idle.minutes === '' || idle.minutes == null ? null : Number(idle.minutes) }); setMsg('Saved.', 'ok'); }) }, 'Save limit')) : null),
    h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, ['Who', 'From', 'Last active', 'Signed in', ''].map((t) => h('th', { scope: 'col' }, t)))),
      h('tbody', {}, signIns.rows.map((x) => h('tr', {}, h('td', {}, `${x.name} (${x.email})`), h('td', {}, x.ip && x.ip !== 'direct' ? x.ip : ''), h('td', {}, x.last_seen ? fmtDateTime(x.last_seen) : ''), h('td', {}, fmtDateTime(x.signed_in)),
        h('td', {}, can('admin.write') ? h('button', { class: 'mini', onclick: guard(async () => { await api('DELETE', `/system/sessions/${x.id}`); render(); }) }, 'Sign out') : null)))))));
  const allowed = await api('GET', '/system/allowed-addresses');
  const list = { ranges: allowed.ranges.join('\n') };
  const addresses = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Where staff may work from')),
    h('div', { class: 'panel-body form-grid' }, field({ name: 'ranges', label: 'Addresses or ranges, one a line. Blank for anywhere. The customer portal is not limited.', kind: 'longtext' }, list, !can('admin.write')),
      h('div', { class: 'field' }, h('label', {}, ' '), h('p', { class: 'muted' }, allowed.you === 'direct' ? 'This server cannot see addresses yet.' : `You are on ${allowed.you}.`),
        can('admin.write') ? h('button', { onclick: guard(async () => { await api('PUT', '/system/allowed-addresses', { ranges: (list.ranges || '').split('\n') }); setMsg('Saved.', 'ok'); }) }, 'Save addresses') : null)));
  if (started !== renderToken) return;
  const machine = state.me.self_hosted ? machinePanel() : null;
  shell([machine, tiles, h('div', { class: 'two' }, queues, held), jobs, sessions, addresses], { title: 'System monitor', tag: failing ? statusTag('failed') : null });
}

// Rights screen by screen. A right set here beats the module's, and an administration screen can only be narrowed.
// ---------- what a role may do
// Everything here is chosen, never typed, and nothing is kept until Save. A role is stored as a list of rights:
// `sales.read`, `sales.*`, `screen:items=view` and so on. This screen is the only thing most people should ever see of that.
const MODULE_LEVELS = [['none', 'No access'], ['view', 'View'], ['edit', 'View and edit'], ['full', 'Everything, including posting and approving']];
const LEVEL_WORDS = { none: 'No access', view: 'View', edit: 'View and edit', full: 'Everything', custom: 'Custom', every: 'Everything' };
const SCREEN_LEVELS = [['none', 'No access'], ['view', 'View only'], ['edit', 'View and edit'], ['full', 'Everything']];

async function roleEditor(r, which, query) {
  const started = renderToken;
  const isNew = which === 'new';
  const [rec, list] = await Promise.all([isNew ? null : api('GET', `/r/roles/${which}`), api('GET', '/r/roles?limit=200&sort=name')]);
  if (started !== renderToken) return;
  const from = query.get ? query.get('from') : null;
  const source = from ? list.rows.find((x) => x.id === from) : null;
  const write = canRes(r, 'write');
  const fixed = !!(rec && rec.builtin && (rec.perms || []).includes('*'));
  const editable = write && !fixed;
  let name = rec ? rec.name : (source ? `${source.name} copy` : '');
  let perms = new Set((rec || source || { perms: [] }).perms || []);
  const modules = state.meta.modules.map((m) => ({ ...m, screens: state.meta.resources.filter((x) => x.module === m.key && x.nav), reports: state.meta.reports.filter((x) => x.module === m.key) })).filter((m) => m.screens.length || m.reports.length);
  let current = modules[0];
  let fieldsFor = null;
  let find = '';
  const save = h('button', { class: 'primary', disabled: true }, isNew ? 'Create role' : 'Save role');
  const changed = () => { state.dirty = true; save.disabled = !editable; };
  const everything = () => perms.has('*');
  const moduleLevel = (key) => {
    if (everything() || perms.has(`${key}.*`)) return 'full';
    const ops = ['read', 'write', 'post', 'delete'].filter((o) => perms.has(`${key}.${o}`));
    const shown = ops.join();
    return shown === '' ? 'none' : shown === 'read' ? 'view' : shown === 'read,write' ? 'edit' : 'custom';
  };
  const setModule = (key, level) => {
    for (const o of ['read', 'write', 'post', 'delete', '*']) perms.delete(`${key}.${o}`);
    if (level === 'view') perms.add(`${key}.read`);
    if (level === 'edit') { perms.add(`${key}.read`); perms.add(`${key}.write`); }
    if (level === 'full') perms.add(`${key}.*`);
  };
  const rightOf = (kind, n) => { const prefix = `${kind}:${n}=`; const f = [...perms].find((p) => p.startsWith(prefix)); return f ? f.slice(prefix.length) : ''; };
  const setRight = (kind, n, level) => { const prefix = `${kind}:${n}=`; [...perms].filter((p) => p.startsWith(prefix)).forEach((p) => perms.delete(p)); if (level) perms.add(prefix + level); };
  const exceptions = (m) => m.screens.filter((x) => rightOf('screen', x.name)).length + m.reports.filter((x) => rightOf('report', x.name)).length
    + [...perms].filter((p) => m.screens.some((x) => p.startsWith(`field:${x.name}.`))).length;

  const rail = h('nav', { class: 'role-rail', 'aria-label': 'Areas' });
  const pane = h('div', { class: 'role-pane' });
  const drawRail = () => rail.replaceChildren(...modules.map((m) => {
    const level = moduleLevel(m.key);
    const extra = exceptions(m);
    return h('button', { type: 'button', class: `role-area level-${level}${m === current ? ' on' : ''}`, 'aria-current': m === current ? 'true' : null, onclick: () => { current = m; fieldsFor = null; find = ''; draw(); } },
      icon(m.key), h('span', { class: 'role-area-name' }, m.title), h('span', { class: 'role-area-level' }, LEVEL_WORDS[level], extra ? `, ${extra} set separately` : ''));
  }));
  const rowSelect = (label, value, inherited, options, onChange) => h('select', { 'aria-label': label, disabled: !editable || everything(), onchange: (e) => { onChange(e.target.value); changed(); drawRail(); } },
    h('option', { value: '', selected: !value }, `Same as the area (${inherited})`), options.map(([v, t]) => h('option', { value: v, selected: value === v }, t)));
  const screenRow = (m, x) => {
    const inherited = LEVEL_WORDS[moduleLevel(m.key)];
    const options = m.key === 'admin' ? SCREEN_LEVELS.slice(0, 1) : SCREEN_LEVELS;
    const fieldCount = [...perms].filter((p) => p.startsWith(`field:${x.name}.`)).length;
    return [h('tr', {}, h('td', {}, x.title),
      h('td', {}, rowSelect(`Rights on ${x.title}`, rightOf('screen', x.name), inherited, options, (v) => setRight('screen', x.name, v))),
      h('td', { class: 'n' }, m.key === 'admin' ? null : h('button', { class: 'mini', type: 'button', 'aria-expanded': String(fieldsFor === x.name), onclick: () => { fieldsFor = fieldsFor === x.name ? null : x.name; draw(); } }, fieldCount ? `Fields (${fieldCount} set)` : 'Fields'))),
    fieldsFor === x.name ? h('tr', { class: 'role-fields' }, h('td', { colspan: 3 }, h('table', {}, h('tbody', {},
      [...x.fields, ...(x.lines ? x.lines.fields.map((l) => ({ ...l, label: `${l.label} (on lines)` })) : []), ...customFields(x).map((c) => ({ name: `custom.${c.name}`, label: `${c.label} (your own field)` }))].map((f) => h('tr', {}, h('td', {}, f.label),
        h('td', {}, h('select', { 'aria-label': `Rights on ${f.label}`, disabled: !editable || everything(), onchange: (e) => { setRight('field', `${x.name}.${f.name}`, e.target.value); changed(); drawRail(); } },
          [['', 'Same as the screen'], ['none', 'Hidden'], ['view', 'Can see, not change']].map(([v, t]) => h('option', { value: v, selected: rightOf('field', `${x.name}.${f.name}`) === v }, t)))))))))) : null].filter(Boolean);
  };
  const draw = () => {
    drawRail();
    const m = current;
    const at = modules.indexOf(m);
    const level = moduleLevel(m.key);
    const term = find.trim().toLowerCase();
    const screens = m.screens.filter((x) => !term || x.title.toLowerCase().includes(term));
    const reports = m.reports.filter((x) => !term || x.title.toLowerCase().includes(term));
    pane.replaceChildren(
      h('div', { class: 'panel-head' }, h('h2', { class: 'role-pane-title' }, icon(m.key), m.title),
        h('div', { class: 'role-step' },
          h('button', { class: 'mini', type: 'button', disabled: at === 0, onclick: () => { current = modules[at - 1]; fieldsFor = null; find = ''; draw(); } }, 'Previous area'),
          h('button', { class: 'mini', type: 'button', disabled: at === modules.length - 1, onclick: () => { current = modules[at + 1]; fieldsFor = null; find = ''; draw(); } }, 'Next area'))),
      h('div', { class: 'panel-body' },
        h('fieldset', { class: 'role-levels', disabled: !editable || everything() }, h('legend', {}, `Across ${m.title}`),
          [...(m.key === 'admin' ? MODULE_LEVELS.slice(0, 3) : MODULE_LEVELS), ...(level === 'custom' ? [['custom', `Custom: ${['read', 'write', 'post', 'delete'].filter((o) => perms.has(`${m.key}.${o}`)).join(', ')}`]] : [])].map(([v, t]) => h('label', { class: 'role-level' },
            h('input', { type: 'radio', name: `area-${m.key}`, value: v, checked: level === v, onchange: () => { setModule(m.key, v); changed(); draw(); } }), t))),
        m.key === 'admin' ? h('div', { class: 'field check' }, h('input', { type: 'checkbox', id: 'may-start', checked: perms.has('companies.create'), disabled: !editable || everything(), onchange: (e) => { if (e.target.checked) perms.add('companies.create'); else perms.delete('companies.create'); changed(); } }), h('label', { for: 'may-start' }, 'Can start new companies')) : null,
        m.screens.length + m.reports.length > 8 ? h('input', { type: 'search', class: 'role-find', placeholder: `Find in ${m.title}`, 'aria-label': `Find in ${m.title}`, value: find, oninput: (e) => { find = e.target.value; const pos = e.target.selectionStart; draw(); const box = pane.querySelector('.role-find'); box.focus(); box.setSelectionRange(pos, pos); } }) : null),
      screens.length ? h('div', { class: 'table-wrap' }, h('table', { class: 'access' }, h('thead', {}, h('tr', {}, h('th', {}, 'Page'), h('th', {}, 'Access'), h('th', {}))), h('tbody', {}, screens.flatMap((x) => screenRow(m, x))))) : null,
      reports.length ? h('div', { class: 'table-wrap' }, h('table', { class: 'access' }, h('thead', {}, h('tr', {}, h('th', {}, 'Report'), h('th', {}, 'Access'), h('th', {}))), h('tbody', {}, reports.map((x) => h('tr', {}, h('td', {}, x.title),
        h('td', {}, rowSelect(`Rights on ${x.title} (report)`, rightOf('report', x.name), LEVEL_WORDS[level], [['none', 'No access'], ['view', 'Can run']], (v) => setRight('report', x.name, v))), h('td', {})))))) : null);
    fullBox.checked = everything();
    workspace.classList.toggle('all-allowed', everything());
  };
  const fullBox = h('input', { type: 'checkbox', id: 'role-everything', disabled: !editable, checked: everything(), onchange: (e) => { if (e.target.checked) perms.add('*'); else perms.delete('*'); changed(); draw(); } });
  const nameBox = h('input', { type: 'text', id: 'role-name', value: name, disabled: !editable || fixed, maxlength: 120, oninput: (e) => { name = e.target.value; changed(); } });
  const workspace = h('div', { class: 'panel role-work' }, rail, pane);
  save.onclick = guard(async () => {
    const body = { name, perms: [...perms] };
    if (isNew) {
      const made = await api('POST', '/r/roles', body);
      state.dirty = false;
      go(`#/r/roles/${made.id}`);
    } else {
      await api('PUT', `/r/roles/${which}`, { ...body, version: rec.version });
      state.dirty = false;
      await render();
      setMsg('Saved.', 'ok');
    }
  });
  const others = list.rows.filter((x) => !rec || x.id !== rec.id);
  const top = h('div', { class: 'panel' }, h('div', { class: 'panel-body role-top' },
    h('div', { class: 'field' }, h('label', { for: 'role-name' }, 'Name', h('span', { class: 'req' }, ' *')), nameBox),
    isNew ? h('div', { class: 'field' }, h('label', { for: 'role-from' }, 'Start from'), h('select', { id: 'role-from', onchange: (e) => {
      const from = list.rows.find((x) => x.id === e.target.value);
      perms = new Set(from ? from.perms : []);
      changed();
      draw();
    } }, h('option', { value: '' }, 'Nothing: no access to anything'), others.map((x) => h('option', { value: x.id, selected: source && source.id === x.id }, x.name)))) : null,
    h('div', { class: 'field check role-all' }, fullBox, h('label', { for: 'role-everything' }, 'Everything in every area')),
    fixed ? h('p', { class: 'doc-note' }, 'This standard role can always do everything, so a company can never lock itself out. To make something narrower, copy it.') : null,
    rec && rec.builtin && !fixed ? h('p', { class: 'doc-note' }, 'This is a standard role. You can change what it allows, but it can\'t be deleted.') : null));
  draw();
  const actions = [
    !isNew && write ? h('button', { onclick: () => go(`#/r/roles/new?from=${which}`) }, 'Copy') : null,
    !isNew && write && !rec.builtin ? h('button', { class: 'danger', onclick: guard(async () => { if (!confirm(`Delete the role ${rec.name}?`)) return; await api('DELETE', `/r/roles/${which}`); state.dirty = false; go('#/r/roles'); }) }, 'Delete') : null,
    editable ? save : null,
  ].filter(Boolean);
  shell([top, workspace], { title: isNew ? 'New role' : rec.name, back: '#/r/roles', actions });
}

async function groupScreen() {
  const started = renderToken;
  const list = await api('GET', '/group/companies');
  if (started !== renderToken) return;
  const chosen = new Set(list.rows.map((r) => r.id));
  const vals = { report: 'balance_sheet', from: new Date().getFullYear() + '-01-01', to: today() };
  const holder = h('div');
  const run = guard(async () => {
    const d = await api('GET', '/group/report' + qs({ ...vals, companies: [...chosen].join(',') }));
    holder.replaceChildren(h('div', { class: 'panel report' }, h('div', { class: 'table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, d.columns.map((c) => h('th', { class: c.kind === 'money' ? 'n' : '', scope: 'col' }, c.label)))),
      h('tbody', {}, d.rows.map((row) => h('tr', { class: row._style || '' }, d.columns.map((c) => h('td', { class: c.kind === 'money' ? 'n' : '' }, c.kind === 'money' ? money(row[c.key]) : (row[c.key] ?? ''))))))))));
  });
  const reportField = field({ name: 'report', label: 'Report', kind: 'enum', options: ['balance_sheet', 'income_statement'], default: 'balance_sheet', required: true }, vals, false);
  const picks = h('div', { class: 'field wide' }, h('label', {}, 'Companies'), h('div', { class: 'toolbar' }, list.rows.map((c) => {
    const id = 'g' + (++uid);
    return h('span', {}, h('input', { type: 'checkbox', id, checked: true, onchange: (e) => { if (e.target.checked) chosen.add(c.id); else chosen.delete(c.id); } }), ' ', h('label', { for: id }, `${c.name} (${c.base_currency})`));
  })));
  const ic = { to_company: '', date: today(), description: '', amount: '', from_account: null, to_account: null, rate: '' };
  const theirAccount = h('select', { 'aria-label': 'Their account', onchange: (e) => { ic.to_account = e.target.value || null; } });
  const others = list.rows.filter((r) => r.can_post && state.me.tenant && r.id !== state.me.tenant.id);
  const icPanel = others.length && can('gl.post') ? h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Record an intercompany payment')), h('div', { class: 'panel-body' }, h('div', { class: 'form-grid' },
    h('div', { class: 'field' }, h('label', {}, 'On behalf of'), h('select', { onchange: guard(async (e) => {
      ic.to_company = e.target.value; ic.to_account = null;
      const d = e.target.value ? await api('GET', '/group/accounts' + qs({ company: e.target.value })) : { rows: [] };
      theirAccount.replaceChildren(h('option', { value: '' }, ''), ...d.rows.map((a) => h('option', { value: a.id }, a.label)));
    }) }, h('option', { value: '' }, ''), others.map((o) => h('option', { value: o.id }, o.name)))),
    field({ name: 'date', label: 'Date', kind: 'date' }, ic, false), field({ name: 'description', label: 'Description', kind: 'text' }, ic, false), field({ name: 'amount', label: 'Amount', kind: 'money' }, ic, false),
    field({ name: 'from_account', label: 'Paid from, this company', kind: 'ref', target: 'accounts' }, ic, false),
    h('div', { class: 'field' }, h('label', {}, 'Charged to, in their books'), theirAccount),
    field({ name: 'rate', label: 'Their currency per one of ours', kind: 'decimal' }, ic, false),
    h('div', { class: 'field' }, h('label', {}, '\u00a0'), h('button', { onclick: guard(async () => { await api('POST', '/group/intercompany', { ...ic, rate: ic.rate || null }); setMsg('Posted in both companies.', 'ok'); run(); }) }, 'Post in both'))))) : null;
  shell([h('form', { class: 'params', onsubmit: (e) => { e.preventDefault(); run(); } }, reportField,
    field({ name: 'from', label: 'From (income statement)', kind: 'date' }, vals, false), field({ name: 'to', label: 'To', kind: 'date' }, vals, false), picks, h('button', { class: 'primary', type: 'submit' }, 'Run')), holder, icPanel], { title: 'Group accounts and intercompany' });
  run();
}

// ---------- customer portal
async function portalOrderPanel() {
  const { items, sites } = await api('GET', '/portal/catalogue');
  if (!items.length) return null;
  const wanted = new Map();
  const order = { reference: '', ship_to_id: sites.length ? sites[0].id : null };
  const review = h('div', {});
  const body = () => ({ lines: [...wanted].filter(([, q]) => Number(q) > 0).map(([item_id, qty]) => ({ item_id, qty: String(qty) })), reference: order.reference, ship_to_id: order.ship_to_id });
  const check = guard(async () => {
    // What is ordered is what was priced, even if a quantity is changed after.
    const asked = body();
    const p = await api('POST', '/portal/orders/preview', asked);
    review.replaceChildren(h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, h('th', {}, 'Item'), h('th', { class: 'num' }, 'Quantity'), h('th', { class: 'num' }, 'Price'), h('th', { class: 'num' }, 'Amount'))),
      h('tbody', {}, p.lines.map((l) => h('tr', {}, h('td', {}, l.item), h('td', { class: 'num' }, String(Number(l.qty))), h('td', { class: 'num' }, money(l.unit_price, p.currency)), h('td', { class: 'num' }, money(l.amount, p.currency))))))),
      h('p', {}, `Net ${money(p.subtotal, p.currency)}, VAT ${money(p.tax_total, p.currency)}, total ${money(p.total, p.currency)} ${p.currency}`),
      h('button', { class: 'primary', onclick: guard(async () => { const r = await api('POST', '/portal/orders', asked); await render(); setMsg(`Order ${r.number} received. Thank you.`, 'ok'); }) }, 'Place order'));
  });
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Place an order')), h('div', { class: 'panel-body' },
    h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, h('th', {}, 'Code'), h('th', {}, 'Item'), h('th', {}, 'In stock'), h('th', { class: 'num' }, 'Quantity'))),
      h('tbody', {}, items.map((i) => h('tr', {}, h('td', {}, i.sku), h('td', {}, i.name), h('td', {}, i.in_stock ? 'Yes' : 'On order'), h('td', { class: 'num' }, h('input', { type: 'number', min: 0, step: 'any', 'aria-label': `Quantity of ${i.name}`, class: 'qty-input', oninput: (e) => { wanted.set(i.id, e.target.value); review.replaceChildren(); } }))))))),
    h('div', { class: 'form-grid' }, field({ name: 'reference', label: 'Your order number', kind: 'text' }, order, false),
      sites.length ? h('div', { class: 'field' }, h('label', {}, 'Deliver to'), h('select', { 'aria-label': 'Deliver to', onchange: (e) => { order.ship_to_id = e.target.value; } }, sites.map((x) => h('option', { value: x.id }, x.name)))) : null),
    h('p', {}, h('button', { onclick: check }, 'Check prices')), review));
}

async function portalScreen() {
  const started = renderToken;
  const d = await api('GET', '/portal/summary');
  const invTable = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Invoices')),
    d.invoices.length ? h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, h('th', {}, 'Number'), h('th', {}, 'Date'), h('th', {}, 'Due'), h('th', { class: 'n' }, 'Total'), h('th', { class: 'n' }, 'Still to pay'))),
      h('tbody', {}, d.invoices.map((i) => h('tr', { class: 'link', tabindex: 0, onclick: () => go(`#/portal/invoice/${i.id}`) }, h('td', {}, i.number), h('td', {}, fmtDate(i.date)), h('td', {}, fmtDate(i.due_date)), h('td', { class: 'n' }, `${money(i.total, i.currency)} ${i.currency}`), h('td', { class: 'n' }, money(i.open_balance, i.currency)))))))
      : h('div', { class: 'empty' }, 'No invoices yet.'));
  const orders = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Orders')),
    d.orders.length ? h('div', { class: 'table-wrap' }, h('table', {}, h('tbody', {}, d.orders.map((o) => h('tr', {}, h('td', {}, o.number), h('td', {}, fmtDate(o.date)), h('td', {}, o.status === 'draft' ? h('span', { class: 'tag' }, 'Received') : statusTag(o.status)), h('td', { class: 'n' }, `${money(o.total, o.currency)} ${o.currency}`)))))) : h('div', { class: 'empty' }, 'No orders yet.'));
  const kase = { subject: '', description: '' };
  const help = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Ask for help')), h('div', { class: 'panel-body' },
    field({ name: 'subject', label: 'What is this about?', kind: 'text' }, kase, false),
    field({ name: 'description', label: 'Details', kind: 'longtext' }, kase, false),
    h('p', {}, h('button', { onclick: guard(async () => { const r = await api('POST', '/portal/cases', kase); await render(); setMsg(`Case ${r.number} raised.`, 'ok'); }) }, 'Send')),
    h('div', { class: 'log' }, (d.cases || []).map((c) => h('div', {}, `${c.number}: ${c.subject}`, h('div', { class: 'when' }, `${nice(c.status)}, ${fmtDate(c.date)}`), c.resolution ? h('div', {}, c.resolution) : null)))));
  const sent = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Deliveries')),
    (d.shipments || []).length ? h('div', { class: 'table-wrap' }, h('table', {}, h('tbody', {}, d.shipments.map((x) => h('tr', {}, h('td', {}, x.number), h('td', {}, fmtDate(x.date)), h('td', {}, x.carrier || ''), h('td', {}, x.tracking_number || '')))))) : h('div', { class: 'empty' }, 'Nothing has shipped yet.'));
  const { rows: articles } = await api('GET', '/portal/articles');
  const library = articles.length ? h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Help articles')), h('div', { class: 'panel-body' },
    articles.map((a) => h('details', { class: 'article' }, h('summary', {}, a.title), h('p', { class: 'article-body' }, a.body))))) : null;
  const req = { description: '' };
  const service = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Service')), h('div', { class: 'panel-body' },
    field({ name: 'description', label: 'Report a problem', kind: 'longtext' }, req, false),
    h('p', {}, h('button', { onclick: guard(async () => { const r = await api('POST', '/portal/service-requests', req); setMsg(`Request ${r.number} sent.`, 'ok'); }) }, 'Send request')),
    h('div', { class: 'log' }, d.service.map((s) => h('div', {}, `${s.number}: ${s.description || ''}`, h('div', { class: 'when' }, `${nice(s.status)}, ${fmtDate(s.date)}`))))));
  const shop = await portalOrderPanel();
  if (started !== renderToken) return;
  portalShell([h('div', { class: 'tiles' }, h('div', { class: 'tile' }, h('div', { class: 'k' }, 'Your balance'), h('div', { class: 'v' }, d.balances.length ? d.balances.map((b) => h('div', {}, d.balances.length > 1 || b.currency !== state.me.tenant.base_currency ? `${money(b.amount, b.currency)} ${b.currency}` : money(b.amount, b.currency))) : money(0)))), shop, invTable, h('div', { class: 'two' }, orders, service), sent, help, library], `${d.customer}, with ${d.company}`);
}

async function portalInvoice(id) {
  const started = renderToken;
  const r = await api('GET', `/portal/invoices/${id}`);
  if (started !== renderToken) return;
  const cur = r.currency;
  portalShell(h('div', { class: 'paper' }, h('div', { class: 'big' }, `${r.doc_type === 'credit' ? 'Credit note' : 'Invoice'} ${r.number}`),
    h('p', { class: 'muted' }, `Date ${fmtDate(r.date)}`, r.due_date ? `, due ${fmtDate(r.due_date)}` : ''),
    h('table', {}, h('thead', {}, h('tr', {}, h('th', {}, 'Description'), h('th', { class: 'n' }, 'Quantity'), h('th', { class: 'n' }, 'Tax'), h('th', { class: 'n' }, 'Amount'))),
      h('tbody', {}, r.lines.map((l) => h('tr', {}, h('td', {}, l.description || ''), h('td', { class: 'n' }, qty(l.qty)), h('td', { class: 'n' }, money(l.tax_amount, cur)), h('td', { class: 'n' }, money(l.amount, cur)))))),
    h('div', { class: 'totals' }, h('div', { class: 'grand' }, h('span', {}, `Total ${cur}`), h('span', {}, money(r.total, cur))), h('div', {}, h('span', {}, 'Still to pay'), h('span', {}, money(r.open_balance, cur)))), r.notice ? h('p', { class: 'muted' }, r.notice) : null), r.number, '#/');
}

function portalShell(content, title, back) {
  $app.replaceChildren(h('main', { class: 'main' }, h('div', { class: 'bar' }, h('div', { class: 'bar-row' }, back ? h('a', { class: 'btn', href: back }, 'Back') : h('span', { class: 'wordmark' }, logo()),
    h('div', { class: 'bar-title' }, h('h1', {}, title)), h('div', { class: 'bar-actions' }, h('button', { onclick: guard(async () => { await signOut(); }) }, 'Sign out'))),
    h('div', { id: 'msg', class: 'msg', role: 'status' })), h('div', { class: 'content' }, content)));
}

// ---------- settings panels for connected services
function billingPanel() {
  const body = h('div', { class: 'panel-body' }, 'Loading');
  guard(async () => {
    const b = await api('GET', '/billing');
    const open = (path, data) => guard(async () => { const r = await api('POST', path, data); location.href = r.url; });
    body.replaceChildren(
      h('p', {}, `Plan: ${nice(b.plan)}`, b.subscription_status ? `, subscription ${nice(b.subscription_status)}` : ''),
      b.enabled ? h('div', { class: 'toolbar' },
        b.plans.filter((p) => p.code !== 'trial').map((p) => h('button', { onclick: open('/billing/checkout', { plan: p.code }) }, `${p.name}: up to ${p.max_users} users, ${(p.monthly_price_cents / 100).toFixed(2)} a month`)),
        b.has_customer ? h('button', { onclick: open('/billing/portal', {}) }, 'Manage payment and invoices') : null) : h('p', { class: 'when' }, 'Online billing is not set up on this server.'));
  })();
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Plan and billing')), body);
}

function ssoPanel() {
  const body = h('div', { class: 'panel-body' }, 'Loading');
  guard(async () => {
    const d = await api('GET', '/admin/sso');
    const c = d.config || {};
    const v = { issuer: c.issuer || '', client_id: c.client_id || '', client_secret: '', default_role_id: c.default_role_id || null, auto_provision: !!c.auto_provision, enabled: c.enabled !== false };
    body.replaceChildren(
      h('p', {}, 'Give your identity provider this redirect address:'), h('div', { class: 'secret' }, d.callback_url),
      h('p', {}, 'Your people sign in from:'), h('div', { class: 'secret' }, d.login_url), h('p', {}),
      h('div', { class: 'form-grid' },
        field({ name: 'issuer', label: 'Issuer address', kind: 'text' }, v, false), field({ name: 'client_id', label: 'Client ID', kind: 'text' }, v, false),
        field({ name: 'client_secret', label: c.issuer ? 'Client secret, blank to keep' : 'Client secret', kind: 'text', secret: true }, v, false),
        field({ name: 'default_role_id', label: 'Role for new people', kind: 'ref', target: 'roles' }, v, false),
        field({ name: 'auto_provision', label: 'Add new people automatically', kind: 'bool' }, v, false), field({ name: 'enabled', label: 'On', kind: 'bool' }, v, false),
        h('div', { class: 'field' }, h('label', {}, '\u00a0'), h('button', { onclick: guard(async () => { await api('PUT', '/admin/sso', v); setMsg('Single sign-on saved.', 'ok'); }) }, 'Save single sign-on'))));
  })();
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Single sign-on')), body);
}

function privacyPanel() {
  const results = h('div', {});
  const v = { q: '' };
  const draw = (rows) => results.replaceChildren(rows.length ? h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, ['Who', 'Email', 'What', 'Details kept until', ''].map((t) => h('th', {}, t)))), h('tbody', {}, rows.map((p) => h('tr', {},
    h('td', {}, p.name), h('td', {}, p.email || ''), h('td', {}, nice(p.kind)), h('td', {}, p.kept_until ? fmtDate(p.kept_until) : 'Can go now'),
    h('td', {}, h('div', { class: 'toolbar' },
      h('button', { class: 'mini', onclick: guard(async () => {
        const d = await api('GET', `/privacy/${p.kind}/${p.id}`);
        const a = h('a', { href: URL.createObjectURL(new Blob([JSON.stringify(d, null, 2)], { type: 'application/json' })), download: 'personal-data.json' });
        a.click();
      }) }, 'Download a copy'),
      h('button', { class: 'mini danger', disabled: !!p.kept_until || !can('admin.write'), onclick: guard(async () => {
        if (!confirm(`Erase ${p.name}? This can't be undone.`)) return;
        await api('POST', `/privacy/${p.kind}/${p.id}/erase`, { confirm: true });
        setMsg('Erased. Look through any notes or documents that name them in free text, which can\u2019t be found automatically.', 'ok');
        draw(rows.filter((x) => x !== p));
      }) }, 'Erase')))))))) : h('p', { class: 'when' }, 'Nobody found.'));
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Personal data requests')), h('div', { class: 'panel-body' },
    h('div', { class: 'form-grid' }, field({ name: 'q', label: 'Name or email address', kind: 'text' }, v, false), h('div', { class: 'field' }, h('label', {}, '\u00a0'), h('button', { onclick: guard(async () => { const d = await api('GET', '/privacy/search' + qs({ q: v.q })); draw(d.rows); }) }, 'Find'))),
    results));
}

const PROVIDERS = { microsoft: 'Microsoft 365', google: 'Google', smtp: 'Other, over SMTP' };

function emailAccountForm(a, callback) {
  const v = { name: a.name || '', provider: a.provider || 'microsoft', client_id: a.client_id || '', client_secret: '', directory: a.directory || 'organizations', address: a.address || '', smtp_host: a.smtp_host || '', smtp_port: a.smtp_port || 587, smtp_user: a.smtp_user || '', smtp_password: '' };
  const rest = h('div', { class: 'form-grid' });
  const draw = () => {
    const smtp = v.provider === 'smtp';
    rest.replaceChildren(...(smtp ? [
      field({ name: 'address', label: 'Mail comes from', kind: 'text' }, v, false), field({ name: 'smtp_host', label: 'Mail server', kind: 'text' }, v, false), field({ name: 'smtp_port', label: 'Port', kind: 'int' }, v, false),
      field({ name: 'smtp_user', label: 'User name, blank for the address', kind: 'text' }, v, false), field({ name: 'smtp_password', label: a.id ? 'Password, blank to keep' : 'Password', kind: 'text', secret: true }, v, false),
    ] : [
      field({ name: 'client_id', label: 'Client ID', kind: 'text' }, v, false), field({ name: 'client_secret', label: a.id ? 'Client secret, blank to keep' : 'Client secret', kind: 'text', secret: true }, v, false),
      ...(v.provider === 'microsoft' ? [field({ name: 'directory', label: 'Microsoft directory, or organizations', kind: 'text' }, v, false)] : []),
    ]));
  };
  draw();
  const kind = h('div', { class: 'field' }, h('label', {}, 'Mailbox is on'), h('select', { 'aria-label': 'Mailbox is on', onchange: (e) => { v.provider = e.target.value; draw(); } }, Object.entries(PROVIDERS).map(([k, l]) => h('option', { value: k, selected: k === v.provider }, l))));
  return [h('div', { class: 'form-grid' }, field({ name: 'name', label: 'Name, such as Invoices', kind: 'text' }, v, false), kind), rest,
    h('p', { class: 'when' }, callback ? `For Microsoft or Google, register an app and set its redirect address to ${callback}` : 'Microsoft and Google need PUBLIC_ORIGIN to be set on the server.'), v];
}

async function emailAccountsScreen() {
  const started = renderToken;
  const d = await api('GET', '/admin/email-accounts');
  if (started !== renderToken) return;
  const write = can('admin.write');
  const edit = (a) => guard(async () => {
    const parts = emailAccountForm(a, d.callback_url);
    const v = parts.pop();
    const ok = await dialog(a.id ? `Edit ${a.name}` : 'Add an email account', () => parts, 'Save', () => (a.id ? api('PUT', `/admin/email-accounts/${a.id}`, v) : api('POST', '/admin/email-accounts', v)));
    if (ok) { await render(); setMsg('Saved.', 'ok'); }
  });
  const test = (a) => guard(async () => {
    const v = { to: state.me.email };
    const ok = await dialog(`Send a test from ${a.name}`, () => [field({ name: 'to', label: 'Send to', kind: 'text' }, v, false)], 'Send test', () => api('POST', `/admin/email-accounts/${a.id}/test`, v));
    if (ok) setMsg('Test sent.', 'ok');
  });
  const state_of = (a) => (a.status === 'connected' ? (a.address ? `Sending from ${a.address}` : 'Connected') : a.status === 'needs_reconnecting' ? 'Needs connecting again' : 'Not connected yet');
  const accounts = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Accounts'), write ? h('button', { class: 'primary', onclick: edit({}) }, 'Add an account') : null),
    d.accounts.length ? h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, ['Name', 'On', 'Status', ''].map((t) => h('th', {}, t)))), h('tbody', {}, d.accounts.map((a) => h('tr', {},
      h('td', {}, a.name, a.is_default ? h('span', { class: 'muted' }, ' (default)') : null), h('td', {}, PROVIDERS[a.provider]), h('td', {}, state_of(a), a.last_error ? h('div', { class: 'msg error' }, a.last_error) : null),
      h('td', { class: 'n' }, write ? h('div', { class: 'toolbar user-tools' },
        a.provider !== 'smtp' ? h('button', { class: 'mini', 'aria-label': `Connect ${a.name}`, onclick: guard(async () => { const r = await api('POST', `/admin/email-accounts/${a.id}/connect`, {}); location.href = r.url; }) }, a.status === 'connected' ? 'Reconnect' : 'Connect') : null,
        a.status === 'connected' ? h('button', { class: 'mini', 'aria-label': `Send a test from ${a.name}`, onclick: test(a) }, 'Send test') : null,
        !a.is_default ? h('button', { class: 'mini', 'aria-label': `Make ${a.name} the default`, onclick: guard(async () => { await api('POST', `/admin/email-accounts/${a.id}/default`, {}); await render(); }) }, 'Make default') : null,
        h('button', { class: 'mini', 'aria-label': `Edit ${a.name}`, onclick: edit(a) }, 'Edit'),
        h('button', { class: 'mini danger', 'aria-label': `Remove ${a.name}`, onclick: guard(async () => { if (!confirm(`Remove ${a.name}? What it sends goes back to the default account.`)) return; await api('DELETE', `/admin/email-accounts/${a.id}`); await render(); }) }, 'Remove')) : null)))))) : h('div', { class: 'empty' }, d.server_mail ? 'None yet, so email goes from the server\u2019s own address.' : 'None yet. Add one to send email.'));
  const chosen = (task) => (d.routes.find((r) => r.task === task) || {}).mailbox_id || '';
  const fallback = d.accounts.find((a) => a.is_default);
  const routes = d.accounts.length ? h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'What sends from where')), h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, h('th', {}, 'Email'), h('th', {}, 'Sends from'))), h('tbody', {}, d.tasks.map((t) => h('tr', {}, h('td', {}, t.label), h('td', {}, h('select', { disabled: !write, 'aria-label': `${t.label} sends from`, onchange: guard(async (e) => { await api('PUT', '/admin/email-routes', { task: t.key, mailbox_id: e.target.value || null }); setMsg('Saved.', 'ok'); }) },
    h('option', { value: '' }, fallback ? `Default (${fallback.name})` : 'Default'), d.accounts.map((a) => h('option', { value: a.id, selected: chosen(t.key) === a.id }, a.name)))))))))) : null;
  shell([accounts, routes], { title: 'Email accounts' });
}

// Beside a template: everything it can use, a click to add it, and what it looks like with a real record.
function templateHelper(rec) {
  const box = h('div', { class: 'var-list' });
  const preview = h('div', {});
  const insert = (key) => {
    const text = `{{${key}}}`;
    const rich = document.querySelector('.rich-text[contenteditable="true"]');
    if (rich && rich.insertVariable) { rich.insertVariable(text); return; }
    const area = document.querySelector('textarea[aria-label="Message"]');
    if (!area) return;
    const at = area.selectionStart ?? area.value.length;
    area.setRangeText(text, at, area.selectionEnd ?? at, 'end');
    area.dispatchEvent(new Event('input', { bubbles: true }));
    area.focus();
  };
  const load = guard(async () => {
    if (!rec.resource) { box.replaceChildren(h('p', { class: 'when' }, 'Choose what this template is for to see what it can use.')); return; }
    const d = await api('GET', `/email-templates/variables/${rec.resource}`);
    const groups = [...new Set(d.variables.map((v) => v.group))];
    box.replaceChildren(...groups.map((g, i) => h('details', { class: 'var-group', open: i === 0 }, h('summary', {}, g), h('div', { class: 'var-buttons' }, d.variables.filter((v) => v.group === g).map((v) => h('button', { type: 'button', class: 'mini', title: `{{${v.key}}}`, 'aria-label': `Add ${v.key}`, onmousedown: (e) => { if (document.activeElement && document.activeElement.classList.contains('rich-text')) e.preventDefault(); }, onclick: () => insert(v.key) }, v.label))))));
  });
  load();
  const showPreview = rec.id ? h('button', { onclick: guard(async () => {
    const p = await api('GET', `/email-templates/${rec.id}/preview`);
    preview.replaceChildren(...(p.empty ? [h('p', { class: 'when' }, 'There\u2019s no record of this kind yet to try it on.')] : [h('p', {}, `To: ${p.to || 'nobody yet'}`), h('p', {}, h('strong', {}, p.subject)), mailPage(rec.id), state.dirty ? h('p', { class: 'when' }, 'This is the template as last saved. Save to see your changes.') : null]));
  }) }, 'Preview with the latest record') : null;
  return { panel: h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'What it can use')), h('div', { class: 'panel-body' }, h('p', { class: 'when' }, 'Click one to add it to the message where the cursor is. Saving checks every one, so a typing slip can\u2019t reach a customer.'), box, showPreview, preview)), refresh: load };
}

// The email as the reader gets it, styles, pictures and logo included, from a page that runs nothing and can't reach this one.
function mailPage(id) {
  const theme = document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light';
  return h('iframe', { class: 'mail-page', sandbox: '', title: 'The email as it will look', src: `/api/email-templates/${id}/preview.html?theme=${theme}&t=${Date.now()}` });
}

// What formatted wording may hold, the same as the server keeps: anything else is dropped, keeping its words.
const RICH_TAGS = new Set(['P', 'DIV', 'SPAN', 'BR', 'HR', 'STRONG', 'B', 'EM', 'I', 'U', 'S', 'H1', 'H2', 'H3', 'H4', 'UL', 'OL', 'LI', 'A', 'BLOCKQUOTE', 'TABLE', 'THEAD', 'TBODY', 'TFOOT', 'TR', 'TH', 'TD', 'IMG']);
const RICH_ATTRS = { A: ['href', 'title'], IMG: ['src', 'alt', 'width', 'height'], TABLE: ['width', 'align', 'cellpadding', 'cellspacing', 'border', 'role'], TD: ['colspan', 'rowspan', 'align', 'valign', 'width'], TH: ['colspan', 'rowspan', 'align', 'valign', 'width'], P: ['align'], DIV: ['align'] };
// Renames one attribute inside tags only, never in the words. Inline styles are held as data-style while on this page,
// which applies none, so the browser doesn't object to each one.
function renameAttr(html, from, to) {
  let out = '', inTag = false, quote = '';
  for (let i = 0; i < html.length; i++) {
    const c = html[i];
    if (!inTag) { if (c === '<') inTag = true; out += c; continue; }
    if (quote) { if (c === quote) quote = ''; out += c; continue; }
    if (c === '"' || c === "'") { quote = c; out += c; continue; }
    if (c === '>') { inTag = false; out += c; continue; }
    if (/\s/.test(c) && html.slice(i + 1, i + 2 + from.length).toLowerCase() === from + '=') { out += c + to + '='; i += from.length + 1; continue; }
    out += c;
  }
  return out;
}

function tidyHtml(html) {
  const doc = new DOMParser().parseFromString(`<body>${renameAttr(html, 'style', 'data-style')}</body>`, 'text/html');
  const copy = (from, to) => {
    for (const n of from.childNodes) {
      if (n.nodeType === 3) { to.append(n.textContent); continue; }
      if (n.nodeType !== 1 || ['SCRIPT', 'STYLE', 'TEMPLATE'].includes(n.tagName)) continue;
      if (!RICH_TAGS.has(n.tagName)) { copy(n, to); continue; }
      const el = document.createElement(n.tagName);
      // Styles are kept to be checked by the server, which allows only those that set how things look. While editing
      // they're held aside, as this page applies no inline styles, and go back when the wording is read out.
      for (const a of [...(RICH_ATTRS[n.tagName] || []), 'data-style']) {
        const v = n.getAttribute(a);
        if (v == null) continue;
        if ((a === 'href' && !/^(https?:|mailto:|\{\{)/i.test(v)) || (a === 'src' && !/^(https?:|\{\{)/i.test(v))) continue;
        el.setAttribute(a, v);
      }
      copy(n, el);
      to.append(el);
    }
  };
  const out = document.createDocumentFragment();
  copy(doc.body, out);
  return out;
}

// The editor's wording as it is saved, with styles back where they were.
function editorHtml(ed) {
  // Firefox keeps a space typed before bold or a link as a non-breaking one. Alone between words it is only a space;
  // runs of them, or one at the start of a line, are kept, as they hold space that would otherwise close up.
  return renameAttr(ed.innerHTML, 'data-style', 'style').replace(/([^\s;>])&nbsp;(?=[^\s&])/g, '$1 ');
}

function textToHtml(text) {
  const esc = (t) => t.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  return text.replace(/\r\n/g, '\n').split(/\n\s*\n/).map((p) => p.trim()).filter(Boolean).map((p) => `<p>${p.split('\n').map(esc).join('<br>')}</p>`).join('');
}

// The words of formatted wording, as the plain text email will have them.
function htmlToText(html) {
  const doc = new DOMParser().parseFromString(`<body>${html}</body>`, 'text/html');
  let out = '';
  const walk = (node, list) => {
    for (const n of node.childNodes) {
      if (n.nodeType === 3) { out += n.textContent.replace(/\s*\n\s*/g, ' '); continue; }
      if (n.nodeType !== 1) continue;
      const t = n.tagName;
      if (t === 'BR') { out += '\n'; continue; }
      if (t === 'HR') { out += '\n\n----\n\n'; continue; }
      if (t === 'IMG') { out += n.getAttribute('alt') || ''; continue; }
      if (t === 'UL' || t === 'OL') { walk(n, { n: t === 'OL' ? 0 : null }); out += '\n\n'; continue; }
      if (t === 'LI') out += '\n' + (list && list.n != null ? `${++list.n}. ` : '- ');
      walk(n, list);
      if (t === 'A') { const href = (n.getAttribute('href') || '').replace(/^mailto:/i, ''); if (href && href !== n.textContent.trim()) out += ` (${href})`; }
      if (['P', 'DIV', 'H1', 'H2', 'H3', 'H4', 'BLOCKQUOTE', 'TABLE'].includes(t)) out += '\n\n';
      if (t === 'TR') out += '\n';
      if (t === 'TD' || t === 'TH') out += '  ';
    }
  };
  walk(doc.body, null);
  return out.split('\n').map((l) => l.trim()).join('\n').replace(/\n{3,}/g, '\n\n').trim();
}

// Whether the person was last looking at a template's HTML, so saving doesn't take them back to the editor.
let richSource = false;

// HTML set out a line per block, to read and change by hand.
function prettyHtml(html) {
  return html.replace(/\n/g, '').replace(/(<\/(p|div|h[1-4]|li|blockquote|tr|thead|tbody|tfoot|table|ul|ol)>|<br>|<hr>)/g, '$1\n').replace(/(<(ul|ol|table|thead|tbody|tfoot|tr)( [^>]*)?>)/g, '$1\n').replace(/\n+/g, '\n').trim();
}

// Wording with formatting: a toolbar for the usual things an email needs, and nothing that could go wrong in a mail program.
// Pasted text comes in as words, so formatting from elsewhere can't sneak in unseen.
function richEditor(f, rec, disabled, set, opts) {
  const ed = h('div', { class: 'rich-text', id: opts.id, role: 'textbox', 'aria-multiline': 'true', 'aria-label': f.label, contenteditable: disabled ? 'false' : 'true' });
  ed.append(tidyHtml(rec[f.name] || ''));
  // Blank wording starts as a paragraph, so the first words typed are in one like the rest.
  if (!ed.firstChild) ed.append(h('p', {}, h('br', {})));
  let saved = null;
  const keep = () => { const sel = getSelection(); if (sel.rangeCount && ed.contains(sel.anchorNode)) saved = sel.getRangeAt(0).cloneRange(); };
  const back = () => {
    // Already typing here: the selection is left alone, so bold or italic waiting at the cursor still applies.
    if (document.activeElement === ed && ed.contains(getSelection().anchorNode)) return;
    ed.focus();
    const sel = getSelection();
    if (saved) { sel.removeAllRanges(); sel.addRange(saved); }
    else if (!ed.contains(sel.anchorNode)) { const r = document.createRange(); r.selectNodeContents(ed); r.collapse(false); sel.removeAllRanges(); sel.addRange(r); }
  };
  const changed = () => set(editorHtml(ed));
  // Browsers can leave a list inside a paragraph, which isn't allowed. It is lifted out, keeping the cursor where it was.
  const untangle = () => {
    const sel = getSelection();
    const [node, at] = [sel.anchorNode, sel.anchorOffset];
    const tangled = [...ed.querySelectorAll('p')].filter((x) => x.querySelector(':scope > ul, :scope > ol, :scope > p, :scope > h2, :scope > h3'));
    if (!tangled.length) return;
    for (const p of tangled) {
      p.replaceWith(...[...p.childNodes].map((c) => (c.nodeType === 1 && ['UL', 'OL', 'P', 'H2', 'H3'].includes(c.tagName)) || !c.textContent.trim() ? c : h('p', {}, c)));
    }
    if (node && ed.contains(node)) sel.collapse(node, at);
  };
  const run = (command, value) => { back(); document.execCommand('defaultParagraphSeparator', false, 'p'); document.execCommand(command, false, value); untangle(); keep(); changed(); show(); };
  const tool = (label, title, command, value) => h('button', { type: 'button', class: 'rt-btn', title, 'aria-label': title, 'aria-pressed': 'false', 'data-cmd': command, disabled, onmousedown: (e) => e.preventDefault(), onclick: () => run(command, value) }, label);
  const style = h('select', { class: 'rt-style', 'aria-label': 'Paragraph style', disabled, onchange: (e) => run('formatBlock', e.target.value) }, [['p', 'Paragraph'], ['h2', 'Heading'], ['h3', 'Subheading']].map(([v, t]) => h('option', { value: v }, t)));
  const addLink = () => {
    keep();
    const sel = getSelection();
    const a = sel.anchorNode && (sel.anchorNode.nodeType === 1 ? sel.anchorNode : sel.anchorNode.parentElement).closest('a');
    const v = { href: a && ed.contains(a) ? a.getAttribute('href') || '' : '' };
    dialog('Link', () => [h('div', { class: 'field' }, h('label', { for: 'rt-href' }, 'Web or email address, blank to take the link off'),
      h('input', { id: 'rt-href', type: 'text', value: v.href, placeholder: 'https://… or mailto:… or {{variable}}', oninput: (e) => { v.href = e.target.value.trim(); } }))], 'Done', async () => {
      if (v.href && !/^(https?:\/\/|mailto:|\{\{)/i.test(v.href)) throw new Error('Start it with https://, or mailto: for an email address, or use a {{variable}}.');
    }).then((ok) => {
      if (!ok) return;
      if (!v.href) { if (a) { back(); const r = document.createRange(); r.selectNodeContents(a); getSelection().removeAllRanges(); getSelection().addRange(r); saved = r; } run('unlink'); return; }
      back();
      if (getSelection().isCollapsed && !a) {
        const link = document.createElement('a'); link.setAttribute('href', v.href); link.textContent = v.href.replace(/^mailto:/i, '');
        run('insertHTML', link.outerHTML);
      } else if (a) { a.setAttribute('href', v.href); changed(); }
      else run('createLink', v.href);
    });
  };
  const bar = h('div', { class: 'rt-bar', role: 'toolbar', 'aria-label': 'Formatting' },
    style,
    tool(h('b', {}, 'B'), 'Bold', 'bold'), tool(h('i', {}, 'I'), 'Italic', 'italic'), tool(h('u', {}, 'U'), 'Underline', 'underline'),
    tool(icon('bullets'), 'Bulleted list', 'insertUnorderedList'), tool(icon('numbers'), 'Numbered list', 'insertOrderedList'),
    h('button', { type: 'button', class: 'rt-btn', title: 'Link', 'aria-label': 'Link', disabled, onmousedown: (e) => e.preventDefault(), onclick: addLink }, icon('link')),
    tool(icon('clear'), 'Clear formatting', 'removeFormat'));
  // The buttons show what the text at the cursor already has.
  const show = () => {
    if (!ed.isConnected) { document.removeEventListener('selectionchange', show); return; }
    if (!ed.contains(getSelection().anchorNode)) return;
    for (const b of bar.querySelectorAll('[data-cmd]')) { let on = false; try { on = document.queryCommandState(b.dataset.cmd); } catch { /* not every command has a state */ } b.setAttribute('aria-pressed', String(on)); b.classList.toggle('on', on); }
    const block = String(document.queryCommandValue('formatBlock') || 'p').toLowerCase();
    style.value = ['h2', 'h3'].includes(block) ? block : 'p';
  };
  document.addEventListener('selectionchange', show);
  ed.addEventListener('input', () => { if (ed.querySelector('p > ul, p > ol, p > p')) untangle(); changed(); });
  for (const e of ['keyup', 'mouseup', 'blur']) ed.addEventListener(e, keep);
  ed.addEventListener('paste', (e) => { e.preventDefault(); document.execCommand('insertText', false, e.clipboardData.getData('text/plain')); });
  ed.addEventListener('keydown', (e) => {
    if (!(e.ctrlKey || e.metaKey) || e.altKey) return;
    const k = e.key.toLowerCase();
    if (k === 'k') { e.preventDefault(); addLink(); }
  });
  // The HTML itself, to change what the bar can't: tables, pictures, colours and sizes. Whatever is written here is
  // checked when saved, and anything an email can't safely carry is taken out.
  const source = h('textarea', { class: 'rich-source', 'aria-label': `${f.label} as HTML`, spellcheck: 'false', hidden: true, disabled, oninput: (e) => { typed = true; set(e.target.value); } });
  // Only typing counts as a change: switching between the two views alone leaves the template as it was.
  let typed = false;
  const note = h('p', { class: 'when rich-note', hidden: true }, 'Headings, text styles, lists, links, tables and pictures from the web are kept, with styles that set colours, sizes, spacing and borders. Anything else, such as scripts, forms or stylesheets, is taken out when it is saved. Styles show in the preview, not in the editor.');
  const toggle = h('button', { type: 'button', class: 'rt-btn rt-html', title: 'Show the HTML', 'aria-label': 'HTML', 'aria-pressed': 'false', onmousedown: (e) => e.preventDefault(), onclick: () => showSource(source.hidden) }, 'HTML');
  const showSource = (on) => {
    richSource = on;
    if (on) { source.value = prettyHtml(editorHtml(ed)); typed = false; }
    else { ed.replaceChildren(tidyHtml(source.value)); if (!ed.firstChild) ed.append(h('p', {}, h('br', {}))); if (typed) changed(); }
    source.hidden = !on; note.hidden = !on; ed.hidden = on;
    toggle.setAttribute('aria-pressed', String(on)); toggle.classList.toggle('on', on); toggle.title = on ? 'Back to the editor' : 'Show the HTML';
    for (const c of bar.querySelectorAll('button, select')) if (c !== toggle) c.disabled = disabled || on;
    (on ? source : ed).focus();
  };
  bar.append(h('span', { class: 'rt-gap' }), toggle);
  ed.insertVariable = (text) => {
    if (!source.hidden) { const at = source.selectionStart ?? source.value.length; source.setRangeText(text, at, source.selectionEnd ?? at, 'end'); typed = true; set(source.value); source.focus(); return; }
    back(); document.execCommand('insertText', false, text); keep(); changed();
  };
  const wrap = h('div', { class: 'rich-wrap' + (disabled ? ' off' : '') }, disabled ? null : bar, ed, source, note);
  if (richSource && !disabled) queueMicrotask(() => showSource(true));
  return wrap;
}

function favouritesPanel() {
  const body = h('div', { class: 'panel-body' });
  const draw = () => {
    const list = state.meta.favourites || [];
    const move = (i, by) => guard(async () => { const n = [...list]; const [x] = n.splice(i, 1); n.splice(i + by, 0, x); await saveFavourites(n); await render(); });
    body.replaceChildren(list.length ? h('div', { class: 'table-wrap' }, h('table', {}, h('tbody', {}, list.map((f, i) => h('tr', {}, h('td', {}, h('a', { href: f.path }, f.label)), h('td', { class: 'n' }, h('div', { class: 'toolbar fav-tools' },
      h('button', { class: 'mini', disabled: i === 0, 'aria-label': `Move ${f.label} up`, onclick: move(i, -1) }, 'Up'), h('button', { class: 'mini', disabled: i === list.length - 1, 'aria-label': `Move ${f.label} down`, onclick: move(i, 1) }, 'Down'), h('button', { class: 'mini', 'aria-label': `Remove ${f.label}`, onclick: guard(async () => { await saveFavourites(list.filter((x) => x !== f)); await render(); }) }, 'Remove')))))))) : h('p', { class: 'when' }, 'Press the star beside a page\u2019s title to keep it at the top of your menu.'));
  };
  draw();
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Your favourites')), body);
}

const SIGN_IN_WORDS = { password: 'password', sso: 'single sign-on', ldap: 'directory' };

function ownPasswordScreen() {
  const v = {};
  authBox('Choose your own password', [
    h('p', { class: 'doc-note' }, 'Your administrator set this one for you. Choose your own to carry on.'),
    authField('The password you were given', 'password', v, 'current', { autocomplete: 'current-password' }),
    authField('New password, at least 10 characters', 'password', v, 'new', { autocomplete: 'new-password', minlength: 10 }),
  ], 'Save and carry on', async () => { await api('POST', '/auth/password', v); await loadSession(); await render(); },
  h('button', { class: 'link', type: 'button', onclick: guard(async () => { await signOut(); }) }, 'Sign out'));
}

async function importPeopleScreen() {
  const v = { csv: '', sign_in: 'link' };
  const result = h('div', {});
  const importBtn = h('button', { class: 'primary', disabled: true }, 'Import');
  const check = guard(async () => {
    const d = await api('POST', '/admin/users/import', v);
    const words = { add: 'Add', change_role: 'Change role', same: 'Nothing to do' };
    result.replaceChildren(h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, d.errors ? `${d.errors} lines need fixing` : `${d.rows.length} people look fine`)), h('div', { class: 'table-wrap' }, h('table', { class: 'import-check' },
      h('thead', {}, h('tr', {}, ['Line', 'Email', 'Name', 'Role', 'What happens'].map((t) => h('th', {}, t)))),
      h('tbody', {}, d.rows.map((r) => h('tr', { class: r.error ? 'bad-row' : '' }, h('td', {}, String(r.line)), h('td', {}, r.email || ''), h('td', {}, r.name || ''), h('td', {}, r.role || ''), h('td', {}, r.error || words[r.action]))))))));
    importBtn.disabled = d.errors > 0 || !d.rows.length;
  });
  importBtn.onclick = guard(async () => {
    const d = await api('POST', '/admin/users/import', { ...v, commit: true });
    const unsent = d.links.filter((l) => !l.emailed);
    result.replaceChildren(h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Imported')), h('div', { class: 'panel-body' }, h('p', {}, `${d.rows.filter((r) => r.action === 'add').length} added, ${d.rows.filter((r) => r.action === 'change_role').length} changed.`),
      unsent.length ? h('p', { class: 'doc-note' }, 'Email isn\'t set up, so pass these links on. Each works for 7 days:') : null,
      unsent.map((l) => h('div', { class: 'secret' }, `${l.email}: ${location.origin}${l.path}`)))));
    importBtn.disabled = true;
  });
  const fileBox = h('input', { type: 'file', accept: '.csv,text/csv', 'aria-label': 'File to import', onchange: guard(async (e) => { const f = e.target.files[0]; if (!f) return; v.csv = await f.text(); text.value = v.csv; await check(); }) });
  const text = h('textarea', { 'aria-label': 'People to import', rows: 8, placeholder: 'email,name,role,branches\npat@yourcompany.com,Pat Lee,Sales,NORTH;SOUTH', oninput: (e) => { v.csv = e.target.value; importBtn.disabled = true; } });
  shell([h('div', { class: 'panel' }, h('div', { class: 'panel-body' },
    h('p', { class: 'doc-note' }, 'One person a line, with a heading line first: email, name, role, and if you like, branches separated by semicolons. Everyone must be on a domain your company has proved it owns. Check first: nothing changes until you import, and one bad line stops the whole file.'),
    h('div', { class: 'form-grid' }, h('div', { class: 'field' }, h('label', {}, 'File'), fileBox),
      h('div', { class: 'field' }, h('label', { for: 'import-signin' }, 'How they sign in'), h('select', { id: 'import-signin', onchange: (e) => { v.sign_in = e.target.value; importBtn.disabled = true; } }, h('option', { value: 'link' }, 'Send each a link to choose a password'), h('option', { value: 'sso' }, 'Company single sign-on')))),
    h('div', { class: 'field wide' }, h('label', {}, 'Or paste it here'), text),
    h('div', { class: 'theme-tools' }, h('button', { onclick: check }, 'Check')))), result], { title: 'Import people', back: '#/users', actions: [importBtn] });
}

async function identityScreen() {
  const started = renderToken;
  const [dom, ldap, roles, scimState] = await Promise.all([api('GET', '/admin/domains'), api('GET', '/admin/ldap'), api('GET', '/r/roles?limit=200&sort=name'), api('GET', '/admin/scim')]);
  if (started !== renderToken) return;
  const write = can('admin.write') && !state.meta.read_only;
  const newDomain = { domain: '' };
  const domains = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Your email domains')), h('div', { class: 'panel-body' },
    h('p', { class: 'doc-note' }, 'Prove your company owns a domain and everyone on it can be managed: you set them up in advance, they are ready to sign in at once, and you can reset their passwords. Nobody on it can sign themselves up. People on any other address join as guests.'),
    dom.rows.map((x) => h('div', { class: 'domain-row' }, h('strong', {}, x.domain), statusTag(x.verified ? 'verified' : 'pending'), x.verified ? h('span', { class: 'doc-note' }, `${x.people} managed`) : null,
      write && !x.verified ? h('button', { class: 'mini', onclick: guard(async () => { await api('POST', `/admin/domains/${x.id}/verify`, {}); await render(); setMsg(`${x.domain} is proved.`, 'ok'); }) }, 'Check now') : null,
      write ? h('button', { class: 'mini danger', onclick: guard(async () => { if (!confirm(`Remove ${x.domain}?`)) return; await api('DELETE', `/admin/domains/${x.id}`); await render(); }) }, 'Remove') : null,
      !x.verified && !dom.operator_verifies ? h('div', { class: 'secret' }, `Add a TXT record for ${dom.record}.${x.domain} with the value keelson-verify=${x.token}`) : null)),
    write ? h('div', { class: 'form-grid' }, field({ name: 'domain', label: 'Domain, like yourcompany.com', kind: 'text' }, newDomain, false), h('div', { class: 'field' }, h('label', {}, '\u00a0'), h('button', { onclick: guard(async () => { await api('POST', '/admin/domains', newDomain); await render(); }) }, 'Add domain'))) : null));
  const sso = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Single sign-on')), h('div', { class: 'panel-body' }, h('p', { class: 'doc-note' }, 'Set up under Settings. Managed people added with "Company single sign-on" sign in through it, with the role you gave them already in place.'), h('a', { class: 'btn', href: '#/settings' }, 'Open Settings')));
  const c = ldap.config || {};
  const v = { url: c.url || '', bind_dn: c.bind_dn || '', bind_password: '', base_dn: c.base_dn || '', user_filter: c.user_filter || '(objectClass=person)', attr_email: c.attr_email || 'mail', attr_name: c.attr_name || 'cn', attr_group: c.attr_group || 'memberOf', default_role_id: c.default_role_id || '' };
  let maps = (ldap.maps || []).map((m) => ({ ...m }));
  const roleOptions = (sel, blank) => [...(blank ? [h('option', { value: '', selected: !sel }, blank)] : []), ...roles.rows.map((r) => h('option', { value: r.id, selected: sel === r.id }, r.name))];
  const mapBox = h('div', {});
  const drawMaps = () => mapBox.replaceChildren(...maps.map((m, i) => h('div', { class: 'map-row' },
    h('input', { type: 'text', 'aria-label': 'Directory group', placeholder: 'cn=sales,ou=groups,dc=yourcompany,dc=com', value: m.group_dn, oninput: (e) => { m.group_dn = e.target.value; } }),
    h('select', { 'aria-label': 'Gets this role', onchange: (e) => { m.role_id = e.target.value; } }, roleOptions(m.role_id)),
    h('button', { class: 'mini', type: 'button', onclick: () => { maps.splice(i, 1); drawMaps(); } }, 'Remove'))),
    h('button', { class: 'mini', type: 'button', onclick: () => { maps.push({ group_dn: '', role_id: roles.rows[0].id }); drawMaps(); } }, 'Add a group'));
  drawMaps();
  v.sync_hours = c.sync_hours || null;
  v.sync_switch_off = !!c.sync_switch_off;
  const preview = h('div', {});
  const box = (name, label, type = 'text', hint) => h('div', { class: 'field' }, h('label', { for: `ldap-${name}` }, label), h('input', { type, id: `ldap-${name}`, value: v[name], placeholder: hint || '', autocomplete: 'off', oninput: (e) => { v[name] = e.target.value; } }));
  const savePanel = guard(async () => { await api('PUT', '/admin/ldap', { ...v, default_role_id: v.default_role_id || null, maps }); });
  const check = guard(async () => {
    await api('PUT', '/admin/ldap', { ...v, default_role_id: v.default_role_id || null, maps });
    const d = await api('POST', '/admin/ldap/preview', {});
    const chosen = new Map(d.rows.filter((r) => r.action === 'add' || r.action === 'change_role').map((r) => [r.dn, r]));
    const off = new Set();
    const words = { add: 'Add', change_role: 'Change role', same: 'Up to date', skip: 'Can\'t bring in' };
    const go2 = h('button', { class: 'primary', onclick: guard(async () => {
      const people = [...chosen.values()].filter((r) => r.role_id).map((r) => ({ dn: r.dn, role_id: r.role_id }));
      if (people.length !== chosen.size) throw new Error('Choose a role for everyone you are bringing in, or untick them.');
      const r = await api('POST', '/admin/ldap/import', { people, switch_off: [...off] });
      await render();
      setMsg(`${r.added} added, ${r.updated} updated, ${r.switched_off} switched off.`, 'ok');
    }) }, 'Import these people');
    preview.replaceChildren(h('div', { class: 'table-wrap' }, h('table', { class: 'import-check' }, h('thead', {}, h('tr', {}, ['', 'Name', 'Email', 'Role', 'What happens'].map((t) => h('th', {}, t)))),
      h('tbody', {}, d.rows.map((r) => h('tr', { class: r.action === 'skip' ? 'quiet-row' : '' },
        h('td', {}, r.action === 'add' || r.action === 'change_role' ? h('input', { type: 'checkbox', checked: true, 'aria-label': `Bring in ${r.name}`, onchange: (e) => { if (e.target.checked) chosen.set(r.dn, r); else chosen.delete(r.dn); } }) : null),
        h('td', {}, r.name), h('td', {}, r.email),
        h('td', {}, r.action === 'skip' ? '' : h('select', { 'aria-label': `Role for ${r.name}`, onchange: (e) => { r.role_id = e.target.value || null; } }, roleOptions(r.role_id, 'Choose a role'))),
        h('td', {}, r.note || words[r.action])))))),
      d.gone.length ? h('div', { class: 'panel-body' }, h('h3', {}, 'No longer in the directory'), d.gone.map((g) => h('label', { class: 'role-level gone-row' }, h('input', { type: 'checkbox', 'aria-label': `Switch off ${g.name}`, onchange: (e) => { if (e.target.checked) off.add(g.user_id); else off.delete(g.user_id); } }), `Switch off ${g.name} (${g.email})`))) : null,
      h('div', { class: 'panel-body' }, go2));
  });
  const directory = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Directory (LDAP or Active Directory)')), h('div', { class: 'panel-body' },
    h('p', { class: 'doc-note' }, 'Bring people in from your directory with their roles decided by their groups. They sign in with their directory password, which stays there. Nothing changes until you have checked who would come across.'),
    h('div', { class: 'form-grid' }, box('url', 'Address', 'text', 'ldaps://directory.yourcompany.com'), box('bind_dn', 'Account to connect with'), box('bind_password', c.url ? 'Its password (saved, blank keeps it)' : 'Its password', 'password'), box('base_dn', 'Where to look for people', 'text', 'ou=people,dc=yourcompany,dc=com'), box('user_filter', 'Which entries are people'), box('attr_email', 'Field holding their email'), box('attr_name', 'Field holding their name'), box('attr_group', 'Field holding their groups'),
      h('div', { class: 'field' }, h('label', { for: 'ldap-default' }, 'Role for anyone not in a group below'), h('select', { id: 'ldap-default', onchange: (e) => { v.default_role_id = e.target.value; } }, roleOptions(v.default_role_id, 'No role: I\'ll choose')))),
    h('h3', { class: 'builder-head' }, 'Groups and the roles they give'), mapBox,
    h('h3', { class: 'builder-head' }, 'Keeping up by itself'),
    h('div', { class: 'form-grid' }, h('div', { class: 'field' }, h('label', { for: 'ldap-every' }, 'Bring the directory across'), h('select', { id: 'ldap-every', onchange: (e) => { v.sync_hours = e.target.value ? Number(e.target.value) : null; } },
      [['', 'Only when I ask'], ['1', 'Every hour'], ['6', 'Every 6 hours'], ['24', 'Once a day']].map(([o, t]) => h('option', { value: o, selected: String(v.sync_hours || '') === o }, t)))),
      h('div', { class: 'field check' }, h('input', { type: 'checkbox', id: 'ldap-off', checked: v.sync_switch_off, onchange: (e) => { v.sync_switch_off = e.target.checked; } }), h('label', { for: 'ldap-off' }, 'Switch off people who leave the directory'))),
    h('p', { class: 'doc-note' }, 'New people need a role from a group or the default above, or they wait for you. Groups keep roles up to date. If many people vanish at once, nobody is switched off and you are told, since that usually means a settings problem.'),
    c.last_sync_result ? h('p', { class: 'doc-note' }, `Last run ${fmtDateTime(c.last_sync_at)}: ${c.last_sync_result}`) : null,
    write ? h('div', { class: 'theme-tools ldap-actions' }, h('button', { onclick: guard(async () => { await savePanel(); setMsg('Saved.', 'ok'); }) }, 'Save'), h('button', { onclick: check }, 'Check who would come across')) : null,
    c.last_import_at ? h('p', { class: 'doc-note' }, `Last imported ${fmtDateTime(c.last_import_at)}.`) : null), preview);
  // An identity provider keeping people up to date by itself.
  const sv = { default_role_id: scimState.default_role_id || '' };
  let groupMaps = (scimState.maps || []).map((m) => ({ ...m }));
  const groupBox = h('div', {});
  const drawGroups = () => groupBox.replaceChildren(...groupMaps.map((m, i) => h('div', { class: 'map-row' },
    h('input', { type: 'text', 'aria-label': 'Group in your identity provider', placeholder: 'Finance team', value: m.group_name, oninput: (e) => { m.group_name = e.target.value; } }),
    h('select', { 'aria-label': 'Gets this role', onchange: (e) => { m.role_id = e.target.value; } }, roleOptions(m.role_id)),
    h('button', { class: 'mini', type: 'button', onclick: () => { groupMaps.splice(i, 1); drawGroups(); } }, 'Remove'))),
    h('button', { class: 'mini', type: 'button', onclick: () => { groupMaps.push({ group_name: '', role_id: roles.rows[0].id }); drawGroups(); } }, 'Add a group'));
  drawGroups();
  const tokenShown = h('div', { class: 'secret', hidden: true });
  const scim = h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Automatic updates (SCIM)')), h('div', { class: 'panel-body' },
    h('p', { class: 'doc-note' }, 'Connect your identity provider, such as Entra or Okta, and it adds, updates and removes people here by itself. They must be on a domain you have proved, and they sign in through single sign-on. Their role comes from their groups, or the usual role below, so they are ready when they arrive.'),
    scimState.sso_ready ? null : h('p', { class: 'doc-note scim-warn' }, 'Single sign-on isn\'t set up yet, so people added this way couldn\'t sign in. Set it up under Settings first.'),
    h('div', { class: 'field' }, h('label', {}, 'Address for your identity provider'), h('div', { class: 'secret' }, `${location.origin}${scimState.path}`)),
    h('div', { class: 'field' }, h('label', { for: 'scim-role' }, 'Usual role for new people'), h('select', { id: 'scim-role', onchange: (e) => { sv.default_role_id = e.target.value; } }, roleOptions(sv.default_role_id, 'Choose a role'))),
    h('h3', { class: 'builder-head' }, 'Groups and the roles they give'), groupBox,
    scimState.groups.length ? h('p', { class: 'doc-note' }, `Groups your identity provider has sent: ${scimState.groups.join(', ')}.`) : null,
    h('p', { class: 'doc-note' }, scimState.has_token ? `Token made ${fmtDateTime(scimState.created_at)}${scimState.last_used_at ? `, last used ${fmtDateTime(scimState.last_used_at)}` : ', not used yet'}.` : 'No token yet, so nothing can connect.'),
    tokenShown,
    write ? h('div', { class: 'theme-tools ldap-actions' },
      h('button', { onclick: guard(async () => { await api('PUT', '/admin/scim', { default_role_id: sv.default_role_id || null, maps: groupMaps }); setMsg('Saved.', 'ok'); }) }, 'Save'),
      h('button', { onclick: guard(async () => {
        if (scimState.has_token && !confirm('Make a new token? The old one stops working straight away.')) return;
        const r = await api('POST', '/admin/scim/token', {});
        tokenShown.textContent = `Copy this now. It won't be shown again: ${r.token}`;
        tokenShown.hidden = false;
      }) }, scimState.has_token ? 'Make a new token' : 'Make a token'),
      scimState.has_token ? h('button', { class: 'danger', onclick: guard(async () => { if (!confirm('Disconnect your identity provider? People already here stay.')) return; await api('DELETE', '/admin/scim/token'); await render(); }) }, 'Remove token') : null) : null));
  shell([domains, sso, scim, directory], { title: 'Sign-in and directory', actions: [] });
}

async function usersScreen() {
  const started = renderToken;
  const [d, domainList, branchList] = await Promise.all([api('GET', '/admin/users'), api('GET', '/admin/domains').catch(() => ({ rows: [] })), api('GET', '/r/branches?limit=200').catch(() => ({ rows: [] }))]);
  if (started !== renderToken) return;
  const verified = domainList.rows.filter((x) => x.verified).map((x) => x.domain);
  const branches = branchList.rows;
  const write = can('admin.write');
  const fresh = { name: '', email: '', role_id: null };
  const showLink = (path, emailed, what) => { const box = document.querySelector('.invite-link'); box.textContent = location.origin + path; box.hidden = false; setMsg(emailed ? `${what} emailed. The link below works too.` : `Email isn't set up, so nothing was sent. Send them the link below.`, 'ok'); };
  const link = h('div', { class: 'secret invite-link', hidden: true });
  const editDialog = (p) => guard(async () => {
    const v = { name: p.name, email: p.email, role_id: p.role_id, role_id__label: p.role };
    const ok = await dialog(`Edit ${p.name}`, () => [
      p.shared ? h('p', { class: 'when' }, 'This person is also in another company, so their name and email are theirs to change.') : null,
      p.shared ? null : field({ name: 'name', label: 'Name', kind: 'text' }, v, false),
      p.shared ? null : field({ name: 'email', label: 'Email', kind: 'text' }, v, false),
      field({ name: 'role_id', label: 'Role', kind: 'ref', target: 'roles' }, v, false),
    ], 'Save', () => api('PUT', `/admin/users/${p.id}`, p.shared ? { role_id: v.role_id } : v));
    if (ok) { await render(); setMsg('Saved.', 'ok'); }
  });
  const row = (p) => h('tr', {}, h('td', {}, p.name, p.you ? h('span', { class: 'muted' }, ' (you)') : null), h('td', {}, p.email), h('td', {}, p.customer ? 'Customer' : p.managed ? `Managed, ${SIGN_IN_WORDS[p.signs_in_with]}` : p.you ? 'Own account' : 'Guest'), h('td', {}, p.customer ? `Customer: ${p.customer}` : p.role), h('td', {}, statusTag(p.active ? 'active' : 'switched_off')), h('td', {}, p.two_factor ? 'On' : 'Off'), h('td', {}, p.last_seen ? fmtDate(p.last_seen) : 'Never'),
    write ? h('td', { class: 'n' }, h('div', { class: 'toolbar user-tools' },
      h('button', { class: 'mini', 'aria-label': `Edit ${p.name}`, onclick: editDialog(p) }, 'Edit'),
      p.you ? null : h('button', { class: 'mini', 'aria-label': p.active ? `Switch off ${p.name}` : `Switch on ${p.name}`, onclick: guard(async () => { await api('PUT', `/admin/users/${p.id}`, { active: !p.active }); await render(); }) }, p.active ? 'Switch off' : 'Switch on'),
      p.managed && p.signs_in_with === 'password' && !p.you && !p.shared ? h('button', { class: 'mini', 'aria-label': `Set password for ${p.name}`, onclick: guard(async () => {
        const v = { password: '' };
        const ok = await dialog(`Set a password for ${p.name}`, () => [h('p', { class: 'when' }, 'They are signed out, and choose their own at next sign-in.'), field({ name: 'password', label: 'New password', kind: 'text' }, v, false)], 'Set password', () => api('POST', `/admin/users/${p.id}/set-password`, v));
        if (ok) setMsg(`Password set. Tell ${p.name} what it is.`, 'ok');
      }) }, 'Set password') : null,
      p.shared || p.signs_in_with !== 'password' ? null : h('button', { class: 'mini', 'aria-label': `Reset password for ${p.name}`, onclick: guard(async () => { const r = await api('POST', `/admin/users/${p.id}/reset-password`, {}); showLink(r.path, r.emailed, 'Reset link'); }) }, 'Reset password'),
      !p.shared && p.two_factor ? h('button', { class: 'mini', 'aria-label': `Reset two-factor for ${p.name}`, onclick: guard(async () => { if (!confirm(`Turn off two-factor sign-in for ${p.name}? They sign in with just a password until they set it up again.`)) return; await api('POST', `/admin/users/${p.id}/reset-two-factor`, {}); await render(); setMsg('Two-factor turned off.', 'ok'); }) }, 'Reset two-factor') : null,
      p.you ? null : h('button', { class: 'mini danger', 'aria-label': `Delete ${p.name}`, onclick: guard(async () => { if (!confirm(`Delete ${p.name}? ${p.shared ? 'They leave this company, and keep their account for the others.' : 'Their account goes. What they did stays on record.'}`)) return; await api('DELETE', `/admin/users/${p.id}`); await render(); setMsg('Deleted.', 'ok'); }) }, 'Delete'))) : null);
  // Whether someone is managed or a guest follows from their address. Either way, their access is decided here, first.
  const kindNote = h('p', { class: 'person-kind' });
  const signIn = h('select', { id: 'person-signin', onchange: (e) => { fresh.sign_in = e.target.value; drawKind(); } },
    [['link', 'Send them a link to choose a password'], ['password', 'I\'ll set a password now'], ['sso', 'Company single sign-on']].map(([v, t]) => h('option', { value: v }, t)));
  const signInField = h('div', { class: 'field' }, h('label', { for: 'person-signin' }, 'How they sign in'), signIn);
  const passwordBox = h('input', { type: 'text', id: 'person-password', autocomplete: 'off', oninput: (e) => { fresh.password = e.target.value; } });
  const passwordField = h('div', { class: 'field' }, h('label', { for: 'person-password' }, 'Password, which they change at first sign-in'), passwordBox);
  const addBtn = h('button', { class: 'primary' });
  fresh.sign_in = 'link';
  fresh.branch_ids = [];
  const isManaged = () => {
    const domain = (fresh.email || '').trim().toLowerCase().split('@')[1];
    return !!domain && verified.includes(domain);
  };
  const drawKind = () => {
    const managed = isManaged();
    kindNote.textContent = managed
      ? 'Managed: on your company\'s domain. They are ready to sign in as soon as you add them, and you can reset their password.'
      : (fresh.email || '').includes('@')
        ? 'Guest: on an address of their own. They get an invitation, their access is ready when they accept, and they keep their own password.'
        : verified.length ? `Addresses on ${verified.join(', ')} are managed. Anyone else joins as a guest.` : 'Everyone joins as a guest until your company proves it owns a domain, under Sign-in and directory.';
    signInField.classList.toggle('unused', !managed);
    passwordField.classList.toggle('unused', !(managed && fresh.sign_in === 'password'));
    addBtn.textContent = managed ? 'Add person' : 'Send invitation';
  };
  addBtn.onclick = guard(async () => {
    if (isManaged()) {
      const r = await api('POST', '/admin/users/managed', fresh);
      await render();
      if (r.path) showLink(r.path, r.emailed, 'Welcome link');
      else setMsg(`${fresh.name} is added and can sign in now.`, 'ok');
    } else {
      const r = await api('POST', '/admin/invites', fresh);
      await render();
      showLink(r.path, r.emailed, 'Invitation');
    }
  });
  const emailField = field({ name: 'email', label: 'Email', kind: 'text' }, fresh, false, () => drawKind());
  const branchPicks = branches.length ? h('div', { class: 'field wide' }, h('label', {}, 'Limited to these branches (none means all)'), h('div', { class: 'branch-picks' }, branches.map((b) => h('label', { class: 'role-level' },
    h('input', { type: 'checkbox', onchange: (e) => { fresh.branch_ids = e.target.checked ? [...fresh.branch_ids, b.id] : fresh.branch_ids.filter((x) => x !== b.id); } }), b.name)))) : null;
  const add = write ? h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Add someone'),
    h('div', { class: 'theme-tools' }, h('a', { class: 'btn mini', href: '#/users/import' }, 'Import from a file'), h('a', { class: 'btn mini', href: '#/identity' }, 'Sign-in and directory'))),
    h('div', { class: 'panel-body' }, h('div', { class: 'form-grid' },
      field({ name: 'name', label: 'Name', kind: 'text' }, fresh, false), emailField, field({ name: 'role_id', label: 'Role', kind: 'ref', target: 'roles', required: true }, fresh, false),
      signInField, passwordField, branchPicks,
      h('div', { class: 'field' }, h('label', {}, ' '), addBtn)),
      kindNote, link)) : null;
  drawKind();
  const waiting = d.invites.length ? h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Waiting to accept')), h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, ['Email', 'Name', 'Role', 'Link runs out', ''].map((t) => h('th', {}, t)))), h('tbody', {}, d.invites.map((i) => h('tr', {}, h('td', {}, i.email), h('td', {}, i.name || ''), h('td', {}, i.customer ? `Customer: ${i.customer}` : i.role), h('td', {}, fmtDate(i.expires_at)), h('td', { class: 'n' }, write ? h('button', { class: 'mini', 'aria-label': `Cancel the invitation to ${i.email}`, onclick: guard(async () => { await api('DELETE', `/admin/invites/${i.id}`); await render(); }) }, 'Cancel') : null))))))) : null;
  const heads = ['Name', 'Email', 'Type', 'Role', 'Status', 'Two-factor', 'Last seen', ...(write ? [''] : [])];
  shell([add, waiting, h('div', { class: 'panel' }, h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, heads.map((t) => h('th', {}, t)))), h('tbody', {}, d.people.map(row)))))], { title: 'Users' });
}

function hmrcPanel() {
  const body = h('div', { class: 'panel-body' }, 'Loading');
  guard(async () => {
    const d = await api('GET', '/hmrc');
    const v = { vrn: d.vrn || '' };
    if (!d.enabled) { body.replaceChildren(h('p', { class: 'when' }, 'Filing with HMRC is not set up on this server. Returns can still be worked out and exported.')); return; }
    body.replaceChildren(h('div', { class: 'form-grid' }, field({ name: 'vrn', label: 'VAT registration number', kind: 'text' }, v, false),
      h('div', { class: 'field' }, h('label', {}, '\u00a0'), h('button', { onclick: guard(async () => { await api('POST', '/hmrc/settings', v); setMsg('VAT number saved.', 'ok'); }) }, 'Save VAT number')),
      h('div', { class: 'field' }, h('label', {}, d.connected ? 'Connected to HMRC' : 'Not connected'), h('button', { onclick: guard(async () => { const r = await api('POST', '/hmrc/connect', {}); location.href = r.url; }) }, d.connected ? 'Reconnect to HMRC' : 'Connect to HMRC'))),
      incomeTaxPart(d));
  })();
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Tax filing')), body);
}

// A sole trader's quarterly Income Tax updates: whose they are, which of HMRC's businesses this is, and what is due.
function incomeTaxPart(d) {
  const v = { nino: d.nino || '', business_id: d.itsa_business_id || '' };
  const due = h('div', { class: 'itsa-due' });
  const pick = h('div', { class: 'itsa-pick' });
  const save = async () => { await api('POST', '/hmrc/itsa/settings', v); setMsg('Income Tax details saved.', 'ok'); };
  const findBusiness = guard(async () => {
    await save();
    const r = await api('GET', '/hmrc/itsa/businesses');
    if (!r.businesses.length) { pick.replaceChildren(h('p', { class: 'when' }, 'HMRC holds no sole-trader business for this National Insurance number.')); return; }
    pick.replaceChildren(...r.businesses.map((b) => h('button', { class: v.business_id === b.business_id ? 'primary' : '', onclick: guard(async () => {
      v.business_id = b.business_id; await save(); idBox.value = b.business_id; pick.replaceChildren();
    }) }, `${b.name} (${b.business_id})`)));
  });
  const showDue = guard(async () => {
    const r = await api('GET', '/hmrc/itsa/obligations');
    due.replaceChildren(r.obligations.length ? h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, h('tr', {}, ['From', 'To', 'Due', 'Status'].map((t) => h('th', {}, t)))),
      h('tbody', {}, r.obligations.map((o) => h('tr', {}, h('td', {}, fmtDate(o.from)), h('td', {}, fmtDate(o.to)), h('td', {}, fmtDate(o.due)), h('td', {}, nice(o.status)))))))
      : h('p', { class: 'when' }, 'HMRC expects no updates for these dates.'));
  });
  const ninoField = field({ name: 'nino', label: 'Owner\'s National Insurance number', kind: 'text' }, v, false);
  const idField = field({ name: 'business_id', label: 'HMRC business ID', kind: 'text' }, v, false);
  const idBox = idField.querySelector('input');
  return h('div', { class: 'itsa' },
    h('h3', {}, 'Income Tax, for a sole trader'),
    h('p', { class: 'when' }, 'Quarterly updates are sent from Income Tax updates. Reconnect to HMRC if it was connected before these were added.'),
    h('div', { class: 'form-grid' }, ninoField, idField),
    h('div', { class: 'button-row' },
      h('button', { onclick: guard(save) }, 'Save'),
      h('button', { onclick: findBusiness, disabled: !d.connected }, 'Find my business'),
      h('button', { onclick: showDue, disabled: !d.connected || !v.business_id }, 'Updates due')),
    pick, due);
}

function payrollPanel() {
  const body = h('div', { class: 'panel-body' }, 'Loading');
  guard(async () => {
    const v = await api('GET', '/payroll/settings');
    v.paye_reference ??= ''; v.accounts_office_ref ??= ''; v.rti_sender_id ??= ''; v.corporation_tax_ref ??= ''; v.rti_password = '';
    const eps = { date: today() };
    body.replaceChildren(h('div', { class: 'form-grid' },
      field({ name: 'paye_reference', label: 'Employer PAYE reference, like 123/AB456', kind: 'text' }, v, false),
      field({ name: 'rti_sender_id', label: 'PAYE online user ID', kind: 'text' }, v, false),
      field({ name: 'rti_password', label: v.rti_password_set ? 'PAYE online password (saved, blank keeps it)' : 'PAYE online password', kind: 'text', secret: true }, v, false),
      field({ name: 'accounts_office_ref', label: 'Accounts Office reference', kind: 'text' }, v, false),
      field({ name: 'small_employer', label: 'Small employer (reclaims 109%)', kind: 'bool' }, v, false),
      field({ name: 'employment_allowance', label: 'Claims Employment Allowance', kind: 'bool' }, v, false),
      field({ name: 'levy_payer', label: 'Pays Apprenticeship Levy (pay bill over 3 million)', kind: 'bool' }, v, false),
      field({ name: 'levy_allowance', label: 'Levy allowance, shared with connected companies', kind: 'money' }, v, false),
      field({ name: 'cis_against_paye', label: 'A limited company setting CIS tax held back by customers against PAYE', kind: 'bool' }, v, false),
      field({ name: 'corporation_tax_ref', label: 'Corporation Tax reference, needed to set CIS against PAYE', kind: 'text' }, v, false),
      h('div', { class: 'field' }, h('label', {}, '\u00a0'), h('button', { onclick: guard(async () => { await api('PUT', '/payroll/settings', v); setMsg('Payroll settings saved.', 'ok'); }) }, 'Save payroll settings')),
      field({ name: 'date', label: 'Employer Payment Summary for the tax month of', kind: 'date' }, eps, false),
      h('div', { class: 'field' }, h('label', {}, '\u00a0'), h('button', { onclick: guard(() => download('/payroll/eps.xml' + qs(eps))) }, 'Download EPS file'))),
      h('p', { class: 'when' }, 'Files are checked against HMRC\u2019s 2026 to 2027 schemas. Send them from each pay run, or from HMRC submissions.'));
  })();
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Payroll')), body);
}

function brandingPanel() {
  const body = h('div', { class: 'panel-body' }, 'Loading');
  guard(async () => {
    const v = await api('GET', '/admin/branding');
    const logo = h('input', { type: 'file', accept: 'image/jpeg', hidden: true, onchange: guard(async (e) => {
      const f = e.target.files[0]; if (!f) return;
      await api('PUT', '/admin/branding/logo', undefined, f);
      setMsg('Logo saved.', 'ok');
    }) });
    body.replaceChildren(h('div', { class: 'form-grid' },
      field({ name: 'address', label: 'Address', kind: 'longtext' }, v, false),
      field({ name: 'phone', label: 'Phone', kind: 'text' }, v, false),
      field({ name: 'email', label: 'Email', kind: 'text' }, v, false),
      field({ name: 'tax_number', label: 'VAT or tax number', kind: 'text' }, v, false),
      field({ name: 'bank_details', label: 'How customers pay you', kind: 'longtext' }, v, false),
      field({ name: 'footer', label: 'Footer, such as company registration', kind: 'text' }, v, false),
      h('div', { class: 'field' }, h('label', {}, '\u00a0'), h('div', { class: 'foot-row' }, logo, h('button', { onclick: () => logo.click() }, 'Upload JPEG logo'), h('button', { onclick: guard(async () => { await api('PUT', '/admin/branding', v); setMsg('Document details saved.', 'ok'); }) }, 'Save')))));
  })();
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Your documents')), body);
}

function onlinePaymentsPanel() {
  const body = h('div', { class: 'panel-body' }, 'Loading');
  guard(async () => {
    const d = await api('GET', '/admin/online-payments');
    const c = d.config || {};
    const v = { stripe_secret_key: '', webhook_secret: '', bank_account_id: c.bank_account_id || null, enabled: c.enabled !== false };
    body.replaceChildren(h('p', {}, 'Let customers pay invoices by card with your own Stripe account. Add this webhook in Stripe for checkout.session.completed:'), h('div', { class: 'secret' }, d.webhook_url), h('p', {}),
      h('div', { class: 'form-grid' },
        field({ name: 'stripe_secret_key', label: d.config ? 'Stripe secret key, blank to keep' : 'Stripe secret key', kind: 'text', secret: true }, v, false),
        field({ name: 'webhook_secret', label: d.config ? 'Webhook secret, blank to keep' : 'Webhook secret', kind: 'text', secret: true }, v, false),
        field({ name: 'bank_account_id', label: 'Payments go to', kind: 'ref', target: 'bank_accounts' }, v, false),
        field({ name: 'enabled', label: 'On', kind: 'bool' }, v, false),
        h('div', { class: 'field' }, h('label', {}, '\u00a0'), h('button', { onclick: guard(async () => { await api('PUT', '/admin/online-payments', v); setMsg('Card payments saved.', 'ok'); }) }, 'Save card payments'))));
  })();
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Card payments on invoices')), body);
}

function portalInvitePanel() {
  const v = { customer_id: null, email: '' };
  const link = h('div', { class: 'secret', hidden: true });
  return h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Invite a customer to the portal')), h('div', { class: 'panel-body' }, h('div', { class: 'form-grid' },
    field({ name: 'customer_id', label: 'Customer', kind: 'ref', target: 'customers' }, v, false), field({ name: 'email', label: 'Their email', kind: 'text' }, v, false),
    h('div', { class: 'field' }, h('label', {}, '\u00a0'), h('button', { onclick: guard(async () => {
      const d = await api('POST', '/admin/portal-invite', v);
      link.textContent = location.origin + d.path; link.hidden = false;
      setMsg(d.emailed ? 'Invitation emailed.' : 'Invitation created. Send them this link.', 'ok');
    }) }, 'Create invitation link'))), h('p', {}, link)));
}

function settingsScreen() {
  const t = state.me.tenant;
  const usualTax = { default_tax_code_id: (state.meta && state.meta.default_tax_code) || null };
  const panels = [];
  const pw = { current: '', new: '' };
  panels.push(h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Your account')), h('div', { class: 'panel-body' },
    // A form with its own username field, so a browser's password manager fills that, never the menu's search box.
    h('form', { class: 'form-grid', autocomplete: 'on', onsubmit: (e) => e.preventDefault() },
      h('input', { type: 'text', name: 'username', autocomplete: 'username', value: state.me.email, readonly: true, hidden: true, tabindex: '-1', 'aria-hidden': 'true' }),
      h('div', { class: 'field' }, h('label', {}, 'Appearance'), themeControl()),
      h('div', { class: 'field' }, h('label', {}, 'Menu'), menuControl()),
      h('div', { class: 'field' }, h('label', {}, 'Animations'), motionControl()),
      h('div', { class: 'field' }, h('label', {}, 'Email'), h('div', { class: 'value' }, state.me.email)),
      field({ name: 'current', label: 'Current password', kind: 'text' }, pw, false),
      field({ name: 'new', label: 'New password', kind: 'text' }, pw, false),
      h('div', { class: 'field' }, h('label', {}, ' '), h('button', { type: 'button', onclick: guard(async () => { await api('POST', '/auth/password', pw); setMsg('Password changed. Other devices are signed out.', 'ok'); }) }, 'Change password')))
  )));
  panels[0].querySelectorAll('input[aria-label$="password"]').forEach((i) => { i.type = 'password'; i.autocomplete = i.getAttribute('aria-label') === 'Current password' ? 'current-password' : 'new-password'; });
  if (!state.me.sso) panels.push(twoFactorPanel(), signInsPanel());
  if (t) {
    panels.push(h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Company')), h('div', { class: 'panel-body' }, h('div', { class: 'form-grid' },
      h('div', { class: 'field' }, h('label', {}, 'Name'), h('div', { class: 'value' }, t.name)),
      h('div', { class: 'field' }, h('label', {}, 'Base currency'), h('div', { class: 'value' }, t.base_currency)),
      state.me.self_hosted ? null : h('div', { class: 'field' }, h('label', {}, 'Plan'), h('div', { class: 'value' }, nice(t.plan))),
      !state.me.self_hosted && t.plan === 'trial' && t.trial_ends_at ? h('div', { class: 'field' }, h('label', {}, 'Trial ends'), h('div', { class: 'value' }, fmtDate(t.trial_ends_at))) : null,
      h('div', { class: 'field' }, h('label', {}, 'Your role'), h('div', { class: 'value' }, t.role)),
      can('admin.write') ? h('div', { class: 'field' }, h('label', {}, 'Financial year starts in'), h('select', { 'aria-label': 'Financial year starts in', onchange: guard(async (e) => { await api('POST', '/admin/company', { year_start_month: Number(e.target.value) }); await loadSession(); setMsg('Saved.', 'ok'); }) },
        ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'].map((name, i) => h('option', { value: i + 1, selected: (state.meta.year_start_month || 1) === i + 1 }, name)))) : null,
      can('admin.write') ? h('div', { class: 'field' }, h('label', {}, 'VAT scheme'), h('select', { 'aria-label': 'VAT scheme', onchange: guard(async (e) => { await api('POST', '/admin/company', { vat_scheme: e.target.value }); await loadSession(); setMsg('Saved. Documents released from now on follow this.', 'ok'); }) },
        [['invoice', 'VAT when invoiced'], ['cash', 'Cash accounting, VAT when paid']].map(([k, label]) => h('option', { value: k, selected: state.meta.vat_scheme === k }, label)))) : null,
      can('admin.write') ? h('div', { class: 'field' }, h('label', {}, 'Leave year starts in'), h('select', { 'aria-label': 'Leave year starts in', onchange: guard(async (e) => { await api('POST', '/admin/company', { holiday_year_month: Number(e.target.value) }); await loadSession(); setMsg('Saved.'); }) },
        ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'].map((name, i) => h('option', { value: i + 1, selected: state.meta.holiday_year_month === i + 1 }, name)))) : null,
      can('admin.write') ? h('div', { class: 'field' }, h('label', {}, 'Working days'), h('div', { class: 'checks' }, ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'].map((name, i) => h('label', { class: 'check-inline' }, h('input', { type: 'checkbox', 'aria-label': name, checked: (state.meta.working_days || []).includes(i + 1), onchange: guard(async (e) => {
        const days = new Set(state.meta.working_days || []);
        if (e.target.checked) days.add(i + 1); else days.delete(i + 1);
        const list = [...days].sort();
        try { await api('POST', '/admin/company', { working_days: list }); await loadSession(); setMsg('Saved.'); } catch (err) { e.target.checked = !e.target.checked; throw err; }
      }) }), ' ' + name)))) : null,
      can('admin.write') ? h('div', { class: 'field' }, h('label', {}, 'Keep financial records for this many years'), h('input', { type: 'number', min: 1, max: 50, 'aria-label': 'Keep financial records for this many years', value: state.meta.retention_years, onchange: guard(async (e) => { await api('POST', '/admin/company', { retention_years: Number(e.target.value) }); await loadSession(); setMsg('Saved.', 'ok'); }) })) : null,
      can('admin.write') ? h('div', { class: 'field check' }, h('input', { type: 'checkbox', id: 'balbranch', checked: !!state.meta.balance_branches, onchange: guard(async (e) => { await api('POST', '/admin/company', { balance_branches: e.target.checked }); await loadSession(); setMsg('Saved.', 'ok'); }) }), h('label', { for: 'balbranch' }, 'Keep each branch\u2019s books level')) : null,
      can('admin.write') ? h('div', { class: 'field check' }, h('input', { type: 'checkbox', id: 'portalauto', checked: !!state.meta.portal_auto_confirm, onchange: guard(async (e) => { await api('POST', '/admin/company', { portal_auto_confirm: e.target.checked }); await loadSession(); setMsg('Saved.', 'ok'); }) }), h('label', { for: 'portalauto' }, 'Confirm customers\u2019 online orders automatically')) : null,
      can('admin.write') ? h('div', { class: 'field check' }, h('input', { type: 'checkbox', id: 'tsapprove', checked: !!state.meta.timesheet_approval, onchange: guard(async (e) => { await api('POST', '/admin/company', { timesheet_approval: e.target.checked }); await loadSession(); setMsg('Saved.'); }) }), h('label', { for: 'tsapprove' }, 'Time has to be approved before it counts')) : null,
      can('admin.write') ? field({ name: 'default_tax_code_id', label: 'Usual tax for new items, customers and vendors', kind: 'ref', target: 'tax_codes' }, usualTax, false, guard(async () => { if (usualTax.default_tax_code_id) { await api('POST', '/admin/company', { default_tax_code_id: usualTax.default_tax_code_id }); await loadSession(); setMsg('Saved.', 'ok'); } })) : null,
      can('admin.write') ? h('div', { class: 'field check' }, h('input', { type: 'checkbox', id: 'req2fa', checked: !!t.require_2fa, onchange: guard(async (e) => {
        try { await api('POST', '/admin/company', { require_2fa: e.target.checked }); await loadSession(); setMsg('Saved.', 'ok'); } catch (err) { e.target.checked = !e.target.checked; throw err; }
      }) }), h('label', { for: 'req2fa' }, 'Require two-factor sign-in for everyone')) : null))));
  }
  if (t && can('admin.write') && state.me.companies.length > 1) {
    const own = { ownership_percent: t.ownership_percent == null ? '100' : String(t.ownership_percent) };
    panels.push(h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'In group accounts')), h('div', { class: 'panel-body form-grid' },
      field({ name: 'ownership_percent', label: 'Share of this company the group owns, %', kind: 'decimal' }, own, false),
      h('div', { class: 'field' }, h('label', {}, ' '), h('button', { onclick: guard(async () => { await api('POST', '/admin/company', { ownership_percent: own.ownership_percent }); await loadSession(); setMsg('Saved.', 'ok'); }) }, 'Save share')))));
  }
  if (t && can('admin.write')) {
    const hidden = new Set(state.meta.hidden_modules || []);
    let areaQueue = Promise.resolve();
    let areaSaves = 0;
    const box = h('div', { class: 'col-picks' }, state.meta.modules.filter((mod) => mod.key !== 'admin').map((mod) => {
      const id = `area-${mod.key}`;
      return h('div', { class: 'col-pick' }, h('span', { class: 'col-name' }, h('input', { type: 'checkbox', id, checked: !hidden.has(mod.key), onchange: guard(async (e) => {
        if (e.target.checked) hidden.delete(mod.key); else hidden.add(mod.key);
        // Quick ticks are saved in the order they were made, and the page redraws once, after the last.
        areaSaves += 1;
        areaQueue = areaQueue.then(() => api('POST', '/admin/company', { hidden_modules: [...hidden] }));
        try { await areaQueue; } finally { areaSaves -= 1; }
        if (areaSaves === 0) { await loadSession(); render(); }
      }) }), h('label', { for: id }, mod.title)));
    }));
    const layout = h('select', { id: 'company-menu', onchange: guard(async (e) => { await api('POST', '/admin/company', { menu_style: e.target.value }); await loadSession(); await render(); setMsg('Saved.', 'ok'); }) },
      [['choice', 'Each person chooses'], ...MENU_STYLES.map(([v, t]) => [v, `${t}, for everyone`])].map(([v, t]) => h('option', { value: v, selected: v === companyMenu() }, t)));
    panels.push(h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Areas in the menu')), h('div', { class: 'panel-body' },
      h('div', { class: 'form-grid' }, h('div', { class: 'field' }, h('label', { for: 'company-menu' }, 'Menu layout'), layout)),
      h('p', { class: 'muted' }, 'Untick what this company does not use. This only tidies the menus for everyone here. Nothing is deleted, rights do not change, and any screen another area needs stays available.'), box)));
  }
  const newCo = { company: '', base_currency: 'GBP' };
  if (state.me.can_create_company) panels.push(h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Add another company')), h('div', { class: 'panel-body' }, h('div', { class: 'form-grid' },
    field({ name: 'company', label: 'Company name', kind: 'text' }, newCo, false),
    field({ name: 'base_currency', label: 'Base currency', kind: 'ref', target: 'currencies' }, { ...newCo, base_currency__label: 'GBP' }, false, (f, v) => { newCo.base_currency = v; }),
    h('div', { class: 'field' }, h('label', {}, ' '), h('button', { onclick: guard(async () => { if (!newCo.company.trim()) { setMsg('Give the new company a name.', 'error'); return; } const to = { name: newCo.company.trim(), kind: 'production' }; await tideWash(to, () => api('POST', '/auth/company', newCo), () => arriveIn(to)); }) }, 'Create company'))))));
  if (can('admin.read') && t && !state.me.self_hosted) panels.push(billingPanel());
  if (can('gl.read') && t) panels.push(hmrcPanel());
  if (can('payroll.read') && t) panels.push(payrollPanel());
  if (can('admin.write')) panels.push(brandingPanel(), onlinePaymentsPanel(), ssoPanel(), portalInvitePanel(), privacyPanel());
  if (can('admin.write')) {
    const tok = { name: '' };
    const tokBox = h('div', { class: 'secret', hidden: true });
    panels.push(h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'API tokens')), h('div', { class: 'panel-body' }, h('div', { class: 'form-grid' },
      field({ name: 'name', label: 'What it is for', kind: 'text' }, tok, false),
      h('div', { class: 'field' }, h('label', {}, ' '), h('button', { onclick: guard(async () => {
        const d = await api('POST', '/admin/tokens', tok);
        tokBox.textContent = d.token; tokBox.hidden = false;
        setMsg('Token created. Copy it now: it is not shown again.', 'ok');
      }) }, 'Create token'))), h('p', {}, tokBox), h('p', {}, h('a', { href: '/api/openapi.json' }, 'API reference (OpenAPI)')))));
    panels.push(h('div', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Your data')), h('div', { class: 'panel-body' }, h('p', {}, 'Download everything this company has stored as one JSON file.'), h('a', { class: 'btn', href: '/api/admin/export', download: 'keelson-export.json' }, 'Export all data'))));
  }
  panels.splice(1, 0, favouritesPanel());
  shell(panels, { title: 'Settings' });
}

// ---------- sign-in screens
// ---------- the sign-in screen
// A long swell, made of waves that repeat exactly so it can drift forever without a seam. Crests are rounded peaks over
// broad troughs, as real water has, and each layer lighter towards its crest and deeper below.
// Colours come from the theme in the style sheet.
function seaWaves() {
  const W = 1440;
  const el = (tag, attrs) => { const n = document.createElementNS(SVG_NS, tag); for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, v); return n; };
  const wave = (base, a, k, p, swell, sp) => {
    const pts = [];
    for (let x = 0; x <= W * 2; x += 4) {
      const t = (2 * Math.PI * k * x) / W + p;
      const peak = ((1 + Math.cos(t)) / 2) ** 1.7;
      // Some crests stand taller than others, as in a real sea, and the pattern still repeats exactly.
      const height = a * (1 + 0.4 * Math.sin((2 * Math.PI * 2 * x) / W + p * 3) + 0.2 * Math.sin((2 * Math.PI * 3 * x) / W + sp));
      pts.push([x, base + height * (1 - 2 * peak) + swell * Math.sin((2 * Math.PI * x) / W + sp), peak * (height / a)]);
    }
    return pts;
  };
  const line = (pts) => pts.map(([x, y], i) => `${i ? 'L' : 'M'}${x} ${y.toFixed(1)}`).join('');
  const layer = (n, seconds, base, a, k, p, swell, sp) => {
    const pts = wave(base, a, k, p, swell, sp);
    const g = el('linearGradient', { id: `ks-sea-${n}`, x1: '0', y1: '0', x2: '0', y2: '1' });
    g.append(el('stop', { offset: '0', class: 'sea-top' }), el('stop', { offset: '0.45', class: 'sea-mid' }), el('stop', { offset: '1', class: 'sea-deep' }));
    const s = el('svg', { viewBox: `0 0 ${W * 2} 400`, preserveAspectRatio: 'none', class: `sea-layer sea-${n}`, 'aria-hidden': 'true' });
    const defs = el('defs', {});
    defs.append(g);
    s.append(defs, el('path', { d: `${line(pts)}L${W * 2} 400L0 400Z`, fill: `url(#ks-sea-${n})` }));
    // Set by the clock rather than from when it was drawn, so the sea carries on from screen to screen.
    s.style.animationDelay = `${-((Date.now() / 1000) % seconds)}s`;
    return s;
  };
  return h('div', { class: 'sea', 'aria-hidden': 'true' },
    layer(1, 70, 110, 8, 9, 0.4, 12, 1.1),
    layer(2, 52, 175, 11, 7, 2.1, 14, 0.3),
    layer(3, 40, 245, 15, 5, 1.2, 11, 2.6),
    layer(4, 30, 320, 19, 4, 0.7, 8, 0.9));
}
function loginLook() {
  let skin = null;
  try { skin = JSON.parse(localStorage.getItem('ks-skin')); } catch { /* private mode */ }
  return (skin && skin.login) || state.loginLook || { style: skin && skin.base === 'basic' ? 'plain' : 'waves' };
}
const loginBackdrop = (look) => (look.style === 'waves' ? seaWaves() : look.style === 'picture' && look.image ? h('img', { class: 'auth-picture', src: look.image, alt: '' }) : null);
// Moving between sign-in steps, the card changes in place: it resizes to fit, the old step slides away and the new one
// slides in, while the name and the sea stay still. Where the browser can't, or motion is reduced, it simply changes.
function showAuth(node) {
  const from = $app.querySelector('.auth');
  const swap = () => $app.replaceChildren(node);
  // Under the wave the screen is covered already, and a transition would be drawn over the top of it.
  if (!from || document.querySelector('.tide') || document.documentElement.dataset.motion === 'off' || !document.startViewTransition || matchMedia('(prefers-reduced-motion: reduce)').matches) { swap(); return; }
  document.startViewTransition(swap);
}
function authPage(...children) {
  const look = loginLook();
  return h('div', { class: `auth auth-${look.style}` }, loginBackdrop(look), h('div', { class: 'auth-front' },
    look.heading || look.message ? h('div', { class: 'auth-welcome' }, look.heading ? h('h2', {}, look.heading) : null, look.message ? h('p', {}, look.message) : null) : null,
    ...children));
}

function authBox(title, fields, submit, onSubmit, alt) {
  const msg = h('div', { class: 'msg', role: 'alert' });
  const form = h('form', { class: 'panel', onsubmit: async (e) => {
    e.preventDefault();
    msg.textContent = ''; msg.className = 'msg';
    try { await onSubmit(); } catch (err) { msg.textContent = err.message; msg.className = 'msg error'; }
  } }, h('div', { class: 'panel-body' }, h('h1', {}, title), fields, msg, h('button', { class: 'primary', type: 'submit' }, submit)));
  showAuth(authPage(h('div', { class: 'auth-box' }, h('div', {}, h('span', { class: 'wordmark' }, logo())), form, alt ? h('div', { class: 'auth-alt' }, alt) : null)));
}

function authField(label, type, vals, key, extra = {}) {
  const id = 'a' + (++uid);
  return h('div', { class: 'field' }, h('label', { for: id }, label), h('input', { id, type, required: true, value: vals[key] || '', oninput: (e) => { vals[key] = e.target.value; }, ...extra }));
}

function twoFactorScreen(challenge) {
  const v = { challenge };
  authBox('Enter your code', [authField('Code from your authenticator app, or a recovery code', 'text', v, 'code', { autocomplete: 'one-time-code', inputmode: 'text' })], 'Sign in',
    async () => { await api('POST', '/auth/2fa/verify', v); await afterAuth(); },
    h('a', { href: '#/login', onclick: () => loginScreen() }, 'Start again'));
}

async function loginScreen() {
  // Asked before anything is drawn, so nothing appears or vanishes under someone about to type.
  const open = await api('GET', '/sign-up-open').then((d) => d.open).catch(() => true);
  const v = {};
  authBox('Sign in', [authField('Email', 'email', v, 'email', { autocomplete: 'username' }), authField('Password', 'password', v, 'password', { autocomplete: 'current-password' })], 'Sign in',
    async () => {
      const d = await api('POST', '/auth/login', v);
      if (d.two_factor) return twoFactorScreen(d.challenge);
      await afterAuth();
    },
    open ? [h('a', { href: '#/signup' }, 'New here? Start a free trial'), ' or ', h('a', { href: '#/forgot' }, 'reset your password')] : h('a', { href: '#/forgot' }, 'Reset your password'));
}

const CURRENCIES = ['GBP', 'USD', 'EUR', 'CAD', 'AUD', 'NZD', 'CHF', 'SEK', 'NOK', 'DKK', 'ZAR', 'INR', 'SGD', 'HKD', 'PLN', 'MXN', 'BRL', 'JPY', 'CNY', 'AED'];
function signupScreen() {
  const v = { base_currency: 'GBP' };
  const cur = h('div', { class: 'field' }, h('label', {}, 'Base currency'), h('select', { onchange: (e) => { v.base_currency = e.target.value; } },
    CURRENCIES.map((c) => h('option', { value: c }, c))));
  authBox('Start a free trial', [authField('Your name', 'text', v, 'name', { autocomplete: 'name' }), authField('Company name', 'text', v, 'company', { autocomplete: 'organization' }), cur,
    authField('Email', 'email', v, 'email', { autocomplete: 'username' }), authField('Password, at least 10 characters', 'password', v, 'password', { autocomplete: 'new-password', minlength: 10 })], 'Create company',
    async () => {
      const d = await api('POST', '/auth/signup', v);
      if (d.verify_email) {
        showAuth(authPage(h('div', { class: 'auth-box' }, h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, h('h1', {}, 'Check your email'), h('p', {}, `We sent a link to ${v.email}. Open it to confirm your address, then sign in.`), h('a', { href: '#/login' }, 'Back to sign in'))))));
        return;
      }
      await afterAuth();
    },
    h('a', { href: '#/login' }, 'Already have an account? Sign in'));
}

function forgotScreen() {
  const v = {};
  authBox('Reset your password', [authField('Email', 'email', v, 'email', { autocomplete: 'username' })], 'Send reset link', async () => {
    const d = await api('POST', '/auth/forgot', v);
    if (!d.email_enabled) throw new Error('Email is not set up on this server. Ask your administrator to reset your password.');
    showAuth(authPage(h('div', { class: 'auth-box' }, h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, h('h1', {}, 'Check your email'), h('p', {}, 'If that address has an account, a reset link is on its way. It works for one hour.'), h('a', { href: '#/login' }, 'Back to sign in'))))));
  }, h('a', { href: '#/login' }, 'Back to sign in'));
}

// Needs a click, so a mail scanner following the link changes nothing.
function unsubscribeScreen(token) {
  const form = h('form', { onsubmit: guard(async (e) => {
    e.preventDefault();
    await api('POST', '/unsubscribe', { token });
    form.replaceChildren(h('p', {}, 'Done. You will not get these emails again.'));
  }) }, h('p', {}, 'Stop these marketing emails?'), h('button', { type: 'submit', class: 'primary' }, 'Unsubscribe'));
  showAuth(authPage(h('div', { class: 'auth-box' }, h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, h('h1', {}, 'Unsubscribe'), form)))));
}

async function verifyScreen(token) {
  const box = h('div', { class: 'panel-body' }, h('h1', {}, 'Confirming your email'));
  showAuth(authPage(h('div', { class: 'auth-box' }, h('div', { class: 'panel' }, box))));
  try {
    await api('POST', '/auth/verify-email', { token });
    box.replaceChildren(h('h1', {}, 'Email confirmed'), h('a', { class: 'btn', href: '#/login' }, 'Sign in'));
  } catch (e) {
    box.replaceChildren(h('h1', {}, 'That link did not work'), h('p', {}, e.message), h('a', { class: 'btn', href: '#/login' }, 'Back to sign in'));
  }
}

function resetScreen(token) {
  const v = { token };
  authBox('Choose a new password', [authField('New password, at least 10 characters', 'password', v, 'password', { autocomplete: 'new-password', minlength: 10 })], 'Set password', async () => {
    await api('POST', '/auth/reset', v);
    location.hash = '#/login';
  });
}

function inviteScreen(token) {
  const v = { token };
  authBox('Join your team', [authField('Your name (new accounts)', 'text', v, 'name', { required: false, autocomplete: 'name' }), authField('Password', 'password', v, 'password', { autocomplete: 'new-password' })], 'Accept invitation',
    async () => {
      const d = await api('POST', '/auth/accept-invite', v);
      if (d.sign_in) { location.hash = '#/login'; return; }
      await afterAuth();
    });
}

async function afterAuth() { await loadSession(); if (location.hash === '#/') render(); else location.hash = '#/'; }

// Both arrive together or not at all, and a render that starts during a load waits for that same load.
// Setting them one at a time let a quick click draw a screen with a user but no menu data.
let sessionLoad = null;
async function fetchSession() {
  const me = await api('GET', '/me');
  state.shownCompany = me.tenant ? me.tenant.id : null;
  const meta = me.tenant && !me.must_change_password ? await api('GET', '/meta') : { modules: [], resources: [], reports: [] };
  // What a role may not see or change of a screen's fields never reaches its forms or lists.
  (meta.resources || []).forEach((r) => {
    const rule = (f) => (meta.field_rules || {})[`${r.name}.${f.name}`];
    r.fields = r.fields.filter((f) => rule(f) !== 'none').map((f) => (rule(f) === 'view' ? { ...f, readonly: true, required: false } : f));
    if (r.lines) r.lines.fields = r.lines.fields.filter((f) => rule(f) !== 'none').map((f) => (rule(f) === 'view' ? { ...f, readonly: true, required: false } : f));
  });
  const ownRule = (c) => (meta.field_rules || {})[`${c.resource}.custom.${c.name}`];
  if (meta.custom_fields) meta.custom_fields = meta.custom_fields.filter((c) => ownRule(c) !== 'none').map((c) => (ownRule(c) === 'view' ? { ...c, readonly: true } : c));
  // What was asked, and the guides that were read, belong to one person in one company.
  const whose = `${me.id}/${me.tenant ? me.tenant.id : ''}`;
  if (state.whose !== whose) { state.whose = whose; state.ask = undefined; state.help = undefined; }
  state.me = me;
  state.meta = meta;
  try { if (me.motion) localStorage.setItem('ks-motion', me.motion); else localStorage.removeItem('ks-motion'); } catch { /* private mode */ }
  applyCompanyLook(meta.theme);
  if (me.tenant) document.documentElement.dataset.env = me.tenant.kind; else delete document.documentElement.dataset.env;
}
function queueSession(after) {
  const mine = (after ? after.catch(() => {}) : Promise.resolve()).then(fetchSession).finally(() => { if (sessionLoad === mine) sessionLoad = null; });
  sessionLoad = mine;
  return mine;
}
// Used after saving something, so it always reads afresh: a load already under way may have read before the save
// went in, and taking that as the answer shows the old settings. Loads run one after another, so the last one wins.
function loadSession() { return queueSession(sessionLoad); }
// Used when drawing a page that just needs a session, any load under way will do.
function joinSession() { return sessionLoad || queueSession(null); }

function notFound() {
  shell(h('div', { class: 'panel' }, h('div', { class: 'empty' }, 'That page does not exist, or your role cannot open it.')), { title: 'Not found' });
}

// ---------- router
let renderToken = 0;
async function render() {
  closePicker();
  closeArea();
  const token = ++renderToken;
  const raw = location.hash.replace(/^#/, '') || '/';
  const [path, qstr] = raw.split('?');
  const query = new URLSearchParams(qstr || '');
  const seg = path.split('/').filter(Boolean);
  try {
    if (seg[0] === 'invite') return inviteScreen(seg[1]);
    if (seg[0] === 'reset') return resetScreen(seg[1]);
    if (seg[0] === 'verify') return verifyScreen(seg[1]);
    if (seg[0] === 'unsubscribe') return unsubscribeScreen(seg[1]);
    if (seg[0] === 'sso-error') {
      const why = seg[1] === 'not-invited' ? 'You have not been given access to this company yet. Ask its administrator to invite you.' : 'Single sign-on did not finish. Try again, or ask your administrator to check the setup.';
      showAuth(authPage(h('div', { class: 'auth-box' }, h('div', { class: 'panel' }, h('div', { class: 'panel-body' }, h('h1', {}, 'Could not sign you in'), h('p', {}, why), h('a', { href: '#/login' }, 'Back to sign in'))))));
      return;
    }
    // A company's sign-in link shows its look, even on a browser that has never been here.
    if (seg[0] === 'login' && seg[1] && !state.me) {
      const linked = await api('GET', `/login-look/${encodeURIComponent(seg[1])}`).catch(() => null);
      if (linked) applyCompanyLook(linked.theme);
    }
    if (seg[0] === 'forgot' && !state.me) return forgotScreen();
    if (seg[0] === 'signup' && !state.me) return signupScreen();
    if (!state.me) {
      try { await joinSession(); } catch (e) {
        if (e.status === 401) { if (seg[0] !== 'login' && seg[0] !== 'signup' && location.hash) location.hash = '#/login'; return seg[0] === 'signup' ? signupScreen() : await loginScreen(); }
        throw e;
      }
    }
    if (seg[0] === 'login' || seg[0] === 'signup') { location.hash = '#/'; return; }
    if (token !== renderToken) return;
    if (state.me.must_change_password) return ownPasswordScreen();
    if (!state.me.tenant && state.me.companies.length) return chooseCompanyScreen();
    if (!state.me.tenant) return settingsScreen();
    if (state.me.portal) {
      if (seg[0] === 'portal' && seg[1] === 'invoice') return await portalInvoice(seg[2]);
      return await portalScreen();
    }
    if (!seg.length) return await dashboard();
    if (seg[0] === 'arrange') { history.replaceState(null, '', '#/'); return await dashboard({ arrange: true }); }
    if (seg[0] === 'settings') return settingsScreen();
    if (seg[0] === 'help') return await helpScreen(seg[1] ? decodeURIComponent(seg[1]) : null);
    if (seg[0] === 'group') return await groupScreen();
    if (seg[0] === 'scan') return scanScreen();
    if (seg[0] === 'pick') return seg[1] ? await pickScreen(seg[1]) : await pickQueueScreen();
    if (seg[0] === 'put-away') return await putAwayScreen();
    if (seg[0] === 'board') return await boardScreen(seg[1]);
    if (seg[0] === 'shop-board') return await shopBoardScreen(seg[1]);
    if (seg[0] === 'pos') return posScreen();
    if (seg[0] === 'opening') return openingScreen();
    if (seg[0] === 'receipt' && seg[1]) return receiptScreen(seg[1]);
    if (seg[0] === 'configure' && seg[1]) return configureScreen(seg[1]);
    if (seg[0] === 'users' && seg[1] === 'import') return await importPeopleScreen();
    if (seg[0] === 'users') return await usersScreen();
    if (seg[0] === 'identity') return await identityScreen();
    if (seg[0] === 'companies') return await companiesScreen();
    if (seg[0] === 'themes') return await (seg[1] ? themeMaker(seg[1], seg[2]) : themesScreen());
    if (seg[0] === 'email-accounts') return await emailAccountsScreen();
    if (seg[0] === 'system') return await systemScreen();
    if (seg[0] === 'assistant') return await assistantScreen();
    if (seg[0] === 'designer') return await designerScreen(seg[1]);
    if (seg[0] === 'dash' && seg[1]) return await dashboardScreen(seg[1]);
    if (seg[0] === 'doc-layouts') return await docLayoutsScreen(seg[1]);
    if (seg[0] === 'report') return reportScreen(seg[1], query);
    if (seg[0] === 'r') {
      const r = res(seg[1]);
      if (!r) return notFound();
      if (seg[2] && r.name === 'roles') return await roleEditor(r, seg[2], query);
      if (seg[2]) return await recordScreen(r, seg[2]);
      return await listScreen(r, query);
    }
    return notFound();
  } catch (e) {
    if (token !== renderToken) return; // It was left before it failed, and another screen is showing.
    if (e.status === 404 || e.status === 403) return notFound();
    if (e.status === 401) return;
    console.error(e);
    showAuth(authPage(h('div', { class: 'panel auth-box' }, h('div', { class: 'panel-body' }, h('h1', {}, 'That did not load'), h('p', {}, e.message), h('button', { class: 'primary', onclick: () => render() }, 'Try again')))));
  }
}

let lastHash = location.hash;
window.addEventListener('hashchange', () => {
  // A question about the screen being left goes with it.
  document.querySelectorAll('dialog[open]').forEach((d) => d.close());
  if (state.dirty && !confirm('Leave without saving your changes?')) { history.replaceState(null, '', lastHash); return; }
  state.dirty = false; lastHash = location.hash; render();
});
window.addEventListener('beforeunload', (e) => { if (state.dirty) e.preventDefault(); });
render();

// Installable, and the screens still open with no signal. Records are never kept on the device.
if ('serviceWorker' in navigator) navigator.serviceWorker.register('sw.js').catch(() => {});
