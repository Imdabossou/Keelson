-- Inventory, sales, purchasing, projects, CRM, manufacturing and fixed assets.

create table warehouses (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null, address text,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);

create table stock_balances (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  item_id uuid not null,
  warehouse_id uuid not null,
  qty numeric(18,4) not null default 0 check (qty >= 0),
  value numeric(18,2) not null default 0,
  primary key (tenant_id, id), unique (tenant_id, item_id, warehouse_id),
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id)
);

create table stock_moves (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  item_id uuid not null,
  warehouse_id uuid not null,
  date date not null,
  qty numeric(18,4) not null,
  value numeric(18,2) not null,
  qty_after numeric(18,4) not null,
  value_after numeric(18,2) not null,
  source text not null,
  source_id uuid,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id)
);
create index moves_item on stock_moves (tenant_id, item_id, created_at);
create trigger moves_append_only before update or delete on stock_moves
  for each row when (pg_trigger_depth() = 0) execute function ks_append_only();

create table stock_docs (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  type text not null check (type in ('receipt','issue','transfer')),
  date date not null,
  warehouse_id uuid not null,
  to_warehouse_id uuid,
  offset_account_id uuid,
  notes text,
  status text not null default 'draft' check (status in ('draft','released')),
  journal_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, to_warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, offset_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

create table stock_doc_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  doc_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  qty numeric(18,4) not null check (qty > 0),
  unit_cost numeric(18,4),
  primary key (tenant_id, id),
  foreign key (tenant_id, doc_id) references stock_docs(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);

-- Sales
create table sales_orders (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  order_type text not null default 'order' check (order_type in ('quote','order')),
  party_id uuid not null,
  date date not null,
  currency text not null references currencies(code),
  warehouse_id uuid,
  branch_id uuid,
  project_id uuid,
  opportunity_id uuid,
  reference text,
  notes text,
  status text not null default 'draft' check (status in ('draft','open','closed','cancelled')),
  subtotal numeric(18,2) not null default 0,
  tax_total numeric(18,2) not null default 0,
  total numeric(18,2) not null default 0,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, branch_id) references branches(tenant_id, id),
  foreign key (tenant_id, project_id) references projects(tenant_id, id)
);

create table sales_order_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  order_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  description text,
  qty numeric(18,4) not null check (qty > 0),
  unit_price numeric(18,4),
  tax_code_id uuid,
  amount numeric(18,2) not null default 0,
  tax_amount numeric(18,2) not null default 0,
  shipped_qty numeric(18,4) not null default 0 check (shipped_qty >= 0),
  primary key (tenant_id, id),
  check (shipped_qty <= qty),
  foreign key (tenant_id, order_id) references sales_orders(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id)
);

create table shipments (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  order_id uuid not null,
  party_id uuid not null,
  warehouse_id uuid not null,
  date date not null,
  status text not null default 'draft' check (status in ('draft','released')),
  journal_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, order_id) references sales_orders(tenant_id, id),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

create table shipment_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  shipment_id uuid not null,
  line_no int not null default 0,
  order_line_id uuid not null,
  item_id uuid not null,
  qty numeric(18,4) not null check (qty > 0),
  value numeric(18,2),
  primary key (tenant_id, id),
  foreign key (tenant_id, shipment_id) references shipments(tenant_id, id) on delete cascade,
  foreign key (tenant_id, order_line_id) references sales_order_lines(tenant_id, id),
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);

-- Purchasing
create table purchase_orders (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  party_id uuid not null,
  date date not null,
  currency text not null references currencies(code),
  rate numeric(18,8),
  warehouse_id uuid,
  branch_id uuid,
  reference text,
  notes text,
  status text not null default 'draft' check (status in ('draft','open','closed','cancelled')),
  subtotal numeric(18,2) not null default 0,
  tax_total numeric(18,2) not null default 0,
  total numeric(18,2) not null default 0,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, branch_id) references branches(tenant_id, id)
);

create table purchase_order_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  order_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  description text,
  qty numeric(18,4) not null check (qty > 0),
  unit_price numeric(18,4),
  tax_code_id uuid,
  amount numeric(18,2) not null default 0,
  tax_amount numeric(18,2) not null default 0,
  received_qty numeric(18,4) not null default 0 check (received_qty >= 0),
  primary key (tenant_id, id),
  check (received_qty <= qty),
  foreign key (tenant_id, order_id) references purchase_orders(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id)
);

create table receipts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  order_id uuid not null,
  party_id uuid not null,
  warehouse_id uuid not null,
  date date not null,
  status text not null default 'draft' check (status in ('draft','released')),
  journal_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, order_id) references purchase_orders(tenant_id, id),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

create table receipt_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  receipt_id uuid not null,
  line_no int not null default 0,
  order_line_id uuid not null,
  item_id uuid not null,
  qty numeric(18,4) not null check (qty > 0),
  value numeric(18,2),
  billed_qty numeric(18,4) not null default 0 check (billed_qty >= 0),
  billed_value numeric(18,2) not null default 0,
  primary key (tenant_id, id),
  check (billed_qty <= qty),
  foreign key (tenant_id, receipt_id) references receipts(tenant_id, id) on delete cascade,
  foreign key (tenant_id, order_line_id) references purchase_order_lines(tenant_id, id),
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);

alter table invoice_lines
  add foreign key (tenant_id, so_line_id) references sales_order_lines(tenant_id, id),
  add foreign key (tenant_id, receipt_line_id) references receipt_lines(tenant_id, id);

-- Projects
create table time_entries (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  employee_id uuid not null,
  project_id uuid not null,
  task_id uuid,
  date date not null,
  hours numeric(8,2) not null check (hours > 0),
  billable boolean not null default true,
  notes text,
  status text not null default 'draft' check (status in ('draft','released','billed')),
  cost_amount numeric(18,2),
  bill_amount numeric(18,2),
  journal_id uuid,
  invoice_id uuid,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, employee_id) references employees(tenant_id, id),
  foreign key (tenant_id, project_id) references projects(tenant_id, id),
  foreign key (tenant_id, task_id) references project_tasks(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id)
);

-- CRM
create table leads (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null, company text, email text, phone text,
  source text,
  status text not null default 'new' check (status in ('new','contacted','qualified','converted','lost')),
  notes text,
  converted_account_id uuid,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, converted_account_id) references business_accounts(tenant_id, id)
);

create table contacts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  account_id uuid,
  name text not null, title text, email text, phone text,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, account_id) references business_accounts(tenant_id, id)
);

create table opportunities (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  name text not null,
  account_id uuid,
  lead_id uuid,
  stage text not null default 'prospect' check (stage in ('prospect','qualified','proposal','negotiation','won','lost')),
  amount numeric(18,2) not null default 0,
  probability int not null default 10 check (probability between 0 and 100),
  close_date date,
  notes text,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, account_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, lead_id) references leads(tenant_id, id)
);
alter table sales_orders add foreign key (tenant_id, opportunity_id) references opportunities(tenant_id, id);

create table activities (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  type text not null default 'task' check (type in ('task','call','email','meeting','note')),
  subject text not null,
  due_date date,
  done boolean not null default false,
  account_id uuid, lead_id uuid, opportunity_id uuid,
  notes text,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, account_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, lead_id) references leads(tenant_id, id),
  foreign key (tenant_id, opportunity_id) references opportunities(tenant_id, id)
);

-- Manufacturing
create table boms (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  item_id uuid not null,
  output_qty numeric(18,4) not null default 1 check (output_qty > 0),
  notes text,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);

create table bom_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  bom_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  qty numeric(18,4) not null check (qty > 0),
  primary key (tenant_id, id),
  foreign key (tenant_id, bom_id) references boms(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);

create table production_orders (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  bom_id uuid not null,
  qty numeric(18,4) not null check (qty > 0),
  warehouse_id uuid not null,
  date date not null,
  status text not null default 'draft' check (status in ('draft','completed','cancelled')),
  total_cost numeric(18,2),
  journal_id uuid,
  notes text,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, bom_id) references boms(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

-- Fixed assets
create table asset_classes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  method text not null default 'straight_line' check (method in ('straight_line','reducing_balance')),
  useful_life_months int not null default 60 check (useful_life_months > 0),
  annual_rate numeric(9,4) not null default 0,
  asset_account_id uuid not null,
  accumulated_account_id uuid not null,
  expense_account_id uuid not null,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, asset_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, accumulated_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, expense_account_id) references accounts(tenant_id, id)
);

create table assets (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  class_id uuid not null,
  acquired_on date not null,
  cost numeric(18,2) not null check (cost >= 0),
  salvage numeric(18,2) not null default 0 check (salvage >= 0),
  accumulated numeric(18,2) not null default 0,
  status text not null default 'active' check (status in ('active','fully_depreciated','disposed')),
  disposed_on date,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, class_id) references asset_classes(tenant_id, id)
);

create table depreciation_entries (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  asset_id uuid not null,
  period_end date not null,
  amount numeric(18,2) not null,
  journal_id uuid,
  primary key (tenant_id, id), unique (tenant_id, asset_id, period_end),
  foreign key (tenant_id, asset_id) references assets(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

select ks_apply_rls();
