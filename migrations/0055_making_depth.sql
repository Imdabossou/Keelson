-- Forecasts, shifts and taking finished goods back apart.
create table demand_forecasts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  item_id uuid not null,
  month date not null check (extract(day from month) = 1),
  qty numeric(18,4) not null check (qty >= 0),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, item_id, month),
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);
create table work_center_shifts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  work_center_id uuid not null,
  name text not null,
  weekday int not null check (weekday between 1 and 7),
  hours numeric(6,2) not null check (hours > 0 and hours <= 24),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, work_center_id, weekday, name),
  foreign key (tenant_id, work_center_id) references work_centers(tenant_id, id)
);
create table disassemblies (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  bom_id uuid not null,
  warehouse_id uuid not null,
  date date not null default current_date,
  qty numeric(18,4) not null check (qty > 0),
  value numeric(18,2),
  notes text,
  status text not null default 'draft' check (status in ('draft','released')),
  journal_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, bom_id) references boms(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);
select ks_apply_rls();
