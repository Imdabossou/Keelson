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

-- A report shared with one role is out of sight for the others however it is asked for: by its id, in
-- lists, in pickers and in exports. Those who may write reports see them all, as they have to look after
-- them; what a report then shows is still limited by what they may read. Background jobs have no
-- membership, and run what was scheduled.
create function app_sees_report(for_role uuid) returns boolean language sql stable as $$
  select for_role is null
      or not exists (select 1 from memberships m where m.user_id = app_user())
      or exists (select 1 from memberships m join roles r on r.tenant_id = m.tenant_id and r.id = m.role_id
                 where m.user_id = app_user()
                   and (m.role_id = for_role or r.perms && array['*', 'reports.write', 'reports.*']))
$$;
create policy shared_by_role on custom_reports as restrictive for select using (app_sees_report(role_id));
