-- Service contracts: what a customer pays for on a schedule, for how long, and what they used on top.

create table contracts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  party_id uuid not null,
  description text,
  status text not null default 'draft' check (status in ('draft','active','ended','cancelled')),
  currency text not null references currencies(code),
  branch_id uuid,
  start_date date not null,
  end_date date,
  frequency text not null default 'monthly' check (frequency in ('monthly','quarterly','yearly')),
  billing text not null default 'advance' check (billing in ('advance','arrears')),
  auto_release boolean not null default false,
  defer_revenue boolean not null default false,
  auto_renew boolean not null default false,
  renewal_periods int not null default 12 check (renewal_periods > 0),
  uplift_percent numeric(7,4) not null default 0 check (uplift_percent >= 0),
  notice_days int not null default 30 check (notice_days >= 0),
  noticed_end date,
  billed_to date,
  next_bill_date date,
  last_error text,
  cancelled_on date,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, number),
  check (end_date is null or end_date >= start_date),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, branch_id) references branches(tenant_id, id)
);

create table contract_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  contract_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  description text,
  qty numeric(18,4) not null default 1 check (qty >= 0),
  unit_price numeric(18,4) not null default 0 check (unit_price >= 0),
  tax_code_id uuid,
  usage_price numeric(18,4) check (usage_price >= 0),
  included_usage numeric(18,4) not null default 0 check (included_usage >= 0),
  primary key (tenant_id, id),
  foreign key (tenant_id, contract_id) references contracts(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id)
);

-- One period is only ever billed once, however a run is interrupted or repeated.
create table contract_bills (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  contract_id uuid not null,
  period_start date not null,
  period_end date not null,
  invoice_id uuid,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, contract_id, period_start),
  foreign key (tenant_id, contract_id) references contracts(tenant_id, id) on delete cascade,
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id)
);

-- The fixed charges on a bill, as billed: what a cancellation later credits, whatever prices have become since.
create table contract_bill_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  bill_id uuid not null,
  description text not null,
  item_id uuid not null,
  tax_code_id uuid,
  net numeric(18,4) not null,
  primary key (tenant_id, id),
  foreign key (tenant_id, bill_id) references contract_bills(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);

create table contract_usage (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  contract_id uuid not null,
  item_id uuid not null,
  date date not null,
  qty numeric(18,4) not null check (qty > 0),
  notes text,
  bill_id uuid,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, contract_id) references contracts(tenant_id, id),
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, bill_id) references contract_bills(tenant_id, id)
);

-- What was agreed stays as agreed once a contract runs. Prices can change, and renewing moves the end date.
-- Unless told otherwise, a contract bills in the customer's currency, or the company's own.
create function ks_contract_currency() returns trigger language plpgsql as $$
begin
  if new.currency is null then
    select coalesce(b.currency, t.base_currency) into new.currency
    from tenants t left join business_accounts b on b.id = new.party_id where t.id = new.tenant_id;
  end if;
  return new;
end $$;
create trigger contract_currency before insert on contracts for each row execute function ks_contract_currency();

create function ks_contract_frozen() returns trigger language plpgsql as $$
begin
  if old.status <> 'draft' and (new.party_id, new.currency, new.start_date, new.frequency, new.billing)
       is distinct from (old.party_id, old.currency, old.start_date, old.frequency, old.billing) then
    raise exception 'Customer, currency, start and billing cannot change on a running contract. Cancel it and start another.' using errcode = 'KS005';
  end if;
  return new;
end $$;
create trigger contract_frozen before update on contracts for each row execute function ks_contract_frozen();

create function ks_usage_check() returns trigger language plpgsql as $$
declare st text; started date;
begin
  if tg_op <> 'INSERT' and old.bill_id is not null then
    raise exception 'That usage has been billed.' using errcode = 'KS005';
  end if;
  if tg_op = 'DELETE' then return old; end if;
  select status, start_date into st, started from contracts where id = new.contract_id;
  if st <> 'active' then
    raise exception 'Usage can only be recorded on a running contract.' using errcode = 'KS005';
  end if;
  if new.date < started then
    raise exception 'That date is before the contract started.' using errcode = 'KS005';
  end if;
  if not exists (select 1 from contract_lines l where l.contract_id = new.contract_id and l.item_id = new.item_id and l.usage_price is not null) then
    raise exception 'That item has no usage price on this contract.' using errcode = 'KS005';
  end if;
  return new;
end $$;
create trigger usage_check before insert or update or delete on contract_usage for each row execute function ks_usage_check();

select ks_apply_rls();
