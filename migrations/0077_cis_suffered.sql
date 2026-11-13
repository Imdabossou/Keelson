-- Tax a contractor holds back from what they pay us under the Construction Industry Scheme. It settles the invoice
-- like money received, and is reclaimed from HMRC.
alter table invoice_adjustments drop constraint invoice_adjustments_kind_check,
  add constraint invoice_adjustments_kind_check check (kind in ('discount','write_off','retention','cis','cis_suffered'));
