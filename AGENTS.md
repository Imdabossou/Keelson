# AGENTS.md

Multi-company cloud ERP. One Rust service (axum, sqlx 0.9) on PostgreSQL 17, plain JavaScript frontend in `web/` with no build step. UK and English only for now.

## Commands

- Lint: `cargo clippy --all-targets --locked -- -D warnings`
- Tests: `cargo test --locked -- --test-threads=4` against a throwaway PostgreSQL (setup in [BUILDING.md](BUILDING.md); a Unix socket avoids pool timeouts)
- Soak: `WALK_SEEDS=50 cargo test --test it soak -- --ignored`
- Browser: `tests/ui/smoke.cjs`, `tests/ui/forms.cjs` and `tests/ui/new_company.cjs` with playwright-core
- Ask Keelson, with a model engine running: `AI_URL=... AI_MODEL=... cargo run --bin ai-eval -- tests/ai/<file>.json` for `questions.json` (finding pages), `reports.json` (drafting reports), `drafts.json` and `drafts_holdout.json` (filling in forms)
- Architecture: [docs/architecture.md](docs/architecture.md); operations: [docs/operations.md](docs/operations.md)

## Rules that matter

- Branches: work on `development`; `main` only gets tested releases.
- `src/meta.rs` defines every screen. The API, UI, CSV and OpenAPI come from it; don't hand-write a second copy.
- Every posting goes through `gl::post`. Ledger rules are database triggers: unbalanced journals, closed periods and edits to posted entries are refused. Correct by reversing.
- Tenancy is forced PostgreSQL row level security with separate owner and app roles. Every table with a `tenant_id` needs forced RLS (a test checks), and composite foreign keys keep records inside their company.
- Migrations are append-only. Never edit one that has been released.
- New financial features go into the random walk (`tests/it/random_walk.rs`). `assert_books_balance` compares both the aging and the stored open balances with the ledger; keep both.
- Work out any payroll or tax figure by hand before trusting the code or the test.
- Never write HMRC file formats from memory. FPS and EPS are checked against HMRC's own schemas and rules in `tests/hmrc`, and each tax year needs the new pack.
- Outside services (Stripe, OpenID Connect, HMRC, bank feeds, shops, SMTP, mailboxes) are only ever called through the stand-ins in `tests/it/external.rs`. Never call the real services from tests.
- Test companies send nothing out, apart from invitations and password resets.
- Themes change appearance only: every piece of information, icon and status shows in every theme. The smoke test compares visible text between themes.
- A person proves who they are before their list of companies is shown.
- Never name another ERP in this repository.
- Ask Keelson never saves, posts, sends, approves or pays. It suggests pages, drafts reports and fills in forms that a person checks and creates. It is told only what that person could see or pick themselves, and references only short keys for records it was offered. Drafted forms are checked in `src/form_fill.rs` (`settle`); a wrong draft must carry a stop, so after changing the checks or prompts, run both draft files and keep "wrong and not stopped" at 0.
- Keep README.md short. Admin how-to goes in `docs/guide.md`, the full feature list in `docs/features.md`, test status and gaps in `docs/status.md`.

## Traps

- Rust tests can't see `web/app.js`. `the_web_app_at_least_parses` guards syntax, but walk new screens in a real browser too: tests have passed while a page printed "null".
- Over loopback TCP, the suite's thousands of short connections sometimes hit a port still closing and wait out the 30 s pool timeout. Use the Unix socket setup in BUILDING.md.
- If the dev PostgreSQL keeps its data on tmpfs, restarting it loses the roles. Recreate `ks_app`.
- `ENCRYPTION_KEY` is 64 hex characters. Health is `/healthz`, not under `/api`.
- Don't match the server with `pkill -f` or `ps | grep` from a shell; the pattern matches the shell itself. Use `pgrep -x keelson`.
- Dynamic SQL needs `AssertSqlSafe` in sqlx 0.9.
- `clippy --fix` rewrites `if let` into chains, so scripted edits must fail loudly when their text isn't found.
- Stock for binless items lives only in `stock_balances`, not `stock_locations`.
- Commit checks must catch a compile failure, not just failing tests.
