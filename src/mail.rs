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
pub fn build(from: Mailbox, to: &str, subject: &str, body: String, attachment: Option<(String, Vec<u8>)>) -> Result<Message> {
    let builder = Message::builder().from(from).to(to.parse().context("recipient address")?).subject(subject);
    Ok(match attachment {
        Some((name, bytes)) => {
            let kind = ContentType::parse(mime_guess::from_path(&name).first_or_octet_stream().essence_str()).context("content type")?;
            builder.multipart(MultiPart::mixed().singlepart(SinglePart::plain(body)).singlepart(Attachment::new(name).body(bytes, kind)))?
        }
        None => builder.header(ContentType::TEXT_PLAIN).body(body)?,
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
        self.send_with(to, subject, body, None).await
    }

    pub async fn send_with(&self, to: &str, subject: &str, body: String, attachment: Option<(String, Vec<u8>)>) -> Result<()> {
        match self {
            Mailer::None => anyhow::bail!("email is not configured"),
            Mailer::Capture(v) => {
                v.lock().unwrap_or_else(|e| e.into_inner()).push(Sent { to: to.into(), subject: subject.into(), body, attachment });
                Ok(())
            }
            Mailer::Smtp { transport, from } => {
                let msg = build(from.clone(), to, subject, body, attachment)?;
                transport.send(msg).await.context("send email")?;
                Ok(())
            }
        }
    }
}
