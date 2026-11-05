-- Requests for quotation and vendors' answers.
create table rfqs (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  description text,
  needed_by date,
  status text not null default 'open' check (status in ('open','closed','cancelled')),
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, number)
);
create table rfq_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  rfq_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  description text,
  qty numeric(18,4) not null check (qty > 0),
  primary key (tenant_id, id),
  foreign key (tenant_id, rfq_id) references rfqs(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);
create table vendor_quotes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  rfq_id uuid not null,
  party_id uuid not null,
  currency text not null references currencies(code),
  valid_until date,
  notes text,
  status text not null default 'invited' check (status in ('invited','received','accepted','declined')),
  purchase_order_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number), unique (tenant_id, rfq_id, party_id),
  foreign key (tenant_id, rfq_id) references rfqs(tenant_id, id),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, purchase_order_id) references purchase_orders(tenant_id, id)
);
create table vendor_quote_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  quote_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  description text,
  qty numeric(18,4) not null check (qty > 0),
  unit_price numeric(18,4) check (unit_price >= 0),
  lead_days int check (lead_days >= 0),
  primary key (tenant_id, id),
  foreign key (tenant_id, quote_id) references vendor_quotes(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);

create table item_substitutes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  item_id uuid not null,
  substitute_id uuid not null,
  notes text,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, item_id, substitute_id),
  check (item_id <> substitute_id),
  foreign key (tenant_id, item_id) references items(tenant_id, id) on delete cascade,
  foreign key (tenant_id, substitute_id) references items(tenant_id, id) on delete cascade
);

create table promotions (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  start_date date not null,
  end_date date not null,
  item_id uuid,
  party_id uuid,
  min_qty numeric(18,4) not null default 0 check (min_qty >= 0),
  discount_percent numeric(7,4) not null check (discount_percent > 0 and discount_percent <= 100),
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  check (end_date >= start_date),
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id)
);
alter table sales_order_lines add column promotion_id uuid, add foreign key (tenant_id, promotion_id) references promotions(tenant_id, id);
alter table invoice_lines add column promotion_id uuid, add foreign key (tenant_id, promotion_id) references promotions(tenant_id, id);

-- The wording of emails a company sends out. Blank means the built-in wording.
create table email_templates (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  kind text not null check (kind in ('invoice','statement','vendor_quote')),
  subject text not null,
  body text not null,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, kind)
);

create table kb_articles (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  title text not null,
  category text,
  body text not null,
  published boolean not null default false,
  for_customers boolean not null default false,
  version int not null default 1,
  updated_at timestamptz not null default now(),
  primary key (tenant_id, id)
);

select ks_apply_rls();
