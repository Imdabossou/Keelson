# Operations

## Database roles

Two roles, on purpose:

- **Owner** (`DATABASE_ADMIN_URL`): runs migrations and operator commands.
- **Application** (`DATABASE_URL`): data access only. It must not be a superuser or have `BYPASSRLS`, or the server
  refuses to start, because that would switch off the wall between companies.

## Backups

Everything, including attachments, is in PostgreSQL.

```sh
docker compose exec -T db pg_dump -U lw_owner -Fc ledgerwright > ledgerwright-$(date +%F).dump
```

Restore into an empty database with `pg_restore -U lw_owner -d ledgerwright --no-owner --role=lw_owner`, then start
the app so that it reapplies grants. Test a restore before you need one.

## Upgrades

Back up, then `docker compose up -d --build`. Migrations run at start-up and are forward-only.

## Before going public

- Serve over HTTPS, with `SECURE_COOKIES=true` and `PUBLIC_ORIGIN` set.
- Set `TRUST_PROXY=true` only behind a proxy that overwrites client address headers, or attackers can spoof
  their address and dodge sign-in rate limits.
- Consider `ALLOW_SIGNUP=false` until you want strangers creating companies. Sign-up does not verify email yet.
- Set up `SMTP_URL` and `MAIL_FROM`, or users cannot reset their own passwords.
- Rate limits are per process and in memory. Running more than one instance divides their strength; put limits at the proxy too.
- The API has no general rate limit beyond sign-in. Add one at the proxy.
- Set a backup schedule and off-site copy.

## Health

`GET /healthz` returns 200 when the database is reachable. Logs go to stdout; set `RUST_LOG` to change detail.

## Year end

Income and expense accounts are not closed out. The balance sheet shows their running total as earnings to date.
Close each period under Financial periods, once its drafts are dealt with. Each new company gets periods for last
year, this year and next year; use Generate year for more.
