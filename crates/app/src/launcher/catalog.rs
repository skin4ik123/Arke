//! What the launcher lists besides files: Start's programs, the Control Panel's tasks, the
//! documents opened lately, and what was started from the launcher (how often, how lately). Read
//! off the UI thread when the launcher opens and kept in the resident Arke for the next opening,
//! so it shows at once with what it had, and catches up a moment later.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::frecency::{Frecency, Visit};
use gpui::{App, AppContext as _, Context, Entity, Global, RenderImage, Task};

use crate::platform::desk::{self as shell_desk, ControlTask, RecentDocument, StartApp};

/// The icons' side as read, in physical pixels (drawn at 32 and less).
const ICON_PX: u32 = 48;

/// How many icons are read before they show.
const ICON_BATCH: usize = 6;

/// How many documents opened lately are kept.
const RECENT: usize = 8;

/// What the launcher lists.
pub(crate) struct Catalog {
    pub(crate) apps: Vec<StartApp>,
    pub(crate) tasks: Vec<ControlTask>,
    pub(crate) recent: Vec<RecentDocument>,
    icons: HashMap<String, Arc<RenderImage>>,
    asked: HashSet<String>,
    history: Frecency,
    /// What was opened last for each short text typed ("пп" → the transition plan): shown first
    /// when the same text is typed again.
    taught: HashMap<String, String>,
    /// The history file was read (it is written only after: a launch before that would lose it).
    history_read: bool,
    /// The role whose history this is ("" without roles).
    role: String,
    reading: Option<Task<()>>,
    /// The writes of the history and the short names, in the order asked for.
    writes: Writes,
}

/// The catalog, kept for the resident Arke's whole life.
struct Kept(Entity<Catalog>);

impl Global for Kept {}

impl Catalog {
    /// The catalog, made (and its history read) the first time.
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        if let Some(kept) = cx.try_global::<Kept>() {
            return kept.0.clone();
        }
        let catalog = cx.new(|_| Self {
            apps: Vec::new(),
            tasks: Vec::new(),
            recent: Vec::new(),
            icons: HashMap::new(),
            asked: HashSet::new(),
            history: Frecency::default(),
            taught: HashMap::new(),
            history_read: false,
            writes: Writes::default(),
            role: String::new(),
            reading: None,
        });
        cx.set_global(Kept(catalog.clone()));
        catalog
    }

    /// The role now (Settings › roles): another role has a history of its own, read with the
    /// rest.
    pub(crate) fn set_role(&mut self, role: &str) {
        if role != self.role {
            role.clone_into(&mut self.role);
            self.history = Frecency::default();
            self.taught.clear();
            self.history_read = false;
        }
    }

    /// Reads everything again, in the background: the programs (one may have been installed),
    /// the tasks, the documents, and the history the first time.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.reading.is_some() {
            return;
        }
        let first = !self.history_read;
        let role = self.role.clone();
        let read_for = role.clone();
        let read = cx.background_executor().spawn(async move {
            let history = first.then(|| read_history(&role)).flatten();
            let taught = first.then(|| read_taught(&role)).flatten();
            (
                shell_desk::start_apps(),
                shell_desk::control_tasks(),
                shell_desk::recent_documents(RECENT),
                history,
                taught,
            )
        });
        self.reading = Some(cx.spawn(async move |this, cx| {
            let (apps, tasks, recent, history, taught) = read.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                // An empty answer (the shell busy) keeps what was there.
                if !apps.is_empty() {
                    this.apps = apps;
                }
                if !tasks.is_empty() {
                    this.tasks = tasks;
                }
                this.recent = recent;
                // The role changed while this read: its history is another role's, and the one
                // now is read again (a read under way kept `set_role`'s refresh from starting).
                if this.role != read_for {
                    cx.notify();
                    this.refresh(cx);
                    return;
                }
                if let Some(history) = history {
                    this.history.absorb(&history, now());
                }
                if let Some(taught) = taught {
                    // Taught since the launcher opened wins over the file.
                    for (text, target) in taught {
                        this.taught.entry(text).or_insert(target);
                    }
                }
                this.history_read = true;
                cx.notify();
            });
        }));
    }

    /// The icon of `target` (a program, a task or a file), once read.
    pub(crate) fn icon(&self, target: &str) -> Option<Arc<RenderImage>> {
        self.icons.get(target).cloned()
    }

    /// Reads the icons of `targets` that weren't asked for yet, in that order, on a thread of its
    /// own at background priority; they show as they come, a few at a time.
    pub(crate) fn want_icons(&mut self, targets: Vec<String>, cx: &mut Context<Self>) {
        let wanted: Vec<String> = targets
            .into_iter()
            .filter(|t| self.asked.insert(t.clone()))
            .collect();
        if wanted.is_empty() {
            return;
        }
        let (tx, rx) = flume::unbounded();
        crate::platform::spawn_thread("launcher-icons", move || {
            if let Err(err) = crate::platform::sys::set_thread_background_priority() {
                log::debug!("launcher icons: background priority refused: {err}");
            }
            for chunk in wanted.chunks(ICON_BATCH) {
                let read: Vec<(String, Arc<RenderImage>)> = chunk
                    .iter()
                    .filter_map(|target| {
                        let pixels = shell_desk::file_icon(Path::new(target), ICON_PX)?;
                        Some((target.clone(), crate::media::to_render_image(pixels)?))
                    })
                    .collect();
                if tx.send(read).is_err() {
                    break;
                }
            }
        });
        cx.spawn(async move |this, cx| {
            while let Ok(read) = rx.recv_async().await {
                let Ok(()) = this.update(cx, |this, cx| {
                    this.icons.extend(read);
                    cx.notify();
                }) else {
                    break;
                };
            }
        })
        .detach();
    }

    /// How much `target` was started from the launcher, lately counting most.
    pub(crate) fn used(&self, target: &str) -> f64 {
        self.history.value(Path::new(target), now())
    }

    /// The targets started most, the most first.
    pub(crate) fn most_used(&self, limit: usize) -> Vec<String> {
        let now = now();
        let mut visits: Vec<&Visit> = self.history.visits().collect();
        visits.sort_by(|a, b| b.value(now).total_cmp(&a.value(now)));
        visits
            .into_iter()
            .take(limit)
            .map(|v| v.path.to_string_lossy().into_owned())
            .collect()
    }

    /// What was opened last for the text `typed`, if anything.
    pub(crate) fn taught(&self, typed: &str) -> Option<&String> {
        self.taught.get(&typed.trim().to_lowercase())
    }

    /// `target` was opened for the text `typed`: next time that text shows it first. Kept in a
    /// file of its own, for the role.
    pub(crate) fn teach(&mut self, typed: &str, target: &str, cx: &mut Context<Self>) {
        let typed = typed.trim().to_lowercase();
        if typed.is_empty()
            || typed.chars().count() > TAUGHT_MAX_CHARS
            || !self.history_read
            // A line of the file each: no tabs or line breaks in either part.
            || typed.chars().any(char::is_control)
            || target.chars().any(char::is_control)
            // Enough short names; a new one past them isn't kept.
            || (self.taught.len() >= TAUGHT_MAX && !self.taught.contains_key(&typed))
        {
            return;
        }
        self.taught.insert(typed, target.to_owned());
        let role = self.role.clone();
        let lines: Vec<String> = self
            .taught
            .iter()
            .map(|(text, target)| format!("{text}\t{target}"))
            .collect();
        let write = self.writes.next();
        cx.background_executor()
            .spawn(async move {
                if let Some(file) = taught_file(&role)
                    && let Err(err) = write.put(&file, &lines.join("\n"))
                {
                    log::warn!("launcher's short names not written: {err}");
                }
            })
            .detach();
    }

    /// `target` was started from the launcher: remembered, and the history written.
    pub(crate) fn launched(&mut self, target: &str, cx: &mut Context<Self>) {
        self.history.record(Path::new(target), false, now());
        if !self.history_read {
            return;
        }
        let role = self.role.clone();
        let lines: Vec<String> = self
            .history
            .visits()
            .map(|v| format!("{}\t{}\t{}", v.weight, v.last, v.path.display()))
            .collect();
        let write = self.writes.next();
        cx.background_executor()
            .spawn(async move {
                if let Some(file) = history_file(&role) {
                    if let Some(dir) = file.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    if let Err(err) = write.put(&file, &lines.join("\n")) {
                        log::warn!("launcher history not written: {err}");
                    }
                }
            })
            .detach();
    }
}

/// The most short names kept.
const TAUGHT_MAX: usize = 1000;

/// The launcher's files written whole (through a file beside, so a crash leaves the old one) and
/// in the order asked for: an older write that comes after a newer one of a file is skipped.
#[derive(Default)]
struct Writes {
    asked: u64,
    done: Arc<parking_lot::Mutex<HashMap<PathBuf, u64>>>,
}

/// One write, numbered in the order asked for.
struct Write {
    number: u64,
    done: Arc<parking_lot::Mutex<HashMap<PathBuf, u64>>>,
}

impl Writes {
    fn next(&mut self) -> Write {
        self.asked += 1;
        Write {
            number: self.asked,
            done: Arc::clone(&self.done),
        }
    }
}

impl Write {
    /// Writes `text` to `file`, unless a later write of it was done already.
    fn put(&self, file: &Path, text: &str) -> std::io::Result<()> {
        let mut done = self.done.lock();
        if done.get(file).is_some_and(|&last| last > self.number) {
            return Ok(());
        }
        // Held while it is written: the writes of a file go one at a time.
        arke_core::fs::replace_file(file, &file.with_extension("tmp"), text)?;
        done.insert(file.to_path_buf(), self.number);
        drop(done);
        Ok(())
    }
}

/// `%LOCALAPPDATA%\Prostor\launcher.history` (a role's: `launcher-<its hash>.history`): a line
/// per target, its weight, its last start and itself, by tabs.
fn history_file(role: &str) -> Option<PathBuf> {
    let name = if role.is_empty() {
        "launcher.history".to_owned()
    } else {
        format!(
            "launcher-{:016x}.history",
            arke_core::hash::fnv1a(role.to_lowercase().as_bytes())
        )
    };
    crate::platform::paths::local_dir().map(|dir| dir.join(name))
}

/// Short texts longer than this are searches, not names to remember.
const TAUGHT_MAX_CHARS: usize = 12;

/// The history file's neighbour with the short names: `launcher.taught` (a role's beside its
/// history).
fn taught_file(role: &str) -> Option<PathBuf> {
    history_file(role).map(|file| file.with_extension("taught"))
}

/// The short names: a line per text, its target after a tab.
fn read_taught(role: &str) -> Option<HashMap<String, String>> {
    let text = std::fs::read_to_string(taught_file(role)?).ok()?;
    Some(
        text.lines()
            .filter_map(|line| {
                let (typed, target) = line.split_once('\t')?;
                (!typed.is_empty() && !target.is_empty())
                    .then(|| (typed.to_owned(), target.to_owned()))
            })
            .collect(),
    )
}

fn read_history(role: &str) -> Option<Frecency> {
    let text = std::fs::read_to_string(history_file(role)?).ok()?;
    Some(parse_history(&text, now()))
}

/// The history file's lines as remembered starts; a line it can't read is left out.
fn parse_history(text: &str, now: u64) -> Frecency {
    let visits = text.lines().filter_map(|line| {
        let mut fields = line.splitn(3, '\t');
        let weight = fields.next()?.parse::<f64>().ok()?;
        let last = fields.next()?.parse::<u64>().ok()?;
        let path = PathBuf::from(fields.next()?);
        Some(Visit {
            path,
            is_dir: false,
            weight,
            last,
        })
    });
    Frecency::from_visits(visits, now)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_history_file_is_read_back_and_bad_lines_left_out() {
        let now = 1_000_000;
        let text = "3\t999000\tshell:AppsFolder\\Microsoft.Windows.Explorer\nnot a line\n1.5\t990000\tC:\\Tools\\app.exe";
        let history = parse_history(text, now);
        assert_eq!(history.len(), 2);
        assert!(
            history.value(
                Path::new("shell:AppsFolder\\Microsoft.Windows.Explorer"),
                now
            ) > history.value(Path::new("C:\\Tools\\app.exe"), now)
        );
    }
}
