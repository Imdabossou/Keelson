-- Approvals, recurring documents, deferred revenue and prepaid costs, expense claims and sales commissions.

create table approval_rules (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  resource text not null,
  min_amount numeric(18,4) not null default 0 check (min_amount >= 0),
  role_id uuid not null,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id),
  unique (tenant_id, resource, min_amount),
  foreign key (tenant_id, role_id) references roles(tenant_id, id)
);

create table approval_requests (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  entity text not null,
  entity_id uuid not null,
  doc_number text,
  action text not null,
  doc_version int not null,
  amount numeric(18,4) not null,
  role_id uuid not null,
  status text not null default 'pending' check (status in ('pending','approved','rejected','superseded')),
  requested_by uuid not null,
  requested_by_name text,
  decided_by_name text,
  decided_at timestamptz,
  comment text,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, role_id) references roles(tenant_id, id)
);
create index approval_entity on approval_requests (tenant_id, entity_id);

create table recurring_templates (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null,
  resource text not null check (resource in ('ar_invoices','ap_bills','journals')),
  source_id uuid not null,
  frequency text not null default 'monthly' check (frequency in ('weekly','monthly','quarterly','yearly')),
  anchor_day int not null default 1,
  next_date date not null,
  end_date date,
  auto_release boolean not null default false,
  active boolean not null default true,
  runs int not null default 0,
  last_error text,
  created_by uuid not null,
  version int not null default 1,
  primary key (tenant_id, id)
);

alter table invoice_lines add column defer_months int check (defer_months is null or defer_months between 1 and 600), add column defer_start date;

create table deferrals (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  side text not null check (side in ('ar','ap')),
  invoice_id uuid not null,
  description text,
  account_id uuid not null,
  project_id uuid,
  branch_id uuid,
  total_base numeric(18,4) not null,
  months int not null check (months > 0),
  start_date date not null,
  recognized numeric(18,4) not null default 0,
  months_done int not null default 0,
  status text not null default 'active' check (status in ('active','complete','cancelled')),
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id),
  foreign key (tenant_id, account_id) references accounts(tenant_id, id)
);

create table deferral_entries (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  deferral_id uuid not null,
  period_end date not null,
  amount numeric(18,4) not null,
  journal_id uuid,
  primary key (tenant_id, id), unique (tenant_id, deferral_id, period_end),
  foreign key (tenant_id, deferral_id) references deferrals(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

create table expense_claims (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  employee_id uuid not null,
  date date not null,
  notes text,
  subtotal numeric(18,4) not null default 0,
  tax_total numeric(18,4) not null default 0,
  total numeric(18,4) not null default 0,
  status text not null default 'draft' check (status in ('draft','released','paid')),
  journal_id uuid,
  payment_journal_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, employee_id) references employees(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id),
  foreign key (tenant_id, payment_journal_id) references journals(tenant_id, id)
);

create table expense_claim_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  claim_id uuid not null,
  line_no int not null default 0,
  spent_on date,
  account_id uuid not null,
  description text,
  amount numeric(18,4) not null check (amount > 0),
  tax_code_id uuid,
  tax_amount numeric(18,4) not null default 0,
  project_id uuid,
  primary key (tenant_id, id),
  foreign key (tenant_id, claim_id) references expense_claims(tenant_id, id) on delete cascade,
  foreign key (tenant_id, account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id),
  foreign key (tenant_id, project_id) references projects(tenant_id, id)
);

alter table invoice_tax_lines alter column invoice_id drop not null, add column expense_claim_id uuid,
  add foreign key (tenant_id, expense_claim_id) references expense_claims(tenant_id, id);

-- Commissions
alter table employees add column commission_rate numeric(9,4) not null default 0 check (commission_rate >= 0);
alter table business_accounts add column salesperson_id uuid, add foreign key (tenant_id, salesperson_id) references employees(tenant_id, id);
alter table sales_orders add column salesperson_id uuid, add foreign key (tenant_id, salesperson_id) references employees(tenant_id, id);
alter table invoices add column salesperson_id uuid, add foreign key (tenant_id, salesperson_id) references employees(tenant_id, id);

create table commission_entries (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  invoice_id uuid not null,
  employee_id uuid not null,
  date date not null,
  net_base numeric(18,4) not null,
  rate numeric(9,4) not null,
  amount numeric(18,4) not null,
  status text not null default 'accrued' check (status in ('accrued','paid')),
  payment_journal_id uuid,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id),
  foreign key (tenant_id, employee_id) references employees(tenant_id, id),
  foreign key (tenant_id, payment_journal_id) references journals(tenant_id, id)
);

select ks_apply_rls();
