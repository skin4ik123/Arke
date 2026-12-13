//! Archives opened as folders (`browse.rs`): the table of contents, one file read out, part of
//! an archive taken out in one pass, and passwords (checked against the 7-Zip-made fixtures;
//! the tests encrypt nothing themselves, see `formats.rs`).

use super::*;
use crate::archive::browse::{self, Contents, Feed};

const BODY: &[u8] = b"Arke reads this back unchanged. ";

fn body() -> Vec<u8> {
    BODY.repeat(500)
}

fn fixture(name: &str) -> PathBuf {
    [
        env!("CARGO_MANIFEST_DIR"),
        "src",
        "archive",
        "tests",
        "fixtures",
        name,
    ]
    .iter()
    .collect()
}

fn read(kind: ArchiveKind, path: &Path, password: Option<&str>) -> Contents {
    browse::contents(kind, path, password, &fake_big5, &|_| None).unwrap()
}

fn names(contents: &Contents, folder: &str) -> Vec<String> {
    contents
        .children(folder)
        .unwrap()
        .iter()
        .map(|i| i.name().to_owned())
        .collect()
}

fn stream(path: &Path, contents: &Contents, item: &str, password: Option<&str>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut seen = 0;
    let mut on_bytes = |n: u64| seen += n;
    let mut feed = Feed {
        cancel: &|| false,
        on_bytes: &mut on_bytes,
    };
    browse::stream(
        path, contents, item, password, &mut out, &mut feed, &fake_big5,
    )
    .unwrap();
    assert_eq!(seen, out.len() as u64);
    out
}

fn take(
    path: &Path,
    contents: &Contents,
    wanted: &[&str],
    dest: &Path,
) -> Result<ExtractSummary, ArchiveError> {
    let wanted: Vec<String> = wanted.iter().map(|w| (*w).to_owned()).collect();
    let mut on_bytes = |_: u64| {};
    let mut feed = Feed {
        cancel: &|| false,
        on_bytes: &mut on_bytes,
    };
    browse::extract_some(path, contents, &wanted, dest, None, &mut feed, &fake_big5)
}

/// The same tree as each format writes it: two folders deep, a folder with nothing in it, and a
/// file at the top.
const TREE: [(&str, &[u8]); 4] = [
    ("docs/a.txt", b"alpha"),
    ("docs/sub/b.txt", b"beta"),
    ("top.txt", b"top"),
    ("empty/", b""),
];

fn write_tar(path: &Path, gz: bool) {
    let file = File::create(path).unwrap();
    let out: Box<dyn Write> = if gz {
        Box::new(flate2::write::GzEncoder::new(
            file,
            flate2::Compression::default(),
        ))
    } else {
        Box::new(file)
    };
    let mut builder = tar::Builder::new(out);
    for (name, data) in TREE {
        let mut header = tar::Header::new_gnu();
        if let Some(dir) = name.strip_suffix('/') {
            header.set_entry_type(tar::EntryType::Directory);
            header.set_size(0);
            header.set_mtime(1_700_000_000);
            header.set_cksum();
            builder.append_data(&mut header, dir, &[][..]).unwrap();
        } else {
            header.set_size(data.len() as u64);
            header.set_mtime(1_700_000_000);
            header.set_cksum();
            builder.append_data(&mut header, name, data).unwrap();
        }
    }
    builder.into_inner().unwrap().flush().unwrap();
}

fn write_7z(path: &Path) {
    let mut writer = sevenz_rust2::ArchiveWriter::create(path).unwrap();
    for (name, data) in TREE {
        if let Some(dir) = name.strip_suffix('/') {
            let entry = sevenz_rust2::ArchiveEntry::new_directory(dir);
            writer.push_archive_entry::<&[u8]>(entry, None).unwrap();
        } else {
            let entry = sevenz_rust2::ArchiveEntry::new_file(name);
            writer.push_archive_entry(entry, Some(data)).unwrap();
        }
    }
    writer.finish().unwrap();
}

/// Every format opens as the same folders, reads one file out and takes a folder and two files
/// out in one pass, each under its own name.
#[test]
fn every_format_opens_as_folders() {
    let sb = Sandbox::new("browse");
    let zip = sb.0.join("x.zip");
    let entries: Vec<(&[u8], &[u8])> = TREE.iter().map(|(n, d)| (n.as_bytes(), *d)).collect();
    write_zip(&zip, &entries);
    let tar = sb.0.join("x.tar");
    write_tar(&tar, false);
    let tgz = sb.0.join("x.tar.gz");
    write_tar(&tgz, true);
    let seven = sb.0.join("x.7z");
    write_7z(&seven);
    for (path, kind) in [
        (&zip, ArchiveKind::Zip),
        (&tar, ArchiveKind::Tar),
        (&tgz, ArchiveKind::TarGz),
        (&seven, ArchiveKind::SevenZip),
    ] {
        let label = kind.label();
        let contents = read(kind, path, None);
        let mut top = names(&contents, "");
        top.sort();
        assert_eq!(top, ["docs", "empty", "top.txt"], "{label}");
        let mut docs = names(&contents, "docs");
        docs.sort();
        assert_eq!(docs, ["a.txt", "sub"], "{label}");
        assert!(names(&contents, "empty").is_empty(), "{label}");
        assert!(contents.children("top.txt").is_none(), "{label}");
        assert!(!contents.needs_password(), "{label}");
        assert_eq!(contents.item("DOCS/SUB/B.TXT").unwrap().size, 4, "{label}");
        assert_eq!(
            stream(path, &contents, "docs/sub/b.txt", None),
            b"beta",
            "{label}"
        );

        let dest = sb.0.join(format!("out-{label}"));
        let summary = take(path, &contents, &["docs", "top.txt"], &dest).unwrap();
        assert_eq!(summary.files, 3, "{label}");
        assert_eq!(fs::read(dest.join("docs").join("a.txt")).unwrap(), b"alpha");
        assert_eq!(
            fs::read(dest.join("docs").join("sub").join("b.txt")).unwrap(),
            b"beta"
        );
        assert_eq!(fs::read(dest.join("top.txt")).unwrap(), b"top", "{label}");
        // An item from a folder comes out under its own name, not under the folder's.
        let one = sb.0.join(format!("one-{label}"));
        take(path, &contents, &["docs/sub"], &one).unwrap();
        assert_eq!(fs::read(one.join("sub").join("b.txt")).unwrap(), b"beta");
        assert!(!one.join("docs").exists(), "{label}");
        // Nothing is written over.
        let again = take(path, &contents, &["top.txt"], &dest).unwrap();
        assert_eq!((again.files, again.skipped_existing), (0, 1), "{label}");
    }
}

/// The times the formats keep come through (zip's local time through the caller's converter).
#[test]
fn times_come_through() {
    let sb = Sandbox::new("browse-times");
    let tar = sb.0.join("x.tar");
    write_tar(&tar, false);
    let contents = read(ArchiveKind::Tar, &tar, None);
    let expected = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    assert_eq!(contents.item("top.txt").unwrap().modified, Some(expected));
    assert_eq!(contents.item("empty").unwrap().modified, Some(expected));
    let zip = sb.0.join("x.zip");
    write_zip(&zip, &[(b"a.txt", b"a")]);
    let seen = Mutex::new(None);
    let converted = browse::contents(ArchiveKind::Zip, &zip, None, &fake_big5, &|t| {
        *seen.lock() = Some(t);
        Some(expected)
    })
    .unwrap();
    assert_eq!(converted.item("a.txt").unwrap().modified, Some(expected));
    assert!(seen.lock().is_some_and(|t| t[0] >= 1980));
}

/// A cancel stops a stream as a cancel, not as a damaged archive.
#[test]
fn a_cancelled_stream_says_so() {
    let sb = Sandbox::new("browse-cancel");
    let zip = sb.0.join("x.zip");
    let big = body();
    write_zip(&zip, &[(b"big.txt", &big)]);
    let contents = read(ArchiveKind::Zip, &zip, None);
    let mut on_bytes = |_: u64| {};
    let mut feed = Feed {
        cancel: &|| true,
        on_bytes: &mut on_bytes,
    };
    let error = browse::stream(
        &zip,
        &contents,
        "big.txt",
        None,
        &mut Vec::new(),
        &mut feed,
        &fake_big5,
    )
    .unwrap_err();
    assert!(browse::is_cancel(&error), "{error:?}");
}

/// Password-protected archives (made by 7-Zip, password "secret"): the names show, the files
/// ask for the password, a wrong one is told apart, the right one reads them.
#[test]
fn protected_archives_ask_and_check_the_password() {
    for name in ["zipcrypto.zip", "aes.zip", "aes.7z"] {
        let path = fixture(name);
        let kind = archive_kind(name).unwrap();
        // A 7z may hide its names too: then even they need the password.
        let contents = match browse::contents(kind, &path, None, &fake_big5, &|_| None) {
            Err(ArchiveError::Encrypted) if kind == ArchiveKind::SevenZip => {
                read(kind, &path, Some("secret"))
            }
            other => other.unwrap(),
        };
        assert!(contents.needs_password(), "{name}");
        assert!(contents.item("a.txt").is_some(), "{name}");
        let mut on_bytes = |_: u64| {};
        let mut feed = Feed {
            cancel: &|| false,
            on_bytes: &mut on_bytes,
        };
        let without = browse::stream(
            &path,
            &contents,
            "a.txt",
            None,
            &mut Vec::new(),
            &mut feed,
            &fake_big5,
        );
        assert!(
            matches!(without, Err(ArchiveError::Encrypted)),
            "{name}: {without:?}"
        );
        assert!(
            matches!(
                browse::check_password(&path, &contents, "wrong"),
                Err(ArchiveError::WrongPassword)
            ),
            "{name}"
        );
        browse::check_password(&path, &contents, "secret").unwrap();
        assert_eq!(
            stream(&path, &contents, "a.txt", Some("secret")),
            body(),
            "{name}"
        );
    }
}
