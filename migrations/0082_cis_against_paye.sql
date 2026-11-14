-- A limited company can set CIS tax its customers held back against what it owes for PAYE.
alter table tenants add column cis_against_paye boolean not null default false;
