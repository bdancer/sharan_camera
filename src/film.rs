//! The file of a video: an MP4 that is written here, so that a video is not lost when the program is. Whatever ends
//! a recording, the pictures up to then can be played.
//!
//! After `ftyp` comes one `mdat` that grows while the video runs. In it every piece (a picture, a chunk of sound, what
//! a decoder has to know first) follows a note of 16 bytes that says what it is. Players never look at the notes: the
//! index (`moov`), written when the video ends, points at the pieces only. A file without its index, as a crash leaves
//! it, is read again note by note (`Movie::reopen`) and gets the index it would have got.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

/// The first byte of every note.
const NOTE: u8 = 0xCA;
/// What a piece is: a picture that needs no other one, what a decoder has to know first, what the film is like.
const KEY: u8 = 1;
const CONFIG: u8 = 2;
const ABOUT: u8 = 4;
/// Where the pieces begin: after `ftyp` (24 bytes) and the head of `mdat` (16).
const START: u64 = 40;
/// Units of time in a second: the film's and the pictures'. Sound counts in its samples.
const SCALE: u64 = 1000;
const PICTURES: u64 = 90_000;
/// The year 1970 in seconds since 1904, where MP4 begins to count.
const EPOCH: u32 = 2_082_844_800;

/// Width, height, degrees clockwise until the picture stands upright, samples of sound in a second, and when the
/// recording began (seconds since 1970).
pub type About = [u32; 5];

struct Piece {
    at: u64,
    size: u32,
    /// In us since the first picture.
    time: i64,
    key: bool,
}
#[derive(Default)]
struct Track {
    config: Vec<u8>,
    pieces: Vec<Piece>,
}
/// A video being written: pictures are track 0, sound is track 1.
pub struct Movie {
    file: File,
    /// Where the next piece goes.
    end: u64,
    about: About,
    tracks: [Track; 2],
}

fn note(track: usize, kind: u8, size: usize, time: i64) -> [u8; 16] {
    let n = (NOTE as u128) << 120 | (track as u128) << 112 | (kind as u128) << 104 | (size as u32 as u128) << 64 | time as u64 as u128;
    n.to_be_bytes()
}
/// A piece with room for its note in front.
fn room(piece: &[u8]) -> Vec<u8> {
    [&[0; 16][..], piece].concat()
}
/// The parts of a picture as the encoder gives them: each one after 0 0 1.
fn parts(b: &[u8]) -> Vec<&[u8]> {
    let starts: Vec<usize> = b.windows(3).enumerate().filter(|(_, w)| *w == [0, 0, 1]).map(|(i, _)| i + 3).collect();
    if starts.is_empty() {
        return vec![b];
    }
    let ends = starts.iter().skip(1).map(|s| s - 3).chain([b.len()]);
    // a part never ends in a zero: those belong to the next 0 0 0 1
    let part = |(&from, to): (&usize, usize)| {
        let mut p = &b[from..to];
        while let [rest @ .., 0] = p {
            p = rest;
        }
        p
    };
    starts.iter().zip(ends).map(part).filter(|p| !p.is_empty()).collect()
}
/// A picture the way MP4 wants it, each part after its length, with room for the note in front.
fn lengths(picture: &[u8]) -> Vec<u8> {
    let mut all = vec![0; 16];
    for p in parts(picture) {
        all.extend((p.len() as u32).to_be_bytes());
        all.extend(p);
    }
    all
}
/// Numbers of four bytes, the high one first.
fn longs(n: &[u32]) -> Vec<u8> {
    n.iter().flat_map(|v| v.to_be_bytes()).collect()
}
/// A box of an MP4 file: its length, its name and what is in it.
fn boxed(name: &[u8; 4], inside: &[&[u8]]) -> Vec<u8> {
    let n = 8 + inside.iter().map(|p| p.len()).sum::<usize>();
    [&(n as u32).to_be_bytes()[..], name, &inside.concat()].concat()
}

impl Movie {
    pub fn new(mut file: File, about: About) -> io::Result<Movie> {
        // the length of `mdat` is written when it is known: 1 says that it follows the name, in eight bytes
        file.write_all(&[boxed(b"ftyp", &[b"mp42", &[0; 4], b"isommp42"]), longs(&[1]), b"mdat".to_vec(), vec![0; 8]].concat())?;
        let mut m = Movie { file, end: START, about, tracks: Default::default() };
        m.put(0, ABOUT, 0, room(&longs(&about)))?;
        Ok(m)
    }
    /// A file as a run that ended early left it. Everything up to its last whole piece counts.
    pub fn reopen(file: File) -> io::Result<Movie> {
        let len = file.metadata()?.len();
        let mut m = Movie { file, end: START, about: [0; 5], tracks: Default::default() };
        m.file.seek(SeekFrom::Start(START))?;
        let mut n = [0; 16];
        while m.file.read_exact(&mut n).is_ok() {
            let n = u128::from_be_bytes(n);
            let (track, kind, size, time) = ((n >> 112) as u8 as usize, (n >> 104) as u8, (n >> 64) as u32, n as u64 as i64);
            let (at, known) = (m.end + 16, kind & (CONFIG | ABOUT) != 0);
            if (n >> 120) as u8 != NOTE || track > 1 || at + size as u64 > len || known && size > 4096 {
                break; // the index of a finished film, or what a power cut left
            }
            if known {
                let mut data = vec![0; size as usize];
                m.file.read_exact(&mut data)?;
                if kind == ABOUT {
                    let &[w, h, turn, rate, began] = data.as_chunks::<4>().0 else { break };
                    m.about = [w, h, turn, rate, began].map(u32::from_be_bytes);
                } else {
                    m.tracks[track].config = data;
                }
            } else {
                m.file.seek(SeekFrom::Start(at + size as u64))?;
                m.tracks[track].pieces.push(Piece { at, size, time, key: kind & KEY != 0 });
            }
            m.end = at + size as u64;
        }
        if m.about == [0; 5] {
            return Err(io::Error::other("not a video of this camera"));
        }
        Ok(m)
    }
    /// Writes a piece after its note; `all` has room for it. Returns where the piece is.
    fn put(&mut self, track: usize, kind: u8, time: i64, mut all: Vec<u8>) -> io::Result<u64> {
        let about = note(track, kind, all.len() - 16, time);
        all[..16].copy_from_slice(&about);
        self.file.write_all(&all)?;
        self.end += all.len() as u64;
        Ok(self.end - (all.len() as u64 - 16))
    }
    /// What a decoder has to know before the first piece, as the encoder says it.
    pub fn config(&mut self, track: usize, data: &[u8]) -> io::Result<()> {
        self.put(track, CONFIG, 0, room(data))?;
        self.tracks[track].config = data.to_vec();
        Ok(())
    }
    /// A picture or a chunk of sound, `time` us after the first picture. What comes from before it, or out of order,
    /// is left out.
    pub fn sample(&mut self, track: usize, data: &[u8], time: i64, key: bool) -> io::Result<()> {
        if time < 0 || self.tracks[track].pieces.last().is_some_and(|p| p.time >= time) {
            return Ok(());
        }
        let all = if track == 0 { lengths(data) } else { room(data) };
        let size = (all.len() - 16) as u32;
        let at = self.put(track, if key { KEY } else { 0 }, time, all)?;
        self.tracks[track].pieces.push(Piece { at, size, time, key });
        Ok(())
    }
    /// The encoder of this track has said what it makes.
    pub fn knows(&self, track: usize) -> bool {
        !self.tracks[track].config.is_empty()
    }
    pub fn pictures(&self) -> usize {
        self.tracks[0].pieces.len()
    }
    /// From the first picture to the last, in us.
    pub fn long(&self) -> i64 {
        self.tracks[0].pieces.last().map_or(0, |p| p.time)
    }
    /// Writes the index: from then on the file is a video. Returns its length. Without room for the index the last
    /// second of the film makes room.
    pub fn finish(&mut self) -> io::Result<u64> {
        let index = loop {
            let index = self.index()?;
            self.file.set_len(self.end)?; // a piece that was not written whole, or an index from before
            self.file.seek(SeekFrom::Start(self.end))?;
            match self.file.write_all(&index) {
                Ok(()) => break index,
                Err(e) if e.kind() == io::ErrorKind::StorageFull => {
                    let keep = self.end.saturating_sub(2 * index.len() as u64 + (1 << 20));
                    self.tracks.iter_mut().for_each(|t| t.pieces.retain(|p| p.at + p.size as u64 <= keep));
                    self.end = keep;
                }
                Err(e) => return Err(e),
            }
        };
        self.file.seek(SeekFrom::Start(32))?;
        self.file.write_all(&(self.end - 24).to_be_bytes())?;
        self.file.sync_all()?;
        Ok(self.end + index.len() as u64)
    }

    /// The `moov` box: what the pieces are, where they lie and when they are shown.
    fn index(&self) -> io::Result<Vec<u8>> {
        let [w, h, turn, rate, began] = self.about;
        let config = parts(&self.tracks[0].config);
        let kind = |k: u8| config.iter().copied().find(|p| p.first().is_some_and(|b| b & 31 == k));
        let (Some(sps @ &[_, a, b, c, ..]), Some(pps), false) = (kind(7), kind(8), self.tracks[0].pieces.is_empty()) else {
            return Err(io::Error::other("no picture was recorded"));
        };
        let avcc: [&[u8]; 6] =
            [&[1, a, b, c, 0xFF, 0xE1], &(sps.len() as u16).to_be_bytes(), sps, &[1], &(pps.len() as u16).to_be_bytes(), pps];
        let pictures = boxed(
            b"avc1",
            &[
                &longs(&[0, 1, 0, 0, 0, 0, w << 16 | h, 0x0048_0000, 0x0048_0000, 0, 0x0001_0000]),
                &[0; 30],
                &[0, 24, 0xFF, 0xFF],
                &boxed(b"avcC", &avcc),
            ],
        );
        let asc = &self.tracks[1].config;
        let n = asc.len().min(100) as u8;
        let bits = longs(&[192_000; 2]); // at most and on average: as the encoder was asked
        let esds: [&[u8]; 5] =
            [&[0, 0, 0, 0, 3, 23 + n, 0, 0, 0, 4, 15 + n, 0x40, 0x15, 0, 0, 0], &bits, &[5, n], &asc[..n as usize], &[6, 1, 2]];
        let sound = boxed(b"mp4a", &[&longs(&[0, 1, 0, 0, 2 << 16 | 16, 0, rate << 16]), &boxed(b"esds", &esds)]);

        const ONE: u32 = 0x0001_0000;
        const BACK: u32 = 0xFFFF_0000;
        let upright = longs(&[ONE, 0, 0, 0, ONE, 0, 0, 0, 0x4000_0000]);
        let turned = match turn {
            90 => longs(&[0, ONE, 0, BACK, 0, 0, 0, 0, 0x4000_0000]),
            180 => longs(&[BACK, 0, 0, 0, BACK, 0, 0, 0, 0x4000_0000]),
            270 => longs(&[0, BACK, 0, ONE, 0, 0, 0, 0, 0x4000_0000]),
            _ => upright.clone(),
        };
        let made = began.wrapping_add(EPOCH);
        let (mut tracks, mut whole) = (vec![], 0);
        for (i, (t, entry)) in self.tracks.iter().zip([pictures, sound]).enumerate() {
            if t.pieces.is_empty() || t.config.is_empty() {
                continue;
            }
            let (film, scale) = (i == 0, if i == 0 { PICTURES } else { rate.max(1) as u64 });
            let ticks: Vec<u64> = t.pieces.iter().map(|p| p.time.max(0) as u64 * scale / 1_000_000).collect();
            // each piece lasts until the next one, the last one as long as the one before it
            let mut lasts: Vec<u32> = ticks.windows(2).map(|w| w[1].saturating_sub(w[0]) as u32).collect();
            lasts.push(lasts.last().copied().unwrap_or(if film { 3000 } else { 1024 }));
            let mut runs: Vec<[u32; 2]> = vec![];
            for d in &lasts {
                match runs.last_mut() {
                    Some(r) if r[1] == *d => r[0] += 1,
                    _ => runs.push([1, *d]),
                }
            }
            let n = t.pieces.len() as u32;
            let keys: Vec<u32> = (1..).zip(&t.pieces).filter(|(_, p)| p.key).map(|(k, _)| k).collect();
            let sizes: Vec<u32> = t.pieces.iter().map(|p| p.size).collect();
            let places: Vec<u8> = t.pieces.iter().flat_map(|p| p.at.to_be_bytes()).collect();
            let table = [
                boxed(b"stsd", &[&longs(&[0, 1]), &entry]),
                boxed(b"stts", &[&longs(&[0, runs.len() as u32]), &longs(runs.as_flattened())]),
                // without it every piece is one to start from, which is true of sound
                if film && !keys.is_empty() { boxed(b"stss", &[&longs(&[0, keys.len() as u32]), &longs(&keys)]) } else { vec![] },
                boxed(b"stsc", &[&longs(&[0, 1, 1, 1, 1])]),
                boxed(b"stsz", &[&longs(&[0, 0, n]), &longs(&sizes)]),
                boxed(b"co64", &[&longs(&[0, n]), &places]),
            ];
            let kind = if film { boxed(b"vmhd", &[&longs(&[1, 0, 0])]) } else { boxed(b"smhd", &[&longs(&[0, 0])]) };
            let data = boxed(b"dinf", &[&boxed(b"dref", &[&longs(&[0, 1]), &boxed(b"url ", &[&longs(&[1])])])]);
            let inside = boxed(b"minf", &[&kind, &data, &boxed(b"stbl", &[&table.concat()])]);
            let long: u64 = lasts.iter().map(|&d| d as u64).sum();
            // the film begins with its first picture; sound that begins later waits that long
            let (wait, shown) = (ticks[0] * SCALE / scale, long * SCALE / scale);
            let waits = if wait == 0 {
                vec![]
            } else {
                boxed(b"edts", &[&boxed(b"elst", &[&longs(&[0, 2, wait as u32, u32::MAX, ONE, shown as u32, 0, ONE])])])
            };
            let named: &[u8] = if film { b"vide\0\0\0\0\0\0\0\0\0\0\0\0Pictures\0" } else { b"soun\0\0\0\0\0\0\0\0\0\0\0\0Sound\0" };
            let media = boxed(
                b"mdia",
                &[
                    &boxed(b"mdhd", &[&longs(&[0, made, made, scale as u32, long as u32, 0x55C4_0000])]),
                    &boxed(b"hdlr", &[&longs(&[0, 0]), named]),
                    &inside,
                ],
            );
            let (matrix, size, volume) = if film { (&turned, [w << 16, h << 16], 0) } else { (&upright, [0, 0], 0x0100_0000) };
            let head: [&[u8]; 3] =
                [&longs(&[7, made, made, i as u32 + 1, 0, (wait + shown) as u32, 0, 0, 0, volume]), matrix, &longs(&size)];
            tracks.push(boxed(b"trak", &[&boxed(b"tkhd", &head), &waits, &media]));
            whole = whole.max(wait + shown);
        }
        let head: [&[u8]; 3] =
            [&longs(&[0, made, made, SCALE as u32, whole as u32, ONE, 0x0100_0000, 0, 0]), &upright, &longs(&[0, 0, 0, 0, 0, 0, 3])];
        Ok(boxed(b"moov", &[&boxed(b"mvhd", &head), &tracks.concat()]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn open(path: &Path) -> File {
        File::options().read(true).write(true).create(true).truncate(false).open(path).unwrap()
    }
    /// Ten pictures with sound; `finish`: with its index.
    fn film(name: &str, finish: bool) -> PathBuf {
        let path = std::env::temp_dir().join(format!("camera-{name}-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut m = Movie::new(open(&path), [1920, 1080, 90, 48_000, 1_800_000_000]).unwrap();
        m.config(0, b"\0\0\0\x01\x67\x64\0\x32\xac\0\0\0\x01\x68\xee\x3c\x80").unwrap();
        m.config(1, &[0x11, 0x90]).unwrap();
        for i in 0..10 {
            let picture = [&b"\0\0\0\x01\x65"[..], &[i as u8 + 1; 20], b"\0\0\x01\x06\x05"].concat();
            m.sample(0, &picture, i * 33_333, i % 5 == 0).unwrap();
            m.sample(1, &[i as u8 + 1; 7], 5000 + i * 21_333, true).unwrap();
        }
        m.sample(1, b"late", 1000, true).unwrap(); // out of order: left out
        if finish {
            m.finish().unwrap();
        }
        path
    }
    #[test]
    fn a_crash_loses_nothing() {
        let (whole, cut) = (film("whole", true), film("cut", false));
        // the run ended in the middle of a piece
        let mut f = File::options().append(true).open(&cut).unwrap();
        f.write_all(&[&note(0, KEY, 500, 400_000)[..], &[9; 100]].concat()).unwrap();
        drop(f);
        for _ in 0..2 {
            // the second time it has its index already
            let mut m = Movie::reopen(open(&cut)).unwrap();
            assert_eq!((m.pictures(), m.long(), m.knows(1)), (10, 9 * 33_333, true));
            m.finish().unwrap();
            assert!(std::fs::read(&whole).unwrap() == std::fs::read(&cut).unwrap());
        }
        let all = std::fs::read(&whole).unwrap();
        let number = |at: usize| u64::from_be_bytes(all[at..at + 8].try_into().unwrap()) as usize;
        let index = 24 + number(32);
        assert_eq!((&all[4..8], &all[24..32], &all[index + 4..index + 8]), (&b"ftyp"[..], &b"\0\0\0\x01mdat"[..], &b"moov"[..]));
        assert_eq!(index + (number(index - 4) & 0xFFFF_FFFF), all.len());
        // the index knows ten pictures and leads to the first one: its two parts, each after its length
        let find = |name: &[u8]| index + all[index..].windows(4).position(|w| w == name).unwrap();
        assert_eq!(number(find(b"stsz") + 8) & 0xFFFF_FFFF, 10);
        let first = number(find(b"co64") + 12);
        assert_eq!(all[first..first + 27], [&[0, 0, 0, 21, 0x65][..], &[1; 20], &[0, 0]].concat());
        assert_eq!(all[first + 27..first + 31], [0, 2, 6, 5]);
        assert!(all[index..].windows(4).any(|w| w == b"mp4a") && all[index..].windows(4).any(|w| w == b"elst"));
        for f in [&whole, &cut] {
            std::fs::remove_file(f).unwrap();
        }
    }
    #[test]
    fn only_our_own_files() {
        let path = std::env::temp_dir().join(format!("camera-other-{}.mp4", std::process::id()));
        std::fs::write(&path, [7; 300]).unwrap();
        assert!(Movie::reopen(open(&path)).is_err());
        // a film without a picture has no index
        std::fs::remove_file(&path).unwrap();
        let mut m = Movie::new(open(&path), [1920, 1080, 0, 48_000, 0]).unwrap();
        m.sample(1, &[1; 7], 0, true).unwrap();
        assert!(m.finish().is_err());
        std::fs::remove_file(&path).unwrap();
    }
    #[test]
    fn pictures_in_parts() {
        assert_eq!(parts(b"\0\0\0\x01ab\0\0\x01c\0\0\0\x01d"), [&b"ab"[..], b"c", b"d"]);
        assert_eq!(parts(b"whole"), [b"whole"]);
        assert_eq!(lengths(b"\0\0\x01abc")[16..], *b"\0\0\0\x03abc");
    }
}
