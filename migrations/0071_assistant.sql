-- Ask Keelson: off until a company's administrator turns it on, and only where the server has a model engine.
alter table tenants add column assistant boolean not null default false;
