-- Money handed back against a credit note.
create table credit_refunds (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  invoice_id uuid not null,
  bank_account_id uuid not null,
  date date not null,
  amount numeric(18,2) not null check (amount > 0),
  journal_id uuid not null,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id),
  foreign key (tenant_id, bank_account_id) references bank_accounts(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

alter table pos_sales add column change_given numeric(18,2) not null default 0;
create table pos_refunds (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  session_id uuid not null,
  sale_id uuid not null,
  invoice_id uuid not null,
  total numeric(18,2) not null,
  cash numeric(18,2) not null default 0,
  card numeric(18,2) not null default 0,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, session_id) references pos_sessions(tenant_id, id),
  foreign key (tenant_id, sale_id) references pos_sales(tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id)
);
create table pos_refund_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  refund_id uuid not null,
  item_id uuid not null,
  qty numeric(18,4) not null check (qty > 0),
  primary key (tenant_id, id),
  foreign key (tenant_id, refund_id) references pos_refunds(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);

-- Choices that need or rule out one another.
create table configurator_rules (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  configurator_id uuid not null,
  if_feature text not null,
  if_choice text not null,
  rule text not null check (rule in ('requires','excludes')),
  then_feature text not null,
  then_choice text not null,
  version int not null default 1,
  primary key (tenant_id, id),
  check (if_feature <> then_feature),
  foreign key (tenant_id, configurator_id) references configurators(tenant_id, id) on delete cascade
);
create function ks_configurator_rule() returns trigger language plpgsql as $$
begin
  if not exists (select 1 from configurator_options o where o.configurator_id = new.configurator_id and o.feature = new.if_feature and o.choice = new.if_choice) then
    raise exception 'This product has no choice "%: %".', new.if_feature, new.if_choice using errcode = 'KS005';
  end if;
  if not exists (select 1 from configurator_options o where o.configurator_id = new.configurator_id and o.feature = new.then_feature and o.choice = new.then_choice) then
    raise exception 'This product has no choice "%: %".', new.then_feature, new.then_choice using errcode = 'KS005';
  end if;
  return new;
end $$;
create trigger configurator_rule before insert or update on configurator_rules for each row execute function ks_configurator_rule();

-- A machine working on an order books its time to that order when it stops.
alter table machines add column current_order_id uuid, add column run_started_at timestamptz,
  add foreign key (tenant_id, current_order_id) references production_orders(tenant_id, id);
alter table machine_events add column order_id uuid, add column problem text,
  add foreign key (tenant_id, order_id) references production_orders(tenant_id, id);

-- How much of this company its group owns, for what belongs to outside shareholders in group reports.
alter table tenants add column ownership_percent numeric(7,4) not null default 100 check (ownership_percent > 0 and ownership_percent <= 100);

select ks_apply_rls();
