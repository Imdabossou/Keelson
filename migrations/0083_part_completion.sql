-- A production order finished a part at a time: each lot of output is kept with what it cost, and a machine can
-- be trusted to report what it made.
create table production_outputs (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  order_id uuid not null,
  date date not null,
  good_qty numeric(18,4) not null check (good_qty >= 0),
  scrap_qty numeric(18,4) not null default 0 check (scrap_qty >= 0),
  material_cost numeric(18,4) not null default 0,
  labor_cost numeric(18,4) not null default 0,
  overhead_cost numeric(18,4) not null default 0,
  subcontract_cost numeric(18,4) not null default 0,
  total_cost numeric(18,4) not null default 0,
  journal_id uuid,
  machine_event_id uuid,
  created_at timestamptz not null default now(),
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, order_id) references production_orders(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id),
  foreign key (tenant_id, machine_event_id) references machine_events(tenant_id, id)
);
create index production_outputs_order on production_outputs (tenant_id, order_id);
select ks_apply_rls();

-- Orders finished before this have one output: all of it.
insert into production_outputs (tenant_id, order_id, date, good_qty, scrap_qty, material_cost, labor_cost, overhead_cost, subcontract_cost, total_cost, journal_id)
select tenant_id, id, date, coalesce(good_qty, qty), scrap_qty, coalesce(material_cost, 0), coalesce(labor_cost, 0), coalesce(overhead_cost, 0), coalesce(subcontract_cost, 0), coalesce(total_cost, 0), journal_id
from production_orders where status = 'completed';

alter table machines add column reports_output boolean not null default false;
-- A message sent twice is booked once, when the sender gives each one its own reference.
alter table machine_events add column ref text;
create unique index machine_events_ref on machine_events (tenant_id, machine_id, ref) where ref is not null;
