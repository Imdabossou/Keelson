# Quotes for customers
pages: r:sales_quotes ~r:sales_orders ~r:email_templates

Quotes have their own Q numbers and a Valid until date, 30 days unless changed. Add the customer and lines like an order; prices and tax work the same.
Email sends the quotation PDF, and Mark as sent records that it went another way. If the customer says yes, Accept and make order makes a separate draft sales order and the quote stays as it was sent. Mark as declined if they say no; Reopen brings it back to draft.
Quotes also come from estimates in Manufacturing and from opportunities in Customers & leads.
