-- Group reporting, intercompany postings, two-factor sign-in and email verification.

alter table accounts add column intercompany boolean not null default false;

create table intercompany_links (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  counterparty_tenant_id uuid not null,
  journal_id uuid not null,
  date date not null,
  amount numeric(18,4) not null,
  description text,
  created_by text,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

alter table users
  add column email_verified_at timestamptz,
  add column totp_secret_enc text,
  add column totp_enabled boolean not null default false,
  add column totp_last_step bigint;

alter table tenants add column require_2fa boolean not null default false;

create table email_verifications (
  token_hash text primary key,
  user_id uuid not null references users(id) on delete cascade,
  expires_at timestamptz not null
);

-- Passed the password, still owes a second factor. Not a session: it opens nothing else.
create table login_challenges (
  token_hash text primary key,
  user_id uuid not null references users(id) on delete cascade,
  expires_at timestamptz not null
);

create table recovery_codes (
  code_hash text primary key,
  user_id uuid not null references users(id) on delete cascade,
  used_at timestamptz
);
create index recovery_user on recovery_codes (user_id);

select ks_apply_rls();
