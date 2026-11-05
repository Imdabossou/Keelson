-- Approval chains, personal dashboards, outbound webhooks, shipment tracking and cost centres.

alter table approval_rules drop constraint approval_rules_tenant_id_resource_min_amount_key,
  add column step int not null default 1 check (step >= 1),
  add constraint approval_rules_unique unique (tenant_id, resource, min_amount, step);
alter table approval_requests add column step int not null default 1, add column decided_by uuid;

create table dashboard_layouts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  user_id uuid not null,
  widgets jsonb not null,
  primary key (tenant_id, user_id)
);

create table webhook_endpoints (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null,
  url text not null,
  events text not null default '*',
  secret_enc text,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id)
);
create table webhook_deliveries (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  endpoint_id uuid not null,
  event text not null,
  payload jsonb not null,
  status text not null default 'pending' check (status in ('pending','sent','failed')),
  attempts int not null default 0,
  next_at timestamptz not null default now(),
  last_status int,
  last_error text,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, endpoint_id) references webhook_endpoints(tenant_id, id) on delete cascade
);
create index webhook_due on webhook_deliveries (next_at) where status = 'pending';

alter table shipments add column carrier text, add column tracking_number text;

create table cost_centers (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);
alter table journal_lines add column cost_center_id uuid, add foreign key (tenant_id, cost_center_id) references cost_centers(tenant_id, id);
alter table invoice_lines add column cost_center_id uuid, add foreign key (tenant_id, cost_center_id) references cost_centers(tenant_id, id);

select ks_apply_rls();
