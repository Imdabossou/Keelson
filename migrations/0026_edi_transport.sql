-- Getting EDI files to and from trading partners.

alter table edi_partners
  add column transport text not null default 'manual' check (transport in ('manual','https','as2','sftp')),
  add column auto_send boolean not null default true,
  add column url text,
  add column as2_from text,
  add column as2_to text,
  add column as2_certificate text,
  add column sftp_host text,
  add column sftp_port int not null default 22 check (sftp_port between 1 and 65535),
  add column sftp_user text,
  add column sftp_host_key text,
  add column out_dir text,
  add column in_dir text,
  add column secret_enc text,
  add column polled_at timestamptz,
  add column poll_error text;

alter table edi_messages
  add column send_status text not null default 'none' check (send_status in ('none','pending','sent','failed')),
  add column attempts int not null default 0,
  add column next_at timestamptz not null default now(),
  add column send_error text;
create index edi_send_due on edi_messages (next_at) where send_status = 'pending';

select ks_apply_rls();
