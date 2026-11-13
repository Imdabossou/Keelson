-- When an order is wanted: the date the customer wants a sales order by, and the date a purchase order is expected.
-- A line can have its own; otherwise the order's stands, and failing that the order's date.
alter table sales_orders add column due_date date;
alter table sales_order_lines add column due_date date;
alter table purchase_orders add column due_date date;
alter table purchase_order_lines add column due_date date;
