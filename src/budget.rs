use anyhow::{bail, Result};
use std::io::{IsTerminal, Write};

use crate::usage::Usage;

/// Soft cap: when the day's budget is spent, ask once per run instead of
/// refusing. Non-interactive callers are told how to raise the cap.
pub fn allow(usage: &mut Usage, overridden: &mut bool) -> Result<bool> {
    if *overridden || !usage.spent() {
        return Ok(true);
    }

    println!(
        "daily budget spent: {}/{} upstream calls today.",
        usage.count, usage.limit
    );

    if !std::io::stdin().is_terminal() {
        bail!("daily budget spent; run `gemini-chat budget <n>` to raise it");
    }

    print!("continue anyway? [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    if matches!(line.trim(), "y" | "Y" | "yes") {
        *overridden = true;
        Ok(true)
    } else {
        Ok(false)
    }
}
