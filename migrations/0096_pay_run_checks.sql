-- What to look at before a pay run is released: people who have left or only just started, and pay that may be a repeat.
alter table pay_runs add column to_check text;
