-- Apprenticeship Levy, other statutory pay checks, plant-wide scheduling, stock held by subcontractors, and where stages sit on the canvas.

alter table tenants
  add column levy_payer boolean not null default false,
  add column levy_allowance numeric(18,2) not null default 15000 check (levy_allowance between 0 and 15000);
alter table pay_runs add column levy_amount numeric(18,2) not null default 0;

alter table statutory_absences add column adoption boolean not null default false;

alter table production_orders
  add column due_date date,
  add column priority int not null default 5 check (priority between 1 and 9),
  add column component_warehouse_id uuid,
  add foreign key (tenant_id, component_warehouse_id) references warehouses(tenant_id, id);

alter table warehouses
  add column subcontractor_id uuid,
  add foreign key (tenant_id, subcontractor_id) references business_accounts(tenant_id, id);

alter table workflow_states add column x int, add column y int;

select ks_apply_rls();
