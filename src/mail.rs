//! Outgoing email. Optional: without SMTP settings, people join by invitation link and operators reset passwords.
use anyhow::{Context, Result};
use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart, header::ContentType};
use lettre::transport::smtp::AsyncSmtpTransport;
use lettre::{AsyncTransport, Message, Tokio1Executor};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq)]
pub struct Sent {
    pub to: String,
    pub subject: String,
    pub body: String,
    /// The same message laid out as a page, when the company's emails are formatted.
    pub html: Option<String>,
    /// Whether the company's logo went with the page.
    pub logo: bool,
    pub attachment: Option<(String, Vec<u8>)>,
}

#[derive(Clone)]
pub enum Mailer {
    None,
    Smtp { transport: AsyncSmtpTransport<Tokio1Executor>, from: Mailbox },
    /// Keeps messages in memory, for tests.
    Capture(Arc<Mutex<Vec<Sent>>>),
}

/// A complete message, for sending as it is or handing to a mail service.
fn escape(t: &str) -> String {
    t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// One line of a message as HTML, with any web address in it made a link.
fn linked(line: &str) -> String {
    line.split(' ')
        .map(|w| {
            let address = w.trim_end_matches(['.', ',', ')', ';']);
            if address.starts_with("https://") || address.starts_with("http://") {
                format!("<a href=\"{0}\">{0}</a>{1}", escape(address), escape(&w[address.len()..]))
            } else {
                escape(w)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A plain message laid out as a page: the company's name at the top, paragraphs, and links to press. It sets no
/// colours of its own, so it follows whatever the reader's mail program uses, light or dark. The words are exactly
/// those of the plain message, which always goes with it for programs that show only text.
/// A formatted message: the page, and the company's logo to show at the top of it when it has one.
#[derive(Clone, Debug)]
pub struct Page {
    pub html: String,
    pub logo: Option<Vec<u8>>,
}

/// What the page calls the logo, which travels inside the message.
pub const LOGO_ID: &str = "company-logo";

pub fn html_of(text: &str, company: &str, logo: bool) -> String {
    const BUTTON: &str = "display:inline-block;padding:10px 18px;border:1px solid;border-radius:6px;text-decoration:none;font-weight:600";
    let mut body = String::new();
    for para in text.replace("\r\n", "\n").split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
        let alone = !para.contains(char::is_whitespace) && (para.starts_with("https://") || para.starts_with("http://"));
        if alone {
            // A link on a line by itself is the thing to do next: a button, with the address under it to check.
            body.push_str(&format!("<p style=\"margin:0 0 6px\"><a href=\"{0}\" style=\"{BUTTON}\">Open the link</a></p><p style=\"margin:0 0 16px;font-size:13px;word-break:break-all\">{0}</p>", escape(para)));
        } else {
            body.push_str(&format!("<p style=\"margin:0 0 16px\">{}</p>", para.lines().map(linked).collect::<Vec<_>>().join("<br>")));
        }
    }
    // The logo sits above the name, never instead of it: a mail program that hides pictures still says who wrote.
    let picture = if logo { format!("<img src=\"cid:{LOGO_ID}\" alt=\"\" style=\"display:block;max-height:56px;max-width:240px;margin:0 0 10px;border:0\">") } else { String::new() };
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><meta name=\"color-scheme\" content=\"light dark\"></head>\
<body style=\"margin:0;padding:24px 12px;font-family:-apple-system,'Segoe UI',Roboto,Helvetica,Arial,sans-serif;font-size:16px;line-height:1.5\">\
<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\"><tr><td align=\"center\">\
<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" style=\"max-width:600px;text-align:left\">\
<tr><td style=\"padding:0 0 14px;font-size:18px;font-weight:700;border-bottom:1px solid #888888\">{picture}{}</td></tr>\
<tr><td style=\"padding:20px 0 0\">{body}</td></tr></table></td></tr></table></body></html>",
        escape(company)
    )
}

pub fn build(from: Mailbox, to: &str, subject: &str, body: String, page: Option<Page>, attachment: Option<(String, Vec<u8>)>) -> Result<Message> {
    let builder = Message::builder().from(from).to(to.parse().context("recipient address")?).subject(subject);
    // The plain words and the page are two forms of one message. A logo belongs to the page, so it is wrapped up with it.
    let both = |body: String, page: Page| -> Result<MultiPart> {
        Ok(match page.logo {
            Some(jpeg) => MultiPart::alternative()
                .singlepart(SinglePart::plain(body))
                .multipart(MultiPart::related().singlepart(SinglePart::html(page.html)).singlepart(Attachment::new_inline(LOGO_ID.to_string()).body(jpeg, ContentType::parse("image/jpeg").context("content type")?))),
            None => MultiPart::alternative_plain_html(body, page.html),
        })
    };
    Ok(match (attachment, page) {
        (Some((name, bytes)), page) => {
            let kind = ContentType::parse(mime_guess::from_path(&name).first_or_octet_stream().essence_str()).context("content type")?;
            let file = Attachment::new(name).body(bytes, kind);
            match page {
                Some(p) => builder.multipart(MultiPart::mixed().multipart(both(body, p)?).singlepart(file))?,
                None => builder.multipart(MultiPart::mixed().singlepart(SinglePart::plain(body)).singlepart(file))?,
            }
        }
        (None, Some(p)) => builder.multipart(both(body, p)?)?,
        (None, None) => builder.header(ContentType::TEXT_PLAIN).body(body)?,
    })
}

impl Mailer {
    pub fn from_settings(url: Option<&str>, from: Option<&str>) -> Result<Self> {
        let (Some(url), Some(from)) = (url, from) else { return Ok(Mailer::None) };
        let transport = AsyncSmtpTransport::<Tokio1Executor>::from_url(url).context("SMTP_URL is not valid")?.build();
        Ok(Mailer::Smtp { transport, from: from.parse().context("MAIL_FROM is not a valid address")? })
    }

    pub fn enabled(&self) -> bool {
        !matches!(self, Mailer::None)
    }

    pub async fn send(&self, to: &str, subject: &str, body: String) -> Result<()> {
        self.send_with(to, subject, body, None, None).await
    }

    pub async fn send_with(&self, to: &str, subject: &str, body: String, html: Option<Page>, attachment: Option<(String, Vec<u8>)>) -> Result<()> {
        match self {
            Mailer::None => anyhow::bail!("email is not configured"),
            Mailer::Capture(v) => {
                v.lock().unwrap_or_else(|e| e.into_inner()).push(Sent { to: to.into(), subject: subject.into(), body, logo: html.as_ref().is_some_and(|p| p.logo.is_some()), html: html.map(|p| p.html), attachment });
                Ok(())
            }
            Mailer::Smtp { transport, from } => {
                let msg = build(from.clone(), to, subject, body, html, attachment)?;
                transport.send(msg).await.context("send email")?;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_formatted_email_says_what_the_plain_one_says_and_nothing_in_it_is_taken_as_markup() {
        let page = html_of("Dear A & B <Ltd>,\n\nInvoice INV-1 is attached.\nPay at https://pay.example/x?a=1&b=2.\n\nhttps://erp.example/#/reset/abc\n\nThanks", "Smith & \"Sons\"", false);
        assert!(page.contains(">Smith &amp; &quot;Sons&quot;</td>"), "{page}");
        assert!(page.contains("Dear A &amp; B &lt;Ltd&gt;,"), "{page}");
        // Lines in a paragraph stay lines, and an address in a sentence is a link without the full stop.
        assert!(page.contains("Invoice INV-1 is attached.<br>Pay at <a href=\"https://pay.example/x?a=1&amp;b=2\">https://pay.example/x?a=1&amp;b=2</a>."), "{page}");
        // An address on a line by itself is a button, with the address shown under it.
        assert!(page.contains(">Open the link</a>") && page.contains("word-break:break-all\">https://erp.example/#/reset/abc</p>"), "{page}");
        assert!(!page.contains("<script") && page.matches("<p ").count() == 5);
        // Something only pretending to be an address is left as words.
        assert!(!html_of("javascript:alert(1) and <a href=x>", "Co", false).contains("<a "));
    }

    #[test]
    fn a_formatted_message_carries_the_plain_one_and_any_file() {
        let from: Mailbox = "a@example.com".parse().unwrap();
        let plain = String::from_utf8(build(from.clone(), "b@example.com", "Hi", "Words".into(), None, None).unwrap().formatted()).unwrap();
        assert!(plain.contains("text/plain") && !plain.contains("multipart"));
        let both = String::from_utf8(build(from.clone(), "b@example.com", "Hi", "Words".into(), Some(Page { html: "<p>Words</p>".into(), logo: None }), None).unwrap().formatted()).unwrap();
        assert!(both.contains("multipart/alternative") && both.contains("text/plain") && both.contains("text/html"), "{both}");
        let filed = String::from_utf8_lossy(&build(from, "b@example.com", "Hi", "Words".into(), Some(Page { html: "<p>Words</p>".into(), logo: None }), Some(("a.pdf".into(), b"%PDF".to_vec()))).unwrap().formatted()).into_owned();
        assert!(filed.contains("multipart/mixed") && filed.contains("multipart/alternative") && filed.contains("application/pdf"), "{filed}");
        // A logo travels inside the message, tied to the page that shows it, with the name still in words.
        let page = html_of("Words", "Co", true);
        assert!(page.contains("src=\"cid:company-logo\"") && page.contains(">Co</td>"), "{page}");
        let from: Mailbox = "a@example.com".parse().unwrap();
        let pictured = String::from_utf8_lossy(&build(from, "b@example.com", "Hi", "Words".into(), Some(Page { html: page, logo: Some(vec![0xFF, 0xD8, 0xFF]) }), None).unwrap().formatted()).into_owned();
        assert!(pictured.contains("multipart/alternative") && pictured.contains("multipart/related") && pictured.contains("image/jpeg") && pictured.contains("Content-ID: <company-logo>") && pictured.contains("inline"), "{pictured}");
    }
}
