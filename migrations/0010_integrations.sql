-- Single sign-on, subscription billing, the customer portal and tax authority filing.

alter table sessions add column sso_tenant_id uuid references tenants(id) on delete cascade;

create table sso_configs (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  issuer text not null,
  client_id text not null,
  client_secret_enc text not null,
  default_role_id uuid,
  auto_provision boolean not null default false,
  enabled boolean not null default true,
  primary key (tenant_id, id), unique (tenant_id),
  foreign key (tenant_id, default_role_id) references roles(tenant_id, id)
);

create table sso_identities (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  issuer text not null,
  subject text not null,
  user_id uuid not null references users(id) on delete cascade,
  primary key (tenant_id, id), unique (tenant_id, issuer, subject)
);

-- In-flight sign-ins, before any company context exists. Found only by an unguessable hash.
create table sso_states (
  state_hash text primary key,
  company uuid not null references tenants(id) on delete cascade,
  nonce text not null,
  code_verifier text not null,
  expires_at timestamptz not null
);

alter table tenants
  add column stripe_customer_id text,
  add column stripe_subscription_id text,
  add column subscription_status text,
  add column vrn text;

create table billing_events (
  event_id text primary key,
  received_at timestamptz not null default now()
);

alter table invites add column party_id uuid, add foreign key (tenant_id, party_id) references business_accounts(tenant_id, id);
alter table memberships add column party_id uuid, add foreign key (tenant_id, party_id) references business_accounts(tenant_id, id);

create table tax_connections (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  provider text not null,
  access_enc text not null,
  refresh_enc text,
  expires_at timestamptz,
  primary key (tenant_id, id), unique (tenant_id, provider)
);

create table tax_oauth_states (
  state_hash text primary key,
  company uuid not null references tenants(id) on delete cascade,
  user_id uuid not null references users(id) on delete cascade,
  expires_at timestamptz not null
);

select ks_apply_rls();
