# Returns, blanket orders and open orders
pages: r:customer_returns r:vendor_returns r:blanket_sales r:blanket_purchases report:back_orders report:open_purchase_lines report:rfq_comparison report:purchases_by_vendor

A customer return brings goods back: choose the customer, the warehouse and the reason, and whether each line goes back into stock. Releasing it moves the stock, and Create credit note raises the credit for it. A vendor return sends goods back to a vendor in the same way, with a credit note from them to match.
A blanket order agrees quantities and prices with a customer or vendor for a period. Call off makes an ordinary draft order for what is left at the agreed prices; reduce its quantities to what is wanted this time. The blanket order keeps track of what has been called off until it is closed.
Back orders lists sales order lines still to ship, with what is reserved for them and what is short. Open purchase lines lists what vendors still have to deliver. Vendor quotes side by side compares the answers to a request for quotation, marking the lowest price among quotes in the same currency. Purchases by vendor adds up bills by vendor.
