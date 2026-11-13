-- A refund against a credit note can be in another currency, and can be undone.
-- base_amount is what the refund took off the credit note in the company's own currency; empty on older rows,
-- which were all in that currency, so the amount itself stands in.
alter table credit_refunds
  add column base_amount numeric(18,2),
  add column undone_on date,
  add column undo_journal_id uuid;
