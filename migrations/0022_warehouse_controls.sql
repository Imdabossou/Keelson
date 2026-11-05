-- A second person on vendor bank changes, stock in transit, pick waves and packing, and units on returns.

alter table business_accounts
  add column bank_changed_by uuid,
  add column bank_changed_at timestamptz,
  add column bank_confirmed_by uuid,
  add column bank_confirmed_at timestamptz;

-- Redirecting a supplier's payments is the classic fraud, so any change needs someone else to look at it.
-- Here in the database, so no path through the application can skip it.
create or replace function ks_bank_change() returns trigger language plpgsql as $$
begin
  if tg_op = 'INSERT' or (new.sort_code, new.account_number, new.iban, new.bic) is distinct from (old.sort_code, old.account_number, old.iban, old.bic) then
    new.bank_confirmed_by := null;
    new.bank_confirmed_at := null;
    if coalesce(new.sort_code, new.account_number, new.iban, new.bic) is null then
      new.bank_changed_by := null;
      new.bank_changed_at := null;
    else
      new.bank_changed_by := app_user();
      new.bank_changed_at := now();
    end if;
  end if;
  return new;
end $$;
create trigger bank_change before insert or update on business_accounts for each row execute function ks_bank_change();

create table transfer_orders (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  from_warehouse_id uuid not null,
  to_warehouse_id uuid not null,
  date date not null,
  received_on date,
  notes text,
  status text not null default 'draft' check (status in ('draft','in_transit','received')),
  ship_journal_id uuid,
  receive_journal_id uuid,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  check (from_warehouse_id <> to_warehouse_id),
  foreign key (tenant_id, from_warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, to_warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, ship_journal_id) references journals(tenant_id, id),
  foreign key (tenant_id, receive_journal_id) references journals(tenant_id, id)
);
create table transfer_order_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  transfer_id uuid not null,
  line_no int not null default 0,
  item_id uuid not null,
  qty numeric(18,4) not null check (qty > 0),
  received_qty numeric(18,4) check (received_qty >= 0),
  lots text,
  bin text,
  to_bin text,
  value numeric(18,2),
  allocs jsonb,
  primary key (tenant_id, id),
  foreign key (tenant_id, transfer_id) references transfer_orders(tenant_id, id) on delete cascade,
  foreign key (tenant_id, item_id) references items(tenant_id, id)
);

create table pick_waves (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  warehouse_id uuid not null,
  date date not null,
  status text not null default 'open' check (status in ('open','picked','released')),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id)
);
alter table shipments
  add column wave_id uuid,
  add column picked_at timestamptz,
  add column packages int check (packages >= 0),
  add column weight numeric(18,3) check (weight >= 0),
  add foreign key (tenant_id, wave_id) references pick_waves(tenant_id, id) on delete set null (wave_id);
alter table shipment_lines add column packed_qty numeric(18,4) not null default 0 check (packed_qty >= 0);
alter table warehouses add column require_packing boolean not null default false;

alter table customer_return_lines add column uom text;
alter table vendor_return_lines add column uom text;

select ks_apply_rls();
