//! The product's identity: Prostor, a fork of Arke (docs/fork/ROADMAP.md, stage 0). Everything
//! that tells it apart from an Arke on the same computer comes from here, so the two can be
//! installed side by side and never take each other's folders, windows, pins or settings: the
//! name people see, the folders its settings and caches live in, its pipe, its AppUserModelID,
//! its COM class for the folder verbs; its index service's names are kept beside the service.
//!
//! Names inside the code (the crates, the `ArkeWindow` class external scripts look for) stay as
//! Arke has them, so merging Arke's releases stays simple.

/// The name people see where no translation gives it (window titles, version info, shortcuts).
pub const NAME: &str = "Prostor";

/// The folder of its settings (`%APPDATA%`) and of its caches and logs (`%LOCALAPPDATA%`).
pub const DATA_DIR: &str = "Prostor";

/// The start of its named pipe's name (`\\.\pipe\prostor...`).
pub const PIPE: &str = "prostor";

/// The installed copy's AppUserModelID: its windows' taskbar group, its jump list and its pins.
pub const APP_ID: &str = "ArturAndClaude.Prostor";

/// Its COM class, which the shell calls for the folder verbs when folders open in it.
pub const CLSID: &str = "{681A8A85-5893-4FFC-8138-9DF50482B318}";

/// Where Settings › About › Report a problem offers to write: Arke's makers support Arke, not
/// Prostor, so none; a Prostor report is saved or copied for whoever looks after the computers.
pub const SUPPORT_EMAIL: Option<&str> = None;

// Its index service is `ProstorIndex` ("Prostor Index" in Services), at
// `%ProgramFiles%\Prostor\prostor-indexd.exe` (`arke-indexd`'s `proto.rs` and `install.rs`, a crate
// of its own).
