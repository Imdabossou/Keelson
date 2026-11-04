-- Platform layer: identity, tenancy, access control and audit.
-- Tenant isolation is enforced by PostgreSQL row level security, not by application WHERE clauses.

create function app_tenant() returns uuid language sql stable as
$$ select nullif(current_setting('app.tenant_id', true), '')::uuid $$;
create function app_user() returns uuid language sql stable as
$$ select nullif(current_setting('app.user_id', true), '')::uuid $$;
create function app_lookup() returns text language sql stable as
$$ select nullif(current_setting('app.lookup_hash', true), '') $$;

-- Every table with a tenant_id column gets forced RLS. Called at the end of each migration.
create function lw_apply_rls() returns void language plpgsql as $$
declare r record;
begin
  for r in
    select c.table_name from information_schema.columns c
    join information_schema.tables t on t.table_schema = c.table_schema and t.table_name = c.table_name
    where c.table_schema = 'public' and c.column_name = 'tenant_id' and t.table_type = 'BASE TABLE'
  loop
    execute format('alter table %I enable row level security', r.table_name);
    execute format('alter table %I force row level security', r.table_name);
    if not exists (select 1 from pg_policies where tablename = r.table_name and policyname = 'tenant_isolation') then
      execute format('create policy tenant_isolation on %I using (tenant_id = app_tenant()) with check (tenant_id = app_tenant())', r.table_name);
    end if;
  end loop;
end $$;

create table plans (
  code text primary key,
  name text not null,
  max_users int not null,
  monthly_price_cents int not null,
  sort int not null default 0
);
insert into plans values
 ('trial', 'Trial', 5, 0, 0),
 ('team', 'Team', 25, 19900, 1),
 ('business', 'Business', 250, 79900, 2);

create table currencies (code text primary key, name text not null);
insert into currencies values
 ('GBP','Pound sterling'),('USD','US dollar'),('EUR','Euro'),('CAD','Canadian dollar'),('AUD','Australian dollar'),
 ('NZD','New Zealand dollar'),('CHF','Swiss franc'),('JPY','Japanese yen'),('SEK','Swedish krona'),('NOK','Norwegian krone'),
 ('DKK','Danish krone'),('ZAR','South African rand'),('INR','Indian rupee'),('SGD','Singapore dollar'),('HKD','Hong Kong dollar'),
 ('PLN','Polish zloty'),('MXN','Mexican peso'),('BRL','Brazilian real'),('CNY','Chinese yuan'),('AED','UAE dirham');

create table users (
  id uuid primary key default gen_random_uuid(),
  email text not null,
  name text not null,
  password_hash text not null,
  disabled boolean not null default false,
  created_at timestamptz not null default now()
);
create unique index users_email on users (lower(email));

create table tenants (
  id uuid primary key default gen_random_uuid(),
  name text not null,
  base_currency text not null references currencies(code),
  plan_code text not null default 'trial' references plans(code),
  trial_ends_at timestamptz,
  status text not null default 'active' check (status in ('active','suspended')),
  created_at timestamptz not null default now()
);

create table sessions (
  token_hash text primary key,
  user_id uuid not null references users(id) on delete cascade,
  active_tenant_id uuid references tenants(id) on delete set null,
  expires_at timestamptz not null,
  created_at timestamptz not null default now()
);
create index sessions_user on sessions (user_id);

create table roles (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null,
  perms text[] not null default '{}',
  builtin boolean not null default false,
  version int not null default 1,
  primary key (tenant_id, id),
  unique (tenant_id, name)
);

create table memberships (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  user_id uuid not null references users(id) on delete cascade,
  role_id uuid not null,
  active boolean not null default true,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  unique (tenant_id, user_id),
  foreign key (tenant_id, role_id) references roles(tenant_id, id)
);

create table invites (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  email text not null,
  role_id uuid not null,
  token_hash text not null unique,
  expires_at timestamptz not null,
  accepted_at timestamptz,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, role_id) references roles(tenant_id, id)
);

create table api_tokens (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  user_id uuid not null references users(id) on delete cascade,
  name text not null,
  token_hash text not null unique,
  last_used_at timestamptz,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id)
);

create table audit_log (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  at timestamptz not null default now(),
  user_id uuid,
  user_name text,
  entity text not null,
  entity_id uuid,
  action text not null,
  before jsonb,
  after jsonb,
  primary key (tenant_id, id)
);
create index audit_entity on audit_log (tenant_id, entity, entity_id);
create index audit_at on audit_log (tenant_id, at desc);

create table numbering (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  key text not null,
  prefix text not null,
  next_val bigint not null default 1,
  padding int not null default 6,
  primary key (tenant_id, key)
);

create table notes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  entity text not null,
  entity_id uuid not null,
  body text not null,
  author text,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id)
);
create index notes_entity on notes (tenant_id, entity, entity_id);

select lw_apply_rls();

-- A signed-in user may see their own memberships and the tenants they belong to, before choosing one.
create policy member_self on memberships for select using (user_id = app_user());
alter table tenants enable row level security;
alter table tenants force row level security;
create policy tenant_self on tenants using (id = app_tenant()) with check (id = app_tenant());
create policy tenant_member on tenants for select using (
  exists (select 1 from memberships m where m.tenant_id = tenants.id and m.user_id = app_user()));
-- Unguessable token hashes open exactly one row, for invite acceptance and API token auth.
create policy invite_lookup on invites for select using (token_hash = app_lookup());
create policy token_lookup on api_tokens for select using (token_hash = app_lookup());

-- The audit trail only ever grows.
create function lw_append_only() returns trigger language plpgsql as $$
begin
  raise exception '% records cannot be changed', tg_table_name using errcode = 'LW001';
end $$;
create trigger audit_append_only before update or delete on audit_log
  for each row when (pg_trigger_depth() = 0) execute function lw_append_only();
