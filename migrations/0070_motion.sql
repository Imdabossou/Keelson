-- Animations: each theme has them or not (Basic never does), and each person can turn them on or off for themselves.
alter table custom_themes add column motion boolean not null default true;
alter table users add column motion text check (motion in ('on', 'off'));
