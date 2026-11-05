-- Price lists, discounts, credit hold, settlement terms, write-offs and supplier payment runs.

create table price_lists (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  currency text references currencies(code),
  valid_from date, valid_to date,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);

create table price_list_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  list_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  min_qty numeric(18,4) not null default 0 check (min_qty >= 0),
  price numeric(18,4) not null check (price >= 0),
  primary key (tenant_id, id),
  foreign key (tenant_id, list_id) references price_lists(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);
create index price_lookup on price_list_lines (tenant_id, list_id, item_id, min_qty desc);

alter table business_accounts
  add column price_list_id uuid,
  add column discount_percent numeric(9,4) not null default 0 check (discount_percent between 0 and 100),
  add column on_hold boolean not null default false,
  add column bank_name text,
  add column sort_code text,
  add column account_number text,
  add column iban text,
  add column bic text,
  add foreign key (tenant_id, price_list_id) references price_lists(tenant_id, id);

alter table sales_order_lines add column discount_percent numeric(9,4) check (discount_percent between 0 and 100);
alter table invoice_lines add column discount_percent numeric(9,4) check (discount_percent between 0 and 100);

alter table payment_terms
  add column discount_days int not null default 0 check (discount_days >= 0),
  add column discount_percent numeric(9,4) not null default 0 check (discount_percent between 0 and 100);

alter table invoices add column discount_date date, add column discount_amount numeric(18,4) not null default 0;
alter table payment_lines add column discount numeric(18,4) not null default 0 check (discount >= 0);

create table invoice_adjustments (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  invoice_id uuid not null,
  kind text not null check (kind in ('discount','write_off')),
  date date not null,
  amount numeric(18,4) not null check (amount > 0),
  base numeric(18,4) not null,
  journal_id uuid,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);
create index adjustments_invoice on invoice_adjustments (tenant_id, invoice_id);

create table payment_runs (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  bank_account_id uuid not null,
  date date not null,
  total numeric(18,4) not null default 0,
  status text not null default 'draft' check (status in ('draft','released')),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, bank_account_id) references bank_accounts(tenant_id, id)
);

create table payment_run_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  run_id uuid not null,
  line_no int not null default 0,
  invoice_id uuid not null,
  party_id uuid not null,
  amount numeric(18,4) not null check (amount > 0),
  discount numeric(18,4) not null default 0,
  payment_id uuid,
  primary key (tenant_id, id),
  foreign key (tenant_id, run_id) references payment_runs(tenant_id, id) on delete cascade,
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, payment_id) references payments(tenant_id, id)
);

select ks_apply_rls();

-- Undoing a settlement leaves the original in place and records the opposite, so past reports do not change.
alter table applications
  drop constraint applications_amount_check,
  add constraint applications_amount_check check (amount <> 0),
  add column reversed boolean not null default false,
  add column reverses_id uuid,
  add foreign key (tenant_id, reverses_id) references applications(tenant_id, id);
alter table invoice_adjustments
  drop constraint invoice_adjustments_amount_check,
  add constraint invoice_adjustments_amount_check check (amount <> 0),
  add column reversed boolean not null default false,
  add column payment_id uuid,
  add foreign key (tenant_id, payment_id) references payments(tenant_id, id);
