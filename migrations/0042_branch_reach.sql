-- Branch limits reach the rest of the business: a warehouse, bank account or project can belong to a branch,
-- and what happens there follows it. Anything with no branch stays open to everyone.
alter table warehouses add column branch_id uuid, add foreign key (tenant_id, branch_id) references branches(tenant_id, id);
alter table bank_accounts add column branch_id uuid, add foreign key (tenant_id, branch_id) references branches(tenant_id, id);
alter table projects add column branch_id uuid, add foreign key (tenant_id, branch_id) references branches(tenant_id, id);

-- A hidden warehouse reads as no row here, which is no branch, so these say "hidden" outright instead of "open to all".
create function app_may_see_branch(b uuid) returns boolean language sql stable as $$
  select b is null or (select app_limited_branches()) is null or b = any((select app_limited_branches())::uuid[])
$$;
create function app_house_seen(w uuid) returns boolean language sql stable as $$ select exists(select 1 from warehouses where id = w) $$;
create function app_bank_seen(a uuid) returns boolean language sql stable as $$ select exists(select 1 from bank_accounts where id = a) $$;
create function app_project_seen(p uuid) returns boolean language sql stable as $$ select exists(select 1 from projects where id = p) $$;

do $$
declare t text;
begin
  -- The things themselves can be seen only by those there, which also takes them out of pickers and reports.
  foreach t in array array['warehouses', 'bank_accounts', 'projects'] loop
    execute format('create policy branch_limit on %I as restrictive for select using (app_may_see_branch(branch_id))', t);
  end loop;
  foreach t in array array['shipments', 'receipts', 'stock_docs', 'stock_counts', 'production_orders', 'pick_waves', 'customer_returns', 'vendor_returns', 'service_orders'] loop
    execute format('create policy branch_limit on %I as restrictive using ((select app_limited_branches()) is null or warehouse_id is null or app_house_seen(warehouse_id))', t);
  end loop;
  foreach t in array array['payments', 'cash_txns', 'bank_statement_lines'] loop
    execute format('create policy branch_limit on %I as restrictive using ((select app_limited_branches()) is null or app_bank_seen(bank_account_id))', t);
  end loop;
  foreach t in array array['project_tasks', 'project_milestones', 'project_changes', 'time_entries'] loop
    execute format('create policy branch_limit on %I as restrictive using ((select app_limited_branches()) is null or project_id is null or app_project_seen(project_id))', t);
  end loop;
end $$;

select ks_apply_rls();
