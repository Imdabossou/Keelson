-- Quotes are their own documents, with Q numbers, on the order table so they price and tax exactly like orders.
-- A quote is sent, then accepted, declined or cancelled. Accepting makes a separate order and the two point at each other.
update sales_orders set status = 'cancelled' where order_type = 'quote' and status not in ('draft', 'cancelled');
alter table sales_orders drop constraint sales_orders_status_check;
alter table sales_orders add constraint sales_orders_status_check check (
  (order_type = 'order' and status in ('draft', 'open', 'closed', 'cancelled'))
  or (order_type = 'quote' and status in ('draft', 'sent', 'accepted', 'declined', 'cancelled')));
alter table sales_orders
  add column valid_until date,
  add column quote_id uuid,
  add column order_id uuid,
  add foreign key (tenant_id, quote_id) references sales_orders(tenant_id, id),
  add foreign key (tenant_id, order_id) references sales_orders(tenant_id, id);
-- Only an order comes from a quote, and only a quote becomes an order.
alter table sales_orders add constraint quote_links check ((quote_id is null or order_type = 'order') and (order_id is null or order_type = 'quote'));
