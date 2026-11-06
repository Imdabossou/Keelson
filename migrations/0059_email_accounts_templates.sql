-- Several mailboxes, chosen by what's being sent; templates tied to a kind of record; and a record of what went out.
alter table mailboxes drop constraint mailboxes_pkey;
alter table mailboxes
  add column id uuid not null default gen_random_uuid(),
  add column name text not null default 'Main account',
  add column is_default boolean not null default false,
  add column smtp_host text,
  add column smtp_port int check (smtp_port between 1 and 65535),
  add column smtp_user text,
  add column smtp_password_enc text,
  add column version int not null default 1,
  alter column client_id drop not null,
  alter column client_secret_enc drop not null,
  drop constraint mailboxes_provider_check,
  add constraint mailboxes_provider_check check (provider in ('microsoft','google','smtp')),
  add primary key (tenant_id, id),
  add unique (tenant_id, name);
update mailboxes set is_default = true;
create unique index one_default_mailbox on mailboxes (tenant_id) where is_default;

create table email_routes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  task text not null,
  mailbox_id uuid not null,
  primary key (tenant_id, task),
  foreign key (tenant_id, mailbox_id) references mailboxes(tenant_id, id) on delete cascade
);

alter table email_templates
  add column name text,
  add column resource text,
  add column task text,
  add column to_expr text,
  add column attach_pdf boolean not null default true,
  add column is_default boolean not null default true,
  add column active boolean not null default true;
update email_templates set name = case kind when 'invoice' then 'Invoice' when 'statement' then 'Statement' else 'Request for quotation' end,
  resource = case kind when 'invoice' then 'ar_invoices' when 'statement' then 'customers' else 'vendor_quotes' end;
alter table email_templates alter column name set not null, alter column resource set not null, drop column kind;
alter table email_templates add unique (tenant_id, name);
create unique index one_default_template on email_templates (tenant_id, resource) where is_default and active;

alter table automation_rules add column template_id uuid, add foreign key (tenant_id, template_id) references email_templates(tenant_id, id);

create table email_log (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  sent_at timestamptz not null default now(),
  task text not null,
  from_address text,
  to_address text not null,
  subject text not null,
  status text not null check (status in ('sent','failed')),
  error text,
  primary key (tenant_id, id)
);
create index email_log_when on email_log (tenant_id, sent_at desc);
select ks_apply_rls();
