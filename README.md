# <img src="docs/icon.png" width="36" align="top" alt=""> Keelson

A multi-tenant cloud ERP: finance, inventory, sales, purchasing, manufacturing, payroll, projects, field service
and CRM, in one self-hostable Rust service backed by PostgreSQL.

**Version 1.** The accounting core is heavily tested, but this has not run a real business yet.
Check [what has not been tried for real](#checked-against-the-real-thing-and-not) and the [known gaps](#known-gaps)
before relying on it, and take your accountant's advice before using it for statutory records.

![Dashboard, Harbour theme in dark](docs/screenshots/dashboard-dark.png)

| | |
|---|---|
| ![Sales order](docs/screenshots/sales-order-dark.png) | ![Income statement](docs/screenshots/income-statement-light.png) |
| ![Invoices](docs/screenshots/invoices-light.png) | ![Balance sheet](docs/screenshots/balance-sheet-dark.png) |
| ![An invoice part paid](docs/screenshots/invoice-light.png) | ![Themes](docs/screenshots/themes-light.png) |

## What it does

| Area | Included |
|---|---|
| General ledger | Other ledgers for adjustments that never touch the real books, and balancing lines that keep each branch level. Chart of accounts, journals with draft, post and reverse, financial periods with close and reopen, budgets by financial year and month, an income statement set beside the same period last year or the period before, branch reporting, exchange rates, period-end revaluation of foreign currency balances. Cost centres on journals and bill or invoice lines, with an income statement for each. Allocations that split an account across others by fixed shares, once per period |
| Group | Reports across companies, translated into one currency with intercompany balances eliminated, and intercompany postings that land in both sets of books at once |
| Receivables | Customers, invoices, credit notes, payments, part payments, unapplied cash, credit limits, aging, statements, emailed invoices, card payment links. Early settlement discounts, write-offs, undoing a bounced or wrong settlement, credit hold, branded PDF invoices and statements, overdue letters by level. Retention held back from what is owed until released. Undo one settlement or all of them |
| Payables | Vendors, bills, a bill read from a photo, scan or PDF of the paper one (vendor matched by VAT number, email or name, with reference, dates and amounts, all marked to check, and the document attached), credit notes, credit notes, payments, aging, three-way match to receipts with price variance. Payment runs that pick what is due and take any discount, with bank files as CSV or ISO 20022 (pain.001), and undoing a payment. Retention on bills. New vendor bank details need a second person before any money goes there |
| Cash | Bank accounts, cash transactions with VAT taken out of what moved, a project and a cost centre, OFX, camt.053, MT940 and CSV statements, a push API and an open banking adapter for feeds, automatic matching, rules that book the rest with the same VAT, project and cost centre, reconciliation report. A 13 week cash forecast |
| Sales | Quotes with their own Q numbers, a valid-until date and a quotation PDF, sent, then accepted into an order, declined or reopened. Orders, partial shipments, drop shipping, invoicing what has shipped, customer returns, commissions, X12 and EDIFACT with trading partners, Shopify and WooCommerce orders. Price lists with quantity breaks and dates, customer discounts, blanket orders with call-offs, kits, shipment tracking numbers. Tracking sent back to Shopify or WooCommerce once an order has fully shipped. EDI files sent and collected over SFTP, HTTPS or signed AS2. Tracking sent for each shipment |
| Purchasing | Orders, partial receipts, goods received not invoiced, billing from receipts, landed cost, vendor returns. Requisitions with approval that become one order per vendor, raised by hand or from reorder points. Blanket orders |
| Inventory | Guided picking in walking order that checks every scan, a picking queue, put-away from receiving bins with a suggested shelf, and aisles. Stock, non-stock and service items, moving average, standard or FIFO cost, units of measure, multiple warehouses, bins, lots and serial numbers with expiry and full trace, transfers, automatic recosting of backdated movements. Stock counts and cycle counts, barcodes and a scan screen for lookups and counting, item variants, kits. Transfers with stock in transit on its own ledger account, pick waves that add up one walk round the shelves, a packing check by scanner, returns in any unit and of kits as their parts. Scanning by camera where the browser can, and counting and packing with no signal |
| Manufacturing | Output reported a lot at a time, each lot costed and in stock while the order stays open for the rest, and an order finished early at what was made. A schedule board showing each work center day by day, where an order is dragged to the day it should start, and a date an item could be promised for from stock, what is on order, and the time to make or buy the rest. Demand forecasts and a master schedule that plans production, cost to make rolled up through every level, where used, taking finished goods apart, and shifts and bank holidays in scheduling. Multi-level bills of material, routings, work centers, labour and overhead absorbed into stock, forward scheduling against capacity, material requirements planning. Units on bills of material, shop floor clocking with scrap, steps done by outside vendors with the cost owed from completion, and work centers that stand in for each other when scheduling. Engineering changes that replace a bill of material on approval and keep its past revisions. Scheduling every open order together, most urgent first and parts before what they go into, with a report of what will be late. Materials held at subcontractors, still on your books |
| People and time | Holiday requests and balances counted from the working week and UK bank holidays, irregular-hours accrual, timesheet approval, overtime, and hourly pay taken from approved time exactly once |
| Payroll | Gross to net with bands held as data, cumulative tax, payslips, posting and payment, pay groups paid on their own schedules. UK rates for 2026 to 2027 load with one click: PAYE tax codes, Scottish income tax, National Insurance, student and postgraduate loans, workplace pensions, statutory pay with reclaims, P32, P60, auto-enrolment report, RTI files. Every National Insurance letter, the annual method for directors, and pensions by net pay, relief at source or salary sacrifice. FPS and EPS sent to HMRC. Statutory pay earnings worked out from pay history with the service and earnings tests, auto-enrolment with letters, postponement and opt-out refunds, and directors appointed part way through the year. Apprenticeship Levy on the ledger, the P32 and the EPS |
| Projects | Projects, tasks, budgets, employees, time entry, billing time, profitability. Milestone billing, change orders that move the budget |
| Construction | Cost codes through to the ledger, budgets by code, committed cost from purchase orders, forecasts of final cost, rates per project, project templates, requests for information, submittals, a drawing log and daily site reports, alongside CIS and retentions |
| Field service | A drag-and-drop technicians' board, skills and licences with expiry that decide who can take a job, vehicles with MOT and service dates, service templates, and maintenance plans that raise jobs when due. Service orders, technician appointments with double-booking protection, equipment and warranty, parts from stock, invoicing |
| Customers and leads | Leads, conversion to customer, contacts, opportunities, pipeline, activities, quotes from opportunities, and a customer portal showing each customer only their own invoices, orders and service jobs. Support cases with due times by priority, raised by staff or through the portal. Campaigns with results and cost per lead, and email to members with an unsubscribe link |
| Finance processes | Approval rules by amount, where nobody approves their own and edits void an approval. Recurring invoices, bills and journals that raise themselves. Deferred revenue and prepaid costs released month by month. Expense claims. Approval chains with several steps, where two signatures have to come from two people |
| Fixed assets | Classes, straight line and reducing balance depreciation, disposal with gain or loss, transferring between classes, splitting, and other depreciation books alongside the ledger |
| Tax | Per-line tax, compound and multi-part taxes, reverse charge, zones that choose the code by customer and item category, VAT returns, filing with HMRC Making Tax Digital. Quarterly Income Tax updates for a sole trader, and HMRC's estimate of the tax so far. Boxes 2, 8 and 9 for Northern Ireland trade in goods with the EU, and the browser details HMRC asks for when filing |
| Currencies | Each currency's own decimal places: none for yen, three for dinars, as a transaction or base currency |
| Contracts | Service contracts billed monthly, quarterly or yearly, in advance or arrears, with usage over an allowance, spreading of revenue, reminders, renewal with a price rise, and cancelling with a credit for what is unused or a part bill |
| Other additions | Requests for quotation with quotes side by side, item substitutes, dated promotions, pro forma invoices, a company's own email wording, a knowledge base shared with the customer portal, manufacturing estimates that become quotes and bills of material, configured products, machine messages with hours and yield, a till with cash counting, and a day's route for each technician |
| Printing | Rules that print pick lists when an order is confirmed, however it arrived, along with shipments, pick waves and invoices. A print queue with retries, and a small agent beside the printers |
| Email | Any number of accounts on Microsoft 365, Google or SMTP, chosen by what's being sent. Templates that use fields from the record and what it points to, a variable list and preview, sending on a trigger, and a record of everything sent. Each template is sent formatted, written with headings, bold, italic, underline, lists and links, or by hand in its HTML with tables, web pictures and styles that set how things look, always carrying a plain text copy; or as plain text alone |
| Personal data | Find what is held on a person, hand over a copy, and erase it once financial records no longer have to be kept, including from the audit trail |
| Moving in | A financial year set per company, closing a year as one, a getting started list for new companies, and opening balances from an old system: customers, vendors, stock and the ledger, each file loading whole or not at all, with a difference that shows when the old books and the new agree |
| Keeping things tidy | Warnings when a record looks already on file, rules that assign new cases, leads and opportunities in turn, changing a field on many records at once, reasons on stock adjustments, write-offs and credit notes, and cover for approvers while away |
| Getting around | A menu of areas, each opening its pages as tiles, and only the pages a person's role can open, or every page in one list: each person's choice, or decided for everyone by the company. Every list and report exports to CSV for spreadsheets and pivot tables. A menu on every column of every list to sort it and filter it by a test of its kind (contains, starts with, equals, is between, is any of, and their opposites), and columns you can drag to the width you want on every table, including the lines inside a record, remembered for each person. The same menu and resizing on every other table, sorted and filtered where it stands. Acting on several records at once, what is connected to a record, and one box that finds any record you are allowed to see |
| Customising | Everything a company makes for itself is found together under Customise in the menu: its reports, dashboards, the page its invoices, quotations, order confirmations and purchase orders print on, home screen, themes, custom fields, email templates, workflows, approval rules, triggers, schedules and data imports and exports. Custom fields on any screen, with filtering and CSV. Dashboards of the company's own, any number of them, for everyone or one role: panels showing a single figure, a chart or a table from saved reports, each a quarter, a third, half or the full width, and each drawn for whoever is looking under their own rights. A report builder inside the app that works on any screen, the lines of any document or a prepared dataset, and can combine several of them by how they relate: columns worked out from others row by row or from their totals (a margin, an average price, a percentage), groups with subtotals, a printed page laid out by hand in the browser (headings, fields, lines, totals and the logo dragged to where they print), charts, pivots, questions asked when it runs, click through to the record, PDF, Excel and CSV, shared by role, and never showing more than the reader's role allows. Rules a company writes itself: when something happens to a document and a field meets a condition, stop it, raise a task or send an email. Workflows: stages and moves a company draws for a screen, with roles on the moves, and rules that can depend on the stage. Workflows are arranged on a drag-and-drop canvas |
| Reports | 65 built in, including trial balance, income statement, balance sheet, cash flow, general ledger, budget against actual, tax detail, aging, statements, bank reconciliation, stock valuation, lot trace, material requirements, work center load, payslips, sales analysis, project profitability, pipeline and asset register. All export to CSV and print |
| Looks | Harbour by default, Basic if you prefer plain, or your own: a theme maker with a live preview that won't save colours people can't read. Each theme has its own sign-in screen: Harbour's is a drifting sea in its own colours, and your own can use waves, a plain background or a picture. Themes change appearance only, so every status icon, late warning, link between records, payment meter and progress line is there in all of them, in light and dark |
| Several companies | Run as many as you need, each completely separate. Mark one as Test and it says so on every screen, and sends nothing to the outside world. Choose a company when you sign in, switch from the menu (a wave washes across carrying the company's name, so a switch is never missed), and decide who gets into which, with a different role in each. Copy a company into a test company in one step, to try changes on real data, leaving out bank and tax details, staff pay and personal details, files and connections |
| Users | Two kinds of people. Prove your company owns an email domain and everyone on it is managed: set up in advance, one by one, from a file or from an LDAP or Active Directory directory with roles decided by group, ready to sign in at once with a password, your single sign-on or their directory password, and yours to reset. Your identity provider can keep them up to date by itself over SCIM, such as Entra or Okta, or a directory can be brought across on a schedule. Anyone else is a guest, who joins by invitation with their access already decided and keeps their own account. Roles are built by choosing, area by area and page by page. Edit, switch off and delete people, reset passwords and two-factor, and manage invitations. Favourites that follow each person |
| Help | A guide beside every page, from the help button by its title, and a Help page to search and read them all. Each person sees the guides and links their role can use, and a test makes sure every page in the menu has one |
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

Open <http://localhost:8080> and start a free trial. For a company already filled with a year of history, and
something on every screen to try, from budgets and bank statements to a till, a pick wave and a VAT return:

```sh
docker compose exec app keelson seed-demo you@example.com 'choose-a-password'
```

A demo company made by an older version can be topped up with whatever its screens are missing, leaving everything
already there alone: `keelson demo-fill <company id>`, with the id from `keelson tenants`.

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
| `SELF_HOSTED` | Default `false`. Set `true` when running this for yourself: no plans, no trial and no limit on users |
| `TRUST_PROXY` | Default `false`. Turn on only behind a proxy that overwrites client address headers. A company's address limit needs it, and cannot be saved without it |
| `SMTP_URL`, `MAIL_FROM` | Optional email for confirmation, password resets, invitations and invoices |
| `ENCRYPTION_KEY` | 64 hex characters. Needed for two-factor sign-in, single sign-on, company mailboxes and HMRC. Keep it safe, and do not change it once in use |
| `STRIPE_*` | Optional subscription billing: secret key, webhook secret, and a price for each plan |
| `HMRC_*` | Optional VAT filing: client id and secret. Uses HMRC's sandbox unless `HMRC_API_BASE` is set |
| `GOCARDLESS_*` | Optional bank feeds. Statement files and the feed API work without it |
| `ALLOW_PRIVATE_URLS` | Default `false`. Lets single sign-on reach private network addresses. Only for closed deployments |
| `AI_URL`, `AI_KEY` | Optional Ask Keelson: the model engine's address and the key it wants. See below |

## Running it for yourself

The compose file sets `SELF_HOSTED=true`, so there are no plans, trial or limit on users, and no billing screens. It is small: the server used about 25 MB of memory in testing, and PostgreSQL is the larger part. To stop strangers creating companies on your server, set `ALLOW_SIGNUP=false` once yours exists.

## The assistant

Ask Keelson answers questions like "how do I pay a supplier?" in a panel beside any page, with links to the pages that
do it. It is off unless you add it, and it runs on your own machine: nothing is sent anywhere.

- **It can't change anything.** It never saves, posts, approves or deletes. It only suggests pages.
- **It only knows what each person may see.** It is told about the screens that person's role can open, and nothing
  else. It never sees records. The model has to answer with page ids from that list, and the server checks them again,
  so a wrong answer costs a click, never data.
- **It drafts reports, for people who may use them.** Asked for a table of figures ("show me sales by customer this
  month"), it sets up a custom report and offers a button to open it. The model is told only the names of the data and
  columns that person's role can use, and can only choose among them; it never sees a row or writes a query. The server
  builds the report from its choices, works out any dates itself, and runs it as that person through the same checks
  as a report built by hand. Nothing is saved unless they press Save.
- **Nothing is stored.** The audit trail notes that it was used, never what was asked.

To add it, run the setup script from the Keelson folder, then start as usual:

```sh
sh deploy/ai-setup.sh
docker compose up -d
```

The script finds the graphics card and picks the engine to match: llama.cpp with CUDA for NVIDIA (which needs the
[NVIDIA Container Toolkit](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html)),
or with Vulkan for AMD and Intel. It checks the card has 8 GB of memory, because the whole model has to sit on it:
Keelson never runs it on the processor, and the engine is set to refuse to load rather than spill over. It then writes
`COMPOSE_PROFILES`, `AI_URL` and a new `AI_KEY` into `.env`. The engine has no port of its own: only Keelson can reach
it, and it wants the key too. No model is downloaded yet. In Keelson, go to Administration, Assistant, download the
model and switch it on for the company. The file is checked against the one Keelson was tested with before it is used.

The model is Qwen3.5 9B, 5.6 GB, chosen against Qwen3.5 4B, Granite 4.2 8B and Ministral 3 8B on the 100 questions in
`tests/ai/questions.json`, run on an RX 7600M XT with `cargo run --bin ai-eval`:

| | Right page among its links | Right page first | Out of scope handled | Median answer |
|---|---|---|---|---|
| Qwen3.5 9B | 99% | 93% | 10 of 10 | 3.7 s |

All 33 of its layers, the context and the working space are on the card: 5.6 GB with an 8,192-token context, against
1,653 tokens for the largest prompt in testing; Keelson keeps prompts well under that whatever is asked. Only the
model's word table, used to read in the question, sits in system memory, as llama.cpp does for every model. The engine
frees the card after 15 minutes without a question and loads the model again on the next, which takes a few seconds.
Remove the model's file from the same page to get the space back. CUDA has been set up from llama.cpp's own image but
not yet tried on an NVIDIA card.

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
- **HMRC VAT**: the Making Tax Digital calls default to HMRC's sandbox. Going live needs HMRC to approve the software. Fraud prevention headers now include what the browser reports, but public port, multi-factor and vendor IP details are not sent, and HMRC has never checked any of them.
- **HMRC RTI**: the FPS and EPS pass HMRC's own 2026 to 2027 schemas and business rules, run in tests from the published technical pack, and the IRmark reproduces HMRC's worked example. The submission conversation follows HMRC's Document Submission Protocol, but has only met a stand-in. Going live needs a vendor ID from HMRC's Software Developers Support Team and passing their test service.
- **HMRC Income Tax**: a sole trader's quarterly updates, the businesses HMRC holds, the updates due and HMRC's tax estimate follow HMRC's published API definitions, and have only met a stand-in. HMRC's guide says it has closed production access for new 2026 to 2027 quarterly update software, so going live waits for a later year and HMRC's approval.
- **Bank feeds**: the GoCardless Bank Account Data adapter. Statement files (OFX, camt.053, MT940, CSV) are parsed from documented formats, but have only met sample files, so try your bank's.
- **Shopify and WooCommerce**: webhooks and order formats follow their documentation. Try with a development store.
- **EDI**: X12 and EDIFACT files are built to the standards' structure, not to any one trading partner's guide, which real partners always have. SFTP was tried both ways against a real OpenSSH server, and supports Ed25519 and ECDSA keys, not RSA, because the RSA library has an unfixed security advisory. AS2 signatures verify with OpenSSL, but no real AS2 partner has received one. AS2 messages are not encrypted, so they rely on HTTPS, and receipts are read but their signatures not checked. No VAN.
- **SMTP**: delivery through a real mail server.
- **Microsoft 365 and Google mailboxes**: sign-in and sending follow their published documents, against a stand-in. Try with a real app registration and a test mailbox.
- **Printers**: the agent ran real commands in tests, standing in for `lp`. It has not driven a physical printer.
- **Bank payment files**: pain.001.001.03 and the CSV are built from the published structure and have not been loaded into a real bank. Banks differ on what they accept, so send a small test run first.
- **Webhooks**: delivered, signed and retried against a local test receiver only.
- **Tracking to shops**: Shopify's fulfilment calls and WooCommerce's order calls follow their documentation, and have only met a stand-in.
- **Camera scanning**: needs a browser with barcode detection, such as Chrome on Android. It has not been tried on a real phone.
- **Installing the app**: the manifest and worker load in Chromium. Installing on a real phone has not been tried.
- **Browsers**: both browser tests, the full smoke test and a new company from sign-up to its VAT return, pass in Chromium, Firefox and WebKit, the engine inside Safari. Safari itself, on a Mac, iPhone or iPad, has not been tried.

## Accountant's checklist

Figures come from official sources, and match hand-worked examples, but **this is not recognised payroll software**. Have an accountant check these before relying on them:

- UK rates load for 2026 to 2027 from the GOV.UK tables, and do not update themselves. Rates and HMRC's file schemas for 2027 to 2028 need a later version, before 6 April 2027. The 3% employer and 5% employee pension split is the legal minimum as commonly stated, and worth confirming for your scheme.
- Net pay, relief at source and salary sacrifice are all built, on qualifying earnings at 5% and 3%. Relief at source deducts 4%, leaving the scheme to claim the rest. A pay run stops if salary sacrifice would take someone's pay below the minimum wage for their age and hours. The check uses contracted hours for a salary and hours paid for anyone by the hour, and the rates from April 2026. It does not know the apprentice rate, accommodation offsets or unpaid working time.
- Statutory pay works out average earnings from pay runs held here, so earnings from before someone's first run here are missed: enter those by hand. It checks service and earnings for maternity, paternity, adoption, shared parental, bereavement and sick pay, from GOV.UK's wording, not notice or evidence. A shared parental partner's conditions, overseas adoption and surrogacy are for you to check. Neonatal care pay is checked by hand, because GOV.UK's employer rules could not be found when this was built. Week limits are from memory of the rules, and editable.
- All National Insurance letters use GOV.UK's 2026 to 2027 tables, but nothing checks someone qualifies for a letter, or the time limits on Freeport and Investment Zone rates. Directors appointed part way through use the weeks left in the year, and only the annual method is built, not the alternative.
- Auto-enrolment assesses by age and pay, using 22 to 65, on the salary rather than each pay period. Letters are a plain starting point: The Pensions Regulator sets what they must say. Opt-out refunds go through the next pay run, and do not check when the scheme itself was told.
- Retention takes its share of the total including VAT, and the VAT is reported when the invoice is released. HMRC's rules on when VAT falls due on retentions may mean it should wait. Check this before using it for construction work.
- A customer return of a FIFO or serial item comes back at what the last matching shipment left at. Lots and serials do not carry their own cost.
- Time released on a project charges the job at the employee's cost rate and is set down as wages owed. The pay run covering that time clears it, so the same labour is not an expense twice, and a cost rate above actual pay shows as lower wages, not as a balance left owing. Time from before someone's first pay run here stays owed until a journal clears it.
- Apprenticeship Levy is 0.5% of pay on any letter but X, less the allowance by tax month, from GOV.UK. It does not leave out under-16s, and connected companies must share the allowance by hand under Settings.

## Known gaps

What a business moving from a mature ERP would still miss:

- **Real use.** No company has run on this. Features exist and tests pass, but nothing has met a year of someone's real, messy trading.
- **Other languages and countries.** English and the UK only, by choice for now. Other countries' returns can be worked out from the tax detail, but only UK VAT files directly, and payroll rates are UK only.
- **Construction Industry Scheme.** Deductions, return figures and statements are built. The return is not filed electronically: it has to be keyed into HMRC's service. Rates are 20% and 30% in the code, and deductions round to the penny because HMRC's guide states no other rule. An accountant should check this. Tax a customer holds back from the company as a subcontractor is recorded against the invoice and reported by tax month. A limited company can have it taken off the P32 and claimed on the EPS, which carries its Corporation Tax reference as HMRC requires; the journal that clears it from the ledger against PAYE, and any repayment claim, are still made by hand.
- **Income Tax for sole traders.** Quarterly updates for one self-employment business, worked out from the books on the accruals basis, with HMRC's estimate of the tax so far. Not built: property income, figures on the cash basis (HMRC's default for sole traders, so the business must tell HMRC it uses accruals), year-end adjustments and capital allowances, losses, and the final declaration, which other software or an agent must do. Which category each account counts in starts as a guess from its name, so check it.
- **Year-end accounts.** Keelson keeps the books a company's accounts are drawn from, but does not produce statutory accounts or a Corporation Tax return in the tagged (iXBRL) form Companies House and HMRC take. An accountant's year-end software does that from the trial balance.
- **Budgets.** One budget for each account and financial year, spread evenly or month by month. There are no versions or scenarios, and no budgets by branch or cost centre.
- **VAT cash accounting.** VAT follows payments, and retentions wait until the retained money is paid. Invoices not due in full within six months stay out of the scheme, and leaving it makes what is still waiting due. Not handled: the turnover limits, lease and hire purchase, invoices raised before the goods or service are supplied, and import VAT.
- **Holiday and hours.** Holiday pay for anyone paid by the hour uses their average over the latest year of pay, including all overtime, and a request is paid whole in the run its first day falls in. Whether overtime is regular is a judgement left to the company. Part-year shares follow GOV.UK's starter examples, and a leaver's final figure is a starting point to check. Overtime is marked on the time entry, keyed on the run, or worked out from timesheets past a weekly number of hours set on the employee. That line is one figure for a Monday to Sunday week: no daily limits, and no averaging over several weeks.
- **Ask Keelson.** Answers where to go and how, and drafts reports; it can't read figures or records out itself, and it only knows Keelson's own pages and the short guides in `docs/help`. A drafted report starts from one set of data and can bring in the records its rows point at (a customer's email on a list of orders); it doesn't add worked-out columns or lay out a printed page, reads only calendar periods, and can choose the wrong figure, so it must be checked before it is relied on. Scored on 100 written questions and 47 written report requests (`tests/ai`), which it was tuned against, not on real people's questions. Answers on the processor are slow.
- **Reading bills.** Done on the server with Tesseract and Poppler, so documents never leave it. It reads English and UK layouts, copies each line of the bill only when the lines come to the amount before tax it prints, and otherwise puts that amount on one line. Lines go on the account of the vendor's last bill, not matched to items or to a purchase order. It reads the first ten pages of a PDF or four of a scan. On a vendor statement, a figure in the credit column with a number but nothing saying what it is gets looked up in that vendor's credit notes and payments on file, and is kept as a line when neither knows it. It was tested on drawn sample bills, a clean scan and a blurred photo, not on a pile of real ones. Everything it fills in is marked for checking, and nothing is saved until a person creates the bill.
- **Printing.** The print agent has been tested with stand-in print commands, not real printers. Its PC needs a print command that takes a PDF: `lp` on Linux and macOS, and something like SumatraPDF on Windows.
- **Email accounts.** Sending from Microsoft 365 or Google follows their published API documents and has been tested against a stand-in, never a real account, and SMTP against a stand-in server without encryption. Live SMTP requires TLS and hasn't been tried. A company needs its own app registered with Microsoft or Google. Attachment size limits are the provider's, and a refusal shows as an error. Emails are formatted, with a plain copy inside, unless their template is set to plain text; emails with no template of the company's own are formatted. The editor uses the browser's own editing, checked in Chromium, Firefox and WebKit, not in Safari itself. Formatted emails carry the company's name, with its logo above when it has one, and Microsoft 365 takes the formatted copy alone. How the logo shows has been checked in the message itself, not in real mail programs. Someone asking for their own password reset gets it from their company's address if they belong to one company, and from the server's if they belong to several.
- **Personal data requests.** Erasing clears the structured details and any notes and attachments on the record, and wipes them from the audit trail. Free text elsewhere, such as an invoice line naming someone, can't be found automatically, so look through it by hand. Retention defaults to six years and is the company's call, and a backup still holds old data until it ages out. Whether a request must be honoured is a legal question this doesn't answer.
- **Stock analysis.** ABC and turnover count shipments, production and service use. Margin by item compares what was invoiced with what shipped in the same period, so an order spanning two periods can skew each.
- **Master schedule.** Orders count against the month they are wanted: a line's own date, else the order's, else the day it was placed. It plans every level: what has to be made needs its parts in the same month, down each bill of material to what is bought, with a date to order by where a vendor lead time is on file. Buckets are whole months, lot sizes and minimum order quantities are not applied, and a part is assumed to be needed in the month its parent is made, not earlier. Taking goods apart shares value by what the parts are worth on the books.
- **Guided picking.** A line picked from several bins leaves the bin choice to the release, which takes the soonest expiry first, so it can differ from the shelves walked. Lots stay exact. Cover from a contract doesn't change what a maintenance job costs: price or warranty it on the order.
- **Other ledgers and books.** A ledger holds adjustments, which the trial balance, income statement and balance sheet can each add in. They carry no branch or cost centre, and the other reports leave them out. Other depreciation books hold whatever rules a company enters, and UK capital allowances, which work by pools, aren't calculated. Balancing branches applies from when it's switched on, and doesn't go back over earlier journals.
- **Live connections.** HMRC, banks, shops, card payments and trading partners need accounts and approvals nobody has yet. See above for how far each has been tried.
- **Native apps.** It installs as an app, scans by camera and keeps counting and packing with no signal. A native Android app is planned once everything else is level. Only scans work offline.
- **Manufacturing.** A lot reported part way through takes its share of the work in step with how much of the order is done, so its cost is an estimate that the last lot trues up: lots from one order can carry different unit costs. Planning is greedy: most urgent first, not an optimal solution, and it does not move hours between orders to rescue a late one. The schedule board moves a whole order to start from a day, not one step on its own. A promise date counts all open demand as coming first, takes the shortest vendor lead time on file for anything to buy, and books nothing: it is an answer for today, not a reservation.
- **Workflows.** Stages sit beside a document's status, which still governs the books.
- **Access rules.** Field rules cover a screen's fields, its lines and the company's own added fields, in lists, forms, files and screen-based reports. They do not reach prepared reports, which have their own rights. Branch limits cover invoices, bills, orders, contracts, and whatever happens at a warehouse, bank account or project given a branch. They shut the ledger except an income statement for that branch, and there are no limits by customer group.
- **First versions.** Some newer features are simpler than a business might expect. Tills sell and refund only in the company's own currency. Undoing a till refund undoes all of it: the money, the credit note and the return, with the goods leaving stock again at today's cost. Machines book hours and scrap to an order, and one marked for it puts what it makes into stock a lot at a time. A count above what is left on the order books nothing and is kept with the reason, and a message is only recognised as a repeat when the sender gives it a reference. Routes use straight-line distances, not roads. Group reports take an investment out against the owned share of the other company's capital when both accounts are marked as between group companies. When the investment account says it holds what was paid for a group company, anything paid above that share shows as goodwill, and anything below as a gain in equity. It is worked from the capital marked as it stands today, so mark the reserves bought with the shares too. It is never written down or tested for impairment.
- **Size.** Tried with three years of a company with 200 customers, 28,800 invoices and their payments, and 3,600 bills, on one machine: lists, records, the dashboard and the everyday reports answer in half a second or less, a VAT return or a pay run for 50 people in well under that, and exporting every invoice takes about two seconds. Nothing bigger has been tried.
- **Certification.** No SOC 2, ISO 27001, or independent penetration test. The security review so far was by the same author as the code.

Backdated stock is corrected to cost of sales, even where the affected issue was a transfer or production. FIFO items take backdated receipts into the right place for future issues, but do not restate issues already made. Period-end revaluation stands as the new carrying value rather than reversing the next day. Group translation uses closing rates for both reports.

## Development

```sh
docker run -d --name ks-pg -e POSTGRES_USER=ks_owner -e POSTGRES_PASSWORD=devowner -e POSTGRES_DB=keelson \
  -p 127.0.0.1:55432:5432 postgres:17-alpine
docker exec ks-pg psql -U ks_owner -d keelson -c "create role ks_app login password 'devapp' nosuperuser nobypassrls"
cargo test -- --test-threads=4
```

The tests open and drop thousands of short connections. Over TCP on one machine, a new
connection now and then reuses a port whose last connection the server is still closing, and
waits out the 30 second pool timeout ("pool timed out while waiting for an open connection").
A Unix socket avoids that:

```sh
mkdir -p /tmp/ks-sock && chmod 777 /tmp/ks-sock
docker run -d --name ks-pg -v /tmp/ks-sock:/var/run/postgresql --network none \
  -e POSTGRES_USER=ks_owner -e POSTGRES_PASSWORD=devowner -e POSTGRES_DB=keelson postgres:17-alpine
docker exec ks-pg psql -U ks_owner -d keelson -c "create role ks_app login password 'devapp' nosuperuser nobypassrls"
export TEST_DATABASE_URL=postgres://ks_app:devapp@%2Ftmp%2Fks-sock/keelson
export TEST_DATABASE_ADMIN_URL=postgres://ks_owner:devowner@%2Ftmp%2Fks-sock/keelson
cargo test -- --test-threads=4
```

The tests can run again and again on the same database: each makes its own companies.

`tests/ui/smoke.cjs` drives real flows through a browser, using `playwright-core`. `tests/ui/new_company.cjs` takes a brand new company from sign-up to its first VAT return. Both run in Chromium by default; set `BROWSER=firefox` or `BROWSER=webkit` for the others. Playwright's WebKit needs the libraries of the Ubuntu release it was built for, so on other systems run it inside Playwright's own Docker image.

## Licence

Keelson is licensed under the [GNU AGPL, version 3 or later](LICENSE). You can use, change and host it,
including commercially. If you run a changed version for other people over a network, you must offer them your
source code. In plain words: it stays open for everyone.

Report security problems privately, as described in [SECURITY.md](SECURITY.md).

The Harbour theme uses IBM Plex Sans, under the SIL Open Font License: see [web/fonts/LICENSE.txt](web/fonts/LICENSE.txt).
