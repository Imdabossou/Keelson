-- The tax a new item, customer or vendor starts with, so nobody leaves VAT off by forgetting to choose.
alter table tenants add column default_tax_code_id uuid;
