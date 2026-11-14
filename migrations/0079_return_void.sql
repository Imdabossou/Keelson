-- A customer return taken back, and a till refund undone as a whole.
alter table customer_returns drop constraint customer_returns_status_check;
alter table customer_returns add constraint customer_returns_status_check check (status in ('draft','released','credited','void'));
alter table customer_returns add column void_journal_id uuid;
alter table customer_returns add foreign key (tenant_id, void_journal_id) references journals(tenant_id, id);
alter table pos_refunds add column undone_at timestamptz;
