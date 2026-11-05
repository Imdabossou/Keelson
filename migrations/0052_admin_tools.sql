-- Personal data requests, reasons, automatic assignment, delegation, and spotting duplicates.
alter table tenants add column retention_years int not null default 6 check (retention_years between 1 and 50);

create table reason_codes (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  applies_to text not null check (applies_to in ('stock','write_off','credit')),
  account_id uuid,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code),
  foreign key (tenant_id, account_id) references accounts(tenant_id, id)
);
alter table stock_docs add column reason_code_id uuid, add foreign key (tenant_id, reason_code_id) references reason_codes(tenant_id, id);
alter table invoices add column reason_code_id uuid, add foreign key (tenant_id, reason_code_id) references reason_codes(tenant_id, id);
alter table invoice_adjustments add column reason_code_id uuid, add foreign key (tenant_id, reason_code_id) references reason_codes(tenant_id, id);

alter table leads add column assigned_to uuid, add foreign key (tenant_id, assigned_to) references employees(tenant_id, id);
alter table opportunities add column assigned_to uuid, add foreign key (tenant_id, assigned_to) references employees(tenant_id, id);
create table assignment_rules (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  resource text not null check (resource in ('cases','leads','opportunities')),
  field text,
  op text not null default 'eq' check (op in ('eq','ne','gt','lt','contains','changed')),
  value text,
  priority int not null default 100,
  turn int not null default 0,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id)
);
create table assignment_rule_people (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  rule_id uuid not null,
  line_no int not null default 0,
  employee_id uuid not null,
  primary key (tenant_id, id),
  foreign key (tenant_id, rule_id) references assignment_rules(tenant_id, id) on delete cascade,
  foreign key (tenant_id, employee_id) references employees(tenant_id, id)
);

create table approval_delegates (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  from_membership_id uuid not null,
  to_membership_id uuid not null,
  from_date date not null,
  to_date date not null,
  active boolean not null default true,
  version int not null default 1,
  primary key (tenant_id, id),
  check (to_date >= from_date),
  check (from_membership_id <> to_membership_id),
  foreign key (tenant_id, from_membership_id) references memberships(tenant_id, id),
  foreign key (tenant_id, to_membership_id) references memberships(tenant_id, id)
);
alter table approval_requests add column on_behalf_of text;

create function ks_norm_name(t text) returns text language sql immutable as $$
  select regexp_replace(regexp_replace(lower(coalesce(t, '')), '[^a-z0-9]', '', 'g'), '(limited|ltd|llp|plc|inc)$', '')
$$;
create function ks_norm_phone(t text) returns text language sql immutable as $$
  select regexp_replace(coalesce(t, ''), '[^0-9]', '', 'g')
$$;

-- The audit trail still only ever grows. The one change it allows is wiping a person's details from an entry,
-- which leaves the entry, who did it, and when.
drop trigger audit_append_only on audit_log;
create function ks_audit_append_only() returns trigger language plpgsql as $$
begin
  if tg_op = 'UPDATE' and new.before is not distinct from '{"erased": true}'::jsonb and new.after is not distinct from '{"erased": true}'::jsonb
     and (new.tenant_id, new.id, new.at, new.user_id, new.user_name, new.entity, new.entity_id, new.action)
         is not distinct from (old.tenant_id, old.id, old.at, old.user_id, old.user_name, old.entity, old.entity_id, old.action) then
    return new;
  end if;
  raise exception '% records cannot be changed', tg_table_name using errcode = 'KS001';
end $$;
create trigger audit_append_only before update or delete on audit_log
  for each row when (pg_trigger_depth() = 0) execute function ks_audit_append_only();

select ks_apply_rls();
