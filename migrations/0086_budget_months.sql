-- A budget's year is the company's financial year, named by the year it starts in, and it is held month by month:
-- spread evenly over the year, or entered for each month. Reports pick up the months that fall in the dates asked for.
alter table budgets add column spread text not null default 'evenly' check (spread in ('evenly', 'by_month'));

create table budget_months (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  budget_id uuid not null,
  line_no int not null default 0,
  month_start date not null,
  month_label text not null,
  amount numeric(18,2) not null default 0,
  primary key (tenant_id, id),
  unique (tenant_id, budget_id, month_start),
  foreign key (tenant_id, budget_id) references budgets(tenant_id, id) on delete cascade
);
create index budget_months_month on budget_months (tenant_id, month_start);

-- Budgets already entered: twelve even months from the start of their financial year, the last month taking the pennies.
insert into budget_months (tenant_id, budget_id, line_no, month_start, month_label, amount)
select b.tenant_id, b.id, g, m.d, to_char(m.d, 'FMMonth YYYY'),
       case when g = 12 then b.amount - 11 * round(b.amount / 12, 2) else round(b.amount / 12, 2) end
from budgets b join tenants t on t.id = b.tenant_id
cross join generate_series(1, 12) g
cross join lateral (select (make_date(b.year, t.year_start_month, 1) + (g - 1) * interval '1 month')::date as d) m;

select ks_apply_rls();
