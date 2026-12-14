//! Rebuilds the crate when a translation changes: `rust_i18n::i18n!` reads `locales/` at compile
//! time, and Cargo does not know to look there.
//!
//! On Windows it also builds libarchive in (`third_party/libarchive/PROSTOR.md`): RAR is read in
//! this process on Windows 10 and 11 alike, with nothing installed. Built with libarchive's own
//! CMake (the same on MSVC and mingw-w64), as a static library, without any of the libraries it
//! can use: none is needed for RAR.

use std::path::PathBuf;

/// libarchive's switches: the library alone, read and write code for every format it has, none
/// of the libraries it can use, no programs, tests, install or warnings-as-errors.
const LIBARCHIVE_OPTIONS: [(&str, &str); 27] = [
    ("BUILD_SHARED_LIBS", "OFF"),
    ("ENABLE_TAR", "OFF"),
    ("ENABLE_CPIO", "OFF"),
    ("ENABLE_CAT", "OFF"),
    ("ENABLE_UNZIP", "OFF"),
    ("ENABLE_TEST", "OFF"),
    ("ENABLE_INSTALL", "OFF"),
    ("ENABLE_WERROR", "OFF"),
    ("ENABLE_OPENSSL", "OFF"),
    ("ENABLE_MBEDTLS", "OFF"),
    ("ENABLE_NETTLE", "OFF"),
    ("ENABLE_CNG", "OFF"),
    ("ENABLE_LIBB2", "OFF"),
    ("ENABLE_LZ4", "OFF"),
    ("ENABLE_LZO", "OFF"),
    ("ENABLE_LZMA", "OFF"),
    ("ENABLE_ZSTD", "OFF"),
    ("ENABLE_ZLIB", "OFF"),
    ("ENABLE_BZip2", "OFF"),
    ("ENABLE_LIBXML2", "OFF"),
    ("ENABLE_EXPAT", "OFF"),
    ("ENABLE_WIN32_XMLLITE", "OFF"),
    ("ENABLE_PCREPOSIX", "OFF"),
    ("ENABLE_PCRE2POSIX", "OFF"),
    ("ENABLE_ICONV", "OFF"),
    ("ENABLE_ACL", "OFF"),
    ("ENABLE_XATTR", "OFF"),
];

fn main() {
    println!("cargo:rerun-if-changed=locales");
    println!("cargo:rerun-if-env-changed=PROSTOR_UNRAR_SHA256");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        build_libarchive();
    }
}

fn build_libarchive() {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../third_party/libarchive");
    println!("cargo:rerun-if-changed={}", source.display());
    let mut config = cmake::Config::new(&source);
    for (option, value) in LIBARCHIVE_OPTIONS {
        config.define(option, value);
    }
    // The C runtime the way Rust links it here (`.cargo/config.toml`: `+crt-static`, the static
    // one, /MT): a library built for the other fails to link on MSVC.
    let static_crt = std::env::var("CARGO_CFG_TARGET_FEATURE")
        .is_ok_and(|features| features.split(',').any(|f| f == "crt-static"));
    config.define("MSVC_USE_STATIC_CRT", if static_crt { "ON" } else { "OFF" });
    config.static_crt(static_crt);
    // Optimized whatever the Rust profile: a debug libarchive reads a big RAR slowly.
    let built = config
        .profile("Release")
        .build_target("archive_static")
        .build();
    let library = built.join("build").join("libarchive");
    println!("cargo:rustc-link-search=native={}", library.display());
    // Visual Studio's generator puts it under the configuration's name.
    println!(
        "cargo:rustc-link-search=native={}",
        library.join("Release").display()
    );
    println!("cargo:rustc-link-lib=static=archive");
    println!("cargo:rustc-link-lib=dylib=bcrypt");
    println!("cargo:rustc-link-lib=dylib=advapi32");
}
