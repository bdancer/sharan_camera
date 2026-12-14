//! `local.Camera` on the session's bus: the home screen says that a finger is on the way to the camera, so that the
//! camera can wake up before the app is open.
//!
//!   Warm      a finger touches the icon, or a swipe to the camera begins. Opens the camera, shows nothing.
//!   Show      the tap or the swipe is complete. Opens the window.
//!   Cancel    it was something else. The camera is closed; so it is two seconds after Warm without Show.
//!   Lock      the camera is shown over the lock screen, now or with the Show that follows: it shows no older photos.
//!
//! The calls take nothing and answer at once with nothing. The object is `/`, the interface `local.Camera`. Anybody in
//! the user's session may call them: none takes a photo or gives a picture away.
use crate::bus::{Bus, Sd};
use crate::phone::MCE;
use std::ffi::{c_int, CStr};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, Sender};
use ui::sys::{ms, now, V};

const NAME: &CStr = c"local.Camera";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ask {
    Warm,
    Show,
    Cancel,
}
const CALLS: [(&CStr, Ask); 3] = [(c"Warm", Ask::Warm), (c"Show", Ask::Show), (c"Cancel", Ask::Cancel)];
/// When the last call came in, and the last Lock (CLOCK_MONOTONIC in ns).
static ASKED: AtomicI64 = AtomicI64::new(0);
static LOCK: AtomicI64 = AtomicI64::new(i64::MIN / 2);
/// Changes with every call. A window that is open takes each one as a reason to ask whether the phone is locked: the
/// home screen may just have lifted it above the lock screen.
pub fn asked() -> i64 {
    ASKED.load(Relaxed)
}

struct Desk(Sd, Sender<(Ask, i64)>);

/// Every request with the time it came in (CLOCK_MONOTONIC in ns). The channel closes when the name cannot be had.
pub fn start(log: fn(&str)) -> Receiver<(Ask, i64)> {
    let (tell, asks) = channel();
    let body = move || {
        let served = Bus::open(true).and_then(|bus| {
            let desk = Desk(bus.functions(), tell);
            bus.serve(NAME, c"/", called, std::ptr::from_ref(&desk) as V) // the desk lives as long as it serves
        });
        log(&format!("no more calls: {served:?}"));
    };
    let _ = std::thread::Builder::new().name("calls".into()).spawn(body); // without it the channel is closed
    asks
}
extern "C" fn called(message: V, desk: V, _: V) -> c_int {
    // SAFETY: `desk` is the one given to serve(), the message is live during the call, the answer is freed once
    unsafe {
        let desk = &*(desk as *const Desk);
        let is = |call: &CStr| (desk.0.sd_bus_message_is_method_call)(message, NAME.as_ptr(), call.as_ptr()) > 0;
        if is(c"Lock") {
            LOCK.store(now(), Relaxed);
        } else if let Some((_, ask)) = CALLS.iter().find(|c| is(c.0)) {
            let _ = desk.1.send((*ask, now())); // the program may be ending
        } else {
            return 0; // the library answers
        }
        ASKED.store(now(), Relaxed);
        ui::wake();
        let mut answer = null_mut();
        if (desk.0.sd_bus_message_new_method_return)(message, &mut answer) >= 0 {
            (desk.0.sd_bus_send)(null_mut(), answer, null_mut());
            (desk.0.sd_bus_message_unref)(answer);
        }
        1
    }
}

/// The phone is locked: the home screen has just said so (Lock), or the phone does.
pub fn locked() -> bool {
    ms(now() - LOCK.load(Relaxed)) < 3000.0 || display_and_lock().1
}
/// Whether the display is on, and whether the phone is locked. When nobody knows, it counts as off and locked.
pub fn display_and_lock() -> (bool, bool) {
    let Ok(bus) = Bus::open(false) else { return (false, true) };
    let ask = |what| bus.call(MCE, what, &[]).ok().and_then(|a| a.text()).unwrap_or_default();
    (ask(c"get_display_status") == "on", ask(c"get_tklock_mode") != "unlocked")
}
