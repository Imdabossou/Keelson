-- The value each bill line actually cleared from goods received, so a void can give back exactly that.
alter table invoice_lines add column grni_amount numeric(18,2);
