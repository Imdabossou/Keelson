-- A company's own theme can have its own sign-in screen, and a company can have a sign-in link that shows it to
-- people on a browser that has never been here. The link table has no tenant_id on purpose: it is read before
-- anyone has signed in, and holds nothing but the name of the link and which company it is for.
alter table custom_themes
  add column login_style text not null default 'waves' check (login_style in ('waves', 'plain', 'picture')),
  add column login_heading text not null default '',
  add column login_message text not null default '',
  add column login_image bytea,
  add column login_image_type text;

create table login_links (
  slug text primary key check (slug ~ '^[a-z0-9][a-z0-9-]{1,40}$'),
  company uuid not null unique references tenants(id) on delete cascade
);
select ks_apply_rls();
