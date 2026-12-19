//! Sending email, through the mail server set in the environment.

use std::env;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use lettre::message::{header::ContentType, Mailbox};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{Address, AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

/// How long the mail server may take to answer: someone is waiting for it.
const TIMEOUT: Duration = Duration::from_secs(20);

type Smtp = AsyncSmtpTransport<Tokio1Executor>;

pub struct Mailer {
    smtp: Smtp,
    from: Mailbox,
}

impl Mailer {
    pub fn new(smtp: Smtp, from: Address) -> Self {
        Self {
            smtp,
            from: Mailbox::new(Some("Movie Match".into()), from),
        }
    }

    /// The mail server in `SMTP_HOST`, `SMTP_USERNAME` and `SMTP_PASSWORD`, always over TLS
    /// (port 465). `EMAIL_FROM` is only needed if the username isn't the address to send
    /// from. `None` if none are set; only some is an error, as sign-ins would silently go
    /// without their codes.
    pub fn from_env() -> Result<Option<Self>> {
        let set = |name: &str| env::var(name).ok().filter(|value| !value.trim().is_empty());
        let names = ["SMTP_HOST", "SMTP_USERNAME", "SMTP_PASSWORD"];
        let (host, username, password) = match names.map(set) {
            [Some(host), Some(username), Some(password)] => (host, username, password),
            [None, None, None] => return Ok(None),
            _ => bail!("to send email, set all of {}", names.join(", ")),
        };
        let from = set("EMAIL_FROM").unwrap_or_else(|| username.clone());
        let from = from.trim().parse().with_context(|| {
            format!("can't send email from {from}: set EMAIL_FROM to an email address")
        })?;
        let smtp = Smtp::relay(host.trim())
            .with_context(|| format!("can't send email through {host}"))?
            .credentials(Credentials::new(username, password))
            .timeout(Some(TIMEOUT))
            .build();
        Ok(Some(Self::new(smtp, from)))
    }

    pub async fn send(&self, to: &Address, subject: &str, text: String) -> Result<()> {
        let message = Message::builder()
            .from(self.from.clone())
            .to(Mailbox::new(None, to.clone()))
            .subject(subject)
            .header(ContentType::TEXT_PLAIN)
            .body(text)
            .context("could not write an email")?;
        let sent = self.smtp.send(message).await;
        sent.map(drop).context("could not send an email")
    }
}
