use std::io;
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GlobalFree, CLIPBRD_E_CANT_OPEN, DV_E_CLIPFORMAT, DV_E_FORMATETC, DV_E_TYMED, HANDLE, HGLOBAL,
    HWND,
};
use windows::Win32::System::Com::{
    IDataObject, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows::Win32::System::Ole::{
    OleGetClipboard, OleInitialize, OleUninitialize, ReleaseStgMedium, CF_DIB, CF_DIBV5, CF_HDROP,
    CF_UNICODETEXT,
};
use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

use crate::image_clip::ClipboardImage;
use crate::model::ClipboardContent;
use crate::{Error, Result};

use super::{hdrop, html, message_window};

const RETRY_BUDGET: Duration = Duration::from_millis(1500);
const MARKER_SIZE: usize = 72;
const SOURCE_FORMAT: PCWSTR = w!("RookieClip.Source");
const DROP_EFFECT_FORMAT: PCWSTR = w!("Preferred DropEffect");
const SHELL_FILE_FORMATS: [PCWSTR; 4] = [
    w!("Shell IDList Array"),
    w!("FileGroupDescriptorW"),
    w!("FileGroupDescriptor"),
    w!("FileContents"),
];

/// An OLE apartment, initialized and released on the reader thread.
pub(super) struct Ole;

impl Ole {
    pub(super) fn initialize() -> Result<Self> {
        unsafe { OleInitialize(None)? };
        Ok(Self)
    }
}

impl Drop for Ole {
    fn drop(&mut self) {
        unsafe { OleUninitialize() };
    }
}

pub(super) struct Formats {
    html: u16,
    png: u16,
    source: u16,
    drop_effect: u16,
}

impl Formats {
    pub(super) fn register() -> Result<Self> {
        let html = unsafe { RegisterClipboardFormatW(w!("HTML Format")) };
        if html == 0 {
            return Err(windows::core::Error::from_thread().into());
        }
        let source = unsafe { RegisterClipboardFormatW(SOURCE_FORMAT) };
        if source == 0 {
            return Err(windows::core::Error::from_thread().into());
        }
        let png = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        if png == 0 {
            return Err(windows::core::Error::from_thread().into());
        }
        let drop_effect = unsafe { RegisterClipboardFormatW(DROP_EFFECT_FORMAT) };
        if drop_effect == 0 {
            return Err(windows::core::Error::from_thread().into());
        }
        Ok(Self {
            html: html as u16,
            png: png as u16,
            source: source as u16,
            drop_effect: drop_effect as u16,
        })
    }
}

pub(super) fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Called with the clipboard open before an automatic write. Checking formats
/// does not ask Explorer to render its file data.
pub(super) fn permits_remote_write(source: &[u8; 32]) -> bool {
    may_replace(
        |format| unsafe { IsClipboardFormatAvailable(format).is_ok() },
        |name| unsafe { RegisterClipboardFormatW(name) },
        || {
            let format = unsafe { RegisterClipboardFormatW(SOURCE_FORMAT) };
            format != 0
                && unsafe { IsClipboardFormatAvailable(format).is_ok() }
                && clipboard_value::<MARKER_SIZE>(format)
                    .is_some_and(|marker| marker[..source.len()] == source[..])
        },
    )
}

fn may_replace(
    available: impl Fn(u32) -> bool,
    register: impl Fn(PCWSTR) -> u32,
    owned_by_rookieclip: impl FnOnce() -> bool,
) -> bool {
    // Explorer and other shell providers can advertise files through
    // delayed rendering or virtual formats, especially for network drives.
    // Keep the user's file references until they copy something else.
    let has_files = available(u32::from(CF_HDROP.0))
        || SHELL_FILE_FORMATS.iter().any(|name| {
            let format = register(*name);
            format != 0 && available(format)
        });
    !has_files || owned_by_rookieclip()
}

fn clipboard_value<const N: usize>(format: u32) -> Option<[u8; N]> {
    unsafe {
        let handle = HGLOBAL(GetClipboardData(format).ok()?.0);
        if GlobalSize(handle) < N {
            return None;
        }
        let ptr = GlobalLock(handle).cast::<[u8; N]>();
        if ptr.is_null() {
            return None;
        }
        let value = *ptr;
        let _ = GlobalUnlock(handle);
        Some(value)
    }
}

pub(super) fn read(formats: &Formats, source: &[u8; 32]) -> Result<Option<ClipboardContent>> {
    retry(|| read_once(formats, source), clipboard_locked)
}

fn clipboard_locked(error: &Error) -> bool {
    matches!(error, Error::Windows(err) if err.code() == CLIPBRD_E_CANT_OPEN)
}

fn read_once(formats: &Formats, source: &[u8; 32]) -> Result<Option<ClipboardContent>> {
    // Request every representation from the same OLE data object.
    let clipboard = unsafe { OleGetClipboard()? };
    // Explorer advertises a cut via Preferred DropEffect. Leave its file-list
    // format unrendered when it requests a move.
    if unsafe { IsClipboardFormatAvailable(u32::from(formats.drop_effect)) }.is_ok() {
        let effect = read_format(&clipboard, formats.drop_effect, |data| {
            let bytes = data.get(..4).and_then(|bytes| bytes.try_into().ok());
            Some(bytes.map(u32::from_le_bytes))
        })?;
        if !effect.flatten().is_some_and(hdrop::offers_copy) {
            return Ok(None);
        }
    }
    let files = read_format(&clipboard, CF_HDROP.0, |data| Some(hdrop::decode(data)))?;
    let content = if let Some(files) = files {
        let Some(files) = files else { return Ok(None) };
        ClipboardContent::file_drop(files)
    } else if let Some(image) = read_image(&clipboard, formats.png)? {
        ClipboardContent::picture(image)
    } else {
        let Some(content) = read_text(&clipboard, formats.html)? else {
            return Ok(None);
        };
        content
    };
    let own_marker = read_format(&clipboard, formats.source, |data| {
        let marker = data.get(..MARKER_SIZE)?;
        (marker[..32] == source[..] && marker[32..64] == content.hash()).then_some(())
    })?;
    if own_marker.is_some() {
        tracing::info!("ignored RookieClip clipboard writeback");
        return Ok(None);
    }
    Ok(Some(content))
}

fn read_image(clipboard: &IDataObject, png: u16) -> Result<Option<ClipboardImage>> {
    for format in [png, CF_DIBV5.0, CF_DIB.0] {
        let decoded = read_format(clipboard, format, |data| {
            Some(if format == png {
                ClipboardImage::from_clipboard_png(data)
            } else {
                ClipboardImage::from_dib(data)
            })
        });
        match decoded {
            Ok(None) => {}
            Ok(Some(Ok(image))) => return Ok(Some(image)),
            Err(err) if clipboard_locked(&err) => return Err(err),
            Ok(Some(Err(err))) | Err(err) => {
                tracing::debug!(error = %err, format, "skipped clipboard image format")
            }
        }
    }
    Ok(None)
}

fn read_text(clipboard: &IDataObject, format: u16) -> Result<Option<ClipboardContent>> {
    let text = read_format(clipboard, CF_UNICODETEXT.0, decode_text)?;
    let html = read_format(clipboard, format, |data| {
        html::extract(data).map(str::to_owned)
    })?;
    if text.is_none() && html.is_none() {
        return Ok(None);
    }
    Ok(Some(ClipboardContent {
        text: text.unwrap_or_default(),
        html,
        image: None,
        files: None,
    }))
}

fn decode_text(data: &[u8]) -> Option<String> {
    let mut units = data
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes);
    let mut terminated = false;
    let text = char::decode_utf16(units.by_ref().take_while(|&unit| {
        terminated = unit == 0;
        !terminated
    }))
    .map(|scalar| scalar.unwrap_or(char::REPLACEMENT_CHARACTER))
    .collect();
    terminated.then_some(text)
}

struct Medium(STGMEDIUM);

impl Drop for Medium {
    fn drop(&mut self) {
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

fn read_format<T>(
    clipboard: &IDataObject,
    format: u16,
    decode: impl FnOnce(&[u8]) -> Option<T>,
) -> Result<Option<T>> {
    let request = FORMATETC {
        cfFormat: format,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..FORMATETC::default()
    };
    unsafe {
        let medium = match clipboard.GetData(&request) {
            Ok(data) => Medium(data),
            Err(err) if matches!(err.code(), DV_E_FORMATETC | DV_E_CLIPFORMAT | DV_E_TYMED) => {
                return Ok(None)
            }
            Err(err) => return Err(err.into()),
        };
        if medium.0.tymed != request.tymed {
            return Ok(None);
        }
        let handle = medium.0.u.hGlobal;
        let len = GlobalSize(handle);
        if !(1..=isize::MAX as usize).contains(&len) {
            return Ok(None);
        }
        let ptr = GlobalLock(handle).cast::<u8>();
        if ptr.is_null() {
            return Err(windows::core::Error::from_thread().into());
        }
        let result = decode(std::slice::from_raw_parts(ptr, len));
        let _ = GlobalUnlock(handle);
        Ok(result)
    }
}

pub(super) fn write(
    content: &ClipboardContent,
    source: &[u8; 32],
    write_sequence: u64,
    permitted: impl FnOnce() -> bool,
) -> Result<Option<u32>> {
    let formats = Formats::register()?;
    let mut marker = [0; MARKER_SIZE];
    marker[..32].copy_from_slice(source);
    marker[32..64].copy_from_slice(&content.hash());
    marker[64..].copy_from_slice(&write_sequence.to_le_bytes());
    let mut data = vec![(formats.source, GlobalData::new(&marker)?)];
    if let Some(files) = &content.files {
        data.push((CF_HDROP.0, GlobalData::new(&hdrop::encode(files))?));
        data.push((
            formats.drop_effect,
            GlobalData::new(&hdrop::COPY.to_le_bytes())?,
        ));
    } else if let Some(image) = &content.image {
        let (v5, dib) = image.windows_bitmaps()?;
        data.push((formats.png, GlobalData::new(image.png())?));
        data.push((CF_DIBV5.0, GlobalData::new(&v5)?));
        data.push((CF_DIB.0, GlobalData::new(&dib)?));
    } else {
        let text: Vec<u8> = content
            .text
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        if let Some(fragment) = &content.html {
            data.push((
                formats.html,
                GlobalData::new(html::encode(fragment).as_bytes())?,
            ));
        }
        data.push((CF_UNICODETEXT.0, GlobalData::new(&text)?));
    }

    let window = WriteWindow(message_window()?);
    let open = retry(|| Open::new(window.0), |_| true)?;
    if !permitted() {
        return Ok(None);
    }
    unsafe {
        EmptyClipboard()?;
        for (format, memory) in data {
            if let Err(err) = memory.publish(format) {
                // The clipboard stays locked until all formats are published or cleared.
                let _ = EmptyClipboard();
                return Err(err);
            }
        }
    }
    // Windows can synthesize formats and bump the sequence on close. While
    // our window is still alive, verify the final version belongs to it.
    open.close()?;
    let version = sequence();
    if unsafe { GetClipboardOwner() }.ok() != Some(window.0) || sequence() != version {
        return Err(io::Error::other("clipboard changed before writeback finished").into());
    }
    Ok(Some(version))
}

struct WriteWindow(HWND);

impl Drop for WriteWindow {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

struct Open(bool);

impl Open {
    fn new(window: HWND) -> Result<Self> {
        unsafe { OpenClipboard(Some(window))? };
        Ok(Self(true))
    }

    fn close(mut self) -> windows::core::Result<()> {
        unsafe { CloseClipboard()? };
        self.0 = false;
        Ok(())
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        if self.0 {
            let _ = unsafe { CloseClipboard() };
        }
    }
}

struct GlobalData(HGLOBAL);

impl GlobalData {
    fn new(bytes: &[u8]) -> Result<Self> {
        if bytes.is_empty() {
            return Err(io::Error::other("clipboard format has no bytes").into());
        }
        unsafe {
            let memory = Self(GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len())?);
            let ptr = GlobalLock(memory.0).cast::<u8>();
            if ptr.is_null() {
                return Err(windows::core::Error::from_thread().into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            let _ = GlobalUnlock(memory.0);
            Ok(memory)
        }
    }

    fn publish(mut self, format: u16) -> Result<()> {
        unsafe { SetClipboardData(u32::from(format), Some(HANDLE(self.0 .0)))? };
        // Windows now owns the allocation.
        self.0 = HGLOBAL::default();
        Ok(())
    }
}

impl Drop for GlobalData {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { GlobalFree(Some(self.0)) };
        }
    }
}

fn retry<T>(
    mut action: impl FnMut() -> Result<T>,
    retryable: impl Fn(&Error) -> bool,
) -> Result<T> {
    let deadline = Instant::now() + RETRY_BUDGET;
    let mut delay = Duration::from_millis(10);
    loop {
        let result = action();
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !matches!(&result, Err(error) if retryable(error)) || remaining.is_zero() {
            return result;
        }
        thread::sleep(delay.min(remaining));
        delay = (delay * 2).min(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use windows::Win32::System::StationsAndDesktops::{
        GetProcessWindowStation, GetUserObjectInformationW, UOI_NAME,
    };

    #[test]
    fn protects_every_shell_file_representation() {
        let register = |name: PCWSTR| {
            let names = [
                "Shell IDList Array",
                "FileGroupDescriptorW",
                "FileGroupDescriptor",
                "FileContents",
            ];
            let name = unsafe { name.to_string() }.unwrap();
            names
                .iter()
                .position(|item| *item == name)
                .map_or(0, |i| 0xC000 + i as u32)
        };
        for format in [u32::from(CF_HDROP.0), 0xC000, 0xC001, 0xC002, 0xC003] {
            assert!(!may_replace(
                |available| available == format,
                register,
                || false
            ));
            assert!(may_replace(
                |available| available == format,
                register,
                || true
            ));
        }
        assert!(may_replace(
            |available| available == u32::from(CF_UNICODETEXT.0),
            register,
            || false
        ));
    }

    #[test]
    #[ignore = "writes to a private Windows window station's clipboard"]
    fn background_sync_preserves_native_and_virtual_file_copies() -> Result<()> {
        let mut name = [0u16; 128];
        unsafe {
            GetUserObjectInformationW(
                HANDLE(GetProcessWindowStation()?.0),
                UOI_NAME,
                Some(name.as_mut_ptr().cast()),
                std::mem::size_of_val(&name) as u32,
                None,
            )?;
        }
        assert!(
            String::from_utf16_lossy(&name).starts_with("RookieClipClipboardTest-")
                || (std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
                    && std::env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted"))
        );

        let owner = WriteWindow(message_window()?);
        let paths = vec![
            PathBuf::from(r"Z:\backup.iso"),
            PathBuf::from(r"\\fileserver\shared\large.zip"),
        ];
        let local = crate::file_drop::FileDrop::new(paths).unwrap();
        let remote = ClipboardContent::plain("同步文本".into());
        let control = super::super::CaptureControl::default();
        let epoch = control.running_epoch().unwrap();
        let source = [0x43; 32];
        let formats = [
            (CF_HDROP.0, hdrop::encode(&local)),
            (
                unsafe { RegisterClipboardFormatW(w!("FileGroupDescriptorW")) } as u16,
                vec![1],
            ),
        ];
        for (format, bytes) in formats {
            assert_ne!(format, 0);
            let open = Open::new(owner.0)?;
            unsafe { EmptyClipboard()? };
            GlobalData::new(&bytes)?.publish(format)?;
            open.close()?;
            let original = sequence();
            assert!(!super::super::apply_remote(
                &remote, &source, 1, &control, epoch, original
            )?);
            assert_eq!(sequence(), original);
            assert!(unsafe { IsClipboardFormatAvailable(u32::from(format)) }.is_ok());
        }
        let app_owned = ClipboardContent::file_drop(local);
        let version = write(&app_owned, &source, 2, || true)?.unwrap();
        assert!(super::super::apply_remote(
            &remote, &source, 3, &control, epoch, version
        )?);
        // During a supervised switch only the resident's bridge is reading.
        let directory =
            std::env::temp_dir().join(format!("rookieclip-switch-{}", std::process::id()));
        std::fs::create_dir(&directory)?;
        let db = directory.join("history.sqlite3");
        let history = crate::storage::History::open(&db)?;
        let _ = history.local_source()?;
        drop(history);
        let bridge = super::super::UpdateCapture::start(db.clone(), sequence())?;
        for (index, text) in ["first during switch", "second during switch"]
            .iter()
            .enumerate()
        {
            let native = ClipboardContent::plain((*text).into());
            write(&native, &source, 4 + index as u64, || true)?;
            let deadline = Instant::now() + Duration::from_secs(5);
            while !crate::storage::History::recent_text(&db, 5)?
                .iter()
                .any(|item| item == text)
            {
                assert!(
                    Instant::now() < deadline,
                    "missed a clipboard change during the switch"
                );
                thread::sleep(Duration::from_millis(50));
            }
        }
        drop(bridge);
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }
}
