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
    page_of(&paragraphs(text), company, logo)
}

/// Plain words as the inside of a page: paragraphs, their lines, and links to press.
pub fn paragraphs(text: &str) -> String {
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
    body
}

/// The page around a message: the company's name, and its logo when it has one, above the words.
pub fn page_of(inner: &str, company: &str, logo: bool) -> String {
    // The logo sits above the name, never instead of it: a mail program that hides pictures still says who wrote.
    let picture = if logo { format!("<img src=\"cid:{LOGO_ID}\" alt=\"\" style=\"display:block;max-height:56px;max-width:240px;margin:0 0 10px;border:0\">") } else { String::new() };
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><meta name=\"color-scheme\" content=\"light dark\"></head>\
<body style=\"margin:0;padding:24px 12px;font-family:-apple-system,'Segoe UI',Roboto,Helvetica,Arial,sans-serif;font-size:16px;line-height:1.5\">\
<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\"><tr><td align=\"center\">\
<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" style=\"max-width:600px;text-align:left\">\
<tr><td style=\"padding:0 0 14px;font-size:18px;font-weight:700;border-bottom:1px solid #888888\">{picture}{}</td></tr>\
<tr><td style=\"padding:20px 0 0\">{inner}</td></tr></table></td></tr></table></body></html>",
        escape(company)
    )
}

/// What an email says. The words always go as plain text as well, for mail programs that show only text.
#[derive(Clone, Debug, PartialEq)]
pub struct Body {
    pub text: String,
    /// Wording written with formatting, already made safe. Without it, a formatted email lays the plain words out.
    pub html: Option<String>,
    /// Sent as the words alone, with no page.
    pub plain: bool,
}

impl From<String> for Body {
    fn from(text: String) -> Self {
        Body { text, html: None, plain: false }
    }
}

impl Body {
    /// The inside of the page, or none for a plain text email.
    pub fn inner(&self) -> Option<String> {
        (!self.plain).then(|| self.html.clone().unwrap_or_else(|| paragraphs(&self.text)))
    }
}

/// The elements formatted wording can hold. The editor makes the first few; the rest can be written in its HTML view.
pub const TAGS: &[&str] = &["p", "div", "span", "br", "hr", "strong", "b", "em", "i", "u", "s", "h1", "h2", "h3", "h4", "ul", "ol", "li", "a", "blockquote", "table", "thead", "tbody", "tfoot", "tr", "th", "td", "img"];

/// What a style attribute may set: how text and boxes look, never anything that loads or moves things.
pub const STYLES: &[&str] = &[
    "color", "background-color", "font-family", "font-size", "font-weight", "font-style", "text-align", "text-decoration", "text-transform", "line-height", "letter-spacing", "white-space", "vertical-align",
    "padding", "padding-top", "padding-right", "padding-bottom", "padding-left", "margin", "margin-top", "margin-right", "margin-bottom", "margin-left",
    "border", "border-top", "border-right", "border-bottom", "border-left", "border-color", "border-style", "border-width", "border-radius", "border-collapse",
    "width", "max-width", "min-width", "height", "display",
];

/// Formatting someone wrote, kept to what an email can safely carry: paragraphs, headings, text styles, lists, quotes,
/// links, tables and pictures from the web, with styles limited to how things look. Scripts, forms, frames, stylesheets
/// and anything that runs go, keeping their words. While a template is saved, a link or picture can still be a
/// {{variable}}; once filled in for sending, links have to be web or mail addresses and pictures web addresses.
pub fn clean(html: &str, sending: bool) -> String {
    use std::collections::{HashMap, HashSet};
    let cells: HashSet<&str> = ["colspan", "rowspan", "align", "valign", "width"].into();
    let attrs: HashMap<&str, HashSet<&str>> = [
        ("a", ["href", "title"].into()),
        ("img", ["src", "alt", "width", "height"].into()),
        ("table", ["width", "align", "cellpadding", "cellspacing", "border", "role"].into()),
        ("td", cells.clone()),
        ("th", cells),
        ("p", ["align"].into()),
        ("div", ["align"].into()),
    ]
    .into();
    let mut b = ammonia::Builder::default();
    b.tags(TAGS.iter().copied().collect())
        .generic_attributes(["style"].into())
        .filter_style_properties(STYLES.iter().copied().collect())
        .tag_attributes(attrs)
        .url_schemes(["http", "https", "mailto"].into())
        .link_rel(Some("noopener noreferrer"));
    b.url_relative(if sending { ammonia::UrlRelative::Deny } else { ammonia::UrlRelative::PassThrough });
    let out = b.clean(html).to_string();
    // A style can't fetch anything, whatever its property.
    if out.contains("url(") || out.contains("expression(") { strip_style_fetches(&out) } else { out }
}

fn strip_style_fetches(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some(i) = rest.find("style=\"") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 7..];
        let Some(end) = after.find('"') else { break };
        let value = after[..end].replace("&quot;", "\"");
        let kept: Vec<&str> = value.split(';').filter(|d| !d.contains("url(") && !d.contains("expression(")).collect();
        out.push_str(&format!("style=\"{}\"", kept.join(";").replace('"', "&quot;")));
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn unescape(t: &str) -> String {
    t.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
}

/// The words of formatted wording, for the plain text that goes with it: headings and paragraphs apart, lists as
/// lines that start with a dash or a number, and each link's address after its words. Takes wording that `clean` made.
pub fn text_of_html(html: &str) -> String {
    let mut out = String::new();
    let mut lists: Vec<Option<u32>> = vec![];
    let mut link: Option<(String, usize)> = None;
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        out.push_str(&unescape(&rest[..i].replace('\n', " ")));
        let Some(end) = rest[i..].find('>') else { break };
        let tag = &rest[i + 1..i + end];
        rest = &rest[i + end + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase();
        match (name.as_str(), closing) {
            ("br", _) => out.push('\n'),
            ("p" | "div" | "h1" | "h2" | "h3" | "h4" | "blockquote" | "table", _) => out.push_str("\n\n"),
            ("tr", true) => out.push('\n'),
            ("td" | "th", true) => out.push_str("  "),
            ("hr", _) => out.push_str("\n\n----\n\n"),
            ("img", _) => {
                if let Some(alt) = tag.split("alt=\"").nth(1).and_then(|a| a.split('"').next()).filter(|a| !a.is_empty()) {
                    out.push_str(&unescape(alt));
                }
            }
            ("ul", false) => lists.push(None),
            ("ol", false) => lists.push(Some(0)),
            ("ul" | "ol", true) => {
                lists.pop();
                out.push_str("\n\n");
            }
            ("li", false) => {
                out.push('\n');
                out.push_str(&"  ".repeat(lists.len().saturating_sub(1)));
                match lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        out.push_str(&format!("{n}. "));
                    }
                    _ => out.push_str("- "),
                }
            }
            ("a", false) => {
                let href = tag.split("href=\"").nth(1).and_then(|h| h.split('"').next()).map(unescape);
                link = href.map(|h| (h, out.len()));
            }
            ("a", true) => {
                if let Some((href, at)) = link.take() {
                    let words = out[at..].trim().to_string();
                    let bare = href.strip_prefix("mailto:").unwrap_or(&href);
                    if words != bare && !href.is_empty() {
                        out.push_str(&format!(" ({bare})"));
                    }
                }
            }
            _ => {}
        }
    }
    out.push_str(&unescape(rest));
    // Lines lose the spaces formatting left at their ends, and gaps are never more than one blank line.
    let lines: Vec<&str> = out.lines().map(str::trim_end).collect();
    let mut text = String::new();
    let mut blank = 0;
    for l in lines {
        let l = if l.trim_start().starts_with(['-']) || l.trim_start().chars().next().is_some_and(|c| c.is_ascii_digit()) { l } else { l.trim_start() };
        if l.is_empty() {
            blank += 1;
            continue;
        }
        if !text.is_empty() {
            text.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        blank = 0;
        text.push_str(l);
    }
    text
}

/// Plain words as formatted wording, for a template switched from plain text to formatted.
pub fn html_of_text(text: &str) -> String {
    text.replace("\r\n", "\n").split("\n\n").map(str::trim).filter(|p| !p.is_empty()).map(|p| format!("<p>{}</p>", p.lines().map(escape).collect::<Vec<_>>().join("<br>"))).collect()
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

    #[test]
    fn formatting_keeps_what_an_email_can_carry_and_nothing_that_could_do_harm() {
        let dirty = "<h2 style=\"color:red;position:fixed\" onclick=\"x()\">Hi {{customer}}</h2><p class=\"k\">Pay <b>now</b> <font>please</font><script>alert(1)</script><img src=\"javascript:x\" onerror=\"y()\"></p><style>p{}</style><iframe src=\"https://x.example\"></iframe><form><input></form><a href=\"javascript:alert(1)\">bad</a> <a href=\"{{customer.website}}\">site</a>";
        let saved = clean(dirty, false);
        assert_eq!(saved, "<h2 style=\"color:red\">Hi {{customer}}</h2><p>Pay <b>now</b> please<img></p><a rel=\"noopener noreferrer\">bad</a> <a href=\"{{customer.website}}\" rel=\"noopener noreferrer\">site</a>");
        // Tables, pictures from the web and styles that set how things look are kept; a style can't fetch anything.
        let table = clean("<table width=\"100%\" cellpadding=\"4\"><tr><td align=\"right\" style=\"background-color:#eee;background-image:url(https://t.example/x.gif)\">1</td></tr></table><img src=\"https://acme.example/logo.png\" alt=\"Acme\" width=\"120\"><p style=\"border-left:url(https://t.example/y)\">z</p>", true);
        assert_eq!(table, "<table width=\"100%\" cellpadding=\"4\"><tbody><tr><td align=\"right\" style=\"background-color:#eee\">1</td></tr></tbody></table><img src=\"https://acme.example/logo.png\" alt=\"Acme\" width=\"120\"><p style=\"\">z</p>");
        // Once filled in, a link has to be a real web or mail address.
        let sent = clean("<a href=\"Acme Ltd\">site</a> <a href=\"https://acme.example/?a=1&amp;b=2\">acme</a> <a href=\"mailto:pay@acme.example\">pay@acme.example</a>", true);
        assert_eq!(sent, "<a rel=\"noopener noreferrer\">site</a> <a href=\"https://acme.example/?a=1&amp;b=2\" rel=\"noopener noreferrer\">acme</a> <a href=\"mailto:pay@acme.example\" rel=\"noopener noreferrer\">pay@acme.example</a>");
    }

    #[test]
    fn formatted_wording_reads_the_same_as_plain_text() {
        let html = clean("<h2>Invoice INV-1</h2><p>Dear Acme &amp; Co,<br>please pay <b>£120.00</b> by 1 May.</p><ul><li>Joinery</li><li>Fitting</li></ul><ol><li>Pay</li><li>Tell us</li></ol><p>See <a href=\"https://acme.example/pay\">our site</a> or mail <a href=\"mailto:a@b.example\">a@b.example</a>.</p>", true);
        assert_eq!(text_of_html(&html), "Invoice INV-1\n\nDear Acme & Co,\nplease pay £120.00 by 1 May.\n\n- Joinery\n- Fitting\n\n1. Pay\n2. Tell us\n\nSee our site (https://acme.example/pay) or mail a@b.example.");
        // And back: plain words become paragraphs, escaped.
        assert_eq!(html_of_text("Dear <Acme>,\nhello\n\nThanks"), "<p>Dear &lt;Acme&gt;,<br>hello</p><p>Thanks</p>");
        assert_eq!(Body::from("A\n\nB".to_string()).inner().unwrap(), paragraphs("A\n\nB"));
        assert_eq!(Body { text: "A".into(), html: None, plain: true }.inner(), None);
    }
}
