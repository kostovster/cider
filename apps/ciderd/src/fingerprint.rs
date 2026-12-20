use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result};
use cider_import::settle::fingerprint;
use clap::Args;
use rustix::process::{Resource, Rlimit};

// The address space the child may map: the binary, a current-thread runtime and
// one decode fit well inside it, so only a decoder running away reaches it.
const MAX_ADDRESS_SPACE: u64 = 1 << 30;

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
        rustix::process::setrlimit(
            Resource::As,
            Rlimit {
                current: Some(MAX_ADDRESS_SPACE),
                maximum: Some(MAX_ADDRESS_SPACE),
            },
        )
        .context("bound the fingerprint process's address space")?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .context("build the fingerprint runtime")?;
        let span = Duration::from_millis(self.span_ms);
        runtime
            .block_on(fingerprint::answer(
                &self.file,
                span,
                std::io::stdout().lock(),
            ))
            .context("answer the audio file's fingerprint")
    }
}
