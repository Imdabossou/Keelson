-- A limited company claiming CIS tax held back by its customers against PAYE has to give its Corporation Tax
-- reference on the Employer Payment Summary: HMRC refuses the claim without it.
alter table tenants add column corporation_tax_ref text;
