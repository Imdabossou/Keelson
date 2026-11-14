-- Every link from one company's row to another of its rows gets an index, led by the company. Without one, finding a
-- document's lines, a payment's applications or an invoice's settlements reads every such row the company has, which
-- grows with the company: a three-year ledger made the aged report take minutes. Optional links get a partial index,
-- so the many that are usually empty cost next to nothing. A test keeps new links covered.
do $$
declare
  r record;
begin
  for r in
    select c.conrelid::regclass::text as tbl, array_agg(a.attname::text order by k.ord) as cols, bool_and(a.attnotnull) as required
    from pg_constraint c
    cross join lateral unnest(c.conkey) with ordinality k(attnum, ord)
    join pg_attribute a on a.attrelid = c.conrelid and a.attnum = k.attnum
    where c.contype = 'f' and c.connamespace = 'public'::regnamespace
    group by c.oid, c.conrelid
  loop
    continue when r.cols[1] <> 'tenant_id' or array_length(r.cols, 1) < 2;
    continue when exists (
      select 1 from pg_index i
      where i.indrelid = r.tbl::regclass
        and (select array_agg(a.attname::text order by k.ord)
             from unnest(i.indkey) with ordinality k(attnum, ord)
             join pg_attribute a on a.attrelid = i.indrelid and a.attnum = k.attnum
             where k.ord <= array_length(r.cols, 1)) = r.cols);
    execute format('create index %I on %I (%s)%s',
      left('link_' || r.tbl || '_' || array_to_string(r.cols[2:], '_'), 54) || '_' || substr(md5(r.tbl || array_to_string(r.cols, ',')), 1, 8),
      r.tbl,
      (select string_agg(format('%I', x), ', ') from unnest(r.cols) x),
      case when r.required then '' else format(' where %s', (select string_agg(format('%I is not null', x), ' and ') from unnest(r.cols[2:]) x)) end);
  end loop;
end $$;
