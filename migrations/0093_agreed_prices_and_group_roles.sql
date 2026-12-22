
-- A web shop has already taken the money, so its lines keep the price they came with: no list, promotion or
-- standing discount touches them.
alter table sales_order_lines add column price_agreed boolean not null default false;

-- Whether being in a group gave the person their role, so leaving takes it away even if the group has been renamed or
-- its role unset in between.
alter table scim_group_members add column gave_role boolean not null default false;
update scim_group_members m set gave_role = true
from scim_groups g, scim_role_maps r
where g.tenant_id = m.tenant_id and g.id = m.group_id and r.tenant_id = g.tenant_id and lower(r.group_name) = lower(g.display_name);
