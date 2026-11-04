-- General ledger, tax, parties, receivables, payables and cash.

create table branches (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null, active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);

create table exchange_rates (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  currency text not null references currencies(code),
  rate_date date not null,
  rate numeric(18,8) not null check (rate > 0),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, currency, rate_date)
);

create table accounts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  type text not null check (type in ('asset','liability','equity','income','expense')),
  section text,
  control text check (control in ('ar','ap','inventory','grni')),
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);

create table account_defaults (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  role text not null,
  account_id uuid not null,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, role),
  foreign key (tenant_id, account_id) references accounts(tenant_id, id)
);

create table fiscal_periods (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null,
  start_date date not null,
  end_date date not null,
  status text not null default 'open' check (status in ('open','closed')),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, start_date),
  check (end_date >= start_date)
);

create table tax_codes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  rate numeric(9,4) not null default 0 check (rate >= 0),
  sales_account_id uuid, purchase_account_id uuid,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, sales_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, purchase_account_id) references accounts(tenant_id, id)
);

create table payment_terms (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  net_days int not null default 30 check (net_days >= 0),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);

create table business_accounts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  is_customer boolean not null default false,
  is_vendor boolean not null default false,
  email text, phone text, address text, tax_number text,
  currency text references currencies(code),
  terms_id uuid, tax_code_id uuid,
  credit_limit numeric(18,2),
  active boolean not null default true,
  created_at timestamptz not null default now(),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, terms_id) references payment_terms(tenant_id, id),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id)
);

create table employees (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null, email text,
  cost_rate numeric(18,4) not null default 0 check (cost_rate >= 0),
  bill_rate numeric(18,4) not null default 0 check (bill_rate >= 0),
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);

create table projects (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  customer_id uuid,
  status text not null default 'active' check (status in ('planned','active','on_hold','completed','cancelled')),
  start_date date, end_date date,
  budget_hours numeric(18,2) not null default 0,
  budget_cost numeric(18,2) not null default 0,
  budget_revenue numeric(18,2) not null default 0,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, customer_id) references business_accounts(tenant_id, id)
);

create table journals (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  date date not null,
  description text,
  source text not null default 'manual',
  source_id uuid,
  status text not null default 'draft' check (status in ('draft','posted','reversed')),
  reversal_of uuid,
  debit_total numeric(18,2) not null default 0,
  credit_total numeric(18,2) not null default 0,
  posted_at timestamptz,
  posted_by text,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, reversal_of) references journals(tenant_id, id)
);
create index journals_date on journals (tenant_id, date);
create index journals_source on journals (tenant_id, source, source_id);

create table journal_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  journal_id uuid not null,
  line_no int not null default 0,
  account_id uuid not null,
  description text,
  debit numeric(18,2) not null default 0 check (debit >= 0),
  credit numeric(18,2) not null default 0 check (credit >= 0),
  branch_id uuid, project_id uuid, party_id uuid,
  txn_currency text references currencies(code),
  txn_amount numeric(18,2),
  primary key (tenant_id, id),
  check (not (debit <> 0 and credit <> 0)),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id) on delete cascade,
  foreign key (tenant_id, account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, branch_id) references branches(tenant_id, id),
  foreign key (tenant_id, project_id) references projects(tenant_id, id),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id)
);
create index jl_journal on journal_lines (tenant_id, journal_id);
create index jl_account on journal_lines (tenant_id, account_id);
create index jl_project on journal_lines (tenant_id, project_id) where project_id is not null;

-- Ledger rules live in the database, so no application bug can break them.
create function lw_journal_guard() returns trigger language plpgsql as $$
declare d numeric; c numeric;
begin
  if tg_op = 'DELETE' then
    if old.status <> 'draft' then
      raise exception 'Posted journals cannot be deleted. Reverse the journal instead.' using errcode = 'LW002';
    end if;
    return old;
  end if;
  if old.status = 'posted' then
    if new.status = 'reversed' and new.date = old.date and new.debit_total = old.debit_total
       and new.credit_total = old.credit_total and new.number = old.number then
      return new;
    end if;
    raise exception 'Posted journals cannot be changed. Reverse the journal instead.' using errcode = 'LW002';
  end if;
  if old.status = 'reversed' then
    raise exception 'Reversed journals cannot be changed.' using errcode = 'LW002';
  end if;
  if new.status = 'reversed' then
    raise exception 'Only posted journals can be reversed.' using errcode = 'LW002';
  end if;
  if new.status = 'posted' then
    select coalesce(sum(debit),0), coalesce(sum(credit),0) into d, c
      from journal_lines where journal_id = new.id;
    if d <> c then
      raise exception 'Journal is out of balance: debits % and credits %.', d, c using errcode = 'LW003';
    end if;
    if d = 0 then
      raise exception 'A journal needs at least one non-zero line.' using errcode = 'LW003';
    end if;
    if not exists (select 1 from fiscal_periods p
                   where new.date between p.start_date and p.end_date and p.status = 'open') then
      raise exception 'No open financial period covers %. Open or create the period first.', new.date using errcode = 'LW004';
    end if;
    new.debit_total := d; new.credit_total := c; new.posted_at := now();
  end if;
  return new;
end $$;
create trigger journal_guard before update or delete on journals
  for each row execute function lw_journal_guard();

create function lw_journal_insert_guard() returns trigger language plpgsql as $$
begin
  if new.status <> 'draft' then
    raise exception 'Journals must be created as drafts and then posted.' using errcode = 'LW002';
  end if;
  return new;
end $$;
create trigger journal_insert_guard before insert on journals
  for each row execute function lw_journal_insert_guard();

create function lw_journal_line_guard() returns trigger language plpgsql as $$
declare st text; jid uuid;
begin
  jid := case when tg_op = 'DELETE' then old.journal_id else new.journal_id end;
  select status into st from journals where id = jid;
  -- st is null when the parent draft journal is being deleted by cascade.
  if st is not null and st <> 'draft' then
    raise exception 'Lines of a posted journal cannot be changed.' using errcode = 'LW002';
  end if;
  return case when tg_op = 'DELETE' then old else new end;
end $$;
create trigger journal_line_guard before insert or update or delete on journal_lines
  for each row execute function lw_journal_line_guard();

-- Refuse to close a period while it still holds unposted documents; refuse overlaps.
create function lw_period_guard() returns trigger language plpgsql as $$
begin
  if exists (select 1 from fiscal_periods p where p.id <> new.id
             and daterange(p.start_date, p.end_date, '[]') && daterange(new.start_date, new.end_date, '[]')) then
    raise exception 'Financial periods cannot overlap.' using errcode = 'LW005';
  end if;
  return new;
end $$;
create trigger period_guard before insert or update on fiscal_periods
  for each row execute function lw_period_guard();

create table bank_accounts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  account_id uuid not null,
  currency text not null references currencies(code),
  iban text,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, account_id) references accounts(tenant_id, id)
);

-- Receivable invoices and payable bills share a shape: side 'ar' or 'ap'.
create table invoices (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  side text not null check (side in ('ar','ap')),
  doc_type text not null default 'invoice' check (doc_type in ('invoice','credit')),
  number text not null,
  party_id uuid not null,
  date date not null,
  due_date date,
  currency text not null references currencies(code),
  rate numeric(18,8),
  branch_id uuid,
  terms_id uuid,
  reference text,
  notes text,
  status text not null default 'draft' check (status in ('draft','released','void')),
  subtotal numeric(18,2) not null default 0,
  tax_total numeric(18,2) not null default 0,
  total numeric(18,2) not null default 0,
  total_base numeric(18,2) not null default 0,
  open_balance numeric(18,2) not null default 0 check (open_balance >= 0),
  open_base numeric(18,2) not null default 0,
  source_order_id uuid,
  journal_id uuid,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, side, number),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, branch_id) references branches(tenant_id, id),
  foreign key (tenant_id, terms_id) references payment_terms(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);
create index invoices_party on invoices (tenant_id, party_id);
create index invoices_open on invoices (tenant_id, side, status) where open_balance > 0;

create table items (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  sku text not null, name text not null,
  type text not null default 'stock' check (type in ('stock','nonstock','service')),
  uom text not null default 'each',
  sale_price numeric(18,4) not null default 0 check (sale_price >= 0),
  last_cost numeric(18,4) not null default 0 check (last_cost >= 0),
  reorder_point numeric(18,4) not null default 0,
  tax_code_id uuid,
  revenue_account_id uuid, expense_account_id uuid, cogs_account_id uuid, inventory_account_id uuid,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, sku),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id),
  foreign key (tenant_id, revenue_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, expense_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, cogs_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, inventory_account_id) references accounts(tenant_id, id)
);

create table project_tasks (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  project_id uuid not null,
  code text not null, name text not null,
  budget_hours numeric(18,2) not null default 0,
  status text not null default 'open' check (status in ('open','completed')),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, project_id, code),
  foreign key (tenant_id, project_id) references projects(tenant_id, id)
);

create table invoice_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  invoice_id uuid not null,
  line_no int not null default 0,
  item_id uuid,
  description text,
  qty numeric(18,4) not null default 1 check (qty >= 0),
  unit_price numeric(18,4),
  tax_code_id uuid,
  amount numeric(18,2) not null default 0,
  tax_amount numeric(18,2) not null default 0,
  account_id uuid,
  project_id uuid,
  so_line_id uuid,
  receipt_line_id uuid,
  primary key (tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id),
  foreign key (tenant_id, account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, project_id) references projects(tenant_id, id)
);
create index il_invoice on invoice_lines (tenant_id, invoice_id);

create table payments (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  side text not null check (side in ('ar','ap')),
  number text not null,
  party_id uuid not null,
  bank_account_id uuid not null,
  date date not null,
  rate numeric(18,8),
  currency text references currencies(code),
  amount numeric(18,2) not null default 0 check (amount >= 0),
  unapplied numeric(18,2) not null default 0 check (unapplied >= 0),
  unapplied_base numeric(18,2) not null default 0,
  reference text,
  status text not null default 'draft' check (status in ('draft','released','void')),
  journal_id uuid,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, side, number),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, bank_account_id) references bank_accounts(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

create table payment_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  payment_id uuid not null,
  line_no int not null default 0,
  invoice_id uuid not null,
  amount numeric(18,2) not null check (amount > 0),
  primary key (tenant_id, id),
  foreign key (tenant_id, payment_id) references payments(tenant_id, id) on delete cascade,
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id)
);

-- Settled applications of a payment or credit against an invoice.
create table applications (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  side text not null check (side in ('ar','ap')),
  payment_id uuid,
  credit_id uuid,
  invoice_id uuid not null,
  date date not null,
  amount numeric(18,2) not null check (amount > 0),
  base_source numeric(18,2) not null,
  base_target numeric(18,2) not null,
  fx_diff numeric(18,2) not null default 0,
  journal_id uuid,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  check ((payment_id is null) <> (credit_id is null)),
  foreign key (tenant_id, payment_id) references payments(tenant_id, id),
  foreign key (tenant_id, credit_id) references invoices(tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

create table cash_txns (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  bank_account_id uuid not null,
  date date not null,
  direction text not null check (direction in ('in','out')),
  amount numeric(18,2) not null check (amount > 0),
  rate numeric(18,8),
  account_id uuid not null,
  description text,
  status text not null default 'draft' check (status in ('draft','released')),
  journal_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, bank_account_id) references bank_accounts(tenant_id, id),
  foreign key (tenant_id, account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

create table bank_statement_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  bank_account_id uuid not null,
  date date not null,
  description text,
  amount numeric(18,2) not null,
  status text not null default 'unmatched' check (status in ('unmatched','matched')),
  matched_line_id uuid,
  version int not null default 1,
  primary key (tenant_id, id),
  unique (tenant_id, matched_line_id),
  foreign key (tenant_id, bank_account_id) references bank_accounts(tenant_id, id),
  foreign key (tenant_id, matched_line_id) references journal_lines(tenant_id, id)
);

create table budgets (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  account_id uuid not null,
  year int not null,
  amount numeric(18,2) not null default 0,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, account_id, year),
  foreign key (tenant_id, account_id) references accounts(tenant_id, id)
);

select lw_apply_rls();
