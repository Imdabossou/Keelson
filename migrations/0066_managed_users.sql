-- Two kinds of people. A guest has their own account, joins by invitation, and looks after it themselves. A managed
-- user belongs to the company: on a domain it has proved it owns, set up by its administrators in advance, ready to
-- sign in straight away, and theirs to reset.
alter table users
  add column managed_by uuid references tenants(id) on delete set null,
  add column auth_source text not null default 'password' check (auth_source in ('password', 'sso', 'ldap')),
  add column ldap_dn text,
  add column must_change_password boolean not null default false;

-- A company's claim on a domain, with the token it has to publish to prove it.
create table domain_claims (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  domain text not null,
  token text not null,
  verified_at timestamptz,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  unique (tenant_id, domain)
);

-- Proved domains. No tenant_id on purpose: sign-up has to know a domain is taken before anyone has signed in, and
-- only one company can ever hold one.
create table managed_domains (
  domain text primary key,
  company uuid not null references tenants(id) on delete cascade
);

alter table invites add column branch_ids uuid[] not null default '{}';

create table ldap_configs (
  tenant_id uuid primary key default app_tenant() references tenants(id) on delete cascade,
  url text not null,
  bind_dn text not null,
  bind_password_enc text not null,
  base_dn text not null,
  user_filter text not null default '(objectClass=person)',
  attr_email text not null default 'mail',
  attr_name text not null default 'cn',
  attr_group text not null default 'memberOf',
  default_role_id uuid,
  enabled boolean not null default true,
  last_import_at timestamptz,
  foreign key (tenant_id, default_role_id) references roles(tenant_id, id)
);

-- People in this directory group get this role.
create table ldap_role_maps (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  group_dn text not null,
  role_id uuid not null,
  primary key (tenant_id, id),
  unique (tenant_id, group_dn),
  foreign key (tenant_id, role_id) references roles(tenant_id, id) on delete cascade
);
select ks_apply_rls();
