-- Where a company's staff may sign in from. Empty means anywhere.
alter table tenants add column allowed_ips text[] not null default '{}';
