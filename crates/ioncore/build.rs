use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

type BuildResult<T> = Result<T, Box<dyn std::error::Error>>;

fn copy_tree(from: &Path, to: &Path) -> BuildResult<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&source, &target)?;
        } else {
            fs::copy(&source, &target)?;
        }
    }
    Ok(())
}

fn main() -> BuildResult<()> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../native/cef_shell/cef_shell.cc");
    println!("cargo:rerun-if-changed=../../native/cef_shell/cef_shell.h");
    println!("cargo:rerun-if-env-changed=IONCORE_NATIVE");
    println!("cargo:rerun-if-env-changed=IONCORE_CEF_OUT");
    println!("cargo:rerun-if-changed=../../tools/make_font_atlas.py");
    println!("cargo:rerun-if-env-changed=IONCORE_FONT");
    if env::var_os("CARGO_FEATURE_CEF_SHELL").is_none() {
        return Ok(());
    }
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    let font_atlas = out_dir.join("font_atlas.bin");
    let script = manifest.join("../../tools/make_font_atlas.py");
    let font_status = Command::new("python3")
        .arg(&script)
        .arg("--output")
        .arg(&font_atlas)
        .status()?;
    if !font_status.success() {
        return Err(format!(
            "generating shell font atlas with {} failed (requires Pillow and DejaVuSans)",
            script.display()
        )
        .into());
    }

    let native = env::var_os("IONCORE_NATIVE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/kila/ioncore-native"));
    let src = native.join("chromium/src");
    let out = env::var_os("IONCORE_CEF_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| src.join("out/Release_GN_x64"));
    for required in [
        out.join("libcef.so"),
        out.join("obj/cef/libcef_dll_wrapper.a"),
        src.join("cef/include/cef_app.h"),
        src.join("third_party/llvm-build/Release+Asserts/bin/clang++"),
    ] {
        if !required.exists() {
            return Err(format!(
                "cef-shell requires a built Chromium/CEF tree; missing {}. Build with tools/build_cef.py or point IONCORE_NATIVE / IONCORE_CEF_OUT at the build.",
                required.display()
            )
            .into());
        }
    }

    let headers = out_dir.join("cef-header-root");
    if headers.exists() {
        fs::remove_dir_all(&headers)?;
    }
    copy_tree(&src.join("cef/include"), &headers.join("include"))?;
    fs::create_dir_all(headers.join("include/base/internal"))?;
    for generated in ["cef_config.h", "cef_api_versions.h"] {
        fs::copy(
            out.join("gen/cef/include").join(generated),
            headers.join("include").join(generated),
        )?;
    }
    fs::copy(
        src.join("net/base/net_error_list.h"),
        headers.join("include/base/internal/cef_net_error_list.h"),
    )?;

    let cxx = src.join("third_party/llvm-build/Release+Asserts/bin/clang++");
    let llvm_ar = src.join("third_party/llvm-build/Release+Asserts/bin/llvm-ar");
    let sysroot = src.join("build/linux/debian_bullseye_amd64-sysroot");
    let libcxx_include = out.join("gen/third_party/libc++/src/include");
    let libcxxabi_include = src.join("third_party/libc++abi/src/include");
    let libcxx_root = src.join("buildtools/third_party/libc++");
    let object = out_dir.join("cef_shell.o");
    let archive = out_dir.join("libioncore_cef_shell.a");
    let source =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR")?).join("../../native/cef_shell/cef_shell.cc");
    let source = fs::canonicalize(source)?;

    let compile = Command::new(&cxx)
        .args([
            "-std=c++17",
            "-O2",
            "-fno-exceptions",
            "-fno-rtti",
            "-fPIC",
            "-Werror",
            "-Wformat",
            "-nostdinc++",
            "--target=x86_64-unknown-linux-gnu",
            "-DUSING_CEF_SHARED",
            "-D__STDC_CONSTANT_MACROS",
            "-D__STDC_FORMAT_MACROS",
            "-D_FILE_OFFSET_BITS=64",
            "-D_LARGEFILE_SOURCE",
            "-D_LARGEFILE64_SOURCE",
            "-D_GNU_SOURCE",
            "-D_LIBCPP_HARDENING_MODE=_LIBCPP_HARDENING_MODE_EXTENSIVE",
            "-D_LIBCPP_INSTRUMENTED_WITH_ASAN=0",
            "-DNDEBUG",
            "-DDCHECK_ALWAYS_ON=1",
        ])
        .arg(format!("--sysroot={}", sysroot.display()))
        .arg(format!("-I{}", libcxx_root.display()))
        .arg(format!("-isystem{}", libcxx_include.display()))
        .arg(format!("-isystem{}", libcxxabi_include.display()))
        .arg(format!("-I{}", headers.display()))
        .arg("-c")
        .arg(&source)
        .arg("-o")
        .arg(&object)
        .status()?;
    if !compile.success() {
        return Err("compiling native/cef_shell glue failed".into());
    }

    let archive_status = Command::new(&llvm_ar)
        .arg("rcs")
        .arg(&archive)
        .arg(&object)
        .status()?;
    if !archive_status.success() {
        return Err("archiving CEF glue failed".into());
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-search=native={}", out.display());
    println!(
        "cargo:rustc-link-search=native={}",
        out.join("obj/cef").display()
    );
    println!("cargo:rustc-link-lib=static=ioncore_cef_shell");
    println!("cargo:rustc-link-lib=static=cef_dll_wrapper");
    println!(
        "cargo:rustc-link-lib=dylib=base_allocator_partition_allocator_src_partition_alloc_allocator_shim"
    );
    println!("cargo:rustc-link-lib=dylib=cef");
    println!("cargo:rustc-link-lib=dylib=net");
    println!("cargo:rustc-link-lib=dylib=c++");
    println!("cargo:rustc-link-lib=dylib=atomic");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", out.display());
    Ok(())
}
