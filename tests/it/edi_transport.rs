use crate::support::*;
use axum::http::{HeaderMap, StatusCode};
use axum::{Router, routing::post};
use russh::server::{Auth, ChannelOpenHandle, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, Status, StatusCode as Sftp, Version};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as AsyncMutex;

/// A throwaway key for this test server only.
const HOST_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACCnwF92ctZNsUdDc600XYecD1wVQHGCI4whAmCWwzsVOgAAAIj6PZQJ+j2U
CQAAAAtzc2gtZWQyNTUxOQAAACCnwF92ctZNsUdDc600XYecD1wVQHGCI4whAmCWwzsVOg
AAAECItXwCQBGsg4UlJGgDRgLujLmLeT2zYBu4iwUEppSVMKfAX3Zy1k2xR0NzrTRdh5wP
XBVAcYIjjCECYJbDOxU6AAAABHRlc3QB
-----END OPENSSH PRIVATE KEY-----";
const FINGERPRINT: &str = "SHA256:AHPL/SHZ4FLXm2ZDmP8hoFcmUZj80CoR44doPPQGvgA";

type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;

/// The sending pass covers every company, so tests of it take turns.
static ONE_AT_A_TIME: AsyncMutex<()> = AsyncMutex::const_new(());

#[derive(Clone)]
struct Ssh(Files);

impl russh::server::Server for Ssh {
    type Handler = Conn;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Conn {
        Conn { files: self.0.clone(), channels: Arc::default() }
    }
}

struct Conn {
    files: Files,
    channels: Arc<AsyncMutex<HashMap<ChannelId, Channel<Msg>>>>,
}

impl russh::server::Handler for Conn {
    type Error = anyhow::Error;
    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if user == "partner" && password == "right" { Auth::Accept } else { Auth::Reject { proceed_with_methods: None, partial_success: false } })
    }
    async fn channel_open_session(&mut self, channel: Channel<Msg>, reply: ChannelOpenHandle, _s: &mut Session) -> Result<(), Self::Error> {
        self.channels.lock().await.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }
    async fn channel_eof(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        session.close(channel)?;
        Ok(())
    }
    async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        if name == "sftp" {
            let channel = self.channels.lock().await.remove(&id).unwrap();
            session.channel_success(id)?;
            russh_sftp::server::run(channel.into_stream(), Fs { files: self.files.clone(), listed: false }).await;
        } else {
            session.channel_failure(id)?;
        }
        Ok(())
    }
}

struct Fs {
    files: Files,
    listed: bool,
}

fn ok(id: u32) -> Status {
    Status { id, status_code: Sftp::Ok, error_message: "Ok".into(), language_tag: "en".into() }
}

fn file_attrs(size: u64) -> FileAttributes {
    let mut a = FileAttributes::empty();
    a.size = Some(size);
    a.permissions = Some(0o100644);
    a
}

/// This server's handles are just the file's name.
fn named(h: &SftpHandle) -> String {
    String::from_utf8_lossy(h.as_ref()).into_owned()
}

impl russh_sftp::server::Handler for Fs {
    type Error = Sftp;
    fn unimplemented(&self) -> Sftp {
        Sftp::OpUnsupported
    }
    async fn init(&mut self, _v: u32, _e: HashMap<String, String>) -> Result<Version, Sftp> {
        Ok(Version::new())
    }
    async fn open(&mut self, id: u32, name: String, flags: OpenFlags, _a: FileAttributes) -> Result<Handle, Sftp> {
        let mut f = self.files.lock().unwrap();
        if flags.contains(OpenFlags::CREATE) {
            f.insert(name.clone(), vec![]);
        } else if !f.contains_key(&name) {
            return Err(Sftp::NoSuchFile);
        }
        Ok(Handle { id, handle: name.into() })
    }
    async fn write(&mut self, id: u32, handle: SftpHandle, offset: u64, data: Vec<u8>) -> Result<Status, Sftp> {
        // A server with no room left.
        if named(&handle).starts_with("/full/") {
            return Err(Sftp::Failure);
        }
        let mut f = self.files.lock().unwrap();
        let b = f.get_mut(&named(&handle)).ok_or(Sftp::NoSuchFile)?;
        b.resize(offset as usize, 0);
        b.extend_from_slice(&data);
        Ok(ok(id))
    }
    async fn read(&mut self, id: u32, handle: SftpHandle, offset: u64, len: u32) -> Result<Data, Sftp> {
        let f = self.files.lock().unwrap();
        let b = f.get(&named(&handle)).ok_or(Sftp::NoSuchFile)?;
        if offset as usize >= b.len() {
            return Err(Sftp::Eof);
        }
        let end = (offset as usize + len as usize).min(b.len());
        Ok(Data { id, data: b[offset as usize..end].to_vec() })
    }
    async fn close(&mut self, id: u32, _h: SftpHandle) -> Result<Status, Sftp> {
        Ok(ok(id))
    }
    async fn rename(&mut self, id: u32, from: String, to: String) -> Result<Status, Sftp> {
        let mut f = self.files.lock().unwrap();
        let b = f.remove(&from).ok_or(Sftp::NoSuchFile)?;
        f.insert(to, b);
        Ok(ok(id))
    }
    async fn remove(&mut self, id: u32, name: String) -> Result<Status, Sftp> {
        self.files.lock().unwrap().remove(&name).ok_or(Sftp::NoSuchFile)?;
        Ok(ok(id))
    }
    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Sftp> {
        self.listed = false;
        Ok(Handle { id, handle: path.into() })
    }
    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Sftp> {
        if self.listed {
            return Err(Sftp::Eof);
        }
        self.listed = true;
        let f = self.files.lock().unwrap();
        let prefix = format!("{}/", named(&handle).trim_end_matches('/'));
        let files = f.iter().filter_map(|(k, v)| k.strip_prefix(&prefix).map(|n| File::new(n, file_attrs(v.len() as u64)))).collect();
        Ok(Name { id, files })
    }
    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Sftp> {
        Ok(Name { id, files: vec![File::dummy(path)] })
    }
    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Sftp> {
        let f = self.files.lock().unwrap();
        let b = f.get(&path).ok_or(Sftp::NoSuchFile)?;
        Ok(Attrs { id, attrs: file_attrs(b.len() as u64) })
    }
    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, Sftp> {
        self.stat(id, named(&handle)).await
    }
    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Sftp> {
        self.stat(id, path).await
    }
}

async fn sftp_server() -> (Files, u16) {
    let files: Files = Arc::default();
    let config = russh::server::Config {
        keys: vec![russh::keys::decode_secret_key(HOST_KEY, None).unwrap()],
        auth_rejection_time: std::time::Duration::from_millis(1),
        auth_rejection_time_initial: Some(std::time::Duration::from_millis(0)),
        ..Default::default()
    };
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let mut server = Ssh(files.clone());
    tokio::spawn(async move { server.run_on_socket(Arc::new(config), &l).await.ok(); });
    (files, port)
}

fn private_ok(st: &keelson::AppState) -> keelson::AppState {
    let mut s = st.clone();
    let mut cfg = (*s.cfg).clone();
    cfg.allow_private_urls = true;
    s.cfg = Arc::new(cfg);
    s
}

const X12_ORDER: &str = "ISA*00*          *00*          *ZZ*ACME           *ZZ*US             *260501*1200*U*00401*000000001*0*P*>~GS*PO*ACME*US*20260501*1200*1*X*004010~ST*850*0001~BEG*00*SA*PO-777**20260501~PO1*1*2*EA*100**VP*W1~CTT*1~SE*5*0001~GE*1*1~IEA*1*000000001~";

async fn due_now(owner: &sqlx::PgPool) {
    sqlx::query("update edi_messages set next_at = now() where send_status = 'pending'").execute(owner).await.unwrap();
}

#[tokio::test]
async fn files_go_over_sftp_only_to_the_server_whose_key_was_saved() {
    let _turn = ONE_AT_A_TIME.lock().await;
    let (files, port) = sftp_server().await;
    let st = private_ok(&state().await);
    let mut w = world(&st).await;
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    let partner = w.c.make("edi_partners", json!({"customer_id":w.customer,"standard":"x12","partner_code":"ACME","our_code":"US","transport":"sftp","sftp_host":"127.0.0.1","sftp_port":port,"sftp_user":"partner","out_dir":"/out","in_dir":"/in"})).await;
    assert!(!w.c.read("edi_partners", &partner).await.to_string().contains("secret_enc"));

    // Releasing an invoice queues it, with nobody pressing anything.
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"reference":"PO-1","lines":[{"description":"x","qty":"1","unit_price":"10"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let rows = w.c.get("/api/r/edi_messages?filter.direction=out").await;
    assert_eq!(rows["total"], 1, "{rows}");
    assert_eq!(rows["rows"][0]["send_status"], "pending");
    let m = rows["rows"][0]["id"].as_str().unwrap().to_string();

    // No password saved.
    keelson::edi_transport::send_due(&st, &owner).await.unwrap();
    assert!(w.c.read("edi_messages", &m).await["send_error"].as_str().unwrap().contains("no saved password"));
    w.c.act("edi_partners", &partner, "set_transport_secret", json!({"secret":"right"})).await;

    // No key saved: nothing is sent to a server nobody has checked.
    due_now(&owner).await;
    keelson::edi_transport::send_due(&st, &owner).await.unwrap();
    let err = w.c.read("edi_messages", &m).await["send_error"].as_str().unwrap().to_string();
    assert!(err.contains("not the key saved"), "{err}");
    assert!(files.lock().unwrap().is_empty(), "not one byte went");

    // A person reads the key, checks it, and saves it.
    let read = w.c.act("edi_partners", &partner, "read_host_key", json!({})).await;
    assert!(read["message"].as_str().unwrap().contains(FINGERPRINT), "{read}");
    // The wrong key is refused the same way, as an impostor's would be.
    w.c.call("PUT", &format!("/api/r/edi_partners/{partner}"), Some(json!({"sftp_host_key":"SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}))).await;
    due_now(&owner).await;
    keelson::edi_transport::send_due(&st, &owner).await.unwrap();
    assert!(files.lock().unwrap().is_empty());
    w.c.call("PUT", &format!("/api/r/edi_partners/{partner}"), Some(json!({"sftp_host_key":FINGERPRINT}))).await;

    // A wrong password is reported, and retried, not lost.
    w.c.act("edi_partners", &partner, "set_transport_secret", json!({"secret":"wrong"})).await;
    due_now(&owner).await;
    keelson::edi_transport::send_due(&st, &owner).await.unwrap();
    assert!(w.c.read("edi_messages", &m).await["send_error"].as_str().unwrap().contains("refused the sign-in"));
    w.c.act("edi_partners", &partner, "set_transport_secret", json!({"secret":"right"})).await;
    due_now(&owner).await;
    let n = keelson::edi_transport::send_due(&st, &owner).await.unwrap();
    assert_eq!(n, 1, "{}", w.c.read("edi_messages", &m).await);
    assert_eq!(w.c.read("edi_messages", &m).await["send_status"], "sent");
    {
        let f = files.lock().unwrap();
        assert_eq!(f.len(), 1);
        let (name, body) = f.iter().next().unwrap();
        assert!(name.starts_with("/out/810-") && name.ends_with(".x12"), "{name}");
        assert!(!name.contains(".part"), "the finished name only");
        assert!(String::from_utf8_lossy(body).starts_with("ISA*"));
    }

    // Collecting: an order and some rubbish arrive. Half-written files are left alone.
    {
        let mut f = files.lock().unwrap();
        f.insert("/in/order.x12".into(), X12_ORDER.as_bytes().to_vec());
        f.insert("/in/rubbish.txt".into(), b"not edi".to_vec());
        f.insert("/in/late.x12.part".into(), b"ISA*half".to_vec());
    }
    let r = w.c.act("edi_partners", &partner, "collect_now", json!({})).await;
    assert!(r["message"].as_str().unwrap().contains("2 files"), "{r}");
    {
        let f = files.lock().unwrap();
        assert!(f.contains_key("/in/late.x12.part"), "still being written");
        assert!(!f.contains_key("/in/order.x12") && !f.contains_key("/in/rubbish.txt"), "collected and removed");
    }
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 1, "the order arrived");
    assert_eq!(w.c.get("/api/r/edi_messages?filter.status=refused").await["total"], 1, "the rubbish is kept, with why");
    // The acknowledgement goes back the same way.
    keelson::edi_transport::send_due(&st, &owner).await.unwrap();
    assert!(files.lock().unwrap().keys().any(|k| k.starts_with("/out/997-")));

    // The same file again is refused as a duplicate, not a second order.
    files.lock().unwrap().insert("/in/again.x12".into(), X12_ORDER.as_bytes().to_vec());
    w.c.act("edi_partners", &partner, "collect_now", json!({})).await;
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 1);

    // The background pass does it too, no more than every five minutes.
    files.lock().unwrap().insert("/in/later.x12".into(), b"not edi".to_vec());
    keelson::edi_transport::collect_due(&st, &owner).await.unwrap();
    assert!(!files.lock().unwrap().contains_key("/in/later.x12"));
    files.lock().unwrap().insert("/in/soon.x12".into(), b"not edi".to_vec());
    keelson::edi_transport::collect_due(&st, &owner).await.unwrap();
    assert!(files.lock().unwrap().contains_key("/in/soon.x12"), "not polled again yet");

    // A file too big to take is left there and reported, and the ones after it still come in, stray characters and all.
    {
        let mut f = files.lock().unwrap();
        f.remove("/in/soon.x12");
        f.insert("/in/a-huge.x12".into(), vec![b' '; 11 * 1024 * 1024]);
        f.insert("/in/b-order.x12".into(), format!("{}\0", X12_ORDER.replace("PO-777", "PO-778").replace("000000001", "000000002")).into_bytes());
    }
    let (_, r) = w.c.act_raw("edi_partners", &partner, "collect_now", json!({})).await;
    assert!(r.to_string().contains("a-huge.x12 is too large"), "{r}");
    let mut left: Vec<_> = files.lock().unwrap().keys().filter(|k| k.starts_with("/in/")).cloned().collect();
    left.sort();
    assert_eq!(left, ["/in/a-huge.x12", "/in/late.x12.part"]);
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 2, "the second order came in");

    // A file for a partner since taken away says why it can't go.
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"reference":"PO-2","lines":[{"description":"x","qty":"1","unit_price":"10"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let waiting = w.c.get("/api/r/edi_messages?filter.send_status=pending&sort=created_at&dir=desc").await["rows"][0]["id"].as_str().unwrap().to_string();
    w.c.call("DELETE", &format!("/api/r/edi_partners/{partner}"), None).await;
    due_now(&owner).await;
    keelson::edi_transport::send_due(&st, &owner).await.unwrap();
    let m = w.c.read("edi_messages", &waiting).await;
    assert!(m["send_error"].as_str().unwrap_or("").contains("no trading partner"), "{m}");
    assert_books_balance(&mut w.c).await;

    // Private networks stay closed when that is not allowed.
    let safe = state().await;
    assert!(keelson::edi_transport::read_host_key(&safe, "127.0.0.1", port).await.unwrap_err().contains("private network"));
}

#[tokio::test]
async fn files_go_over_https_and_as2_and_a_refused_receipt_counts_as_refused() {
    let _turn = ONE_AT_A_TIME.lock().await;
    let log: Arc<Mutex<Vec<(HeaderMap, String)>>> = Arc::default();
    let reply = Arc::new(Mutex::new("Disposition: automatic-action/MDN-sent-automatically; processed".to_string()));
    let (l, r) = (log.clone(), reply.clone());
    let app = Router::new().route("/in", post(move |h: HeaderMap, body: String| {
        let (l, r) = (l.clone(), r.clone());
        async move {
            l.lock().unwrap().push((h, body));
            r.lock().unwrap().clone()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let st = private_ok(&state().await);
    let mut w = world(&st).await;
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    let url = format!("http://{addr}/in");
    let p = w.c.make("edi_partners", json!({"customer_id":w.customer,"standard":"edifact","partner_code":"EU1","our_code":"US","transport":"as2","url":url,"as2_from":"KEELSON","as2_to":"PARTNER"})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"x","qty":"1","unit_price":"10"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(keelson::edi_transport::send_due(&st, &owner).await.unwrap(), 1);
    {
        let seen = log.lock().unwrap();
        let (h, body) = &seen[0];
        assert_eq!(h["as2-from"], "KEELSON");
        assert_eq!(h["as2-to"], "PARTNER");
        assert_eq!(h["as2-version"], "1.2");
        assert_eq!(h["content-type"], "application/edifact");
        assert!(body.starts_with("UN"), "{body}");
    }
    // With a certificate saved, the message goes signed, with one content type, and OpenSSL accepts what arrived.
    let dir = std::env::temp_dir().join(format!("as2w-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = |n: &str| dir.join(n).to_string_lossy().to_string();
    assert!(std::process::Command::new("openssl").args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", &path("k.pem"), "-out", &path("c.pem"), "-subj", "/CN=Wire", "-days", "2"]).output().unwrap().status.success());
    w.c.call("PUT", &format!("/api/r/edi_partners/{p}"), Some(json!({"as2_certificate":std::fs::read_to_string(path("c.pem")).unwrap()}))).await;
    w.c.act("edi_partners", &p, "set_transport_secret", json!({"secret":std::fs::read_to_string(path("k.pem")).unwrap()})).await;
    let first = w.c.get("/api/r/edi_messages?filter.send_status=sent").await["rows"][0]["id"].as_str().unwrap().to_string();
    w.c.act("edi_messages", &first, "resend", json!({})).await;
    log.lock().unwrap().clear();
    keelson::edi_transport::send_due(&st, &owner).await.unwrap();
    {
        let seen = log.lock().unwrap();
        let (h, body) = &seen[0];
        assert_eq!(h.get_all("content-type").iter().count(), 1, "one content type");
        let kind = h["content-type"].to_str().unwrap();
        assert!(kind.starts_with("multipart/signed"), "{kind}");
        std::fs::write(path("m.eml"), format!("Content-Type: {kind}\r\n\r\n{body}")).unwrap();
        let out = std::process::Command::new("openssl").args(["cms", "-verify", "-in", &path("m.eml"), "-CAfile", &path("c.pem"), "-out", &path("o.bin")]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(h["as2-to"], "PARTNER");
    }
    std::fs::remove_dir_all(&dir).ok();
    w.c.call("PUT", &format!("/api/r/edi_partners/{p}"), Some(json!({"as2_certificate":""}))).await;
    // A 200 with a refusal in its receipt is a refusal.
    *reply.lock().unwrap() = "Disposition: automatic-action/MDN-sent-automatically; processed/error: decryption-failed".to_string();
    let m = w.c.get("/api/r/edi_messages?filter.send_status=sent").await["rows"][0]["id"].as_str().unwrap().to_string();
    w.c.act("edi_messages", &m, "resend", json!({})).await;
    keelson::edi_transport::send_due(&st, &owner).await.unwrap();
    let row = w.c.read("edi_messages", &m).await;
    assert_eq!(row["send_status"], "pending");
    assert!(row["send_error"].as_str().unwrap().contains("decryption-failed"), "{row}");
    for _ in 0..8 {
        due_now(&owner).await;
        keelson::edi_transport::send_due(&st, &owner).await.unwrap();
    }
    assert_eq!(w.c.read("edi_messages", &m).await["send_status"], "failed", "gives up in the end, and says so");

    // Plain HTTPS signs what it sends, so the partner can check it.
    w.c.call("PUT", &format!("/api/r/edi_partners/{p}"), Some(json!({"transport":"https"}))).await;
    w.c.act("edi_partners", &p, "set_transport_secret", json!({"secret":"shared"})).await;
    log.lock().unwrap().clear();
    w.c.act("edi_messages", &m, "resend", json!({})).await;
    *reply.lock().unwrap() = "ok".to_string();
    keelson::edi_transport::send_due(&st, &owner).await.unwrap();
    {
        use hmac::{Hmac, KeyInit, Mac};
        let seen = log.lock().unwrap();
        let (h, body) = &seen[0];
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(b"shared").unwrap();
        mac.update(body.as_bytes());
        assert_eq!(h["x-keelson-signature"].to_str().unwrap(), hex::encode(mac.finalize().into_bytes()));
    }

    // Manual partners queue nothing.
    w.c.call("PUT", &format!("/api/r/edi_partners/{p}"), Some(json!({"transport":"manual"}))).await;
    let inv2 = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"y","qty":"1","unit_price":"10"}]})).await;
    w.c.act("ar_invoices", &inv2, "release", json!({})).await;
    assert_eq!(w.c.get("/api/r/edi_messages?filter.send_status=pending").await["total"], 0);
}

#[tokio::test]
async fn a_partner_can_post_files_only_when_signed() {
    use hmac::{Hmac, KeyInit, Mac};
    use tower::ServiceExt;
    let st = state().await;
    let mut w = world(&st).await;
    let p = w.c.make("edi_partners", json!({"customer_id":w.customer,"standard":"x12","partner_code":"ACME","our_code":"US"})).await;
    let path = w.c.read("edi_partners", &p).await["inbound_path"].as_str().unwrap().to_string();
    let send = |sig: String| {
        let req = axum::http::Request::builder().method("POST").uri(&path).header("x-keelson-signature", sig).header("host", "erp.test").body(axum::body::Body::from(X12_ORDER)).unwrap();
        keelson::router(st.clone()).oneshot(req)
    };
    assert_eq!(send("00".into()).await.unwrap().status(), StatusCode::NOT_FOUND, "no secret set: closed");
    w.c.act("edi_partners", &p, "set_transport_secret", json!({"secret":"shh"})).await;
    assert_eq!(send("00".into()).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 0);
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(b"shh").unwrap();
    mac.update(X12_ORDER.as_bytes());
    assert_eq!(send(hex::encode(mac.finalize().into_bytes())).await.unwrap().status(), StatusCode::OK);
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 1);
}

/// Against a real OpenSSH server, when one is given:
/// EDI_SFTP_HOST, EDI_SFTP_PORT, EDI_SFTP_USER, EDI_SFTP_PASS, EDI_SFTP_KEY (fingerprint) and EDI_SFTP_DIR.
#[tokio::test]
#[ignore]
async fn against_a_real_sftp_server() {
    let v = |k: &str| std::env::var(k).unwrap();
    let st = private_ok(&state().await);
    let mut w = world(&st).await;
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    let port: i32 = v("EDI_SFTP_PORT").parse().unwrap();
    let p = w.c.make("edi_partners", json!({"customer_id":w.customer,"standard":"x12","partner_code":"ACME","our_code":"US","transport":"sftp","sftp_host":v("EDI_SFTP_HOST"),"sftp_port":port,"sftp_user":v("EDI_SFTP_USER"),"sftp_host_key":v("EDI_SFTP_KEY"),"out_dir":v("EDI_SFTP_DIR"),"in_dir":format!("{}/in", v("EDI_SFTP_DIR"))})).await;
    w.c.act("edi_partners", &p, "set_transport_secret", json!({"secret":v("EDI_SFTP_PASS")})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"x","qty":"1","unit_price":"10"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(keelson::edi_transport::send_due(&st, &owner).await.unwrap(), 1, "{:?}", w.c.get("/api/r/edi_messages").await);
    let r = w.c.act("edi_partners", &p, "collect_now", json!({})).await;
    println!("collect: {r}");
    let refused = w.c.get("/api/r/edi_messages?filter.status=refused").await;
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 1, "{refused}");
}

/// Every signature checked by OpenSSL, which knows nothing of our code.
#[test]
fn as2_signatures_verify_with_openssl_and_catch_tampering() {
    use std::process::Command;
    let dir = std::env::temp_dir().join(format!("as2-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = |n: &str| dir.join(n).to_string_lossy().to_string();
    let made = Command::new("openssl").args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", &path("key.pem"), "-out", &path("cert.pem"), "-subj", "/CN=Keelson Test/O=Test & Co", "-days", "2"]).output().unwrap();
    assert!(made.status.success());
    let (cert, key) = (std::fs::read_to_string(path("cert.pem")).unwrap(), std::fs::read_to_string(path("key.pem")).unwrap());
    let content = "ISA*00*line one~\nGS*PO*two~\r\nST*810*0001~\nIEA*1*000000001~\n";
    let (kind, body) = keelson::as2::sign("application/edi-x12", content, &cert, &key, chrono::Utc::now()).unwrap();
    assert!(kind.contains("micalg=sha-256"), "{kind}");
    let write = |name: &str, b: &[u8]| {
        let mut f = format!("Content-Type: {kind}\r\n\r\n").into_bytes();
        f.extend_from_slice(b);
        std::fs::write(path(name), f).unwrap();
    };
    write("good.eml", &body);
    let ok = Command::new("openssl").args(["cms", "-verify", "-in", &path("good.eml"), "-CAfile", &path("cert.pem"), "-out", &path("out.bin")]).output().unwrap();
    assert!(ok.status.success(), "OpenSSL rejects it: {}", String::from_utf8_lossy(&ok.stderr));
    let out = std::fs::read(path("out.bin")).unwrap();
    let shown = String::from_utf8_lossy(&out).replace("\r\n", "\n");
    assert!(shown.ends_with("ISA*00*line one~\nGS*PO*two~\nST*810*0001~\nIEA*1*000000001~\n"), "the content survives: {shown:?}");

    // One changed character and the signature fails.
    let tampered = String::from_utf8(body).unwrap().replace("line one", "line 0ne");
    write("bad.eml", tampered.as_bytes());
    let bad = Command::new("openssl").args(["cms", "-verify", "-in", &path("bad.eml"), "-CAfile", &path("cert.pem"), "-out", &path("x.bin")]).output().unwrap();
    assert!(!bad.status.success(), "a changed message must not verify");

    assert!(keelson::as2::sign("x", "y", "not a cert", &key, chrono::Utc::now()).is_err());
    assert!(keelson::as2::sign("x", "y", &cert, "not a key", chrono::Utc::now()).is_err());
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn a_file_the_server_had_no_room_for_is_never_put_in_place() {
    let (files, port) = sftp_server().await;
    let st = private_ok(&state().await);
    let to = keelson::edi_transport::SftpTarget { host: "127.0.0.1".into(), port, user: "partner".into(), secret: "right".into(), pin: Some(FINGERPRINT.into()) };
    let err = keelson::edi_transport::put_file(&st, &to, Some("/full"), "a.x12", b"some of an order").await.unwrap_err();
    assert!(err.contains("could not be"), "{err}");
    assert!(!files.lock().unwrap().contains_key("/full/a.x12"));
    keelson::edi_transport::put_file(&st, &to, Some("/out"), "a.x12", b"all of an order").await.unwrap();
    assert_eq!(files.lock().unwrap()["/out/a.x12"], b"all of an order");
}
