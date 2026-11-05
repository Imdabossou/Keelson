-- Stages a company draws for itself, engineering changes to bills of material, and scans that can safely be sent twice.

create table workflows (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null,
  resource text not null,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id)
);
create unique index one_workflow_per_screen on workflows (tenant_id, resource) where active;

create table workflow_states (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  workflow_id uuid not null,
  line_no int not null default 0,
  name text not null,
  primary key (tenant_id, id),
  unique (tenant_id, workflow_id, name),
  foreign key (tenant_id, workflow_id) references workflows(tenant_id, id) on delete cascade
);

create table workflow_transitions (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  workflow_id uuid not null,
  from_state uuid not null,
  to_state uuid not null,
  label text not null,
  role_id uuid,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, workflow_id) references workflows(tenant_id, id) on delete cascade,
  foreign key (tenant_id, from_state) references workflow_states(tenant_id, id) on delete cascade,
  foreign key (tenant_id, to_state) references workflow_states(tenant_id, id) on delete cascade,
  foreign key (tenant_id, role_id) references roles(tenant_id, id)
);
-- A move's two ends and the move itself must all belong to one workflow, whatever is sent.
create or replace function ks_transition_check() returns trigger language plpgsql as $$
begin
  if (select workflow_id from workflow_states where id = new.from_state) <> new.workflow_id
     or (select workflow_id from workflow_states where id = new.to_state) <> new.workflow_id then
    raise exception 'Both stages must belong to this workflow.' using errcode = 'KS005';
  end if;
  if new.from_state = new.to_state then
    raise exception 'A move must go to a different stage.' using errcode = 'KS005';
  end if;
  return new;
end $$;
create trigger transition_check before insert or update on workflow_transitions for each row execute function ks_transition_check();

create table workflow_positions (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  resource text not null,
  record_id uuid not null,
  state_id uuid not null,
  updated_at timestamptz not null default now(),
  primary key (tenant_id, resource, record_id),
  foreign key (tenant_id, state_id) references workflow_states(tenant_id, id) on delete cascade
);
create table workflow_history (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  resource text not null,
  record_id uuid not null,
  from_name text,
  to_name text not null,
  who text not null,
  note text,
  at timestamptz not null default now(),
  primary key (tenant_id, id)
);
create index workflow_history_record on workflow_history (tenant_id, resource, record_id, at);

alter table boms add column revision int not null default 1;
create table engineering_changes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  bom_id uuid not null,
  date date not null,
  reason text not null,
  status text not null default 'draft' check (status in ('draft','approved','rejected')),
  revision int,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, bom_id) references boms(tenant_id, id)
);
create table engineering_change_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  change_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  qty numeric(18,4) not null check (qty > 0),
  uom text,
  primary key (tenant_id, id),
  foreign key (tenant_id, change_id) references engineering_changes(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);
create table bom_revisions (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  bom_id uuid not null,
  revision int not null,
  lines jsonb not null,
  replaced_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, bom_id, revision),
  foreign key (tenant_id, bom_id) references boms(tenant_id, id)
);

create table scan_receipts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  scan_id uuid not null,
  at timestamptz not null default now(),
  primary key (tenant_id, scan_id)
);

select ks_apply_rls();
