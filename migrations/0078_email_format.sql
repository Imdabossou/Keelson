-- How a company's emails look: laid out as a page, or plain text only.
alter table tenants add column email_format text not null default 'html' check (email_format in ('html', 'plain'));
