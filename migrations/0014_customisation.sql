-- Custom fields on any record, and saved reports built from approved datasets.

create table custom_fields (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  resource text not null,
  name text not null check (name ~ '^[a-z][a-z0-9_]{0,40}$'),
  label text not null,
  kind text not null default 'text' check (kind in ('text','number','date','bool','enum')),
  options text,
  required boolean not null default false,
  show_in_list boolean not null default false,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, resource, name)
);

create table custom_values (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  entity text not null,
  entity_id uuid not null,
  data jsonb not null default '{}',
  primary key (tenant_id, entity, entity_id)
);

create table custom_reports (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null,
  dataset text not null,
  definition jsonb not null default '{}',
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, name)
);

select ks_apply_rls();
