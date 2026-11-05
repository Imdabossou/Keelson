-- Where a customer takes delivery. A customer with no sites takes delivery at their main address.
create table customer_sites (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  party_id uuid not null,
  code text not null,
  name text not null,
  address text,
  contact text,
  phone text,
  email text,
  is_default boolean not null default false,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, party_id, code),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id) on delete cascade
);
create unique index one_default_site on customer_sites (tenant_id, party_id) where is_default;

alter table sales_orders add column ship_to_id uuid, add column priority int not null default 5,
  add foreign key (tenant_id, ship_to_id) references customer_sites(tenant_id, id);
-- What was printed on the delivery note stays as it was, even if the site moves later.
alter table shipments add column ship_to_id uuid, add column ship_name text, add column ship_address text,
  add foreign key (tenant_id, ship_to_id) references customer_sites(tenant_id, id);

create function ks_order_site_check() returns trigger language plpgsql as $$
begin
  if new.ship_to_id is not null and not exists (select 1 from customer_sites s where s.id = new.ship_to_id and s.party_id = new.party_id) then
    raise exception 'That delivery site belongs to another customer.' using errcode = 'KS005';
  end if;
  return new;
end $$;
create trigger order_site_check before insert or update on sales_orders for each row execute function ks_order_site_check();

-- Who has first call on the stock in each warehouse: lower priority number first, then oldest. This is worked out from
-- the orders and the stock each time, not stored, so it cannot drift from either.
create view stock_reservations with (security_invoker = true) as
  with open_lines as (
    select l.id as order_line_id, l.order_id, l.item_id, o.warehouse_id, o.priority, o.date, o.number, l.line_no,
           (l.qty - l.shipped_qty) * l.uom_factor as open_qty
    from sales_order_lines l join sales_orders o on o.id = l.order_id join items i on i.id = l.item_id
    where o.status = 'open' and o.warehouse_id is not null and not l.drop_ship and i.type = 'stock' and l.qty > l.shipped_qty
  ), queued as (
    select x.*, coalesce(sum(x.open_qty) over (partition by x.item_id, x.warehouse_id order by x.priority, x.date, x.number, x.line_no rows between unbounded preceding and 1 preceding), 0) as ahead
    from open_lines x
  )
  select q.order_line_id, q.order_id, q.item_id, q.warehouse_id, q.open_qty,
         greatest(0, least(q.open_qty, coalesce(b.qty, 0) - q.ahead)) as reserved,
         q.open_qty - greatest(0, least(q.open_qty, coalesce(b.qty, 0) - q.ahead)) as short
  from queued q left join stock_balances b on b.item_id = q.item_id and b.warehouse_id = q.warehouse_id;

select ks_apply_rls();
