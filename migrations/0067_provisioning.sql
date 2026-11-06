-- Each person's own order for their companies in the menu. It is theirs, so it sits on their account, not in a company.
alter table users
  add column company_order uuid[] not null default '{}',
  add column scim_external_id text,
  -- Switched off by a scheduled directory sync, so it can switch them back on. Never someone an administrator switched off.
  add column directory_switched_off boolean not null default false;

alter table ldap_configs
  add column sync_hours int check (sync_hours in (1, 6, 24)),
  add column sync_switch_off boolean not null default false,
  add column last_sync_at timestamptz,
  add column last_sync_result text;

-- An identity provider's key. No tenant_id on purpose: the token is what says which company it is for.
create table scim_tokens (
  token_hash text primary key,
  company uuid not null unique references tenants(id) on delete cascade,
  created_at timestamptz not null default now(),
  last_used_at timestamptz
);

create table scim_settings (
  tenant_id uuid primary key default app_tenant() references tenants(id) on delete cascade,
  default_role_id uuid,
  foreign key (tenant_id, default_role_id) references roles(tenant_id, id)
);

create table scim_groups (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  display_name text not null,
  external_id text,
  primary key (tenant_id, id)
);
create unique index scim_groups_name on scim_groups (tenant_id, lower(display_name));

create table scim_group_members (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  group_id uuid not null,
  user_id uuid not null references users(id) on delete cascade,
  primary key (tenant_id, group_id, user_id),
  foreign key (tenant_id, group_id) references scim_groups(tenant_id, id) on delete cascade
);

-- People in this identity provider group get this role.
create table scim_role_maps (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  group_name text not null,
  role_id uuid not null,
  primary key (tenant_id, id),
  unique (tenant_id, group_name),
  foreign key (tenant_id, role_id) references roles(tenant_id, id) on delete cascade
);
select ks_apply_rls();
