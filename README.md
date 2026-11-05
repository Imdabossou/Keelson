# <img src="docs/icon.png" width="36" align="top" alt=""> Keelson

A multi-tenant cloud ERP: finance, inventory, sales, purchasing, manufacturing, payroll, projects, field service
and CRM, in one self-hostable Rust service backed by PostgreSQL.

**Early access.** The accounting core is heavily tested, but this has not run a real business yet.
Check [what has not been tried for real](#checked-against-the-real-thing-and-not) and the [known gaps](#known-gaps)
before relying on it, and take your accountant's advice before using it for statutory records.

![Dashboard, dark theme](docs/screenshots/dashboard-dark.png)

| | |
|---|---|
| ![Sales order](docs/screenshots/sales-order-dark.png) | ![Income statement](docs/screenshots/income-statement-light.png) |
| ![Invoices](docs/screenshots/invoices-light.png) | ![Balance sheet](docs/screenshots/balance-sheet-dark.png) |

## What it does

| Area | Included |
|---|---|
| General ledger | Chart of accounts, journals with draft, post and reverse, financial periods with close and reopen, budgets, branch reporting, exchange rates, period-end revaluation of foreign currency balances. Cost centres on journals and bill or invoice lines, with an income statement for each. Allocations that split an account across others by fixed shares, once per period |
| Group | Reports across companies, translated into one currency with intercompany balances eliminated, and intercompany postings that land in both sets of books at once |
| Receivables | Customers, invoices, credit notes, payments, part payments, unapplied cash, credit limits, aging, statements, emailed invoices, card payment links. Early settlement discounts, write-offs, undoing a bounced or wrong settlement, credit hold, branded PDF invoices and statements, overdue letters by level |
| Payables | Vendors, bills, credit notes, payments, aging, three-way match to receipts with price variance. Payment runs that pick what is due and take any discount, with bank files as CSV or ISO 20022 (pain.001), and undoing a payment |
| Cash | Bank accounts, cash transactions, OFX, camt.053, MT940 and CSV statements, a push API and an open banking adapter for feeds, automatic matching, rules that book the rest, reconciliation report. A 13 week cash forecast |
| Sales | Quotes, orders, partial shipments, drop shipping, invoicing what has shipped, customer returns, commissions, X12 and EDIFACT with trading partners, Shopify and WooCommerce orders. Price lists with quantity breaks and dates, customer discounts, blanket orders with call-offs, kits, shipment tracking numbers |
| Purchasing | Orders, partial receipts, goods received not invoiced, billing from receipts, landed cost, vendor returns. Requisitions with approval that become one order per vendor, raised by hand or from reorder points. Blanket orders |
| Inventory | Stock, non-stock and service items, moving average, standard or FIFO cost, units of measure, multiple warehouses, bins, lots and serial numbers with expiry and full trace, transfers, automatic recosting of backdated movements. Stock counts and cycle counts, barcodes and a scan screen for lookups and counting, item variants, kits |
| Manufacturing | Multi-level bills of material, routings, work centers, labour and overhead absorbed into stock, forward scheduling against capacity, material requirements planning |
| Payroll | Gross to net with bands held as data, cumulative tax, payslips, posting and payment. UK rates for 2026 to 2027 load with one click: PAYE tax codes, Scottish income tax, National Insurance, student and postgraduate loans, workplace pensions, statutory pay with reclaims, P32, P60, auto-enrolment report, RTI files |
| Projects | Projects, tasks, budgets, employees, time entry, billing time, profitability. Milestone billing, change orders that move the budget |
| Field service | Service orders, technician appointments with double-booking protection, equipment and warranty, parts from stock, invoicing |
| Customers and leads | Leads, conversion to customer, contacts, opportunities, pipeline, activities, quotes from opportunities, and a customer portal showing each customer only their own invoices, orders and service jobs. Support cases with due times by priority, raised by staff or through the portal. Campaigns with results and cost per lead, and email to members with an unsubscribe link |
| Finance processes | Approval rules by amount, where nobody approves their own and edits void an approval. Recurring invoices, bills and journals that raise themselves. Deferred revenue and prepaid costs released month by month. Expense claims. Approval chains with several steps, where two signatures have to come from two people |
| Fixed assets | Classes, straight line and reducing balance depreciation, disposal with gain or loss |
| Tax | Per-line tax, compound and multi-part taxes, reverse charge, zones that choose the code by customer and item category, VAT returns, filing with HMRC Making Tax Digital |
| Currencies | Each currency's own decimal places: none for yen, three for dinars, as a transaction or base currency |
| Customising | Custom fields on any screen, with filtering and CSV. A report designer over approved datasets, with grouping, totals, filters and saved reports, which can never exceed a role's rights |
| Reports | 35 built in, including trial balance, income statement, balance sheet, cash flow, general ledger, budget against actual, tax detail, aging, statements, bank reconciliation, stock valuation, lot trace, material requirements, work center load, payslips, sales analysis, project profitability, pipeline and asset register. All export to CSV and print |
| Platform | Many companies per user, invitations, built-in and custom roles, two-factor sign-in, single sign-on with OpenID Connect, email confirmation, password reset, subscription billing through Stripe, API tokens, REST API with an OpenAPI document, audit trail, notes and file attachments on every record, CSV import and export, whole-company data export, optimistic locking, light and dark themes, phone layouts. A home screen each person arranges, with saved reports on it. Installable as an app. Signed outbound webhooks with retries |

## Why the books stay right

Accounting rules are enforced where a bug cannot get around them:

- **The database refuses bad postings.** Triggers reject an unbalanced journal, a posting into a closed
  period, and any change to a posted entry, even from raw SQL. Corrections are made by reversing.
- **Every subledger reconciles to the ledger.** Tests run real flows, then check to the penny that
  receivables, payables and stock each match their control accounts and that the balance sheet balances.
  This also runs against a seeded year of trading.
- **Rounding cannot strand money.** Issuing the last unit takes all remaining stock value; settling the last
  of a foreign currency invoice takes all of its remaining base value.
- **Random trading must still reconcile.** A test runs hundreds of random operations per seed, with awkward rates, fractional quantities, part payments and voids, and checks the books throughout.
- **Simultaneous work is safe.** Row locks stop two shipments overselling stock or two payments overpaying
  an invoice. Tests race these on purpose. Document numbers have no gaps.
- **Control accounts are closed to manual journals**, so a subledger can't drift from its ledger account.

## How companies are kept apart

Each company's data is separated by PostgreSQL row level security, not by remembering a `WHERE` clause:

- Every request runs in a transaction that can only see one company. With no company set, the
  application's database role sees nothing at all.
- The server refuses to start if its role is a superuser or can bypass row level security.
- Composite foreign keys mean a record can't reference another company's record, even with a known id.
- A test fails if any table with a `tenant_id` lacks forced row level security.

## Try it

You need Docker.

```sh
cp .env.example .env     # then change the two passwords
docker compose up -d --build
```

Open <http://localhost:8080> and start a free trial. For a company already filled with a year of history:

```sh
docker compose exec app keelson seed-demo you@example.com 'choose-a-password'
```

`.env.example` keeps cookies usable over plain `http://localhost`. On a real address, serve it over HTTPS,
set `SECURE_COOKIES=true`, and set `PUBLIC_ORIGIN` to that address.

## Settings

| Variable | Purpose |
|---|---|
| `DATABASE_URL` | Connection for the application. Must be an unprivileged role |
| `DATABASE_ADMIN_URL` | Owner connection, used for migrations and operator commands |
| `BIND` | Address to listen on, default `127.0.0.1:8080` |
| `PUBLIC_ORIGIN` | The public address, used for emailed links and the cross-site check |
| `SECURE_COOKIES` | Default `true`. Set `false` only for plain HTTP on your own machine |
| `ALLOW_SIGNUP` | Default `true`. Set `false` to allow joining by invitation only |
| `TRUST_PROXY` | Default `false`. Turn on only behind a proxy that overwrites client address headers |
| `SMTP_URL`, `MAIL_FROM` | Optional email for confirmation, password resets, invitations and invoices |
| `ENCRYPTION_KEY` | 64 hex characters. Needed for two-factor sign-in, single sign-on and HMRC. Keep it safe, and do not change it once in use |
| `STRIPE_*` | Optional subscription billing: secret key, webhook secret, and a price for each plan |
| `HMRC_*` | Optional VAT filing: client id and secret. Uses HMRC's sandbox unless `HMRC_API_BASE` is set |
| `GOCARDLESS_*` | Optional bank feeds. Statement files and the feed API work without it |
| `ALLOW_PRIVATE_URLS` | Default `false`. Lets single sign-on reach private network addresses. Only for closed deployments |

## Running it as a service

Sign-in, roles and limits are per company. Plans are in the `plans` table, and adding users is limited by
plan. A trial lasts 30 days and then the company becomes read-only: it can still see and export its data, and
can still choose a plan. Recurring documents raise themselves hourly when `DATABASE_ADMIN_URL` is set. With Stripe set up, companies pay and change plan themselves, and a cancelled
subscription also turns read-only. Point a Stripe webhook at `/api/billing/webhook`. Operators can also manage
companies from the command line:

```sh
keelson tenants                         # every company, plan and user count
keelson set-plan <company id> team      # also how a trial is converted
keelson suspend <company id>            # and unsuspend
NEW_PASSWORD=... keelson set-password person@example.com
```

Back up with `pg_dump`: everything, including attachments, is in the database. See
[the operations guide](docs/operations.md) for backups, upgrades and hardening.

## API

Every screen is also an API. Create a token under Settings, then:

```sh
curl -H "Authorization: Bearer ks_..." https://your-host/api/r/customers
curl -H "Authorization: Bearer ks_..." -X POST https://your-host/api/r/ar_invoices/<id>/actions/release
```

`/api/openapi.json` describes every resource, action and report. It is generated from the same definitions as
the screens. Read [the architecture notes](docs/architecture.md) to add a screen or module.

## Checked against the real thing, and not

Tests cover all of the below against stand-ins that behave like the outside service, because no real accounts were available.
**None of these have been exercised against the real service yet:**

- **Stripe**: subscription billing, and customers paying invoices by card through the company's own Stripe account. Try with test keys before taking money.
- **OpenID Connect**: tested with a stand-in provider. Try with yours, such as Microsoft Entra, Google or Okta.
- **HMRC VAT**: the Making Tax Digital calls default to HMRC's sandbox. Going live needs HMRC to approve the software, and it sends only the fraud prevention headers a server can honestly state. HMRC also expects details from the browser, which is not done yet.
- **HMRC RTI**: Full Payment Submission and Employer Payment Summary **files** are produced, from memory of the format. They have not been checked against HMRC's schema or test service, and nothing sends them. Treat them as a starting point, and file through recognised software until they are proven.
- **Bank feeds**: the GoCardless Bank Account Data adapter. Statement files (OFX, camt.053, MT940, CSV) are parsed from documented formats, but have only met sample files, so try your bank's.
- **Shopify and WooCommerce**: webhooks and order formats follow their documentation. Try with a development store.
- **EDI**: X12 and EDIFACT files are built to the standards' structure, not to any one trading partner's guide, which real partners always have. Getting files to a partner (AS2, SFTP, a VAN) is not included.
- **SMTP**: delivery through a real mail server.
- **Bank payment files**: pain.001.001.03 and the CSV are built from the published structure and have not been loaded into a real bank. Banks differ on what they accept, so send a small test run first.
- **Webhooks**: delivered, signed and retried against a local test receiver only.
- **Installing the app**: the manifest and worker load in Chromium. Installing on a real phone has not been tried.

## Accountant's checklist

Figures come from official sources, and match hand-worked examples, but **this is not recognised payroll software**. Have an accountant check these before relying on them:

- UK rates load for 2026 to 2027 from the GOV.UK tables, and do not update themselves. The 3% employer and 5% employee pension split is the legal minimum as commonly stated, and worth confirming for your scheme.
- Pensions are built as a net pay arrangement. Relief at source and salary sacrifice are not.
- Statutory pay works out rates and reclaims from an average earnings figure you enter. Eligibility checks, and working out that average, are for you. Week limits are from memory of the rules, and editable.
- Only National Insurance category A is built in. Apprentices, under-21s and directors' annual earnings periods are not.
- The auto-enrolment report assesses by age and pay. It does not send letters, or handle postponement, and uses 22 to 65 as the age range.

## Known gaps

What a business moving from a mature ERP would still miss:

- **Real use.** No company has run on this. Features exist and tests pass, but nothing has met a year of someone's real, messy trading. This is the largest gap, and code cannot close it.
- **Other languages and countries.** The interface is English only. Other countries' returns can be worked out from the tax detail, but only UK VAT files directly, and payroll is UK only. Boxes 2, 8 and 9 for Northern Ireland trade stay at zero.
- **Reversing write-offs through a document's life.** Undo takes back everything on a document at once, not one settlement at a time.
- **Kits.** A kit's parts cannot be lot or serial picked by hand, and returned kits go back as parts with a stock adjustment.
- **Warehouse work.** No wave picking, packing stations, or two-step transfers with stock in transit. Scanning is a screen that works with any scanner acting as a keyboard, not a native app.
- **Depth in places.** No FIFO or serial-level cost in returns, unit conversion on returns and bills of material, shop floor data collection, finite capacity across work centers, subcontracting, retainage, or a workflow editor.
- **Fulfilment back to shops.** Tracking numbers reach the customer portal and webhooks. Nothing writes them back into Shopify or WooCommerce.
- **Bank detail changes.** Changing a vendor's bank details is in the audit trail, but needs no second person. Add that to your own controls.
- **Certification.** No SOC 2, ISO 27001, or independent penetration test. The security review so far was by the same author as the code.

Backdated stock is corrected to cost of sales, even where the affected issue was a transfer or production. FIFO items take backdated receipts into the right place for future issues, but do not restate issues already made. Period-end revaluation stands as the new carrying value rather than reversing the next day. Group translation uses closing rates for both reports.

## Development

```sh
docker run -d --name ks-pg -e POSTGRES_USER=ks_owner -e POSTGRES_PASSWORD=devowner -e POSTGRES_DB=keelson \
  -p 127.0.0.1:55432:5432 postgres:17-alpine
docker exec ks-pg psql -U ks_owner -d keelson -c "create role ks_app login password 'devapp' nosuperuser nobypassrls"
cargo test -- --test-threads=4
```

`tests/ui/smoke.cjs` drives real flows through a browser, using `playwright-core`.

## Licence

Keelson is licensed under the [GNU AGPL, version 3 or later](LICENSE). You can use, change and host it,
including commercially. If you run a changed version for other people over a network, you must offer them your
source code. In plain words: it stays open for everyone.

Report security problems privately, as described in [SECURITY.md](SECURITY.md).
