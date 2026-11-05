-- The month a company's financial year begins.
alter table tenants add column year_start_month int not null default 1 check (year_start_month between 1 and 12);
