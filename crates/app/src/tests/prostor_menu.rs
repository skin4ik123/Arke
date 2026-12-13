//! Prostor's own rows in the files menu: "Copy to <flash drive>" and "Print".

use super::*;

/// The sidebar's flash drive, as Windows names it.
const STICK: &str = "STICK (E:)";

fn stick() -> Place {
    Place {
        label: STICK.into(),
        path: PathBuf::from(r"E:\"),
        kind: PlaceKind::Drive {
            remote: false,
            space: Some((50, 64)),
        },
    }
}

/// A flash drive plugged in: a file's menu offers to copy it there, and the row copies it onto the
/// drive's root. Items on the drive itself aren't offered their own drive.
#[gpui::test]
fn a_file_is_copied_onto_a_flash_drive_from_its_menu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\docs",
        vec![file("report.txt", 1), file("notes.txt", 1)],
    );
    fs.insert_dir(r"E:\", vec![file("old.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    shell.extra_places.lock().push(stick());
    shell.ejectable.lock().push(PathBuf::from(r"E:\"));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\docs");
    wait_until(cx, &view, "load with the drives", |v| {
        loaded(r"C:\docs")(v) && v.places.iter().any(|p| p.path == Path::new(r"E:\"))
    });
    let copy = t!("menu.copy_to_drive", drive = STICK).into_owned();

    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).expect("a menu opens");
    assert!(labels.contains(&copy), "{labels:?}");
    run_command(&view, cx, MenuCommand::CopyToDrive('E'));
    wait_shell("copied", || !shell.ops().is_empty());
    assert!(
        matches!(shell.ops().as_slice(), [FileOp::Copy { dest, sources }]
            if dest == Path::new(r"E:\") && sources.len() == 1),
        "{:?}",
        shell.ops()
    );

    // On the drive: nothing to copy onto it.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"E:\"), NavKind::New, cx);
    });
    wait_until(cx, &view, "the drive", loaded(r"E:\"));
    right_click(&view, cx, Some(0));
    let labels = menu_labels(&view, cx).expect("a menu opens");
    assert!(!labels.contains(&copy), "{labels:?}");
}

/// No flash drive, or a drive that isn't one (a fixed disk): no row.
#[gpui::test]
fn no_flash_drive_no_copy_row(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\docs", vec![file("report.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(stick());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\docs");
    wait_until(cx, &view, "load with the drives", |v| {
        loaded(r"C:\docs")(v) && v.places.iter().any(|p| p.path == Path::new(r"E:\"))
    });
    right_click(&view, cx, Some(0));
    let labels = menu_labels(&view, cx).expect("a menu opens");
    let copy = t!("menu.copy_to_drive", drive = STICK).into_owned();
    assert!(!labels.contains(&copy), "{labels:?}");
}

/// "Print" shows for files whose type Windows can print, and prints each selected one; a folder
/// or a type without a print command gets no row.
#[gpui::test]
fn printable_files_have_print_in_their_menu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\docs",
        vec![
            dir("old"),
            file("photo.jpg", 1),
            file("report.pdf", 1),
            file("tool.exe", 1),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    shell
        .printable
        .lock()
        .extend(["pdf".to_owned(), "jpg".to_owned()]);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\docs");
    wait_until(cx, &view, "load", loaded(r"C:\docs"));
    let print = t!("menu.print").into_owned();
    let row_of = |view: &Entity<Explorer>, cx: &mut VisualTestContext, name: &str| {
        view.update(cx, |v, _| {
            v.model
                .as_ref()
                .and_then(|m| m.entries.iter().position(|e| &*e.name == name))
        })
        .expect("listed")
    };

    let pdf = row_of(&view, cx, "report.pdf");
    right_click(&view, cx, Some(pdf));
    let labels = menu_labels(&view, cx).expect("a menu opens");
    assert!(labels.contains(&print), "{labels:?}");
    run_command(&view, cx, MenuCommand::Print);
    wait_shell("printed", || !shell.printed.lock().is_empty());
    assert_eq!(
        shell.printed.lock().as_slice(),
        [PathBuf::from(r"C:\docs\report.pdf")]
    );

    for name in ["old", "tool.exe"] {
        let row = row_of(&view, cx, name);
        right_click(&view, cx, Some(row));
        let labels = menu_labels(&view, cx).expect("a menu opens");
        assert!(!labels.contains(&print), "{name}: {labels:?}");
    }
}
