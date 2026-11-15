-- Making Tax Digital for Income Tax: a sole trader sends HMRC its income and expenses each quarter, added up from
-- 6 April, in HMRC's own categories. Each income and expense account says which category it counts in, and how much
-- of it tax does not allow (all of depreciation and client entertaining, for example).
alter table tenants add column nino text;
alter table tenants add column itsa_business_id text;

alter table accounts add column income_tax_category text check (income_tax_category in (
  'turnover', 'other_income', 'not_reported',
  'cost_of_goods', 'subcontractors', 'wages_and_staff', 'car_van_and_travel', 'premises',
  'repairs_and_maintenance', 'office_and_admin', 'entertainment', 'advertising', 'loan_interest',
  'bank_and_finance_charges', 'bad_debts', 'professional_fees', 'depreciation', 'other_expenses'));
alter table accounts add column income_tax_disallowable numeric(5,2) not null default 0
  check (income_tax_disallowable between 0 and 100);

-- A first guess from the account's type, section and name, for accounts made before this and any made later
-- without a category. It is only a starting point: the chart of accounts shows it and it can be changed.
create function income_tax_guess(kind text, section text, name text) returns text language sql immutable as $$
  select case
    when kind = 'income' then case
      when coalesce(section, '') ilike 'revenue%' or name ~* '\m(sales|revenue|turnover|fees? (earned|income))\M' then 'turnover'
      when name ~* 'disposal' then 'not_reported'
      else 'other_income' end
    when kind = 'expense' then case
      when coalesce(section, '') ilike 'cost of sales%' then 'cost_of_goods'
      when name ~* 'subcontract' then 'subcontractors'
      when name ~* 'wage|salar|payroll|apprentice|commission|pension|staff' then 'wages_and_staff'
      when name ~* 'depreciat|amortis' then 'depreciation'
      when name ~* '\mrent|utilit|\mrates\M|premises|electric|heating|water' then 'premises'
      when name ~* 'travel|vehicle|motor|fuel|mileage' then 'car_van_and_travel'
      when name ~* 'repair|mainten' then 'repairs_and_maintenance'
      when name ~* 'professional|accountan|legal' then 'professional_fees'
      when name ~* 'bad debt|irrecoverable' then 'bad_debts'
      when name ~* 'advertis|marketing' then 'advertising'
      when name ~* 'entertain' then 'entertainment'
      when name ~* 'interest' then 'loan_interest'
      when name ~* 'bank charge|card fee|finance charge' then 'bank_and_finance_charges'
      when name ~* 'software|subscription|phone|postage|stationery|office' then 'office_and_admin'
      else 'other_expenses' end
  end
$$;

create function accounts_income_tax_default() returns trigger language plpgsql as $$
begin
  if new.income_tax_category is null then
    new.income_tax_category := income_tax_guess(new.type, new.section, new.name);
    if new.income_tax_category in ('depreciation', 'entertainment') and new.income_tax_disallowable = 0 then
      new.income_tax_disallowable := 100;
    end if;
  end if;
  return new;
end $$;
create trigger accounts_income_tax_default before insert on accounts for each row execute function accounts_income_tax_default();

update accounts set income_tax_category = income_tax_guess(type, section, name) where type in ('income', 'expense');
update accounts set income_tax_disallowable = 100 where income_tax_category in ('depreciation', 'entertainment');

create table income_tax_updates (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  tax_year text not null,
  period_start date not null,
  period_end date not null,
  consolidated boolean not null default false,
  turnover numeric(18,2) not null default 0,
  other_income numeric(18,2) not null default 0,
  expenses numeric(18,2) not null default 0,
  disallowable numeric(18,2) not null default 0,
  profit numeric(18,2) not null default 0,
  figures jsonb,
  status text not null default 'draft' check (status in ('draft', 'final', 'sent')),
  sent_at timestamptz,
  filing_reference text,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, number),
  check (period_end >= period_start)
);

-- Each figure the update sends, by HMRC's category, so it can be checked before it goes.
create table income_tax_update_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  update_id uuid not null,
  line_no int not null default 0,
  category text not null,
  label text not null,
  amount numeric(18,2) not null default 0,
  disallowable numeric(18,2) not null default 0,
  accounts text,
  primary key (tenant_id, id),
  foreign key (tenant_id, update_id) references income_tax_updates(tenant_id, id) on delete cascade
);
create index income_tax_update_lines_update on income_tax_update_lines (tenant_id, update_id);

-- An update always runs from the start of the tax year on 6 April to the end of a quarter.
create function income_tax_update_period() returns trigger language plpgsql as $$
declare y int;
begin
  y := extract(year from new.period_end)::int;
  if new.period_end < make_date(y, 4, 6) then y := y - 1; end if;
  new.period_start := make_date(y, 4, 6);
  new.tax_year := y || '-' || lpad(((y + 1) % 100)::text, 2, '0');
  return new;
end $$;
create trigger income_tax_update_period before insert or update of period_end on income_tax_updates
  for each row execute function income_tax_update_period();
select ks_apply_rls();
