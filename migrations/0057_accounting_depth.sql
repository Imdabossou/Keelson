-- Other sets of books alongside the real one, keeping each branch level, and moving and splitting assets.
create table ledgers (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);
-- Kept apart from journals on purpose: nothing here can reach the company's own books or any report of them.
create table ledger_adjustments (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  ledger_id uuid not null,
  date date not null,
  description text,
  status text not null default 'draft' check (status in ('draft','posted','reversed')),
  reverses_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, ledger_id) references ledgers(tenant_id, id),
  foreign key (tenant_id, reverses_id) references ledger_adjustments(tenant_id, id)
);
create table ledger_adjustment_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  adjustment_id uuid not null,
  line_no int not null default 0,
  account_id uuid not null,
  description text,
  debit numeric(18,2) not null default 0 check (debit >= 0),
  credit numeric(18,2) not null default 0 check (credit >= 0),
  primary key (tenant_id, id),
  check (debit = 0 or credit = 0),
  foreign key (tenant_id, adjustment_id) references ledger_adjustments(tenant_id, id) on delete cascade,
  foreign key (tenant_id, account_id) references accounts(tenant_id, id)
);

alter table tenants add column balance_branches boolean not null default false;

alter table assets add column depreciated_through date;

-- A class holds the ledger accounts and cost is on them, so once charged these only change through a transfer or split.
create function ks_asset_guard() returns trigger language plpgsql as $$
begin
  if current_setting('app.asset_move', true) is distinct from 'on' and old.accumulated <> 0
     and (new.class_id is distinct from old.class_id or new.cost is distinct from old.cost) then
    raise exception 'This asset has been depreciated. Use Transfer to change its class, or Split to change its cost.' using errcode = 'KS005';
  end if;
  return new;
end $$;
create trigger asset_guard before update on assets for each row execute function ks_asset_guard();

create table asset_books (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);
create table asset_book_classes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  book_id uuid not null,
  class_id uuid not null,
  method text not null default 'reducing_balance' check (method in ('straight_line','reducing_balance')),
  useful_life_months int not null default 60 check (useful_life_months > 0),
  annual_rate numeric(9,4) not null default 0,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, book_id, class_id),
  foreign key (tenant_id, book_id) references asset_books(tenant_id, id),
  foreign key (tenant_id, class_id) references asset_classes(tenant_id, id)
);
create table asset_book_entries (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  book_id uuid not null,
  asset_id uuid not null,
  period_end date not null,
  amount numeric(18,2) not null,
  kind text not null default 'charge' check (kind in ('charge','split')),
  primary key (tenant_id, id),
  foreign key (tenant_id, book_id) references asset_books(tenant_id, id),
  foreign key (tenant_id, asset_id) references assets(tenant_id, id)
);
create index asset_book_entries_by on asset_book_entries (tenant_id, book_id, asset_id, period_end);
select ks_apply_rls();
