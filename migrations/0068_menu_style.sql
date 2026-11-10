-- How the menu is laid out. Each person chooses for themselves, unless their company has decided for everyone.
alter table users add column menu_style text check (menu_style in ('tiles', 'list'));
alter table tenants add column menu_style text not null default 'choice' check (menu_style in ('choice', 'tiles', 'list'));
