-- How the app looks for a company. Appearance only: nothing here changes what a screen shows or does.
-- Harbour and Basic ship with the app; a company can add its own.
alter table tenants add column theme text not null default 'harbour';

create table custom_themes (
  id uuid primary key default gen_random_uuid(),
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  name text not null,
  font text not null default 'plex' check (font in ('plex', 'system')),
  light jsonb not null,
  dark jsonb not null,
  created_at timestamptz not null default now(),
  updated_at timestamptz not null default now()
);
create unique index custom_themes_name on custom_themes (tenant_id, lower(name));
select ks_apply_rls();
