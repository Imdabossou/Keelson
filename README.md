# <img src="docs/icon.png" width="36" align="top" alt=""> LedgerWright

A multi-tenant cloud ERP: general ledger, receivables, payables, cash, inventory, sales, purchasing,
projects, CRM, manufacturing and fixed assets, in one self-hostable Rust service backed by PostgreSQL.

**Early access.** The accounting core is heavily tested, but this has not run a real business yet.
Check [what is not built](#not-built-yet) before relying on it, and take your accountant's advice
before using it for statutory records.

![Dashboard, dark theme](docs/screenshots/dashboard-dark.png)

| | |
|---|---|
| ![Sales order](docs/screenshots/sales-order-dark.png) | ![Income statement](docs/screenshots/income-statement-light.png) |
| ![Invoices](docs/screenshots/invoices-light.png) | ![Balance sheet](docs/screenshots/balance-sheet-dark.png) |

## What it does

| Area | Included |
|---|---|
| General ledger | Chart of accounts, journals with draft, post and reverse, financial periods with close and reopen, budgets, branches as a reporting dimension, exchange rates |
| Receivables | Customers, invoices, credit notes, payments, part payments, unapplied cash, credit limits, aging, statements, emailed invoices |
| Payables | Vendors, bills, credit notes, payments, aging, three-way match to receipts with price variance |
| Cash | Bank accounts, cash transactions, statement import, automatic matching, reconciliation report |
| Sales | Quotes, orders, partial shipments, invoicing what has shipped |
| Purchasing | Orders, partial receipts, goods received not invoiced, billing from receipts |
| Inventory | Stock, non-stock and service items, multiple warehouses, moving average cost, receipts, issues, transfers, stock movements, reorder report |
| Projects | Projects, tasks, budgets, employees, time entry, billing time, profitability |
| Customers and leads | Leads, conversion to customer, contacts, opportunities, pipeline, activities, quotes from opportunities |
| Manufacturing | Bills of material, production orders that consume components and make finished goods at cost |
| Fixed assets | Classes, straight line and reducing balance depreciation, disposal with gain or loss |
| Tax | Tax codes per line, input and output accounts, tax summary |
| Reports | Trial balance, income statement, balance sheet, cash flow, general ledger, budget against actual, tax summary, aging, statements, bank reconciliation, stock valuation, sales analysis, project profitability, pipeline, asset register. All export to CSV and print |
| Platform | Many companies per user, invitations, built-in and custom roles, API tokens, REST API with an OpenAPI document, audit trail, notes and file attachments on every record, CSV import and export, whole-company data export, optimistic locking, light and dark themes, phone layouts |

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
docker compose exec app ledgerwright seed-demo you@example.com 'choose-a-password'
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
| `SMTP_URL`, `MAIL_FROM` | Optional email for password resets, invitations and invoices |

## Running it as a service

Sign-in, roles and limits are per company. Plans are in the `plans` table, and adding users is limited by
plan. A trial lasts 30 days and then the company becomes read-only: it can still see and export its data.
Operators manage companies from the command line:

```sh
ledgerwright tenants                         # every company, plan and user count
ledgerwright set-plan <company id> team      # also how a trial is converted
ledgerwright suspend <company id>            # and unsuspend
NEW_PASSWORD=... ledgerwright set-password person@example.com
```

Back up with `pg_dump`: everything, including attachments, is in the database. See
[the operations guide](docs/operations.md) for backups, upgrades and hardening.

## API

Every screen is also an API. Create a token under Settings, then:

```sh
curl -H "Authorization: Bearer lw_..." https://your-host/api/r/customers
curl -H "Authorization: Bearer lw_..." -X POST https://your-host/api/r/ar_invoices/<id>/actions/release
```

`/api/openapi.json` describes every resource, action and report. It is generated from the same definitions as
the screens. Read [the architecture notes](docs/architecture.md) to add a screen or module.

## Not built yet

Be aware of these before relying on it:

- **Payment collection.** Plans and limits are enforced, but nothing takes card payments. Plan changes are an operator command.
- **Payroll**, field service and a customer portal.
- **Period-end revaluation** of open foreign currency balances. Realised exchange differences are booked; unrealised ones are not.
- **Group consolidation** and intercompany postings. Companies are fully separate.
- **Landed cost, lot and serial tracking, standard costing, bins**, drop shipping and returns authorisation.
- **Multi-level manufacturing**: no routings, labour or overhead on production, or scheduling.
- **Tax filing.** Tax is calculated per line with one rate per code, and the summary is a starting point for a return. No e-filing, no Making Tax Digital, no compound or jurisdiction-based tax.
- **Two-factor sign-in and single sign-on**, and email verification at sign-up.
- **Backdated stock** uses the average cost at the moment of release, not at the document's date.
- **Currency decimal places** are always two, so yen and similar are not yet handled properly.

## Development

```sh
docker run -d --name lw-pg -e POSTGRES_USER=lw_owner -e POSTGRES_PASSWORD=devowner -e POSTGRES_DB=ledgerwright \
  -p 127.0.0.1:55432:5432 postgres:17-alpine
docker exec lw-pg psql -U lw_owner -d ledgerwright -c "create role lw_app login password 'devapp' nosuperuser nobypassrls"
cargo test -- --test-threads=4
```

`tests/ui/smoke.cjs` drives real flows through a browser, using `playwright-core`.

## Licence

LedgerWright is licensed under the [GNU AGPL, version 3 or later](LICENSE). You can use, change and host it,
including commercially. If you run a changed version for other people over a network, you must offer them your
source code. In plain words: it stays open for everyone.

Report security problems privately, as described in [SECURITY.md](SECURITY.md).
