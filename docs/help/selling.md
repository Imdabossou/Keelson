# Selling: quote, order, shipment, invoice, payment
pages: report:orders_due r:sales_quotes r:sales_orders r:shipments r:ar_invoices r:ar_payments r:customers

A sale usually goes: quote, then sales order, then shipment, then invoice, then customer payment.
Make a quote in Quotes and email it. When the customer accepts, use Accept and make order: that makes a draft sales order at the quoted prices.
Confirm the order. Then Create shipment for what leaves the warehouse, and Release the shipment once it has gone. Create invoice on the order invoices what has shipped; release the invoice to post it.
Record money received in Customer payments and apply it to the invoice. Services don't ship, so they can be invoiced straight away.
An order can say when the customer wants it, and a line can have its own date where part is wanted later. Orders to ship lists everything still to go in the order it is wanted, with how many days late; an order with no date counts from the day it was placed.
