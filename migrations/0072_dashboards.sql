-- Dashboards a company makes for itself: any number, each a set of panels drawn from saved reports.
-- Shared by role in the same way as the reports they show.
create table dashboards (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null,
  role_id uuid,
  widgets jsonb not null default '[]',
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, name),
  foreign key (tenant_id, role_id) references roles(tenant_id, id) on delete set null (role_id)
);

select ks_apply_rls();

create policy shared_by_role on dashboards as restrictive for select using (app_sees_report(role_id));
