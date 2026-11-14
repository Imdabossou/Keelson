# Estimates, engineering changes and the shop floor
pages: r:mfg_estimates r:engineering_changes r:shop_floor_logs r:work_center_shifts r:disassemblies report:bom_costs report:where_used report:machine_utilisation

An estimate costs something before it is made: materials and labour for the quantity, then overhead, then markup. Make a quote puts its price on a quote for the customer, and Make a bill of material turns it into a bill of material and routing ready to be made. Mark it lost if the customer goes elsewhere.
A bill of material changes only through an engineering change. When it is approved the old lines are kept as a revision, and orders not yet completed use the new ones. Cost to make shows what each item costs to make from its bill, and Where used shows everything an item goes into, however deep, and how many each takes.
On the shop floor, people clock on to a production order at a work center and off again, with hours and any scrap. Shifts set each work center's hours on each day of the week, which planning uses for capacity. Machine use shows a machine's hours running, idle and at fault between two dates.
Taking apart breaks finished goods back into their parts. Their value on the books moves to the parts, shared by what each part is worth, so nothing is gained or lost.
