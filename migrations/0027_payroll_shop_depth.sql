-- Statutory pay checks, auto-enrolment letters and opting out, and tracking per shipment.

alter table statutory_absences
  add column expected_date date,
  add column eligibility text,
  alter column average_weekly_earnings set default 0;

alter table employees
  add column pension_enrolled_on date,
  add column pension_postponed_until date,
  add column pension_opted_out_on date,
  add column pension_refund_due boolean not null default false;

create table pension_letters (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  employee_id uuid not null,
  kind text not null check (kind in ('enrolled','postponed','not_enrolled')),
  date date not null,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, employee_id) references employees(tenant_id, id)
);

alter table sales_order_lines add column external_line_id text;
alter table shop_fulfilments add column whole boolean not null default true, add column lines jsonb;

select ks_apply_rls();
