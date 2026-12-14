//! A camera for Sailfish OS: the picture is there at once, the photo is taken when the finger lands, and saving
//! happens in the background.
//!
//!   camera                     photos go to ~/Pictures/Camera
//!   --out DIR                  photos go there instead
//!                              (videos go to ~/Videos/Camera, or there as well)
//!   --front                    starts with the camera on the screen's side
//!   --zoom 0.7..8              below 1 is the ultrawide lens
//!   --mode video|photo|night|pro
//!   --service                  waits without a window for calls from the home screen (service.rs)
//!   --size 4:3|16:9|1:1        of photos
//!   --grid, --more             shows it, or the second row of buttons
//!   --look best|fast|off       noise reduction and sharpening of photos; without it the driver decides
//!   --light                    the video light burns from the start
//!   --log                      says what happens and when
//!   --for SECONDS              closes by itself
//!   --window SECONDS           closes only the window then, which --service outlives
//!   --profile FILE             with the cargo feature `profile`: where the processor's time went
//!
//! For tests and pictures, only in a build with the cargo feature `tests`, which the package is made without:
//!   --held 0..3                quarters clockwise the phone is turned, instead of asking its sensor
//!   --pattern [FILE.jpg]       a picture instead of the camera, for pictures of the interface
//!   --shot FILE.ppm            writes the screen after a second; never with the camera's own picture
//!   --press                    with --shot: as if the shutter had been pressed just before
//!   --bench                    measures, takes 25 photos, deletes them again (--keep keeps them), closes
//!   --no-flash, --no-sound     the flash never burns; videos get silence instead of the microphone
//!   --place N,E,HEIGHT         as if the phone had found itself there
//!   --film SECONDS             records a video that long by itself
//!   --measure                  the times of every frame, at the end
//!   --hang                     as if the camera's driver did not come back any more
//!   --full SECONDS             as if the storage was full that long after the window opened
//!   --script 'tap X Y; ...'    fingers and pictures as in ui::script; `busy`: another app has the camera; `lock`: the
//!                              phone is locked; `key 115`: a volume key goes down, `key 115 up`: it comes up
mod app;
mod bench;
mod bus;
mod cam;
mod film;
mod night;
mod phone;
mod qr;
mod roll;
mod save;
mod service;
mod settings;
mod video;
mod view;

use app::{Camera, Lines, Mode};
use cam::{Order, Trouble};
use roll::Places;
use service::Ask;
use std::ffi::{c_char, c_int, CString};
use std::path::{Path, PathBuf};
use std::ptr::null;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;
use ui::sys::{leave, ms, now};
use ui::Tex;

static START: AtomicI64 = AtomicI64::new(0);
static LOG: AtomicBool = AtomicBool::new(false);
/// The user has opened the camera.
static SHOWN: AtomicBool = AtomicBool::new(false);
fn log(what: &str) {
    if LOG.load(Relaxed) {
        eprintln!("[{:7.1}] {what}", ms(now() - START.load(Relaxed)));
    }
}

#[derive(Clone)]
pub struct Options {
    pub out: PathBuf,
    pub videos: PathBuf,
    /// Where the viewer finds everything.
    pub places: Places,
    pub front: bool,
    pub zoom: f32,
    pub mode: Mode,
    pub size: Option<usize>,
    pub grid: bool,
    pub more: bool,
    pub look: cam::Look,
    pub held: Option<usize>,
    pattern: Option<Option<PathBuf>>,
    pub bench: bool,
    pub keep: bool,
    pub until: Option<i64>,
    pub window: Option<i64>,
    /// Started again after the camera's driver took the program down.
    pub failed: bool,
    service: bool,
    profile: Option<PathBuf>,
    pub shot: Option<PathBuf>,
    pub press: bool,
    pub no_flash: bool,
    pub light: bool,
    pub no_sound: bool,
    pub film: Option<i64>,
    pub measure: bool,
    pub hang: bool,
    pub full: Option<i64>,
    pub script: Option<String>,
}
fn options() -> Result<Options, String> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?);
    let mut o = Options {
        out: home.join("Pictures/Camera"),
        videos: home.join("Videos/Camera"),
        places: Places {
            folders: vec![home.join("Pictures/Camera"), home.join("Videos/Camera")],
            albums: home.join(".local/share/gallery/albums"),
            cache: home.join(".cache/gallery"),
        },
        front: false,
        zoom: 1.0,
        mode: Mode::Photo,
        size: None,
        grid: false,
        more: false,
        look: None,
        held: None,
        pattern: None,
        bench: false,
        keep: false,
        until: None,
        window: None,
        failed: false,
        service: false,
        profile: None,
        shot: None,
        press: false,
        no_flash: false,
        light: false,
        no_sound: false,
        film: None,
        measure: false,
        hang: false,
        full: None,
        script: None,
    };
    let mut a = std::env::args().skip(1).peekable();
    while let Some(k) = a.next() {
        let mut value = || a.next_if(|v| !v.starts_with("--"));
        match k.as_str() {
            "--out" => {
                o.out = value().ok_or("--out needs a folder")?.into();
                o.videos = o.out.clone();
                let own = o.out.join(".gallery");
                o.places = Places { folders: vec![o.out.clone()], albums: own.join("albums"), cache: own };
            }
            "--front" => o.front = true,
            "--zoom" => {
                o.zoom = value().and_then(|v| v.parse::<f32>().ok()).filter(|z| (0.7..=8.0).contains(z)).ok_or("--zoom is 0.7 to 8")?
            }
            "--mode" => {
                let v = value().unwrap_or_default();
                o.mode = app::MODES.iter().find(|m| m.1.eq_ignore_ascii_case(&v)).ok_or("--mode is video, photo, night or pro")?.0;
            }
            "--size" => {
                let v = value().unwrap_or_default();
                o.size = Some(app::SIZES.iter().position(|s| s.0 == v).ok_or("--size is 4:3, 16:9 or 1:1")?);
            }
            "--grid" => o.grid = true,
            "--more" => o.more = true,
            "--light" => o.light = true,
            "--look" => {
                o.look = match value().as_deref() {
                    Some("off") => Some(0),
                    Some("fast") => Some(1),
                    Some("best") => Some(2),
                    _ => return Err("--look is best, fast or off".into()),
                }
            }
            "--for" => o.until = Some(value().and_then(|v| v.parse::<i64>().ok()).ok_or("--for needs seconds")? * 1_000_000_000 + now()),
            "--window" => o.window = Some(value().and_then(|v| v.parse::<i64>().ok()).ok_or("--window needs seconds")? * 1_000_000_000),
            "--profile" => o.profile = Some(value().ok_or("--profile needs a file")?.into()),
            "--log" => LOG.store(true, Relaxed),
            "--failed" => o.failed = true,
            "--service" => o.service = true,
            other => {
                if !test_option(other, &mut value, &mut o, &home)? {
                    return Err(format!("{other}? See the top of src/main.rs"));
                }
            }
        }
    }
    if o.shot.is_some() && o.pattern.is_none() && !o.failed {
        return Err("--shot only with --pattern: what the camera sees stays here".into());
    }
    o.service &= !o.failed; // a crash is told at once, in a window
    o.film = o.film.filter(|_| !o.failed); // and nothing is recorded a second time
    Ok(o)
}

/// The switches for tests and pictures. `true`: it was one of them.
#[cfg(feature = "tests")]
fn test_option(k: &str, value: &mut dyn FnMut() -> Option<String>, o: &mut Options, home: &Path) -> Result<bool, String> {
    match k {
        "--held" => o.held = Some(value().and_then(|v| v.parse().ok()).filter(|&v| v < 4).ok_or("--held is 0 to 3")?),
        "--no-flash" => o.no_flash = true,
        "--no-sound" => o.no_sound = true,
        "--film" => o.film = Some(value().and_then(|v| v.parse().ok()).ok_or("--film needs seconds")?),
        "--measure" => o.measure = true,
        "--hang" => o.hang = true,
        "--full" => o.full = Some(value().and_then(|v| v.parse().ok()).ok_or("--full needs seconds")?),
        "--pattern" => o.pattern = Some(value().map(PathBuf::from)),
        "--bench" => {
            (o.bench, o.no_flash, o.no_sound, o.out) = (true, true, true, home.join("camera/test"));
            LOG.store(true, Relaxed);
        }
        "--shot" => o.shot = Some(value().ok_or("--shot needs a file")?.into()),
        "--script" => o.script = Some(value().ok_or("--script needs its steps")?),
        "--press" => o.press = true,
        "--keep" => o.keep = true,
        "--place" => {
            let at = value().unwrap_or_default().split(',').map(str::parse).collect::<Result<Vec<f64>, _>>().unwrap_or_default();
            phone::pretend(at.try_into().map_err(|_| "--place is north,east,height")?);
        }
        _ => return Ok(false),
    }
    Ok(true)
}
#[cfg(not(feature = "tests"))]
fn test_option(_: &str, _: &mut dyn FnMut() -> Option<String>, _: &mut Options, _: &Path) -> Result<bool, String> {
    Ok(false)
}

fn pattern(file: Option<PathBuf>) -> Result<Tex, String> {
    let Some(file) = file else {
        // squares that get lighter to the right and bluer to the bottom
        let px = (0..300 * 400).flat_map(|i| {
            let (x, y) = (i % 300 / 50, i / 300 / 50);
            let k = 40 + 25 * x + 30 * ((x + y) % 2);
            [k as u8, (k * 3 / 4) as u8, (60 + 24 * y) as u8, 255]
        });
        return Ok(Tex::rgba(300, 400, &px.collect::<Vec<u8>>()));
    };
    let item = library::index::Item { path: file, ..Default::default() };
    let px = library::decode::fit(&item, (1032, 1376)).map_err(|e| format!("{}: {e}", item.path.display()))?;
    Ok(Tex::rgba(px.width() as i32, px.height() as i32, &px))
}

/// What to start instead when the driver crashes: ourselves, with --failed. Filled before the handler is set.
static AGAIN: AtomicPtr<*const c_char> = AtomicPtr::new(std::ptr::null_mut());
extern "C" {
    static environ: *const *const c_char;
    fn signal(s: c_int, f: usize) -> usize;
    fn sigaction(s: c_int, new: *const SigAction, old: *mut SigAction) -> c_int;
    fn execve(path: *const c_char, args: *const *const c_char, env: *const *const c_char) -> c_int;
}
/// glibc's struct sigaction.
#[repr(C)]
struct SigAction {
    handler: extern "C" fn(c_int),
    mask: [u64; 16],
    flags: c_int,
    restorer: usize,
}
extern "C" fn crashed(_: c_int) {
    if !SHOWN.load(Relaxed) {
        leave(1); // nobody has seen anything, and the next call starts a new one
    }
    // SAFETY: execve may be called in a signal handler; the arguments were made in advance and are never freed
    unsafe { execve(c"/proc/self/exe".as_ptr(), AGAIN.load(Relaxed), environ) };
    leave(1);
}
/// A crash inside the camera's driver shows our own words, not a window that vanished.
fn catch_crashes() {
    let args = std::env::args().chain(["--failed".into()]).filter_map(|a| CString::new(a).ok());
    let args: Vec<*const c_char> = args.map(|a| a.into_raw() as *const c_char).chain([null()]).collect();
    AGAIN.store(args.leak().as_mut_ptr(), Relaxed);
    // SA_NODEFER: the new program must not inherit a blocked signal
    let act = SigAction { handler: crashed, mask: [0; 16], flags: 0x4000_0000, restorer: 0 };
    for s in [4, 6, 7, 11] {
        // SAFETY: the handler only calls execve and _exit
        unsafe { sigaction(s, &act, std::ptr::null_mut()) };
    }
}

fn main() {
    let born = now();
    START.store(born, Relaxed);
    let mut o = options().unwrap_or_else(|e| {
        eprintln!("{e}");
        leave(2)
    });
    if o.bench {
        log(&format!("main after {:.0} ms (counted in steps of 10)", bench::before_main()));
    }
    if let Some(p) = &o.profile {
        ui::profile::start().unwrap_or_else(|e| log(&format!("{}: {e}", p.display())));
    }
    // SAFETY: 1 is SIG_IGN: a broken connection is an error we handle, not the end
    unsafe { signal(13, 1) };
    if !o.failed {
        catch_crashes();
    }
    let ((tell, events), (orders, to_camera)) = (channel(), channel());
    let ((photos, to_writer), (nights, to_merger), (done, saved)) = (channel(), channel(), channel());
    let writers = [save::start(o.out.clone(), to_writer, done.clone(), log), save::start(o.out.clone(), to_merger, done, log)];
    for e in writers.iter().filter_map(|w| w.as_ref().err()) {
        eprintln!("no thread to save photos: {e}");
        o.failed = true; // the window says that the camera didn't start, instead of taking photos that are lost
    }
    let loaded = cam::start(tell, orders.clone(), to_camera, log);
    let mut lines = Lines { orders, events, photos, nights, saved };
    phone::start(log);
    let videos = o.videos.clone();
    // without the thread they wait for the next start
    let _ = std::thread::Builder::new().name("unfinished videos".into()).spawn(move || video::rescue(&videos, log));
    if let Some(t) = o.until {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_nanos((t - now()).max(0) as u64 + 1));
            ui::wake();
        });
    }
    let asks = o.service.then(|| service::start(log));
    let (mut ui, mut closed, mut remove) = (None, 0, vec![]);
    loop {
        let mut asked = (Ask::Show, START.load(Relaxed));
        if let Some(asks) = &asks {
            match rest(asks, closed, (now() + STAY).min(o.until.unwrap_or(i64::MAX))) {
                Some(a) => asked = a,
                None => break,
            }
            START.store(asked.1, Relaxed); // the finger is where time begins
            if asked.0 == Ask::Warm && !service::display_and_lock().0 {
                continue;
            }
        }
        log(&format!("{:?}, {:.0} ms after the program began", asked.0, ms(asked.1 - born)));
        if o.pattern.is_none() && !o.failed {
            // the driver takes most of a second to open: it does so while the window is made
            let _ = lines.orders.send(Order::Open(app::lens(o.front, o.zoom), cam::Want::START));
            if ui.is_none() {
                let _ = loaded.recv_timeout(Duration::from_secs(2)); // without the camera there is still a window to say so
            }
        }
        let mut made = match ui.take() {
            Some(u) => u,
            None => ui::Ui::new().unwrap_or_else(|e| {
                eprintln!("no window: {e}");
                leave(1)
            }),
        };
        let mut app = Camera::new(o.clone(), lines);
        let mut wanted = true;
        if let (Some(asks), Ask::Warm) = (&asks, asked.0) {
            wanted = warm(&mut app, asks, asked.1 + WARM);
        }
        if wanted {
            SHOWN.store(true, Relaxed);
            let locked = o.pattern.is_none() && service::locked();
            let shown = made.run("Camera", "camera", |_| {
                log("window ready");
                let pattern = o.pattern.clone().map(|f| {
                    pattern(f).unwrap_or_else(|e| {
                        eprintln!("{e}");
                        leave(2)
                    })
                });
                app.show(locked, pattern);
                app
            });
            app = shown.unwrap_or_else(|e| {
                eprintln!("no window: {e}");
                if asks.is_some() {
                    app::start_again(); // the compositor is another one than when we began to rest
                }
                leave(1)
            });
        }
        finish(&mut app);
        phone::in_sight(false);
        remove.extend(app.bench.take().into_iter().flat_map(|b| b.remove));
        let hung = matches!(app.trouble, Some(Trouble::Broken(_)));
        lines = app.lines;
        (ui, closed) = (Some(made), now());
        SHOWN.store(false, Relaxed);
        log("closed");
        if asks.is_none() || hung || ui::quitting() {
            break;
        }
    }
    drop(lines);
    for writer in writers.into_iter().flatten() {
        let _ = writer.join(); // ends when everything is written
    }
    for path in remove {
        let _ = std::fs::remove_file(path); // exactly the files of this run
    }
    if let Some(p) = &o.profile {
        ui::profile::finish(p).unwrap_or_else(|e| eprintln!("{}: {e}", p.display()));
    }
    log("bye");
    leave(0);
}

/// The camera stays open this long after Warm without Show.
const WARM: i64 = 2_000_000_000;
/// With the camera closed the program waits this long for the next call: libraries and graphics stay ready.
const STAY: i64 = 180_000_000_000;

/// Sleeps until a finger is on its way, and returns when that was. What was asked before `since` is settled.
fn rest(asks: &Receiver<(Ask, i64)>, since: i64, end: i64) -> Option<(Ask, i64)> {
    loop {
        let left = Duration::from_nanos((end - now()).max(0) as u64);
        let ask = asks.recv_timeout(left).ok()?;
        if ask.1 > since && ask.0 != Ask::Cancel {
            return Some(ask);
        }
    }
}
/// Waits with a running camera. `true`: the window is wanted.
fn warm(app: &mut Camera, asks: &Receiver<(Ask, i64)>, end: i64) -> bool {
    while now() < end {
        match asks.recv_timeout(Duration::from_millis(5)) {
            Ok((Ask::Show, at)) => {
                log(&format!("Show, {:.0} ms ago", ms(now() - at)));
                return true;
            }
            Ok((Ask::Cancel, _)) => break,
            _ => app.warm(),
        }
    }
    log("not wanted");
    false
}
/// Photos that were already taken are saved, then the camera is closed.
fn finish(app: &mut Camera) {
    let end = now() + 3_000_000_000;
    while cam::waiting() > 0 && now() < end {
        app.news();
        std::thread::sleep(Duration::from_millis(5));
    }
    app.news();
    app.close();
    let hung = matches!(app.trouble, Some(Trouble::Broken(_)));
    while app.closing > 0 && !hung && now() < end {
        app.news();
        std::thread::sleep(Duration::from_millis(5));
    }
    app.news();
}
