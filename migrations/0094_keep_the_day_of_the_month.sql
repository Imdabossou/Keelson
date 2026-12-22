
-- Something due on the 31st goes back to the 31st after a short month, instead of settling on the 28th for good.
alter table automation_schedules add column anchor_day int;
alter table maintenance_plans add column anchor_day int;
