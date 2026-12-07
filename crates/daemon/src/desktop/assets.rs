use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};

use rookieclip_core::storage::History;
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::UI::Shell::ExtractIconExW;
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

use super::win;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) enum Key {
    Application(PathBuf),
    Image([u8; 32]),
    Detail([u8; 32]),
}

pub(super) struct App {
    pub name: String,
    // A private ExtractIconEx handle. It is valid across threads and is released once.
    icon: isize,
}

impl App {
    pub fn icon(&self) -> HICON {
        HICON(self.icon as *mut _)
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if self.icon != 0 {
            let _ = unsafe { DestroyIcon(self.icon()) };
        }
    }
}

pub(super) struct Bitmap {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

pub(super) enum Visual {
    App(App),
    Bitmap(Bitmap),
    Missing,
}

pub(super) struct Cache {
    values: HashMap<Key, Visual>,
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
        if self.order.len() == LIMIT {
            if let Some(old) = self.order.pop_front() {
                self.values.remove(&old);
            }
        }
        self.order.push_back(key.clone());
        self.values.insert(key, visual);
    }

    pub fn get(&self, key: &Key) -> Option<&Visual> {
        self.values.get(key)
    }
}

pub(super) fn worker(path: &Path, jobs: Receiver<Key>, results: Sender<(Key, Visual)>) {
    for key in jobs {
        let visual = match &key {
            Key::Application(path) => Visual::App(application(path)),
            Key::Image(hash) | Key::Detail(hash) => match if matches!(key, Key::Detail(_)) {
                History::thumbnail(path, *hash, 520, 350)
            } else {
                History::thumbnail(path, *hash, 168, 78)
            } {
                Ok(bitmap) => {
                    let (width, height) = bitmap.dimensions();
                    let mut pixels = bitmap.into_raw();
                    for pixel in pixels.as_chunks_mut::<4>().0 {
                        let alpha = u16::from(pixel[3]);
                        for channel in &mut pixel[..3] {
                            *channel =
                                ((u16::from(*channel) * alpha + 246 * (255 - alpha)) / 255) as u8;
                        }
                        pixel.swap(0, 2);
                    }
                    Visual::Bitmap(Bitmap {
                        width: width as i32,
                        height: height as i32,
                        pixels,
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

fn application(path: &Path) -> App {
    let filename: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let name = version_name(&filename).unwrap_or_else(|| {
        path.file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "来源未知".into())
    });
    let mut icon = HICON::default();
    unsafe { ExtractIconExW(PCWSTR(filename.as_ptr()), 0, None, Some(&mut icon), 1) };
    App {
        name,
        icon: icon.0 as isize,
    }
}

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
        let key = win::wide(&format!(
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
