-- A company's own page for a document it sends: one layout for each kind. Without one, the standard page is used.
create table document_layouts (
  tenant_id uuid not null default app_tenant() references tenants(id) on delete cascade,
  document text not null,
  layout jsonb not null,
  updated_at timestamptz not null default now(),
  primary key (tenant_id, document)
);

select ks_apply_rls();
