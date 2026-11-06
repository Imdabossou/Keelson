-- People can see their own memberships so they can choose a company. That view is for before they have chosen:
-- inside a company it let queries see the same person's rows in their other companies too, so a person's role or
-- the count of administrators could come from the wrong company.
drop policy member_self on memberships;
create policy member_self on memberships for select using (user_id = app_user() and app_tenant() is null);
