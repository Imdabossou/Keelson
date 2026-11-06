-- Whether a company is the real thing or a place to try things out. Everything a test company does stays inside it:
-- it sends nothing to the outside world, and every screen says what it is.
alter table tenants add column kind text not null default 'production' check (kind in ('production', 'test'));
