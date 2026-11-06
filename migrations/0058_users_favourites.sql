-- The pages each person keeps to hand, and a name to go with an invitation.
create table user_favourites (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  user_id uuid not null references users(id) on delete cascade,
  path text not null,
  label text not null,
  line_no int not null default 0,
  primary key (tenant_id, id), unique (tenant_id, user_id, path)
);
alter table invites add column name text;
select ks_apply_rls();
