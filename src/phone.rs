//! What the phone does for a camera: it tells how it is held and where it is, keeps its screen on while the camera is
//! in sight and in use, lends it the volume keys, and makes the sound of a shutter. All over D-Bus, on threads that
//! sleep in between.
use crate::bus::{Arg, Bus, Who};
use std::ffi::CStr;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;
use ui::sys::{lock, ms, now};

/// Quarters clockwise that the phone is turned away from upright.
pub static HELD: AtomicUsize = AtomicUsize::new(0);
static IN_SIGHT: Mutex<bool> = Mutex::new(false);
static CHANGED: Condvar = Condvar::new();
/// The last known place: degrees north, degrees east, meters above the sea; and when the phone found it (seconds
/// since 1970).
static PLACE: Mutex<Option<([f64; 3], i64)>> = Mutex::new(None);
/// A place found longer ago than this (in seconds) is not where a photo is taken.
const FRESH: i64 = 120;
/// The screen is kept on until then (CLOCK_MONOTONIC in ns), as long as the camera is in sight.
static AWAKE: AtomicI64 = AtomicI64::new(0);
/// The camera wants the volume keys as its shutter. Not while its photos are looked at: a video there has a volume.
static KEYS: AtomicBool = AtomicBool::new(true);
static FOLLOWS: AtomicBool = AtomicBool::new(false);
static PRETENDED: AtomicBool = AtomicBool::new(false);

pub const MCE: Who = [c"com.nokia.mce", c"/com/nokia/mce/request", c"com.nokia.mce.request"];

pub fn in_sight(on: bool) {
    *lock(&IN_SIGHT) = on;
    CHANGED.notify_all();
    if !on && !PRETENDED.load(Relaxed) {
        *lock(&PLACE) = None; // the next time may be somewhere else
    }
}
/// While the camera is in sight and wants them, the volume keys are its shutter instead of changing the volume.
pub fn keys(wanted: bool) {
    KEYS.store(wanted, Relaxed);
}
/// The screen stays on until then, and not longer: a camera that nobody touches lets the phone dim and sleep.
pub fn awake_until(t: i64) {
    AWAKE.store(t, Relaxed);
}
fn seen() -> bool {
    *lock(&IN_SIGHT)
}

pub fn start(log: fn(&str)) {
    let body = move || loop {
        drop(CHANGED.wait_while(lock(&IN_SIGHT), |on| !*on).unwrap_or_else(PoisonError::into_inner));
        if let Err(e) = work(log) {
            // one call that failed, as on a busy phone, is no reason to stay without for the rest of the day
            log(&format!("how the phone is held is unknown for now: {e}"));
        }
        std::thread::sleep(Duration::from_secs(5));
    };
    let _ = std::thread::Builder::new().name("phone".into()).spawn(body); // the camera works without it
}

const SENSOR: &CStr = c"orientationsensor";

/// Asks the phone's keeper of keys and sounds (org.maemo.resource.manager) for something about the volume keys, as the
/// phone's own camera does: 0 with `more` makes our wish known, 3 takes the keys, 4 gives them back. Then the home
/// screen leaves the volume alone and the keys come to the window. 1 is the number of our wish.
fn volume_keys(bus: &Bus, method: &CStr, what: i32, more: &[Arg]) -> Result<(), String> {
    const KEEPER: Who = [c"org.maemo.resource.manager", c"/org/maemo/resource/manager", c"org.maemo.resource.manager"];
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    let args = [&[Arg::Int(what), Arg::Count(1), Arg::Count(ASKED.fetch_add(1, Relaxed) as u32 + 1)], more].concat();
    let a = bus.call(KEEPER, method, &args)?;
    // the answer: 9, our two numbers, and what went wrong
    match (a.int(), a.count(), a.count(), a.int()) {
        (_, _, _, Some(0)) => Ok(()),
        (.., e) => Err(format!("{}: {e:?} {}", method.to_string_lossy(), a.text().unwrap_or_default())),
    }
}
fn work(log: fn(&str)) -> Result<(), String> {
    const MANAGER: Who = [c"com.nokia.SensorService", c"/SensorManager", c"local.SensorManager"];
    const THIS: Who = [c"com.nokia.SensorService", c"/SensorManager/orientationsensor", c"local.OrientationSensor"];
    let bus = Bus::open(false)?;
    bus.call(MANAGER, c"loadPlugin", &[Arg::Text(SENSOR)])?;
    let session = bus.call(MANAGER, c"requestSensor", &[Arg::Text(SENSOR), Arg::Long(std::process::id().into())])?;
    let session = session.int().filter(|&s| s >= 0).ok_or("the sensor service gave no session")?;
    let mut news = UnixStream::connect("/run/sensord.sock").map_err(|e| format!("sensord.sock: {e}"))?;
    news.write_all(&session.to_ne_bytes()).map_err(|e| e.to_string())?;
    news.read_exact(&mut [0]).map_err(|e| e.to_string())?; // it says that it knows us
    let _ = news.set_read_timeout(Some(Duration::from_secs(2)));
    // 1024 is the volume keys; then come our name and "camera", the kind of app that may have them. Without them the
    // camera works as well.
    // ponytail: the keeper's news about our wish ("grant") are never read; they wait in the connection, a few bytes each
    let wish = [1024, 0, 0, 0].map(Arg::Count).into_iter().chain([Arg::Text(c"sharan-camera"), Arg::Text(c"camera"), Arg::Count(0)]);
    let known = volume_keys(&bus, c"register", 0, &wish.collect::<Vec<_>>()).inspect_err(|e| log(&format!("volume keys: {e}"))).is_ok();
    let mut ours = false;
    let mut take = |wanted: bool| {
        if known && wanted != ours {
            let asked = if wanted { volume_keys(&bus, c"acquire", 3, &[]) } else { volume_keys(&bus, c"release", 4, &[]) };
            log(&format!("volume keys {}: {asked:?}", if wanted { "asked for" } else { "given back" }));
            ours = wanted;
        }
    };
    loop {
        drop(CHANGED.wait_while(lock(&IN_SIGHT), |on| !*on).unwrap_or_else(PoisonError::into_inner));
        bus.call(THIS, c"start", &[Arg::Int(session)])?;
        let mut asked = 0;
        while seen() {
            take(KEYS.load(Relaxed));
            // the screen dims a minute after the last of these
            let awake = now() < AWAKE.load(Relaxed);
            if awake && (asked == 0 || ms(now() - asked) > 40_000.0) {
                asked = now();
                bus.call(MCE, c"req_display_blanking_pause", &[])?;
            } else if !awake && asked != 0 {
                asked = 0;
                bus.call(MCE, c"req_display_cancel_blanking_pause", &[])?;
            }
            let mut b = [0; 4 + 16 * 8];
            match news.read(&mut b) {
                Ok(0) => return Err("the sensor service went away".into()),
                Ok(n) => {
                    if let Some(turn) = held(&b[..n]) {
                        HELD.store(turn, Relaxed);
                    }
                }
                Err(_) => {} // nothing new for two seconds
            }
        }
        take(false);
        bus.call(THIS, c"stop", &[Arg::Int(session)])?;
        bus.call(MCE, c"req_display_cancel_blanking_pause", &[])?;
    }
}
/// The newest of some readings: their number, then for each the time (8 bytes), what it is (4) and 4 unused.
fn held(b: &[u8]) -> Option<usize> {
    let last = b.get(4..)?.chunks_exact(16).last()?;
    match last[8] {
        1 => Some(1), // the left side is up
        2 => Some(3),
        3 => Some(2),
        4 => Some(0),
        _ => None, // it lies flat: as it was
    }
}

/// One of the system's sounds (/usr/share/ngfd/events.d). In the phone's silent mode it makes none.
pub fn sound(event: &'static CStr, log: fn(&str)) {
    const FEEDBACK: Who = [c"com.nokia.NonGraphicFeedback1.Backend", c"/com/nokia/NonGraphicFeedback1", c"com.nokia.NonGraphicFeedback1"];
    let body = move || {
        if let Err(e) = Bus::open(false).and_then(|b| b.call(FEEDBACK, c"Play", &[Arg::Text(event), Arg::Nothing])) {
            log(&format!("no sound: {e}"));
        }
    };
    let _ = std::thread::Builder::new().name("sound".into()).spawn(body); // a photo does not need it
}

/// The switch in the phone's settings.
pub fn location_allowed() -> bool {
    PRETENDED.load(Relaxed) || std::fs::read_to_string("/etc/location/location.conf").is_ok_and(|s| allowed(&s))
}
fn allowed(conf: &str) -> bool {
    conf.lines().any(|l| l.trim() == "enabled=true")
}
/// Where the phone is, if it has found that out just now.
pub fn place() -> Option<[f64; 3]> {
    let today = std::time::SystemTime::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs() as i64);
    lock(&PLACE).filter(|p| PRETENDED.load(Relaxed) || fresh(p.1, today)).map(|p| p.0)
}
/// The phone answers at once with the last place it knows, which may be hours old and far away.
fn fresh(found: i64, today: i64) -> bool {
    (today - found).abs() < FRESH
}
/// For tests: as if the phone had found itself there.
#[cfg(feature = "tests")]
pub fn pretend(place: [f64; 3]) {
    *lock(&PLACE) = Some((place, 0));
    PRETENDED.store(true, Relaxed);
}
/// Keeps the last known place fresh as long as the camera is in sight. Nobody waits for it.
pub fn follow(log: fn(&str)) {
    if PRETENDED.load(Relaxed) || FOLLOWS.swap(true, Relaxed) {
        return;
    }
    let body = move || {
        if let Err(e) = find() {
            log(&format!("no place: {e}"));
        }
        FOLLOWS.store(false, Relaxed);
    };
    let _ = std::thread::Builder::new().name("place".into()).spawn(body);
}
fn find() -> Result<(), String> {
    const NAME: &CStr = c"org.freedesktop.Geoclue.Providers.Hybris";
    const PATH: &CStr = c"/org/freedesktop/Geoclue/Providers/Hybris";
    let bus = Bus::open(true)?;
    bus.call([NAME, PATH, c"org.freedesktop.Geoclue"], c"AddReference", &[])?; // the receiver runs for us from now on
    while seen() && location_allowed() {
        let a = bus.call([NAME, PATH, c"org.freedesktop.Geoclue.Position"], c"GetPosition", &[])?;
        // which of the three are known, when they were found, latitude, longitude, altitude
        let (known, found, at) = (a.int().unwrap_or(0), a.int().unwrap_or(0), [(); 3].map(|()| a.double().unwrap_or(0.0)));
        if known & 3 == 3 {
            *lock(&PLACE) = Some(([at[0], at[1], if known & 4 != 0 { at[2] } else { 0.0 }], found.into()));
        }
        let wait = CHANGED.wait_timeout_while(lock(&IN_SIGHT), Duration::from_secs(5), |on| *on);
        drop(wait.unwrap_or_else(PoisonError::into_inner));
    }
    Ok(()) // with the connection the provider drops our reference
}

#[cfg(test)]
mod tests {
    #[test]
    fn newest_reading_counts() {
        let mut b = vec![2, 0, 0, 0];
        for what in [4, 1] {
            b.extend([[9; 8], [what, 0, 0, 0, 0, 0, 0, 0]].concat());
        }
        assert_eq!(super::held(&b), Some(1));
        b[4 + 16 + 8] = 6;
        assert_eq!(super::held(&b), None);
        assert_eq!(super::held(&b[..3]), None);
    }
    #[test]
    fn only_a_fresh_place() {
        assert!(super::fresh(1_800_000_000, 1_800_000_060));
        assert!(!super::fresh(1_800_000_000 - 3 * 3600, 1_800_000_000)); // where the phone was three hours ago
        assert!(!super::fresh(0, 1_800_000_000)); // no time at all
    }
    #[test]
    fn location_switch() {
        assert!(super::allowed("[location]\nenabled=true\n"));
        assert!(!super::allowed("[location]\nenabled=false\ngps\\enabled=true\n"));
    }
}
