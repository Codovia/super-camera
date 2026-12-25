//! Webcam hardware settings and device discovery through V4L2 ioctls.

use std::{fs::File, io, os::fd::AsRawFd, path::Path};

const QUERYCAP: libc::c_ulong = 0x8068_5600;
const QUERYCTRL: libc::c_ulong = 0xC044_5624;
const QUERYMENU: libc::c_ulong = 0xC02C_5625;
const G_CTRL: libc::c_ulong = 0xC008_561B;
const S_CTRL: libc::c_ulong = 0xC008_561C;
const NEXT_CTRL: u32 = 0x8000_0000;
const FLAG_DISABLED: u32 = 0x1;
const FLAG_READ_ONLY: u32 = 0x4;
const FLAG_INACTIVE: u32 = 0x10;

pub enum Kind {
    Range { min: i32, max: i32, step: i32 },
    Switch,
    Menu(Vec<(i32, String)>),
}

pub struct Control {
    pub id: u32,
    pub name: String,
    pub kind: Kind,
    pub default: i32,
    pub value: i32,
    /// False while an automatic mode is in charge of it.
    pub active: bool,
}

#[derive(Clone, PartialEq)]
pub struct Device {
    pub path: String,
    pub name: String,
}

fn ioctl(file: &File, request: libc::c_ulong, buf: &mut [u8]) -> io::Result<()> {
    // SAFETY: the size encoded in each request number equals the length of the buffer passed with it.
    match unsafe { libc::ioctl(file.as_raw_fd(), request, buf.as_mut_ptr()) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

fn open(path: impl AsRef<Path>) -> io::Result<File> {
    File::options().read(true).write(true).open(path)
}

fn num(b: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes(b[at..at + 4].try_into().unwrap())
}

fn text(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// Real cameras, and separately the v4l2loopback devices we can send video to.
pub fn devices() -> (Vec<Device>, Vec<Device>) {
    let mut paths: Vec<_> = (0..64).map(|i| format!("/dev/video{i}")).collect();
    paths.retain(|p| Path::new(p).exists());
    let (mut cameras, mut virtuals) = (Vec::new(), Vec::new());
    for path in paths {
        let mut cap = [0u8; 104];
        if open(&path).and_then(|f| ioctl(&f, QUERYCAP, &mut cap)).is_err() {
            continue;
        }
        // USB cameras often report "Name: Name", cut to 32 characters.
        let name = text(&cap[16..48]);
        let device = Device { path, name: name.split(": ").next().unwrap_or(&name).to_string() };
        if text(&cap[..16]).contains("loopback") {
            virtuals.push(device);
        } else if num(&cap, 88) & 1 != 0 {
            cameras.push(device);
        }
    }
    (cameras, virtuals)
}

pub fn list(path: &str) -> io::Result<Vec<Control>> {
    let file = open(path)?;
    let mut found = Vec::new();
    let mut id = NEXT_CTRL;
    loop {
        let mut q = [0u8; 68];
        q[..4].copy_from_slice(&id.to_ne_bytes());
        if ioctl(&file, QUERYCTRL, &mut q).is_err() {
            return Ok(found);
        }
        let real = num(&q, 0);
        id = real | NEXT_CTRL;
        let (min, max, step, default) =
            (num(&q, 40) as i32, num(&q, 44) as i32, num(&q, 48) as i32, num(&q, 52) as i32);
        let flags = num(&q, 56);
        if flags & (FLAG_DISABLED | FLAG_READ_ONLY) != 0 {
            continue;
        }
        let kind = match num(&q, 4) {
            1 => Kind::Range { min, max, step: step.max(1) },
            2 => Kind::Switch,
            3 => Kind::Menu((min..=max).filter_map(|i| menu_item(&file, real, i)).collect()),
            _ => continue,
        };
        let mut v = [0u8; 8];
        v[..4].copy_from_slice(&real.to_ne_bytes());
        if ioctl(&file, G_CTRL, &mut v).is_err() {
            continue;
        }
        found.push(Control {
            id: real,
            name: text(&q[8..40]),
            kind,
            default,
            value: num(&v, 4) as i32,
            active: flags & FLAG_INACTIVE == 0,
        });
    }
}

/// Cameras skip menu numbers they do not support, so missing entries are normal.
fn menu_item(file: &File, id: u32, index: i32) -> Option<(i32, String)> {
    let mut m = [0u8; 44];
    m[..4].copy_from_slice(&id.to_ne_bytes());
    m[4..8].copy_from_slice(&index.to_ne_bytes());
    ioctl(file, QUERYMENU, &mut m).ok()?;
    Some((index, text(&m[8..40])))
}

pub fn set(path: &str, id: u32, value: i32) -> io::Result<()> {
    let mut v = [0u8; 8];
    v[..4].copy_from_slice(&id.to_ne_bytes());
    v[4..].copy_from_slice(&value.to_ne_bytes());
    ioctl(&open(path)?, S_CTRL, &mut v)
}
