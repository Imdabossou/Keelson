# Running Keelson

## Getting started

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
[the operations guide](operations.md) for backups, upgrades and hardening.

## The assistant

Ask Keelson answers questions like "how do I pay a supplier?" in a panel beside any page, with links to the pages that
do it. It is off unless you add it, and it runs on your own machine: nothing is sent anywhere.

- **It never saves anything.** It never saves, posts, sends, approves, pays or deletes. It suggests pages, drafts
  reports and fills in forms, and a person checks and saves each one themselves.
- **It only knows what each person may see.** It is told about the screens that person's role can open, and nothing
  else. It never sees records. The model has to answer with page ids from that list, and the server checks them again,
  so a wrong answer costs a click, never data.
- **It drafts reports, for people who may use them.** Asked for a table of figures ("show me sales by customer this
  month"), it sets up a custom report and offers a button to open it. The model is told only the names of the data and
  columns that person's role can use, and can only choose among them; it never sees a row or writes a query. The server
  builds the report from its choices, works out any dates itself, and runs it as that person through the same checks
  as a report built by hand. Nothing is saved unless they press Save.
- **It fills in forms, for people to check and create.** Asked to make something ("invoice Alder Street for two oak
  cabinets and a day's fitting", "BOM for the bench: 4 oak boards, 4 legs", "order 40 boards from Oakhanger"), it opens
  that screen's new form already filled in. It works on any screen the person may create records on, from invoices,
  quotes, orders and bills to bills of materials, works orders, timesheets, holidays, expenses, transfers, leads and
  cases; not on administration, payroll runs, bank accounts or anything that changes where money goes, and it never
  fills in bank details. It first picks the screen from those the person's role can create on, then fills it in from
  the records they could pick from that screen's own lists, found by the words they used. It answers with short keys
  that only stand for those records, so it never sees an id and can't name anything else.
- **Every draft is checked before it is shown.** A small model makes mistakes, so the server checks each draft against
  the words of the request and marks what it doubts. A **stop** keeps Create switched off until that field is changed
  or the person confirms it: a customer or item the request doesn't name, two records that fit the same words (Oak
  board, 2m or 3m), a near match standing in for something not found ("titanium hinges"), a price or quantity that
  isn't in the request, a £0 price, "no charge" with no price set, a vendor on a sales document, a new record named
  like one that already exists, or a date the words could read two ways. Dates are worked out by the server, not the
  model. What it filled in is marked on the form, and the person's own request is shown above it.
- **What is stored.** The audit trail notes that it was used, never what was asked. A record created from a draft keeps,
  in its own history, that Ask Keelson drafted it, the request it was drafted from and the stops the person confirmed.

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

Filling in forms was scored with `cargo run --bin ai-eval -- tests/ai/drafts.json`: 51 requests across 19 screens,
on made-up records chosen to be easy to mix up. The checks were tuned on those, then tried on 24 fresh requests in
`tests/ai/drafts_holdout.json`:

| | Draft right | Right, with a needless stop | Wrong but stopped | Wrong and not stopped | Median |
|---|---|---|---|---|---|
| Tuned set, 51 | 47 | 5 of the 47 | 4 | 0 | 5.8 s |
| Fresh set, 24 | 22 | 3 of the 22 | 2 | 0 | 5.4 s |

Its largest prompt was about 2,800 characters, around 1,000 tokens; a longer one has its least likely records dropped
until it fits well inside the context.

Run both after changing the checks, the prompts or the screens: a borderline request can flip either way.

All 33 of its layers, the context and the working space are on the card: 5.6 GB with an 8,192-token context, against
1,653 tokens for the largest prompt in testing; Keelson keeps prompts well under that whatever is asked. Only the
model's word table, used to read in the question, sits in system memory, as llama.cpp does for every model. The engine
frees the card after 15 minutes without a question and loads the model again on the next, which takes a few seconds.
Remove the model's file from the same page to get the space back. CUDA has been set up from llama.cpp's own image but
not yet tried on an NVIDIA card.

## API

Every screen is also an API. Create a token under Settings, then:

```sh
curl -H "Authorization: Bearer ks_..." https://your-host/api/r/customers
curl -H "Authorization: Bearer ks_..." -X POST https://your-host/api/r/ar_invoices/<id>/actions/release
```

`/api/openapi.json` describes every resource, action and report. It is generated from the same definitions as
the screens. Read [the architecture notes](architecture.md) to add a screen or module.
