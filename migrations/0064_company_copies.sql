-- A test company made as a copy of another. It holds a snapshot of real customers, so it can never be made
-- production: it would start sending to real people from out-of-date records.
alter table tenants
  add column copied_from_name text,
  add column copied_at timestamptz;
