use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use cider_import::settle::fingerprint;
use clap::Args;

use crate::child;

/// One file to fingerprint.
#[derive(Debug, Args)]
pub struct Request {
    #[arg(long = fingerprint::SPAN_FLAG, value_name = "MS")]
    span_ms: u64,
    #[arg(value_name = "FILE")]
    file: PathBuf,
}

impl Request {
    pub fn run(&self) -> Result<()> {
        child::run(fingerprint::answer(
            &self.file,
            Duration::from_millis(self.span_ms),
            std::io::stdout().lock(),
        ))
    }
}
