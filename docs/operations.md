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
the app so that it reapplies grants. Test a restore before you need one.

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
- The API has no general rate limit beyond sign-in. Add one at the proxy.
- Set a backup schedule and off-site copy.

## Connected services

- **Stripe:** create a product with a monthly price per plan, set the `STRIPE_*` settings, and add a webhook for `checkout.session.completed` and `customer.subscription.*` pointing at `/api/billing/webhook`.
- **Single sign-on:** set up per company under Settings. `PUBLIC_ORIGIN` must be set, as it is the redirect address.
- **HMRC:** register a developer application, set `HMRC_CLIENT_ID` and `HMRC_CLIENT_SECRET`, and add `/api/hmrc/callback` as its redirect. It uses the sandbox until `HMRC_API_BASE` is set to production, which HMRC only grants after approving the software.

## Payroll rates

Rates are data, under Payroll, Taxes and deductions. The UK rates load for 2026 to 2027 and do not update themselves: check and edit them each April.

## Health

`GET /healthz` returns 200 when the database is reachable. Logs go to stdout; set `RUST_LOG` to change detail.

## Year end

Income and expense accounts are not closed out. The balance sheet shows their running total as earnings to date.
Close each period under Financial periods, once its drafts are dealt with. Each new company gets periods for last
year, this year and next year; use Generate year for more.
