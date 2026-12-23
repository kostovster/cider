use anyhow::{Context as _, Result};
use rustix::process::{Resource, Rlimit};

// The address space the child may map: the binary, a current-thread runtime and
// one file's read or decode fit well inside it, so only a parser running away
// reaches it.
const MAX_ADDRESS_SPACE: u64 = 1 << 30;

/// Waits for `answer` in this child process, its address space bounded first.
pub fn run<Answer, Failure>(answer: Answer) -> Result<()>
where
    Answer: Future<Output = Result<(), Failure>>,
    Failure: std::error::Error + Send + Sync + 'static,
{
    rustix::process::setrlimit(
        Resource::As,
        Rlimit {
            current: Some(MAX_ADDRESS_SPACE),
            maximum: Some(MAX_ADDRESS_SPACE),
        },
    )
    .context("bound the child process's address space")?;
    tokio::runtime::Builder::new_current_thread()
        .build()
        .context("build the child process's runtime")?
        .block_on(answer)
        .context("answer about the file")
}
