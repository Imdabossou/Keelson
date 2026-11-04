-- Files attached to any record, and password reset links.

create table attachments (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  entity text not null,
  entity_id uuid not null,
  filename text not null,
  size_bytes int not null,
  content bytea not null,
  uploaded_by text,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id)
);
create index attachments_entity on attachments (tenant_id, entity, entity_id);

create table password_resets (
  token_hash text primary key,
  user_id uuid not null references users(id) on delete cascade,
  expires_at timestamptz not null,
  used_at timestamptz
);

select lw_apply_rls();
