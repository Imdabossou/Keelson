-- What it would cost to make something, before anyone has agreed to make it.
create table mfg_estimates (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  item_id uuid not null,
  party_id uuid,
  qty numeric(18,4) not null default 1 check (qty > 0),
  overhead_percent numeric(7,4) not null default 0 check (overhead_percent >= 0),
  markup_percent numeric(7,4) not null default 0 check (markup_percent >= 0),
  notes text,
  status text not null default 'draft' check (status in ('draft','quoted','lost')),
  sales_order_id uuid,
  bom_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, sales_order_id) references sales_orders(tenant_id, id),
  foreign key (tenant_id, bom_id) references boms(tenant_id, id)
);
create table mfg_estimate_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  estimate_id uuid not null,
  line_no int not null default 0,
  kind text not null default 'material' check (kind in ('material','labour','outside')),
  item_id uuid,
  work_center_id uuid,
  description text,
  qty numeric(18,4) not null check (qty > 0),
  unit_cost numeric(18,4) check (unit_cost >= 0),
  primary key (tenant_id, id),
  foreign key (tenant_id, estimate_id) references mfg_estimates(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, work_center_id) references work_centers(tenant_id, id)
);
create function ks_estimate_line() returns trigger language plpgsql as $$
begin
  if new.kind = 'material' and new.item_id is null then
    raise exception 'A material line needs an item.' using errcode = 'KS005';
  end if;
  if new.kind = 'labour' and new.work_center_id is null then
    raise exception 'A labour line needs a work centre.' using errcode = 'KS005';
  end if;
  if new.unit_cost is null then
    new.unit_cost := case new.kind
      when 'material' then (select last_cost from items where id = new.item_id)
      when 'labour' then (select labor_rate from work_centers where id = new.work_center_id)
    end;
  end if;
  new.unit_cost := coalesce(new.unit_cost, 0);
  return new;
end $$;
create trigger estimate_line before insert or update on mfg_estimate_lines for each row execute function ks_estimate_line();

-- Something sold with choices: one option for each feature, each adding to the price and perhaps to what goes in it.
create table configurators (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  item_id uuid not null,
  base_price numeric(18,4) not null default 0 check (base_price >= 0),
  base_bom_id uuid,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, base_bom_id) references boms(tenant_id, id)
);
create table configurator_options (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  configurator_id uuid not null,
  line_no int not null default 0,
  feature text not null,
  choice text not null,
  price_add numeric(18,4) not null default 0,
  component_id uuid,
  component_qty numeric(18,4) check (component_qty > 0),
  primary key (tenant_id, id), unique (tenant_id, configurator_id, feature, choice),
  foreign key (tenant_id, configurator_id) references configurators(tenant_id, id) on delete cascade,
  foreign key (tenant_id, component_id) references items(tenant_id, id)
);
alter table sales_order_lines add column configured_bom_id uuid, add foreign key (tenant_id, configured_bom_id) references boms(tenant_id, id);

-- What machines report for themselves.
create table machines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  work_center_id uuid,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, work_center_id) references work_centers(tenant_id, id)
);
create table machine_events (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  machine_id uuid not null,
  at timestamptz not null default now(),
  state text check (state in ('running','idle','fault')),
  good_qty numeric(18,4) not null default 0 check (good_qty >= 0),
  scrap_qty numeric(18,4) not null default 0 check (scrap_qty >= 0),
  reason text,
  primary key (tenant_id, id),
  foreign key (tenant_id, machine_id) references machines(tenant_id, id)
);
create index machine_events_at on machine_events (tenant_id, machine_id, at);

-- A till: where the cash goes, what it sells from, and who it sells to when nobody gives a name.
create table pos_registers (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  cash_account_id uuid not null,
  card_account_id uuid not null,
  warehouse_id uuid not null,
  customer_id uuid not null,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, cash_account_id) references bank_accounts(tenant_id, id),
  foreign key (tenant_id, card_account_id) references bank_accounts(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, customer_id) references business_accounts(tenant_id, id)
);
create table pos_sessions (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  register_id uuid not null,
  opened_at timestamptz not null default now(),
  closed_at timestamptz,
  opening_float numeric(18,2) not null default 0 check (opening_float >= 0),
  expected_cash numeric(18,2),
  counted_cash numeric(18,2),
  difference numeric(18,2),
  cash_txn_id uuid,
  status text not null default 'open' check (status in ('open','closed')),
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, register_id) references pos_registers(tenant_id, id),
  foreign key (tenant_id, cash_txn_id) references cash_txns(tenant_id, id)
);
create unique index one_open_session on pos_sessions (tenant_id, register_id) where status = 'open';
create table pos_sales (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  session_id uuid not null,
  invoice_id uuid not null,
  total numeric(18,2) not null,
  cash numeric(18,2) not null default 0,
  card numeric(18,2) not null default 0,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, session_id) references pos_sessions(tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id)
);

-- Where a customer is, for putting visits in a sensible order.
alter table business_accounts add column latitude numeric(9,6) check (latitude between -90 and 90), add column longitude numeric(9,6) check (longitude between -180 and 180);
alter table service_appointments add column route_stop int, add column route_km numeric(10,2);

select ks_apply_rls();
