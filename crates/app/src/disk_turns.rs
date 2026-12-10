//! Reads of a spinning disk take turns. The thumbnail and folder picture loaders make several
//! pictures at once, which on a solid-state disk is quicker; on a disk that seeks, two reads at
//! once send its head back and forth between the files, so a screenful of photos took as long
//! whatever the number of threads, and each one came later. There the threads still decode side
//! by side but read one file at a time, the loaders' queue keeping the visible ones first.
//!
//! A volume is what the media store goes by: the drive root on Windows, the mount point elsewhere
//! (`media::{drive_root, mount_root}`). Whether its disk seeks (`platform::sys::drive_seeks`) is
//! asked once a minute at most per volume, on the loaders' threads.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

/// How long what a volume's disk is stays known: another disk may be mounted at the same point.
const RECHECK: Duration = Duration::from_secs(60);

/// The turns of reading, one per volume whose disk seeks.
pub(crate) struct DiskTurns {
    /// Whether the disk of the volume at a root seeks.
    seeks: fn(&Path) -> bool,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Unix: the mount points, as the media store last read them (none before: no turns then).
    #[cfg(not(windows))]
    points: Vec<PathBuf>,
    /// What is known of each volume seen, by root.
    volumes: HashMap<PathBuf, Volume>,
}

struct Volume {
    /// Held while one of its files is read, when its disk seeks.
    turn: Option<Arc<Mutex<()>>>,
    /// When its disk was asked about.
    asked: Instant,
}

impl DiskTurns {
    /// Turns for the disks `seeks` says seek, given a volume's root.
    pub(crate) fn new(seeks: fn(&Path) -> bool) -> Self {
        Self {
            seeks,
            state: Mutex::new(State::default()),
        }
    }

    /// Unix: the mount points volumes are found by, read again by the media store.
    #[cfg(not(windows))]
    pub(crate) fn set_mount_points(&self, points: Vec<PathBuf>) {
        self.state.lock().points = points;
    }

    /// The turn reads of the file at `path` take: its volume's, held around each read, when the
    /// disk seeks; `None` when reads there may run side by side (a solid-state disk, a volume not
    /// known). Background thread: the first time a volume is seen, and a minute after, the system
    /// is asked about its disk.
    pub(crate) fn turn(&self, path: &Path) -> Option<Arc<Mutex<()>>> {
        let root = {
            let state = self.state.lock();
            let root = state.root_of(path)?;
            match state.volumes.get(&root) {
                Some(volume) if volume.asked.elapsed() < RECHECK => return volume.turn.clone(),
                _ => root,
            }
        };
        // Not holding the lock: this reads the system (sysfs, or the drive on Windows).
        let seeks = (self.seeks)(&root);
        let now = Instant::now();
        let mut state = self.state.lock();
        let volume = state.volumes.entry(root).or_insert(Volume {
            turn: None,
            asked: now,
        });
        volume.asked = now;
        if !seeks {
            volume.turn = None;
        } else if volume.turn.is_none() {
            volume.turn = Some(Arc::default());
        }
        let turn = volume.turn.clone();
        drop(state);
        turn
    }
}

impl State {
    /// The root of the volume `path` is on.
    #[cfg_attr(
        windows,
        expect(clippy::unused_self, reason = "the mount points are kept on unix only")
    )]
    fn root_of(&self, path: &Path) -> Option<PathBuf> {
        #[cfg(windows)]
        {
            crate::media::drive_root(path)
        }
        #[cfg(not(windows))]
        {
            crate::media::mount_root(&self.points, path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Times [`hdd_only`] was asked.
    static ASKED: AtomicUsize = AtomicUsize::new(0);

    /// Only the spinning disk's volume seeks.
    fn hdd_only(root: &Path) -> bool {
        ASKED.fetch_add(1, Ordering::SeqCst);
        root == Path::new(if cfg!(windows) { r"D:\" } else { "/mnt/hdd" })
    }

    /// Files of the spinning disk share one turn, asked about once; others have none.
    #[test]
    fn files_of_a_spinning_disk_share_one_turn() {
        let turns = DiskTurns::new(hdd_only);
        #[cfg(not(windows))]
        turns.set_mount_points(vec![PathBuf::from("/"), PathBuf::from("/mnt/hdd")]);
        let (a, b, ssd) = if cfg!(windows) {
            (r"D:\photos\a.jpg", r"D:\other\b.jpg", r"C:\photos\c.jpg")
        } else {
            (
                "/mnt/hdd/photos/a.jpg",
                "/mnt/hdd/other/b.jpg",
                "/home/me/c.jpg",
            )
        };
        let first = turns
            .turn(Path::new(a))
            .expect("a turn on the spinning disk");
        let second = turns.turn(Path::new(b)).expect("the same disk's");
        assert!(Arc::ptr_eq(&first, &second));
        assert!(turns.turn(Path::new(ssd)).is_none());
        assert!(turns.turn(Path::new(ssd)).is_none());
        assert_eq!(
            ASKED.load(Ordering::SeqCst),
            2,
            "each volume asked about once"
        );
        // A path on no volume has none, and nothing is asked.
        assert!(turns.turn(Path::new("relative.jpg")).is_none());
        assert_eq!(ASKED.load(Ordering::SeqCst), 2);
    }
}
