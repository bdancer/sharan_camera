//! The camera as the user meets it: what the fingers do, and what is on the screen because of it.
use crate::bus::{Arg, Bus};
use crate::cam::{self, Event, Flash, Hand, Order, Photo, Preview, Shot, Trouble, Want};
use crate::qr::{self, Qr};
use crate::roll::Roll;
use crate::save::{self, Cut, Saved};
use crate::settings::Settings;
use crate::video::{Sound, Take, BITS};
use crate::{bench, log, phone, service, video, view, Options};
use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::process::Command;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, Sender};
use ui::anim::Anim;
use ui::sys::{ms, now};
use ui::{cover, App, Canvas, Gesture, Gestures, Part, Phase, Tex, Touch};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Video,
    Photo,
    Night,
    Pro,
}
pub const MODES: [(Mode, &str); 4] = [(Mode::Video, "Video"), (Mode::Photo, "Photo"), (Mode::Night, "Night"), (Mode::Pro, "Pro")];
/// How many frames become one night photo. At a twelfth of a second each and with what the camera needs around them
/// they take about two seconds.
const NIGHT: usize = 16;
pub const NIGHT_LASTS: i64 = 2_000_000_000;
/// With less room than this no photo is taken: it could not be saved. Videos end earlier, see video::ROOM.
const ROOM: u64 = 20_000_000;
/// Without a touch for this long the phone may dim its screen and sleep, as it does with any other app.
const AWAKE: i64 = 120_000_000_000;
/// A text that stays until the screen is touched.
const STAYS: i64 = i64::MAX;

/// The form of the picture on the screen.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Shape {
    Normal,
    Tall,
    Square,
}
pub const SIZES: [(&str, f32); 3] = [("4:3", 4.0 / 3.0), ("16:9", 16.0 / 9.0), ("1:1", 1.0)];
pub const FLASHES: [(Flash, &str); 3] = [(Flash::Auto, "Auto"), (Flash::On, "On"), (Flash::Off, "Off")];
pub const TIMERS: [(i64, &str); 3] = [(0, "Off"), (3, "3 s"), (10, "10 s")];
/// Noise reduction and sharpening.
pub const LOOKS: [(cam::Look, &str); 3] = [(None, "Auto"), (Some(2), "Smooth"), (Some(0), "Natural")];

/// A value with how it is written.
type Choice = (&'static str, i64);
/// What can be set by hand. The first choice is automatic.
pub const DIALS: [(&str, &[Choice]); 4] = [
    ("ISO", &[("Auto", 0), ("100", 100), ("200", 200), ("400", 400), ("800", 800), ("1600", 1600), ("3200", 3200), ("6400", 6400)]),
    (
        "Shutter",
        &[
            ("Auto", 0),
            ("1/2000", 500_000),
            ("1/1000", 1_000_000),
            ("1/500", 2_000_000),
            ("1/250", 4_000_000),
            ("1/125", 8_000_000),
            ("1/60", 16_666_667),
            ("1/30", 33_333_333),
            ("1/15", 66_666_667),
            ("1/8", 125_000_000),
            ("1/4", 250_000_000),
            ("1/2", cam::LONGEST),
        ],
    ),
    // Android's presets: incandescent, fluorescent, daylight, cloudy, shade
    ("White", &[("Auto", 0), ("3200 K", 2), ("4500 K", 3), ("5500 K", 5), ("6500 K", 6), ("7500 K", 8)]),
    // thousandths of a dioptre
    ("Focus", &[("Auto", -1), ("10 cm", 10_000), ("20 cm", 5000), ("30 cm", 3333), ("50 cm", 2000), ("1 m", 1000), ("3 m", 333), ("∞", 0)]),
];

/// The ultrawide lens sees 1.44 times as much as the main one, by their focal lengths and sensors.
pub const WIDE: f32 = 0.7;
pub const ZOOMS: [f32; 4] = [WIDE, 1.0, 2.0, 5.0];
const CLOSEST: f32 = 8.0;
/// The camera's own zoom ends here; the rest is cut out of its picture.
const OWN_ZOOM: f32 = 4.0;

/// A place that was tapped.
pub struct Spot {
    /// On the screen, in units.
    pub x: f32,
    pub y: f32,
    /// In the stored picture, 0 to 1.
    at: [f32; 2],
    /// -1 to 1: two stops darker to two stops brighter.
    pub ev: f32,
    pub born: i64,
    pub touched: i64,
}
/// How long the ring is drawn, and how long its focus and brightness stay.
pub const RING_STAYS: i64 = 2_600_000_000;
const SPOT_STAYS: i64 = 10_000_000_000;

/// Where the gesture that runs has begun.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Zone {
    Buttons,
    Finder,
    Zoom,
    Modes,
    Dial,
}

/// The last picture of the lens before, until the next one has a picture.
pub struct Frozen {
    pub tex: Tex,
    pub zoom: f32,
    /// Fades out over the new picture.
    pub strength: Anim,
}

/// What connects the drawing thread with the camera's and the writer's. They outlive a window.
pub struct Lines {
    pub orders: Sender<Order>,
    pub events: Receiver<Event>,
    pub photos: Sender<Photo>,
    /// Night photos have a writer of their own: merging takes seconds, and the photos after them need not wait.
    pub nights: Sender<Photo>,
    pub saved: Receiver<Saved>,
}
/// A night photo on its way.
pub struct Night {
    pub since: i64,
    /// Frames that have not come yet.
    left: usize,
    frames: Vec<Photo>,
}

pub struct Camera {
    pub o: Options,
    pub lines: Lines,
    pub settings: Settings,
    /// The phone's own switch for location is on.
    pub located: bool,
    pub preview: Option<Preview>,
    /// The newest last. The two before it may still be on their way to the screen.
    pub frames: VecDeque<cam::Frame>,
    pub pattern: Option<Tex>,
    /// The lens that is open or opening, whether it has opened, and whether it has shown a picture.
    lens: &'static CStr,
    opened: bool,
    live: bool,
    /// Asked to close and not answered yet.
    pub closing: usize,
    sent: Want,
    pub frozen: Option<Frozen>,
    /// The live picture comes up out of the dark.
    pub dawn: Anim,
    /// The shutter was pressed before there was a picture: then, and whether that is still to be done.
    early: Option<i64>,
    lived: i64,

    pub mode: Mode,
    /// Slides to the mode's place in the row.
    pub slide: Anim,
    pub shape: Shape,
    pub shape_was: Shape,
    /// 0 to 1 from the shape before to this one.
    pub reshape: Anim,
    pub size: usize,
    pub flash: usize,
    pub light: bool,
    pub timer: usize,
    pub grid: bool,
    pub more: bool,
    pub codes: bool,
    pub look: usize,
    pub zoom: f32,
    front: bool,
    pub spot: Option<Spot>,
    pub dials: [usize; 4],
    pub dial: usize,
    /// In the Pro mode: the tools are shown where the dial is.
    pub pro_tools: bool,
    /// Which of the two volume keys are down.
    keys: [bool; 2],
    /// Where the dial's finger is, in steps.
    turned: f32,

    gestures: Gestures,
    zone: Zone,
    /// Where the finger of a gesture is, for buttons that light up under it.
    pub touching: Option<(f32, f32)>,
    dragged: (f32, f32),
    swiped: bool,
    /// The finger on the shutter, and since when.
    pub shutter: Option<(i32, i64)>,
    /// The self-timer ends then.
    count: Option<i64>,
    /// A video runs since then; whether it ends with the finger.
    pub filming: Option<i64>,
    film_while_held: bool,
    /// The touch that turned out to start a video, and the photo it took: dropped once the video really runs.
    unwanted: i64,
    /// The touch that was held long enough for a video, whether one began or not.
    tried: i64,
    pub night: Option<Night>,
    spare: Option<Photo>,
    film_runs: bool,

    /// The home screen's, read again whenever the window opens or comes to the front.
    pub theme: ui::theme::Theme,
    pub thumb: Option<Tex>,
    pub roll: Option<Roll>,
    /// The small picture was tapped while its photo was still on the way to the disk.
    look_back: bool,
    /// The camera is closed because somebody looks at photos for longer.
    rests: bool,
    locked: bool,
    older: Option<Receiver<Small>>,
    /// A photo was taken: the small picture comes from the preview, without waiting for the photo.
    snap: bool,
    pub pop: Anim,
    pub blink: Anim,
    hint: Option<(String, i64)>,
    qr: Option<Qr>,
    pub trouble: Option<Trouble>,
    /// Free bytes where the photos go, and when they were counted. None: nobody knows.
    room: Option<u64>,
    counted: i64,
    /// The last call to the service that was looked at: each one is a reason to ask again whether the phone is locked.
    asked: i64,
    script: Option<Receiver<ui::script::Act>>,
    /// Photos that were handed to the writer and are not on the disk yet.
    unsaved: usize,
    born: i64,
    first: i64,
    drawn: u64,
    pub bench: Option<bench::Bench>,
    done: bool,
}

impl Camera {
    /// The camera must have been told to open.
    pub fn new(o: Options, lines: Lines) -> Camera {
        let t = now();
        let settings = Settings::load();
        // what was chosen the last time, unless this start says something else; a measurement is always the same
        let (size, grid) = if o.bench { (0, false) } else { (o.size.unwrap_or(settings.size), o.grid || settings.grid) };
        let mut c = Camera {
            lines,
            settings,
            located: false,
            preview: None,
            frames: VecDeque::new(),
            older: None,
            pattern: None,
            lens: lens(o.front, o.zoom),
            opened: false,
            live: false,
            closing: 0,
            sent: Want::START,
            frozen: None,
            dawn: Anim::at(1.0),
            early: None,
            lived: 0,
            mode: Mode::Photo,
            slide: Anim::at(1.0),
            shape: Shape::Normal,
            shape_was: Shape::Normal,
            reshape: Anim::at(1.0),
            size,
            flash: 0,
            light: o.light,
            timer: 0,
            grid,
            more: false,
            codes: true,
            look: 0,
            zoom: o.zoom,
            front: o.front,
            spot: None,
            dials: [0; 4],
            dial: 0,
            pro_tools: false,
            keys: [false; 2],
            turned: 0.0,
            gestures: Gestures::default(),
            zone: Zone::Buttons,
            touching: None,
            dragged: (0.0, 0.0),
            swiped: false,
            shutter: None,
            count: None,
            filming: None,
            film_while_held: false,
            unwanted: 0,
            tried: 0,
            night: None,
            spare: None,
            film_runs: false,
            theme: ui::theme::on_black(),
            thumb: None,
            roll: None,
            look_back: false,
            rests: false,
            locked: false,
            snap: false,
            pop: Anim::at(1.0),
            blink: Anim::at(0.0),
            hint: None,
            qr: None,
            trouble: o.failed.then(|| Trouble::Broken("the program ended inside the driver".into())),
            room: None,
            counted: 0,
            asked: service::asked(),
            script: None,
            unsaved: 0,
            born: t,
            first: 0,
            drawn: 0,
            bench: o.bench.then(bench::Bench::default),
            done: false,
            o,
        };
        c.enter(c.o.mode);
        (c.slide, c.reshape, c.more) = (Anim::at(c.slide.to), Anim::at(1.0), c.o.more);
        c.count_room();
        c
    }
    /// Before there is a window: takes what the camera sends and keeps only the newest picture.
    pub fn warm(&mut self) {
        self.news();
        if let Some(f) = self.preview.as_mut().and_then(Preview::newest) {
            self.frames = [f].into();
        }
    }
    /// The window opens.
    pub fn show(&mut self, locked: bool, pattern: Option<Tex>) {
        self.born = now();
        self.pattern = pattern;
        self.asked = service::asked();
        self.guard(locked);
        self.script = self.o.script.as_deref().map(ui::script::play);
        if self.pattern.is_none() && matches!(self.trouble, Some(Trouble::Busy)) {
            self.trouble = None; // it was warmed in vain: this is the second try
            self.open();
        }
        self.seen(true);
    }
    /// From a locked phone nobody gets to see the photos on it: none but those taken since, and of them only the small
    /// picture. Asked again whenever the window comes into sight, since it may be the same window as before the lock.
    fn guard(&mut self, locked: bool) {
        self.locked = locked;
        if locked {
            (self.roll, self.thumb, self.older, self.look_back) = (None, None, None, false);
        } else if self.thumb.is_none() && self.pattern.is_none() && !self.o.bench {
            self.older = Some(newest_photo(self.o.out.clone()));
        }
    }
    /// What the phone does for us while we are in sight.
    fn seen(&mut self, on: bool) {
        phone::in_sight(on);
        phone::awake_until(now() + AWAKE);
        self.located = phone::location_allowed();
        if on && self.settings.location && self.located {
            phone::follow(log);
        }
    }

    // ---- what the camera shall do ----

    fn want(&self) -> Want {
        let value = |k: usize| DIALS[k].1[self.dials[k]].1;
        let hand = match self.mode {
            Mode::Pro => Hand {
                iso: Some(value(0) as i32).filter(|&v| v > 0),
                time: Some(value(1)).filter(|&v| v > 0),
                white: Some(value(2) as u8).filter(|&v| v > 0),
                focus: Some(value(3) as f32 / 1000.0).filter(|&v| v >= 0.0),
            },
            _ => Hand::default(),
        };
        let flash = match self.mode {
            _ if self.o.no_flash => Flash::Off,
            _ if self.flashes() => FLASHES[self.flash].0,
            Mode::Video if self.light => Flash::Light,
            _ => Flash::Off,
        };
        Want {
            zoom: self.lens_zoom().min(OWN_ZOOM),
            spot: self.spot.as_ref().map(|s| s.at),
            ev: self.spot.as_ref().map_or(0, |s| (s.ev * 4.0).round() as i32),
            flash,
            video: self.mode == Mode::Video || self.filming.is_some(),
            look: self.o.look.or(LOOKS[self.look].0),
            hand,
        }
    }
    /// The volume keys are the shutter: not while photos are looked at, where a video has a volume, nor when there is
    /// no camera.
    fn shutter_keys(&self) -> bool {
        !self.roll.as_ref().is_some_and(Roll::looking) && self.trouble.is_none()
    }
    /// The flash can be chosen: for photos that the camera exposes by itself.
    pub fn flashes(&self) -> bool {
        self.mode == Mode::Photo || self.mode == Mode::Pro && self.dials[..2] == [0, 0]
    }
    /// The zoom of the lens that is in use.
    fn lens_zoom(&self) -> f32 {
        (if self.lens == c"2" { self.zoom / WIDE } else { self.zoom }).max(1.0)
    }
    /// What is cut out of the camera's picture, beyond its own zoom.
    pub fn closer(&self) -> f32 {
        (self.lens_zoom() / OWN_ZOOM).max(1.0)
    }
    fn cut(&self) -> Cut {
        Cut { aspect: SIZES[self.size].1, zoom: self.closer() }
    }
    /// The size of the next photo in megapixels.
    pub fn megapixels(&self) -> usize {
        let (w, h) = self.preview.as_ref().map_or((4096, 3072), |p| (p.photo.0 as usize, p.photo.1 as usize));
        (self.cut().of(w, h).map_or(w * h, |p| p[2] * p[3]) + 100_000) / 1_000_000
    }
    /// Sends what has changed, and opens another camera when the zoom or the user asks for it.
    fn settle(&mut self, c: &mut Canvas) {
        if self.pattern.is_some() || self.trouble.is_some() || !self.live {
            return; // a lens that is still opening is told everything once it shows a picture
        }
        let next = lens(self.front, self.zoom);
        if next != self.lens && self.filming.is_none() {
            let flipped = (next == c"1") != (self.lens == c"1");
            if let (Some(p), Some(f)) = (&self.preview, self.frames.back()) {
                let part = narrow(cover(p.w, p.h, 0.75, p.turn, p.mirror), self.closer());
                // a tiny copy drawn large is a blurred one: one side's picture says nothing about the other's
                let (w, h) = if flipped { (18, 24) } else { (516, 688) };
                let zoom = if flipped { self.zoom } else { self.sent.zoom * if self.lens == c"2" { WIDE } else { 1.0 } };
                self.frozen = Some(Frozen { tex: c.copy(&f.tex, part, w, h), zoom, strength: Anim::at(1.0) });
            }
            log(&format!("lens {} to {}", self.lens.to_string_lossy(), next.to_string_lossy()));
            self.spot = None;
            self.close();
            return self.open();
        }
        let want = self.want();
        if want != self.sent {
            log(&format!("{want:?}"));
            self.sent = want;
            let _ = self.lines.orders.send(Order::Want(want)); // without its thread the camera is in trouble anyway
        }
    }
    fn open(&mut self) {
        self.lens = lens(self.front, self.zoom);
        (self.opened, self.live, self.sent) = (false, false, self.want());
        let _ = self.lines.orders.send(Order::Open(self.lens, self.sent));
    }
    pub fn close(&mut self) {
        self.closing += 1;
        let _ = self.lines.orders.send(Order::Close);
    }

    // ---- photos and videos ----

    /// With the storage full the shutter says so, instead of taking what cannot be saved.
    fn refused(&mut self, video: bool) -> bool {
        self.count_room();
        let full = self.room.is_some_and(|r| r < if video { video::ROOM } else { ROOM });
        if full {
            self.notice(if video { "Not Enough Storage for a Video" } else { "Storage Is Full: Photo Not Taken" });
        }
        full
    }
    fn shoot(&mut self, at: i64) {
        if self.trouble.is_some() || self.refused(false) {
            return;
        }
        let frames = if self.mode == Mode::Night { NIGHT } else { 1 };
        let place = if self.settings.location && self.located { phone::place() } else { None };
        let shot = Shot { touched: at, held: self.held(), cut: self.cut(), place, frames };
        if self.pattern.is_none() && self.lines.orders.send(Order::Shoot(shot)).is_err() {
            return;
        }
        if self.early.take().is_none() {
            self.click();
        }
        if frames > 1 {
            self.night = Some(Night { since: now(), left: frames, frames: vec![] });
            return; // the rest happens when it is complete
        }
        self.snap_now();
    }
    /// What is seen and heard of the shutter.
    fn click(&mut self) {
        self.sound(c"camera_shutter");
        if self.mode != Mode::Night {
            self.blink = Anim::at(0.75);
            self.blink.go(0.0, 110.0, now());
        }
    }
    fn sound(&self, event: &'static CStr) {
        if self.settings.sound && !self.o.no_sound {
            phone::sound(event, log);
        }
    }
    /// One frame of a night photo has come, or will not. The last one sends them all to the writer.
    fn night(&mut self, p: Option<Photo>) {
        let Some(n) = &mut self.night else { return };
        n.left = n.left.saturating_sub(1);
        n.frames.extend(p);
        if n.left > 0 {
            return;
        }
        let mut frames = std::mem::take(&mut n.frames).into_iter();
        self.night = None;
        match frames.next() {
            Some(mut first) => {
                first.more = frames.map(|p| p.jpeg).collect();
                self.snap_now();
                self.keep(first);
            }
            None => self.say("Photo Not Taken"),
        }
    }
    fn snap_now(&mut self) {
        (self.snap, self.pop, self.older) = (true, Anim::at(0.6), None);
        self.pop.go(1.0, 260.0, now());
    }
    fn held(&self) -> usize {
        self.o.held.unwrap_or_else(|| phone::HELD.load(Relaxed))
    }
    /// `true`: a video begins.
    fn film(&mut self, at: i64, while_held: bool) -> bool {
        if self.trouble.is_some() || self.filming.is_some() || self.refused(true) {
            return false;
        }
        if self.pattern.is_none() {
            if !self.preview.as_ref().is_some_and(|p| p.has_video) {
                self.say("Videos Don't Work Right Now");
                return false;
            }
            let sound = if self.o.no_sound { Sound::Silence } else { Sound::Microphone };
            let take = Take { dir: self.o.videos.clone(), turn: self.held() as i32, sound, touched: at };
            let _ = self.lines.orders.send(Order::Film(take));
            self.sound(c"video_record_start");
        }
        (self.filming, self.film_while_held, self.film_runs) = (Some(at), while_held, false);
        self.reform();
        true
    }
    fn cut_film(&mut self) {
        if self.filming.take().is_some() {
            let _ = self.lines.orders.send(Order::Cut);
            self.sound(c"video_record_stop");
            self.film_while_held = false;
            self.snap_now();
            self.reform();
        }
    }
    /// The shutter is pressed: the photo is taken now, not when the finger leaves.
    fn press(&mut self, at: i64) {
        if self.night.is_some() || self.count.take().is_some() {
            return; // pressed again while it counts: no photo after all
        }
        if self.mode == Mode::Video && self.filming.is_some() {
            return self.cut_film();
        }
        if self.refused(self.mode == Mode::Video) {
            return; // before the timer counts for nothing
        }
        if TIMERS[self.timer].0 > 0 {
            self.count = Some(now() + TIMERS[self.timer].0 * 1_000_000_000);
            return;
        }
        self.go(at);
    }
    fn go(&mut self, at: i64) {
        if !self.live && self.pattern.is_none() && self.trouble.is_none() {
            if self.early.is_none() && self.mode != Mode::Video {
                self.click();
            }
            self.early = Some(at);
            return;
        }
        match self.mode {
            Mode::Video => {
                self.film(at, false);
            }
            _ => self.shoot(at),
        }
    }
    /// The finger leaves the shutter.
    fn lift(&mut self) {
        let Some((_, since)) = self.shutter.take() else { return };
        if self.film_while_held {
            self.cut_film();
        } else if let Some(p) = self.spare.take_if(|p| p.shot.touched == since) {
            self.keep(p); // it was a photo after all
        }
    }

    /// While the viewer is open the camera runs on for a while, so that going back shows its picture at once.
    fn look_after(&mut self, t: i64) {
        const PATIENCE: i64 = 20_000_000_000;
        let Some(r) = &mut self.roll else { return };
        if let Some(newest) = r.left() {
            match newest {
                Some(path) => self.older = Some(small(move || Some(path))),
                None => self.thumb = None, // all of them were deleted
            }
            if std::mem::take(&mut self.rests) {
                self.open();
            }
        } else if r.viewing() && !self.rests && self.live && t - r.since > PATIENCE {
            self.rests = true;
            self.close();
        }
    }

    // ---- controls ----

    fn say(&mut self, what: &str) {
        self.hint = Some((what.into(), now() + 1_400_000_000));
    }
    /// What must not be missed: it stays until the screen is touched.
    fn notice(&mut self, what: &str) {
        log(what);
        self.hint = Some((what.into(), STAYS));
    }
    /// The text over the picture and its strength.
    pub fn hint(&self, t: i64) -> Option<(String, f32)> {
        if self.night.is_some() {
            return Some(("Hold Still".into(), 1.0));
        }
        if let Some(end) = self.count {
            return Some((((end - t) / 1_000_000_000 + 1).to_string(), 1.0));
        }
        self.hint.as_ref().map(|h| (h.0.clone(), (ms(h.1 - t) as f32 / 200.0).clamp(0.0, 1.0)))
    }
    fn enter(&mut self, mode: Mode) {
        let i = MODES.iter().position(|m| m.0 == mode).unwrap_or(1);
        if self.filming.is_some() || self.night.is_some() {
            return;
        }
        (self.mode, self.count, self.more, self.pro_tools) = (mode, None, false, false);
        self.slide.go(i as f32, 280.0, now());
        self.reform();
        if let Some(q) = &mut self.qr {
            q.forget();
        }
    }
    /// The picture's form follows from the mode and the size.
    fn reform(&mut self) {
        let shape = match self.size {
            _ if self.mode == Mode::Video || self.filming.is_some() => Shape::Tall,
            0 => Shape::Normal,
            1 => Shape::Tall,
            _ => Shape::Square,
        };
        if shape != self.shape {
            (self.shape_was, self.shape, self.reshape) = (self.shape, shape, Anim::at(0.0));
            self.reshape.go(1.0, 280.0, now());
            self.spot = None;
        }
    }
    fn flip(&mut self) {
        if self.filming.is_none() {
            (self.front, self.zoom, self.spot) = (!self.front, 1.0, None);
        }
    }
    fn set_zoom(&mut self, z: f32) {
        // a video stays with its lens
        let widest = if self.front || self.filming.is_some() && self.lens == c"0" { 1.0 } else { WIDE };
        let closest = if self.filming.is_some() && self.lens == c"2" { 0.99 } else { CLOSEST };
        self.zoom = z.clamp(widest, closest);
    }
    fn tool(&mut self, i: usize) {
        let next = |v: &mut usize, n: usize| {
            *v = (*v + 1) % n;
            *v
        };
        match (self.more, i) {
            (false, 0) if self.mode == Mode::Video => {
                self.light = !self.light;
                self.say(if self.light { "Light On" } else { "Light Off" });
            }
            (false, 0) if self.flashes() => {
                let i = next(&mut self.flash, FLASHES.len());
                self.say(&format!("Flash {}", FLASHES[i].1));
            }
            (false, 0) if self.mode == Mode::Pro => self.say("Flash Needs ISO and Shutter on Auto"),
            (false, 1) => {
                let i = next(&mut self.timer, TIMERS.len());
                self.say(&format!("Timer {}", TIMERS[i].1));
            }
            (false, 2) if self.mode != Mode::Video => {
                let i = next(&mut self.size, SIZES.len());
                self.reform();
                self.say(&format!("Size {}", SIZES[i].0));
                self.settings.size = i;
                self.remember();
            }
            (false, 3) => {
                self.grid = !self.grid;
                self.say(if self.grid { "Grid On" } else { "Grid Off" });
                self.settings.grid = self.grid;
                self.remember();
            }
            (false, 4) => (self.more, self.located) = (true, phone::location_allowed()),
            (true, 0) => self.more = false,
            (true, 1) => {
                self.codes = !self.codes;
                self.say(if self.codes { "QR Codes On" } else { "QR Codes Off" });
            }
            (true, 2) => {
                let i = next(&mut self.look, LOOKS.len());
                self.say(&format!("Detail {}", LOOKS[i].1));
            }
            (true, 3) if !self.located => self.say("Location Is Off in Settings"),
            (true, 3) => {
                self.settings.location = !self.settings.location;
                self.say(if self.settings.location { "Location On" } else { "Location Off" });
                self.remember();
            }
            (true, 4) => {
                self.settings.sound = !self.settings.sound;
                self.say(if self.settings.sound { "Shutter Sound On" } else { "Shutter Sound Off" });
                self.remember();
            }
            _ => {}
        }
    }
    fn remember(&mut self) {
        if self.settings.location {
            phone::follow(log);
        }
        if let Err(e) = self.settings.save() {
            log(&format!("settings: {e}")); // they hold until the end
        }
    }
    fn tap(&mut self, x: f32, y: f32) {
        if self.code(now()).is_some_and(|c| c.1) && view::open_code(self).grow(4.0).has(x, y) {
            return self.open_code();
        }
        if let Some(i) = (0..4).find(|&i| view::zoom_button(self, i).grow(2.5).has(x, y)) {
            return self.set_zoom(ZOOMS[i]);
        }
        if y < view::PANEL {
            if view::finder(self).has(x, y) && !view::pill(self).has(x, y) {
                self.focus(x, y);
            }
        } else if view::MODES.has(x, y) {
            let i = self.slide.to + ((x - 193.5) / view::MODE_WIDTH).round();
            if let Some(m) = MODES.get(i.max(0.0) as usize).filter(|_| i >= 0.0) {
                self.enter(m.0);
            }
        } else if view::THUMB.has(x, y) {
            if self.locked {
                self.say("Unlock to See Your Photos");
            } else {
                self.look_back = self.filming.is_none() && self.night.is_none();
            }
        } else if view::FLIP.has(x, y) {
            self.flip();
        } else if let Some(i) = (0..5).filter(|_| self.mode == Mode::Pro).find(|&i| view::tab(i).grow(1.0).has(x, y)) {
            // the fifth one swaps the dial for the tools, and back; so does choosing a dial
            (self.dial, self.pro_tools, self.more) = if i < 4 { (i, false, false) } else { (self.dial, !self.pro_tools, false) };
        } else if self.mode != Mode::Pro || self.pro_tools {
            if let Some(i) = (0..5).find(|&i| view::tool(self, i).grow(1.0).has(x, y)) {
                self.tool(i);
            }
        }
    }
    fn focus(&mut self, x: f32, y: f32) {
        let f = view::finder(self);
        let (w, h, turn, mirror) = self.preview.as_ref().map_or((3, 4, 0, false), |p| (p.w, p.h, p.turn, p.mirror));
        let part = narrow(cover(w, h, f.w / f.h, turn, mirror), self.closer());
        let t = now();
        self.spot = Some(Spot { x, y, at: inside(part, (x - f.x) / f.w, (y - f.y) / f.h), ev: 0.0, born: t, touched: t });
    }
    fn open_code(&mut self) {
        let code = self.qr.as_mut().and_then(|q| q.code(now()).map(str::to_string));
        if let Some(code) = code.filter(|c| qr::name(c).1) {
            elsewhere(move || open_link(&code));
        }
    }
    /// What the QR code in the picture says, and whether it can be opened.
    pub fn code(&mut self, t: i64) -> Option<(String, bool)> {
        if !self.codes || self.mode != Mode::Photo || self.filming.is_some() {
            return None;
        }
        self.qr.as_mut()?.code(t).map(|c| (qr::name(c).0.to_string(), qr::name(c).1))
    }
    fn gesture(&mut self, g: Gesture) {
        match (g, self.zone) {
            (Gesture::DoubleTap(x, y), Zone::Finder) if view::finder(self).has(x, y) => self.flip(),
            // two quick presses of a button are two
            (Gesture::Tap(x, y) | Gesture::DoubleTap(x, y), _) => self.tap(x, y),
            (Gesture::Pinch { by, .. }, Zone::Finder | Zone::Zoom) => self.set_zoom(self.zoom * by),
            (Gesture::Drag { dx, .. }, Zone::Zoom) => self.set_zoom(self.zoom * (dx / 60.0).exp2()),
            (Gesture::Drag { dx, .. }, Zone::Dial) => {
                let last = DIALS[self.dial].1.len() as f32 - 1.0;
                self.turned = (self.turned - dx / view::STEP).clamp(0.0, last);
                self.dials[self.dial] = self.turned.round() as usize;
            }
            (Gesture::Drag { dx, dy, .. }, Zone::Finder | Zone::Modes) => self.drag(dx, dy),
            _ => {}
        }
    }
    /// Over the picture: up and down for the brightness beside the ring, sideways for another mode.
    fn drag(&mut self, dx: f32, dy: f32) {
        self.dragged = (self.dragged.0 + dx, self.dragged.1 + dy);
        let (x, y) = self.dragged;
        if self.swiped {
            return; // one swipe is one mode
        }
        if y.abs() > x.abs() {
            if let Some(s) = self.spot.as_mut().filter(|s| now() - s.touched < RING_STAYS) {
                (s.ev, s.touched) = ((s.ev - dy / 160.0).clamp(-1.0, 1.0), now());
            }
        } else if x.abs() > 40.0 {
            self.swiped = true;
            let to = self.slide.to as i32 + if x < 0.0 { 1 } else { -1 };
            if let Some(m) = usize::try_from(to).ok().and_then(|i| MODES.get(i)) {
                self.enter(m.0);
            }
        }
    }

    // ---- news ----

    fn count_room(&mut self) {
        let pretended = self.o.full.is_some_and(|s| now() > self.born + s * 1_000_000_000);
        (self.room, self.counted) = (if pretended { Some(0) } else { save::room(&self.o.out) }, now());
    }
    /// There is no room for what the shutter would take now.
    pub fn full(&self) -> bool {
        let video = self.mode == Mode::Video || self.filming.is_some();
        self.room.is_some_and(|r| r < if video { video::ROOM } else { ROOM })
    }
    /// What fits on the disk, in words.
    pub fn left(&self) -> String {
        match (self.room, self.mode) {
            (None, _) => String::new(),
            _ if self.full() => "Storage Full".into(),
            // a video ends while there is still room to finish it
            (Some(room), Mode::Video) => match room.saturating_sub(video::ROOM) / (BITS as u64 / 8 * 60) {
                minutes if minutes < 120 => format!("{minutes} min left"),
                minutes => format!("{} h left", save::grouped(minutes / 60)),
            },
            // ponytail: 4 MB a photo; the mean of the last ones would be nearer
            (Some(room), _) => format!("{} left", save::grouped(room / 4_000_000)),
        }
    }
    /// What the camera and the writer have to tell.
    pub fn news(&mut self) {
        while let Ok(e) = self.lines.events.try_recv() {
            match e {
                Event::Opened(p) => (self.preview, self.trouble, self.opened) = (Some(p), None, true),
                Event::Closed => {
                    if let Some(n) = &mut self.night {
                        n.left = 1; // what has not come by now never will: the photo is made from the rest
                        self.night(None);
                    }
                    self.closing = self.closing.saturating_sub(1);
                    self.frames.clear(); // before the reader they come from
                    self.preview = None;
                }
                Event::Photo(p) if p.shot.touched == self.unwanted => {
                    self.spare = Some(p).filter(|_| !self.film_runs);
                }
                // its finger is still down and may yet want a video
                Event::Photo(p) if self.may_film(p.shot.touched) => {
                    if let Some(other) = self.spare.replace(p) {
                        self.keep(other);
                    }
                }
                Event::Photo(p) if p.shot.frames > 1 => self.night(Some(p)),
                Event::Photo(p) => self.keep(p),
                Event::Filming => (self.film_runs, self.spare) = (true, None),
                Event::NoPhoto if self.night.is_some() => self.night(None),
                Event::NoPhoto => self.say("Photo Not Taken"),
                Event::Video(touched, result) => self.video(touched, result),
                Event::Rescued => self.notice("Unfinished Video Saved"),
                Event::Failed(t) => {
                    log(match &t {
                        Trouble::Busy => "another app has the camera",
                        Trouble::Broken(why) => why,
                    });
                    (self.trouble, self.filming, self.count, self.early, self.night) = (Some(t), None, None, None, None);
                }
            }
        }
        while let Ok(s) = self.lines.saved.try_recv() {
            self.unsaved = self.unsaved.saturating_sub(1);
            match &s.result {
                Ok(path) => log(&format!("saved {:.0} ms after the touch: {}", ms(s.at - s.photo.shot.touched), path.display())),
                Err(e) => {
                    log(&format!("not saved: {e}"));
                    let full = e.kind() == std::io::ErrorKind::StorageFull;
                    self.notice(if full { "Not Saved: Storage Is Full" } else { "The Photo Couldn't Be Saved" });
                }
            }
            if s.plain {
                self.notice("Saved Unprocessed: libturbojpeg Is Missing");
            }
            if let Some(b) = &mut self.bench {
                b.saved(s, self.o.keep);
            }
            self.count_room();
        }
        if let Some((w, h, px)) = self.older.as_ref().and_then(|o| o.try_recv().ok()) {
            (self.older, self.thumb) = (None, Some(Tex::rgba(w, h, &px)));
        }
    }
    fn keep(&mut self, p: Photo) {
        log(&format!(
            "photo: exposed {:.0} ms, in memory {:.0} ms after the touch, {} kB, metered ISO {} and {:.1} ms, held {}",
            ms(p.exposed - p.shot.touched),
            ms(p.arrived - p.shot.touched),
            p.jpeg.len() / 1000,
            cam::ISO.load(Relaxed),
            ms(cam::TIME.load(Relaxed)),
            p.shot.held
        ));
        let writer = if p.more.is_empty() { &self.lines.photos } else { &self.lines.nights };
        match writer.send(p) {
            Ok(()) => self.unsaved += 1,
            // the writers run as long as we do, or should: better no camera than photos that are lost
            Err(_) => self.trouble = Some(Trouble::Broken("the photos' writer is gone".into())),
        }
    }
    /// A finger that is still on the shutter and may yet turn its photo into a video.
    fn may_film(&self, touched: i64) -> bool {
        let alone = self.mode == Mode::Photo && self.filming.is_none() && self.timer == 0;
        alone && touched != self.tried && self.shutter.is_some_and(|s| s.1 == touched)
    }
    fn video(&mut self, touched: i64, result: Result<video::Done, String>) {
        if let Some(p) = self.spare.take() {
            self.keep(p); // no picture of the video was recorded: at least there is the photo
        }
        if self.filming == Some(touched) {
            self.cut_film(); // it ended by itself
        }
        self.count_room();
        let full = self.room.is_some_and(|r| r < video::ROOM);
        match result {
            Ok(d) => {
                log(&format!(
                    "video: {} frames in {:.1} s, {:.1} MB, first exposed {:.0} ms after the touch{}: {}",
                    d.frames,
                    ms(d.long) / 1e3,
                    d.bytes as f64 / 1e6,
                    ms(d.delay),
                    d.mute.as_ref().map_or(String::new(), |why| format!(", WITHOUT SOUND ({why})")),
                    d.path.display()
                ));
                match (&d.short, d.mute.is_some()) {
                    _ if full => self.notice("Storage Is Full: Video Saved"),
                    (Some(why), _) => {
                        log(&format!("the video ended early: {why}"));
                        self.notice("The Video Ended Early: Saved up to There");
                    }
                    (None, true) => self.say("Video Saved Without Sound"),
                    (None, false) => self.say("Video Saved"),
                }
            }
            Err(e) => {
                log(&format!("video: {e}"));
                self.notice("The Video Couldn't Be Saved");
            }
        }
    }
    /// After the driver has crashed or hangs, only a new process has a working one.
    fn again(&mut self) {
        let end = now() + 2_000_000_000;
        while self.unsaved > 0 && now() < end {
            self.news();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        start_again();
    }
}

impl ui::App for Camera {
    fn draw(&mut self, c: &mut Canvas) -> bool {
        let t = now();
        if self.look_back && self.unsaved == 0 {
            self.look_back = false;
            self.roll.get_or_insert_with(|| Roll::new(&self.o.places)).open(&self.o.places);
        }
        if self.roll.as_mut().is_some_and(Roll::begin) {
            self.say("No Photos Yet");
        }
        if self.drawn == 0 {
            log("the window is drawn");
        }
        self.drawn += 1;
        self.news();
        phone::keys(self.shutter_keys());
        if service::asked() != self.asked {
            self.asked = service::asked();
            self.guard(self.pattern.is_none() && service::locked());
        }
        if self.filming.is_some() || self.count.is_some() || self.night.is_some() {
            phone::awake_until(t + AWAKE);
        }
        if self.filming.is_some() && t - self.counted > 1_000_000_000 {
            self.count_room();
            if self.full() {
                self.cut_film(); // the normal way, while there is room to finish it; what is said comes with its end
            }
        }
        if let Some(g) = self.gestures.tick(t) {
            self.gesture(g);
        }
        if let Some(f) = self.preview.as_mut().and_then(Preview::newest) {
            self.frames.push_back(f);
            if self.frames.len() > 3 {
                self.frames.pop_front();
            }
        }
        // the pictures of the lens before were given back when it closed
        if self.opened && !self.live && !self.frames.is_empty() {
            (self.live, self.lived) = (true, t);
            log("first picture of the camera is drawn");
            if self.frozen.is_none() {
                self.dawn = Anim::at(0.0);
                self.dawn.go(1.0, 180.0, t);
            }
            if let Some(f) = &mut self.frozen {
                f.strength.go(0.0, 220.0, t);
            }
            if self.first == 0 {
                self.first = t;
                if self.bench.is_some() || self.o.measure {
                    ui::measure(self.bench.is_some());
                }
            }
        }
        // a photo waits until the exposure has settled, but not for ever
        if let Some(at) = self.early.filter(|_| self.live && (self.mode == Mode::Video || cam::settled() || ms(t - self.lived) > 1500.0)) {
            log(&format!("the early touch counts now, {:.0} ms after the first picture", ms(t - self.lived)));
            self.go(at);
            self.early = None;
        }
        self.frozen.take_if(|f| f.strength.to == 0.0 && !f.strength.moving(t));
        if let Some((_, since)) = self.shutter {
            // a finger that stays wants a video; the photo it took on the way is dropped
            let alone = self.mode == Mode::Photo && self.live && self.filming.is_none() && self.timer == 0;
            if alone && ms(t - since) > 380.0 && since != self.tried {
                self.tried = since;
                if self.film(since, true) {
                    self.unwanted = since;
                }
            }
        }
        if self.count.is_some_and(|end| t >= end) {
            self.count = None;
            self.go(t);
        }
        self.spot.take_if(|s| t - s.touched > SPOT_STAYS);
        self.settle(c);
        self.tests(c, t);

        let (turn, mirror, closer) = self.preview.as_ref().map_or((0, false, 1.0), |p| (p.turn, p.mirror, self.closer()));
        if let Some(tex) = self.pattern.as_ref().or(self.frames.back().map(|f| &*f.tex)) {
            if self.snap {
                self.thumb = Some(c.copy(tex, narrow(cover(tex.w, tex.h, 1.0, turn, mirror), closer), 150, 150));
                self.snap = false;
            }
            if self.codes && self.mode == Mode::Photo && self.filming.is_none() && self.bench.is_none() {
                let part = narrow(cover(tex.w, tex.h, 0.75, turn, false), closer);
                self.qr.get_or_insert_with(Qr::start).look(c, tex, part, t);
            }
        }
        self.hint.take_if(|h| h.1 < t);
        if !self.roll.as_ref().is_some_and(Roll::covers) {
            view::draw(self, c, t);
        }
        let looks = self.roll.as_mut().is_some_and(|r| r.draw(c, (view::THUMB, 16.0)));
        self.look_after(t);

        // everything that moves by itself
        self.o.shot.is_some()
            || looks
            || [&self.dawn, &self.blink, &self.pop, &self.slide, &self.reshape].iter().any(|a| a.moving(t))
            || self.hint.as_ref().is_some_and(|h| h.1 != STAYS)
            || self.night.is_some()
            || self.o.window.is_some()
            || self.count.is_some()
            || self.shutter.is_some()
            || self.touching.is_some()
            || self.spot.as_ref().is_some_and(|s| t - s.touched < RING_STAYS + 300_000_000)
            || self.frozen.is_some()
            || self.early.is_some()
    }

    fn touch(&mut self, t: &Touch) {
        phone::awake_until(now() + AWAKE);
        if self.shutter.is_none() && self.roll.as_mut().is_some_and(|r| r.touch(t)) {
            return;
        }
        if t.phase == Phase::Down {
            self.hint.take_if(|h| h.1 == STAYS);
        }
        if self.trouble.is_some() {
            if t.phase == Phase::Down && view::AGAIN.has(t.x, t.y) {
                if matches!(self.trouble, Some(Trouble::Broken(_))) {
                    self.again();
                }
                self.trouble = None;
                self.close();
                self.open();
            } else if t.phase == Phase::Down && view::STOCK.has(t.x, t.y) {
                let _ = open_stock_camera().inspect_err(|e| log(e)); // it goes before we do
                self.done = true;
            }
            return;
        }
        match t.phase {
            // a finger's width around the button counts as well
            Phase::Down if self.shutter.is_none() && view::SHUTTER.grow(10.0).has(t.x, t.y) => {
                self.shutter = Some((t.id, t.at));
                self.press(t.at);
                log(&format!("the touch was here after {:.1} ms", ms(now() - t.at)));
                return;
            }
            Phase::Up | Phase::Cancel if self.shutter.is_some_and(|s| s.0 == t.id) => return self.lift(),
            _ if self.shutter.is_some_and(|s| s.0 == t.id) => return,
            _ => {}
        }
        if t.phase == Phase::Down && self.touching.is_none() {
            self.zone = if view::pill(self).grow(6.0).has(t.x, t.y) {
                Zone::Zoom
            } else if t.y < view::PANEL {
                Zone::Finder
            } else if view::MODES.has(t.x, t.y) {
                Zone::Modes
            } else if self.mode == Mode::Pro && !self.pro_tools && view::DIAL.grow(1.0).has(t.x, t.y) {
                Zone::Dial
            } else {
                Zone::Buttons
            };
            (self.dragged, self.swiped, self.turned) = ((0.0, 0.0), false, self.dials[self.dial] as f32);
        }
        self.touching = matches!(t.phase, Phase::Down | Phase::Move).then_some((t.x, t.y));
        if let Some(g) = self.gestures.touch(t) {
            self.gesture(g);
        }
    }

    /// A volume key is the shutter, either one. Only its going down counts, and only while the other is up: a key
    /// that is held takes one photo.
    fn key(&mut self, code: u32, down: bool) {
        // 114 and 115 as the kernel counts; a compositor that counts as X11 does adds 8
        if !matches!(code, 114 | 115 | 122 | 123) {
            return log(&format!("key {code}: not for the camera"));
        }
        phone::awake_until(now() + AWAKE);
        if pressed(&mut self.keys, code, down) && self.shutter_keys() {
            self.hint.take_if(|h| h.1 == STAYS);
            self.press(now());
        }
    }

    fn visible(&mut self, on: bool) {
        self.keys = [false; 2];
        log(if on { "in sight" } else { "out of sight" });
        self.seen(on);
        if on {
            self.guard(self.pattern.is_none() && service::locked());
            self.count_room();
        }
        if on && matches!(self.trouble, Some(Trouble::Busy)) {
            self.trouble = None; // coming back is the second try
        }
        if !on {
            self.lift();
            self.cut_film();
            self.roll.iter_mut().for_each(Roll::pause);
            (self.count, self.shutter, self.touching, self.frozen, self.early) = (None, None, None, None, None);
        }
        self.rests = false;
        if self.pattern.is_none() && self.trouble.is_none() {
            if on {
                self.open();
            } else {
                self.close();
            }
        }
    }
    fn done(&mut self) -> bool {
        self.done || self.o.until.is_some_and(|t| now() > t) || self.o.window.is_some_and(|s| now() > self.born + s)
    }
}

impl Camera {
    /// --bench, --press, --film, --hang, --shot and --script.
    fn tests(&mut self, c: &mut Canvas, t: i64) {
        use ui::script::Act;
        for act in self.script.iter().flat_map(Receiver::try_iter).collect::<Vec<_>>() {
            match act {
                Act::Touch(t) => self.touch(&t),
                Act::Shot(to) => ui::save_frame(to),
                Act::Close => self.done = true,
                Act::Other(what) if what == "busy" => self.trouble = Some(Trouble::Busy),
                Act::Other(what) if what == "lock" => self.guard(true),
                // `key 115` goes down, `key 115 up` comes up
                Act::Other(what) if what.starts_with("key ") => {
                    let code = what.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
                    self.key(code, !what.ends_with(" up"));
                }
                _ => {}
            }
        }
        if let Some(b) = &mut self.bench {
            let light = if b.wants_light() { self.frames.back().map(|f| c.brightness(&f.tex)) } else { None };
            let touches = b.step(t, self.first, light);
            self.done |= touches.is_none();
            (0..touches.unwrap_or(0)).for_each(|_| self.shoot(now()));
        }
        if self.o.press && t > self.born + 1_000_000_000 {
            self.o.press = false;
            self.press(t);
            match self.filming {
                Some(_) => self.filming = Some(t - 83_000_000_000), // 1:23
                None => self.shutter = Some((0, t)),
            }
        }
        if let (Some(seconds), true) = (self.o.film, self.first != 0) {
            let since = t - self.first - 1_500_000_000;
            if since > seconds * 1_000_000_000 {
                self.o.film = None;
                self.cut_film();
            } else if since > 0 && self.filming.is_none() && !self.film(now(), false) {
                self.o.film = None;
            }
        }
        if self.o.hang && self.first != 0 {
            self.o.hang = false;
            let _ = self.lines.orders.send(Order::Hang);
        }
        if t > self.born + 1_040_000_000 {
            self.o.shot.take().into_iter().for_each(ui::save_frame);
        }
    }
}

/// Notes that a volume key went down or came up. True: it is newly down, and the other one is up.
fn pressed(keys: &mut [bool; 2], code: u32, down: bool) -> bool {
    let i = code as usize % 2;
    let was = std::mem::replace(&mut keys[i], down);
    down && !was && !keys[1 - i]
}
pub fn lens(front: bool, zoom: f32) -> &'static CStr {
    match zoom {
        _ if front => c"1",
        z if z < 1.0 => c"2",
        _ => c"0",
    }
}
/// The middle of a part, `by` times closer.
pub fn narrow(p: Part, by: f32) -> Part {
    let mid = [0, 1].map(|k| (p[0][k] + p[2][k]) / 2.0);
    p.map(|c| [0, 1].map(|k| mid[k] + (c[k] - mid[k]) / by))
}
/// The place in the stored picture that is shown at x, y (0 to 1) of a part of it.
fn inside(p: Part, x: f32, y: f32) -> [f32; 2] {
    [0, 1].map(|k| {
        let (up, down) = (p[0][k] + (p[1][k] - p[0][k]) * x, p[3][k] + (p[2][k] - p[3][k]) * x);
        (up + (down - up) * y).clamp(0.0, 1.0)
    })
}

/// The photo that was taken last, small, for the button that leads to it.
fn newest_photo(dir: std::path::PathBuf) -> Receiver<Small> {
    small(move || {
        // their names are the time they were taken at
        let names = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|f| f.path());
        names.filter(|p| p.extension().is_some_and(|e| e == "jpg")).max()
    })
}
/// Width, height and pixels.
type Small = (i32, i32, Vec<u8>);
fn small(find: impl FnOnce() -> Option<std::path::PathBuf> + Send + 'static) -> Receiver<Small> {
    let (tell, small) = std::sync::mpsc::channel();
    let body = move || {
        let item = find().map(|path| library::index::Item { path, ..Default::default() });
        if let Some(px) = item.and_then(|i| library::decode::thumb(&i, 150).ok()) {
            let _ = tell.send((px.width() as i32, px.height() as i32, px.into_raw())); // the window may be gone
            ui::wake();
        }
    };
    let _ = std::thread::Builder::new().name("small picture".into()).spawn(body); // without it the place stays as it is
    small
}
/// This program from its beginning, with a window at once. Comes back only when that fails.
pub fn start_again() {
    use std::os::unix::process::CommandExt;
    let args = std::env::args_os().skip(1).filter(|a| a != "--failed" && a != "--hang" && a != "--service");
    let e = std::env::current_exe().map(|me| Command::new(me).args(args).exec());
    log(&format!("starting again: {e:?}"));
}
// Out of the sandbox no other program can be started, so these two are asked for over D-Bus.
fn open_stock_camera() -> Result<(), String> {
    Bus::open(true)?.call([c"com.jolla.camera", c"/", c"com.jolla.camera.ui"], c"showViewfinder", &[Arg::Text(c"")]).map(drop)
}
/// With the program that the phone has for such links.
fn open_link(link: &str) -> Result<(), String> {
    const FILES: &CStr = c"org.sailfishos.fileservice";
    let link = CString::new(link).map_err(|e| e.to_string())?;
    Bus::open(true)?.call([FILES, c"/", FILES], c"openUrl", &[Arg::Text(&link)]).map(drop)
}
fn elsewhere(work: impl FnOnce() -> Result<(), String> + Send + 'static) {
    let body = || {
        let _ = work().inspect_err(|e| log(e));
    };
    let _ = std::thread::Builder::new().name("opening".into()).spawn(body); // then nothing opens, and the camera goes on
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_held_key_is_one_press() {
        let mut keys = [false; 2];
        assert!(pressed(&mut keys, 115, true));
        assert!(!pressed(&mut keys, 115, true)); // the compositor repeats it
        assert!(!pressed(&mut keys, 114, true)); // the other one meanwhile
        assert!(!pressed(&mut keys, 115, false) && !pressed(&mut keys, 114, false));
        assert!(pressed(&mut keys, 114, true));
    }
    #[test]
    fn lens_follows_the_zoom() {
        assert_eq!([lens(false, 0.7), lens(false, 0.99), lens(false, 1.0), lens(true, 0.7)], [c"2", c"2", c"0", c"1"]);
    }
    #[test]
    fn taps_find_their_place() {
        // a lying picture turned upright by a quarter: the screen's top left is the stored bottom left
        let p = cover(1440, 1080, 0.75, 1, false);
        assert_eq!(inside(p, 0.0, 0.0), [0.0, 1.0]);
        assert_eq!(inside(p, 1.0, 0.0), [0.0, 0.0]);
        assert_eq!(inside(p, 0.5, 1.0), [1.0, 0.5]);
        assert_eq!(inside(narrow(p, 2.0), 0.0, 0.0), [0.25, 0.75]);
        assert_eq!(inside(p, 2.0, -1.0), [0.0, 0.0]); // never outside
    }
}
