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
| General ledger | Chart of accounts, journals with draft, post and reverse, financial periods with close and reopen, budgets, branch reporting, exchange rates, period-end revaluation of foreign currency balances |
| Group | Reports across companies, translated into one currency with intercompany balances eliminated, and intercompany postings that land in both sets of books at once |
| Receivables | Customers, invoices, credit notes, payments, part payments, unapplied cash, credit limits, aging, statements, emailed invoices |
| Payables | Vendors, bills, credit notes, payments, aging, three-way match to receipts with price variance |
| Cash | Bank accounts, cash transactions, statement import, automatic matching, reconciliation report |
| Sales | Quotes, orders, partial shipments, drop shipping, invoicing what has shipped, customer returns |
| Purchasing | Orders, partial receipts, goods received not invoiced, billing from receipts, landed cost, vendor returns |
| Inventory | Stock, non-stock and service items, moving average or standard cost, multiple warehouses, bins, lots and serial numbers with expiry and full trace, transfers, automatic recosting of backdated movements |
| Manufacturing | Multi-level bills of material, routings, work centers, labour and overhead absorbed into stock, forward scheduling against capacity, material requirements planning |
| Payroll | Gross to net with bands held as data, cumulative tax, payslips, posting and payment. UK income tax and National Insurance for 2026 to 2027 load with one click, including PAYE tax codes |
| Projects | Projects, tasks, budgets, employees, time entry, billing time, profitability |
| Field service | Service orders, technician appointments with double-booking protection, equipment and warranty, parts from stock, invoicing |
| Customers and leads | Leads, conversion to customer, contacts, opportunities, pipeline, activities, quotes from opportunities, and a customer portal showing each customer only their own invoices, orders and service jobs |
| Fixed assets | Classes, straight line and reducing balance depreciation, disposal with gain or loss |
| Tax | Per-line tax, compound and multi-part taxes, reverse charge, zones that choose the code by customer and item category, VAT returns, filing with HMRC Making Tax Digital |
| Currencies | Each currency's own decimal places: none for yen, three for dinars, as a transaction or base currency |
| Reports | 28, including trial balance, income statement, balance sheet, cash flow, general ledger, budget against actual, tax detail, aging, statements, bank reconciliation, stock valuation, lot trace, material requirements, work center load, payslips, sales analysis, project profitability, pipeline and asset register. All export to CSV and print |
| Platform | Many companies per user, invitations, built-in and custom roles, two-factor sign-in, single sign-on with OpenID Connect, email confirmation, password reset, subscription billing through Stripe, API tokens, REST API with an OpenAPI document, audit trail, notes and file attachments on every record, CSV import and export, whole-company data export, optimistic locking, light and dark themes, phone layouts |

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
| `ALLOW_PRIVATE_URLS` | Default `false`. Lets single sign-on reach private network addresses. Only for closed deployments |

## Running it as a service

Sign-in, roles and limits are per company. Plans are in the `plans` table, and adding users is limited by
plan. A trial lasts 30 days and then the company becomes read-only: it can still see and export its data, and
can still choose a plan. With Stripe set up, companies pay and change plan themselves, and a cancelled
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

- **Stripe**: Checkout, the billing portal and signed webhooks. Try with test keys before taking money.
- **OpenID Connect**: tested with a stand-in provider. Try with yours, such as Microsoft Entra, Google or Okta.
- **HMRC**: the Making Tax Digital calls default to HMRC's sandbox. Going live needs HMRC to approve the software, and it sends only the fraud prevention headers a server can honestly state. HMRC also expects details from the browser, which is not done yet.
- **SMTP**: delivery through a real mail server.

UK payroll figures match hand-worked examples using the GOV.UK tables for 2026 to 2027, but **this is not recognised payroll software. Have an accountant check it before paying anyone.**

## Known gaps

What a business moving from a mature ERP would still miss:

- **Payroll filing and statutory detail.** No RTI submissions to HMRC, so the FPS and EPS must be filed some other way. No statutory sick, maternity or similar pay, student loans, or pension auto-enrolment rules. Scottish tax codes are refused rather than taxed wrongly until a Scottish rate set is added. Only National Insurance category A is built in.
- **Filing outside UK VAT.** Other countries' returns can be worked out from the tax detail, but only UK VAT files directly. Boxes 2, 8 and 9 for Northern Ireland trade stay at zero.
- **Process tools.** No approval workflows, recurring invoices or journals, deferred revenue, expense claims, sales commissions, or a report designer and custom fields.
- **Inventory methods.** No FIFO or specific-cost layers, only moving average and standard. No units of measure conversion.
- **Connections.** No bank feeds, card payment capture on invoices, EDI, or web shop connectors. Bank statements import from CSV.
- **Manufacturing floor.** No shop floor data collection, finite capacity beyond one work center at a time, subcontracting or by-products.
- **Group accounting.** Translation uses closing rates for both reports. No minority interests or acquisition accounting.

Backdated stock is corrected to cost of sales, even where the affected issue was a transfer or production. Period-end revaluation stands as the new carrying value rather than reversing the next day.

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
