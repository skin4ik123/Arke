//! HEIC and HEIF pictures, the ones iPhones and many Android phones take, decoded by libheif with
//! libde265, both built in (`crates/core/build.rs`, `third_party/libheif/PROSTOR.md`). Windows
//! draws them only with the Store's HEIF extension and its paid HEVC one, which most PCs lack.
//!
//! The app calls this in its thumbnail host (`thumb_host.rs`), a process of its own: a decoder
//! that crashes on a damaged file ends that host, not Prostor. Windows' provider is still asked
//! when this can't decode a file (an AVIF one: no AV1 decoder is built in).

use std::ffi::{CStr, c_char, c_int, c_void};

use crate::thumbs::Thumbnail;

/// The largest file decoded: a phone's photo takes a few megabytes, a burst or a panorama tens.
pub const MAX_BYTES: u64 = 256 << 20;

/// `heif_colorspace_RGB`.
const COLORSPACE_RGB: c_int = 1;
/// `heif_chroma_interleaved_RGBA`: four bytes a pixel, straight alpha.
const CHROMA_INTERLEAVED_RGBA: c_int = 11;
/// `heif_channel_interleaved`: the one plane of an interleaved picture.
const CHANNEL_INTERLEAVED: c_int = 10;

/// libheif's `heif_error`, returned by value: `code` 0 is no error; `message` is libheif's own
/// static English text.
#[repr(C)]
struct HeifError {
    code: c_int,
    subcode: c_int,
    message: *const c_char,
}

/// `heif_context` (opaque).
#[repr(C)]
struct RawContext {
    _opaque: [u8; 0],
}

/// `heif_image_handle` (opaque).
#[repr(C)]
struct RawHandle {
    _opaque: [u8; 0],
}

/// `heif_image` (opaque).
#[repr(C)]
struct RawImage {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    fn heif_context_alloc() -> *mut RawContext;
    fn heif_context_free(context: *mut RawContext);
    fn heif_context_read_from_memory_without_copy(
        context: *mut RawContext,
        memory: *const c_void,
        size: usize,
        options: *const c_void,
    ) -> HeifError;
    fn heif_context_get_primary_image_handle(
        context: *mut RawContext,
        handle: *mut *mut RawHandle,
    ) -> HeifError;
    fn heif_image_handle_release(handle: *const RawHandle);
    fn heif_image_handle_get_width(handle: *const RawHandle) -> c_int;
    fn heif_image_handle_get_height(handle: *const RawHandle) -> c_int;
    fn heif_image_handle_get_number_of_thumbnails(handle: *const RawHandle) -> c_int;
    fn heif_image_handle_get_list_of_thumbnail_IDs(
        handle: *const RawHandle,
        ids: *mut u32,
        count: c_int,
    ) -> c_int;
    fn heif_image_handle_get_thumbnail(
        handle: *const RawHandle,
        id: u32,
        thumbnail: *mut *mut RawHandle,
    ) -> HeifError;
    fn heif_decode_image(
        handle: *const RawHandle,
        image: *mut *mut RawImage,
        colorspace: c_int,
        chroma: c_int,
        options: *const c_void,
    ) -> HeifError;
    fn heif_image_get_width(image: *const RawImage, channel: c_int) -> c_int;
    fn heif_image_get_height(image: *const RawImage, channel: c_int) -> c_int;
    fn heif_image_get_plane_readonly2(
        image: *const RawImage,
        channel: c_int,
        stride: *mut usize,
    ) -> *const u8;
    fn heif_image_release(image: *const RawImage);
}

/// Whether `bytes` begin as a HEIF file: an `ftyp` box naming a HEIC or HEIF brand. AVIF's own
/// brands aren't: no AV1 decoder is built in, Windows' is asked for those.
pub fn is_heif(bytes: &[u8]) -> bool {
    bytes.get(4..8) == Some(b"ftyp".as_slice())
        && matches!(
            bytes.get(8..12),
            Some(b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" | b"mif1" | b"msf1")
        )
}

/// The picture of the HEIC or HEIF file `bytes`, fitted in `max_side` × `max_side` and turned
/// as the file says (libheif applies its rotation and mirror): the file's own thumbnail when it
/// is as large as that (a phone puts a small one in, for lists), else the whole picture, decoded
/// and shrunk. Also its full size, width and height.
pub fn decode(bytes: &[u8], max_side: u32) -> Result<(Thumbnail, (u32, u32)), String> {
    let context = Context::read(bytes)?;
    let primary = context.primary()?;
    let full = primary.size();
    let picture = match primary.thumbnail_for(max_side) {
        Some(thumbnail) => thumbnail.decode()?,
        None => primary.decode()?,
    };
    Ok((crate::thumbs::shrink(picture, max_side), full))
}

/// libheif's text for `error`, or nothing when it is no error.
fn check(error: &HeifError) -> Result<(), String> {
    if error.code == 0 {
        return Ok(());
    }
    let text = if error.message.is_null() {
        String::new()
    } else {
        // SAFETY: a non-null `message` is a NUL-terminated static string of libheif's.
        unsafe { CStr::from_ptr(error.message) }
            .to_string_lossy()
            .into_owned()
    };
    Err(format!(
        "libheif: {text} ({}.{})",
        error.code, error.subcode
    ))
}

/// A file read into libheif; the bytes are borrowed, not copied, so they outlive it.
struct Context<'bytes> {
    raw: *mut RawContext,
    _bytes: std::marker::PhantomData<&'bytes [u8]>,
}

impl<'bytes> Context<'bytes> {
    fn read(bytes: &'bytes [u8]) -> Result<Self, String> {
        // SAFETY: no arguments; a null result is checked below.
        let raw = unsafe { heif_context_alloc() };
        if raw.is_null() {
            return Err("libheif: no memory for a context".to_owned());
        }
        let context = Self {
            raw,
            _bytes: std::marker::PhantomData,
        };
        // SAFETY: a live context; `bytes` outlives it (the lifetime above); default options.
        let error = unsafe {
            heif_context_read_from_memory_without_copy(
                context.raw,
                bytes.as_ptr().cast(),
                bytes.len(),
                std::ptr::null(),
            )
        };
        check(&error)?;
        Ok(context)
    }

    /// The file's main picture.
    fn primary(&self) -> Result<Handle<'_>, String> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: a live context and a place for the handle.
        let error = unsafe { heif_context_get_primary_image_handle(self.raw, &raw mut raw) };
        check(&error)?;
        Handle::new(raw)
    }
}

impl Drop for Context<'_> {
    fn drop(&mut self) {
        // SAFETY: allocated by heif_context_alloc and freed only here.
        unsafe { heif_context_free(self.raw) };
    }
}

/// One of the file's pictures (the main one, or a thumbnail of it); it keeps libheif's context
/// alive inside libheif, but reads the borrowed bytes, so it doesn't outlive `Context`.
struct Handle<'context> {
    raw: *mut RawHandle,
    _context: std::marker::PhantomData<&'context ()>,
}

impl Handle<'_> {
    fn new(raw: *mut RawHandle) -> Result<Self, String> {
        if raw.is_null() {
            return Err("libheif: no picture".to_owned());
        }
        Ok(Self {
            raw,
            _context: std::marker::PhantomData,
        })
    }

    /// Width and height as the file states them, turned.
    fn size(&self) -> (u32, u32) {
        // SAFETY: a live handle.
        let width = unsafe { heif_image_handle_get_width(self.raw) };
        // SAFETY: a live handle.
        let height = unsafe { heif_image_handle_get_height(self.raw) };
        (
            u32::try_from(width).unwrap_or(0),
            u32::try_from(height).unwrap_or(0),
        )
    }

    /// The smallest of the picture's own thumbnails whose longer side reaches `max_side`.
    fn thumbnail_for(&self, max_side: u32) -> Option<Self> {
        // SAFETY: a live handle.
        let count = unsafe { heif_image_handle_get_number_of_thumbnails(self.raw) };
        let count = usize::try_from(count).ok().filter(|&n| n > 0)?.min(16);
        let mut ids = vec![0u32; count];
        // SAFETY: a live handle and room for `count` ids.
        let listed = unsafe {
            heif_image_handle_get_list_of_thumbnail_IDs(
                self.raw,
                ids.as_mut_ptr(),
                c_int::try_from(count).ok()?,
            )
        };
        ids.truncate(usize::try_from(listed).unwrap_or(0));
        ids.into_iter()
            .filter_map(|id| {
                let mut raw = std::ptr::null_mut();
                // SAFETY: a live handle, an id it listed, a place for the thumbnail's handle.
                let error = unsafe { heif_image_handle_get_thumbnail(self.raw, id, &raw mut raw) };
                check(&error).ok()?;
                Self::new(raw).ok()
            })
            .filter(|thumbnail| {
                let (width, height) = thumbnail.size();
                width.max(height) >= max_side
            })
            .min_by_key(|thumbnail| {
                let (width, height) = thumbnail.size();
                width.max(height)
            })
    }

    /// The picture decoded into RGBA.
    fn decode(&self) -> Result<Thumbnail, String> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: a live handle, a place for the picture; default decoding options.
        let error = unsafe {
            heif_decode_image(
                self.raw,
                &raw mut raw,
                COLORSPACE_RGB,
                CHROMA_INTERLEAVED_RGBA,
                std::ptr::null(),
            )
        };
        check(&error)?;
        if raw.is_null() {
            return Err("libheif: no picture decoded".to_owned());
        }
        let image = Image(raw);
        image.rgba()
    }
}

impl Drop for Handle<'_> {
    fn drop(&mut self) {
        // SAFETY: a handle libheif gave, released only here.
        unsafe { heif_image_handle_release(self.raw) };
    }
}

/// A decoded picture, libheif's memory.
struct Image(*mut RawImage);

impl Image {
    /// Its pixels copied out, row by row: libheif may pad its rows.
    fn rgba(&self) -> Result<Thumbnail, String> {
        // SAFETY: a live picture.
        let width = unsafe { heif_image_get_width(self.0, CHANNEL_INTERLEAVED) };
        // SAFETY: a live picture.
        let height = unsafe { heif_image_get_height(self.0, CHANNEL_INTERLEAVED) };
        let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
            return Err("libheif: a picture without a size".to_owned());
        };
        if width == 0 || height == 0 {
            return Err("libheif: an empty picture".to_owned());
        }
        let mut stride = 0usize;
        // SAFETY: a live picture, a place for the row length.
        let plane =
            unsafe { heif_image_get_plane_readonly2(self.0, CHANNEL_INTERLEAVED, &raw mut stride) };
        let row = width as usize * 4;
        if plane.is_null() || stride < row {
            return Err("libheif: no RGBA plane".to_owned());
        }
        let rows = height as usize;
        // SAFETY: libheif's plane holds `height` rows of `stride` bytes, the last one at least
        // `row` long; it lives as long as the picture, which outlives this borrow.
        let pixels = unsafe { std::slice::from_raw_parts(plane, stride * (rows - 1) + row) };
        let mut rgba = Vec::with_capacity(row * rows);
        for line in pixels.chunks(stride) {
            rgba.extend_from_slice(&line[..row]);
        }
        Ok(Thumbnail {
            width,
            height,
            rgba,
        })
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        // SAFETY: a picture libheif decoded, released only here.
        unsafe { heif_image_release(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// libheif's own test picture: 451 × 461, a rainbow, HEVC-coded.
    const RAINBOW: &[u8] = include_bytes!("../tests/data/rainbow-451x461.heic");

    #[test]
    fn a_heic_picture_is_decoded_whole_and_fitted() {
        assert!(is_heif(RAINBOW));
        let (picture, full) = decode(RAINBOW, 1024).unwrap();
        assert_eq!(full, (451, 461));
        assert_eq!((picture.width, picture.height), (451, 461));
        assert_eq!(picture.rgba.len(), 451 * 461 * 4);
        // Not a blank: a rainbow has red and blue in it.
        let px = |x: usize, y: usize| {
            let at = (y * 451 + x) * 4;
            [picture.rgba[at], picture.rgba[at + 1], picture.rgba[at + 2]]
        };
        let distinct: std::collections::HashSet<[u8; 3]> =
            (0..451).step_by(40).map(|x| px(x, 230)).collect();
        assert!(distinct.len() > 3, "{distinct:?}");
        let (small, _) = decode(RAINBOW, 96).unwrap();
        assert!(small.width.max(small.height) <= 96);
    }

    #[test]
    fn what_is_not_heif_is_refused_without_a_crash() {
        assert!(!is_heif(b"\x89PNG\r\n\x1a\n...."));
        assert!(!is_heif(b"\0\0\0\x1cftypavif"));
        assert!(decode(b"\0\0\0\x18ftypheic\0\0\0\0mif1heic", 96).is_err());
        // A file cut short: what of it is there, or an error; never a crash.
        if let Ok((half, _)) = decode(&RAINBOW[..RAINBOW.len() / 2], 96) {
            assert!(half.width > 0 && half.height > 0);
        }
        assert!(decode(b"", 96).is_err());
    }
}
