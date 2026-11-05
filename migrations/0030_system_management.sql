-- Sign-ins an administrator can see and end, an idle limit, and a record of background work.

alter table sessions
  add column last_seen_at timestamptz,
  add column ip text,
  add column user_agent text;
alter table tenants add column session_idle_minutes int check (session_idle_minutes between 5 and 10080);

create table job_runs (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  kind text not null,
  name text not null,
  status text not null check (status in ('ok','failed')),
  message text,
  started_at timestamptz not null default now(),
  finished_at timestamptz not null default now(),
  primary key (tenant_id, id)
);
create index job_runs_recent on job_runs (tenant_id, started_at desc);

select ks_apply_rls();
