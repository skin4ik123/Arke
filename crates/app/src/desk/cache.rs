//! What the desktop showed last time, kept in one file (`%LOCALAPPDATA%\Arke\desk.cache`) so the
//! next start draws it at once, from one read: after a sign-in a hard disk is busy, and asking the
//! shell for the layout and reading every icon would leave the desktop empty meanwhile. The shell
//! is asked again right after, and an icon is read again only when its file changed since (its
//! modified time, which one listing of the desktop folders gives).
//!
//! The format is Arke's own, little-endian: a header, the items, the icons. A file that doesn't
//! read whole is ignored (the desktop starts as without it).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use arke_core::thumbs::Thumbnail;

use crate::platform::desk::{DeskItem, DeskLayout, ItemKind};

const MAGIC: &[u8; 8] = b"ARKEDESK";
/// 2: pictures, videos and PDFs show their content (a cache of 1 holds their icons). 3: PDF
/// pages drawn lighter (0.1.10): the pictures kept of them are made again. 4: HEIC, HEIF and
/// AVIF pictures show their content (0.1.48): a cache of 3 is read, without their icons.
const VERSION: u32 = 4;
/// The oldest cache still read ([`VERSION`] says what it lacks).
const OLDEST_READ: u32 = 3;

/// The most a cached icon may hold, so a damaged file can't ask for a huge buffer.
const MAX_ICON_BYTES: u32 = 1024 * 1024;
/// The most items a desktop cache may hold.
const MAX_ITEMS: u32 = 100_000;

/// An icon as kept: the file's modified time when it was read (0: a shell item), and the pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct KeptIcon {
    pub(super) stamp: u64,
    pub(super) pixels: Thumbnail,
}

/// What the cache holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Kept {
    /// The icons' side in physical pixels they were read at.
    pub(super) icon_px: u32,
    pub(super) layout: DeskLayout,
    pub(super) icons: HashMap<String, KeptIcon>,
}

/// Where the cache is.
pub(super) fn path() -> Option<PathBuf> {
    crate::platform::paths::local_dir().map(|dir| dir.join("desk.cache"))
}

/// Reads the cache at `path`; `None` when it is missing or doesn't read whole.
pub(super) fn read(path: &Path) -> Option<Kept> {
    let bytes = std::fs::read(path).ok()?;
    decode(&mut bytes.as_slice())
}

/// Writes `kept` to `path` whole or not at all (a temporary file, then renamed over it).
pub(super) fn write(path: &Path, kept: &Kept) -> std::io::Result<()> {
    let mut bytes = Vec::new();
    encode(kept, &mut bytes)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temporary = path.with_extension("cache.tmp");
    std::fs::write(&temporary, &bytes)?;
    std::fs::rename(&temporary, path)
}

/// The modified time of every file on the user's and the public desktop, by path, from one
/// listing of each folder (no read per file).
pub(super) fn stamps(folders: &[PathBuf]) -> HashMap<String, u64> {
    let mut stamps = HashMap::new();
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let stamp = stamp_of(entry.metadata());
            stamps.insert(entry.path().to_string_lossy().into_owned(), stamp);
        }
    }
    stamps
}

/// An item's stamp for the cache: its modified time in seconds (0 when it can't be read).
pub(super) fn stamp_of(metadata: std::io::Result<std::fs::Metadata>) -> u64 {
    metadata
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn encode(kept: &Kept, out: &mut Vec<u8>) -> std::io::Result<()> {
    out.write_all(MAGIC)?;
    put_u32(out, VERSION);
    put_u32(out, kept.icon_px);
    put_i32(out, kept.layout.spacing.0);
    put_i32(out, kept.layout.spacing.1);
    put_i32(out, kept.layout.icon_size);
    put_u32(out, u32::try_from(kept.layout.items.len()).unwrap_or(0));
    for item in &kept.layout.items {
        put_str(out, &item.parsing);
        put_str(out, &item.name);
        put_i32(out, item.at.0);
        put_i32(out, item.at.1);
        out.push(kind_code(item.kind));
    }
    put_u32(out, u32::try_from(kept.icons.len()).unwrap_or(0));
    for (name, icon) in &kept.icons {
        put_str(out, name);
        out.write_all(&icon.stamp.to_le_bytes())?;
        put_u32(out, icon.pixels.width);
        put_u32(out, icon.pixels.height);
        put_u32(out, u32::try_from(icon.pixels.rgba.len()).unwrap_or(0));
        out.write_all(&icon.pixels.rgba)?;
    }
    Ok(())
}

/// How much of the cache [`read_layout`] reads: the layout comes first, the icons after it.
const LAYOUT_PART: u64 = 512 * 1024;

/// Only the layout the cache keeps, without its icons: a read of its start, for the start of
/// Prostor (the icons are many times the layout's size, and the disk is busy then).
pub(super) fn read_layout(path: &Path) -> Option<DeskLayout> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(LAYOUT_PART)
        .read_to_end(&mut bytes)
        .ok()?;
    let whole = (bytes.len() as u64) < LAYOUT_PART;
    decode_layout(&mut bytes.as_slice())
        .map(|(_, _, layout)| layout)
        // A layout longer than the part read: the whole cache, then.
        .or_else(|| if whole { None } else { read(path).map(|kept| kept.layout) })
}

/// The header and the layout: the cache's version, the icons' side and the items, `input` left
/// at the icons.
fn decode_layout(input: &mut &[u8]) -> Option<(u32, u32, DeskLayout)> {
    let mut magic = [0u8; 8];
    input.read_exact(&mut magic).ok()?;
    let version = get_u32(input)?;
    if &magic != MAGIC || !(OLDEST_READ..=VERSION).contains(&version) {
        return None;
    }
    let icon_px = get_u32(input)?;
    let spacing = (get_i32(input)?, get_i32(input)?);
    let icon_size = get_i32(input)?;
    let count = get_u32(input)?;
    if count > MAX_ITEMS {
        return None;
    }
    let mut items = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let parsing = get_str(input)?;
        let name = get_str(input)?;
        let at = (get_i32(input)?, get_i32(input)?);
        let kind = kind_of_code(get_u8(input)?);
        items.push(DeskItem {
            name,
            parsing,
            at,
            kind,
        });
    }
    Some((
        version,
        icon_px,
        DeskLayout {
            items,
            spacing,
            icon_size,
        },
    ))
}

fn decode(input: &mut &[u8]) -> Option<Kept> {
    let (version, icon_px, layout) = decode_layout(input)?;
    let count = get_u32(input)?;
    if count > MAX_ITEMS {
        return None;
    }
    let mut icons = HashMap::with_capacity(count as usize);
    for _ in 0..count {
        let name = get_str(input)?;
        let mut stamp = [0u8; 8];
        input.read_exact(&mut stamp).ok()?;
        let (width, height, len) = (get_u32(input)?, get_u32(input)?, get_u32(input)?);
        if len > MAX_ICON_BYTES || u64::from(len) != u64::from(width) * u64::from(height) * 4 {
            return None;
        }
        let mut rgba = vec![0u8; len as usize];
        input.read_exact(&mut rgba).ok()?;
        icons.insert(
            name,
            KeptIcon {
                stamp: u64::from_le_bytes(stamp),
                pixels: Thumbnail {
                    width,
                    height,
                    rgba,
                },
            },
        );
    }
    // Kept before Prostor drew HEIC, HEIF and AVIF pictures: their icons are read again.
    if version < 4 {
        icons.retain(|parsing, _| !is_shell_image(parsing));
    }
    Some(Kept {
        icon_px,
        layout,
        icons,
    })
}

const fn kind_code(kind: ItemKind) -> u8 {
    match kind {
        ItemKind::Other => 0,
        ItemKind::Folder => 1,
        ItemKind::RecycleBin => 2,
        ItemKind::Program => 3,
    }
}

const fn kind_of_code(code: u8) -> ItemKind {
    match code {
        1 => ItemKind::Folder,
        2 => ItemKind::RecycleBin,
        3 => ItemKind::Program,
        _ => ItemKind::Other,
    }
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_u32(out, u32::try_from(s.len()).unwrap_or(0));
    out.extend_from_slice(s.as_bytes());
}

fn get_u8(input: &mut &[u8]) -> Option<u8> {
    let mut b = [0u8; 1];
    input.read_exact(&mut b).ok()?;
    Some(b[0])
}

fn get_u32(input: &mut &[u8]) -> Option<u32> {
    let mut b = [0u8; 4];
    input.read_exact(&mut b).ok()?;
    Some(u32::from_le_bytes(b))
}

fn get_i32(input: &mut &[u8]) -> Option<i32> {
    let mut b = [0u8; 4];
    input.read_exact(&mut b).ok()?;
    Some(i32::from_le_bytes(b))
}

fn get_str(input: &mut &[u8]) -> Option<String> {
    let len = get_u32(input)?;
    if len > 64 * 1024 {
        return None;
    }
    let mut bytes = vec![0u8; len as usize];
    input.read_exact(&mut bytes).ok()?;
    String::from_utf8(bytes).ok()
}

/// Whether `parsing` is a picture only the thumbnail host draws (HEIC, HEIF, AVIF).
fn is_shell_image(parsing: &str) -> bool {
    Path::new(parsing)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| arke_core::filetype::is_shell_image_extension(&e.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cache of 0.1.47 (version 3) is read, but the pictures it kept of HEIC files (their
    /// icons then) are dropped, to be read again.
    #[test]
    fn a_version_3_cache_reads_without_its_heic_icons() {
        let mut kept = sample();
        let icon = kept.icons.values().next().unwrap().clone();
        kept.icons.insert(r"C:\d\IMG_1.HEIC".to_owned(), icon);
        let mut bytes = Vec::new();
        encode(&kept, &mut bytes).unwrap();
        bytes[8..12].copy_from_slice(&3u32.to_le_bytes());
        let read = decode(&mut bytes.as_slice()).unwrap();
        assert!(read.icons.contains_key(r"C:\d\a.txt"));
        assert!(!read.icons.contains_key(r"C:\d\IMG_1.HEIC"));
        bytes[8..12].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(decode(&mut bytes.as_slice()), None, "older than 3: ignored");
    }

    fn sample() -> Kept {
        let mut icons = HashMap::new();
        icons.insert(
            r"C:\d\a.txt".to_owned(),
            KeptIcon {
                stamp: 1_700_000_000,
                pixels: Thumbnail {
                    width: 2,
                    height: 1,
                    rgba: vec![1, 2, 3, 4, 5, 6, 7, 8],
                },
            },
        );
        Kept {
            icon_px: 48,
            layout: DeskLayout {
                items: vec![
                    DeskItem {
                        name: "a".to_owned(),
                        parsing: r"C:\d\a.txt".to_owned(),
                        at: (15, 2),
                        kind: ItemKind::Other,
                    },
                    DeskItem {
                        name: "Корзина".to_owned(),
                        parsing: "::{645FF040-5081-101B-9F08-00AA002F954E}".to_owned(),
                        at: (15, 100),
                        kind: ItemKind::RecycleBin,
                    },
                ],
                spacing: (78, 98),
                icon_size: 48,
            },
            icons,
        }
    }

    #[test]
    fn what_is_kept_reads_back_the_same() {
        let kept = sample();
        let mut bytes = Vec::new();
        encode(&kept, &mut bytes).unwrap();
        assert_eq!(decode(&mut bytes.as_slice()), Some(kept));
    }

    #[test]
    fn the_layout_reads_without_the_icons() {
        let kept = sample();
        let mut bytes = Vec::new();
        encode(&kept, &mut bytes).unwrap();
        let (_, icon_px, layout) = decode_layout(&mut bytes.as_slice()).unwrap();
        assert_eq!((icon_px, layout), (kept.icon_px, kept.layout));
    }

    #[test]
    fn a_damaged_cache_is_ignored() {
        let mut bytes = Vec::new();
        encode(&sample(), &mut bytes).unwrap();
        bytes.truncate(bytes.len() - 3);
        assert_eq!(decode(&mut bytes.as_slice()), None);
        assert_eq!(decode(&mut &b"NOTADESK"[..]), None);
    }

    #[test]
    fn an_icon_whose_size_doesnt_match_its_pixels_is_refused() {
        let mut kept = sample();
        kept.icons.values_mut().for_each(|i| i.pixels.width = 3);
        let mut bytes = Vec::new();
        encode(&kept, &mut bytes).unwrap();
        assert_eq!(decode(&mut bytes.as_slice()), None);
    }
}
