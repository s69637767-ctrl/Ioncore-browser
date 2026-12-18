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
    browser_smoke: Option<String>,
    force_x11: bool,
    release: Option<PathBuf>,
}

impl Options {
    fn parse() -> Result<Self, &'static str> {
        let mut options = Self::default();
        let mut args = std::env::args_os().skip(1).peekable();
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
                Some("--browser-smoke") => {
                    let url = args
                        .peek()
                        .and_then(|value| value.to_str())
                        .filter(|value| !value.is_empty() && !value.starts_with('-'))
                        .map(str::to_owned);
                    options.browser_smoke = Some(match url {
                        Some(url) => {
                            args.next();
                            url
                        }
                        None => "https://example.com/".into(),
                    });
                }
                Some("--x11") => options.force_x11 = true,
                Some("--release") => {
                    let dir = args
                        .peek()
                        .and_then(|value| value.to_str())
                        .filter(|value| !value.is_empty() && !value.starts_with('-'))
                        .map(PathBuf::from);
                    if dir.is_some() {
                        args.next();
                    }
                    options.release = Some(dir.unwrap_or_else(|| PathBuf::from("ioncore-release")));
                }
                _ => {
                    return Err(
                        "usage: ioncore [--profile DIR] [--private] [--profile-check | --surface-smoke | --browser-smoke [URL] | --release [DIR]] [--x11]",
                    );
                }
            }
        }
        if options.check && options.smoke {
            return Err("--profile-check and --surface-smoke cannot be combined");
        }
        if options.browser_smoke.is_some() && (options.check || options.smoke) {
            return Err("--browser-smoke cannot be combined with other smoke or check modes");
        }
        Ok(options)
    }
}

/// Assembles a self-contained release bundle: the built binary plus the CEF
/// runtime it needs at start-up (library, resources, locales, SwiftShader and
/// its Vulkan ICD) and a freedesktop `.desktop` launcher.
fn assemble_release(target: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let native = std::env::var_os("IONCORE_NATIVE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/kila/ioncore-native"));
    let out = std::env::var_os("IONCORE_CEF_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| native.join("chromium/src/out/Release_GN_x64"));

    let exe = std::env::current_exe()?;
    std::fs::create_dir_all(target)?;
    let bundled = target.join("ioncore");
    if bundled != exe {
        std::fs::copy(&exe, &bundled)?;
        let bytes = std::fs::read(&bundled)?;
        // Rewrite the DT_RUNPATH string in place: the replacement
        // "$ORIGIN\0..." is shorter and NUL-padded, so all other string-table
        // entries keep their offsets.
        let needle = format!("\0{}\0", out.display()).into_bytes();
        let patched = match bytes
            .windows(needle.len())
            .position(|window| window == needle.as_slice())
        {
            Some(position) => {
                let mut patched = bytes;
                let replacement = b"$ORIGIN\0";
                patched[position + 1..position + 1 + replacement.len()]
                    .copy_from_slice(replacement);
                for byte in
                    &mut patched[position + 1 + replacement.len()..position + needle.len() - 1]
                {
                    *byte = 0;
                }
                std::fs::write(&bundled, patched)?;
                true
            }
            None => false,
        };
        if !patched {
            return Err(
                "cannot make the bundle self-contained: ELF runpath not found to rewrite".into(),
            );
        }
    }

    let mut copied = 0usize;
    for name in [
        "libcef.so",
        "libEGL.so",
        "libGLESv2.so",
        "libvulkan.so.1",
        "icudtl.dat",
        "resources.pak",
        "chrome_100_percent.pak",
        "chrome_200_percent.pak",
        "snapshot_blob.bin",
        "v8_context_snapshot.bin",
        "libvk_swiftshader.so",
        "vk_swiftshader_icd.json",
    ] {
        let source = out.join(name);
        if source.exists() {
            std::fs::copy(&source, target.join(name))?;
            copied += 1;
        }
    }
    let locales = out.join("locales");
    if locales.is_dir() {
        let target_locales = target.join("locales");
        std::fs::create_dir_all(&target_locales)?;
        for entry in std::fs::read_dir(&locales)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                std::fs::copy(entry.path(), target_locales.join(entry.file_name()))?;
                copied += 1;
            }
        }
    }
    if !target.join("libcef.so").exists() {
        return Err(format!(
            "CEF runtime not found under {}; build with tools/build_cef.py or set IONCORE_CEF_OUT",
            out.display()
        )
        .into());
    }

    // Chromium links the shell against component shared libraries; copy the
    // full transitive closure that `ldd` resolves into the CEF output tree.
    loop {
        let listing = std::process::Command::new("ldd").arg(&exe).output()?;
        let text = String::from_utf8_lossy(&listing.stdout).into_owned();
        let unresolved: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("not found"))
            .collect();
        if !unresolved.is_empty() {
            return Err(format!(
                "release bundle is incomplete, unresolved libraries: {}",
                unresolved.join("; ")
            )
            .into());
        }
        let mut added = 0usize;
        for line in text.lines() {
            let Some((_, rest)) = line.split_once("=> ") else {
                continue;
            };
            let path = rest.split_whitespace().next().unwrap_or("");
            let source = std::path::Path::new(path);
            let Some(name) = source.file_name() else {
                continue;
            };
            if source.starts_with(&out) && !target.join(name).exists() {
                std::fs::copy(source, target.join(name))?;
                copied += 1;
                added += 1;
            }
        }
        if added == 0 {
            break;
        }
    }

    let desktop = format!(
        "[Desktop Entry]\nType=Application\nName=Ioncore\nExec={}\nIcon=ioncore\nCategories=Network;WebBrowser;\n",
        std::fs::canonicalize(target.join("ioncore"))?.display()
    );
    std::fs::write(target.join("ioncore.desktop"), desktop)?;
    println!(
        "Release bundle assembled in {} ({copied} CEF files).",
        target.display()
    );
    Ok(())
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
    if let Some(target) = options.release {
        return assemble_release(&target);
    }
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("ioncore-io")
        .enable_all()
        .build()?;
    let profile = runtime.block_on(Profile::open(options.directory, options.private))?;
    #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
    {
        if options.check {
            let result = runtime.block_on(check_profile(&profile));
            runtime.block_on(profile.close())?;
            result
        } else {
            app::run(
                profile,
                options.smoke,
                options.browser_smoke,
                options.force_x11,
            )
        }
    }
    #[cfg(not(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64")))]
    {
        if options.browser_smoke.is_some() {
            runtime.block_on(profile.close())?;
            return Err("--browser-smoke requires a build with the cef-shell feature".into());
        }
        let result = if options.check {
            runtime.block_on(check_profile(&profile))
        } else {
            app::run(&profile, options.smoke, options.force_x11)
        };
        runtime.block_on(profile.close())?;
        result
    }
}

fn main() -> ExitCode {
    #[cfg(all(feature = "cef-shell", target_os = "linux", target_arch = "x86_64"))]
    if let Some(code) = ioncore::shell::cef::execute_process() {
        return match u8::try_from(code) {
            Ok(code) => ExitCode::from(code),
            Err(_) => ExitCode::FAILURE,
        };
    }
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
