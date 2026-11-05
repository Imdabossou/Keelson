-- Sharing saved reports by role, and home screens set per role.

alter table custom_reports add column role_id uuid, add foreign key (tenant_id, role_id) references roles(tenant_id, id) on delete set null (role_id);

create table role_layouts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  role_id uuid not null,
  widgets jsonb not null,
  primary key (tenant_id, role_id),
  foreign key (tenant_id, role_id) references roles(tenant_id, id) on delete cascade
);

select ks_apply_rls();
