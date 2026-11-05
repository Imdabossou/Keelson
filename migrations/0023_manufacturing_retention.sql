-- Units on bills of material, shop floor logging, scrap, subcontracted steps, alternate work centers, and retention.

alter table bom_lines add column uom text;
create function ks_unit_factor(item uuid, unit text) returns numeric language sql stable as $$
  select case when unit is null or unit = '' or unit = (select i.uom from items i where i.id = item) then 1
              else (select u.factor from item_uoms u where u.item_id = item and u.uom = unit) end
$$;

alter table work_centers add column group_code text;
alter table routing_steps
  add column vendor_id uuid,
  add column unit_cost numeric(18,4) not null default 0 check (unit_cost >= 0),
  add foreign key (tenant_id, vendor_id) references business_accounts(tenant_id, id);
alter table production_operations
  add column vendor_id uuid,
  add column unit_cost numeric(18,4) not null default 0,
  add column subcontract_amount numeric(18,2),
  add column subcontract_bill_id uuid,
  add foreign key (tenant_id, vendor_id) references business_accounts(tenant_id, id),
  add foreign key (tenant_id, subcontract_bill_id) references invoices(tenant_id, id) on delete set null (subcontract_bill_id);
alter table production_orders
  add column subcontract_cost numeric(18,2),
  add column good_qty numeric(18,4),
  add column scrap_qty numeric(18,4) not null default 0;

create table shop_floor_logs (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  order_id uuid not null,
  work_center_id uuid not null,
  employee_id uuid,
  started_at timestamptz not null default now(),
  ended_at timestamptz,
  hours numeric(10,2),
  scrap_qty numeric(18,4) not null default 0 check (scrap_qty >= 0),
  notes text,
  status text not null default 'open' check (status in ('open','closed')),
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, order_id) references production_orders(tenant_id, id),
  foreign key (tenant_id, work_center_id) references work_centers(tenant_id, id),
  foreign key (tenant_id, employee_id) references employees(tenant_id, id)
);
create or replace function ks_floor_check() returns trigger language plpgsql as $$
begin
  if (select status from production_orders where id = new.order_id) <> 'draft' then
    raise exception 'That production order is finished.' using errcode = 'KS005';
  end if;
  return new;
end $$;
create trigger floor_check before insert on shop_floor_logs for each row execute function ks_floor_check();

alter table invoices add column retainage_percent numeric(9,4) not null default 0 check (retainage_percent between 0 and 100);
alter table invoice_adjustments drop constraint invoice_adjustments_kind_check, add constraint invoice_adjustments_kind_check check (kind in ('discount','write_off','retention'));

select ks_apply_rls();
