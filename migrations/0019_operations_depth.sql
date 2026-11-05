-- Stock counts, barcodes, kits, requisitions, blanket orders, project milestones and changes, cases, campaigns.

alter table items drop constraint items_type_check, add constraint items_type_check check (type in ('stock','nonstock','service','kit'));
alter table items
  add column barcode text,
  add column last_counted_on date,
  add column preferred_vendor_id uuid,
  add foreign key (tenant_id, preferred_vendor_id) references business_accounts(tenant_id, id);
create unique index items_barcode on items (tenant_id, barcode) where barcode is not null and barcode <> '';

create table kit_components (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  kit_id uuid not null,
  line_no int not null default 0,
  component_id uuid not null,
  qty numeric(18,4) not null check (qty > 0),
  primary key (tenant_id, id), unique (tenant_id, kit_id, component_id),
  foreign key (tenant_id, kit_id) references items(tenant_id, id) on delete cascade,
  foreign key (tenant_id, component_id) references items(tenant_id, id)
);
create or replace function ks_check_kit_component() returns trigger language plpgsql as $$
begin
  if (select type from items where id = new.component_id) <> 'stock' then
    raise exception 'A kit is made of stock items.' using errcode = 'KS005';
  end if;
  return new;
end $$;
create trigger kit_component_check before insert or update on kit_components for each row execute function ks_check_kit_component();

create table stock_counts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  warehouse_id uuid not null,
  date date not null,
  notes text,
  status text not null default 'draft' check (status in ('draft','counting','released')),
  journal_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);
create table stock_count_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  count_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  bin text,
  lot text,
  expected numeric(18,4) not null default 0,
  counted numeric(18,4) check (counted >= 0),
  variance numeric(18,4),
  value numeric(18,2),
  primary key (tenant_id, id),
  foreign key (tenant_id, count_id) references stock_counts(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);

create table requisitions (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  date date not null,
  needed_by date,
  requested_by uuid,
  notes text,
  total numeric(18,4) not null default 0,
  status text not null default 'draft' check (status in ('draft','approved','ordered','rejected')),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, requested_by) references employees(tenant_id, id)
);
create table requisition_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  requisition_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  description text,
  qty numeric(18,4) not null check (qty > 0),
  unit_price numeric(18,4) check (unit_price >= 0),
  amount numeric(18,4) not null default 0,
  vendor_id uuid,
  order_id uuid,
  primary key (tenant_id, id),
  foreign key (tenant_id, requisition_id) references requisitions(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id),
  foreign key (tenant_id, vendor_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, order_id) references purchase_orders(tenant_id, id)
);

create table blanket_orders (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  side text not null check (side in ('ar','ap')),
  number text not null,
  party_id uuid not null,
  currency text not null references currencies(code),
  date date not null,
  valid_to date,
  notes text,
  status text not null default 'draft' check (status in ('draft','open','closed')),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id)
);
create table blanket_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  blanket_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  qty numeric(18,4) not null check (qty > 0),
  unit_price numeric(18,4) not null check (unit_price >= 0),
  called_qty numeric(18,4) not null default 0,
  primary key (tenant_id, id),
  foreign key (tenant_id, blanket_id) references blanket_orders(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);
alter table sales_order_lines add column blanket_line_id uuid, add foreign key (tenant_id, blanket_line_id) references blanket_lines(tenant_id, id);
alter table purchase_order_lines add column blanket_line_id uuid, add foreign key (tenant_id, blanket_line_id) references blanket_lines(tenant_id, id);

-- What has been called off is worked out from the live orders, so nothing can drift, and an over-call is refused however it happens.
create or replace function ks_blanket_refresh(line uuid) returns void language plpgsql as $$
declare total numeric; allowed numeric;
begin
  select coalesce(sum(q), 0) into total from (
    select l.qty as q from sales_order_lines l join sales_orders o on o.id = l.order_id where l.blanket_line_id = line and o.status <> 'cancelled'
    union all
    select l.qty from purchase_order_lines l join purchase_orders o on o.id = l.order_id where l.blanket_line_id = line and o.status <> 'cancelled') x;
  update blanket_lines set called_qty = total where id = line returning qty into allowed;
  if total > allowed then
    raise exception 'That calls off % against a blanket order for %.', trim_scale(total), trim_scale(allowed) using errcode = 'KS005';
  end if;
end $$;
create or replace function ks_blanket_line_trigger() returns trigger language plpgsql as $$
begin
  if tg_op <> 'INSERT' and old.blanket_line_id is not null then perform ks_blanket_refresh(old.blanket_line_id); end if;
  if tg_op <> 'DELETE' and new.blanket_line_id is not null then perform ks_blanket_refresh(new.blanket_line_id); end if;
  return null;
end $$;
create trigger so_blanket after insert or delete or update of qty, blanket_line_id on sales_order_lines for each row execute function ks_blanket_line_trigger();
create trigger po_blanket after insert or delete or update of qty, blanket_line_id on purchase_order_lines for each row execute function ks_blanket_line_trigger();
create or replace function ks_blanket_order_trigger() returns trigger language plpgsql as $$
declare x uuid;
begin
  for x in execute format('select distinct blanket_line_id from %I where order_id = $1 and blanket_line_id is not null', tg_argv[0]) using new.id loop
    perform ks_blanket_refresh(x);
  end loop;
  return null;
end $$;
create trigger so_blanket_status after update of status on sales_orders for each row when (old.status is distinct from new.status) execute function ks_blanket_order_trigger('sales_order_lines');
create trigger po_blanket_status after update of status on purchase_orders for each row when (old.status is distinct from new.status) execute function ks_blanket_order_trigger('purchase_order_lines');

create table project_milestones (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  project_id uuid not null,
  name text not null,
  due_date date,
  amount numeric(18,4) not null check (amount > 0),
  status text not null default 'planned' check (status in ('planned','billed')),
  invoice_id uuid,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, project_id) references projects(tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id) on delete set null (invoice_id)
);
create or replace function ks_milestone_invoice_gone() returns trigger language plpgsql as $$
begin
  if new.invoice_id is null and old.invoice_id is not null then new.status := 'planned'; end if;
  return new;
end $$;
create trigger milestone_invoice_gone before update of invoice_id on project_milestones for each row execute function ks_milestone_invoice_gone();

create table project_changes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  project_id uuid not null,
  date date not null,
  description text not null,
  hours numeric(18,2) not null default 0,
  cost numeric(18,2) not null default 0,
  revenue numeric(18,2) not null default 0,
  status text not null default 'draft' check (status in ('draft','approved')),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, project_id) references projects(tenant_id, id)
);

create table cases (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  account_id uuid,
  contact_id uuid,
  subject text not null,
  description text,
  priority text not null default 'normal' check (priority in ('low','normal','high','urgent')),
  status text not null default 'open' check (status in ('open','waiting','resolved','closed')),
  assigned_to uuid,
  due_at timestamptz,
  resolved_at timestamptz,
  resolution text,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, account_id) references business_accounts(tenant_id, id),
  foreign key (tenant_id, contact_id) references contacts(tenant_id, id),
  foreign key (tenant_id, assigned_to) references employees(tenant_id, id)
);
-- How long each priority gets, unless someone sets a date.
create or replace function ks_case_due() returns trigger language plpgsql as $$
begin
  if new.due_at is null or (tg_op = 'UPDATE' and new.priority <> old.priority and new.due_at is not distinct from old.due_at) then
    new.due_at := new.created_at + case new.priority when 'urgent' then interval '4 hours' when 'high' then interval '1 day' when 'normal' then interval '3 days' else interval '7 days' end;
  end if;
  return new;
end $$;
create trigger case_due before insert or update on cases for each row execute function ks_case_due();

create table campaigns (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  status text not null default 'planned' check (status in ('planned','active','done')),
  start_date date,
  end_date date,
  budget numeric(18,2) not null default 0,
  actual_cost numeric(18,2) not null default 0,
  notes text,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);
create table campaign_members (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  campaign_id uuid not null,
  line_no int not null default 0,
  lead_id uuid,
  contact_id uuid,
  responded boolean not null default false,
  primary key (tenant_id, id),
  check (lead_id is not null or contact_id is not null),
  foreign key (tenant_id, campaign_id) references campaigns(tenant_id, id) on delete cascade,
  foreign key (tenant_id, lead_id) references leads(tenant_id, id),
  foreign key (tenant_id, contact_id) references contacts(tenant_id, id)
);
alter table leads add column campaign_id uuid, add foreign key (tenant_id, campaign_id) references campaigns(tenant_id, id);
alter table opportunities add column campaign_id uuid, add foreign key (tenant_id, campaign_id) references campaigns(tenant_id, id);

select ks_apply_rls();
