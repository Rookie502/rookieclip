use std::collections::{HashMap, VecDeque};
#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};

use rookieclip_core::storage::History;
use slint::{Image, SharedPixelBuffer};
#[cfg(windows)]
use windows::core::PCWSTR;
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
#[cfg(windows)]
use windows::Win32::UI::Shell::ExtractIconExW;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, DrawIconEx, DI_NORMAL, HICON};

#[cfg(windows)]
use super::platform;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) enum Key {
    Application(PathBuf),
    Image([u8; 32]),
    Detail([u8; 32]),
    #[cfg(windows)]
    File {
        id: i64,
        created_at: i64,
        detail: bool,
    },
}

impl Key {
    pub fn preview(entry: &rookieclip_core::storage::HistoryEntry, detail: bool) -> Option<Self> {
        #[cfg(windows)]
        if entry.file_count == Some(1) && image_file_name(Path::new(&entry.content.text)) {
            return Some(Self::File {
                id: entry.id,
                created_at: entry.created_at,
                detail,
            });
        }
        entry.image_hash.map(|hash| {
            if detail {
                Self::Detail(hash)
            } else {
                Self::Image(hash)
            }
        })
    }
}

#[cfg(windows)]
fn image_file_name(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["png", "jpg", "jpeg", "bmp", "gif", "webp"]
                .iter()
                .any(|kind| ext.eq_ignore_ascii_case(kind))
        })
}

#[cfg(windows)]
#[derive(Clone, PartialEq)]
pub(super) struct Stamp {
    path: PathBuf,
    size: u64,
    modified: std::time::SystemTime,
}

#[cfg(windows)]
pub(super) struct FileVisual<T> {
    pub image: Option<T>,
    pub summary: String,
    pub unavailable: bool,
    stamp: Option<Stamp>,
    checked: std::time::Instant,
}

#[cfg(windows)]
impl FileVisual<Bitmap> {
    fn fallback(summary: &str, unavailable: bool) -> Self {
        Self {
            image: None,
            summary: summary.into(),
            unavailable,
            stamp: None,
            checked: std::time::Instant::now(),
        }
    }
}

pub(super) struct App {
    pub name: String,
    icon: Option<Bitmap>,
}

pub(super) struct Bitmap {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl Bitmap {
    fn image(self) -> Image {
        Image::from_rgba8(SharedPixelBuffer::clone_from_slice(
            &self.pixels,
            self.width,
            self.height,
        ))
    }
}

pub(super) enum Visual {
    App(App),
    Bitmap(Bitmap),
    #[cfg(windows)]
    File(FileVisual<Bitmap>),
    #[cfg(windows)]
    Unchanged,
    Missing,
}

pub(super) enum Cached {
    App {
        name: String,
        icon: Image,
    },
    Image(Image),
    #[cfg(windows)]
    File(FileVisual<Image>),
    Missing,
}

pub(super) struct Cache {
    values: HashMap<Key, Cached>,
    order: VecDeque<Key>,
}

impl Cache {
    pub fn new() -> Self {
        Self {
            values: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn insert(&mut self, key: Key, visual: Visual) {
        const LIMIT: usize = 160;
        #[cfg(windows)]
        if matches!(visual, Visual::Unchanged) {
            if let Some(Cached::File(file)) = self.values.get_mut(&key) {
                file.checked = std::time::Instant::now();
            }
            return;
        }
        if self.values.contains_key(&key) {
            self.order.retain(|other| other != &key);
        } else if self.order.len() == LIMIT {
            if let Some(old) = self.order.pop_front() {
                self.values.remove(&old);
            }
        }
        self.order.push_back(key.clone());
        let value = match visual {
            Visual::App(app) => Cached::App {
                name: app.name,
                icon: app.icon.map(Bitmap::image).unwrap_or_default(),
            },
            Visual::Bitmap(bitmap) => Cached::Image(bitmap.image()),
            #[cfg(windows)]
            Visual::Unchanged => unreachable!(),
            #[cfg(windows)]
            Visual::File(file) => Cached::File(FileVisual {
                image: file.image.map(Bitmap::image),
                summary: file.summary,
                unavailable: file.unavailable,
                checked: file.checked,
                stamp: file.stamp,
            }),
            Visual::Missing => Cached::Missing,
        };
        self.values.insert(key, value);
    }

    pub fn get(&self, key: &Key) -> Option<&Cached> {
        self.values.get(key)
    }
}

pub(super) fn worker(path: &Path, jobs: Receiver<Key>, results: Sender<(Key, Visual)>) {
    for key in jobs {
        let visual = match &key {
            #[cfg(windows)]
            Key::File { .. } => unreachable!("file previews use a separate queue"),
            Key::Application(path) => Visual::App(application(path)),
            Key::Image(hash) | Key::Detail(hash) => match if matches!(key, Key::Detail(_)) {
                History::thumbnail(path, *hash, 520, 350)
            } else {
                History::thumbnail(path, *hash, 168, 78)
            } {
                Ok(bitmap) => {
                    let (width, height) = bitmap.dimensions();
                    Visual::Bitmap(Bitmap {
                        width,
                        height,
                        pixels: bitmap.into_raw(),
                    })
                }
                Err(_) => Visual::Missing,
            },
        };
        if results.send((key, visual)).is_err() {
            return;
        }
    }
}

#[cfg(windows)]
fn application(path: &Path) -> App {
    let filename: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let name = version_name(&filename).unwrap_or_else(|| {
        path.file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "来源未知".into())
    });
    let mut icon = HICON::default();
    unsafe { ExtractIconExW(PCWSTR(filename.as_ptr()), 0, None, Some(&mut icon), 1) };
    let bitmap = if icon.is_invalid() {
        None
    } else {
        let bitmap = icon_bitmap(icon);
        let _ = unsafe { DestroyIcon(icon) };
        bitmap
    };
    App { name, icon: bitmap }
}

#[cfg(windows)]
fn icon_bitmap(icon: HICON) -> Option<Bitmap> {
    const SIZE: u32 = 24;
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: SIZE as i32,
                biHeight: -(SIZE as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0);
        let result = bitmap.ok().and_then(|bitmap| {
            let old = SelectObject(dc, bitmap.into());
            let data =
                std::slice::from_raw_parts_mut(bits.cast::<u8>(), (SIZE * SIZE * 4) as usize);
            data.fill(0);
            let painted =
                DrawIconEx(dc, 0, 0, icon, SIZE as i32, SIZE as i32, 0, None, DI_NORMAL).is_ok();
            let pixels = painted.then(|| {
                let pixels = data.as_chunks_mut::<4>().0;
                let has_alpha = pixels.iter().any(|pixel| pixel[3] != 0);
                for pixel in pixels {
                    pixel.swap(0, 2);
                    if has_alpha {
                        let alpha = u16::from(pixel[3]);
                        for channel in &mut pixel[..3] {
                            *channel = (u16::from(*channel) * 255)
                                .checked_div(alpha)
                                .unwrap_or_default()
                                .min(255) as u8;
                        }
                    } else if pixel[..3] != [0, 0, 0] {
                        pixel[3] = 255;
                    }
                }
                data.to_vec()
            });
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            pixels.map(|pixels| Bitmap {
                width: SIZE,
                height: SIZE,
                pixels,
            })
        });
        let _ = DeleteDC(dc);
        result
    }
}

#[cfg(windows)]
fn version_name(filename: &[u16]) -> Option<String> {
    let filename = PCWSTR(filename.as_ptr());
    let len = unsafe { GetFileVersionInfoSizeW(filename, None) };
    if len == 0 || len > 4 * 1024 * 1024 {
        return None;
    }
    let mut info = vec![0u32; (len as usize).div_ceil(4)];
    let data = info.as_mut_ptr().cast::<c_void>();
    unsafe { GetFileVersionInfoW(filename, None, len, data) }.ok()?;
    let mut address = std::ptr::null_mut();
    let mut length = 0;
    let translations = unsafe {
        if VerQueryValueW(
            data,
            windows::core::w!("\\VarFileInfo\\Translation"),
            &mut address,
            &mut length,
        )
        .as_bool()
            && !address.is_null()
            && length >= 4
        {
            let bytes = std::slice::from_raw_parts(address.cast::<u8>(), length as usize);
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|pair| {
                    (
                        u16::from_le_bytes([pair[0], pair[1]]),
                        u16::from_le_bytes([pair[2], pair[3]]),
                    )
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        }
    };
    for (language, page) in translations
        .into_iter()
        .chain([(0x0409, 0x04b0), (0x0409, 0x04e4)])
    {
        let key = platform::wide(&format!(
            "\\StringFileInfo\\{language:04x}{page:04x}\\FileDescription"
        ));
        if unsafe { VerQueryValueW(data, PCWSTR(key.as_ptr()), &mut address, &mut length) }
            .as_bool()
            && !address.is_null()
            && (2..=256).contains(&length)
        {
            let units =
                unsafe { std::slice::from_raw_parts(address.cast::<u16>(), length as usize) };
            let name = String::from_utf16_lossy(
                &units[..units
                    .iter()
                    .position(|value| *value == 0)
                    .unwrap_or(units.len())],
            );
            if !name.trim().is_empty() {
                return Some(name);
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn application(path: &Path) -> App {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    const SIZE: usize = 24;
    let name = path.file_stem().map_or_else(
        || "来源未知".into(),
        |name| name.to_string_lossy().into_owned(),
    );
    let icon = CString::new(path.as_os_str().as_bytes())
        .ok()
        .and_then(|path| {
            let mut pixels = vec![0; SIZE * SIZE * 4];
            unsafe { super::macos::rc_desktop_app_icon(path.as_ptr(), pixels.as_mut_ptr(), SIZE) }
                .then_some(Bitmap {
                    width: SIZE as u32,
                    height: SIZE as u32,
                    pixels,
                })
        });
    App { name, icon }
}

#[cfg(windows)]
pub(super) fn file_worker(
    database: &Path,
    jobs: Receiver<(Key, Option<Stamp>)>,
    results: Sender<(Key, Visual)>,
) {
    for (key, previous) in jobs {
        let Key::File {
            id,
            created_at,
            detail,
        } = key
        else {
            continue;
        };
        let visual = match read_preview(database, id, created_at, detail, previous) {
            Ok(visual) => visual,
            Err(rookieclip_core::Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                Visual::File(FileVisual::fallback("文件已移动或缓存已清理", true))
            }
            Err(_) => Visual::File(FileVisual::fallback("无法预览此文件", false)),
        };
        if results.send((key, visual)).is_err() {
            return;
        }
    }
}

#[cfg(windows)]
fn read_preview(
    database: &Path,
    id: i64,
    created_at: i64,
    detail: bool,
    previous: Option<Stamp>,
) -> rookieclip_core::Result<Visual> {
    use rookieclip_core::image_clip::{preview_file, MAX_IMAGE_BYTES};
    use std::io::{Error, Read};
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::{
        GetDriveTypeW, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_REPARSE_POINT,
    };

    let path = History::preview_file_path(database, id, created_at)?;
    if !image_file_name(&path) {
        return Ok(Visual::File(FileVisual::fallback("1 项", false)));
    }
    // Never connect to a UNC server, hydrate a cloud placeholder or follow a junction for a thumbnail.
    const DRIVE_FIXED: u32 = 3;
    let mut ancestors = path.ancestors().collect::<Vec<_>>();
    let root = ancestors
        .pop()
        .ok_or_else(|| Error::other("missing drive"))?;
    let drive: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
    if drive.len() != 4
        || drive[1] != u16::from(b':')
        || unsafe { GetDriveTypeW(PCWSTR(drive.as_ptr())) } != DRIVE_FIXED
    {
        return Ok(Visual::File(FileVisual::fallback("1 项", false)));
    }
    for part in ancestors.into_iter().rev() {
        let attributes = std::fs::symlink_metadata(part)?.file_attributes();
        if attributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_OFFLINE.0) != 0 {
            return Ok(Visual::File(FileVisual::fallback("1 项", false)));
        }
    }
    let meta = std::fs::metadata(&path)?;
    if !meta.is_file() || meta.len() > MAX_IMAGE_BYTES as u64 {
        return Ok(Visual::File(FileVisual::fallback("1 项", false)));
    }
    let stamp = Stamp {
        path,
        size: meta.len(),
        modified: meta.modified()?,
    };
    if previous.as_ref() == Some(&stamp) {
        return Ok(Visual::Unchanged);
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&stamp.path)?
        .take(MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let (width, height) = if detail { (520, 350) } else { (168, 78) };
    let mut file = FileVisual::fallback("无法预览此文件", false);
    if let Ok((format, dimensions, bitmap)) = preview_file(&bytes, width, height) {
        let size = if stamp.size >= 1024 * 1024 {
            format!("{:.1} MiB", stamp.size as f64 / 1_048_576.0)
        } else {
            format!("{} KiB", stamp.size.div_ceil(1024))
        };
        file.summary = format!(
            "{format} · {}×{} · {size}",
            dimensions.width, dimensions.height
        );
        file.image = Some(Bitmap {
            width: bitmap.width(),
            height: bitmap.height(),
            pixels: bitmap.into_raw(),
        });
    }
    file.stamp = Some(stamp);
    Ok(Visual::File(file))
}

#[cfg(windows)]
pub(super) fn request_file(
    key: &Key,
    cached: Option<&Cached>,
    jobs: &std::sync::mpsc::SyncSender<(Key, Option<Stamp>)>,
) -> bool {
    let previous = match cached {
        Some(Cached::File(file)) if file.checked.elapsed().as_secs() < 5 => return false,
        Some(Cached::File(file)) => file.stamp.clone(),
        _ => None,
    };
    jobs.try_send((key.clone(), previous)).is_ok()
}
