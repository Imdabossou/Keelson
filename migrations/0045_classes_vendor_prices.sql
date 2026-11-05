-- Groups that supply defaults for new records and can be named in discounts.
create table customer_classes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  currency text references currencies(code),
  terms_id uuid, tax_code_id uuid, tax_zone_id uuid, price_list_id uuid,
  discount_percent numeric(7,4), credit_limit numeric(18,2),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, terms_id) references payment_terms(tenant_id, id),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id),
  foreign key (tenant_id, tax_zone_id) references tax_zones(tenant_id, id),
  foreign key (tenant_id, price_list_id) references price_lists(tenant_id, id)
);
create table vendor_classes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  currency text references currencies(code),
  terms_id uuid, tax_code_id uuid, tax_zone_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, terms_id) references payment_terms(tenant_id, id),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id),
  foreign key (tenant_id, tax_zone_id) references tax_zones(tenant_id, id)
);
create table item_classes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null, name text not null,
  tracking text check (tracking in ('none','lot','serial')),
  cost_method text check (cost_method in ('average','standard','fifo')),
  uom text, tax_code_id uuid, tax_category text,
  revenue_account_id uuid, expense_account_id uuid, cogs_account_id uuid, inventory_account_id uuid, preferred_vendor_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id),
  foreign key (tenant_id, revenue_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, expense_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, cogs_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, inventory_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, preferred_vendor_id) references business_accounts(tenant_id, id)
);
alter table business_accounts add column customer_class_id uuid, add column vendor_class_id uuid,
  add foreign key (tenant_id, customer_class_id) references customer_classes(tenant_id, id),
  add foreign key (tenant_id, vendor_class_id) references vendor_classes(tenant_id, id);
alter table items add column class_id uuid, add foreign key (tenant_id, class_id) references item_classes(tenant_id, id);

-- What a vendor calls an item, charges for it and takes to deliver it.
create table vendor_items (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  party_id uuid not null,
  item_id uuid not null,
  vendor_sku text,
  currency text references currencies(code),
  min_qty numeric(18,4) not null default 0 check (min_qty >= 0),
  price numeric(18,4) check (price >= 0),
  lead_days int check (lead_days >= 0),
  valid_to date,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, party_id, item_id, min_qty),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id) on delete cascade
);

alter table promotions add column customer_class_id uuid, add column item_class_id uuid,
  add foreign key (tenant_id, customer_class_id) references customer_classes(tenant_id, id),
  add foreign key (tenant_id, item_class_id) references item_classes(tenant_id, id);

select ks_apply_rls();
