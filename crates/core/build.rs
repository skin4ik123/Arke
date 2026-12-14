//! Rebuilds the crate when a translation changes: `rust_i18n::i18n!` reads `locales/` at compile
//! time, and Cargo does not know to look there.
//!
//! On Windows it also builds libarchive in (`third_party/libarchive/PROSTOR.md`): RAR is read in
//! this process on Windows 10 and 11 alike, with nothing installed. Built with libarchive's own
//! CMake (the same on MSVC and mingw-w64), as a static library, without any of the libraries it
//! can use: none is needed for RAR.
//!
//! Everywhere it builds libheif with libde265 in (`third_party/libheif/PROSTOR.md`): HEIC and HEIF
//! pictures, the ones iPhones and many Android phones take, are decoded without the Store's HEIF
//! and paid HEVC extensions Windows needs for them. Both with their own CMake, static, with no
//! other codec, plugin loading, program or test.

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

/// libde265's switches: the decoding library alone, static, no programs, no SDL; its AVX2 kernels
/// are chosen at run time, the AVX-512 ones left out.
const LIBDE265_OPTIONS: [(&str, &str); 8] = [
    ("BUILD_SHARED_LIBS", "OFF"),
    ("ENABLE_SDL", "OFF"),
    ("ENABLE_DECODER", "OFF"),
    ("ENABLE_ENCODER", "OFF"),
    ("ENABLE_SHERLOCK265", "OFF"),
    ("ENABLE_INTERNAL_DEVELOPMENT_TOOLS", "OFF"),
    ("ENABLE_AVX512", "OFF"),
    ("WITH_FUZZERS", "OFF"),
];

/// libheif's switches: static, libde265 built in, every other codec, plugin loading, the
/// programs, tests, documentation and the compressed-header support (zlib) off.
const LIBHEIF_OPTIONS: [(&str, &str); 33] = [
    ("BUILD_SHARED_LIBS", "OFF"),
    ("ENABLE_PLUGIN_LOADING", "OFF"),
    ("WITH_LIBDE265", "ON"),
    ("WITH_LIBDE265_PLUGIN", "OFF"),
    ("WITH_X265", "OFF"),
    ("WITH_KVAZAAR", "OFF"),
    ("WITH_UVG266", "OFF"),
    ("WITH_VVDEC", "OFF"),
    ("WITH_VVENC", "OFF"),
    ("WITH_X264", "OFF"),
    ("WITH_OpenH264_DECODER", "OFF"),
    ("WITH_DAV1D", "OFF"),
    ("WITH_AOM_DECODER", "OFF"),
    ("WITH_AOM_ENCODER", "OFF"),
    ("WITH_SvtEnc", "OFF"),
    ("WITH_RAV1E", "OFF"),
    ("WITH_JPEG_DECODER", "OFF"),
    ("WITH_JPEG_ENCODER", "OFF"),
    ("WITH_OpenJPEG_ENCODER", "OFF"),
    ("WITH_OpenJPEG_DECODER", "OFF"),
    ("WITH_FFMPEG_DECODER", "OFF"),
    ("WITH_OPENJPH_ENCODER", "OFF"),
    ("WITH_UNCOMPRESSED_CODEC", "OFF"),
    ("WITH_WEBCODECS", "OFF"),
    ("WITH_LIBSHARPYUV", "OFF"),
    ("WITH_HEADER_COMPRESSION", "OFF"),
    ("WITH_EXAMPLES", "OFF"),
    ("WITH_EXAMPLE_HEIF_THUMB", "OFF"),
    ("WITH_EXAMPLE_HEIF_VIEW", "OFF"),
    ("WITH_GDK_PIXBUF", "OFF"),
    ("WITH_FUZZERS", "OFF"),
    ("BUILD_TESTING", "OFF"),
    ("BUILD_DOCUMENTATION", "OFF"),
];

fn main() {
    println!("cargo:rerun-if-changed=locales");
    println!("cargo:rerun-if-env-changed=PROSTOR_UNRAR_SHA256");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        build_libarchive();
    }
    build_libheif();
}

fn build_libarchive() {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../third_party/libarchive");
    println!("cargo:rerun-if-changed={}", source.display());
    let mut config = cmake::Config::new(&source);
    for (option, value) in LIBARCHIVE_OPTIONS {
        config.define(option, value);
    }
    same_crt(&mut config);
    config.define(
        "MSVC_USE_STATIC_CRT",
        if static_crt() { "ON" } else { "OFF" },
    );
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

/// Whether Rust links the static C runtime here (`.cargo/config.toml`: `+crt-static`, /MT).
fn static_crt() -> bool {
    std::env::var("CARGO_CFG_TARGET_FEATURE")
        .is_ok_and(|features| features.split(',').any(|f| f == "crt-static"))
}

/// Builds a C or C++ library for the C runtime Rust links: one built for the other fails to link
/// on MSVC.
fn same_crt(config: &mut cmake::Config) {
    let static_crt = static_crt();
    config.static_crt(static_crt);
    config.define(
        "CMAKE_MSVC_RUNTIME_LIBRARY",
        if static_crt {
            "MultiThreaded"
        } else {
            "MultiThreadedDLL"
        },
    );
}

/// libde265, then libheif against it, both installed into the build's own folders and linked in
/// statically, with the C++ runtime (statically too with mingw-w64: no DLL beside Prostor).
#[expect(
    clippy::expect_used,
    reason = "a build script stops at what it cannot do, saying what"
)]
fn build_libheif() {
    let third_party = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../third_party");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");

    let de265_source = third_party.join("libde265");
    println!("cargo:rerun-if-changed={}", de265_source.display());
    let mut de265 = cmake::Config::new(&de265_source);
    for (option, value) in LIBDE265_OPTIONS {
        de265.define(option, value);
    }
    same_crt(&mut de265);
    // Optimized whatever the Rust profile: a debug decoder takes seconds over a photo.
    let de265 = de265
        .profile("Release")
        .out_dir(out.join("libde265"))
        .build();
    // libde265 names itself "lib…" on Windows whatever the compiler: libde265.lib with MSVC.
    let de265_name = if msvc { "libde265" } else { "de265" };
    let de265_library = de265
        .join("lib")
        .join(if msvc { "libde265.lib" } else { "libde265.a" });

    let heif_source = third_party.join("libheif");
    println!("cargo:rerun-if-changed={}", heif_source.display());
    let mut heif = cmake::Config::new(&heif_source);
    for (option, value) in LIBHEIF_OPTIONS {
        heif.define(option, value);
    }
    same_crt(&mut heif);
    heif.define("LIBDE265_INCLUDE_DIR", de265.join("include"));
    heif.define("LIBDE265_LIBRARY", &de265_library);
    // Static on both sides: no dllimport of libde265's functions, no dllexport of libheif's.
    heif.cxxflag("-DLIBDE265_STATIC_BUILD");
    heif.cxxflag("-DLIBHEIF_STATIC_BUILD");
    heif.cflag("-DLIBHEIF_STATIC_BUILD");
    let heif = heif.profile("Release").out_dir(out.join("libheif")).build();

    println!(
        "cargo:rustc-link-search=native={}",
        heif.join("lib").display()
    );
    println!(
        "cargo:rustc-link-search=native={}",
        de265.join("lib").display()
    );
    println!("cargo:rustc-link-lib=static=heif");
    println!("cargo:rustc-link-lib=static={de265_name}");
    link_cxx_runtime(msvc);
}

/// libheif and libde265 are C++: MSVC's runtime comes with the C runtime; mingw-w64's libstdc++
/// is linked statically from the compiler's own folder; elsewhere the system's.
#[expect(
    clippy::expect_used,
    reason = "a build script stops at what it cannot do, saying what"
)]
fn link_cxx_runtime(msvc: bool) {
    if msvc {
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        println!("cargo:rustc-link-lib=dylib=stdc++");
        return;
    }
    let compiler = cc::Build::new().cpp(true).get_compiler();
    let found = std::process::Command::new(compiler.path())
        .arg("-print-file-name=libstdc++.a")
        .output()
        .expect("the C++ compiler answers -print-file-name");
    let library = PathBuf::from(String::from_utf8_lossy(&found.stdout).trim());
    let folder = library
        .parent()
        .expect("the compiler names libstdc++.a in its folder");
    println!("cargo:rustc-link-search=native={}", folder.display());
    println!("cargo:rustc-link-lib=static=stdc++");
}
