-- The Construction Industry Scheme: paying subcontractors with part held back for HMRC.
alter table business_accounts
  add column cis_status text check (cis_status in ('gross','standard','higher')),
  add column cis_utr text,
  add column cis_verification text;
-- Materials are not deducted from. Everything else on a bill from a CIS subcontractor is, other than VAT.
alter table invoice_lines add column is_materials boolean not null default false;
alter table invoice_adjustments drop constraint invoice_adjustments_kind_check,
  add constraint invoice_adjustments_kind_check check (kind in ('discount','write_off','retention','cis'));
select ks_apply_rls();
