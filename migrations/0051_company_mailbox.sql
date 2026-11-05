-- A company's own mailbox, such as invoices@company.com, reached by signing in to it. No password is ever kept.
create table mailboxes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  provider text not null check (provider in ('microsoft','google')),
  client_id text not null,
  client_secret_enc text not null,
  directory text not null default 'organizations',
  address text,
  refresh_token_enc text,
  access_token_enc text,
  access_expires_at timestamptz,
  status text not null default 'not_connected' check (status in ('not_connected','connected','needs_reconnecting')),
  last_error text,
  oauth_state_hash text,
  oauth_verifier_enc text,
  oauth_expires_at timestamptz,
  connected_at timestamptz,
  primary key (tenant_id)
);
select ks_apply_rls();
