# Building Keelson

Keelson is one Rust service (axum, sqlx) on PostgreSQL 17, with a plain JavaScript frontend in `web/` and no build step. Every screen, its API, CSV and OpenAPI are generated from the definitions in `src/meta.rs`. Read [the architecture notes](docs/architecture.md) before adding a screen or module, and [the operations guide](docs/operations.md) for running it.

## Commands

```sh
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked -- --test-threads=4    # needs the PostgreSQL below
docker build -t keelson .
```

CI runs all three, plus the LDAP tests against a real OpenLDAP (`LDAP_TEST_URL`, seeded from `tests/ldap/seed.ldif`), HMRC's own schemas and rules in `tests/hmrc`, and the browser tests below. Payroll file tests need `libxml2-utils` and `xsltproc`; bill reading needs `tesseract-ocr` and `poppler-utils`.

## A test database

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

`tests/ui/smoke.cjs` drives real flows through a browser, using `playwright-core`. `tests/ui/new_company.cjs` takes a brand new company from sign-up to its first VAT return. `tests/ui/forms.cjs`, on a fresh demo company, covers what goes wrong in a hurry or on a slow line: pressing twice, fast typing, lost signal; it runs in Chromium only. The other two run in Chromium by default; set `BROWSER=firefox` or `BROWSER=webkit` for the others. Playwright's WebKit needs the libraries of the Ubuntu release it was built for, so on other systems run it inside Playwright's own Docker image.

A longer random-trading soak: `WALK_SEEDS=50 cargo test --test it soak -- --ignored`.
