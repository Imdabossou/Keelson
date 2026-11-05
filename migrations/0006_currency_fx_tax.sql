-- Currency precision, period-end revaluation, compound and jurisdiction tax, tax returns.

alter table currencies add column decimals int not null default 2 check (decimals between 0 and 4);
update currencies set decimals = 0 where code in ('JPY');
insert into currencies (code, name, decimals) values
 ('KRW','South Korean won',0),('VND','Vietnamese dong',0),('CLP','Chilean peso',0),
 ('KWD','Kuwaiti dinar',3),('BHD','Bahraini dinar',3),('OMR','Omani rial',3),('JOD','Jordanian dinar',3),('TND','Tunisian dinar',3);

-- Three-decimal currencies need room, so every money column holds four places. Rounding is by currency.
do $$
declare r record;
begin
  for r in select table_name, column_name from information_schema.columns
           where table_schema = 'public' and data_type = 'numeric' and numeric_precision = 18 and numeric_scale = 2
  loop
    execute format('alter table %I alter column %I type numeric(18,4)', r.table_name, r.column_name);
  end loop;
end $$;

create function ks_dp(code text) returns int language sql stable as
$$ select coalesce((select decimals from currencies where currencies.code = ks_dp.code), 2) $$;
create function app_base_dp() returns int language sql stable as
$$ select ks_dp((select base_currency from tenants where id = app_tenant())) $$;

-- Period-end revaluation of open foreign currency balances.
create table fx_revaluations (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  date date not null,
  total_adjustment numeric(18,4) not null default 0,
  documents int not null default 0,
  journal_id uuid,
  posted_by text,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id),
  foreign key (tenant_id, journal_id) references journals(tenant_id, id)
);

create table fx_revaluation_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  revaluation_id uuid not null,
  date date not null,
  invoice_id uuid,
  payment_id uuid,
  bank_account_id uuid,
  rate numeric(18,8) not null,
  adjustment numeric(18,4) not null,
  primary key (tenant_id, id),
  foreign key (tenant_id, revaluation_id) references fx_revaluations(tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id),
  foreign key (tenant_id, payment_id) references payments(tenant_id, id),
  foreign key (tenant_id, bank_account_id) references bank_accounts(tenant_id, id)
);
create index fx_lines_invoice on fx_revaluation_lines (tenant_id, invoice_id) where invoice_id is not null;
create index fx_lines_payment on fx_revaluation_lines (tenant_id, payment_id) where payment_id is not null;

-- Tax: a code can be made of several components, some charged on top of others, or reverse charged.
alter table tax_codes add column reverse_charge boolean not null default false;

create table tax_components (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  tax_code_id uuid not null,
  line_no int not null default 0,
  name text not null,
  rate numeric(9,4) not null check (rate >= 0),
  compound boolean not null default false,
  sales_account_id uuid,
  purchase_account_id uuid,
  primary key (tenant_id, id),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id) on delete cascade,
  foreign key (tenant_id, sales_account_id) references accounts(tenant_id, id),
  foreign key (tenant_id, purchase_account_id) references accounts(tenant_id, id)
);

-- The parts of a tax on an amount, in order. Compound parts are charged on the amount plus the tax so far.
create function ks_tax_parts(p_code uuid, p_amount numeric, p_dp int)
returns table (part_name text, sales_account uuid, purchase_account uuid, tax numeric, reverse_charge boolean)
language plpgsql stable as $$
declare t record; c record; running numeric := 0; found_any boolean := false; x numeric;
begin
  select * into t from tax_codes where id = p_code;
  if not found then return; end if;
  for c in select * from tax_components where tax_code_id = p_code order by line_no, id loop
    found_any := true;
    x := round((p_amount + case when c.compound then running else 0 end) * c.rate / 100, p_dp);
    running := running + x;
    part_name := c.name; sales_account := coalesce(c.sales_account_id, t.sales_account_id);
    purchase_account := coalesce(c.purchase_account_id, t.purchase_account_id);
    tax := x; reverse_charge := t.reverse_charge;
    return next;
  end loop;
  if not found_any then
    part_name := t.code; sales_account := t.sales_account_id; purchase_account := t.purchase_account_id;
    tax := round(p_amount * t.rate / 100, p_dp); reverse_charge := t.reverse_charge;
    return next;
  end if;
end $$;

-- What appears on the document. Reverse charged tax is accounted for by the buyer, so is not charged.
create function ks_line_tax(code uuid, amount numeric, dp int) returns numeric language sql stable as
$$ select coalesce(sum(tax), 0) from ks_tax_parts(code, amount, dp) where not reverse_charge $$;

-- Which tax applies where: a customer or vendor's zone maps item categories to tax codes.
create table tax_zones (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  code text not null,
  name text not null,
  version int not null default 1,
  primary key (tenant_id, id), unique (tenant_id, code)
);

create table tax_zone_rules (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  zone_id uuid not null,
  line_no int not null default 0,
  category text,
  tax_code_id uuid not null,
  primary key (tenant_id, id),
  foreign key (tenant_id, zone_id) references tax_zones(tenant_id, id) on delete cascade,
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id)
);

alter table business_accounts add column tax_zone_id uuid,
  add foreign key (tenant_id, tax_zone_id) references tax_zones(tenant_id, id);
alter table items add column tax_category text;

-- Every tax effect of every released document, in base currency, for reports and returns.
create table tax_returns (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  number text not null,
  period_key text,
  from_date date not null,
  to_date date not null,
  box1 numeric(18,4) not null default 0,
  box2 numeric(18,4) not null default 0,
  box3 numeric(18,4) not null default 0,
  box4 numeric(18,4) not null default 0,
  box5 numeric(18,4) not null default 0,
  box6 numeric(18,4) not null default 0,
  box7 numeric(18,4) not null default 0,
  box8 numeric(18,4) not null default 0,
  box9 numeric(18,4) not null default 0,
  status text not null default 'draft' check (status in ('draft','final','filed')),
  filed_at timestamptz,
  filing_reference text,
  version int not null default 1,
  created_at timestamptz not null default now(),
  primary key (tenant_id, id), unique (tenant_id, number),
  check (to_date >= from_date)
);

create table invoice_tax_lines (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  id uuid not null default gen_random_uuid(),
  invoice_id uuid not null,
  side text not null check (side in ('ar','ap')),
  date date not null,
  tax_code_id uuid,
  component text,
  net_base numeric(18,4) not null default 0,
  tax_base numeric(18,4) not null default 0,
  reverse_charge boolean not null default false,
  return_id uuid,
  primary key (tenant_id, id),
  foreign key (tenant_id, invoice_id) references invoices(tenant_id, id),
  foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id),
  foreign key (tenant_id, return_id) references tax_returns(tenant_id, id)
);
create index tax_lines_date on invoice_tax_lines (tenant_id, date);
create index tax_lines_return on invoice_tax_lines (tenant_id, return_id);

select ks_apply_rls();
