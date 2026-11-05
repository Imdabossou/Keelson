-- VAT cash accounting: VAT on a document is held aside until the money moves, then reaches the return.
alter table tenants add column vat_scheme text not null default 'invoice' check (vat_scheme in ('invoice','cash'));
alter table invoice_tax_lines
  add column held boolean not null default false,
  add column source_line uuid,
  add column account_id uuid,
  add column kind text not null default 'normal' check (kind in ('normal','recognised','cleared')),
  add foreign key (tenant_id, source_line) references invoice_tax_lines(tenant_id, id),
  add foreign key (tenant_id, account_id) references accounts(tenant_id, id);
select ks_apply_rls();
