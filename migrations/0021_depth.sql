-- Ledger allocations, item variants and campaign email.

create table allocation_rules (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  source_account_id uuid not null,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, source_account_id) references accounts(tenant_id, id)
);
create table allocation_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  rule_id uuid not null,
  line_no int not null default 0,
  target_account_id uuid not null,
  cost_center_id uuid,
  project_id uuid,
  percent numeric(9,4) not null check (percent > 0 and percent <= 100),
  primary key (tenant_id, id),
  foreign key (tenant_id, rule_id) references allocation_rules(tenant_id, id) on delete cascade,
  foreign key (tenant_id, target_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, cost_center_id) references cost_centers(tenant_id, id),
  foreign key (tenant_id, project_id) references projects(tenant_id, id)
);
-- One run per rule per period, so a double click cannot move the money twice.
create table allocation_runs (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  rule_id uuid not null,
  from_date date not null,
  to_date date not null,
  amount numeric(18,2) not null,
  journal_id uuid,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, rule_id) references allocation_rules(tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);
create unique index allocation_once on allocation_runs (tenant_id, rule_id, from_date, to_date);

alter table items add column variant_of uuid, add column attributes text,
  add foreign key (tenant_id, variant_of) references items(tenant_id, id);

alter table leads add column do_not_contact boolean not null default false;
alter table contacts add column do_not_contact boolean not null default false;
alter table campaign_members add column emailed_at timestamptz;
alter table campaigns add column email_subject text, add column email_body text;

create table unsubscribe_tokens (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  token_hash text not null,
  lead_id uuid,
  contact_id uuid,
  primary key (tenant_id, token_hash),
  foreign key (tenant_id, lead_id) references leads(tenant_id, id) on delete cascade,
  foreign key (tenant_id, contact_id) references contacts(tenant_id, id) on delete cascade
);

select ks_apply_rls();

-- Someone following an unsubscribe link is signed in to nothing, so the token alone finds its company.
create policy unsubscribe_lookup on unsubscribe_tokens for select using (token_hash = app_lookup());
