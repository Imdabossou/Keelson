# Architecture

One Rust binary (axum, sqlx) serves the API and an embedded web client. PostgreSQL holds everything.

```
src/meta.rs        Every screen: fields, lines, actions, reports. The single source of truth.
src/crud.rs        Generic list, read, create, update, delete, CSV, notes, driven by meta.
src/actions.rs     Workflow buttons, dispatched by resource and action name.
src/gl.rs          The posting engine. Every financial effect goes through gl::post.
src/subledger.rs   Receivables and payables: one implementation, two sides.
src/orders.rs      Sales and purchase flows.
src/stock.rs       Stock ledger, costing, lots, serials, bins, backdated recosting.
src/payroll.rs     Gross to net, posting and payment.
src/rti.rs         RTI files and the UK tax calendar.
src/processes.rs   Approvals, recurring documents, deferrals, expense claims, commissions.
src/designer.rs    Report builder. Whitelisted datasets and screens only, never SQL from a request.
src/bankfiles.rs   Statement formats, feeds and bank rules.
src/pay.rs         Card payments on invoices, through a company's own Stripe account.
src/edi.rs         X12 and EDIFACT.
src/shop.rs        Shopify and WooCommerce orders.
src/group.rs       Group reports and intercompany postings.
src/sso.rs         OpenID Connect. Sessions from it stay locked to one company.
src/billing.rs     Stripe checkout and signed webhooks.
src/portal.rs      What a customer can see. Every query filters on their customer.
src/hmrc.rs        VAT filing with Making Tax Digital.
src/net.rs         Guards requests to addresses customers configure.
src/secrets.rs     Encryption for secrets that must be read back.
src/totp.rs        Authenticator codes.
src/calc.rs        Pure financial calculations, unit tested.
src/reports.rs     Reports return columns and rows, so the UI and CSV are generic.
src/ctx.rs         Who is calling, and their permissions.
src/db.rs          Migrations and tenant-scoped transactions.
web/app.js         The client: draws every screen from /api/meta. No build step.
migrations/        Schema, including the triggers that enforce the ledger rules.
tests/it/          End-to-end tests through the real router against real PostgreSQL.
```

## Request path

The `Ctx` extractor resolves a session cookie or API token to a user, company and permissions. A handler checks
a permission, then opens `ctx.begin()`: a transaction with `app.tenant_id` set. Row level security does the rest.
A request either commits entirely or leaves no trace.

## Adding a master data screen

1. Add a table in a new migration, with `tenant_id`, `id`, `version`, and composite foreign keys. End with
   `select ks_apply_rls();`.
2. Add a `Res` in `src/meta.rs`. The API, screen, CSV, OpenAPI and search all follow.

## Adding a workflow action

1. Add an `act(...)` to the resource in `src/meta.rs`, with its permission and any parameters.
2. Handle it in `actions::dispatch`. Lock the row, check its status, post through `gl::post`.
3. Add a test that ends with `assert_books_balance`, and add the operation to `tests/it/random_walk.rs`.

## Rules worth keeping

- SQL identifiers come only from `meta.rs`, never from a request. Values are always bound. Dynamic SQL is marked
  with `AssertSqlSafe` so it stays easy to audit.
- Record text reaches the page only through `textContent`, and the content security policy allows no inline scripts.
- Public webhooks act only after their signature checks out, and only through `ctx::system`, which refuses suspended or lapsed companies.
- Requests to any address a customer configures go through `net::safe_client`, which refuses private networks.
- Anything vouched for by one company's identity provider stays inside that company: see `SessionUser::need_full_session` and `need_group`.
- Lock before checking status, and lock rows in a consistent order.
- Anything financial must be reversible by a mirror entry, never by editing.
- Business rule failures return 422 with a sentence telling the user what to do next.

## Permissions

Permissions are `module.read`, `module.write` and `module.post`, with `module.*` and `*` as wildcards. Read sees,
write edits drafts and master data, post does anything that affects the books.

Roles can also carry `field:<screen>.<field>=none|view`. Hidden fields are taken out of records, lists, files and pickers in `crud.rs`, and filtering, sorting or searching on them is ignored so the value can't be worked out. Read-only fields are dropped from what is written. Screen datasets in the report builder follow the same rule, and refuse a saved report that uses a closed field. Line fields take a rule too. A saved line keeps whatever is not sent, so a line field the role cannot see is left as it was.

Reports shared with a role are limited by a row policy in the database (`shared_by_role`), so every route gets the same answer. Those who can write reports see them all, and what any report shows still depends on what its reader may read.

## Branch limits

A row in `branch_access` limits a person to branches. A restrictive row policy on invoices, sales orders, purchase orders and contracts enforces it, and documents with no branch stay visible. Warehouses, bank accounts and projects can have a branch too, and shipments, receipts, payments, cash entries and time follow theirs. The ledger is closed to these people in `ctx.rs`, because it covers the whole company, except an income statement cut to their branch. A question that really is about the whole company, such as a customer's credit limit, sets `app.all_branches` for just that query.

## Service contracts

`contract_bills` is unique per contract and period, so a period can't bill twice. Every charge is an ordinary invoice or credit note. A spread charge cancelled part way credits only unearned months: the deferral's total and months are cut to what was earned, and the credit goes against deferred revenue, not revenue.

## Hiding areas

`tenants.hidden_modules` only affects what the menus and home screen show, in `shownScreens` in `web/app.js`. Rights, the API and records are untouched. A screen that a visible area requires stays in the menu, so hiding Payables leaves Vendors while Purchasing is in use.

## Opening balances

Everything comes across through ordinary documents, each against the `opening_balances` account, on the date chosen. Open items keep their own reference and due date, carry no tax, and are marked `opening` so they stay off tax returns and out of automatic sending. The account comes to nothing when everything agrees.

## The till

A sale runs the normal documents in one transaction: order, shipment, invoice, payments. A preview does all of that and rolls back, which is how the customer sees a total with the right tax and offers. Closing posts any count difference as a cash entry against `cash_over_short`. A refund is a customer return, a credit note at what was paid, and `subledger::refund_credit`, which the aging and statement replay from `credit_refunds`.

## Settlements are never edited

`applications` and `invoice_adjustments` only grow. Undoing one adds its opposite with a negative amount and marks the original `reversed`, and reverses any journal. Aging as of a past date sums rows up to that date, so old reports do not move when something is undone later.

## Blanket order totals

`blanket_lines.called_qty` is kept by triggers on order lines and order status, not by application code, so an over-call is refused however it arrives. See `ks_blanket_refresh`.

## Outbound events

`webhooks::emit` runs inside the action's transaction and only inserts into `webhook_deliveries`, so a rolled back action announces nothing. Payloads hold the event, id, number, status and tracking, and no business figures: a receiver fetches details with its own API token. `X-Keelson-Signature` is `t=<unix>,v1=<hex HMAC-SHA256 of "t.body">`.

## The service worker

`web/sw.js` only ever stores the app's own files, and returns early for anything under `/api/`, so company data is never kept on a device.

## Bank details

`ks_bank_change` is a trigger on `business_accounts`: any change to sort code, account number, IBAN or BIC clears the confirmation and records who made it, so no code path can skip the second person. Payment runs and bank files both check it.

## Retention

Held amounts are `invoice_adjustments` of kind `retention`, posted to their own accounts. Undoing settlements skips them. `release_retention` reverses them, and aging for past dates still shows what was held then.

## Rates by National Insurance letter

`payroll_rates.ni_letters` says which letters a rate serves, and the bands are data. Rates that reduce pay (`reduces_pay`) run first, so tax and National Insurance never see the sacrificed amount, while pension contributions stay based on the salary agreed.

## RTI files

`rti::build_fps` writes XML with no whitespace and only canonical escaping, so the text written is already in C14N form and the IRmark is SHA-1 over it. A test proves that with `xmllint --c14n`, and `tests/it/rti.rs` runs HMRC's XSDs and rule stylesheets from `tests/hmrc` on every kind of employee, so CI needs `xmllint` and `xsltproc`. `the_rule_check_can_fail` exists because an earlier version of that check silently found nothing.

## Workflows

Stages live beside documents, in `workflow_positions`, and never touch a document's status or the ledger. `workflow::with_stage` adds `_stage` to what company rules see, which is how a stage can stop an action. A move fires rules for the event `enter:<stage>`.

## Offline scans

The scan screen queues scans in `localStorage` when the browser is offline. Each has an id, recorded in `scan_receipts` in the same transaction as the scan, so a resend after a lost answer counts once.

## Plant scheduling

`actions::schedule_plant` clears the bookings of open orders and places them again, most urgent first, depth first so an order's parts go before it, inheriting its urgency. Each step takes the earliest finish among its work center and any in the same group.

## Subcontractors

A warehouse with `subcontractor_id` is stock still on your books, at someone else's premises. Production orders can take components from it with `component_warehouse_id`. Shipments refuse it, and the stock feed to shops leaves it out.

## Print queue

Triggers on orders, shipments, waves and invoices queue jobs, so an order prints however it arrived: keyed, by EDI, from a shop or from the portal. The job is committed with the document, so a rolled back order prints nothing. Agents authenticate with their own hashed key through `app.lookup_hash`, and that key means nothing to the rest of the API. Jobs are claimed with `for update skip locked`.

## Erasing from the audit trail

`audit_log` stays append-only. The app role can only update its `before` and `after` columns, and a trigger allows that only when both become `{"erased": true}` and everything else is untouched. A test lists every column whose name suggests personal details, so a new one has to be considered.

## Paying from timesheets

Calculating a pay run reads unpaid time and holiday with row locks and changes nothing about them. Releasing recalculates and then stamps `pay_line_id`, so a recalculation can't double anything and two runs can't pay the same hours.

## Other ledgers

Adjustments live in their own tables, not in `journals`. Nothing that reads the real books can pick them up by accident, and the only report that adds them in is the one that asks for a ledger by name.

## Balancing branches

`gl::post` and manual posting add lines on the balancing account when a journal touches two or more branches and the company has asked for it. A journal with one branch, even with some lines untagged, has nobody else to owe.

## Moving assets

A trigger refuses editing the class or cost of a depreciated asset, because those live on ledger accounts. Transfer and split set `app.asset_move` for the length of their own update, and a split keeps `depreciated_through` so the new part doesn't start charging again from the day it was bought.

## Themes

A theme is colours, a font and how soft the corners are. It lives entirely in CSS variables and never decides what a screen shows: statuses, late warnings, links and progress are drawn the same way whichever theme is on, and the browser smoke test compares the visible text and icons between themes. `theme.js` runs before the first paint and always sets `data-theme` (light or dark, the person's choice) and `data-skin` (the company's theme). The included themes' colours exist in one place, `style.css`, keyed on those two attributes, so a preview is just an element carrying them, and the maker reads a theme's starting colours from a hidden element the same way. A company's own theme stores only 15 chosen colours per mode, checked on the server against `CHECKS` in `src/themes.rs`; the client shows the same rules live. `lookVars` in `app.js` works out the remaining variables and they are set through the CSSOM, which the content security policy allows. The last theme is remembered in the browser, which is why there is no flash on the next visit.

## How far an invoice has got

A released invoice's status stays `released` in the database and in the books. "Open", "Part paid", "Paid" and "Overdue" are worked out in `settlement()` in `app.js` from the balance, total and due date, for display only. The total at the top of the invoice and bill lists is the aged report's own total row (`reports::outstanding`), and branch limits apply to it as to any report.

## Several companies

Each company is sealed off by row level security, so there is no code path that has to remember to filter by company. A sign-in with several companies starts with none active: `finish_login` leaves `active_tenant_id` empty and every tenant route refuses until one is chosen, so nobody lands in production by default. A browser tab sends the company it is showing as `X-Company`, and `Ctx` refuses a request whose company no longer matches the session, so a tab left open can't write to a company switched to elsewhere. API tokens belong to one company and don't send it.

`tenants.kind` is production or test. A test company is marked on every screen, whatever the theme, and `tenants::is_test` stops anything leaving: email other than invitations and password resets, webhooks, EDI, web shop updates, HMRC filing and card payment links. A company whose kind can't be read counts as test, so a fault leaves something unsent rather than sent.

Access across companies (`src/tenants.rs`) never reaches past a company's own rules. For each company it builds a real `Ctx` for that person, with that company's roles, address limits and plan, and does the work through it. An administrator can only add someone already in a company they administer; anyone else needs an invitation, so a user's id alone is worth nothing.

## Copying a company

`src/company_copy.rs` copies a company into a new test company. Only the tables on `COPIED` travel, and `LEFT_OUT` names the rest; a test fails if a table is on neither, or if a copied column looks secret and isn't on `BLANKED`, so a new table or column has to be decided on before it can ship. Records keep their ids, which works because tables are keyed by company and id together, so links need no rewriting and the same id in two companies is two records.

It runs as the database owner in one repeatable read transaction, with triggers off, because rows are being placed as they are rather than created: closed period checks and the like would refuse them. That needs an owner allowed to set `session_replication_role`. The checks triggers would have done are done at the end instead: every foreign key in the copy leads somewhere, every table came across whole, and each ledger account adds up to what it does in the original. If any fails the transaction rolls back and nothing exists.

Because ids repeat between a company and its copy, a join on id alone no longer tells them apart, so row level security has to do it. People can see their own memberships in every company only before choosing one (`member_self`); inside a company, they see that company's rows and no others.

A copy can never be made production: it holds real customers from the day it was copied and would start sending to them. Deleting is for test companies only, and removes rows table by table for the same reason, as with triggers off foreign keys don't cascade.

## Managed people and guests

An account belongs to one person across every company they join, so what an administrator can do to it matters. `users.managed_by` marks an account as a company's own, and only ever happens on a domain that company has proved it owns: `domain_claims` holds each company's claim and its token, published as a TXT record and checked over DNS over HTTPS, and `managed_domains` holds the one company that won. On a self-hosted server, the person running it is trusted and the check is skipped. Public mail services can't be claimed, and addresses on a held domain can't sign themselves up.

Changes to an account (`identity::controls_account`) are allowed only to someone who administers every company that person is in. Otherwise resetting a password in one company would open another. An existing account is never turned into a managed one by adding it; it has to be invited.

`auth_source` says how someone signs in: `password`, `sso` or `ldap`. A directory person's password is checked by binding to the directory as them, and is never stored; an empty password is refused first, because directories treat that as an anonymous success. An import reads the directory again rather than trusting what the browser sent back, and the role comes from `ldap_role_maps`, the default, or what the administrator chose. Importing can be on request, or on a schedule (`identity::sync_due`).

## Roles

A role is a list of rights: `sales.read`, `sales.*`, `screen:items=view`, `report:ar_aging=none`, `field:employees.annual_salary=none`, `companies.create`, or `*`. People never see this form: the roles screen chooses them and saves them together. The server refuses a right that doesn't exist (`crud::check_rights`). Standard roles can't be deleted, and the one with `*` can't be narrowed or renamed.

## Keeping people up to date by themselves

A scheduled directory sync (`identity::sync_one`) runs with the other background work. New people need a role from a group or the default, or they wait to be brought in by hand. Only a group changes an existing person's role, so the default never undoes a role an administrator chose. It only switches back on those it switched off itself. Switching people off is opt-in, and a directory that returns nobody, or more than a quarter of people vanishing at once, changes nothing and says so, because that usually means a settings fault rather than people leaving.

SCIM 2.0 (`src/scim.rs`, at `/api/scim/v2`) lets an identity provider do the same. Its token is hashed, per company, and is what says which company a request is for, in a table with no `tenant_id` since it is read before any company is known. It acts through `ctx::system`, and only ever reaches people `managed_by` that company: not guests, not founders with their own accounts. People it adds sign in through single sign-on. A group mapped in `scim_role_maps` sets the role, and leaving the last mapped group drops someone to the usual role, so that removal from an administrators group takes the rights away; a role given by hand with no group involved stays. Handlers read the body as bytes, because providers send `application/scim+json`, and accept the differences between them, such as `Replace` with a capital and `"False"` as a word. Filters are `attribute eq "value"` only, which is what providers use.

## The order of a person's companies

`users.company_order` holds it, as it belongs to the person and not to any company. Ids in it that aren't theirs do nothing, because the list shown is still only their memberships.

