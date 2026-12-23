use std::path::PathBuf;

use anyhow::Result;
use cider_import::length;
use clap::Args;

use crate::child;

/// One video file to read the length of.
#[derive(Debug, Args)]
pub struct Request {
    #[arg(value_name = "FILE")]
    file: PathBuf,
}

impl Request {
    pub fn run(&self) -> Result<()> {
        child::run(length::answer(&self.file, std::io::stdout().lock()))
    }
}
