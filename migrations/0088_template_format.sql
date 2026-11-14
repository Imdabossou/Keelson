-- Whether an email is formatted or plain text is chosen for each template, as it depends on what the email is for,
-- not once for the whole company. Each template starts as the company had it. Formatted wording is now held with
-- its formatting, so the words of those templates become paragraphs, with anything in them that looks like markup kept as words.
alter table email_templates add column format text not null default 'formatted' check (format in ('formatted', 'plain'));
update email_templates e set format = case when t.email_format = 'plain' then 'plain' else 'formatted' end from tenants t where t.id = e.tenant_id;
update email_templates set body = coalesce((
  select string_agg('<p>' || replace(replace(replace(replace(btrim(p, E' \n'), '&', '&amp;'), '<', '&lt;'), '>', '&gt;'), E'\n', '<br>') || '</p>', '' order by n)
  from regexp_split_to_table(replace(body, E'\r\n', E'\n'), E'\n[ \t]*\n') with ordinality as x(p, n)
  where btrim(p, E' \n\t') <> ''), '')
where format = 'formatted';
alter table tenants drop column email_format;
