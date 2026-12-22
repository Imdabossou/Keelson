# Operations

## Database roles

Two roles, on purpose:

- **Owner** (`DATABASE_ADMIN_URL`): runs migrations and operator commands.
- **Application** (`DATABASE_URL`): data access only. It must not be a superuser or have `BYPASSRLS`, or the server
  refuses to start, because that would switch off the wall between companies.

## Backups

Everything, including attachments, is in PostgreSQL.

```sh
docker compose exec -T db pg_dump -U ks_owner -Fc keelson > keelson-$(date +%F).dump
```

Restore into an empty database with `pg_restore -U ks_owner -d keelson --no-owner --role=ks_owner`, then start
the app so that it reapplies grants. Test a restore before you need one. With compose, stop the app first:

```sh
docker compose stop app
docker compose exec -T db psql -U ks_owner -d postgres -c "drop database keelson" -c "create database keelson owner ks_owner"
docker compose exec -T db pg_restore -U ks_owner -d keelson --no-owner --role=ks_owner < keelson-2026-01-31.dump
docker compose start app
```

## Upgrades

Back up, then `docker compose up -d --build`. Migrations run at start-up and are forward-only.

## Before going public

- Serve over HTTPS, with `SECURE_COOKIES=true` and `PUBLIC_ORIGIN` set.
- Set `TRUST_PROXY=true` only behind a proxy that overwrites client address headers, or attackers can spoof
  their address and dodge sign-in rate limits.
- Consider `ALLOW_SIGNUP=false` until you want strangers creating companies.
- Set up `SMTP_URL` and `MAIL_FROM`, or users cannot reset their own passwords, and sign-ups are not confirmed by email.
- Set `ENCRYPTION_KEY` (`openssl rand -hex 32`), and back it up apart from the database. Without it, authenticator keys and single sign-on secrets in a backup cannot be read, which is the point; lose it and people must set them up again.
- Leave `ALLOW_PRIVATE_URLS` off. It stops a company's administrator pointing single sign-on at your internal network.
- Rate limits are per process and in memory. Running more than one instance divides their strength; put limits at the proxy too.
- Each sign-in or API token may make 1,200 requests a minute, set by `API_RATE_PER_MINUTE` (zero turns it off). Like sign-in limits, it is per process, so add a limit at the proxy too.
- Set a backup schedule and off-site copy.

## Connected services

- **Stripe:** create a product with a monthly price per plan, set the `STRIPE_*` settings, and add a webhook for `checkout.session.completed` and `customer.subscription.*` pointing at `/api/billing/webhook`.
- **Single sign-on:** set up per company under Settings. `PUBLIC_ORIGIN` must be set, as it is the redirect address.
- **Card payments on invoices:** each company enters its own Stripe keys under Settings, and adds the webhook shown there.
- **Bank feeds:** set `GOCARDLESS_SECRET_ID` and `GOCARDLESS_SECRET_KEY`. Anything else can push transactions to `/api/bank-feed/<bank account id>` with an API token.
- **Web shops:** add a connection, set its secret, and point the shop's order webhook at the path shown.
- **EDI:** add a partner, then paste or post files to Receive EDI file, or let them travel by SFTP, HTTPS or AS2: see EDI below.
- **HMRC:** register a developer application, set `HMRC_CLIENT_ID` and `HMRC_CLIENT_SECRET`, and add `/api/hmrc/callback` as its redirect. It uses the sandbox until `HMRC_API_BASE` is set to production, which HMRC only grants after approving the software.

## Address limits

A company can limit where its staff work from, under System monitor. The customer portal is not limited. The list can't be saved unless it includes the address of whoever is saving it, and it needs `TRUST_PROXY`, as the server otherwise can't see addresses. If a company does lock itself out, for example when its address changes, the database owner can clear it:

```sql
update tenants set allowed_ips = '{}' where id = '<company id>';
```

## Machine messages

A machine, or something watching it, posts to `/api/machines/events` with an API token whose user has manufacturing write rights: `{"machine":"SAW1","state":"running"}`, or counts with `good_qty` and `scrap_qty`. An `at` time can be sent if messages arrive late.

## Scheduled work

Recurring documents raise hourly while the server runs, using the owner connection to list companies. That connection must see every company: a superuser, or a role with `BYPASSRLS`. Whoever created a series must still have ledger posting rights, or it waits.

## Payroll rates

Rates are data, under Payroll, Taxes and deductions. The UK rates load for 2026 to 2027 and do not update themselves: check and edit them each April.

## Health

`GET /healthz` returns 200 when the database is reachable. Logs go to stdout; set `RUST_LOG` to change detail.

## Year end

Income and expense accounts are not closed out, so no closing journal is needed. The balance sheet splits what they add up to into profit from earlier years and profit this year, using the month set under Settings.
Use Close a year under Financial periods when a year is finished. It stops if a month has drafts or deferred amounts have not been recognised. Each new company gets periods for last
year, this year and next year; use Generate year for more.

## Background work

`keelson serve` runs two loops when it has the owner database connection (`DATABASE_ADMIN_URL`): recurring documents every hour, and webhook deliveries, EDI files, HMRC polling and tracking sent to shops every 30 seconds. Without that connection neither runs, and webhooks wait in the queue. Failed deliveries retry up to 8 times, waiting longer each time, then show as failed under Webhook deliveries. Several servers can run together: a delivery is claimed before it is sent.

## Campaign email

Needs SMTP and `PUBLIC_ORIGIN`, because each message carries an unsubscribe link. The company address under Settings is required, and printed in the footer. Whether a company may email a given person, under PECR and UK GDPR or their local law, is for that company: Keelson records who opted out, not who opted in.

## HMRC payroll submissions

`RTI_URL` defaults to HMRC's External Test Service, and messages say they are tests unless `RTI_LIVE=true`. `RTI_VENDOR_ID` is the ID HMRC's Software Developers Support Team issues; it is required to go live. Each company enters its own PAYE online user ID and password under Settings, stored encrypted. Each tax year needs that year's schemas: see `tests/hmrc/README.md`.

## EDI

Each partner is set to `manual`, `https`, `as2` or `sftp`. SFTP refuses any server whose key fingerprint does not match the one saved: use Read the server's key, then check it with the partner by another route. Partner addresses get the same `ALLOW_PRIVATE_URLS` check as any other address a company chooses.

## Print agents

Automatic printing needs one agent on a PC that can reach the printers and Keelson. Add it under Print agents, which shows its key once, then add its printers under the name that PC knows them by, and rules under Automatic printing.

```
cargo build --release --bin keelson-print-agent
KEELSON_URL=https://your.server KEELSON_PRINT_TOKEN=kpa_... ./keelson-print-agent
```

`PRINT_COMMAND` sets how a PDF is printed, with `{printer}`, `{copies}` and `{file}` filled in. The default on Linux and macOS is `lp -d {printer} -n {copies} {file}`. Windows has no default, so set one, such as SumatraPDF's `-print-to {printer} {file}`. No shell is involved. The agent refuses plain `http://` unless the server is on the same machine. Run it as a service so it restarts. Its key can only fetch jobs for its own printers, and replacing the key stops the old one straight away.

A job tries up to five times and then shows as failed in the print queue, with the reason, where it can be sent again.

## Email accounts

Administrators add accounts under Email accounts, and choose there which kind of email goes from which. Anything not chosen goes from the default account, and with no accounts at all, from the server's `SMTP_URL`. Set `ENCRYPTION_KEY` first. Microsoft and Google also need `PUBLIC_ORIGIN`, and the redirect address that the screen shows given to the provider.

- **Microsoft**: an app registration with the delegated `Mail.Send`, `User.Read` and `offline_access` permissions. Sign in as the mailbox itself, such as invoices@company.com. One app can serve several mailboxes.
- **Google**: a web OAuth client with the `gmail.send`, `openid` and `email` scopes.
- **SMTP**: the server name, port, user and password. Encryption is required: port 465 uses TLS from the start, and others must offer STARTTLS. Private addresses are refused unless `ALLOW_PRIVATE_URLS` is on.

A person asking for their own password reset gets it from the server's address, because nobody is signed in yet to say which company it is. If a chosen account can't send, the send fails with a message and shows under Emails sent. Mail never quietly goes from another address.

## Personal data requests

Administrators find a person under Settings. Erasing is refused until the company's retention period has passed since the person's latest financial record. Six years is the default. Backups still hold old data until they age out, so keep backups no longer than your policy says.

