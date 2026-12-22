-- A kit leaves the shelf as its parts. Each movement says which kit it went out in, so the cost can be set against the
-- kit's own sales.
alter table stock_moves add column kit_id uuid, add foreign key (tenant_id, kit_id) references items(tenant_id, id);

-- Movements already made, where there is no doubt: one kit on the shipment or return, and the part not on it as itself.
alter table stock_moves disable trigger moves_append_only;
with sold as (
  select tenant_id, shipment_id as source_id, 'shipment' as source, item_id from shipment_lines
  union all select tenant_id, return_id, 'customer_returns', item_id from customer_return_lines
), one_kit as (
  select s.tenant_id, s.source, s.source_id, min(s.item_id::text)::uuid as kit_id
  from sold s join items i on i.tenant_id = s.tenant_id and i.id = s.item_id and i.type = 'kit'
  group by s.tenant_id, s.source, s.source_id having count(distinct s.item_id) = 1
)
update stock_moves m set kit_id = k.kit_id from one_kit k
where k.tenant_id = m.tenant_id and k.source = m.source and k.source_id = m.source_id
  and not exists (select 1 from sold s where s.tenant_id = m.tenant_id and s.source = m.source and s.source_id = m.source_id and s.item_id = m.item_id);
alter table stock_moves enable trigger moves_append_only;
create index stock_moves_kit on stock_moves (tenant_id, kit_id) where kit_id is not null;
