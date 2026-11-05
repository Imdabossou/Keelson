-- Lots, serial numbers, bins, standard cost, landed cost, drop shipping, returns and backdated costing.

alter table items
  add column tracking text not null default 'none' check (tracking in ('none','lot','serial')),
  add column cost_method text not null default 'average' check (cost_method in ('average','standard')),
  add column std_cost numeric(18,4) not null default 0 check (std_cost >= 0);

alter table warehouses
  add column use_bins boolean not null default false,
  add column default_bin text;

create table bins (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  warehouse_id uuid not null,
  code text not null,
  description text,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, warehouse_id, code),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id)
);

-- Where stock physically is. Only kept for tracked items and for warehouses that use bins.
create table stock_locations (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  item_id uuid not null,
  warehouse_id uuid not null,
  bin text not null default '',
  lot text not null default '',
  qty numeric(18,4) not null default 0 check (qty >= 0),
  expires_on date,
  primary key (tenant_id, id), unique (tenant_id, item_id, warehouse_id, bin, lot),
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id)
);
create index stock_locations_lot on stock_locations (tenant_id, item_id, lot);

alter table stock_moves
  alter column created_at set default clock_timestamp(),
  add column adjusts_move_id uuid,
  add foreign key (tenant_id, adjusts_move_id) references stock_moves(tenant_id, id);

create table stock_move_lots (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  move_id uuid not null,
  bin text not null default '',
  lot text not null default '',
  qty numeric(18,4) not null,
  primary key (tenant_id, id),
  foreign key (tenant_id, move_id) references stock_moves(tenant_id, id)
);
create index move_lots_lot on stock_move_lots (tenant_id, lot);

alter table shipment_lines add column lots text, add column bin text;
alter table receipt_lines add column lots text, add column bin text, add column expires_on date;
alter table stock_doc_lines add column lots text, add column bin text, add column to_bin text, add column expires_on date;
alter table production_orders add column output_lot text, add column output_bin text;

-- These settings decide how existing stock is accounted for, so they only change while there is none.
create function ks_item_guard() returns trigger language plpgsql as $$
begin
  if (new.type, new.tracking, new.cost_method) is distinct from (old.type, old.tracking, old.cost_method)
     and exists (select 1 from stock_balances b where b.item_id = new.id and (b.qty <> 0 or b.value <> 0)) then
    raise exception 'This item has stock, so its type, tracking and costing method cannot change. Issue the stock first.' using errcode = 'KS007';
  end if;
  return new;
end $$;
create trigger item_guard before update on items for each row execute function ks_item_guard();

create function ks_warehouse_guard() returns trigger language plpgsql as $$
begin
  if new.use_bins is distinct from old.use_bins
     and exists (select 1 from stock_balances b where b.warehouse_id = new.id and b.qty <> 0) then
    raise exception 'This warehouse holds stock, so bins cannot be switched on or off. Move the stock first.' using errcode = 'KS007';
  end if;
  return new;
end $$;
create trigger warehouse_guard before update on warehouses for each row execute function ks_warehouse_guard();

-- Freight, duty and similar costs added to goods already received.
create table landed_costs (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  receipt_id uuid not null,
  date date not null,
  description text,
  amount numeric(18,4) not null check (amount > 0),
  method text not null default 'value' check (method in ('value','quantity')),
  status text not null default 'draft' check (status in ('draft','released')),
  journal_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, receipt_id) references receipts(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

-- Drop shipping: the vendor delivers straight to the customer.
alter table sales_order_lines
  add column drop_ship boolean not null default false,
  add column vendor_id uuid,
  add foreign key (tenant_id, vendor_id) references business_accounts(tenant_id, id);
alter table purchase_order_lines
  add column so_line_id uuid,
  add foreign key (tenant_id, so_line_id) references sales_order_lines(tenant_id, id);
alter table receipts alter column warehouse_id drop not null;

-- Returns
create table customer_returns (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  party_id uuid not null,
  warehouse_id uuid not null,
  date date not null,
  currency text not null references currencies(code),
  reason text,
  status text not null default 'draft' check (status in ('draft','released','credited')),
  journal_id uuid,
  credit_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id),
  foreign key (tenant_id, credit_id) references invoices(tenant_id, id)
);

create table customer_return_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  return_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  qty numeric(18,4) not null check (qty > 0),
  unit_price numeric(18,4),
  tax_code_id uuid,
  restock boolean not null default true,
  unit_cost numeric(18,4),
  value numeric(18,4),
  lots text,
  bin text,
  primary key (tenant_id, id),
  foreign key (tenant_id, return_id) references customer_returns(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id)
);

create table vendor_returns (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  party_id uuid not null,
  warehouse_id uuid not null,
  date date not null,
  reason text,
  status text not null default 'draft' check (status in ('draft','released','credited')),
  journal_id uuid,
  credit_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id),
  foreign key (tenant_id, credit_id) references invoices(tenant_id, id)
);

create table vendor_return_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  return_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  qty numeric(18,4) not null check (qty > 0),
  unit_price numeric(18,4) not null default 0,
  tax_code_id uuid,
  value numeric(18,4),
  lots text,
  bin text,
  primary key (tenant_id, id),
  foreign key (tenant_id, return_id) references vendor_returns(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id)
);

select ks_apply_rls();
