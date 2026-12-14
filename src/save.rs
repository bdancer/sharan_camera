//! Writes the photos, one after the other, on a thread of its own. Night photos have a second one.
use crate::cam::Photo;
use crate::night;
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, CString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Mutex, OnceLock};
use ui::sys::{clock, lock, ms, now, Lib, V};

pub struct Saved {
    pub result: io::Result<PathBuf>,
    pub photo: Photo,
    /// CLOCK_MONOTONIC in ns: the photo is safe on the disk.
    pub at: i64,
    /// It should have been cut or merged, and is as the camera gave it: the phone lacks the library for that.
    pub plain: bool,
}

pub fn start(dir: PathBuf, photos: Receiver<Photo>, done: Sender<Saved>, log: fn(&str)) -> io::Result<std::thread::JoinHandle<()>> {
    let body = move || {
        let mut small: VecDeque<(PathBuf, Place)> = VecDeque::new(); // saved photos whose small picture is still to be made
        loop {
            let next = if small.is_empty() { photos.recv().map_err(|_| TryRecvError::Disconnected) } else { photos.try_recv() };
            let mut photo = match next {
                Ok(p) => p,
                Err(e) => {
                    let Some((path, place)) = small.pop_front() else { return };
                    if let Err(e) = put_thumb(&path, place, log) {
                        log(&format!("small picture: {e}")); // the driver's own stays, the photo is whole
                    }
                    if e == TryRecvError::Disconnected && small.is_empty() {
                        return;
                    }
                    continue;
                }
            };
            let plain = (!photo.more.is_empty() || photo.shot.cut != Cut::WHOLE) && turbo().is_none();
            if !photo.more.is_empty() {
                let t = now();
                let frames: Vec<&[u8]> = std::iter::once(&photo.jpeg).chain(&photo.more).map(Vec::as_slice).collect();
                let merged = night::photo(&frames);
                log(&format!("{} frames merged in {:.0} ms: {}", frames.len(), ms(now() - t), merged.is_some()));
                photo.jpeg = merged.unwrap_or(photo.jpeg); // one frame is better than none
                photo.more.clear();
            }
            // CLOCK_REALTIME at the moment of the exposure
            let taken = local((clock(0) - (now() - photo.exposed)) / 1_000_000_000);
            let kept = cut(&photo.jpeg, photo.shot.cut);
            let less = kept.is_some();
            photo.jpeg = kept.unwrap_or(photo.jpeg);
            set_time(&mut photo.jpeg, taken);
            let place = thumb_place(&mut photo.jpeg);
            if let (true, Some(p)) = (less, place) {
                blank(&mut photo.jpeg, p); // the driver's small picture shows what was cut away
            }
            let result = save(&dir, &photo.jpeg, &stamp(taken));
            small.extend(result.as_ref().ok().cloned().zip(place));
            // the window may have closed meanwhile; the photo is saved all the same
            let _ = done.send(Saved { result, photo, at: now(), plain });
            ui::wake();
        }
    };
    std::thread::Builder::new().name("saving".into()).spawn(body)
}

/// The way the phone's own camera names its photos and videos.
pub fn stamp([year, month, day, h, m, s]: [c_int; 6]) -> String {
    format!("{year:04}{month:02}{day:02}_{h:02}{m:02}{s:02}")
}
/// A name that no file has yet.
pub fn free_name(dir: &Path, stamp: &str, kind: &str) -> PathBuf {
    let more = (1..).map(|n| dir.join(format!("{stamp}_{n}.{kind}")));
    std::iter::once(dir.join(format!("{stamp}.{kind}"))).chain(more).find(|p| !p.exists()).unwrap_or_default()
}

/// Under its own name only when it is complete and on the disk, and never over another file.
fn save(dir: &Path, jpeg: &[u8], stamp: &str) -> io::Result<PathBuf> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = lock(&ONE); // two writers never pick the same name
    std::fs::create_dir_all(dir)?;
    let part = dir.join(format!(".{stamp}.part"));
    let written = std::fs::File::create(&part).and_then(|mut f| {
        f.write_all(jpeg)?;
        f.sync_all()
    });
    let path = free_name(dir, stamp, "jpg");
    if let Err(e) = written.and_then(|()| std::fs::rename(&part, &path)) {
        let _ = std::fs::remove_file(&part); // half a photo is of no use, and `e` says what happened
        return Err(e);
    }
    Ok(path)
}

#[repr(C)]
#[derive(Default)]
struct Tm {
    fields: [c_int; 9],
    zone: [usize; 2],
}
#[repr(C)]
struct StatVfs {
    block: u64,
    fragment: u64,
    blocks: u64,
    free: u64,
    available: u64,
    rest: [u64; 12],
}
extern "C" {
    fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
    fn statvfs(path: *const c_char, out: *mut StatVfs) -> c_int;
}
/// Year, month, day, hour, minute, second where the phone is.
pub fn local(t: i64) -> [c_int; 6] {
    let mut tm = Tm::default();
    // SAFETY: both point to live values; Tm is glibc's struct tm: nine ints, the zone's offset and its name
    unsafe { localtime_r(&t, &mut tm) };
    let [s, m, h, day, month, year, ..] = tm.fields;
    [year + 1900, month + 1, day, h, m, s]
}
/// The driver writes the time as UTC without saying so. Every other camera writes local time, and galleries sort by
/// it, so it is replaced in place: 2026:12:12 14:40:41, up to three times, before the small picture.
fn set_time(jpeg: &mut [u8], [year, month, day, h, m, s]: [c_int; 6]) {
    let text = format!("{year:04}:{month:02}:{day:02} {h:02}:{m:02}:{s:02}");
    let alike = |b: &[u8]| b.iter().zip(text.bytes()).all(|(a, t)| if t.is_ascii_digit() { a.is_ascii_digit() } else { *a == t });
    let end = jpeg.len().min(2000);
    for i in 0..end.saturating_sub(text.len()) {
        let place = &mut jpeg[i..i + text.len()];
        if alike(place) {
            place.copy_from_slice(text.as_bytes());
        }
    }
}
/// The EXIF head of a photo as the driver writes it: the first segment of the file, with the TIFF data at 12.
#[derive(Clone, Copy)]
struct Head {
    little: bool,
    /// Where the segment ends in the file.
    end: usize,
}
const TIFF: usize = 12;
impl Head {
    fn of(jpeg: &[u8]) -> Option<Head> {
        let be = |at: usize| Some(u16::from_be_bytes([*jpeg.get(at)?, *jpeg.get(at + 1)?]) as usize);
        if be(2)? != 0xffe1 || jpeg.get(6..12)? != b"Exif\0\0" {
            return None;
        }
        Some(Head { little: jpeg.get(TIFF..TIFF + 2)? == b"II", end: 4 + be(4)? })
    }
    /// `n` bytes at `at` in the TIFF data as a number.
    fn number(&self, jpeg: &[u8], at: usize, n: usize) -> Option<usize> {
        let b = jpeg.get(TIFF + at..TIFF + at + n)?;
        let add = |sum: usize, b: &u8| sum << 8 | *b as usize;
        Some(if self.little { b.iter().rev().fold(0, add) } else { b.iter().fold(0, add) })
    }
    fn put(&self, jpeg: &mut [u8], at: usize, n: usize, value: usize) -> Option<()> {
        let b = jpeg.get_mut(TIFF + at..TIFF + at + n)?;
        for (i, b) in b.iter_mut().enumerate() {
            *b = (value >> (8 * if self.little { i } else { n - 1 - i })) as u8;
        }
        Some(())
    }
    /// Where the entry with this key lies in the table at `table`.
    fn find(&self, jpeg: &[u8], table: usize, key: usize) -> Option<usize> {
        let n = self.number(jpeg, table, 2)?;
        (0..n).map(|i| table + 2 + 12 * i).find(|&e| self.number(jpeg, e, 2) == Some(key))
    }
}
/// Writes the size of a photo that was cut wherever the head names it.
fn set_size(jpeg: &mut [u8], w: usize, h: usize) -> Option<()> {
    let head = Head::of(jpeg)?;
    let first = head.number(jpeg, 4, 4)?;
    let more = head.find(jpeg, first, 0x8769).and_then(|e| head.number(jpeg, e + 8, 4));
    for (table, keys) in [(Some(first), [0x100, 0x101]), (more, [0xa002, 0xa003])] {
        for (key, value) in keys.into_iter().zip([w, h]) {
            let Some(e) = table.and_then(|t| head.find(jpeg, t, key)) else { continue };
            let n = if head.number(jpeg, e + 2, 2)? == 3 { 2 } else { 4 }; // a short or a long number
            head.put(jpeg, e + 8, n, value)?;
        }
    }
    Some(())
}
/// Where the small picture lies in the file, where its length is written (and whether the low byte comes first), and
/// how much room there is.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    at: usize,
    length: usize,
    little: bool,
    room: usize,
}
/// Finds the driver's small picture (192 x 144) in the EXIF head and makes room for a larger one. None: the head looks
/// unlike what the driver writes, and stays as it is.
fn thumb_place(jpeg: &mut Vec<u8>) -> Option<Place> {
    let head = Head::of(jpeg)?;
    let end = head.end;
    let first = head.number(jpeg, 4, 4)?;
    let second = head.number(jpeg, first + 2 + 12 * head.number(jpeg, first, 2)?, 4)?; // the small picture's own table
    let at = TIFF + head.number(jpeg, head.find(jpeg, second, 0x201)? + 8, 4)?;
    let length = head.find(jpeg, second, 0x202)? + 8;
    let used = head.number(jpeg, length, 4)?;
    // it must be the last thing in the head, apart from a few bytes that fill it up
    if second == 0 || at + used > end || end - at - used > 64 || end > jpeg.len() {
        return None;
    }
    // a segment holds 65533 bytes and the photo can do without this one's end
    let more = 65_533usize.saturating_sub(end - 4);
    jpeg.splice(end..end, std::iter::repeat_n(0, more));
    let filled = (end - 4 + more) as u16;
    jpeg.get_mut(4..6)?.copy_from_slice(&filled.to_be_bytes());
    Some(Place { at, length: TIFF + length, little: head.little, room: end + more - at })
}
/// Takes the small picture out of the head: nothing of it stays, and its length is zero.
fn blank(jpeg: &mut [u8], p: Place) {
    for part in [p.at..p.at + p.room, p.length..p.length + 4] {
        jpeg.get_mut(part).into_iter().for_each(|b| b.fill(0));
    }
}

/// What is kept of a photo: the middle of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cut {
    /// Long side by short side.
    pub aspect: f32,
    /// Closer than the camera's own zoom goes.
    pub zoom: f32,
}
impl Cut {
    pub const WHOLE: Cut = Cut { aspect: 4.0 / 3.0, zoom: 1.0 };
    /// Left, top, width and height of what is kept, on the JPEG's grid of blocks; None: all of it.
    pub fn of(&self, w: usize, h: usize) -> Option<[usize; 4]> {
        let (long, short) = (w.max(h) as f32, w.min(h) as f32);
        let (l, s) = (long.min(short * self.aspect), short.min(long / self.aspect));
        let grid = |n: f32| (n / self.zoom / 16.0).round() as usize * 16;
        let (l, s) = (grid(l), grid(s));
        let (a, b) = if w > h { (l, s) } else { (s, l) };
        let start = |all: usize, n: usize| all.saturating_sub(n) / 32 * 16;
        (a > 0 && b > 0 && a <= w && b <= h && (w - a > 16 || h - b > 16)).then(|| [start(w, a), start(h, b), a, b])
    }
}
#[repr(C)]
struct Transform {
    region: [c_int; 4],
    op: c_int,
    options: c_int,
    data: V,
    filter: V,
}
ui::api!(Turbo {
    tj3Init(c_int) -> V;
    tj3Destroy(V);
    tj3Get(V, c_int) -> c_int;
    tj3DecompressHeader(V, *const u8, usize) -> c_int;
    tj3Transform(V, *const u8, usize, c_int, *mut *mut u8, *mut usize, *const Transform) -> c_int;
    tj3Free(*mut u8);
});
/// The library that cuts photos, and merges those of the night (night.rs). None: the phone has none that will do.
fn turbo() -> Option<&'static Turbo> {
    static TURBO: OnceLock<Option<Turbo>> = OnceLock::new();
    TURBO.get_or_init(|| Lib::open(c"libturbojpeg.so.0").and_then(|l| Turbo::load(|n| l.sym(n))).ok()).as_ref()
}
/// Cuts the photo without decoding it, so nothing is lost. None: there is nothing to cut, or it did not work.
fn cut(jpeg: &[u8], cut: Cut) -> Option<Vec<u8>> {
    if cut == Cut::WHOLE {
        return None;
    }
    let t = turbo()?;
    // SAFETY: the handle is made here and destroyed at the end, the numbers are those of turbojpeg.h: 2 is a handle
    // for transforms, 5 and 6 the size, 4 the option to cut; the library makes room for the result
    unsafe {
        let h = (t.tj3Init)(2);
        let mut out = None;
        if (t.tj3DecompressHeader)(h, jpeg.as_ptr(), jpeg.len()) == 0 {
            let size = |k| (t.tj3Get)(h, k).max(0) as usize;
            if let Some(part) = cut.of(size(5), size(6)) {
                let how = Transform { region: part.map(|n| n as c_int), op: 0, options: 4, data: null_mut(), filter: null_mut() };
                let (mut to, mut n) = (null_mut(), 0);
                if (t.tj3Transform)(h, jpeg.as_ptr(), jpeg.len(), 1, &mut to, &mut n, &how) == 0 && !to.is_null() {
                    let mut kept = std::slice::from_raw_parts(to, n).to_vec();
                    set_size(&mut kept, part[2], part[3]);
                    out = Some(kept);
                }
                (t.tj3Free)(to);
            }
        }
        (t.tj3Destroy)(h);
        out
    }
}
/// Replaces the driver's small picture in the saved file by one of 512 x 384, which galleries can show as it is.
fn put_thumb(path: &Path, place: Place, log: fn(&str)) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    let item = library::index::Item { path: path.into(), ..Default::default() };
    let small = library::decode::fit(&item, (512, 512))?; // at least that large, an eighth of the photo
    let light: Vec<u8> = small.pixels().map(|p| p.0[1]).collect(); // green is most of what the eye calls bright
    let (sum, n) = (light.iter().map(|&v| v as usize).sum::<usize>(), light.len().max(1));
    let white = light.iter().filter(|&&v| v > 250).count();
    log(&format!("photo's brightness {} of 255, {:.1} % white", sum / n, white as f32 * 100.0 / n as f32));
    let jpeg = [85, 70, 50].into_iter().find_map(|q| library::decode::to_jpeg(&small, q).ok().filter(|j| j.len() <= place.room));
    let jpeg = jpeg.ok_or(io::ErrorKind::FileTooLarge)?;
    let file = std::fs::File::options().write(true).open(path)?;
    let changed = file.metadata()?.modified()?;
    let n = jpeg.len() as u32;
    file.write_all_at(&[0; 4], place.length as u64)?; // if this ends halfway, the photo has no small picture, not a broken one
    file.write_all_at(&jpeg, place.at as u64)?;
    file.write_all_at(&if place.little { n.to_le_bytes() } else { n.to_be_bytes() }, place.length as u64)?;
    file.set_modified(changed) // still the same photo
}
/// Free bytes where the photos go.
pub fn room(dir: &Path) -> Option<u64> {
    // the folder may not be there yet: then the one it will be in
    let there = dir.ancestors().find(|d| d.exists())?;
    let path = CString::new(there.as_os_str().as_encoded_bytes()).ok()?;
    let mut s = StatVfs { block: 0, fragment: 0, blocks: 0, free: 0, available: 0, rest: [0; 12] };
    // SAFETY: glibc's struct statvfs is 112 bytes on 64 bit systems, ours has room for 136
    (unsafe { statvfs(path.as_ptr(), &mut s) } == 0).then_some(s.fragment * s.available)
}
/// 51500 as 51,500
pub fn grouped(n: u64) -> String {
    let s = n.to_string();
    let parts: Vec<&str> = s.as_bytes().rchunks(3).rev().map(|c| std::str::from_utf8(c).unwrap_or("")).collect();
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numbers() {
        assert_eq!(grouped(7), "7");
        assert_eq!(grouped(1240), "1,240");
        assert_eq!(grouped(1_051_500), "1,051,500");
    }
    #[test]
    fn time_is_replaced() {
        let mut j = b"\xff\xd8Exif 2026:12:12 14:40:41\0 12:12 2026:12:12 14:40:41\0".to_vec();
        set_time(&mut j, [2027, 1, 2, 3, 4, 5]);
        assert_eq!(j, b"\xff\xd8Exif 2027:01:02 03:04:05\0 12:12 2027:01:02 03:04:05\0");
        set_time(&mut [], [2027, 1, 2, 3, 4, 5]);
        let [year, month, ..] = local(clock(0) / 1_000_000_000);
        assert!(year > 2025 && (1..=12).contains(&month));
    }
    #[test]
    fn cuts_the_middle() {
        assert_eq!(Cut::WHOLE.of(3072, 4096), None);
        assert_eq!(Cut { aspect: 16.0 / 9.0, zoom: 1.0 }.of(3072, 4096), Some([384, 0, 2304, 4096]));
        assert_eq!(Cut { aspect: 16.0 / 9.0, zoom: 1.0 }.of(4096, 3072), Some([0, 384, 4096, 2304]));
        assert_eq!(Cut { aspect: 1.0, zoom: 1.0 }.of(3072, 4096), Some([0, 512, 3072, 3072]));
        assert_eq!(Cut { aspect: 4.0 / 3.0, zoom: 2.0 }.of(3072, 4096), Some([768, 1024, 1536, 2048]));
        assert_eq!(Cut { aspect: 1.0, zoom: 2.0 }.of(0, 0), None);
        let px = image::RgbaImage::from_fn(320, 240, |x, y| [x as u8, y as u8, 90, 255].into());
        let jpeg = library::decode::to_jpeg(&px, 95).unwrap();
        let kept = cut(&jpeg, Cut { aspect: 1.0, zoom: 1.0 }).unwrap();
        let dir = std::env::temp_dir().join(format!("camera-cut-{}.jpg", std::process::id()));
        std::fs::write(&dir, kept).unwrap();
        let item = library::index::Item { path: dir.clone(), ..Default::default() };
        let back = library::decode::fit(&item, (4000, 4000)).unwrap();
        std::fs::remove_file(&dir).unwrap();
        assert_eq!(back.dimensions(), (240, 240));
        assert!(back.get_pixel(0, 0)[0].abs_diff(32) < 12); // the left edge is where the cut began
        assert!(cut(b"no photo", Cut { aspect: 1.0, zoom: 1.0 }).is_none());
    }
    /// A head as the driver writes it: one table, a second one for the small picture, which comes last.
    fn photo(small: &[u8]) -> Vec<u8> {
        let mut t = b"II*\0\x08\0\0\0".to_vec();
        t.extend(b"\x01\0\x12\x01\x03\0\x01\0\0\0\x01\0\0\0\x1a\0\0\0"); // orientation; the next table is at 26
        t.extend(b"\x02\0\x01\x02\x04\0\x01\0\0\0\x38\0\0\0\x02\x02\x04\0\x01\0\0\0");
        t.extend((small.len() as u32).to_le_bytes());
        t.extend([0; 4]);
        t.extend(small);
        let mut j = b"\xff\xd8\xff\xe1".to_vec();
        j.extend((t.len() as u16 + 8).to_be_bytes());
        j.extend(b"Exif\0\0");
        j.extend(t);
        j.extend(b"\xff\xdathe picture\xff\xd9");
        j
    }
    #[test]
    fn room_for_a_larger_small_picture() {
        let was = photo(b"small");
        let mut j = was.clone();
        let p = thumb_place(&mut j).unwrap();
        assert_eq!((&j[p.at..p.at + 5], j[p.length], p.little), (&b"small"[..], 5, true));
        let end = 4 + u16::from_be_bytes([j[4], j[5]]) as usize;
        assert_eq!((p.at + p.room, end), (end, 4 + 65_533));
        assert!(j[end..].starts_with(b"\xff\xdathe picture"));
        // a photo that was cut does not keep the small picture of the whole one
        blank(&mut j, p);
        assert!(j[p.at..end].iter().all(|&b| b == 0) && j[p.length..p.length + 4] == [0; 4]);
        assert!(j[end..].starts_with(b"\xff\xdathe picture") && Head::of(&j).is_some());
        // anything unlike that stays as it is, wherever it is cut off
        for n in 0..was.len() {
            let mut cut = was[..n].to_vec();
            if thumb_place(&mut cut).is_none() {
                assert_eq!(cut, was[..n]);
            }
        }
    }
    #[test]
    fn never_over_another_photo() {
        let dir = std::env::temp_dir().join(format!("camera-save-{}", std::process::id()));
        let a = save(&dir, b"one", "20260101_000000").unwrap();
        let b = save(&dir, b"two", "20260101_000000").unwrap();
        assert_eq!(b.file_name().unwrap(), "20260101_000000_1.jpg");
        assert_eq!((std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap()), (b"one".to_vec(), b"two".to_vec()));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        assert!(room(&dir).unwrap() > 0);
        // a folder that cannot be made is an error, not a panic
        assert!(save(&a.join("x"), b"", "20260101_000000").is_err());
        for f in [&a, &b] {
            std::fs::remove_file(f).unwrap();
        }
        std::fs::remove_dir(&dir).unwrap();
    }
}
