use std::{path::PathBuf, process::ExitCode};

use ioncore::{EMBEDDING_DIMENSIONS, Profile};
use tokio::runtime::Builder;
use tracing_subscriber::EnvFilter;

mod app;

#[derive(Default)]
struct Options {
    directory: Option<PathBuf>,
    private: bool,
    check: bool,
    smoke: bool,
    force_x11: bool,
}

impl Options {
    fn parse() -> Result<Self, &'static str> {
        let mut options = Self::default();
        let mut args = std::env::args_os().skip(1);
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--profile") if options.directory.is_none() => {
                    let dir = args
                        .next()
                        .filter(|value| {
                            !value.is_empty() && !value.as_encoded_bytes().starts_with(b"-")
                        })
                        .ok_or("--profile requires a directory")?;
                    options.directory = Some(dir.into());
                }
                Some("--private") => options.private = true,
                Some("--profile-check") => options.check = true,
                Some("--surface-smoke") => options.smoke = true,
                Some("--x11") => options.force_x11 = true,
                _ => {
                    return Err(
                        "usage: ioncore [--profile DIR] [--private] [--profile-check | --surface-smoke] [--x11]",
                    );
                }
            }
        }
        if options.check && options.smoke {
            return Err("--profile-check and --surface-smoke cannot be combined");
        }
        Ok(options)
    }
}

async fn check_profile(profile: &Profile) -> Result<(), Box<dyn std::error::Error>> {
    if profile.is_private() {
        println!("private profile, storage disabled");
        return Ok(());
    }
    let history = !profile.recent_visits(1).await?.is_empty();
    let bookmarks = !profile.bookmarks(1).await?.is_empty();
    let vector = vec![0.0; EMBEDDING_DIMENSIONS];
    let vectors = !profile
        .search(String::new(), Some(vector), 1)
        .await?
        .is_empty();
    println!("history={history} bookmarks={bookmarks} vectors={vectors}");
    Ok(())
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let options = Options::parse()?;
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("ioncore-io")
        .enable_all()
        .build()?;
    let profile = runtime.block_on(Profile::open(options.directory, options.private))?;
    let result = if options.check {
        runtime.block_on(check_profile(&profile))
    } else {
        app::run(&profile, options.smoke, options.force_x11)
    };
    runtime.block_on(profile.close())?;
    result
}

fn main() -> ExitCode {
    if let Err(error) = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .try_init()
    {
        eprintln!("Cannot initialize diagnostics: {error}");
        return ExitCode::FAILURE;
    }

    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Ioncore: {error}");
            ExitCode::FAILURE
        }
    }
}
