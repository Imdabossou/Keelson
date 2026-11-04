#!/bin/sh
# Creates the unprivileged role the application runs as. Row level security, the wall between
# companies, only holds for a role that is neither a superuser nor the bypass-RLS kind.
set -eu
psql -v ON_ERROR_STOP=1 -U "$POSTGRES_USER" -d "$POSTGRES_DB" -v pw="$APP_DB_PASSWORD" <<'SQL'
create role lw_app login password :'pw' nosuperuser nocreatedb nocreaterole nobypassrls;
SQL
