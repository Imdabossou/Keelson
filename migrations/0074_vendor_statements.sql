-- What a vendor's statement says is owed, keyed in line by line, to be checked against the bills on the books.
create table vendor_statements (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  party_id uuid not null,
  date date not null,
  closing_balance numeric(18,2),
  notes text,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, party_id) references business_accounts(tenant_id, id)
);
create index vendor_statements_party on vendor_statements (tenant_id, party_id, date desc);

create table vendor_statement_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  statement_id uuid not null,
  line_no int not null default 0,
  reference text not null,
  date date,
  amount numeric(18,2) not null,
  primary key (tenant_id, id),
  foreign key (tenant_id, statement_id) references vendor_statements(tenant_id, id) on delete cascade
);
create index vendor_statement_lines_of on vendor_statement_lines (tenant_id, statement_id);

select ks_apply_rls();
