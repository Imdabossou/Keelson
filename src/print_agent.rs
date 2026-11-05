//! The print agent's own work, kept here so it can be tested against a real server. See `src/bin/print_agent.rs`.
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::path::PathBuf;
use std::process::Stdio;

pub struct Agent {
    pub base: String,
    pub token: String,
    /// The command to run, split on spaces, with {printer}, {copies} and {file} filled in. No shell is involved.
    pub command: String,
    pub http: reqwest::Client,
}

#[derive(Deserialize)]
struct Job {
    id: String,
    copies: i32,
    printer: String,
}

#[derive(Deserialize)]
struct Jobs {
    jobs: Vec<Job>,
}

/// A key and customers' documents only ever cross the network encrypted.
pub fn check_address(base: &str) -> Result<()> {
    let local = ["http://localhost", "http://127.0.0.1", "http://[::1]"].iter().any(|p| base == *p || base.starts_with(&format!("{p}:")) || base.starts_with(&format!("{p}/")));
    if !base.starts_with("https://") && !local {
        bail!("KEELSON_URL has to start with https://");
    }
    Ok(())
}

/// Each word of the command stays one argument, so a printer name with spaces or odd characters can't become anything else.
pub fn command_line(template: &str, printer: &str, copies: i32, file: &str) -> Vec<String> {
    template.split_whitespace().map(|w| w.replace("{printer}", printer).replace("{copies}", &copies.to_string()).replace("{file}", file)).collect()
}

impl Agent {
    /// Prints whatever is waiting. Returns how many jobs it dealt with, printed or not.
    pub async fn run_once(&self) -> Result<usize> {
        let got: Jobs = self.http.get(format!("{}/api/print-agent/jobs", self.base)).bearer_auth(&self.token).send().await?.error_for_status().context("the server refused this agent's key")?.json().await?;
        let count = got.jobs.len();
        for job in got.jobs {
            let outcome = self.print(&job).await;
            let body = match &outcome {
                Ok(()) => serde_json::json!({"ok": true}),
                Err(e) => serde_json::json!({"ok": false, "error": format!("{e:#}")}),
            };
            self.http.post(format!("{}/api/print-agent/jobs/{}/done", self.base, job.id)).bearer_auth(&self.token).json(&body).send().await?.error_for_status()?;
        }
        Ok(count)
    }

    async fn print(&self, job: &Job) -> Result<()> {
        let pdf = self.http.get(format!("{}/api/print-agent/jobs/{}/pdf", self.base, job.id)).bearer_auth(&self.token).send().await?.error_for_status().context("the document could not be fetched")?.bytes().await?;
        let path: PathBuf = std::env::temp_dir().join(format!("keelson-print-{}.pdf", uuid::Uuid::new_v4()));
        std::fs::write(&path, &pdf)?;
        let args = command_line(&self.command, &job.printer, job.copies, &path.to_string_lossy());
        let result = async {
            let Some((program, rest)) = args.split_first() else { bail!("No print command is set.") };
            let out = tokio::process::Command::new(program).args(rest).stdin(Stdio::null()).output().await.with_context(|| format!("{program} could not be started"))?;
            if !out.status.success() {
                bail!("{program} failed: {}", String::from_utf8_lossy(&out.stderr).trim());
            }
            Ok(())
        }
        .await;
        let _ = std::fs::remove_file(&path);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_local_test_server_goes_without_encryption() {
        assert!(check_address("https://erp.example").is_ok());
        assert!(check_address("http://127.0.0.1:3000").is_ok());
        assert!(check_address("http://localhost").is_ok());
        assert!(check_address("http://erp.example").is_err());
        assert!(check_address("http://localhost.evil.example").is_err());
        assert!(check_address("http://127.0.0.1.evil.example").is_err());
    }
    #[test]
    fn a_printer_name_stays_one_argument() {
        let line = command_line("lp -d {printer} -n {copies} {file}", "Bay 2; rm -rf /", 3, "/tmp/a.pdf");
        assert_eq!(line, ["lp", "-d", "Bay 2; rm -rf /", "-n", "3", "/tmp/a.pdf"]);
    }
}
