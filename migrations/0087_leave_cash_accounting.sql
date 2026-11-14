-- Leaving VAT cash accounting: what is still waiting on a document becomes due on the day the company leaves, and
-- from then on that document's payments no longer move its VAT.
alter table invoices add column cash_vat_closed boolean not null default false;
