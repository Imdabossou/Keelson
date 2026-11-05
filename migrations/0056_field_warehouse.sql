-- Who can do a job and with what, planned maintenance, and walking the warehouse by scanner.
create table skills (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);
create table employee_skills (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  employee_id uuid not null,
  skill_id uuid not null,
  licence_no text,
  expires_on date,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, employee_id, skill_id),
  foreign key (tenant_id, employee_id) references employees(tenant_id, id),
  foreign key (tenant_id, skill_id) references skills(tenant_id, id)
);
alter table employees add column is_technician boolean not null default false;
create table vehicles (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  registration text not null,
  name text,
  mot_due date,
  service_due date,
  insurance_due date,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, registration)
);
alter table service_orders add column required_skill_id uuid, add foreign key (tenant_id, required_skill_id) references skills(tenant_id, id);
alter table service_appointments add column vehicle_id uuid, add foreign key (tenant_id, vehicle_id) references vehicles(tenant_id, id);

create or replace function ks_appointment_guard() returns trigger language plpgsql as $$
declare needed uuid; needed_name text;
begin
  perform 1 from employees where id = new.employee_id for update;
  if new.status <> 'cancelled' and exists (
    select 1 from service_appointments a where a.employee_id = new.employee_id and a.id <> new.id and a.status <> 'cancelled'
      and tstzrange(a.starts_at, a.ends_at) && tstzrange(new.starts_at, new.ends_at)) then
    raise exception 'That technician already has an appointment at this time.' using errcode = 'KS008';
  end if;
  if new.status <> 'cancelled' and new.vehicle_id is not null then
    perform 1 from vehicles where id = new.vehicle_id for update;
    if exists (select 1 from service_appointments a where a.vehicle_id = new.vehicle_id and a.id <> new.id and a.status <> 'cancelled'
        and tstzrange(a.starts_at, a.ends_at) && tstzrange(new.starts_at, new.ends_at)) then
      raise exception 'That vehicle is already out at this time.' using errcode = 'KS008';
    end if;
  end if;
  if new.status = 'scheduled' then
    select o.required_skill_id, s.name into needed, needed_name from service_orders o left join skills s on s.id = o.required_skill_id where o.id = new.order_id;
    if needed is not null and not exists (
      select 1 from employee_skills e where e.employee_id = new.employee_id and e.skill_id = needed and (e.expires_on is null or e.expires_on >= new.ends_at::date)) then
      raise exception 'This job needs %, and that technician doesn''t hold it on that date.', needed_name using errcode = 'KS008';
    end if;
  end if;
  return new;
end $$;

create table service_templates (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  description text,
  required_skill_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, required_skill_id) references skills(tenant_id, id)
);
create table service_template_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  template_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  qty numeric(18,4) not null default 1 check (qty > 0),
  primary key (tenant_id, id),
  foreign key (tenant_id, template_id) references service_templates(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);
create table maintenance_plans (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  equipment_id uuid not null,
  template_id uuid not null,
  contract_id uuid,
  warehouse_id uuid,
  every_months int not null check (every_months between 1 and 120),
  next_due date not null,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, equipment_id) references equipment(tenant_id, id),
  foreign key (tenant_id, template_id) references service_templates(tenant_id, id),
  foreign key (tenant_id, contract_id) references contracts(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id)
);

alter table bins
  add column aisle text,
  add column pick_seq int,
  add column receiving boolean not null default false;
alter table shipments add column picker_id uuid;
create table shipment_picks (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  shipment_id uuid not null,
  line_id uuid not null,
  item_id uuid not null,
  bin text not null default '',
  lot text not null default '',
  qty numeric(18,4) not null check (qty > 0),
  picked_by text,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, shipment_id) references shipments(tenant_id, id) on delete cascade,
  foreign key (tenant_id, line_id) references shipment_lines(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);
create table bin_moves (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  item_id uuid not null,
  warehouse_id uuid not null,
  from_bin text not null,
  to_bin text not null,
  lot text not null default '',
  qty numeric(18,4) not null check (qty > 0),
  moved_by text,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id)
);
select ks_apply_rls();
