# VAT and tax returns
pages: r:tax_codes r:tax_returns report:tax_summary report:tax_detail ~page:settings

Tax codes hold each VAT rate and where its tax posts. Set the company's usual code and VAT scheme in Settings.
VAT on cash transactions and lines booked by bank rules reaches the return as well, when they have a tax code.
Tax returns works out the VAT return for a period and files it with HMRC when Making Tax Digital is connected. Tax summary and tax detail show the figures behind it, line by line.
On cash accounting, VAT on an invoice or bill waits until it is paid, and then reaches the return in proportion to what was paid. VAT on bank transactions and expense claims is due straight away, since the money has already moved. An invoice whose payment is not due in full within six months of its date is left out of the scheme and its VAT is due at once, as HMRC's rules require. Reverse charges are also due at once.
An invoice with a reverse charge prints a notice that the customer accounts for the VAT, and how much it is.
To leave cash accounting, use Leave cash accounting on Tax returns rather than changing the setting. The button is only there while the company is on cash accounting. Give the date the VAT still waiting should fall due: HMRC lets you account for it in the period you leave, or within six months. Everything still waiting on unpaid invoices and bills becomes due on that date and the company moves to invoice accounting, so later payments on those documents move no VAT.
Invoices in another currency: once released, an invoice with VAT on it also says what was sold at each rate, and its VAT, in your own currency, as HMRC requires. It uses the invoice's exchange rate, the same as the VAT return.
