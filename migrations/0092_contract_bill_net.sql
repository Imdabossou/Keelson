-- What a contract's bill charged for each line is now kept after the customer's discount, since a cancellation credits
-- exactly that. Bills already raised take it from their invoice, where the line can only be the one.
update contract_bill_lines b set net = l.amount
from contract_bills k, invoices i, invoice_lines l
where k.tenant_id = b.tenant_id and k.id = b.bill_id
  and i.tenant_id = k.tenant_id and i.id = k.invoice_id and i.status <> 'void'
  and l.tenant_id = i.tenant_id and l.invoice_id = i.id and l.item_id = b.item_id and l.description = b.description
  and b.net <> l.amount
  and (select count(*) from contract_bill_lines x where x.tenant_id = b.tenant_id and x.bill_id = b.bill_id and x.description = b.description) = 1
  and (select count(*) from invoice_lines x where x.tenant_id = l.tenant_id and x.invoice_id = l.invoice_id and x.description = l.description) = 1;
