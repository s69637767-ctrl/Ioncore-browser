use std::process::ExitCode;
use tracing_subscriber::EnvFilter;

fn main() -> ExitCode {
    if let Err(error) = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .try_init()
    {
        eprintln!("Cannot initialize diagnostics: {error}");
        return ExitCode::FAILURE;
    }

    // The native event loop will own this thread. I/O uses an independent
    // runtime; no block_on, inference or database work belongs on this thread.
    eprintln!("Ioncore: project bootstrap. Native browser integration is not available yet.");
    ExitCode::SUCCESS
}
