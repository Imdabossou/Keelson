-- Company branding on documents, and overdue letters.

alter table tenants
  add column doc_address text,
  add column doc_phone text,
  add column doc_email text,
  add column doc_tax_number text,
  add column doc_bank_details text,
  add column doc_footer text,
  add column logo_jpeg bytea;

create table dunning_levels (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  level int not null check (level > 0),
  days_overdue int not null check (days_overdue >= 0),
  subject text not null,
  body text not null,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, level)
);

create table dunning_letters (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  party_id uuid not null,
  level int not null,
  date date not null,
  total_overdue numeric(18,4) not null,
  emailed_to text,
  emailed_at timestamptz,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id)
);
create index dunning_party on dunning_letters (tenant_id, party_id, date desc);

select ks_apply_rls();
