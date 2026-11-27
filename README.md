# <img src="docs/icon.png" width="36" align="top" alt=""> Keelson

**A complete business system you can host yourself: accounts, stock, sales, purchasing, manufacturing, payroll and more.**

One small Rust service on PostgreSQL runs as many companies as you need, each kept completely separate. Use it in the browser on a desktop or phone.

> **Not yet used by a real business.** The accounting core is heavily tested, but check [what's tested and what isn't](docs/status.md) before relying on it, and take your accountant's advice before using it for statutory records.

![Dashboard, Harbour theme in dark](docs/screenshots/dashboard-dark.png)

## Features

- **Accounts that stay right**: the database itself refuses unbalanced postings and changes to closed periods, and every ledger reconciles to the penny
- **The whole business**: receivables, payables, bank, sales, purchasing, stock and warehouses, manufacturing, projects, construction, field service and CRM
- **UK payroll and tax**: PAYE, National Insurance, pensions, statutory pay, RTI files and VAT returns
- **65 built-in reports**, plus a report builder, dashboards and CSV export everywhere
- **Make it yours**: custom fields, workflows, rules, email templates, document layouts and themes
- **Many companies, each sealed off**, with test companies that never send anything out
- **Enterprise sign-in**: single sign-on, two-factor, LDAP and SCIM, and roles built page by page
- **An optional assistant** that runs on your own hardware: it finds pages, drafts reports and fills in forms for you to check, and never saves anything itself

[Everything Keelson does](docs/features.md), area by area.

<p>
  <img src="docs/screenshots/sales-order-dark.png" width="385" alt="Sales order">
  <img src="docs/screenshots/income-statement-light.png" width="385" alt="Income statement">
  <img src="docs/screenshots/invoices-light.png" width="385" alt="Invoices">
  <img src="docs/screenshots/themes-light.png" width="385" alt="Themes">
</p>

## Install

You need Docker with Compose.

```sh
cp .env.example .env     # then change the two passwords
docker compose up -d --build
```

Open <http://localhost:8080> and create your company. The [admin guide](docs/guide.md) covers settings, a demo company with a year of history, the assistant, the API and running it for other people.

## Licence

Free and open source under the [GNU AGPL v3 or later](LICENSE). The Harbour theme uses IBM Plex Sans, under the SIL Open Font License. Want to work on it? See [BUILDING.md](BUILDING.md).
