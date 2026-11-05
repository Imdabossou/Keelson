-- Limits a person to some branches. Anyone with no rows here sees every branch.
create table branch_access (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  membership_id uuid not null,
  branch_id uuid not null,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, membership_id, branch_id),
  foreign key (tenant_id, membership_id) references memberships(tenant_id, id) on delete cascade,
  foreign key (tenant_id, branch_id) references branches(tenant_id, id) on delete cascade
);

-- A check for the whole company, such as a credit limit, turns the limit off for that one question.
create function app_limited_branches() returns uuid[] language sql stable as $$
  select case when current_setting('app.all_branches', true) = 'on' then null else
    (select array_agg(a.branch_id) from branch_access a join memberships m on m.id = a.membership_id where m.user_id = app_user()) end
$$;

-- Documents with no branch belong to the whole company.
do $$
declare t text;
begin
  foreach t in array array['invoices', 'sales_orders', 'purchase_orders', 'contracts'] loop
    execute format($f$create policy branch_limit on %I as restrictive
      using (branch_id is null or (select app_limited_branches()) is null or branch_id = any((select app_limited_branches())::uuid[]))$f$, t);
  end loop;
end $$;

select ks_apply_rls();
