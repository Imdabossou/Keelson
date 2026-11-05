-- FIFO costing and units of measure.

alter table items drop constraint items_cost_method_check;
alter table items add constraint items_cost_method_check check (cost_method in ('average','standard','fifo'));

create table stock_layers (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  item_id uuid not null,
  warehouse_id uuid not null,
  date date not null,
  qty_left numeric(18,4) not null check (qty_left >= 0),
  value_left numeric(18,4) not null,
  created_at timestamptz not null default clock_timestamp(),
  primary key (tenant_id, id),
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id)
);
create index layers_open on stock_layers (tenant_id, item_id, warehouse_id, date, created_at) where qty_left > 0;

create table item_uoms (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  item_id uuid not null,
  uom text not null,
  factor numeric(18,6) not null check (factor > 0),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, item_id, uom),
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);

alter table sales_order_lines add column uom text, add column uom_factor numeric(18,6) not null default 1 check (uom_factor > 0);
alter table purchase_order_lines add column uom text, add column uom_factor numeric(18,6) not null default 1 check (uom_factor > 0);
alter table stock_doc_lines add column uom text;
alter table invoice_lines add column uom text;

select ks_apply_rls();
