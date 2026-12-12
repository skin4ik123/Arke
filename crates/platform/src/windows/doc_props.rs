//! A file's editable details (title, authors, tags, comments, rating) through the Windows
//! property system, as File Explorer's Details pane reads and saves them
//! (`arke_core::doc_props`).
//!
//! The property system loads the property handler registered for the file's type, which may be a
//! third party's and may hang or crash on a damaged file: Arke calls this only in its thumbnail
//! host process (`thumb_host.rs`), as for media details.

use std::path::Path;

use arke_core::doc_props::{
    DocEdit, DocField, DocProps, rating_of_stars, split_list, stars_of_rating,
};
use arke_core::wide;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_Author, PKEY_Comment, PKEY_Keywords, PKEY_Rating, PKEY_Title,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::{
    InitPropVariantFromStringAsVector, PROPVARIANT, PropVariantToStringAlloc,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_DEFAULT, GPS_READWRITE, IPropertyStore, IPropertyStoreCapabilities,
    PSCoerceToCanonicalValue, SHGetPropertyStoreFromParsingName,
};
use windows::core::{Interface as _, PCWSTR};

use crate::windows::fileops::Com;

const fn key_of(field: DocField) -> PROPERTYKEY {
    match field {
        DocField::Title => PKEY_Title,
        DocField::Authors => PKEY_Author,
        DocField::Tags => PKEY_Keywords,
        DocField::Comments => PKEY_Comment,
        DocField::Rating => PKEY_Rating,
    }
}

/// The store of `path` for reading, or (`write`) for writing.
fn store(path: &Path, write: bool) -> Option<IPropertyStore> {
    let w = wide(path.as_os_str());
    let flags = if write { GPS_READWRITE } else { GPS_DEFAULT };
    // SAFETY: COM is initialized on this thread; w is NUL-terminated and outlives the call.
    unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(w.as_ptr()), None, flags) }.ok()
}

/// A value as text: a list's items joined with `; ` (what the property system makes of it).
fn text_of(value: &PROPVARIANT) -> Option<String> {
    // SAFETY: a valid PROPVARIANT; the string it returns is ours to free.
    let text = unsafe { PropVariantToStringAlloc(value) }.ok()?;
    // SAFETY: a NUL-terminated string the call above allocated.
    let out = unsafe { text.to_string() }.ok();
    // SAFETY: allocated with CoTaskMemAlloc by the property system.
    unsafe { CoTaskMemFree(Some(text.0.cast())) };
    out.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// The editable details of the file at `path`; `None` when its type has no property handler
/// (nothing to read, nothing to write).
pub fn doc_props(path: &Path) -> Option<DocProps> {
    let _com = Com::init().ok()?;
    let read = store(path, false)?;
    let value = |field: DocField| {
        let key = key_of(field);
        // SAFETY: a COM call on the store made above; key outlives it.
        unsafe { read.GetValue(&raw const key) }.ok()
    };
    let list = |field: DocField| {
        value(field)
            .and_then(|v| text_of(&v))
            .map_or_else(Vec::new, |t| split_list(&t))
    };
    let mut props = DocProps::default();
    props.title = value(DocField::Title).and_then(|v| text_of(&v));
    props.authors = list(DocField::Authors);
    props.tags = list(DocField::Tags);
    props.comments = value(DocField::Comments).and_then(|v| text_of(&v));
    props.rating = value(DocField::Rating)
        .and_then(|v| u32::try_from(&v).ok())
        .and_then(stars_of_rating);
    drop(read);
    // What the handler can write: a store for writing opens only where it writes at all, and
    // its capabilities name the fields (without them every field is taken to be writable).
    if let Some(write) = store(path, true) {
        let capabilities = write.cast::<IPropertyStoreCapabilities>().ok();
        for field in DocField::ALL {
            let key = key_of(field);
            let writable = capabilities.as_ref().is_none_or(|c| {
                // S_OK writable, S_FALSE not: both are success codes, which the wrapper turns
                // into Ok alike, so the vtable is called for the code itself.
                // SAFETY: a COM call on a live interface of ours; key outlives it.
                let code = unsafe { (c.vtable().IsPropertyWritable)(c.as_raw(), &raw const key) };
                code == windows::Win32::Foundation::S_OK
            });
            if writable {
                props.allow(field);
            }
        }
    }
    (!props.is_empty()).then_some(props)
}

/// Writes `edit` into the file at `path` and saves it, as the Details pane's Save does.
pub fn set_doc_prop(path: &Path, edit: &DocEdit) -> Result<(), String> {
    let _com = Com::init().map_err(|e| e.to_string())?;
    let write =
        store(path, true).ok_or_else(|| "this file's details can't be changed".to_owned())?;
    let key = key_of(edit.field);
    let clear = edit.value.trim().is_empty()
        || (edit.field.is_list() && split_list(&edit.value).is_empty());
    let mut value = match edit.field {
        _ if clear && edit.field != DocField::Rating => PROPVARIANT::default(),
        DocField::Rating => {
            let stars = edit.value.trim().parse::<u8>().unwrap_or(0).min(5);
            PROPVARIANT::from(rating_of_stars(stars))
        }
        field if field.is_list() => {
            let text = split_list(&edit.value).join(";");
            let w = wide(std::ffi::OsStr::new(&text));
            // SAFETY: w is NUL-terminated and outlives the call.
            unsafe { InitPropVariantFromStringAsVector(PCWSTR(w.as_ptr())) }
                .map_err(|e| e.message())?
        }
        _ => PROPVARIANT::from(edit.value.trim()),
    };
    // The handler wants each property in its own type (a title as LPWSTR, not BSTR, say); an
    // empty value clears the field as it is.
    if !clear || edit.field == DocField::Rating {
        // SAFETY: key and value are valid; the value is changed in place.
        unsafe { PSCoerceToCanonicalValue(&raw const key, &raw mut value) }
            .map_err(|e| e.message())?;
    }
    // SAFETY: a COM call on the store opened for writing; key and value outlive it.
    unsafe { write.SetValue(&raw const key, &raw const value) }.map_err(|e| e.message())?;
    // SAFETY: as above.
    unsafe { write.Commit() }.map_err(|e| e.message())
}
