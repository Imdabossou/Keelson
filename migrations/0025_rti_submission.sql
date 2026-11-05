-- What the FPS needs that was not held, and the conversation with HMRC's Transaction Engine.

alter table employees
  add column hours_band text not null default 'D' check (hours_band in ('A','B','C','D','E')),
  add column starter_declaration text check (starter_declaration in ('A','B','C')),
  add column director_from date;

alter table tenants add column rti_sender_id text, add column rti_password_enc text;

create table rti_submissions (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  kind text not null check (kind in ('fps','eps')),
  run_id uuid,
  period text not null,
  irmark text not null,
  test boolean not null default true,
  status text not null default 'pending' check (status in ('pending','accepted','rejected')),
  correlation_id text,
  endpoint text,
  next_at timestamptz not null default now(),
  attempts int not null default 0,
  message text,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, run_id) references pay_runs(tenant_id, id)
);
create index rti_due on rti_submissions (next_at) where status = 'pending';

select ks_apply_rls();
