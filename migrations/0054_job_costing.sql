-- Cost codes through to the ledger, budgets by code, commitments, forecasts, project rates and templates, and site paperwork.
create table cost_codes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);
alter table journal_lines add column cost_code_id uuid, add foreign key (tenant_id, cost_code_id) references cost_codes(tenant_id, id);
alter table invoice_lines add column cost_code_id uuid, add foreign key (tenant_id, cost_code_id) references cost_codes(tenant_id, id);
alter table purchase_order_lines add column cost_code_id uuid, add foreign key (tenant_id, cost_code_id) references cost_codes(tenant_id, id);
alter table time_entries add column cost_code_id uuid, add foreign key (tenant_id, cost_code_id) references cost_codes(tenant_id, id);
alter table expense_claim_lines add column cost_code_id uuid, add foreign key (tenant_id, cost_code_id) references cost_codes(tenant_id, id);
alter table project_changes add column cost_code_id uuid, add foreign key (tenant_id, cost_code_id) references cost_codes(tenant_id, id);

create table project_budgets (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  project_id uuid not null,
  cost_code_id uuid not null,
  budget_cost numeric(18,2) not null default 0,
  budget_revenue numeric(18,2) not null default 0,
  changes_cost numeric(18,2) not null default 0,
  changes_revenue numeric(18,2) not null default 0,
  cost_to_complete numeric(18,2) check (cost_to_complete >= 0),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, project_id, cost_code_id),
  foreign key (tenant_id, project_id) references projects(tenant_id, id),
  foreign key (tenant_id, cost_code_id) references cost_codes(tenant_id, id)
);

create table project_rates (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  project_id uuid not null,
  employee_id uuid not null,
  bill_rate numeric(18,4) check (bill_rate >= 0),
  cost_rate numeric(18,4) check (cost_rate >= 0),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, project_id, employee_id),
  foreign key (tenant_id, project_id) references projects(tenant_id, id),
  foreign key (tenant_id, employee_id) references employees(tenant_id, id)
);

alter table projects add column is_template boolean not null default false;

create table project_rfis (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  project_id uuid not null,
  subject text not null,
  question text,
  answer text,
  asked_of uuid,
  due_date date,
  status text not null default 'open' check (status in ('open','answered','closed')),
  created_at timestamptz not null default now(),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, project_id) references projects(tenant_id, id),
  foreign key (tenant_id, asked_of) references contacts(tenant_id, id)
);
create table project_submittals (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  project_id uuid not null,
  title text not null,
  revision int not null default 1,
  due_date date,
  comments text,
  status text not null default 'draft' check (status in ('draft','submitted','approved','rejected')),
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, number),
  foreign key (tenant_id, project_id) references projects(tenant_id, id)
);
create table project_drawings (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  project_id uuid not null,
  drawing_no text not null,
  title text not null,
  revision text not null,
  received_on date not null default current_date,
  current boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, project_id, drawing_no, revision),
  foreign key (tenant_id, project_id) references projects(tenant_id, id)
);
-- A new revision replaces the one before it, so nobody builds from an old drawing.
create function ks_drawing_current() returns trigger language plpgsql as $$
begin
  update project_drawings set current = false, version = version + 1
   where project_id = new.project_id and drawing_no = new.drawing_no and id <> new.id and current;
  return null;
end $$;
create trigger drawing_current after insert on project_drawings for each row execute function ks_drawing_current();
create table daily_reports (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  project_id uuid not null,
  date date not null,
  weather text,
  workforce int check (workforce >= 0),
  work_done text,
  problems text,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, project_id, date),
  foreign key (tenant_id, project_id) references projects(tenant_id, id)
);
select ks_apply_rls();
alter table stock_docs add column project_id uuid, add column cost_code_id uuid,
  add foreign key (tenant_id, project_id) references projects(tenant_id, id),
  add foreign key (tenant_id, cost_code_id) references cost_codes(tenant_id, id);
alter table purchase_orders add column project_id uuid, add foreign key (tenant_id, project_id) references projects(tenant_id, id);
