-- VAT on money paid or received straight through the bank, with a project and cost centre, and the same on bank rules.
-- The amount is what moved, so VAT is the part of it the code takes. Its tax lines reach the return like any invoice's.
alter table cash_txns
  add column tax_code_id uuid,
  add column project_id uuid,
  add column cost_center_id uuid,
  add column net_amount numeric(18,2),
  add column tax_amount numeric(18,2);
alter table cash_txns
  add constraint cash_txns_tax_code_fk foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id),
  add constraint cash_txns_project_fk foreign key (tenant_id, project_id) references projects(tenant_id, id),
  add constraint cash_txns_cost_center_fk foreign key (tenant_id, cost_center_id) references cost_centers(tenant_id, id);

alter table bank_rules
  add column tax_code_id uuid,
  add column project_id uuid,
  add column cost_center_id uuid;
alter table bank_rules
  add constraint bank_rules_tax_code_fk foreign key (tenant_id, tax_code_id) references tax_codes(tenant_id, id),
  add constraint bank_rules_project_fk foreign key (tenant_id, project_id) references projects(tenant_id, id),
  add constraint bank_rules_cost_center_fk foreign key (tenant_id, cost_center_id) references cost_centers(tenant_id, id);

alter table invoice_tax_lines add column cash_txn_id uuid;
alter table invoice_tax_lines add constraint invoice_tax_lines_cash_txn_fk foreign key (tenant_id, cash_txn_id) references cash_txns(tenant_id, id);
create index tax_lines_cash_txn on invoice_tax_lines (tenant_id, cash_txn_id) where cash_txn_id is not null;
