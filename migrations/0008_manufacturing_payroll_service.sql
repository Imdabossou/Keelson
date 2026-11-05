-- Manufacturing depth, payroll and field service.

create table work_centers (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  labor_rate numeric(18,4) not null default 0 check (labor_rate >= 0),
  overhead_rate numeric(18,4) not null default 0 check (overhead_rate >= 0),
  hours_per_day numeric(8,2) not null default 8 check (hours_per_day > 0),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);

create table routing_steps (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  bom_id uuid not null,
  seq int not null default 10,
  work_center_id uuid not null,
  description text,
  setup_hours numeric(10,2) not null default 0 check (setup_hours >= 0),
  run_hours_per_unit numeric(10,4) not null default 0 check (run_hours_per_unit >= 0),
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, bom_id) references boms(tenant_id, id) on delete cascade,
  foreign key (tenant_id, work_center_id) references work_centers(tenant_id, id)
);

alter table production_orders
  add column parent_id uuid,
  add column material_cost numeric(18,4),
  add column labor_cost numeric(18,4),
  add column overhead_cost numeric(18,4),
  add column start_date date,
  add column end_date date,
  add foreign key (tenant_id, parent_id) references production_orders(tenant_id, id);

create table production_operations (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  order_id uuid not null,
  line_no int not null default 0,
  work_center_id uuid not null,
  description text,
  planned_hours numeric(10,2) not null default 0,
  actual_hours numeric(10,2),
  start_date date,
  end_date date,
  primary key (tenant_id, id),
  foreign key (tenant_id, order_id) references production_orders(tenant_id, id) on delete cascade,
  foreign key (tenant_id, work_center_id) references work_centers(tenant_id, id)
);

-- Hours booked on a work center by day, which is what forward scheduling fills up.
create table work_center_load (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  work_center_id uuid not null,
  operation_id uuid not null,
  date date not null,
  hours numeric(10,2) not null,
  primary key (tenant_id, id),
  foreign key (tenant_id, work_center_id) references work_centers(tenant_id, id),
  foreign key (tenant_id, operation_id) references production_operations(tenant_id, id) on delete cascade
);
create index load_by_day on work_center_load (tenant_id, work_center_id, date);

-- Payroll
alter table employees
  add column pay_basis text not null default 'salary' check (pay_basis in ('salary','hourly')),
  add column annual_salary numeric(18,4) not null default 0 check (annual_salary >= 0),
  add column hourly_wage numeric(18,4) not null default 0 check (hourly_wage >= 0),
  add column tax_code text,
  add column tax_reference text,
  add column payroll_active boolean not null default false;

create table payroll_rates (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  paid_by text not null default 'employee' check (paid_by in ('employee','employer')),
  method text not null default 'period_bands' check (method in ('period_bands','cumulative_bands')),
  allowance_annual numeric(18,4) not null default 0,
  expense_account_id uuid,
  liability_account_id uuid,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, expense_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, liability_account_id) references accounts(tenant_id, id)
);

create table payroll_rate_bands (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  rate_id uuid not null,
  line_no int not null default 0,
  from_annual numeric(18,4) not null default 0,
  to_annual numeric(18,4),
  rate numeric(9,4) not null,
  primary key (tenant_id, id),
  foreign key (tenant_id, rate_id) references payroll_rates(tenant_id, id) on delete cascade
);

create table pay_runs (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  tax_year_start date not null,
  period_no int not null check (period_no > 0),
  periods_per_year int not null default 12 check (periods_per_year in (12, 52, 26, 13)),
  pay_date date not null,
  bank_account_id uuid not null,
  gross numeric(18,4) not null default 0,
  deductions numeric(18,4) not null default 0,
  employer_cost numeric(18,4) not null default 0,
  net numeric(18,4) not null default 0,
  status text not null default 'draft' check (status in ('draft','released','paid')),
  journal_id uuid,
  payment_journal_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, bank_account_id) references bank_accounts(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id),
  foreign key (tenant_id, payment_journal_id) references journals(tenant_id, id)
);

create table pay_run_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  run_id uuid not null,
  line_no int not null default 0,
  employee_id uuid not null,
  hours numeric(10,2),
  extra_pay numeric(18,4) not null default 0,
  gross numeric(18,4) not null default 0,
  deductions numeric(18,4) not null default 0,
  employer_cost numeric(18,4) not null default 0,
  net numeric(18,4) not null default 0,
  primary key (tenant_id, id), unique (tenant_id, run_id, employee_id),
  foreign key (tenant_id, run_id) references pay_runs(tenant_id, id) on delete cascade,
  foreign key (tenant_id, employee_id) references employees(tenant_id, id)
);

create table pay_run_amounts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  line_id uuid not null,
  rate_id uuid not null,
  amount numeric(18,4) not null,
  primary key (tenant_id, id),
  foreign key (tenant_id, line_id) references pay_run_lines(tenant_id, id) on delete cascade,
  foreign key (tenant_id, rate_id) references payroll_rates(tenant_id, id)
);

-- Field service
create table equipment (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  customer_id uuid,
  serial_number text,
  location text,
  warranty_until date,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, customer_id) references business_accounts(tenant_id, id)
);

create table service_orders (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  party_id uuid not null,
  equipment_id uuid,
  date date not null,
  priority text not null default 'normal' check (priority in ('low','normal','high','urgent')),
  warehouse_id uuid,
  currency text not null references currencies(code),
  description text,
  resolution text,
  under_warranty boolean not null default false,
  status text not null default 'draft' check (status in ('draft','open','completed','invoiced','cancelled')),
  journal_id uuid,
  invoice_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, equipment_id) references equipment(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id)
);

create table service_order_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  order_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  description text,
  qty numeric(18,4) not null default 1 check (qty > 0),
  unit_price numeric(18,4),
  tax_code_id uuid,
  lots text,
  bin text,
  primary key (tenant_id, id),
  foreign key (tenant_id, order_id) references service_orders(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id)
);

create table service_appointments (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  order_id uuid not null,
  employee_id uuid not null,
  starts_at timestamptz not null,
  ends_at timestamptz not null,
  notes text,
  status text not null default 'scheduled' check (status in ('scheduled','done','cancelled')),
  version int not null default 1,
  primary key (tenant_id, id),
  check (ends_at > starts_at),
  foreign key (tenant_id, order_id) references service_orders(tenant_id, id) on delete cascade,
  foreign key (tenant_id, employee_id) references employees(tenant_id, id)
);
create index appointments_by_tech on service_appointments (tenant_id, employee_id, starts_at);

-- A technician cannot be in two places at once. Concurrent bookings queue on the employee row.
create function ks_appointment_guard() returns trigger language plpgsql as $$
begin
  perform 1 from employees where id = new.employee_id for update;
  if new.status <> 'cancelled' and exists (
    select 1 from service_appointments a where a.employee_id = new.employee_id and a.id <> new.id and a.status <> 'cancelled'
      and tstzrange(a.starts_at, a.ends_at) && tstzrange(new.starts_at, new.ends_at)) then
    raise exception 'That technician already has an appointment at this time.' using errcode = 'KS008';
  end if;
  return new;
end $$;
create trigger appointment_guard before insert or update on service_appointments
  for each row execute function ks_appointment_guard();

select ks_apply_rls();
