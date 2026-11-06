-- How wide each person likes the columns on each list.
create table user_list_widths (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  user_id uuid not null references users(id) on delete cascade,
  resource text not null,
  widths jsonb not null,
  primary key (tenant_id, user_id, resource)
);
select ks_apply_rls();
