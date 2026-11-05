-- Holiday, overtime, pay groups, timesheet approval and the company's working week.
alter table tenants
  add column holiday_year_month int not null default 1 check (holiday_year_month between 1 and 12),
  add column working_days int[] not null default '{1,2,3,4,5}',
  add column timesheet_approval boolean not null default false;

create table non_working_days (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  date date not null,
  name text not null,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, date)
);

create table pay_groups (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  periods_per_year int not null default 12 check (periods_per_year in (12, 52, 26, 13)),
  bank_account_id uuid,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, bank_account_id) references bank_accounts(tenant_id, id)
);

alter table employees
  add column pay_group_id uuid,
  add column holiday_basis text not null default 'fixed' check (holiday_basis in ('fixed','irregular')),
  add column holiday_days numeric(8,2) not null default 28 check (holiday_days >= 0),
  add column hours_per_day numeric(6,2) not null default 7.5 check (hours_per_day > 0),
  add column overtime_multiplier numeric(6,2) not null default 1 check (overtime_multiplier > 0),
  add column timesheets_from date,
  add foreign key (tenant_id, pay_group_id) references pay_groups(tenant_id, id);

alter table pay_runs
  add column pay_group_id uuid,
  add foreign key (tenant_id, pay_group_id) references pay_groups(tenant_id, id);

alter table pay_run_lines
  add column overtime_hours numeric(10,2) not null default 0 check (overtime_hours >= 0),
  add column timesheet_hours numeric(10,2) not null default 0,
  add column timesheet_overtime numeric(10,2) not null default 0,
  add column holiday_hours numeric(10,2) not null default 0,
  add column basic_pay numeric(18,4) not null default 0,
  add column overtime_pay numeric(18,4) not null default 0,
  add column holiday_pay numeric(18,4) not null default 0,
  add column holiday_accrued numeric(10,2) not null default 0;

alter table time_entries
  add column overtime boolean not null default false,
  add column rejected_reason text,
  add column pay_line_id uuid,
  add foreign key (tenant_id, pay_line_id) references pay_run_lines(tenant_id, id),
  drop constraint time_entries_status_check,
  add constraint time_entries_status_check check (status in ('draft','submitted','released','billed'));

create table holiday_requests (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  employee_id uuid not null,
  start_date date not null,
  end_date date not null,
  amount numeric(8,2) check (amount > 0),
  notes text,
  status text not null default 'requested' check (status in ('requested','approved','declined','cancelled')),
  pay_line_id uuid,
  version int not null default 1,
  primary key (tenant_id, id),
  check (end_date >= start_date),
  foreign key (tenant_id, employee_id) references employees(tenant_id, id),
  foreign key (tenant_id, pay_line_id) references pay_run_lines(tenant_id, id)
);

-- Carried over, bought, sold or corrected. Counted in the leave year its date falls in.
create table holiday_adjustments (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  employee_id uuid not null,
  date date not null,
  amount numeric(8,2) not null check (amount <> 0),
  reason text not null,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, employee_id) references employees(tenant_id, id)
);

select ks_apply_rls();
