-- The leaving date HMRC is told with someone's last pay. Anything paid after that is taxed on code 0T by itself and
-- reported as a payment after leaving.
alter table pay_run_lines add column left_on date, add column after_leaving boolean not null default false;
update pay_run_lines l set left_on = e.leave_date
from pay_runs r, employees e
where r.tenant_id = l.tenant_id and r.id = l.run_id and r.status <> 'draft'
  and e.tenant_id = l.tenant_id and e.id = l.employee_id and e.leave_date <= r.pay_date;
