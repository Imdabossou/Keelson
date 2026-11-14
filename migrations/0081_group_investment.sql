-- An account holding what was paid for a group company, so group reports can show what was paid above its capital.
alter table accounts add column group_investment boolean not null default false;
