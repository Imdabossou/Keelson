//! Runs on a PC beside the printers. Asks Keelson for anything to print and hands it to the system's print command.
//!
//! KEELSON_URL          The address of Keelson, starting https://
//! KEELSON_PRINT_TOKEN  The agent's key, from Print agents
//! PRINT_COMMAND        Default on Linux and macOS: lp -d {printer} -n {copies} {file}. Windows needs one set, such as SumatraPDF's.
//! POLL_SECONDS         How often to ask, default 5
use keelson::print_agent::{Agent, check_address};
use std::time::Duration;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let need = |k: &str| std::env::var(k).map_err(|_| anyhow::anyhow!("Set {k}."));
    let base = need("KEELSON_URL")?.trim_end_matches('/').to_string();
    check_address(&base)?;
    let command = match std::env::var("PRINT_COMMAND") {
        Ok(c) => c,
        Err(_) if cfg!(windows) => anyhow::bail!("Set PRINT_COMMAND, for example: SumatraPDF.exe -print-to {{printer}} {{file}}"),
        Err(_) => "lp -d {printer} -n {copies} {file}".to_string(),
    };
    let seconds = std::env::var("POLL_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(5u64).max(1);
    let agent = Agent { base, token: need("KEELSON_PRINT_TOKEN")?, command, http: reqwest::Client::builder().timeout(Duration::from_secs(60)).build()? };
    println!("Waiting for print jobs.");
    loop {
        match agent.run_once().await {
            Ok(0) => {}
            Ok(n) => println!("Dealt with {n} print jobs."),
            Err(e) => eprintln!("Could not reach Keelson: {e:#}"),
        }
        tokio::time::sleep(Duration::from_secs(seconds)).await;
    }
}
