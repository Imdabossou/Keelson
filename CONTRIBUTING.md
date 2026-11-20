# Contributing to Keelson

Thanks for helping! A few things to know first.

- **Bugs and ideas:** open an issue. For a wrong figure, give the steps that produce it and the figure you expected, with made-up data only. Never attach a real company's books or anyone's payroll.
- **Branches:** open pull requests against `development`. `main` only gets tested releases.
- **Checks:** `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked` and the Docker build must pass, along with the browser smoke tests. CI runs them all. See [BUILDING.md](BUILDING.md).
- **The books must balance.** Postings go through `gl::post`, never around the database's ledger rules. New financial features need tests, including a place in the random walk, and every ledger must still reconcile to the penny.
- **Companies stay apart.** New tables with a `tenant_id` need forced row level security. Never bypass it.
- **Migrations are append-only.** Add a new one; never change a released one.
- **Tax and payroll** must follow published official sources, with the working shown in the pull request. HMRC files must pass HMRC's own schemas.
- **Tests never call real outside services.** Use the stand-ins in `tests/it/external.rs`.
- **Licence:** contributions are accepted under the project's licence (AGPL-3.0-or-later). Third-party code must be AGPL-compatible.
- **Security issues:** please report them privately, see [SECURITY.md](SECURITY.md).
