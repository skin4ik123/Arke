//! Making archives with settings (`create.rs`): every format and method reads back the same,
//! split volumes join back, a cancelled one leaves nothing, nothing is written over. No test
//! encrypts anything (see `formats.rs`): passwords are tried by hand on Windows.

use super::*;
use crate::archive::browse::{self, Feed};
use crate::archive::create::{self, Format, Level, Method, Settings, volume_path};

/// A folder to compress: a small file, a bigger one two levels down, an empty folder.
fn tree(root: &Path) -> PathBuf {
    let top = root.join("Папка");
    fs::create_dir_all(top.join("sub")).unwrap();
    fs::create_dir_all(top.join("empty")).unwrap();
    fs::write(top.join("a.txt"), b"alpha").unwrap();
    fs::write(top.join("sub").join("b.txt"), big()).unwrap();
    top
}

fn big() -> Vec<u8> {
    (0..40_000u32)
        .flat_map(|n| format!("{n} ").into_bytes())
        .collect()
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "the shape CompressOptions::local_time takes"
)]
fn local_time(_: std::time::SystemTime) -> Option<[u16; 6]> {
    Some([2024, 5, 6, 7, 8, 9])
}

fn make(
    sources: &[PathBuf],
    dest: &Path,
    settings: &Settings,
    cancel: bool,
) -> Result<CompressSummary, ArchiveError> {
    let cancel = AtomicBool::new(cancel);
    let opts = CompressOptions {
        cancel: &cancel,
        progress: &|_| {},
        local_time: &local_time,
    };
    create::create(sources, dest, settings, &opts)
}

/// The tree read back through `browse.rs` (zip and 7z).
fn read_back(kind: ArchiveKind, path: &Path) {
    let contents = browse::contents(kind, path, None, &fake_big5, &|_| None).unwrap();
    assert!(
        contents.item("Папка/empty").is_some_and(|i| i.is_dir),
        "{path:?}"
    );
    for (item, want) in [
        ("Папка/a.txt", b"alpha".to_vec()),
        ("Папка/sub/b.txt", big()),
    ] {
        let mut out = Vec::new();
        let mut on_bytes = |_: u64| {};
        let mut feed = Feed {
            cancel: &|| false,
            on_bytes: &mut on_bytes,
        };
        browse::stream(path, &contents, item, None, &mut out, &mut feed, &fake_big5).unwrap();
        assert_eq!(out, want, "{path:?} {item}");
    }
}

/// A tar read back from its decoded stream (the xz, bz2 and zst tars are read by Windows'
/// libarchive in the app, which isn't here).
fn read_tar(reader: impl Read) {
    let mut archive = tar::Archive::new(reader);
    let mut found = Vec::new();
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        let name = String::from_utf8(entry.path_bytes().to_vec()).unwrap();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        found.push((name.trim_end_matches('/').to_owned(), data));
    }
    let get = |n: &str| {
        found
            .iter()
            .find(|(name, _)| name == n)
            .map(|(_, d)| d.clone())
    };
    assert_eq!(get("Папка/a.txt"), Some(b"alpha".to_vec()));
    assert_eq!(get("Папка/sub/b.txt"), Some(big()));
    assert!(get("Папка/empty").is_some());
}

#[test]
fn every_format_and_method_reads_back() {
    let sb = Sandbox::new("create");
    let source = tree(&sb.0);
    let cases = [
        (Format::Zip, Some(Method::Deflate), Level::Normal),
        (Format::Zip, Some(Method::Deflate), Level::Store),
        (Format::Zip, Some(Method::Bzip2), Level::Maximum),
        (Format::Zip, Some(Method::Xz), Level::Fast),
        (Format::Zip, Some(Method::Ppmd), Level::Ultra),
        (Format::SevenZip, Some(Method::Lzma2), Level::Normal),
        (Format::SevenZip, Some(Method::Lzma2), Level::Store),
        (Format::SevenZip, Some(Method::Lzma), Level::Fastest),
        (Format::SevenZip, Some(Method::Bzip2), Level::Normal),
        (Format::SevenZip, Some(Method::Ppmd), Level::Maximum),
        (Format::SevenZip, Some(Method::Deflate), Level::Ultra),
        (Format::Tar, None, Level::Normal),
        (Format::TarGz, None, Level::Ultra),
        (Format::TarXz, None, Level::Fast),
        (Format::TarBz2, None, Level::Normal),
        (Format::TarZst, None, Level::Normal),
    ];
    for (n, (format, method, level)) in cases.into_iter().enumerate() {
        let dest = sb.0.join(format!("out{n}{}", format.extension()));
        let settings = Settings {
            level,
            method,
            ..Settings::plain(format)
        };
        let summary = make(std::slice::from_ref(&source), &dest, &settings, false).unwrap();
        assert_eq!(
            (summary.files, summary.dirs),
            (2, 3),
            "{format:?} {method:?}"
        );
        assert!(!summary.cancelled);
        let file = || BufReader::new(File::open(&dest).unwrap());
        match format {
            Format::Zip => read_back(ArchiveKind::Zip, &dest),
            Format::SevenZip => read_back(ArchiveKind::SevenZip, &dest),
            Format::Tar => read_back(ArchiveKind::Tar, &dest),
            Format::TarGz => read_back(ArchiveKind::TarGz, &dest),
            Format::TarXz => read_tar(lzma_rust2::XzReader::new(file(), true)),
            Format::TarBz2 => read_tar(bzip2::read::BzDecoder::new(file())),
            Format::TarZst => read_tar(ruzstd::decoding::StreamingDecoder::new(file()).unwrap()),
        }
    }
}

/// Split into volumes of 64 KB, a zip and a 7z read back from their first volume, as Arke
/// opens such sets.
#[test]
fn split_archives_read_back_from_their_first_volume() {
    let sb = Sandbox::new("create-split");
    let source = tree(&sb.0);
    for format in [Format::Zip, Format::SevenZip] {
        let dest = sb.0.join(format!("split{}", format.extension()));
        let settings = Settings {
            volume: Some(create::MIN_VOLUME),
            level: Level::Store,
            ..Settings::plain(format)
        };
        make(std::slice::from_ref(&source), &dest, &settings, false).unwrap();
        assert!(!dest.exists(), "{format:?}");
        assert!(
            volume_path(&dest, 2).exists(),
            "{format:?}: one volume only"
        );
        let first = volume_path(&dest, 1);
        assert_eq!(fs::metadata(&first).unwrap().len(), create::MIN_VOLUME);
        let name = first.file_name().unwrap().to_str().unwrap();
        read_back(archive_kind(name).unwrap(), &first);
    }
}

#[test]
fn a_cancelled_archive_leaves_nothing() {
    let sb = Sandbox::new("create-cancel");
    let source = tree(&sb.0);
    for (format, volume) in [
        (Format::Zip, None),
        (Format::SevenZip, Some(create::MIN_VOLUME)),
    ] {
        let dest = sb.0.join(format!("gone{}", format.extension()));
        let settings = Settings {
            volume,
            ..Settings::plain(format)
        };
        let summary = make(std::slice::from_ref(&source), &dest, &settings, true).unwrap();
        assert!(summary.cancelled);
        let left: Vec<_> = fs::read_dir(&sb.0)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("gone"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }
}

#[test]
fn an_archive_there_already_is_never_written_over() {
    let sb = Sandbox::new("create-exists");
    let source = tree(&sb.0);
    let dest = sb.0.join("taken.7z");
    fs::write(&dest, b"mine").unwrap();
    let result = make(
        std::slice::from_ref(&source),
        &dest,
        &Settings::plain(Format::SevenZip),
        false,
    );
    assert!(
        matches!(result, Err(ArchiveError::Exists { .. })),
        "{result:?}"
    );
    assert_eq!(fs::read(&dest).unwrap(), b"mine");
}
