-- Moving money between a company's own bank accounts.
create table bank_transfers (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  from_bank_account_id uuid not null,
  to_bank_account_id uuid not null,
  date date not null,
  amount numeric(18,2) not null check (amount > 0),
  to_amount numeric(18,2) check (to_amount > 0),
  rate numeric(18,8),
  reference text,
  status text not null default 'draft' check (status in ('draft','released','void')),
  journal_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  check (from_bank_account_id <> to_bank_account_id),
  foreign key (tenant_id, from_bank_account_id) references bank_accounts(tenant_id, id),
  foreign key (tenant_id, to_bank_account_id) references bank_accounts(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

-- Interest on late payment, so the same days are never charged twice.
alter table business_accounts add column charge_interest boolean not null default false;
create table invoice_interest (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  invoice_id uuid not null,
  through date not null,
  amount numeric(18,2) not null,
  charge_invoice_id uuid not null,
  primary key (tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id),
  foreign key (tenant_id, charge_invoice_id) references invoices(tenant_id, id)
);

select ks_apply_rls();
