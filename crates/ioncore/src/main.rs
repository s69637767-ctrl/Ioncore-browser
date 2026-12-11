use std::process::ExitCode;
use tracing_subscriber::EnvFilter;

mod app;

fn main() -> ExitCode {
    if let Err(error) = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .try_init()
    {
        eprintln!("Cannot initialize diagnostics: {error}");
        return ExitCode::FAILURE;
    }

    let smoke = std::env::args().any(|argument| argument == "--surface-smoke");
    let force_x11 = std::env::args().any(|argument| argument == "--x11");
    match app::run(smoke, force_x11) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Ioncore: {error}");
            ExitCode::FAILURE
        }
    }
}
