-- Time booked to a project costs the job and is owed as wages. The pay run that pays for it clears what is owed,
-- so the same labour is not an expense twice. This marks which run did.
alter table time_entries add column wage_run_id uuid;
alter table time_entries add constraint time_entries_wage_run_fk foreign key (tenant_id, wage_run_id) references pay_runs(tenant_id, id);
create index time_entries_wage_run on time_entries (tenant_id, employee_id) where wage_run_id is null;
