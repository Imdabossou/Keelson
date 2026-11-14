-- The minimum wage by age, so pay given up for a pension can be checked against it, and the weekly hours
-- that decide when timesheet hours become overtime.
create table minimum_wages (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  from_age int not null check (from_age >= 0),
  hourly_rate numeric(18,4) not null check (hourly_rate > 0),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, from_age)
);
select ks_apply_rls();

-- Companies already on the UK rates get the figures for 2026 to 2027.
insert into minimum_wages (tenant_id, from_age, hourly_rate)
select p.tenant_id, v.a, v.r from payroll_rates p cross join (values (0, 8.00), (18, 10.85), (21, 12.71)) v(a, r) where p.code = 'PEN-SS';

alter table employees
  add column hours_per_week numeric(6,2) check (hours_per_week > 0),
  add column overtime_after numeric(6,2) check (overtime_after >= 0);
