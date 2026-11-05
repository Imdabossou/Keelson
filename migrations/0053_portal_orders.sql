-- Customers ordering for themselves, from what the company has chosen to offer.
alter table items add column portal_visible boolean not null default false;
alter table tenants add column portal_auto_confirm boolean not null default false;
alter table sales_orders add column from_portal boolean not null default false;
select ks_apply_rls();
