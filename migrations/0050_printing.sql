-- Documents print themselves on the right printer when something happens, through an agent on a PC beside it.
create table print_agents (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null,
  token_hash text unique,
  last_seen_at timestamptz,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, name)
);
create table printers (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  agent_id uuid not null,
  name text not null,
  device_name text not null,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, name),
  foreign key (tenant_id, agent_id) references print_agents(tenant_id, id)
);
create table print_rules (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  print_when text not null check (print_when in ('order_pick_list','order_copy','shipment_created','wave_created','invoice_released')),
  warehouse_id uuid,
  printer_id uuid not null,
  copies int not null default 1 check (copies between 1 and 20),
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, warehouse_id) references warehouses(tenant_id, id),
  foreign key (tenant_id, printer_id) references printers(tenant_id, id)
);
create table print_jobs (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  printer_id uuid not null,
  document text not null check (document in ('pick_list','sales_order','shipment','pick_wave','ar_invoice')),
  record_id uuid not null,
  label text not null,
  copies int not null default 1 check (copies between 1 and 20),
  status text not null default 'queued' check (status in ('queued','sent','printed','failed','cancelled')),
  attempts int not null default 0,
  error text,
  created_at timestamptz not null default now(),
  claimed_at timestamptz,
  printed_at timestamptz,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, printer_id) references printers(tenant_id, id)
);
create index print_jobs_waiting on print_jobs (tenant_id, printer_id, created_at) where status in ('queued','sent');

create or replace function ks_queue_prints(p_when text, p_document text, p_record uuid, p_warehouse uuid, p_label text) returns void
language sql as $$
  insert into print_jobs (printer_id, document, record_id, label, copies)
  select r.printer_id, p_document, p_record, p_label, r.copies
  from print_rules r join printers p on p.id = r.printer_id
  where r.active and p.active and r.print_when = p_when and (r.warehouse_id is null or p_warehouse is null or r.warehouse_id = p_warehouse)
$$;

create or replace function ks_print_order() returns trigger language plpgsql as $$
begin
  if new.status = 'open' and new.order_type = 'order' and (tg_op = 'INSERT' or old.status is distinct from 'open') then
    perform ks_queue_prints('order_pick_list', 'pick_list', new.id, new.warehouse_id, 'Pick list ' || new.number);
    perform ks_queue_prints('order_copy', 'sales_order', new.id, new.warehouse_id, 'Order ' || new.number);
  elsif new.status = 'cancelled' then
    update print_jobs set status = 'cancelled', version = version + 1 where record_id = new.id and status = 'queued';
  end if;
  return null;
end $$;
create trigger print_order after insert or update of status on sales_orders for each row execute function ks_print_order();

create or replace function ks_print_shipment() returns trigger language plpgsql as $$
begin
  perform ks_queue_prints('shipment_created', 'shipment', new.id, new.warehouse_id, 'Shipment ' || new.number);
  return null;
end $$;
create trigger print_shipment after insert on shipments for each row execute function ks_print_shipment();

create or replace function ks_print_wave() returns trigger language plpgsql as $$
begin
  perform ks_queue_prints('wave_created', 'pick_wave', new.id, new.warehouse_id, 'Pick wave ' || new.number);
  return null;
end $$;
create trigger print_wave after insert on pick_waves for each row execute function ks_print_wave();

create or replace function ks_print_invoice() returns trigger language plpgsql as $$
begin
  if new.side = 'ar' and new.status = 'released' and old.status is distinct from 'released' then
    perform ks_queue_prints('invoice_released', 'ar_invoice', new.id, null, 'Invoice ' || new.number);
  end if;
  return null;
end $$;
create trigger print_invoice after update of status on invoices for each row execute function ks_print_invoice();

select ks_apply_rls();
create policy print_agent_lookup on print_agents for select using (token_hash = app_lookup());
