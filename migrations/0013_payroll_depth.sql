-- UK payroll detail: Scottish tax, student loans, pensions, statutory pay and RTI data.

alter table employees
  add column date_of_birth date,
  add column gender text check (gender in ('M','F')),
  add column address text,
  add column postcode text,
  add column start_date date,
  add column leave_date date,
  add column student_loan_plan text check (student_loan_plan in ('1','2','4','5')),
  add column postgraduate_loan boolean not null default false,
  add column pension_member boolean not null default false;

alter table payroll_rates
  add column applies_to text check (applies_to in ('scotland','plan_1','plan_2','plan_4','plan_5','postgraduate','pension')),
  add column round_down boolean not null default false,
  add column exact_limits boolean not null default false,
  add column pre_tax boolean not null default false;

alter table tenants
  add column paye_reference text,
  add column accounts_office_ref text,
  add column small_employer boolean not null default false,
  add column employment_allowance boolean not null default false;

create table statutory_rates (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  kind text not null check (kind in ('ssp','smp','spp','sap','shpp','spbp','sncp')),
  name text not null,
  weekly_rate numeric(18,4) not null,
  percent numeric(9,4) not null,
  first_weeks int not null default 0,
  max_weeks int not null,
  recoverable boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, kind)
);

create table statutory_absences (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  employee_id uuid not null,
  kind text not null check (kind in ('ssp','smp','spp','sap','shpp','spbp','sncp')),
  start_date date not null,
  end_date date not null,
  average_weekly_earnings numeric(18,4) not null check (average_weekly_earnings >= 0),
  days_per_week int not null default 5 check (days_per_week between 1 and 7),
  notes text,
  version int not null default 1,
  primary key (tenant_id, id),
  check (end_date >= start_date),
  foreign key (tenant_id, employee_id) references employees(tenant_id, id)
);

alter table pay_runs add column period_start date, add column period_end date;

alter table pay_run_lines
  add column statutory_pay numeric(18,4) not null default 0,
  add column taxable_pay numeric(18,4) not null default 0;

create table pay_run_statutory (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  line_id uuid not null,
  absence_id uuid not null,
  kind text not null,
  amount numeric(18,4) not null,
  primary key (tenant_id, id),
  foreign key (tenant_id, line_id) references pay_run_lines(tenant_id, id) on delete cascade,
  foreign key (tenant_id, absence_id) references statutory_absences(tenant_id, id)
);

select ks_apply_rls();
