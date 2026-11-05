-- Moving in from another system: balances brought across on a chosen date.
alter table invoices add column opening boolean not null default false;
create table opening_batches (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  kind text not null check (kind in ('ledger','customers','vendors','stock')),
  date date not null,
  rows int not null,
  journal_id uuid,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);
alter table tenants add column setup_dismissed boolean not null default false;
select ks_apply_rls();
