//! Videos: the camera fills the hardware encoder's input by itself, we only write down what comes out (H.264 and AAC
//! in an MP4 file, see film.rs).
//!
//! The encoder's input is one surface for the program's whole life, so the camera's session always holds it and a
//! video starts at once, from every mode. An encoder is good for one video; the next one is made when that is done.
use crate::film::Movie;
use crate::{cam, save};
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;
use ui::api;
use ui::sys::{clock, now, Lib, V};

pub const SIZE: (i32, i32) = (2560, 1440);
pub const BITS: i32 = 24_000_000;
const RATE: i32 = 48_000;
/// With less room than this a video ends by itself, the normal way: nothing of it is lost, and photos still fit.
pub const ROOM: u64 = 200_000_000;
/// 1024 samples of two channels, one frame of AAC.
const CHUNK: usize = 1024 * 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Info {
    offset: i32,
    size: i32,
    time_us: i64,
    flags: u32,
}
const KEY: u32 = 1;
const HEAD: u32 = 2;
const END: u32 = 4;

api!(Codecs {
    AMediaCodec_createEncoderByType(*const c_char) -> V;
    AMediaCodec_createPersistentInputSurface(*mut V) -> c_int;
    AMediaCodec_setInputSurface(V, V) -> c_int;
    AMediaCodec_configure(V, V, V, V, u32) -> c_int;
    AMediaCodec_start(V) -> c_int;
    AMediaCodec_stop(V) -> c_int;
    AMediaCodec_delete(V) -> c_int;
    AMediaCodec_signalEndOfInputStream(V) -> c_int;
    AMediaCodec_dequeueInputBuffer(V, i64) -> isize;
    AMediaCodec_getInputBuffer(V, usize, *mut usize) -> *mut u8;
    AMediaCodec_queueInputBuffer(V, usize, i64, usize, u64, u32) -> c_int;
    AMediaCodec_dequeueOutputBuffer(V, *mut Info, i64) -> isize;
    AMediaCodec_getOutputBuffer(V, usize, *mut usize) -> *mut u8;
    AMediaCodec_releaseOutputBuffer(V, usize, bool) -> c_int;
    AMediaFormat_new() -> V;
    AMediaFormat_delete(V) -> c_int;
    AMediaFormat_setString(V, *const c_char, *const c_char);
    AMediaFormat_setInt32(V, *const c_char, i32);
});

/// Where the sound comes from.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sound {
    Microphone,
    /// Zeros made here, for tests: no source of sound is opened at all. (PulseAudio's `source.null` is no help: the
    /// phone's sound policy moves the stream to the microphone.)
    Silence,
}
pub struct Take {
    pub dir: PathBuf,
    /// Degrees clockwise until the picture stands upright.
    pub turn: i32,
    pub sound: Sound,
    /// CLOCK_MONOTONIC in ns: the touch that started it.
    pub touched: i64,
}
/// What became of a video.
pub struct Done {
    pub path: PathBuf,
    pub frames: usize,
    pub bytes: u64,
    /// In ns: how long it is, and how long after the touch its first picture was exposed.
    pub long: i64,
    pub delay: i64,
    /// Without sound, because of this.
    pub mute: Option<String>,
    /// It ended before it was asked to, because of this. What was recorded until then is in the file.
    pub short: Option<String>,
}

/// An encoder that runs and waits for pictures.
struct Encoder {
    c: Codecs,
    codec: V,
}
// SAFETY: an AMediaCodec may be used from any thread; end() is the only call beside its own thread, and is allowed to
unsafe impl Send for Encoder {}
impl Encoder {
    /// `surface` is where the pictures come from; without one the input is bytes.
    fn new(c: Codecs, mime: &CStr, numbers: &[(&CStr, i32)], surface: V) -> Result<Encoder, String> {
        // SAFETY: every object is made by the call before it, the texts end in zero
        unsafe {
            let e = Encoder { c, codec: (c.AMediaCodec_createEncoderByType)(mime.as_ptr()) };
            if e.codec.is_null() {
                return Err(format!("no encoder for {}", mime.to_string_lossy()));
            }
            let f = (c.AMediaFormat_new)();
            (c.AMediaFormat_setString)(f, c"mime".as_ptr(), mime.as_ptr());
            for (name, n) in numbers {
                (c.AMediaFormat_setInt32)(f, name.as_ptr(), *n);
            }
            let made = (c.AMediaCodec_configure)(e.codec, f, null_mut(), null_mut(), 1);
            (c.AMediaFormat_delete)(f);
            check("encoder", made)?;
            if !surface.is_null() {
                check("encoder's input", (c.AMediaCodec_setInputSurface)(e.codec, surface))?;
            }
            check("encoder's start", (c.AMediaCodec_start)(e.codec))?;
            Ok(e)
        }
    }
    fn video(c: Codecs, surface: V) -> Result<Encoder, String> {
        let numbers = [
            (c"width", SIZE.0),
            (c"height", SIZE.1),
            (c"bitrate", BITS),
            (c"frame-rate", 30),
            (c"i-frame-interval", 1),
            (c"color-format", 0x7F00_0789), // from a surface
            (c"priority", 0),
        ];
        Encoder::new(c, c"video/avc", &numbers, surface)
    }
    fn sound(c: Codecs) -> Result<Encoder, String> {
        let numbers =
            [(c"sample-rate", RATE), (c"channel-count", 2), (c"bitrate", 192_000), (c"aac-profile", 2), (c"max-input-size", CHUNK as i32)];
        Encoder::new(c, c"audio/mp4a-latm", &numbers, null_mut())
    }
    /// No more pictures come.
    fn end(&self) {
        // SAFETY: the codec is live and has an input surface
        unsafe { (self.c.AMediaCodec_signalEndOfInputStream)(self.codec) };
    }
    /// Takes one chunk of sound, if there is room. An empty one ends it.
    fn feed(&self, pcm: &[u8], time_us: i64) -> bool {
        // SAFETY: the codec is live; the chunk is cut to the room that it gives
        unsafe {
            let i = (self.c.AMediaCodec_dequeueInputBuffer)(self.codec, 0);
            if i < 0 {
                return false;
            }
            let mut room = 0;
            let to = (self.c.AMediaCodec_getInputBuffer)(self.codec, i as usize, &mut room);
            let n = if to.is_null() { 0 } else { pcm.len().min(room) };
            if n > 0 {
                to.copy_from_nonoverlapping(pcm.as_ptr(), n);
            }
            let flags = if pcm.is_empty() { END } else { 0 };
            (self.c.AMediaCodec_queueInputBuffer)(self.codec, i as usize, 0, n, time_us as u64, flags) == 0
        }
    }
    /// What it has finished, within `wait_us`.
    fn take(&self, wait_us: i64) -> Option<Sample> {
        let mut i = Info::default();
        // SAFETY: the codec is live, the bytes are copied before they go back
        unsafe {
            let b = (self.c.AMediaCodec_dequeueOutputBuffer)(self.codec, &mut i, wait_us);
            if b < 0 {
                return None;
            }
            let mut room = 0;
            let from = (self.c.AMediaCodec_getOutputBuffer)(self.codec, b as usize, &mut room);
            let (at, n) = (i.offset.max(0) as usize, i.size.max(0) as usize);
            let some = !from.is_null() && at + n <= room;
            let data = if some { std::slice::from_raw_parts(from.add(at), n).to_vec() } else { vec![] };
            (self.c.AMediaCodec_releaseOutputBuffer)(self.codec, b as usize, false);
            Some(Sample { data, time_us: i.time_us, flags: i.flags })
        }
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        if !self.codec.is_null() {
            // SAFETY: the codec is ours and nobody uses it any more
            unsafe {
                (self.c.AMediaCodec_stop)(self.codec);
                (self.c.AMediaCodec_delete)(self.codec);
            }
        }
    }
}
struct Sample {
    data: Vec<u8>,
    time_us: i64,
    flags: u32,
}
fn check(what: &str, e: c_int) -> Result<(), String> {
    (e == 0).then_some(()).ok_or_else(|| format!("{what}: {e}"))
}

/// What an encoder gave goes into the file. The film begins with its first picture; sound from before it is left out.
fn put(m: &mut Movie, zero: &mut Option<i64>, which: usize, s: Sample) -> Result<(), String> {
    let written = if s.data.is_empty() {
        Ok(())
    } else if s.flags & HEAD != 0 {
        m.config(which, &s.data)
    } else {
        if which == 0 {
            zero.get_or_insert(s.time_us);
        }
        zero.map_or(Ok(()), |zero| m.sample(which, &s.data, s.time_us - zero, s.flags & KEY != 0))
    };
    written.map_err(|e| format!("write: {e}"))
}

pub struct Video {
    c: Codecs,
    pub surface: V,
    ready: Option<Encoder>,
    running: Option<(Arc<AtomicBool>, JoinHandle<Option<Encoder>>)>,
}
impl Video {
    pub fn new(get: impl Fn(&CStr) -> V) -> Result<Video, String> {
        let c = Codecs::load(get)?;
        let mut surface = null_mut();
        // SAFETY: an out parameter
        check("encoder's surface", unsafe { (c.AMediaCodec_createPersistentInputSurface)(&mut surface) })?;
        // it gives the surface its size, which the camera asks for
        let ready = Some(Encoder::video(c, surface)?);
        Ok(Video { c, surface, ready, running: None })
    }
    /// From now on the surface's pictures are written down. Call it before the camera fills it.
    pub fn start(&mut self, take: Take, log: fn(&str)) -> Result<(), String> {
        self.stop();
        if let Some((_, t)) = self.running.take() {
            self.ready = t.join().ok().flatten();
        }
        let e = match self.ready.take() {
            Some(e) => e,
            None => Encoder::video(self.c, self.surface)?,
        };
        let (c, surface) = (self.c, self.surface as usize);
        let stop = Arc::new(AtomicBool::new(false));
        let end = stop.clone();
        let body = move || {
            let result = film(c, &e, &take, &end);
            drop(e);
            cam::tell(cam::Event::Video(take.touched, result));
            // the surface is never given back, so its address stays good
            Encoder::video(c, surface as V).map_err(|e| log(&format!("next encoder: {e}"))).ok()
        };
        self.running = Some((stop, std::thread::Builder::new().name("filming".into()).spawn(body).map_err(|e| e.to_string())?));
        Ok(())
    }
    /// The camera does not fill the surface any more: the film is finished in the background.
    pub fn stop(&self) {
        if let Some((stop, _)) = &self.running {
            stop.store(true, Relaxed);
        }
    }
    /// Makes the next encoder unless there is one. The surface keeps its size without: only the first is needed early.
    pub fn prepare(&mut self) -> Result<(), String> {
        if self.ready.is_none() && self.running.is_none() {
            self.ready = Some(Encoder::video(self.c, self.surface)?);
        }
        Ok(())
    }
    /// Waits for the film, and lets go of the encoder: it wakes up fifty times a second even without pictures.
    pub fn rest(&mut self) {
        self.finish();
        self.ready = None;
    }
    /// Waits for it.
    fn finish(&mut self) {
        self.stop();
        if let Some((_, t)) = self.running.take() {
            self.ready = t.join().ok().flatten();
        }
    }
}

/// Writes one film from its first picture to its end.
fn film(c: Codecs, e: &Encoder, take: &Take, end: &AtomicBool) -> Result<Done, String> {
    std::fs::create_dir_all(&take.dir).map_err(|e| e.to_string())?;
    let began = clock(0) / 1_000_000_000;
    let stamp = save::stamp(save::local(began));
    let part = take.dir.join(format!(".{stamp}.mp4.part"));
    let file = File::options().read(true).write(true).create(true).truncate(true).open(&part).map_err(|e| e.to_string())?;
    let _ = file.try_lock(); // `rescue` leaves a film alone that is still being written
    let about = [SIZE.0 as u32, SIZE.1 as u32, take.turn as u32, RATE as u32, began as u32];
    let mut m = Movie::new(file, about).map_err(|e| e.to_string())?;
    let mut d = Done { path: PathBuf::new(), frames: 0, bytes: 0, long: 0, delay: 0, mute: None, short: None };
    d.short = write_film(c, e, take, end, &mut m, &mut d).err();
    (d.frames, d.long) = (m.pictures(), m.long() * 1000);
    if d.frames == 0 {
        drop(m);
        let _ = std::fs::remove_file(&part); // this one file of ours, and there is no picture in it
        return Err(d.short.unwrap_or_else(|| "no picture was recorded".into()));
    }
    // whatever ended it, the pictures until then are a video. If even that fails, the file stays for `rescue`
    d.bytes = m.finish().map_err(|e| format!("{e}; the pictures wait in {}", part.display()))?;
    d.path = save::free_name(&take.dir, &stamp, "mp4");
    std::fs::rename(&part, &d.path).map_err(|e| e.to_string())?;
    Ok(d)
}
/// Videos that an earlier run could not finish, because it crashed, was ended or had no room left: they get their
/// index and their name now. Returns how many.
pub fn rescue(dir: &Path, log: fn(&str)) -> usize {
    let mut found = 0;
    for part in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path()) {
        let name = part.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let Some(stamp) = name.strip_prefix('.').and_then(|n| n.strip_suffix(".mp4.part")) else { continue };
        let Ok(file) = File::options().read(true).write(true).open(&part) else { continue };
        if file.try_lock().is_err() {
            continue; // a camera is writing it right now
        }
        match Movie::reopen(file).and_then(|mut m| if m.pictures() == 0 { Ok(0) } else { m.finish() }) {
            Ok(0) => {
                let _ = std::fs::remove_file(&part); // this one file of ours, and there is no picture in it
            }
            Ok(bytes) => {
                let path = save::free_name(dir, stamp, "mp4");
                match std::fs::rename(&part, &path) {
                    Ok(()) => found += 1,
                    Err(e) => log(&format!("{}: {e}", part.display())),
                }
                log(&format!("an unfinished video, {:.1} MB: {}", bytes as f64 / 1e6, path.display()));
            }
            Err(e) => log(&format!("{}: {e}", part.display())), // not written by this version: it stays as it is
        }
    }
    if found > 0 {
        cam::tell(cam::Event::Rescued);
    }
    found
}
fn write_film(c: Codecs, e: &Encoder, take: &Take, end: &AtomicBool, m: &mut Movie, d: &mut Done) -> Result<(), String> {
    let quiet = Arc::new(AtomicBool::new(false));
    let mut sound = Encoder::sound(c).and_then(|e| Ok((e, listen(take.sound, quiet.clone())?)));
    let mut waiting: VecDeque<(Vec<u8>, i64)> = VecDeque::new();
    let (mut ending, mut told, mut pictures_over, mut sound_over) = (0, false, false, false);
    let mut skew = None; // what to add to our clock to get the pictures'
    let (mut first, mut zero) = (0, None);
    while !(pictures_over && (sound_over || sound.is_err())) {
        if let (Err(why), None) = (&sound, &d.mute) {
            d.mute = Some(why.clone());
        }
        if !pictures_over {
            if let Some(s) = e.take(10_000) {
                if skew.is_none() && !s.data.is_empty() && s.flags & HEAD == 0 {
                    // the pictures' times count the time asleep, or not: whichever is nearer
                    let (awake, all) = (now() / 1000, clock(7) / 1000);
                    let k = if (s.time_us - awake).abs() < (s.time_us - all).abs() { 0 } else { all - awake };
                    skew = Some(k);
                    first = (s.time_us - k) * 1000;
                    d.delay = first - take.touched;
                    cam::tell(cam::Event::Filming);
                }
                pictures_over = s.flags & END != 0;
                put(m, &mut zero, 0, s)?;
            }
        }
        if let (Ok((e, heard)), Some(skew)) = (&sound, skew) {
            waiting.extend(heard.try_iter());
            while let Some((pcm, at)) = waiting.front() {
                if !e.feed(pcm, at + skew) {
                    break;
                }
                let over = pcm.is_empty();
                waiting.pop_front();
                if over {
                    break;
                }
            }
            while let Some(s) = e.take(if pictures_over { 10_000 } else { 0 }) {
                sound_over |= s.flags & END != 0;
                put(m, &mut zero, 1, s)?;
            }
        }
        if end.load(Relaxed) && ending == 0 {
            ending = now();
            quiet.store(true, Relaxed);
        }
        // the last pictures are still on their way through the camera
        if ending != 0 && !told && now() - ending > 250_000_000 {
            told = true;
            e.end();
        }
        if ending != 0 && now() - ending > 2_000_000_000 {
            break; // whatever is missing does not come any more
        }
        if sound
            .as_ref()
            .is_ok_and(|(_, heard)| !m.knows(1) && skew.is_some() && now() - first > 1_500_000_000 && heard.try_recv().is_err())
        {
            sound = Err("no sound arrived".into()); // pictures without sound are better than none
        }
    }
    quiet.store(true, Relaxed);
    Ok(())
}

#[repr(C)]
struct Spec {
    format: c_int,
    rate: u32,
    channels: u8,
}
#[repr(C)]
struct Buffers {
    most: u32,
    play: [u32; 3],
    piece: u32,
}
api!(Pulse {
    pa_simple_new(*const c_char, *const c_char, c_int, *const c_char, *const c_char, *const Spec, V, *const Buffers, *mut c_int) -> V;
    pa_simple_read(V, *mut c_void, usize, *mut c_int) -> c_int;
    pa_simple_get_latency(V, *mut c_int) -> u64;
    pa_simple_free(V);
});
/// The phone's second microphone has another job: in every recording it was 10 to 15 dB quieter. So the first one, which
/// comes as the left side, is heard on both.
fn both_sides(pcm: &mut [u8]) {
    pcm.chunks_exact_mut(4).for_each(|both| both.copy_within(0..2, 2));
}
/// Sound in chunks with the time (CLOCK_MONOTONIC in us) of their first sample; an empty one is the last.
fn listen(from: Sound, quiet: Arc<AtomicBool>) -> Result<Receiver<(Vec<u8>, i64)>, String> {
    const LENGTH: i64 = CHUNK as i64 / 4 * 1_000_000 / RATE as i64;
    let (tell, heard) = channel();
    if from == Sound::Silence {
        let body = move || {
            let mut t = now() / 1000;
            while !quiet.load(Relaxed) && tell.send((vec![0; CHUNK], t)).is_ok() {
                t += LENGTH;
                std::thread::sleep(std::time::Duration::from_micros((t - now() / 1000).max(0) as u64));
            }
            let _ = tell.send((vec![], t)); // the film may be over already
        };
        std::thread::Builder::new().name("silence".into()).spawn(body).map_err(|e| e.to_string())?;
        return Ok(heard);
    }
    let lib = Lib::open(c"libpulse-simple.so.0")?;
    let p = Pulse::load(|n| lib.sym(n))?;
    let body = move || {
        let spec = Spec { format: 3, rate: RATE as u32, channels: 2 }; // 16 bits, low byte first
        let buffers = Buffers { most: u32::MAX, play: [u32::MAX; 3], piece: CHUNK as u32 };
        let mut e = 0;
        // SAFETY: the texts end in zero, spec and buffers are live and as PulseAudio's headers say; 2 is recording
        let s = unsafe { (p.pa_simple_new)(null(), c"Camera".as_ptr(), 2, null(), c"Video".as_ptr(), &spec, null_mut(), &buffers, &mut e) };
        while !s.is_null() && !quiet.load(Relaxed) {
            let mut pcm = vec![0u8; CHUNK];
            // SAFETY: the stream is live, the chunk as long as it says
            let (read, behind) =
                unsafe { ((p.pa_simple_read)(s, pcm.as_mut_ptr() as _, CHUNK, &mut e), (p.pa_simple_get_latency)(s, &mut e)) };
            both_sides(&mut pcm);
            if read < 0 || tell.send((pcm, now() / 1000 - LENGTH - behind.min(500_000) as i64)).is_err() {
                break;
            }
        }
        let _ = tell.send((vec![], now() / 1000)); // the film may be over already
        if !s.is_null() {
            // SAFETY: ours, and not used any more
            unsafe { (p.pa_simple_free)(s) };
        }
    };
    std::thread::Builder::new().name("listening".into()).spawn(body).map_err(|e| e.to_string())?;
    Ok(heard)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unfinished_videos_are_found() {
        let dir = std::env::temp_dir().join(format!("camera-rescue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let about = [1920, 1080, 0, 48_000, 0];
        let mut m = Movie::new(File::create(dir.join(".20260101_000000.mp4.part")).unwrap(), about).unwrap();
        m.config(0, b"\0\0\0\x01\x67\x64\0\x32\0\0\0\x01\x68\xee").unwrap();
        m.sample(0, b"\0\0\0\x01\x65picture", 0, true).unwrap();
        drop(m); // the camera ended here
        drop(Movie::new(File::create(dir.join(".20260101_000001.mp4.part")).unwrap(), about).unwrap()); // before its first picture
        std::fs::write(dir.join(".other.mp4.part"), "somebody else's").unwrap();
        assert_eq!(rescue(&dir, |_| {}), 1);
        let mut left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, [".other.mp4.part", "20260101_000000.mp4"]);
        assert_eq!(rescue(&dir, |_| {}), 0);
        for f in left {
            std::fs::remove_file(dir.join(f)).unwrap();
        }
        std::fs::remove_dir(&dir).unwrap();
    }
    #[test]
    fn left_is_heard_on_both_sides() {
        let mut pcm = [1, 2, 3, 4, 5, 6, 7, 8];
        both_sides(&mut pcm);
        assert_eq!(pcm, [1, 2, 1, 2, 5, 6, 5, 6]);
    }
}
