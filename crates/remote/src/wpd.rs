//! [`Portable`] over Windows Portable Devices (#292): the WPD API, Windows' own interface to
//! phones and cameras over MTP. See `mtp.rs` for what this version does and doesn't do.
//!
//! WPD is COM. Everything runs on one thread of its own in the multithreaded apartment: MTP
//! does one thing at a time anyway, and the opened devices and the object ids learnt so far live
//! there. Callers hand it jobs and wait with a timeout ([`STEP_TIMEOUT`]); a file comes back in
//! chunks, each with its own timeout ([`CHUNK_TIMEOUT`]), so a big video isn't cut short and a
//! stuck device doesn't hang the caller.

use std::collections::HashMap;
use std::io::Write;
use std::time::{Duration, Instant, SystemTime};

use arke_core::wide;
use windows::Win32::Devices::PortableDevices::{
    E_WPD_DEVICE_NOT_OPEN, IPortableDevice, IPortableDeviceContent, IPortableDeviceDataStream,
    IPortableDeviceKeyCollection, IPortableDeviceManager, IPortableDevicePropVariantCollection,
    IPortableDeviceProperties, IPortableDeviceValues, PORTABLE_DEVICE_DELETE_WITH_RECURSION,
    PortableDeviceFTM, PortableDeviceKeyCollection, PortableDeviceManager,
    PortableDevicePropVariantCollection, PortableDeviceValues, WPD_CLIENT_NAME,
    WPD_CONTENT_TYPE_FOLDER, WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT, WPD_CONTENT_TYPE_GENERIC_FILE,
    WPD_DEVICE_OBJECT_ID, WPD_FUNCTIONAL_CATEGORY_STORAGE, WPD_FUNCTIONAL_OBJECT_CATEGORY,
    WPD_OBJECT_CONTENT_TYPE, WPD_OBJECT_DATE_MODIFIED, WPD_OBJECT_FORMAT,
    WPD_OBJECT_FORMAT_UNSPECIFIED, WPD_OBJECT_ID, WPD_OBJECT_NAME, WPD_OBJECT_ORIGINAL_FILE_NAME,
    WPD_OBJECT_PARENT_ID, WPD_OBJECT_SIZE, WPD_RESOURCE_DEFAULT, WPD_RESOURCE_THUMBNAIL,
};
use windows::Win32::Foundation::{E_ACCESSDENIED, FILETIME, PROPERTYKEY, SYSTEMTIME};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PropVariantClear,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemAlloc,
    CoTaskMemFree, IStream, STGC_DEFAULT, STGM_READ,
};
use windows::Win32::System::Variant::{VT_DATE, VT_ERROR, VT_LPWSTR};
use windows::core::{GUID, HRESULT, Interface as _, PCWSTR, PWSTR};

use crate::error::{RemoteError, RemoteResult};
use crate::hub::TransferSink;
use crate::mtp::{Device, DeviceInfo, Object, Portable, device_key, is_portable, segments};

/// One request to a device: listing a big folder over MTP can take a minute, after
/// [`bulk::SILENCE`] on a device that doesn't answer when asked for all of it at once.
const STEP_TIMEOUT: Duration = Duration::from_secs(60 + bulk::SILENCE.as_secs());
/// One chunk of a file.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(30);
/// Children asked for at a time while listing.
const BATCH: usize = 64;
/// The most read of the thumbnail a device has for a file; they are some tens of KB.
const MAX_THUMBNAIL: u64 = 4 * 1024 * 1024;
/// A piece of a file written to a device at a time.
const WRITE_CHUNK: usize = 256 * 1024;
/// How long the device's side waits for the next piece of a file being written (read from a slow
/// network drive, say) before taking the file back.
const PIECE_TIMEOUT: Duration = Duration::from_secs(120);

mod bulk;

/// MTP response 0x2009 (invalid object handle) as WPD hands it over. Some devices answer it for an
/// object they listed, when asked for its file name or id; they do answer for the rest.
const INVALID_OBJECT_HANDLE: HRESULT = HRESULT(0x8004_2009_u32.cast_signed());

/// Whether a failed property read is worth asking again with fewer properties.
fn retry_plainer(code: HRESULT) -> bool {
    code == INVALID_OBJECT_HANDLE
}

/// Devices that went away: unplugged, or the phone left "File transfer".
const GONE: [HRESULT; 4] = [
    E_WPD_DEVICE_NOT_OPEN,
    // ERROR_DEVICE_NOT_CONNECTED, ERROR_GEN_FAILURE, ERROR_NOT_FOUND
    HRESULT(0x8007_048F_u32.cast_signed()),
    HRESULT(0x8007_001F_u32.cast_signed()),
    HRESULT(0x8007_0490_u32.cast_signed()),
];

type Job = Box<dyn FnOnce(&mut State) + Send>;

/// The WPD backend; cheap to share, the work happens on its thread.
pub struct Wpd {
    jobs: flume::Sender<Job>,
}

impl Wpd {
    /// Starts the WPD thread. Touches no device until asked.
    pub fn new() -> Self {
        let (jobs, rx) = flume::unbounded::<Job>();
        let spawned = std::thread::Builder::new()
            .name("wpd".into())
            .spawn(move || {
                // SAFETY: first COM call on this thread, which stays in the MTA for its life.
                let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                if let Err(err) = joined.ok() {
                    log::warn!("portable devices: cannot join the MTA: {err}");
                    return;
                }
                let mut state = State::default();
                for job in rx {
                    job(&mut state);
                }
            });
        if let Err(err) = spawned {
            log::warn!("portable devices: cannot start the thread: {err}");
        }
        Self { jobs }
    }

    /// Runs `job` on the WPD thread and waits for it, [`STEP_TIMEOUT`] at most.
    fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut State) -> RemoteResult<T> + Send + 'static,
    ) -> RemoteResult<T> {
        let (tx, rx) = flume::bounded(1);
        let sent = self.jobs.send(Box::new(move |state| {
            let _ = tx.send(job(state));
        }));
        if sent.is_err() {
            // The WPD thread couldn't start.
            return Err(RemoteError::DeviceGone);
        }
        rx.recv_timeout(STEP_TIMEOUT)
            .unwrap_or(Err(RemoteError::Timeout))
    }
}

impl Default for Wpd {
    fn default() -> Self {
        Self::new()
    }
}

impl Portable for Wpd {
    fn devices(&self) -> RemoteResult<Vec<Device>> {
        self.run(State::devices)
    }

    fn list(&self, device: &str, path: &str) -> RemoteResult<Vec<Object>> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| {
            state.on(&device, |open| {
                let parent = open.resolve(&path)?;
                let at_root = segments(&path).is_empty();
                let children = open.children(&parent, &path)?;
                Ok(children
                    .into_iter()
                    // The device root also lists functional objects that hold no files.
                    .filter(|o| !at_root || o.storage)
                    .map(|o| o.object)
                    .collect())
            })
        })
    }

    fn stat(&self, device: &str, path: &str) -> RemoteResult<Object> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| {
            state.on(&device, |open| {
                let names = segments(&path);
                let Some((name, parent)) = names.split_last() else {
                    return Ok(Object {
                        name: String::new(),
                        is_folder: true,
                        size: 0,
                        modified: None,
                    });
                };
                let parent_path = format!("/{}", parent.join("/"));
                let parent_id = open.resolve(&parent_path)?;
                open.children(&parent_id, &parent_path)?
                    .into_iter()
                    .find(|o| o.object.name == *name)
                    .map(|o| o.object)
                    .ok_or(RemoteError::NotFound)
            })
        })
    }

    fn thumbnail(&self, device: &str, path: &str) -> RemoteResult<Option<Vec<u8>>> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| {
            state.on(&device, |open| {
                let id = open.resolve(&path)?;
                let mut picture = Vec::new();
                let read = open.stream(
                    &id,
                    &WPD_RESOURCE_THUMBNAIL,
                    MAX_THUMBNAIL,
                    &mut |mut chunk| {
                        picture.append(&mut chunk);
                        true
                    },
                );
                match read {
                    Ok(()) => Ok((!picture.is_empty()).then_some(picture)),
                    // The device says in its own ways that a file has none.
                    Err(RemoteError::Server(_) | RemoteError::NotFound) => Ok(None),
                    Err(err) => Err(err),
                }
            })
        })
    }

    fn read(
        &self,
        device: &str,
        path: &str,
        out: &mut dyn Write,
        max: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<u64> {
        // The WPD thread reads and hands chunks over; dropping the receiver (cancel, timeout)
        // stops it at its next chunk.
        let (tx, rx) = flume::bounded::<RemoteResult<Vec<u8>>>(4);
        let (device, path) = (device.to_owned(), path.to_owned());
        let sent = self.jobs.send(Box::new(move |state| {
            let streamed = state.on(&device, |open| {
                let id = open.resolve(&path)?;
                open.stream(&id, &WPD_RESOURCE_DEFAULT, max, &mut |chunk| {
                    tx.send(Ok(chunk)).is_ok()
                })
            });
            if let Err(err) = streamed {
                let _ = tx.send(Err(err));
            }
        }));
        if sent.is_err() {
            return Err(RemoteError::DeviceGone);
        }
        let mut copied = 0u64;
        loop {
            if sink.cancelled() {
                return Err(RemoteError::Cancelled);
            }
            match rx.recv_timeout(CHUNK_TIMEOUT) {
                Ok(Ok(chunk)) => {
                    out.write_all(&chunk)?;
                    copied += chunk.len() as u64;
                    sink.add_bytes(chunk.len() as u64);
                }
                Ok(Err(err)) => return Err(err),
                Err(flume::RecvTimeoutError::Disconnected) => return Ok(copied),
                Err(flume::RecvTimeoutError::Timeout) => return Err(RemoteError::Timeout),
            }
        }
    }

    fn mkdir(&self, device: &str, path: &str) -> RemoteResult<()> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| state.changing(&device, |open| open.make_folder(&path)))
    }

    fn write(
        &self,
        device: &str,
        path: &str,
        reader: &mut dyn std::io::Read,
        len: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()> {
        // This thread reads the file and hands it over in pieces; the WPD thread writes them. An
        // empty piece ends the file: without one (cancelled, the file unreadable) the device
        // takes the file back.
        let (pieces, rx) = flume::bounded::<Vec<u8>>(4);
        let (done_tx, done) = flume::bounded::<RemoteResult<()>>(1);
        let (device, path) = (device.to_owned(), path.to_owned());
        let sent = self.jobs.send(Box::new(move |state| {
            let written = state.changing(&device, |open| open.write_file(&path, len, &rx));
            let _ = done_tx.send(written);
        }));
        if sent.is_err() {
            return Err(RemoteError::DeviceGone);
        }
        // The WPD thread's answer once it stopped taking pieces (refused, or done).
        let answer = |done: &flume::Receiver<RemoteResult<()>>| {
            done.recv_timeout(STEP_TIMEOUT)
                .unwrap_or(Err(RemoteError::Timeout))
        };
        let mut buf = vec![0u8; WRITE_CHUNK];
        loop {
            if sink.cancelled() {
                drop(pieces);
                let _ = answer(&done);
                return Err(RemoteError::Cancelled);
            }
            let n = match reader.read(&mut buf) {
                Ok(n) => n,
                Err(err) => {
                    drop(pieces);
                    let _ = answer(&done);
                    return Err(err.into());
                }
            };
            let last = n == 0;
            if pieces
                .send_timeout(buf[..n].to_vec(), STEP_TIMEOUT)
                .is_err()
            {
                // The device stopped taking the file: its answer says why.
                return answer(&done).and(Err(RemoteError::Timeout));
            }
            if last {
                return answer(&done);
            }
            sink.add_bytes(n as u64);
        }
    }

    fn delete(&self, device: &str, path: &str) -> RemoteResult<()> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| state.changing(&device, |open| open.delete(&path)))
    }

    fn rename(&self, device: &str, from: &str, to: &str) -> RemoteResult<()> {
        let (device, from, to) = (device.to_owned(), from.to_owned(), to.to_owned());
        self.run(move |state| state.changing(&device, |open| open.rename(&from, &to)))
    }
}

/// What lives on the WPD thread.
#[derive(Default)]
struct State {
    manager: Option<IPortableDeviceManager>,
    /// Device key -> PnP id, from the last device list.
    ids: HashMap<String, String>,
    /// Opened devices by key.
    open: HashMap<String, Open>,
}

impl State {
    fn manager(&mut self) -> RemoteResult<IPortableDeviceManager> {
        if let Some(manager) = &self.manager {
            return Ok(manager.clone());
        }
        // SAFETY: plain COM activation on this MTA thread.
        let manager: IPortableDeviceManager =
            unsafe { CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        self.manager = Some(manager.clone());
        Ok(manager)
    }

    fn devices(&mut self) -> RemoteResult<Vec<Device>> {
        let manager = self.manager()?;
        let mut ids = Vec::new();
        // The two-call pattern: count, then that many ids, each freed after copying.
        // SAFETY: a COM call on the WPD thread.
        unsafe { manager.RefreshDeviceList() }.map_err(wpd_error)?;
        let mut count = 0u32;
        // SAFETY: a null buffer only asks for the count, written to a valid out pointer.
        unsafe { manager.GetDevices(std::ptr::null_mut(), &raw mut count) }.map_err(wpd_error)?;
        let mut raw = vec![PWSTR::null(); count as usize];
        // SAFETY: `raw` has room for `count` ids; the out pointer is valid.
        unsafe { manager.GetDevices(raw.as_mut_ptr(), &raw mut count) }.map_err(wpd_error)?;
        for id in raw.into_iter().take(count as usize) {
            // SAFETY: each id is a NUL-terminated string the call allocated.
            if let Ok(text) = unsafe { id.to_string() } {
                ids.push(text);
            }
            // SAFETY: the id was allocated with CoTaskMemAlloc for this caller and is not used
            // after this.
            unsafe { CoTaskMemFree(Some(id.0.cast_const().cast())) };
        }
        let mut out = Vec::new();
        self.ids.clear();
        for id in ids {
            // Disk volumes WPD also lists are drives, shown under This PC already (#437).
            if !is_portable(&DeviceInfo { pnp_id: id.clone() }) {
                continue;
            }
            let name = friendly_name(&manager, &id).unwrap_or_else(|| id.clone());
            let key = device_key(&name, &id);
            self.ids.insert(key.clone(), id);
            out.push(Device { key, name });
        }
        // Devices gone since are closed.
        self.open.retain(|key, _| out.iter().any(|d| d.key == *key));
        Ok(out)
    }

    /// Like [`Self::on`], for a change on the device: an iPhone (Apple's USB vendor id) takes
    /// none over the cable, so none is tried.
    fn changing<T>(
        &mut self,
        key: &str,
        f: impl FnOnce(&mut Open) -> RemoteResult<T>,
    ) -> RemoteResult<T> {
        if !self.ids.contains_key(key) {
            self.devices()?;
        }
        if self
            .ids
            .get(key)
            .is_some_and(|pnp| pnp.to_ascii_lowercase().contains("vid_05ac"))
        {
            return Err(RemoteError::IphoneReadOnly);
        }
        self.on(key, f)
    }

    /// Runs `f` on the opened device `key`, opening it first; a device that went away is
    /// forgotten so the next request opens it afresh.
    fn on<T>(
        &mut self,
        key: &str,
        f: impl FnOnce(&mut Open) -> RemoteResult<T>,
    ) -> RemoteResult<T> {
        if !self.open.contains_key(key) {
            if !self.ids.contains_key(key) {
                self.devices()?;
            }
            let id = self.ids.get(key).ok_or(RemoteError::DeviceGone)?.clone();
            let opened = Open::new(&id)?;
            self.open.insert(key.to_owned(), opened);
        }
        let open = self.open.get_mut(key).ok_or(RemoteError::DeviceGone)?;
        let result = f(open);
        if matches!(result, Err(RemoteError::DeviceGone)) {
            self.open.remove(key);
        }
        result
    }
}

fn friendly_name(manager: &IPortableDeviceManager, id: &str) -> Option<String> {
    let id = wide(id);
    let mut len = 0u32;
    // The two-call pattern: the length, then a buffer of the size asked for.
    // SAFETY: id is NUL-terminated and outlives the call; a null buffer only asks for the length.
    unsafe { manager.GetDeviceFriendlyName(PCWSTR(id.as_ptr()), PWSTR::null(), &raw mut len) }
        .ok()?;
    let mut buf = vec![0u16; len as usize + 1];
    // SAFETY: id is NUL-terminated and outlives the call; buf has room for `len` characters.
    unsafe {
        manager.GetDeviceFriendlyName(PCWSTR(id.as_ptr()), PWSTR(buf.as_mut_ptr()), &raw mut len)
    }
    .ok()?;
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let name = String::from_utf16_lossy(&buf[..end]);
    (!name.trim().is_empty()).then(|| name.trim().to_owned())
}

/// A child object as listed.
struct Child {
    id: String,
    object: Object,
    /// A storage (what the device root holds).
    storage: bool,
}

/// An opened device.
struct Open {
    device: IPortableDevice,
    content: IPortableDeviceContent,
    properties: IPortableDeviceProperties,
    keys: IPortableDeviceKeyCollection,
    /// `keys` without the file name and id, for the objects a device fails to answer `keys` for.
    plain_keys: IPortableDeviceKeyCollection,
    /// Whether a folder's properties are asked for at once ([`bulk`]); not once that failed.
    bulk: bool,
    /// Object ids by path, learnt while listing.
    ids: HashMap<String, String>,
    /// The folders listed since the device was opened: their children are all in `ids`.
    listed: std::collections::HashSet<String>,
}

impl Open {
    fn new(pnp_id: &str) -> RemoteResult<Self> {
        let id = wide(pnp_id);
        // SAFETY: plain COM activation on the WPD thread.
        let device: IPortableDevice =
            unsafe { CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        // SAFETY: plain COM activation on the WPD thread.
        let client: IPortableDeviceValues =
            unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        // SAFETY: a COM call on the WPD thread; the key and the string are static.
        unsafe { client.SetStringValue(&WPD_CLIENT_NAME, windows::core::w!("Prostor")) }
            .map_err(wpd_error)?;
        // SAFETY: a COM call on the WPD thread; id is NUL-terminated and outlives it.
        unsafe { device.Open(PCWSTR(id.as_ptr()), &client) }.map_err(wpd_error)?;
        // SAFETY: a COM call on the WPD thread.
        let content = unsafe { device.Content() }.map_err(wpd_error)?;
        // SAFETY: a COM call on the WPD thread.
        let properties = unsafe { content.Properties() }.map_err(wpd_error)?;
        // SAFETY: plain COM activation on the WPD thread.
        let keys: IPortableDeviceKeyCollection =
            unsafe { CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        // SAFETY: plain COM activation on the WPD thread.
        let plain_keys: IPortableDeviceKeyCollection =
            unsafe { CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        for key in [
            WPD_OBJECT_ID,
            WPD_OBJECT_ORIGINAL_FILE_NAME,
            WPD_OBJECT_NAME,
            WPD_OBJECT_CONTENT_TYPE,
            WPD_OBJECT_SIZE,
            WPD_OBJECT_DATE_MODIFIED,
            WPD_FUNCTIONAL_OBJECT_CATEGORY,
        ] {
            // SAFETY: a COM call on the WPD thread; key outlives it.
            unsafe { keys.Add(&raw const key) }.map_err(wpd_error)?;
            if key != WPD_OBJECT_ID && key != WPD_OBJECT_ORIGINAL_FILE_NAME {
                // SAFETY: a COM call on the WPD thread; key outlives it.
                unsafe { plain_keys.Add(&raw const key) }.map_err(wpd_error)?;
            }
        }
        // SAFETY: a static NUL-terminated string.
        let root = unsafe { WPD_DEVICE_OBJECT_ID.to_string() }.unwrap_or_default();
        log::info!("portable device opened");
        Ok(Self {
            device,
            content,
            properties,
            keys,
            plain_keys,
            bulk: true,
            ids: HashMap::from([("/".to_owned(), root)]),
            listed: std::collections::HashSet::new(),
        })
    }

    /// The object id at `path`, listing the folders above it that weren't listed yet.
    fn resolve(&mut self, path: &str) -> RemoteResult<String> {
        let names = segments(path);
        let mut at = "/".to_owned();
        let mut id = self.ids.get(&at).cloned().ok_or(RemoteError::NotFound)?;
        for name in names {
            let next = if at == "/" {
                format!("/{name}")
            } else {
                format!("{at}/{name}")
            };
            if !self.ids.contains_key(&next) {
                self.children(&id, &at)?;
            }
            id = self.ids.get(&next).cloned().ok_or(RemoteError::NotFound)?;
            at = next;
        }
        Ok(id)
    }

    /// The children of the object `parent` (at `path`), remembering their ids.
    fn children(&mut self, parent: &str, path: &str) -> RemoteResult<Vec<Child>> {
        let started = Instant::now();
        let parent_w = wide(parent);
        let mut ids = Vec::new();
        // SAFETY: a COM call on the WPD thread; parent_w is NUL-terminated and outlives it.
        let objects = unsafe { self.content.EnumObjects(0, PCWSTR(parent_w.as_ptr()), None) }
            .map_err(wpd_error)?;
        loop {
            let mut batch = [PWSTR::null(); BATCH];
            let mut fetched = 0u32;
            // SAFETY: a COM call on the WPD thread; batch has room for BATCH ids.
            let hr = unsafe { objects.Next(&mut batch, &raw mut fetched) };
            for id in batch.iter().take(fetched as usize) {
                // SAFETY: each id is a NUL-terminated string the call allocated.
                if let Ok(text) = unsafe { id.to_string() } {
                    ids.push(text);
                }
                // SAFETY: the id was allocated with CoTaskMemAlloc for this caller and is not
                // used after this.
                unsafe { CoTaskMemFree(Some(id.0.cast_const().cast())) };
            }
            hr.ok().map_err(wpd_error)?;
            if (fetched as usize) < BATCH {
                break;
            }
        }
        let enumerated = started.elapsed();
        let mut bulk = if self.bulk && ids.len() >= bulk::WORTH_IT {
            bulk::children(&self.properties, &self.keys, parent).unwrap_or_else(|| {
                // Not asked again on this device.
                self.bulk = false;
                HashMap::new()
            })
        } else {
            HashMap::new()
        };
        let (count, at_once) = (ids.len(), bulk.len());
        let mut out = Vec::with_capacity(count);
        // What this folder held before is forgotten (the phone may have changed it on its own:
        // a file deleted, taken again under the same name): its items' ids are the ones now.
        let inside = if path == "/" {
            "/".to_owned()
        } else {
            format!("{path}/")
        };
        self.ids
            .retain(|p, _| !p.starts_with(&inside) || p.len() == inside.len());
        self.listed.retain(|p| !p.starts_with(&inside));
        for id in ids {
            let child = match bulk.remove(&id) {
                Some(child) => child,
                None => match self.child(&id)? {
                    Some(child) => child,
                    None => continue,
                },
            };
            let full = if path == "/" {
                format!("/{}", child.object.name)
            } else {
                format!("{path}/{}", child.object.name)
            };
            // Two objects of one name (MTP allows it): the first one is the one shown.
            self.ids.entry(full).or_insert_with(|| child.id.clone());
            out.push(child);
        }
        self.listed.insert(path.to_owned());
        if count >= bulk::WORTH_IT {
            // Timings and counts only, so a report of a slow phone says which part was slow.
            log::info!(
                "portable device: {count} objects listed in {} ms (ids {} ms, {at_once} at once)",
                started.elapsed().as_millis(),
                enumerated.as_millis()
            );
        }
        Ok(out)
    }

    /// One object's properties; `None` for what isn't a file, folder or storage.
    fn child(&self, id: &str) -> RemoteResult<Option<Child>> {
        let id_w = wide(id);
        let id_ptr = PCWSTR(id_w.as_ptr());
        // SAFETY: a COM call on the WPD thread; id_w is NUL-terminated and outlives it.
        let values = unsafe { self.properties.GetValues(id_ptr, &self.keys) }
            .or_else(|err| {
                if !retry_plainer(err.code()) {
                    return Err(err);
                }
                // The id came from the device's own listing, and child_from falls back to the
                // object's name, so both keys can go. Only asked after the failure.
                // SAFETY: a COM call on the WPD thread; id_w outlives it.
                unsafe { self.properties.GetValues(id_ptr, &self.plain_keys) }
            })
            .map_err(wpd_error)?;
        Ok(child_from(id, &values))
    }

    /// Reads the object `id` (or another `resource` of it, its thumbnail) and hands it to `chunk`
    /// piece by piece, at most `max` bytes; stops when `chunk` returns `false`.
    fn stream(
        &self,
        id: &str,
        resource: &PROPERTYKEY,
        max: u64,
        chunk: &mut dyn FnMut(Vec<u8>) -> bool,
    ) -> RemoteResult<()> {
        let id_w = wide(id);
        // SAFETY: a COM call on the WPD thread.
        let resources = unsafe { self.content.Transfer() }.map_err(wpd_error)?;
        let mut optimal = 0u32;
        let mut stream: Option<IStream> = None;
        // SAFETY: a COM call on the WPD thread; id_w is NUL-terminated and outlives it, and the
        // out pointers are valid.
        unsafe {
            resources.GetStream(
                PCWSTR(id_w.as_ptr()),
                resource,
                STGM_READ.0,
                &raw mut optimal,
                &raw mut stream,
            )
        }
        .map_err(wpd_error)?;
        let stream = stream.ok_or(RemoteError::NotFound)?;
        let size = (optimal as usize).clamp(64 * 1024, 1024 * 1024);
        let mut left = max;
        while left > 0 {
            let mut buf = vec![0u8; size.min(usize::try_from(left).unwrap_or(size))];
            let mut read = 0u32;
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: a COM call on the WPD thread into a buffer of `len` bytes.
            unsafe { stream.Read(buf.as_mut_ptr().cast(), len, Some(&raw mut read)) }
                .ok()
                .map_err(wpd_error)?;
            if read == 0 {
                break;
            }
            buf.truncate(read as usize);
            left -= u64::from(read);
            if !chunk(buf) {
                return Err(RemoteError::Cancelled);
            }
        }
        Ok(())
    }
}

impl Open {
    /// Where a new item at `path` goes: its folder's id and its name. Not into the device's root
    /// (that holds its storages), and not over an item of the same name: MTP keeps two of one
    /// name side by side, so a name taken is refused, as on a disk.
    fn new_place<'p>(&mut self, path: &'p str) -> RemoteResult<(String, &'p str, String)> {
        let names = segments(path);
        let Some((name, parent)) = names.split_last() else {
            return Err(RemoteError::ReadOnly);
        };
        if parent.is_empty() {
            return Err(RemoteError::ReadOnly);
        }
        let parent_path = format!("/{}", parent.join("/"));
        let full = format!("{parent_path}/{name}");
        let parent_id = self.resolve(&parent_path)?;
        if !self.listed.contains(&parent_path) {
            self.children(&parent_id, &parent_path)?;
        }
        if self.ids.contains_key(&full) {
            return Err(RemoteError::Exists);
        }
        Ok((parent_id, name, full))
    }

    /// Creates the folder at `path`.
    fn make_folder(&mut self, path: &str) -> RemoteResult<()> {
        let (parent, name, full) = self.new_place(path)?;
        let values = new_object(&parent, name, None)?;
        let mut id = PWSTR::null();
        // SAFETY: a COM call on the WPD thread; the out pointer is valid.
        unsafe {
            self.content
                .CreateObjectWithPropertiesOnly(&values, &raw mut id)
        }
        .map_err(wpd_error)?;
        if let Some(id) = take_string(id) {
            self.ids.insert(full, id);
        }
        Ok(())
    }

    /// Writes the file at `path`, `len` bytes, from the pieces `pieces` brings (an empty one ends
    /// it). One whose pieces stop coming, or that the device refuses midway, is taken back.
    fn write_file(
        &mut self,
        path: &str,
        len: u64,
        pieces: &flume::Receiver<Vec<u8>>,
    ) -> RemoteResult<()> {
        let (parent, name, full) = self.new_place(path)?;
        let values = new_object(&parent, name, Some(len))?;
        let mut stream: Option<IStream> = None;
        let mut optimal = 0u32;
        let mut cookie = PWSTR::null();
        // SAFETY: a COM call on the WPD thread; the out pointers are valid.
        unsafe {
            self.content.CreateObjectWithPropertiesAndData(
                &values,
                &raw mut stream,
                &raw mut optimal,
                &raw mut cookie,
            )
        }
        .map_err(wpd_error)?;
        let _ = take_string(cookie);
        let stream = stream.ok_or_else(|| RemoteError::Server("no stream".into()))?;
        let written = (|| {
            loop {
                // No piece in time, or none to come: the copy stopped (cancelled, failed).
                let Ok(piece) = pieces.recv_timeout(PIECE_TIMEOUT) else {
                    return Err(RemoteError::Cancelled);
                };
                if piece.is_empty() {
                    return Ok(());
                }
                let mut at = 0usize;
                while at < piece.len() {
                    let rest = &piece[at..];
                    let mut n = 0u32;
                    let cb = u32::try_from(rest.len()).unwrap_or(u32::MAX);
                    // SAFETY: a COM call on the WPD thread from a buffer of `cb` bytes.
                    unsafe { stream.Write(rest.as_ptr().cast(), cb, Some(&raw mut n)) }
                        .ok()
                        .map_err(wpd_error)?;
                    if n == 0 {
                        return Err(RemoteError::Server("the device took nothing".into()));
                    }
                    at += n as usize;
                }
            }
        })();
        if let Err(err) = written {
            // Taken back: no half file is left on the phone.
            // SAFETY: a COM call on the WPD thread on the stream created above.
            let _ = unsafe { stream.Revert() };
            return Err(err);
        }
        // SAFETY: as above.
        if let Err(err) = unsafe { stream.Commit(STGC_DEFAULT) } {
            // SAFETY: as above.
            let _ = unsafe { stream.Revert() };
            self.relist_parent(path);
            return Err(wpd_error(err));
        }
        // Its id, so the file resolves without its folder listed again.
        match stream
            .cast::<IPortableDeviceDataStream>()
            .ok()
            // SAFETY: as above.
            .and_then(|data| unsafe { data.GetObjectID() }.ok())
            .and_then(take_string)
        {
            Some(id) => {
                self.ids.insert(full, id);
            }
            // Not known: its folder is listed again when next asked, so the name counts as taken.
            None => self.relist_parent(path),
        }
        Ok(())
    }

    /// Deletes the file or folder at `path`, a folder with everything in it. Not a storage.
    fn delete(&mut self, path: &str) -> RemoteResult<()> {
        if segments(path).len() < 2 {
            return Err(RemoteError::ReadOnly);
        }
        let id = self.resolve(path)?;
        let ids = id_collection(&id)?;
        let mut results: Option<IPortableDevicePropVariantCollection> = None;
        // SAFETY: a COM call on the WPD thread; the out pointer is valid.
        let deleted = unsafe {
            self.content.Delete(
                PORTABLE_DEVICE_DELETE_WITH_RECURSION.0.cast_unsigned(),
                &ids,
                &raw mut results,
            )
        };
        // Whatever happened, what the folder holds is asked again.
        self.forget(path);
        self.relist_parent(path);
        deleted.map_err(wpd_error)?;
        first_result(results.as_ref()).map_err(wpd_error)
    }

    /// Renames or moves the item at `from` to `to` (a free name), on this device. Not a storage.
    fn rename(&mut self, from: &str, to: &str) -> RemoteResult<()> {
        let from_names = segments(from);
        let to_names = segments(to);
        let (Some((name, parent)), Some((new_name, new_parent))) =
            (from_names.split_last(), to_names.split_last())
        else {
            return Err(RemoteError::ReadOnly);
        };
        if parent.is_empty() {
            return Err(RemoteError::ReadOnly);
        }
        let id = self.resolve(from)?;
        let (new_parent_id, _, _) = self.new_place(to)?;
        if parent != new_parent {
            let ids = id_collection(&id)?;
            let into = wide(&new_parent_id);
            let mut results: Option<IPortableDevicePropVariantCollection> = None;
            // SAFETY: a COM call on the WPD thread; `into` is NUL-terminated and outlives it,
            // and the out pointer is valid.
            let moved = unsafe {
                self.content
                    .Move(&ids, PCWSTR(into.as_ptr()), &raw mut results)
            }
            .and_then(|()| first_result(results.as_ref()));
            if let Err(err) = moved {
                self.relist_parent(from);
                return Err(wpd_error(err));
            }
        }
        let renamed = if name == new_name {
            Ok(())
        } else {
            self.set_name(&id, new_name)
        };
        // Whatever happened, the folders it left and came to are listed again when next asked.
        self.forget(from);
        self.relist_parent(from);
        self.relist_parent(to);
        renamed
    }

    /// Gives the object `id` the file name `name`.
    fn set_name(&self, id: &str, name: &str) -> RemoteResult<()> {
        // SAFETY: plain COM activation on the WPD thread.
        let values: IPortableDeviceValues =
            unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        // The file name whole, the shown name without its extension (as `new_object` sets them).
        let shown = std::path::Path::new(name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(name);
        let (id_w, name_w, shown_w) = (wide(id), wide(name), wide(shown));
        for (key, text) in [
            (WPD_OBJECT_ORIGINAL_FILE_NAME, &name_w),
            (WPD_OBJECT_NAME, &shown_w),
        ] {
            // SAFETY: a COM call on the WPD thread; the values keep a copy of the text.
            unsafe { values.SetStringValue(&raw const key, PCWSTR(text.as_ptr())) }
                .map_err(wpd_error)?;
        }
        // SAFETY: a COM call on the WPD thread; `id_w` is NUL-terminated and outlives it.
        let results = unsafe { self.properties.SetValues(PCWSTR(id_w.as_ptr()), &values) }
            .map_err(wpd_error)?;
        // The file name is what counts (the shown name some devices keep to themselves).
        // SAFETY: a COM call on the WPD thread with a static key.
        if let Ok(code) = unsafe { results.GetErrorValue(&WPD_OBJECT_ORIGINAL_FILE_NAME) }
            && code.is_err()
        {
            return Err(wpd_error(windows::core::Error::from_hresult(code)));
        }
        Ok(())
    }

    /// Has the folder `path` is in listed again when next asked for (what it holds changed in a
    /// way not followed here).
    fn relist_parent(&mut self, path: &str) {
        let names = segments(path);
        if let Some((_, parent)) = names.split_last() {
            self.listed.remove(&format!("/{}", parent.join("/")));
        }
    }

    /// Forgets the ids under `path` (it was deleted, renamed or moved).
    fn forget(&mut self, path: &str) {
        let full = format!("/{}", segments(path).join("/"));
        let inside = format!("{full}/");
        self.ids
            .retain(|p, _| *p != full && !p.starts_with(&inside));
        self.listed
            .retain(|p| *p != full && !p.starts_with(&inside));
    }
}

/// The outcome for the first object of a call that takes several (Delete, Move): the call itself
/// succeeds (`S_FALSE`) when some objects were refused, each object's code is in its results.
fn first_result(
    results: Option<&IPortableDevicePropVariantCollection>,
) -> windows::core::Result<()> {
    let Some(results) = results else {
        return Ok(());
    };
    let mut count = 0u32;
    // SAFETY: a COM call on the WPD thread; `count` outlives it.
    unsafe { results.GetCount(&raw mut count) }?;
    if count == 0 {
        return Ok(());
    }
    let mut value = PROPVARIANT::default();
    // SAFETY: as above; `value` is written by the call and cleared below.
    unsafe { results.GetAt(0, &raw mut value) }?;
    // SAFETY: a PROPVARIANT the call filled; reading its type tag is always valid.
    let inner = unsafe { &value.Anonymous.Anonymous };
    // SAFETY: the type says the error code is the field set.
    let code = (inner.vt == VT_ERROR).then(|| HRESULT(unsafe { inner.Anonymous.scode }));
    // SAFETY: `value` was filled by GetAt and isn't used after this.
    let _ = unsafe { PropVariantClear(&raw mut value) };
    match code {
        Some(code) if code.is_err() => Err(windows::core::Error::from_hresult(code)),
        _ => Ok(()),
    }
}

/// A collection of the one object id `id`, for the calls that take several.
fn id_collection(id: &str) -> RemoteResult<IPortableDevicePropVariantCollection> {
    // SAFETY: plain COM activation on the WPD thread.
    let ids: IPortableDevicePropVariantCollection = unsafe {
        CoCreateInstance(
            &PortableDevicePropVariantCollection,
            None,
            CLSCTX_INPROC_SERVER,
        )
    }
    .map_err(wpd_error)?;
    let mut one = string_variant(id).ok_or(RemoteError::Timeout)?;
    // SAFETY: a COM call on the WPD thread; the collection keeps a copy of `one`.
    let added = unsafe { ids.Add(&raw const one) };
    // SAFETY: `one` was made by `string_variant` and isn't used after this.
    let _ = unsafe { PropVariantClear(&raw mut one) };
    added.map_err(wpd_error)?;
    Ok(ids)
}

/// The properties of a new object in the folder `parent` named `name`: a file of `size` bytes,
/// or a folder (`None`).
fn new_object(parent: &str, name: &str, size: Option<u64>) -> RemoteResult<IPortableDeviceValues> {
    // SAFETY: plain COM activation on the WPD thread.
    let values: IPortableDeviceValues =
        unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
            .map_err(wpd_error)?;
    // The file name whole, and the shown name without its extension, as Windows' own copies to
    // a device set them (some devices take the shown name for the title of the file).
    let shown = match size {
        Some(_) => std::path::Path::new(name)
            .file_stem()
            .map_or(name, |stem| stem.to_str().unwrap_or(name)),
        None => name,
    };
    let (parent_w, name_w, shown_w) = (wide(parent), wide(name), wide(shown));
    let text = |key: &PROPERTYKEY, value: &[u16]| {
        // SAFETY: a COM call on the WPD thread; `value` is NUL-terminated and outlives it (the
        // values keep a copy).
        unsafe { values.SetStringValue(key, PCWSTR(value.as_ptr())) }
    };
    let guid = |key: &PROPERTYKEY, value: &GUID| {
        // SAFETY: a COM call on the WPD thread; the values keep a copy of `value`.
        unsafe { values.SetGuidValue(key, value) }
    };
    let set = || -> windows::core::Result<()> {
        text(&WPD_OBJECT_PARENT_ID, &parent_w)?;
        text(&WPD_OBJECT_NAME, &shown_w)?;
        text(&WPD_OBJECT_ORIGINAL_FILE_NAME, &name_w)?;
        match size {
            Some(size) => {
                guid(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_GENERIC_FILE)?;
                guid(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_UNSPECIFIED)?;
                // SAFETY: a COM call on the WPD thread with a static key.
                unsafe { values.SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, size) }
            }
            None => guid(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_FOLDER),
        }
    };
    set().map_err(wpd_error)?;
    Ok(values)
}

/// A string a call allocated for this caller, freed; `None` when there is none.
fn take_string(text: PWSTR) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: a NUL-terminated string the call allocated.
    let owned = unsafe { text.to_string() }.ok();
    // SAFETY: allocated with CoTaskMemAlloc for this caller, not used after this.
    unsafe { CoTaskMemFree(Some(text.0.cast_const().cast())) };
    owned
}

/// A `VT_LPWSTR` PROPVARIANT holding `text`, its string allocated with `CoTaskMemAlloc` (freed by
/// `PropVariantClear`).
fn string_variant(text: &str) -> Option<PROPVARIANT> {
    let units = wide(text);
    // SAFETY: allocates room for `units`, written in full below and then owned by the variant.
    let ptr = unsafe { CoTaskMemAlloc(units.len() * 2) }.cast::<u16>();
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` has room for `units.len()` code units.
    unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len()) };
    Some(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_LPWSTR,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    pwszVal: PWSTR(ptr),
                },
            }),
        },
    })
}

impl Drop for Open {
    fn drop(&mut self) {
        // Ignored: the device is let go of either way, and nothing is left to do.
        // SAFETY: closes the device this struct opened.
        let _ = unsafe { self.device.Close() };
    }
}

/// A string among an object's properties, `None` when missing or empty.
fn text_value(values: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<String> {
    // SAFETY: a COM call on the thread that got the values.
    let raw = unsafe { values.GetStringValue(key) }.ok()?;
    // SAFETY: a NUL-terminated string the call allocated.
    let text = unsafe { raw.to_string() }.ok();
    // SAFETY: the string was allocated with CoTaskMemAlloc for this caller and is not used after
    // this.
    unsafe { CoTaskMemFree(Some(raw.0.cast_const().cast())) };
    text.filter(|t| !t.is_empty())
}

/// The object `id` with these properties; `None` for what isn't a file, folder or storage.
fn child_from(id: &str, values: &IPortableDeviceValues) -> Option<Child> {
    // SAFETY: a COM call on the thread that got the values.
    let kind: GUID = unsafe { values.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE) }.unwrap_or_default();
    let functional = kind == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT;
    let storage = functional && {
        // SAFETY: a COM call on the thread that got the values.
        let category = unsafe { values.GetGuidValue(&WPD_FUNCTIONAL_OBJECT_CATEGORY) };
        category.is_ok_and(|c| c == WPD_FUNCTIONAL_CATEGORY_STORAGE)
    };
    if functional && !storage {
        return None;
    }
    let name = text_value(values, &WPD_OBJECT_ORIGINAL_FILE_NAME)
        .or_else(|| text_value(values, &WPD_OBJECT_NAME))?;
    let is_folder = storage || kind == WPD_CONTENT_TYPE_FOLDER;
    let size = if is_folder {
        0
    } else {
        // SAFETY: a COM call on the thread that got the values.
        unsafe { values.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE) }.unwrap_or(0)
    };
    // SAFETY: a COM call on the thread that got the values.
    let modified = unsafe { values.GetValue(&WPD_OBJECT_DATE_MODIFIED) }
        .ok()
        .and_then(|mut value| {
            // SAFETY: every PROPVARIANT the call returns is the tagged variant.
            let tagged = unsafe { &value.Anonymous.Anonymous };
            let date = (tagged.vt == VT_DATE).then(|| {
                // SAFETY: a VT_DATE value holds a date.
                unsafe { tagged.Anonymous.date }
            });
            // Ignored: the date is copied out already, and nothing is left to do.
            // SAFETY: value is the PROPVARIANT the call filled in, cleared once.
            let _ = unsafe { PropVariantClear(&raw mut value) };
            date.and_then(ole_date)
        });
    Some(Child {
        id: id.to_owned(),
        object: Object {
            name,
            is_folder,
            size,
            modified,
        },
        storage,
    })
}

/// A WPD failure as what the user should know.
fn wpd_error(err: windows::core::Error) -> RemoteError {
    let code = err.code();
    if code == E_ACCESSDENIED {
        RemoteError::Locked
    } else if GONE.contains(&code) {
        RemoteError::DeviceGone
    } else {
        RemoteError::Server(err.message())
    }
}

/// An OLE date (days since 1899-12-30, local time, as WPD gives dates) as a point in time.
fn ole_date(days: f64) -> Option<SystemTime> {
    if !days.is_finite() || days < 1.0 {
        return None;
    }
    let local = ole_to_systemtime(days)?;
    let mut utc = SYSTEMTIME::default();
    let mut file = FILETIME::default();
    // SAFETY: a plain conversion between stack values.
    unsafe {
        windows::Win32::System::Time::TzSpecificLocalTimeToSystemTime(
            None,
            &raw const local,
            &raw mut utc,
        )
    }
    .ok()?;
    // SAFETY: a plain conversion between stack values.
    unsafe { windows::Win32::System::Time::SystemTimeToFileTime(&raw const utc, &raw mut file) }
        .ok()?;
    let ticks = (u64::from(file.dwHighDateTime) << 32) | u64::from(file.dwLowDateTime);
    // Before 1970 counts as unknown, as it always did.
    arke_core::time::system_time_from_filetime(ticks).filter(|t| *t >= SystemTime::UNIX_EPOCH)
}

/// The calendar date and time an OLE date stands for.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "days and seconds are checked to be positive and in range"
)]
fn ole_to_systemtime(days: f64) -> Option<SYSTEMTIME> {
    let whole = days.floor();
    let seconds = ((days - whole) * 86_400.0).round() as u32;
    // OLE day 0 is 1899-12-30.
    let date = jiff::civil::date(1899, 12, 30)
        .checked_add(jiff::Span::new().try_days(whole as i64).ok()?)
        .ok()?;
    Some(SYSTEMTIME {
        wYear: u16::try_from(date.year()).ok()?,
        wMonth: u16::from(date.month().cast_unsigned()),
        wDay: u16::from(date.day().cast_unsigned()),
        wHour: u16::try_from((seconds / 3600).min(23)).ok()?,
        wMinute: u16::try_from((seconds / 60) % 60).ok()?,
        wSecond: u16::try_from(seconds % 60).ok()?,
        ..SYSTEMTIME::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ole_dates_become_calendar_dates() {
        // 2026-11-23 12:00 local.
        let t = ole_to_systemtime(46_349.5).unwrap();
        assert_eq!(
            (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute),
            (2026, 11, 23, 12, 0)
        );
        let t = ole_to_systemtime(25_569.0).unwrap();
        assert_eq!((t.wYear, t.wMonth, t.wDay), (1970, 1, 1));
        assert!(ole_date(0.0).is_none());
        assert!(ole_date(f64::NAN).is_none());
    }

    #[test]
    fn a_locked_phone_and_a_pulled_cable_say_so() {
        assert!(matches!(
            wpd_error(windows::core::Error::from(E_ACCESSDENIED)),
            RemoteError::Locked
        ));
        assert!(matches!(
            wpd_error(windows::core::Error::from(E_WPD_DEVICE_NOT_OPEN)),
            RemoteError::DeviceGone
        ));
    }

    #[test]
    fn only_an_invalid_object_handle_is_asked_again() {
        assert!(retry_plainer(HRESULT(0x8004_2009_u32.cast_signed())));
        assert!(!retry_plainer(E_ACCESSDENIED));
        assert!(!retry_plainer(E_WPD_DEVICE_NOT_OPEN));
    }

    /// Lists whatever devices this PC has (none on CI); only checks the calls don't fail.
    #[test]
    fn lists_the_devices_on_this_pc() {
        let wpd = Wpd::new();
        let devices = wpd.devices().unwrap();
        for d in &devices {
            assert!(!d.key.is_empty() && !d.name.is_empty());
        }
    }
}
