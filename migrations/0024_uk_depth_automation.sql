-- National Insurance categories, directors, pension methods, Northern Ireland VAT, tracking back to shops, and rules a company writes itself.

alter table employees
  add column ni_category text not null default 'A' check (ni_category in ('A','B','C','D','E','F','H','I','J','K','L','M','N','S','V','X','Z')),
  add column director boolean not null default false,
  add column pension_method text not null default 'net_pay' check (pension_method in ('net_pay','relief_at_source','salary_sacrifice'));

alter table payroll_rates
  add column ni_letters text,
  add column reduces_pay boolean not null default false,
  drop constraint payroll_rates_applies_to_check,
  add constraint payroll_rates_applies_to_check check (applies_to in ('scotland','plan_1','plan_2','plan_4','plan_5','postgraduate','pension','pension_net','pension_ras','pension_sacrifice'));

alter table tax_codes add column ni_eu_goods boolean not null default false;

alter table shop_connections add column shop_url text, add column api_token_enc text;
create table shop_fulfilments (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  connection_id uuid not null,
  external_id text not null,
  shipment_id uuid not null,
  carrier text,
  tracking_number text,
  status text not null default 'pending' check (status in ('pending','sent','failed')),
  attempts int not null default 0,
  next_at timestamptz not null default now(),
  last_error text,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, connection_id) references shop_connections(tenant_id, id) on delete cascade,
  foreign key (tenant_id, shipment_id) references shipments(tenant_id, id)
);
create index shop_fulfilment_due on shop_fulfilments (next_at) where status = 'pending';

create table automation_rules (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null,
  resource text not null,
  action text not null,
  field text,
  op text not null default 'always' check (op in ('always','eq','ne','gt','lt','empty','not_empty')),
  value text,
  effect text not null check (effect in ('block','task','email')),
  message text,
  email_to text,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id)
);
create index automation_lookup on automation_rules (tenant_id, resource, action) where active;

select ks_apply_rls();
