//! Changing archives in place (`edit.rs`): each change reads back as made, in every format that
//! can be changed, and a change that fails leaves the archive as it was.

use super::*;
use crate::archive::browse::{self, Feed};
use crate::archive::create::{self, Format, Settings};
use crate::archive::edit::{self, Change};

#[expect(
    clippy::unnecessary_wraps,
    reason = "the shape CompressOptions::local_time takes"
)]
fn local_time(_: std::time::SystemTime) -> Option<[u16; 6]> {
    Some([2024, 5, 6, 7, 8, 9])
}

fn opts(cancel: &AtomicBool) -> CompressOptions<'_> {
    CompressOptions {
        cancel,
        progress: &|_| {},
        local_time: &local_time,
    }
}

fn contents(kind: ArchiveKind, path: &Path) -> browse::Contents {
    browse::contents(kind, path, None, &fake_big5, &|_| None).unwrap()
}

fn read(kind: ArchiveKind, path: &Path, item: &str) -> Vec<u8> {
    let contents = contents(kind, path);
    let mut out = Vec::new();
    let mut on_bytes = |_: u64| {};
    let mut feed = Feed {
        cancel: &|| false,
        on_bytes: &mut on_bytes,
    };
    browse::stream(path, &contents, item, None, &mut out, &mut feed, &fake_big5).unwrap();
    out
}

fn apply(kind: ArchiveKind, path: &Path, change: &Change) {
    let cancel = AtomicBool::new(false);
    let contents = contents(kind, path);
    edit::change(path, &contents, change, None, &opts(&cancel)).unwrap();
}

#[test]
fn every_change_reads_back_in_every_format() {
    let sb = Sandbox::new("edit");
    let top = sb.0.join("docs");
    fs::create_dir_all(top.join("sub")).unwrap();
    fs::write(top.join("a.txt"), b"alpha").unwrap();
    fs::write(top.join("sub").join("b.txt"), b"beta").unwrap();
    let extra = sb.0.join("extra.txt");
    fs::write(&extra, b"extra").unwrap();
    for (format, kind) in [
        (Format::Zip, ArchiveKind::Zip),
        (Format::SevenZip, ArchiveKind::SevenZip),
        (Format::Tar, ArchiveKind::Tar),
        (Format::TarGz, ArchiveKind::TarGz),
    ] {
        let path = sb.0.join(format!("x{}", format.extension()));
        let cancel = AtomicBool::new(false);
        create::create(
            std::slice::from_ref(&top),
            &path,
            &Settings::plain(format),
            &opts(&cancel),
        )
        .unwrap();
        let label = kind.label();
        apply(
            kind,
            &path,
            &Change::Add(vec![(extra.clone(), "docs/sub/extra.txt".into())]),
        );
        assert_eq!(read(kind, &path, "docs/sub/extra.txt"), b"extra", "{label}");
        apply(kind, &path, &Change::NewFolder("docs/new".into()));
        assert!(
            contents(kind, &path)
                .item("docs/new")
                .is_some_and(|i| i.is_dir),
            "{label}"
        );
        apply(kind, &path, &Change::NewFile("docs/empty.txt".into()));
        assert_eq!(read(kind, &path, "docs/empty.txt"), b"", "{label}");
        apply(
            kind,
            &path,
            &Change::Rename {
                from: "docs/sub".into(),
                to: "docs/moved".into(),
            },
        );
        assert_eq!(read(kind, &path, "docs/moved/b.txt"), b"beta", "{label}");
        assert!(contents(kind, &path).item("docs/sub").is_none(), "{label}");
        apply(kind, &path, &Change::Delete(vec!["docs/a.txt".into()]));
        let after = contents(kind, &path);
        assert!(after.item("docs/a.txt").is_none(), "{label}");
        assert_eq!(
            read(kind, &path, "docs/moved/extra.txt"),
            b"extra",
            "{label}"
        );
        // Replacing a file adds it once, with the new content.
        fs::write(&extra, b"newer").unwrap();
        apply(
            kind,
            &path,
            &Change::Add(vec![(extra.clone(), "docs/moved/extra.txt".into())]),
        );
        assert_eq!(
            read(kind, &path, "docs/moved/extra.txt"),
            b"newer",
            "{label}"
        );
        let names: Vec<_> = contents(kind, &path)
            .children("docs/moved")
            .unwrap()
            .iter()
            .map(|i| i.name().to_owned())
            .collect();
        assert_eq!(
            names.iter().filter(|n| *n == "extra.txt").count(),
            1,
            "{label}"
        );
        fs::write(&extra, b"extra").unwrap();
        // Nothing is left beside it.
        let mut partial = path.as_os_str().to_owned();
        partial.push(".partial");
        assert!(!Path::new(&partial).exists(), "{label}");
    }
}

/// A change to an archive that can't be read fails and leaves the file as it was.
#[test]
fn a_failed_change_leaves_the_archive_alone() {
    let sb = Sandbox::new("edit-fail");
    let path = sb.0.join("broken.zip");
    let zip = sb.0.join("ok.zip");
    write_zip(&zip, &[(b"a.txt", b"a")]);
    let good = contents(ArchiveKind::Zip, &zip);
    fs::write(&path, b"not a zip at all").unwrap();
    let cancel = AtomicBool::new(false);
    let result = edit::change(
        &path,
        &good,
        &Change::NewFolder("x".into()),
        None,
        &opts(&cancel),
    );
    assert!(result.is_err());
    assert_eq!(fs::read(&path).unwrap(), b"not a zip at all");
}
