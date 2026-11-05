-- Areas a company has tidied out of its menus. Only what people see: rights and records are untouched.
alter table tenants add column hidden_modules text[] not null default '{}';
