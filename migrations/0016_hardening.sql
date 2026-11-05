-- Security review: a sign-in history people can see, and costs that cannot be negative.

create table auth_events (
  id bigserial primary key,
  user_id uuid not null references users(id) on delete cascade,
  kind text not null,
  ip text,
  at timestamptz not null default now()
);
create index auth_events_user on auth_events (user_id, at desc);

alter table purchase_order_lines add constraint po_price_positive check (unit_price is null or unit_price >= 0);
alter table sales_order_lines add constraint so_price_positive check (unit_price is null or unit_price >= 0);
alter table stock_doc_lines add constraint stock_cost_positive check (unit_cost is null or unit_cost >= 0);
alter table customer_return_lines add constraint return_cost_positive check (unit_cost is null or unit_cost >= 0);
alter table vendor_return_lines add constraint vendor_return_price_positive check (unit_price >= 0);
