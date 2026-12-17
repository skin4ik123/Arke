//! The dialogs the window opens over its tabs: Arke's own network sign-in and connect dialog, and
//! the password of an archive being extracted (#346), asked for one archive after another when
//! several want one (#407).

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{AppContext as _, Context, Entity, Subscription, Window};

use super::Workspace;
use super::events::reopen_path_after_sign_in;
use crate::archive_password::{ArchivePasswordDialog, ArchivePasswordEvent, PasswordAsk};
use crate::compress_dialog::{CompressDialog, CompressEvent};
use crate::explorer::Explorer;
use crate::motion::Leaving;
use crate::net_dialog::{NetDialog, NetDialogEvent, NetDialogKind};
use crate::settings::SettingsStore;

/// The window's dialogs: the network dialog and the archive password dialog while they are open,
/// and the archives waiting for theirs. Only this module opens and closes them; the window draws
/// them through [`Dialogs::net`] and [`Dialogs::archive_password`].
#[derive(Default)]
pub(super) struct Dialogs {
    /// Network login/connect dialog.
    net: Option<NetDialogSlot>,
    /// An archive's password, asked when extracting it (#346).
    archive_password: Option<ArchivePasswordSlot>,
    /// Further archives asking for their password while that dialog is open (several extracted
    /// at once, #407): asked one after another.
    password_waiting: Vec<(Entity<Explorer>, PasswordAsk)>,
    /// A cancelled network dialog fading out (it draws itself leaving).
    net_closing: Option<Leaving<Entity<NetDialog>>>,
    /// A cancelled archive password dialog fading out.
    password_closing: Option<Leaving<Entity<ArchivePasswordDialog>>>,
    /// "Compress…" while it is open.
    compress: Option<CompressSlot>,
    /// A cancelled "Compress…" fading out.
    compress_closing: Option<Leaving<Entity<CompressDialog>>>,
}

/// "Compress…" open, with the tab and the items it makes the archive of.
struct CompressSlot {
    dialog: Entity<CompressDialog>,
    view: Entity<Explorer>,
    targets: Vec<(PathBuf, bool)>,
    _events: Subscription,
}

impl Dialogs {
    /// The network dialog to draw: the open one, or a cancelled one fading out.
    pub(super) fn net(&self) -> Option<Entity<NetDialog>> {
        self.net.as_ref().map_or_else(
            || self.net_closing.as_ref().map(|ghost| ghost.value.clone()),
            |slot| Some(slot.dialog.clone()),
        )
    }

    /// "Compress…" to draw: the open one, or a cancelled one fading out.
    pub(super) fn compress(&self) -> Option<Entity<CompressDialog>> {
        self.compress.as_ref().map_or_else(
            || {
                self.compress_closing
                    .as_ref()
                    .map(|ghost| ghost.value.clone())
            },
            |slot| Some(slot.dialog.clone()),
        )
    }

    /// The archive password dialog to draw: the open one, or a cancelled one fading out.
    pub(super) fn archive_password(&self) -> Option<Entity<ArchivePasswordDialog>> {
        self.archive_password.as_ref().map_or_else(
            || {
                self.password_closing
                    .as_ref()
                    .map(|ghost| ghost.value.clone())
            },
            |slot| Some(slot.dialog.clone()),
        )
    }
}

/// Open archive password dialog, and the pane and archive it extracts.
struct ArchivePasswordSlot {
    dialog: Entity<ArchivePasswordDialog>,
    view: Entity<Explorer>,
    archive: PathBuf,
    here: bool,
    /// Opened as a folder: the path in it to show once the password opens it.
    open: Option<PathBuf>,
    _events: Subscription,
}

/// Open network dialog, plus the tab and path to reopen after a successful login.
struct NetDialogSlot {
    dialog: Entity<NetDialog>,
    after: Option<(Entity<Explorer>, PathBuf)>,
    _events: Subscription,
}

impl Workspace {
    /// Opens Arke's network login/connect dialog.
    pub(crate) fn open_net_dialog(
        &mut self,
        kind: NetDialogKind,
        after: Option<(Entity<Explorer>, PathBuf)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = Arc::clone(&self.services.shell);
        let remotes = Arc::clone(&self.services.remotes);
        let dialog = cx.new(|cx| NetDialog::new(kind, shell, remotes, window, cx));
        let events = cx.subscribe_in(&dialog, window, Self::on_net_dialog);
        self.dialogs.net = Some(NetDialogSlot {
            dialog,
            after,
            _events: events,
        });
        cx.notify();
    }

    /// Asks for the password of the archive `view` is extracting; that pane then extracts with it.
    pub(super) fn ask_password(
        &mut self,
        view: &Entity<Explorer>,
        ask: &PasswordAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (view, ask) = (view.clone(), ask.clone());
        if self.dialogs.archive_password.is_some() {
            self.dialogs.password_waiting.push((view, ask));
            return;
        }
        let name = ask.archive.file_name().map_or_else(
            || ask.archive.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let wrong = ask.wrong;
        let opening = ask.open.is_some();
        let dialog = cx.new(|cx| ArchivePasswordDialog::new(name, wrong, opening, window, cx));
        let events = cx.subscribe_in(&dialog, window, Self::on_archive_password);
        self.dialogs.archive_password = Some(ArchivePasswordSlot {
            dialog,
            view,
            archive: ask.archive,
            here: ask.here,
            open: ask.open,
            _events: events,
        });
        cx.notify();
    }

    fn on_archive_password(
        &mut self,
        _: &Entity<ArchivePasswordDialog>,
        event: &ArchivePasswordEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.dialogs.archive_password.take() else {
            return;
        };
        self.focus_active(window, cx);
        match event {
            ArchivePasswordEvent::Submit(password) => {
                if let Some(path) = slot.open {
                    self.open_archive_with(slot.view, slot.archive, path, password, window, cx);
                } else {
                    let password = password.clone();
                    slot.view.update(cx, |v, cx| {
                        v.extract_archive(slot.archive, slot.here, Some(password), cx);
                    });
                }
            }
            ArchivePasswordEvent::Closed => {
                Leaving::start(
                    self,
                    slot.dialog,
                    |this| &mut this.dialogs.password_closing,
                    cx,
                );
            }
        }
        if !self.dialogs.password_waiting.is_empty() {
            let (view, ask) = self.dialogs.password_waiting.remove(0);
            self.ask_password(&view, &ask, window, cx);
        }
        cx.notify();
    }

    /// "Compress…" for `targets` of `view`'s folder, the archive named `stem` to start with.
    pub(super) fn ask_compress(
        &mut self,
        view: &Entity<Explorer>,
        targets: Vec<(PathBuf, bool)>,
        stem: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialogs.compress.is_some() {
            return;
        }
        let dialog = cx.new(|cx| CompressDialog::new(stem, window, cx));
        let events = cx.subscribe_in(&dialog, window, Self::on_compress);
        self.dialogs.compress = Some(CompressSlot {
            dialog,
            view: view.clone(),
            targets,
            _events: events,
        });
        cx.notify();
    }

    fn on_compress(
        &mut self,
        _: &Entity<CompressDialog>,
        event: &CompressEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.dialogs.compress.take() else {
            return;
        };
        self.focus_active(window, cx);
        match event {
            CompressEvent::Submit { name, settings } => {
                let (name, settings) = (name.clone(), settings.clone());
                slot.view.update(cx, |v, cx| {
                    v.start_compress_as(&slot.targets, settings, Some(name), cx);
                });
            }
            CompressEvent::Closed => {
                Leaving::start(
                    self,
                    slot.dialog,
                    |this| &mut this.dialogs.compress_closing,
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// The password typed for an archive opened as a folder: checked (kept for the session
    /// only, never saved), then `path` in it opens in `view`; asked again when it is wrong.
    fn open_archive_with(
        &mut self,
        view: Entity<Explorer>,
        archive: PathBuf,
        path: PathBuf,
        password: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remotes = Arc::clone(&self.services.remotes);
        let Some(url) = arke_core::remote::RemoteUrl::from_path(&path) else {
            return;
        };
        let secret = password.to_owned();
        let (tx, rx) = flume::bounded(1);
        crate::explorer::spawn_thread("archive-password", move || {
            let _ = tx.send(remotes.sign_in(&url.with_path("/"), Some(secret), false));
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv_async().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if matches!(
                    result,
                    Err(arke_remote::error::RemoteError::ArchiveWrongPassword)
                ) {
                    let ask = PasswordAsk {
                        archive,
                        here: false,
                        wrong: true,
                        open: Some(path),
                    };
                    this.ask_password(&view, &ask, window, cx);
                    return;
                }
                view.update(cx, |v, cx| v.navigate(path, arke_core::NavKind::New, cx));
            });
        })
        .detach();
    }

    /// "Compress…" for a file of the active pane, as its menu opens it.
    #[cfg(test)]
    pub(crate) fn ask_compress_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.active_view().clone();
        let targets = vec![(PathBuf::from(r"C:\w\a.txt"), false)];
        self.ask_compress(&view, targets, "a", window, cx);
    }

    /// Asks for the password of `archive` as the active pane's extraction would.
    #[cfg(test)]
    pub(crate) fn ask_password_for_test(
        &mut self,
        archive: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = self.active_view().clone();
        let ask = PasswordAsk {
            archive,
            here: false,
            wrong: false,
            open: None,
        };
        self.ask_password(&view, &ask, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn archive_password_for_test(&self) -> Option<Entity<ArchivePasswordDialog>> {
        self.dialogs
            .archive_password
            .as_ref()
            .map(|slot| slot.dialog.clone())
    }

    fn on_net_dialog(
        &mut self,
        _: &Entity<NetDialog>,
        event: &NetDialogEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.dialogs.net.take() else {
            return;
        };
        self.focus_active(window, cx);
        match event {
            NetDialogEvent::Closed => {
                Leaving::start(
                    self,
                    slot.dialog.clone(),
                    |this| &mut this.dialogs.net_closing,
                    cx,
                );
            }
            NetDialogEvent::UseSystemDialog => self.system_drive_dialog(true, window, cx),
            NetDialogEvent::Connected { not_remembered } => {
                // Reload the sidebar drives and reopen the path in the tab that asked to log in.
                self.reload_all_places(cx);
                let view = slot
                    .after
                    .as_ref()
                    .map_or_else(|| self.active_view().clone(), |(view, _)| view.clone());
                if let Some((view, path)) = slot.after {
                    view.update(cx, |v, cx| {
                        v.navigate(path, arke_core::NavKind::New, cx);
                    });
                }
                // Connected all the same; the error line says what didn't work (after the
                // navigation, which clears it).
                if let Some(code) = *not_remembered {
                    let text = rust_i18n::t!("net.not_remembered", code = code).into_owned();
                    view.update(cx, |v, cx| {
                        v.error = Some(text);
                        cx.notify();
                    });
                }
            }
            NetDialogEvent::RemoteConnected { place, save } => {
                let url = place.url.clone();
                if *save {
                    let place = place.clone();
                    SettingsStore::global(cx).update(cx, |s, cx| {
                        s.update(|st| st.save_remote_place(place), cx);
                    });
                } else {
                    // Signed in again: keep the saved location's key file up to date.
                    SettingsStore::global(cx).update(cx, |s, cx| {
                        s.update(
                            |st| {
                                if let Some(saved) =
                                    st.remote_places.iter_mut().find(|p| p.url == place.url)
                                {
                                    saved.key_file.clone_from(&place.key_file);
                                }
                            },
                            cx,
                        );
                    });
                }
                // Reopen where sign-in was asked for (that folder, not just the server), or open
                // the new location in the active tab.
                let (view, path) = match slot.after {
                    Some((view, path)) => (view, reopen_path_after_sign_in(path, &place.url)),
                    None => (self.active_view().clone(), url),
                };
                view.update(cx, |v, cx| v.navigate(path, arke_core::NavKind::New, cx));
            }
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn net_dialog_for_test(&self) -> Option<Entity<NetDialog>> {
        self.dialogs.net.as_ref().map(|slot| slot.dialog.clone())
    }
}
