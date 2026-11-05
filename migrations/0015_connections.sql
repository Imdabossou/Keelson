-- Bank files and feeds, card payments on invoices, EDI and web shops.

alter table bank_statement_lines add column external_id text;
create unique index statement_external on bank_statement_lines (tenant_id, bank_account_id, external_id) where external_id is not null;

create table bank_rules (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  match_text text not null,
  account_id uuid not null,
  description text,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, account_id) references accounts(tenant_id, id)
);

alter table bank_accounts add column feed_requisition_id text, add column feed_account_id text, add column feed_synced_at timestamptz;

create table online_payment_settings (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade primary key,
  stripe_secret_enc text not null,
  webhook_secret_enc text not null,
  bank_account_id uuid not null,
  enabled boolean not null default true,
  foreign key (tenant_id, bank_account_id) references bank_accounts(tenant_id, id)
);

create table online_payments (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  session_id text not null,
  invoice_id uuid not null,
  amount numeric(18,4) not null,
  payment_id uuid,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, session_id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id),
  foreign key (tenant_id, payment_id) references payments(tenant_id, id)
);

create table edi_partners (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  customer_id uuid not null,
  standard text not null default 'x12' check (standard in ('x12','edifact')),
  partner_code text not null,
  our_code text not null default 'KEELSON',
  warehouse_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, standard, partner_code),
  foreign key (tenant_id, customer_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id)
);

create table edi_messages (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  direction text not null check (direction in ('in','out')),
  standard text not null,
  doc_type text,
  partner_code text,
  reference text,
  status text not null default 'done' check (status in ('done','refused')),
  error text,
  content text not null,
  document_id uuid,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id)
);

create table shop_connections (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null,
  platform text not null default 'shopify' check (platform in ('shopify','woocommerce')),
  secret_enc text not null default '',
  warehouse_id uuid,
  shipping_item_id uuid,
  prices_include_tax boolean not null default false,
  auto_confirm boolean not null default true,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, shipping_item_id) references items(tenant_id, id)
);

create table shop_orders (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  connection_id uuid not null,
  external_id text not null,
  external_number text,
  status text not null default 'imported' check (status in ('imported','refused')),
  error text,
  sales_order_id uuid,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, connection_id, external_id),
  foreign key (tenant_id, connection_id) references shop_connections(tenant_id, id),
  foreign key (tenant_id, sales_order_id) references sales_orders(tenant_id, id)
);

select ks_apply_rls();
