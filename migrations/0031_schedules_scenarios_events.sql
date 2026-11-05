-- Things that happen by themselves: schedules, saved exports and imports, and events on changes to records.

alter table automation_rules
  add column email_body text,
  drop constraint automation_rules_effect_check,
  add constraint automation_rules_effect_check check (effect in ('block','task','email','webhook'));

create table export_scenarios (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null,
  source_kind text not null check (source_kind in ('screen','report','saved')),
  source text,
  saved_report_id uuid,
  format text not null default 'csv' check (format in ('csv','json','xlsx')),
  destination text not null default 'download' check (destination in ('download','email','sftp','https')),
  email_to text,
  url text,
  sftp_host text,
  sftp_port int not null default 22 check (sftp_port between 1 and 65535),
  sftp_user text,
  sftp_host_key text,
  directory text,
  secret_enc text,
  last_run_at timestamptz,
  last_status text,
  last_message text,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, saved_report_id) references custom_reports(tenant_id, id) on delete set null (saved_report_id)
);

create table import_scenarios (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null,
  resource text not null,
  version int not null default 1,
  primary key (tenant_id, id)
);
create table import_mappings (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  scenario_id uuid not null,
  line_no int not null default 0,
  field text not null,
  source_column text,
  constant text,
  primary key (tenant_id, id),
  check (source_column is not null or constant is not null),
  foreign key (tenant_id, scenario_id) references import_scenarios(tenant_id, id) on delete cascade
);

create table automation_schedules (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  name text not null,
  what text not null check (what in ('export','report_email','report_alert','action')),
  export_scenario_id uuid,
  saved_report_id uuid,
  email_to text,
  action_key text,
  frequency text not null default 'daily' check (frequency in ('hourly','daily','weekly','monthly')),
  next_run_at timestamptz not null,
  active boolean not null default true,
  created_by uuid not null default app_user(),
  last_run_at timestamptz,
  last_status text,
  last_message text,
  version int not null default 1,
  primary key (tenant_id, id),
  foreign key (tenant_id, export_scenario_id) references export_scenarios(tenant_id, id) on delete cascade,
  foreign key (tenant_id, saved_report_id) references custom_reports(tenant_id, id) on delete cascade
);
create index schedules_due on automation_schedules (next_run_at) where active;

select ks_apply_rls();
