//! The camera: Android's Camera2 (libcamera2ndk), called through libhybris. It lives on a thread of its own, so
//! nothing the driver does can hold up the picture on the screen or the shutter.
//!
//! One session does everything: it holds the preview, full size photos and the video encoder's input from the start,
//! so modes change without a pause. Only another lens means opening another camera.
use crate::save::Cut;
use crate::video::{self, Take, Video};
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use ui::sys::{clock, lock, ms, now, Lib, V};
use ui::{api, wake, Tex};

#[repr(C)]
struct Entry {
    tag: u32,
    ty: u8,
    count: u32,
    data: *const c_void,
}
#[repr(C)]
struct DeviceCalls(V, extern "C" fn(V, V), extern "C" fn(V, V, c_int));
#[repr(C)]
struct SessionCalls(V, [extern "C" fn(V, V); 3]);
#[repr(C)]
struct CaptureCalls {
    ctx: V,
    started: extern "C" fn(V, V, V, i64),
    progressed: extern "C" fn(V, V, V, V),
    completed: extern "C" fn(V, V, V, V),
    failed: extern "C" fn(V, V, V, V),
    sequence_done: extern "C" fn(V, V, c_int, i64),
    sequence_aborted: extern "C" fn(V, V, c_int),
    lost: extern "C" fn(V, V, V, V, i64),
}
#[repr(C)]
struct ImageListener(V, extern "C" fn(V, V));

api!(C2 {
    ACameraManager_create() -> V;
    ACameraManager_getCameraCharacteristics(V, *const c_char, *mut V) -> c_int;
    ACameraManager_openCamera(V, *const c_char, *const DeviceCalls, *mut V) -> c_int;
    ACameraMetadata_getConstEntry(V, u32, *mut Entry) -> c_int;
    ACameraMetadata_getTagFromName(V, *const c_char, *mut u32) -> c_int;
    ACameraMetadata_free(V);
    ACameraDevice_close(V) -> c_int;
    ACameraDevice_createCaptureRequest(V, c_int, *mut V) -> c_int;
    ACameraDevice_createCaptureSessionWithSessionParameters(V, V, V, *const SessionCalls, *mut V) -> c_int;
    ACaptureSessionOutputContainer_create(*mut V) -> c_int;
    ACaptureSessionOutputContainer_add(V, V) -> c_int;
    ACaptureSessionOutputContainer_free(V);
    ACaptureSessionOutput_create(V, *mut V) -> c_int;
    ACaptureSessionOutput_free(V);
    ACameraOutputTarget_create(V, *mut V) -> c_int;
    ACameraOutputTarget_free(V);
    ACaptureRequest_addTarget(V, V) -> c_int;
    ACaptureRequest_setEntry_u8(V, u32, u32, *const u8) -> c_int;
    ACaptureRequest_setEntry_i32(V, u32, u32, *const i32) -> c_int;
    ACaptureRequest_setEntry_i64(V, u32, u32, *const i64) -> c_int;
    ACaptureRequest_setEntry_float(V, u32, u32, *const f32) -> c_int;
    ACaptureRequest_setEntry_double(V, u32, u32, *const f64) -> c_int;
    ACaptureRequest_free(V);
    ACameraCaptureSession_setRepeatingRequest(V, *const CaptureCalls, c_int, *const V, *mut c_int) -> c_int;
    ACameraCaptureSession_capture(V, *const CaptureCalls, c_int, *const V, *mut c_int) -> c_int;
    ACameraCaptureSession_close(V);
});
api!(Media {
    AImageReader_newWithUsage(i32, i32, i32, u64, i32, *mut V) -> c_int;
    AImageReader_getWindow(V, *mut V) -> c_int;
    AImageReader_setImageListener(V, *const ImageListener) -> c_int;
    AImageReader_acquireNextImage(V, *mut V) -> c_int;
    AImageReader_acquireLatestImage(V, *mut V) -> c_int;
    AImageReader_delete(V);
    AImage_delete(V);
    AImage_getTimestamp(V, *mut i64) -> c_int;
    AImage_getPlaneData(V, c_int, *mut *const u8, *mut c_int) -> c_int;
    AImage_getHardwareBuffer(V, *mut V) -> c_int;
});

pub enum Order {
    Open(&'static CStr, Want),
    Want(Want),
    Shoot(Shot),
    /// Start a video.
    Film(Take),
    /// Finish it.
    Cut,
    Close,
    /// For tests: a driver that does not come back.
    Hang,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Flash {
    Auto,
    On,
    Off,
    /// Burns all the time, for videos.
    Light,
}
/// How the picture shall be. Changing it costs nothing but a frame.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Want {
    /// 1 to 4, the camera's own.
    pub zoom: f32,
    /// Focus and brightness go by this place in the stored picture, 0 to 1. None: the camera decides.
    pub spot: Option<[f32; 2]>,
    /// Brighter or darker, in half stops.
    pub ev: i32,
    pub flash: Flash,
    pub video: bool,
    pub look: Look,
    pub hand: Hand,
}
impl Want {
    pub const START: Want = Want { zoom: 1.0, spot: None, ev: 0, flash: Flash::Off, video: false, look: None, hand: Hand::AUTO };
}
/// What is set by hand; None is automatic.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Hand {
    pub iso: Option<i32>,
    /// Exposure in ns.
    pub time: Option<i64>,
    /// One of Android's white balance presets.
    pub white: Option<u8>,
    /// Focus in dioptres: 1 / distance in meters.
    pub focus: Option<f32>,
}
impl Hand {
    const AUTO: Hand = Hand { iso: None, time: None, white: None, focus: None };
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shot {
    /// CLOCK_MONOTONIC in ns: the finger.
    pub touched: i64,
    /// Quarters clockwise that the phone is turned away from upright.
    pub held: usize,
    pub cut: Cut,
    /// Degrees north, degrees east, meters: written into the photo.
    pub place: Option<[f64; 3]>,
    /// More than one: they become a night photo.
    pub frames: usize,
}
pub enum Event {
    /// The preview runs. Its frames are fetched with `Preview::newest` whenever the window is woken.
    Opened(Preview),
    /// The answer to every Close. The camera is free again: let go of the preview and all its frames.
    Closed,
    Photo(Photo),
    /// A photo that was asked for will not come.
    NoPhoto,
    /// The first picture of a video is there.
    Filming,
    /// What became of the video that this touch began.
    Video(i64, Result<video::Done, String>),
    /// A video that an earlier run could not finish is in the folder now.
    Rescued,
    Failed(Trouble),
}
pub struct Photo {
    pub jpeg: Vec<u8>,
    /// The other frames of a night photo.
    pub more: Vec<Vec<u8>>,
    pub shot: Shot,
    /// CLOCK_MONOTONIC in ns: the start of the exposure, the JPEG in memory.
    pub exposed: i64,
    pub arrived: i64,
}
pub enum Trouble {
    /// Another app has the camera or took it.
    Busy,
    /// With the technical reason, for the log.
    Broken(String),
}
/// How the driver treats noise and edges in photos: None leaves it to the driver.
pub type Look = Option<u8>;

static MEDIA: OnceLock<Media> = OnceLock::new();
static EVENTS: OnceLock<Sender<Event>> = OnceLock::new();
static ORDERS: OnceLock<Sender<Order>> = OnceLock::new();
/// Photos that have not come yet, oldest first: the camera delivers in order.
static ASKED: Mutex<VecDeque<Shot>> = Mutex::new(VecDeque::new());
/// Frames since the camera was opened.
static FRAMES: AtomicU32 = AtomicU32::new(0);
/// When to worry that no new frame has come (CLOCK_MONOTONIC in ns); 0: none is expected.
static WORRY: AtomicI64 = AtomicI64::new(0);
static WATCHER: OnceLock<std::thread::Thread> = OnceLock::new();
/// What the automatic exposure found: its state, ISO and time in ns. The keys are found by name when a camera opens.
static AE_STATE: AtomicU32 = AtomicU32::new(0);
pub static ISO: AtomicI64 = AtomicI64::new(0);
pub static TIME: AtomicI64 = AtomicI64::new(0);
static KEYS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
/// Pictures a second that a video was last asked to have.
static RATE: AtomicU32 = AtomicU32::new(30);
static METADATA: OnceLock<C2> = OnceLock::new();

pub fn tell(e: Event) {
    if let Some(s) = EVENTS.get() {
        let _ = s.send(e); // the window may be gone already
        wake();
    }
}
/// The automatic exposure has found what it looked for, or does not look.
pub fn settled() -> bool {
    matches!(AE_STATE.load(Relaxed), 2..=4)
}
pub fn waiting() -> usize {
    lock(&ASKED).len()
}
/// Pictures a second in a video, as the camera was last told.
pub fn rate() -> u32 {
    RATE.load(Relaxed)
}

// The driver calls these on threads of its own.
extern "C" fn taken_away(_: V, _: V) {
    give_up(Trouble::Busy)
}
extern "C" fn device_error(_: V, _: V, e: c_int) {
    give_up(if e == 1 || e == 2 { Trouble::Busy } else { Trouble::Broken(format!("device error {e}")) })
}
fn give_up(t: Trouble) {
    tell(Event::Failed(t));
    if let Some(o) = ORDERS.get() {
        let _ = o.send(Order::Close); // the camera's thread may be gone already
    }
}
extern "C" fn session_any(_: V, _: V) {}
extern "C" fn started(_: V, _: V, _: V, _: i64) {}
extern "C" fn capture_any(_: V, _: V, _: V, _: V) {}
extern "C" fn preview_result(_: V, _: V, _: V, result: V) {
    let Some(c) = METADATA.get() else { return };
    let number = |k: usize| {
        let mut e = Entry { tag: 0, ty: 0, count: 0, data: null() };
        // SAFETY: `result` is live during the call, and so is what the entry points to; 0 is u8, 1 is i32, 3 is i64
        unsafe {
            if (c.ACameraMetadata_getConstEntry)(result, KEYS[k].load(Relaxed), &mut e) != 0 || e.data.is_null() || e.count == 0 {
                return None;
            }
            Some(match e.ty {
                0 => *(e.data as *const u8) as i64,
                1 => *(e.data as *const i32) as i64,
                3 => *(e.data as *const i64),
                _ => return None,
            })
        }
    };
    if let Some(state) = number(0) {
        AE_STATE.store(state as u32, Relaxed);
        // 0 is an exposure by hand: not what the camera found
        if let (true, Some(iso), Some(time)) = (state != 0, number(1), number(2)) {
            ISO.store(iso, Relaxed);
            TIME.store(time, Relaxed);
        }
    }
}
/// The frame that pulled a trigger is through: from now on the states are those after it.
extern "C" fn pulled(a: V, b: V, c: V, result: V) {
    preview_result(a, b, c, result);
    PULLED.store(true, Relaxed);
}
static PULLED: AtomicBool = AtomicBool::new(false);
extern "C" fn sequence_done(_: V, _: V, _: c_int, _: i64) {}
extern "C" fn sequence_aborted(_: V, _: V, _: c_int) {}
extern "C" fn lost(_: V, _: V, _: V, _: V, _: i64) {}
extern "C" fn photo_failed(_: V, _: V, _: V, _: V) {
    no_photo()
}
fn no_photo() {
    let asked = lock(&ASKED).pop_front();
    if asked.is_some() {
        tell(Event::NoPhoto);
    }
}
extern "C" fn frame_there(_: V, _: V) {
    FRAMES.fetch_add(1, Relaxed);
    WORRY.store(now() + PATIENCE, Relaxed);
    wake();
}
extern "C" fn photo_there(_: V, reader: V) {
    let arrived = now();
    let Some(m) = MEDIA.get() else { return };
    let (mut i, mut p, mut n, mut t) = (null_mut(), null(), 0, 0);
    // SAFETY: `reader` is the live reader that calls us; the bytes are copied before the image goes back
    let jpeg = unsafe {
        if (m.AImageReader_acquireNextImage)(reader, &mut i) != 0 {
            return no_photo();
        }
        (m.AImage_getTimestamp)(i, &mut t);
        (m.AImage_getPlaneData)(i, 0, &mut p, &mut n);
        let jpeg = if p.is_null() { vec![] } else { std::slice::from_raw_parts(p, n.max(0) as usize).to_vec() };
        (m.AImage_delete)(i);
        jpeg
    };
    if !jpeg.starts_with(&[0xff, 0xd8]) {
        return no_photo();
    }
    let Some(shot) = lock(&ASKED).pop_front() else { return };
    // the sensor's clock is CLOCK_BOOTTIME
    tell(Event::Photo(Photo { jpeg, more: vec![], shot, exposed: t - (clock(7) - clock(1)), arrived }));
}
const fn calls(completed: extern "C" fn(V, V, V, V), failed: extern "C" fn(V, V, V, V)) -> CaptureCalls {
    CaptureCalls { ctx: null_mut(), started, progressed: capture_any, completed, failed, sequence_done, sequence_aborted, lost }
}
static PREVIEW_CALLS: CaptureCalls = calls(preview_result, capture_any);
static TRIGGER_CALLS: CaptureCalls = calls(pulled, capture_any);
static PHOTO_CALLS: CaptureCalls = calls(capture_any, photo_failed);
static DEVICE_CALLS: DeviceCalls = DeviceCalls(null_mut(), taken_away, device_error);
static SESSION_CALLS: SessionCalls = SessionCalls(null_mut(), [session_any; 3]);
static ON_FRAME: ImageListener = ImageListener(null_mut(), frame_there);
static ON_PHOTO: ImageListener = ImageListener(null_mut(), photo_there);
// SAFETY: constant tables of functions, their context pointers are null
unsafe impl Sync for CaptureCalls {}
// SAFETY: as above
unsafe impl Sync for DeviceCalls {}
// SAFETY: as above
unsafe impl Sync for SessionCalls {}
// SAFETY: as above
unsafe impl Sync for ImageListener {}

/// The running preview, for the drawing thread.
pub struct Preview {
    m: Media,
    reader: V,
    pub w: i32,
    pub h: i32,
    /// Quarters clockwise until the picture stands upright.
    pub turn: usize,
    pub mirror: bool,
    /// Of a photo, long side first.
    pub photo: (i32, i32),
    pub has_flash: bool,
    pub has_focus: bool,
    pub has_video: bool,
    /// The camera fills the same few buffers again and again; making a texture of one takes the driver a millisecond.
    known: HashMap<usize, Rc<Tex>>,
    /// Its frames cannot be shown, and that was said.
    blind: bool,
}
// SAFETY: an AImageReader may be used from any one thread at a time, and it moves to the drawing thread for good;
// its textures are only made there
unsafe impl Send for Preview {}
impl Preview {
    /// The newest frame that was not fetched before, as a picture without a copy.
    pub fn newest(&mut self) -> Option<Frame> {
        let mut image = null_mut();
        // SAFETY: the reader lives as long as self
        let e = unsafe { (self.m.AImageReader_acquireLatestImage)(self.reader, &mut image) };
        (e == 0 && !image.is_null()).then_some(())?;
        let tex = self.texture(image);
        if tex.is_none() {
            // SAFETY: nobody else has the image
            unsafe { (self.m.AImage_delete)(image) };
            if !std::mem::replace(&mut self.blind, true) {
                // a black picture without a word would be worse
                give_up(Trouble::Broken("the graphics driver's picture buffers look different: there is no live picture".into()));
            }
        }
        Some(Frame { m: self.m, tex: tex?, image })
    }
    fn texture(&mut self, image: V) -> Option<Rc<Tex>> {
        let mut hb = null_mut();
        // SAFETY: `image` was acquired just now. Its AHardwareBuffer is an Android GraphicBuffer, larger than 32
        // words; the ANativeWindowBuffer inside, which the graphics driver wants, starts with "_bfr"
        let native = unsafe {
            (self.m.AImage_getHardwareBuffer)(image, &mut hb);
            let words = if hb.is_null() { &[][..] } else { std::slice::from_raw_parts(hb as *const u32, 32) };
            words.iter().position(|&w| w == 0x5f62_6672).map(|at| (hb as *mut u32).add(at) as V)?
        };
        if let Some(t) = self.known.get(&(native as usize)) {
            return Some(t.clone());
        }
        if self.known.len() >= 16 {
            self.known.clear(); // the camera has changed its buffers
        }
        // SAFETY: the texture holds on to the buffer, so its address stays its own; the frame keeps the camera from
        // filling it until after its last use
        let t = Rc::new(unsafe { Tex::external(native, self.w, self.h) }.ok()?);
        self.known.insert(native as usize, t.clone());
        Some(t)
    }
}
impl Drop for Preview {
    fn drop(&mut self) {
        // SAFETY: the session that filled it is closed (see Event::Closed), its frames are gone (see Frame)
        unsafe { (self.m.AImageReader_delete)(self.reader) }
    }
}
/// A frame on loan from the camera. Keep it until two frames after it was last drawn, and not longer than its Preview.
pub struct Frame {
    m: Media,
    pub tex: Rc<Tex>,
    image: V,
}
impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: the image is ours and given back once
        unsafe { (self.m.AImage_delete)(self.image) }
    }
}

/// Starts the camera's thread. The returned channel has news once the camera's libraries are loaded, or will not be:
/// until then no other thread may load Android libraries, and opening a window does. Two at once crash now and then.
pub fn start(events: Sender<Event>, sender: Sender<Order>, orders: Receiver<Order>, log: fn(&str)) -> Receiver<()> {
    let (loaded, wait) = channel();
    let _ = (EVENTS.set(events), ORDERS.set(sender)); // set once, the program has one camera thread
    let body = move || {
        let e = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(orders, log, loaded))) {
            Ok(Ok(())) => return,
            Ok(Err(e)) => e,
            Err(_) => "the camera's thread stopped".into(),
        };
        tell(Event::Failed(Trouble::Broken(e)));
    };
    if let Err(e) = std::thread::Builder::new().name("driver calls".into()).spawn(body) {
        tell(Event::Failed(Trouble::Broken(format!("no thread for the camera: {e}"))));
    }
    // a driver that hangs does not come back from its call, so somebody else has to notice
    let watch = || loop {
        let worry = WORRY.load(Relaxed);
        if worry == 0 {
            std::thread::park(); // until a camera opens
            continue;
        }
        std::thread::sleep(Duration::from_millis(500));
        let worry = WORRY.load(Relaxed);
        if worry != 0 && now() > worry && WORRY.compare_exchange(worry, 0, Relaxed, Relaxed).is_ok() {
            tell(Event::Failed(Trouble::Broken("the camera stopped sending pictures".into())));
        }
    };
    if let Ok(t) = std::thread::Builder::new().name("watching".into()).spawn(watch) {
        let _ = WATCHER.set(t.thread().clone()); // without it a hang just looks like one
    }
    wait
}
/// The longest pause between two frames that is no reason to worry: opening a camera is the longest.
const PATIENCE: i64 = 6_000_000_000;

fn work(orders: Receiver<Order>, log: fn(&str), loaded: Sender<()>) -> Result<(), String> {
    let mut camera: Option<Camera> = None;
    let mut open: Option<Open> = None;
    for o in orders {
        match o {
            Order::Open(id, want) => {
                FRAMES.store(0, Relaxed);
                AE_STATE.store(0, Relaxed);
                WORRY.store(now() + PATIENCE, Relaxed);
                WATCHER.get().into_iter().for_each(std::thread::Thread::unpark);
                let c = match camera.take() {
                    Some(c) => camera.insert(c),
                    None => camera.insert(Camera::load(log)?),
                };
                let _ = loaded.send(()); // nobody listens the second time
                if open.is_none() {
                    match c.open(id, want) {
                        Ok((o, p)) => {
                            open = Some(o);
                            tell(Event::Opened(p));
                            // the first picture is still on its way
                            if let Some(Err(e)) = c.video.as_mut().map(Video::prepare) {
                                log(&format!("no encoder: {e}"));
                            }
                        }
                        Err(t) => {
                            WORRY.store(0, Relaxed);
                            tell(Event::Failed(t));
                        }
                    }
                }
            }
            Order::Want(want) => {
                if let (Some(o), Some(c)) = (&mut open, &camera) {
                    if let Err(Trouble::Broken(e)) = c.want(o, want) {
                        log(&e);
                    }
                }
            }
            Order::Shoot(shot) => {
                let shown = match (&open, &camera) {
                    (Some(o), Some(c)) => c.shoot(o, shot),
                    _ => Err(Trouble::Busy),
                };
                if shown.is_err() {
                    tell(Event::NoPhoto);
                }
            }
            Order::Film(take) => {
                let touched = take.touched;
                let started = match (&mut open, &mut camera) {
                    (Some(o), Some(c)) => c.film(o, take),
                    _ => Err("no camera".into()),
                };
                if let Err(e) = started {
                    tell(Event::Video(touched, Err(e)));
                }
            }
            Order::Cut => {
                if let (Some(o), Some(c)) = (&mut open, &mut camera) {
                    c.cut(o);
                }
            }
            Order::Close => {
                WORRY.store(0, Relaxed);
                if let (Some(mut o), Some(c)) = (open.take(), &mut camera) {
                    // photos already taken still come
                    let t = now();
                    while waiting() > 0 && now() - t < 2_000_000_000 {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    c.cut(&mut o);
                    c.close(o);
                    if let Some(v) = &mut c.video {
                        v.rest();
                    }
                    WORRY.store(0, Relaxed); // a frame may have come meanwhile
                }
                tell(Event::Closed); // also when it was closed already: whoever asked waits for it
            }
            Order::Hang => loop {
                std::thread::park();
            },
        }
    }
    Ok(())
}

/// An open camera.
struct Open {
    device: V,
    session: V,
    about: V,
    photo_reader: V,
    /// Where pictures go: the screen, a photo, the encoder (null without one).
    targets: [V; 3],
    want: Want,
    filming: bool,
    /// Quarters clockwise until the sensor's picture stands upright.
    turn: usize,
    front: bool,
    has_flash: bool,
    has_focus: bool,
    /// What was made for it, with the function that takes it back.
    parts: Vec<(unsafe extern "C" fn(V), V)>,
}
struct Camera {
    c: C2,
    m: Media,
    manager: V,
    video: Option<Video>,
    log: fn(&str),
}
/// A value for one of the camera's keys.
enum Set<'a> {
    Bytes(&'a [u8]),
    Ints(&'a [i32]),
    Longs(&'a [i64]),
    Floats(&'a [f32]),
}
impl Camera {
    fn load(log: fn(&str)) -> Result<Camera, String> {
        let t = now();
        let hybris = Lib::open(c"libhybris-common.so.1")?;
        let (open, sym) = (hybris.sym(c"android_dlopen"), hybris.sym(c"android_dlsym"));
        if open.is_null() || sym.is_null() {
            return Err("libhybris has no android_dlopen".into());
        }
        // SAFETY: the two functions have the signatures of dlopen and dlsym
        let (open, sym) = unsafe {
            (
                std::mem::transmute::<V, unsafe extern "C" fn(*const c_char, c_int) -> V>(open),
                std::mem::transmute::<V, unsafe extern "C" fn(V, *const c_char) -> V>(sym),
            )
        };
        let lib = |name: &CStr| {
            // SAFETY: a name that ends in zero
            let h = unsafe { open(name.as_ptr(), 2) };
            (!h.is_null()).then_some(h).ok_or_else(|| format!("{} is missing", name.to_string_lossy()))
        };
        // SAFETY: an open library and a name that ends in zero
        let get = |h: V, n: &CStr| unsafe { sym(h, n.as_ptr()) };
        // threads for the camera service's messages: without them no call ever comes back
        let init = get(lib(c"libbinder_ndk.so")?, c"ABinderProcess_startThreadPool");
        if init.is_null() {
            return Err("ABinderProcess_startThreadPool is missing".into());
        }
        // SAFETY: void ABinderProcess_startThreadPool(void)
        unsafe { std::mem::transmute::<V, unsafe extern "C" fn()>(init)() };
        let (camera, media) = (lib(c"libcamera2ndk.so")?, lib(c"libmediandk.so")?);
        let (c, m) = (C2::load(|n| get(camera, n))?, Media::load(|n| get(media, n))?);
        let _ = MEDIA.set(m); // the same table again when the thread starts anew
                              // SAFETY: no arguments
        let manager = unsafe { (c.ACameraManager_create)() };
        let _ = METADATA.set(c); // as above
        let t1 = now();
        let video = Video::new(|n| get(media, n)).map_err(|e| log(&format!("no videos: {e}"))).ok();
        log(&format!("camera libraries {:.0} ms, video encoder {:.0} ms", ms(t1 - t), ms(now() - t1)));
        Ok(Camera { c, m, manager, video, log })
    }

    /// The key's number; vendors may add keys, so they go by name.
    fn tag(&self, about: V, key: &str) -> Option<u32> {
        let (n, mut t) = (CString::new(key).ok()?, 0);
        // SAFETY: `about` is live metadata, the name ends in zero
        (unsafe { (self.c.ACameraMetadata_getTagFromName)(about, n.as_ptr(), &mut t) } == 0).then_some(t)
    }
    fn ints(&self, about: V, key: &str) -> Vec<i32> {
        let mut e = Entry { tag: 0, ty: 0, count: 0, data: null() };
        let Some(t) = self.tag(about, key) else { return vec![] };
        // SAFETY: the entry points into `about`, which is alive, and is copied here; type 0 is u8, 1 is i32
        unsafe {
            if (self.c.ACameraMetadata_getConstEntry)(about, t, &mut e) != 0 || e.data.is_null() {
                return vec![];
            }
            match e.ty {
                0 => std::slice::from_raw_parts(e.data as *const u8, e.count as usize).iter().map(|&b| b.into()).collect(),
                1 => std::slice::from_raw_parts(e.data as *const i32, e.count as usize).to_vec(),
                _ => vec![],
            }
        }
    }

    fn open(&self, id: &CStr, want: Want) -> Result<(Open, Preview), Trouble> {
        let t0 = now();
        let mut about = null_mut();
        // SAFETY: the manager is live, the id ends in zero
        check("getCameraCharacteristics", unsafe {
            (self.c.ACameraManager_getCameraCharacteristics)(self.manager, id.as_ptr(), &mut about)
        })?;
        let first = |key| self.ints(about, key).first().copied();
        let mut o = Open {
            device: null_mut(),
            session: null_mut(),
            about,
            photo_reader: null_mut(),
            targets: [null_mut(); 3],
            want,
            filming: false,
            turn: first("android.sensor.orientation").unwrap_or(90) as usize / 90 % 4,
            front: first("android.lens.facing") == Some(0),
            has_flash: first("android.flash.info.available") == Some(1),
            has_focus: self.ints(about, "android.control.afAvailableModes").contains(&1),
            parts: vec![(self.c.ACameraMetadata_free, about)],
        };
        let mut preview = null_mut();
        match self.set_up(id, &mut o, &mut preview) {
            Ok(photo) => {
                (self.log)(&format!("camera {} open {:.0} ms", id.to_string_lossy(), ms(now() - t0)));
                let p = Preview {
                    m: self.m,
                    reader: preview,
                    w: PREVIEW.0,
                    h: PREVIEW.1,
                    turn: o.turn,
                    mirror: o.front,
                    photo,
                    has_flash: o.has_flash,
                    has_focus: o.has_focus,
                    has_video: self.video.is_some(),
                    known: HashMap::new(),
                    blind: false,
                };
                Ok((o, p))
            }
            Err(t) => {
                self.close(o);
                if !preview.is_null() {
                    // SAFETY: nobody uses it, the device is closed
                    unsafe { (self.m.AImageReader_delete)(preview) };
                }
                Err(t)
            }
        }
    }
    /// Returns the photos' size.
    fn set_up(&self, id: &CStr, o: &mut Open, preview: &mut V) -> Result<(i32, i32), Trouble> {
        let c = &self.c;
        let sizes = self.ints(o.about, "android.scaler.availableStreamConfigurations");
        let size = photo_size(&sizes).ok_or(Trouble::Broken("no JPEG size".into()))?;
        for (to, key) in KEYS.iter().zip(["android.control.aeState", "android.sensor.sensitivity", "android.sensor.exposureTime"]) {
            to.store(self.tag(o.about, key).unwrap_or(0), Relaxed);
        }
        // SAFETY: every object handed on was made by the call before it and checked; the call tables are static;
        // what is in `o.parts` outlives the session
        unsafe {
            let reader = |(w, h): (i32, i32), format, usage, n, listener: &'static ImageListener, out: &mut V| {
                check("AImageReader", (self.m.AImageReader_newWithUsage)(w, h, format, usage, n, out))?;
                (self.m.AImageReader_setImageListener)(*out, listener);
                let mut window = null_mut();
                check("getWindow", (self.m.AImageReader_getWindow)(*out, &mut window)).map(|_| window)
            };
            // six frames: one on the screen, two on their way out of it, one fresh, two for the camera to fill
            let shown = reader(PREVIEW, 0x22, 1 << 8, 6, &ON_FRAME, preview)?;
            let kept = reader(size, 0x100, 3, 4, &ON_PHOTO, &mut o.photo_reader)?;
            let filmed = self.video.as_ref().map_or(null_mut(), |v| v.surface);
            check("openCamera", (c.ACameraManager_openCamera)(self.manager, id.as_ptr(), &DEVICE_CALLS, &mut o.device))?;

            let mut outputs = null_mut();
            (c.ACaptureSessionOutputContainer_create)(&mut outputs);
            for (window, target) in [shown, kept, filmed].into_iter().zip(&mut o.targets).filter(|(w, _)| !w.is_null()) {
                let mut output = null_mut();
                check("output", (c.ACaptureSessionOutput_create)(window, &mut output))?;
                o.parts.push((c.ACaptureSessionOutput_free, output));
                check("output", (c.ACaptureSessionOutputContainer_add)(outputs, output))?;
                check("target", (c.ACameraOutputTarget_create)(window, target))?;
                o.parts.push((c.ACameraOutputTarget_free, *target));
            }
            o.parts.push((c.ACaptureSessionOutputContainer_free, outputs));

            let start = self.request(o, WATCH, &o.want.hand)?;
            let t = now();
            let made =
                (c.ACameraDevice_createCaptureSessionWithSessionParameters)(o.device, outputs, start, &SESSION_CALLS, &mut o.session);
            (c.ACaptureRequest_free)(start);
            check("session", made)?;
            (self.log)(&format!("camera session {:.0} ms", ms(now() - t)));
        }
        self.watch(o)?;
        Ok(size)
    }
    /// A request made for what is wanted now. It is the caller's to free.
    fn request(&self, o: &Open, template: c_int, hand: &Hand) -> Result<V, Trouble> {
        let mut r = null_mut();
        // SAFETY: the device is open
        check("request", unsafe { (self.c.ACameraDevice_createCaptureRequest)(o.device, template, &mut r) })?;
        let set = |key: &str, v: Set| {
            let Some(t) = self.tag(o.about, key) else { return };
            // SAFETY: request and values are live, and as many as it says
            unsafe {
                match v {
                    Set::Bytes(v) => (self.c.ACaptureRequest_setEntry_u8)(r, t, v.len() as u32, v.as_ptr()),
                    Set::Ints(v) => (self.c.ACaptureRequest_setEntry_i32)(r, t, v.len() as u32, v.as_ptr()),
                    Set::Longs(v) => (self.c.ACaptureRequest_setEntry_i64)(r, t, v.len() as u32, v.as_ptr()),
                    Set::Floats(v) => (self.c.ACaptureRequest_setEntry_float)(r, t, v.len() as u32, v.as_ptr()),
                }
            };
        };
        let (w, photo) = (&o.want, template == PHOTO);
        set("android.control.zoomRatio", Set::Floats(&[w.zoom]));
        set("android.control.aeExposureCompensation", Set::Ints(&[w.ev]));
        if let Some(spot) = w.spot {
            let area = self.ints(o.about, "android.sensor.info.activeArraySize");
            if let [left, top, width, height] = area[..] {
                let region = spot_region(spot, [left, top, width, height]);
                set("android.control.aeRegions", Set::Ints(&region));
                if o.has_focus {
                    set("android.control.afRegions", Set::Ints(&region));
                }
            }
        }
        if let (Some(focus), true) = (hand.focus, o.has_focus) {
            set("android.control.afMode", Set::Bytes(&[0]));
            set("android.lens.focusDistance", Set::Floats(&[focus]));
        } else if o.has_focus {
            // on a spot: once and then it stays; otherwise all the time, gently in a video
            let mode = if w.spot.is_some() { 1 } else { 4 - w.video as u8 };
            set("android.control.afMode", Set::Bytes(&[mode]));
        }
        if let Some(white) = hand.white {
            set("android.control.awbMode", Set::Bytes(&[white]));
        }
        let mut exposure = 1;
        if let Some((iso, time)) = by_hand(hand, ISO.load(Relaxed), TIME.load(Relaxed), photo) {
            exposure = 0;
            set("android.sensor.sensitivity", Set::Ints(&[iso]));
            set("android.sensor.exposureTime", Set::Longs(&[time]));
            set("android.sensor.frameDuration", Set::Longs(&[time.max(33_333_333)]));
        } else if o.has_flash && matches!(w.flash, Flash::Auto | Flash::On) {
            exposure = if w.flash == Flash::Auto { 2 } else { 3 };
        }
        set("android.control.aeMode", Set::Bytes(&[exposure]));
        set("android.flash.mode", Set::Bytes(&[if o.has_flash && w.flash == Flash::Light { 2 } else { 0 }]));
        if w.video {
            // a steady rate; in dim light the slower one, or the film would be dark
            let fps = if TIME.load(Relaxed) > 34_000_000 { 24 } else { 30 };
            set("android.control.aeTargetFpsRange", Set::Ints(&[fps, fps]));
            RATE.store(fps as u32, Relaxed);
        }
        if photo {
            set("android.jpeg.quality", Set::Bytes(&[95]));
            set("android.jpeg.thumbnailSize", Set::Ints(&[192, 144]));
            if let Some(look) = w.look {
                set("android.noiseReduction.mode", Set::Bytes(&[look]));
                set("android.edge.mode", Set::Bytes(&[look]));
            }
        }
        Ok(r)
    }
    /// Sends one request with these of `o.targets`, `times` times or (0) again and again, and frees it.
    fn send(&self, o: &Open, r: V, targets: &[usize], times: usize, calls: &'static CaptureCalls) -> Result<(), Trouble> {
        // SAFETY: session, request and targets are live; the session keeps what it needs of a request
        unsafe {
            for &t in targets.iter().filter(|&&t| !o.targets[t].is_null()) {
                (self.c.ACaptureRequest_addTarget)(r, o.targets[t]);
            }
            let go = if times == 0 { self.c.ACameraCaptureSession_setRepeatingRequest } else { self.c.ACameraCaptureSession_capture };
            let all = vec![r; times.max(1)];
            let e = go(o.session, calls, all.len() as c_int, all.as_ptr(), null_mut());
            (self.c.ACaptureRequest_free)(r);
            check("capture", e)
        }
    }
    /// The live picture, and the encoder's if a video runs.
    fn watch(&self, o: &Open) -> Result<(), Trouble> {
        let r = self.request(o, if o.want.video { FILM } else { WATCH }, &o.want.hand)?;
        self.send(o, r, if o.filming { &[0, 2] } else { &[0] }, 0, &PREVIEW_CALLS)
    }
    /// One frame of the live picture that also pulls a trigger.
    fn pull(&self, o: &Open, trigger: &str) -> Result<(), Trouble> {
        let r = self.request(o, if o.want.video { FILM } else { WATCH }, &o.want.hand)?;
        if let Some(t) = self.tag(o.about, trigger) {
            // SAFETY: the request is live; 1 is start
            unsafe { (self.c.ACaptureRequest_setEntry_u8)(r, t, 1, &1) };
        }
        self.send(o, r, if o.filming { &[0, 2] } else { &[0] }, 1, &TRIGGER_CALLS)
    }
    fn want(&self, o: &mut Open, want: Want) -> Result<(), Trouble> {
        let was = std::mem::replace(&mut o.want, want);
        self.watch(o)?;
        if want.spot.is_some() && want.spot != was.spot && o.has_focus && want.hand.focus.is_none() {
            self.pull(o, "android.control.afTrigger")?;
        }
        Ok(())
    }
    fn shoot(&self, o: &Open, shot: Shot) -> Result<(), Trouble> {
        let by_hand = o.want.hand.iso.is_some() && o.want.hand.time.is_some();
        let dark = AE_STATE.load(Relaxed) == 4;
        let night = shot.frames > 1;
        if o.has_flash && !by_hand && !o.filming && !night && (o.want.flash == Flash::On || o.want.flash == Flash::Auto && dark) {
            // a short flash to measure by, then the real one
            PULLED.store(false, Relaxed);
            self.pull(o, "android.control.aePrecaptureTrigger")?;
            let t = now();
            let wait = |most: f64, until: &dyn Fn() -> bool| {
                while !until() && ms(now() - t) < most {
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            // in the dark a frame takes a twentieth of a second, and half a dozen are on their way at any time
            wait(1000.0, &|| PULLED.load(Relaxed));
            let through = ms(now() - t);
            wait(through + 150.0, &|| AE_STATE.load(Relaxed) == 5); // it may begin a frame later
            wait(2000.0, &|| AE_STATE.load(Relaxed) != 5);
            let (state, iso) = (AE_STATE.load(Relaxed), ISO.load(Relaxed));
            (self.log)(&format!("flash measured in {:.0} ms: state {state}, ISO {iso}, {:.1} ms", ms(now() - t), ms(TIME.load(Relaxed))));
        }
        let hand = if night { night_exposure(ISO.load(Relaxed), TIME.load(Relaxed)) } else { o.want.hand };
        let r = self.request(o, PHOTO, &hand)?;
        let turn = if o.front { o.turn + 4 - shot.held } else { o.turn + shot.held } % 4;
        if let Some(t) = self.tag(o.about, "android.jpeg.orientation") {
            // SAFETY: the request is live
            unsafe { (self.c.ACaptureRequest_setEntry_i32)(r, t, 1, &(turn as i32 * 90)) };
        }
        if let (Some(at), Some(t)) = (shot.place, self.tag(o.about, "android.jpeg.gpsCoordinates")) {
            // SAFETY: the request is live, `at` holds three numbers
            unsafe { (self.c.ACaptureRequest_setEntry_double)(r, t, 3, at.as_ptr()) };
            // a place without its time makes the phone's camera service crash while it writes the photo
            let utc = std::time::SystemTime::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs() as i64);
            if let Some(t) = self.tag(o.about, "android.jpeg.gpsTimestamp") {
                // SAFETY: the request is live
                unsafe { (self.c.ACaptureRequest_setEntry_i64)(r, t, 1, &utc) };
            }
        }
        lock(&ASKED).extend(std::iter::repeat_n(shot, shot.frames));
        // the long burst of a night photo is seen on the screen as well
        let sent = self.send(o, r, if night { &[0, 1] } else { &[1] }, shot.frames, &PHOTO_CALLS);
        if sent.is_err() {
            let mut asked = lock(&ASKED);
            let left = asked.len().saturating_sub(shot.frames);
            asked.truncate(left);
        }
        sent
    }
    fn film(&mut self, o: &mut Open, mut take: Take) -> Result<(), String> {
        let v = self.video.as_mut().ok_or("no encoder")?;
        // the video's turn counts from the sensor, the phone's from upright
        let held = take.turn as usize;
        take.turn = (if o.front { o.turn + 4 - held } else { o.turn + held } % 4 * 90) as i32;
        v.start(take, self.log)?;
        o.filming = true;
        self.watch(o).map_err(|t| {
            o.filming = false;
            match t {
                Trouble::Busy => "another app has the camera".into(),
                Trouble::Broken(e) => e,
            }
        })
    }
    fn cut(&mut self, o: &mut Open) {
        if std::mem::take(&mut o.filming) {
            let _ = self.watch(o); // if that fails, closing the camera ends it
            if let Some(v) = &self.video {
                v.stop();
            }
        }
    }
    fn close(&self, o: Open) {
        let t = now();
        // SAFETY: each is closed or freed once, the session before its device and both before their parts
        unsafe {
            if !o.session.is_null() {
                (self.c.ACameraCaptureSession_close)(o.session);
            }
            if !o.device.is_null() {
                (self.c.ACameraDevice_close)(o.device);
            }
            for (free, part) in o.parts.into_iter().rev() {
                free(part);
            }
            if !o.photo_reader.is_null() {
                (self.m.AImageReader_delete)(o.photo_reader);
            }
        }
        while lock(&ASKED).pop_front().is_some() {
            tell(Event::NoPhoto);
        }
        let (iso, time) = (ISO.load(Relaxed), ms(TIME.load(Relaxed)));
        (self.log)(&format!("camera closed {:.0} ms; the light was ISO {iso} and {time:.1} ms", ms(now() - t)));
    }
}
/// Android's kinds of request: for the live picture, for a photo, for a video.
const WATCH: c_int = 1;
const PHOTO: c_int = 2;
const FILM: c_int = 3;
/// One to one on the screen's 1032 pixels, nearly.
const PREVIEW: (i32, i32) = (1440, 1080);

fn check(what: &str, e: c_int) -> Result<(), Trouble> {
    match e {
        0 => Ok(()),
        -10_010 | -10_011 => Err(Trouble::Busy),
        e => Err(Trouble::Broken(format!("{what}: {e}"))),
    }
}
/// The largest 4:3 JPEG that is not blown up beyond what the sensors really see (12.6 megapixels).
/// `all` holds format, width, height, direction, over and over.
fn photo_size(all: &[i32]) -> Option<(i32, i32)> {
    all.chunks_exact(4).filter(|s| s[0] == 0x100 && s[3] == 0 && s[1] * 3 == s[2] * 4 && s[1] <= 4096).map(|s| (s[1], s[2])).max()
}

/// A tenth of the picture's width around the spot, with full weight. `area` is left, top, width, height.
fn spot_region([x, y]: [f32; 2], [left, top, w, h]: [i32; 4]) -> [i32; 5] {
    let r = w / 20;
    let (cx, cy) = ((x * w as f32) as i32, (y * h as f32) as i32);
    let (cx, cy) = (cx.clamp(r, (w - r).max(r)), cy.clamp(r, (h - r).max(r)));
    [left + cx - r, top + cy - r, left + cx + r, top + cy + r, 1000]
}
/// ISO and time for an exposure by hand. With one of them set the other follows from what the camera has measured, so
/// that the photo is as bright as the live picture, which then stays automatic. None: all automatic.
fn by_hand(hand: &Hand, iso: i64, time: i64, photo: bool) -> Option<(i32, i64)> {
    let light = iso * time;
    match (hand.iso, hand.time) {
        (Some(i), Some(t)) if photo => Some((i, t)),
        // the live picture stays fluent: less time and more ISO
        (Some(i), Some(t)) => {
            let short = t.min(66_000_000);
            Some(((i as i64 * t / short).min(19_200) as i32, short))
        }
        (Some(i), None) if photo && light > 0 => Some((i, (light / i as i64).clamp(100_000, LONGEST))),
        (None, Some(t)) if photo && light > 0 => Some(((light / t).clamp(100, 19_200) as i32, t)),
        _ => None,
    }
}
/// For the frames of a night photo: as bright as the live picture, with as much time as a hand holds still.
fn night_exposure(iso: i64, time: i64) -> Hand {
    const STILL: i64 = 83_000_000;
    let light = iso * time;
    if light == 0 {
        return Hand::AUTO; // nothing measured yet
    }
    let time = (light / 100).clamp(100_000, STILL);
    Hand { iso: Some((light / time).clamp(100, 19_200) as i32), time: Some(time), ..Hand::AUTO }
}
/// 16 s are promised, but a counter in the sensor's driver overflows at 0.68 s.
pub const LONGEST: i64 = 500_000_000;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exposure_by_hand() {
        let hand = |iso, time| Hand { iso, time, ..Default::default() };
        assert_eq!(by_hand(&hand(None, None), 400, 10_000_000, true), None);
        assert_eq!(by_hand(&hand(Some(100), None), 400, 10_000_000, true), Some((100, 40_000_000)));
        assert_eq!(by_hand(&hand(Some(100), None), 400, 10_000_000, false), None);
        assert_eq!(by_hand(&hand(None, Some(1_000_000)), 400, 10_000_000, true), Some((4000, 1_000_000)));
        assert_eq!(by_hand(&hand(Some(100), None), 6000, 50_000_000, true), Some((100, LONGEST)));
        assert_eq!(by_hand(&hand(Some(100), Some(132_000_000)), 1, 1, false), Some((200, 66_000_000)));
        assert_eq!(by_hand(&hand(Some(100), Some(132_000_000)), 1, 1, true), Some((100, 132_000_000)));
        assert_eq!(by_hand(&hand(Some(100), None), 0, 0, true), None); // nothing measured yet
    }
    #[test]
    fn night_frames() {
        let of = |iso, time| night_exposure(iso, time);
        assert_eq!((of(12_000, 50_000_000).iso, of(12_000, 50_000_000).time), (Some(7228), Some(83_000_000)));
        assert_eq!((of(100, 1_000_000).iso, of(100, 1_000_000).time), (Some(100), Some(1_000_000)));
        assert_eq!(of(0, 0), Hand::AUTO);
    }
    #[test]
    fn spot_stays_inside() {
        assert_eq!(spot_region([0.5, 0.5], [0, 0, 4000, 3000]), [1800, 1300, 2200, 1700, 1000]);
        assert_eq!(spot_region([0.0, 1.0], [8, 4, 4000, 3000]), [8, 4 + 2600, 408, 3004, 1000]);
    }
    #[test]
    fn photo_sizes() {
        let main = [
            0x20, 4096, 3072, 0, 0x100, 8192, 6144, 0, 0x100, 4096, 3072, 0, 0x100, 4096, 2304, 0, 0x100, 4032, 3024, 0, 0x100, 4096, 3072,
            1,
        ];
        assert_eq!(photo_size(&main), Some((4096, 3072)));
        assert_eq!(photo_size(&[0x100, 6560, 4928, 0, 0x100, 3264, 2448, 0]), Some((3264, 2448)));
        assert_eq!(photo_size(&[]), None);
    }
}
