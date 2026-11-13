# Paying vendors
pages: r:ap_bills r:ap_payments r:payment_runs report:ap_aging r:vendors r:vendor_statements report:vendor_statement_check

Bills are what you owe vendors. Release a bill to post it. To pay one bill, record a vendor payment and apply it to the bill. Once a payment is released, Remittance advice opens a page showing which bills it covered, and Email remittance advice sends it to the vendor.
To pay many at once, make a payment run: it picks what is due, takes any settlement discount, and makes a bank file (CSV or ISO 20022) to upload to your bank. Once the run is released, Email remittance advice sends every vendor in it theirs, and tells you which vendors have no email address. New vendor bank details need a second person to approve before money can go there.
Payables aging shows what is owed and how late.
When a vendor sends a statement, enter it under Vendor statements: the vendor, the statement date, and each invoice it lists with the amount they say is owed (credits as minus amounts). Check against our books then sets it beside your bills, matched on the vendor's invoice number in each bill's Reference, and shows what agrees, what differs, what you have already paid, what you have never received, and what they left off. It compares with your bills as they stand today, and changes nothing.
