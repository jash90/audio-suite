//! Compiles the vendored libopus 1.5.2 (`third_party/opus`) with the same
//! defines and optimisation level as the Swift package `apple/mac-audio-bridge/ThirdParty/opus`:
//! portable float path, no SIMD or fixed-point variants, no dnn/ features,
//! scratch on the stack (`USE_ALLOCA`). No cmake, no system libopus. The Swift package
//! compiles this very tree: its `Sources/COpus` is a symlink to `third_party/opus`.

use std::path::{Path, PathBuf};

fn c_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for path in entries {
        if path.extension().is_some_and(|e| e == "c") {
            out.push(path);
        }
    }
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/opus");
    let mut files = Vec::new();
    for dir in ["celt", "silk", "silk/float", "src"] {
        c_files(&root.join(dir), &mut files);
    }
    let mut build = cc::Build::new();
    build
        .files(&files)
        .include(root.join("include"))
        .include(root.join("celt"))
        .include(root.join("silk"))
        .include(root.join("silk/float"))
        .include(root.join("src"))
        .define("OPUS_BUILD", None)
        .define("USE_ALLOCA", None)
        .define("HAVE_LRINTF", None)
        .define("HAVE_LRINT", None)
        .define("PACKAGE_VERSION", "\"1.5.2\"")
        // Always optimised, also in debug builds: the decoder runs on the
        // audio thread and libopus at -O0 is several times slower.
        .opt_level(2)
        .warnings(false);
    // On Windows celt/stack_alloc.h takes alloca from <malloc.h> under
    // USE_ALLOCA, so the same defines work for MSVC.
    // Bionic (Android) and musl declare alloca only in <alloca.h>; Darwin
    // and glibc also expose it through <stdlib.h>, so this is harmless there.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        build.define("HAVE_ALLOCA_H", None);
    }
    build.compile("opus");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", root.display());
}
