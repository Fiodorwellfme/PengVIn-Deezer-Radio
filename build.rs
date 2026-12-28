// SPDX-License-Identifier: GPL-3.0-or-later
fn main() {
    for path in ["backend", "include", "logo.png"] {
        println!("cargo:rerun-if-changed={path}");
    }
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++20")
        .pic(true)
        .include("backend")
        .include("include")
        .flag("-fvisibility=hidden")
        .flag("-pthread")
        .warnings_into_errors(true)
        // The C++ runtime is linked in (below), so the mod loads on distros with an older GCC.
        .cpp_link_stdlib(None);
    // Emit native dependencies after the static backend so link order also works
    // with toolchains that drop unused dynamic libraries.
    let libraries: Vec<_> = ["dbus-1", "libpipewire-0.3", "libcurl"]
        .into_iter()
        .inspect(|&name| {
            let library = pkg_config::Config::new()
                .cargo_metadata(false)
                .probe(name)
                .unwrap_or_else(|e| panic!("Deezer Radio needs {name}: {e}"));
            for path in library.include_paths {
                build.include(path);
            }
        })
        .collect();
    for source in [
        "mpris",
        "pipewire_audio",
        "runtime",
        "artwork",
        "desktop",
        "library",
    ] {
        build.file(format!("backend/{source}.cpp"));
    }
    build.compile("radio_backend");
    link_cpp_runtime(&build);
    // Linked whole, after libstdc++, so its symbols are there when libstdc++ needs them.
    cc::Build::new()
        .file("backend/compat/glibc.c")
        .std("c11")
        .pic(true)
        .warnings_into_errors(true)
        .cargo_metadata(false)
        .compile("radio_compat");
    println!(
        "cargo:rustc-link-search=native={}",
        std::env::var("OUT_DIR").expect("OUT_DIR")
    );
    println!("cargo:rustc-link-lib=static:+whole-archive=radio_compat");
    for name in libraries {
        pkg_config::probe_library(name).expect("native dependency already checked");
    }
}

/// Links libstdc++ statically: a library built with a new GCC needs a libstdc++ at least as new,
/// which older distros don't have. The mod exports only its C entry points, so the copy stays
/// private to it. Falls back to the shared library where no static one is installed.
fn link_cpp_runtime(build: &cc::Build) {
    let compiler = build.get_compiler();
    let found = std::process::Command::new(compiler.path())
        .arg("-print-file-name=libstdc++.a")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|p| std::path::PathBuf::from(p.trim()))
        .filter(|p| p.is_absolute() && p.is_file());
    match found.as_deref().and_then(std::path::Path::parent) {
        Some(dir) => {
            println!("cargo:rustc-link-search=native={}", dir.display());
            println!("cargo:rustc-link-lib=static=stdc++");
        }
        None => {
            println!(
                "cargo:warning=no static libstdc++ found; the mod will need the system's libstdc++"
            );
            println!("cargo:rustc-link-lib=dylib=stdc++");
        }
    }
}
