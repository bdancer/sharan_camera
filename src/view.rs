//! What the camera looks like: sizes and words from the design, in units (387 across the screen).
use crate::app::{narrow, Camera, Mode, Shape, DIALS, FLASHES, LOOKS, MODES as NAMES, NIGHT_LASTS, RING_STAYS, SIZES, TIMERS, WIDE, ZOOMS};
use crate::cam::{self, Trouble};
use crate::qr::fitted;
use ui::anim::ease;
use ui::sys::ms;
use ui::theme::Theme;
use ui::{cover, fade, icon, rgb, Align, Canvas, Color, Rect, Weight, WHITE};

/// Recording is red in every theme, and the camera itself black.
const RED: Color = rgb(0xF7768E);
const BLACK: Color = rgb(0);
/// What cannot be used now is drawn weakly.
const WEAK: f32 = 0.35;
const SEMI: Weight = Weight::Semibold;

/// Where the controls begin.
pub const PANEL: f32 = 560.0;
pub const SHUTTER: Rect = Rect::around(193.5, 666.0, 84.0, 84.0);
pub const THUMB: Rect = Rect::new(40.0, 638.0, 56.0, 56.0);
pub const FLIP: Rect = Rect::new(291.0, 638.0, 56.0, 56.0);
pub const AGAIN: Rect = Rect::around(193.5, 356.0, 240.0, 52.0);
pub const STOCK: Rect = Rect::around(193.5, 418.0, 240.0, 52.0);
pub const MODES: Rect = Rect::new(0.0, 567.0, 387.0, 46.0);
pub const MODE_WIDTH: f32 = 78.0;
pub const DIAL: Rect = Rect::new(16.0, 786.0, 355.0, 44.0);
/// From one value of the dial to the next.
pub const STEP: f32 = 36.0;
/// The five tools. The Pro mode has them where its dial is, as high as that.
pub fn tool(v: &Camera, i: usize) -> Rect {
    let (y, h) = if v.mode == Mode::Pro { (DIAL.y, DIAL.h) } else { (736.0, 64.0) };
    Rect::new(16.0 + 72.6 * i as f32, y, 64.6, h)
}
/// The Pro mode's four settings, and Tools.
pub fn tab(i: usize) -> Rect {
    Rect::new(16.0 + 72.6 * i as f32, 736.0, 64.6, 44.0)
}
/// Between the notch, which ends at 24.75, and the picture lie 16 units at least.
fn place(s: Shape) -> Rect {
    match s {
        Shape::Normal => Rect::new(0.0, 44.0, 387.0, 516.0),
        Shape::Tall => Rect::new(0.0, 44.0, 387.0, 680.0),
        Shape::Square => Rect::new(0.0, 108.0, 387.0, 387.0),
    }
}
/// Where the picture is when it has come to rest.
pub fn finder(v: &Camera) -> Rect {
    place(v.shape)
}
pub fn pill(v: &Camera) -> Rect {
    Rect::around(193.5, if v.shape == Shape::Square { 463.0 } else { 524.0 }, 180.0, 48.0)
}
pub fn zoom_button(v: &Camera, i: usize) -> Rect {
    let p = pill(v);
    Rect::new(p.x + 4.0 + 44.0 * i as f32, p.y + 4.0, 40.0, 40.0)
}
/// The card that says what a QR code holds, and its button.
fn card(v: &Camera) -> Rect {
    Rect::new(24.0, pill(v).y - 12.0 - 56.0, 339.0, 56.0)
}
pub fn open_code(v: &Camera) -> Rect {
    let c = card(v);
    Rect::new(c.x + c.w - 8.0 - 76.0, c.y + 8.0, 76.0, 40.0)
}

pub fn draw(v: &mut Camera, c: &mut Canvas, t: i64) {
    let code = v.code(t);
    v.theme = ui::theme::on_black();
    let v = &*v;
    let moved = v.reshape.value(t);
    let area = place(v.shape_was).to(finder(v), moved);
    picture(v, c, area, t);
    // beside the notch is only information
    let words = match (v.filming, v.mode) {
        (Some(since), _) => {
            let s = (t - since).max(0) / 1_000_000_000;
            c.rect(Rect::around(23.0, 22.0, 10.0, 10.0), 5.0, RED);
            c.text(&format!("{}:{:02}", s / 60, s % 60), 34.0, 22.0, (13.0, SEMI), Align::Left, v.theme.on);
            String::new()
        }
        (_, Mode::Video) => format!("1440p {}", cam::rate()),
        (_, Mode::Night) => format!("Night {} s", NIGHT_LASTS / 1_000_000_000),
        _ => format!("{} MP", v.megapixels()),
    };
    if v.trouble.is_none() {
        c.text(&words, 18.0, 22.0, (13.0, SEMI), Align::Left, v.theme.on);
        c.text(&v.left(), c.w - 18.0, 22.0, (13.0, SEMI), Align::Right, if v.full() { RED } else { v.theme.on });
    }

    let over = v.shape == Shape::Tall; // the controls lie on the picture
    let strength = match (v.shape_was == Shape::Tall, over) {
        (true, true) => 1.0,
        (false, true) => moved,
        (true, false) => 1.0 - moved,
        _ => 0.0,
    };
    if strength > 0.0 {
        let (from, to) = (fade(BLACK, 0.667 * strength), fade(BLACK, 0.8 * strength));
        c.gradient(Rect::new(0.0, PANEL, c.w, 18.0), fade(BLACK, 0.0), from);
        c.gradient(Rect::new(0.0, PANEL + 18.0, c.w, c.h - PANEL - 18.0), from, to);
    }
    match &v.trouble {
        Some(Trouble::Busy) => trouble(&v.theme, c, ["Another App Has the Camera", "Close that app, then try again.", ""]),
        Some(Trouble::Broken(_)) => {
            trouble(&v.theme, c, ["The Camera Didn't Start", "Try it again. If that doesn't help,", "use the original Camera."])
        }
        None => zoom(v, c, moved),
    }
    if let Some((text, opens)) = code.filter(|_| v.trouble.is_none()) {
        qr(v, c, &text, opens);
    }
    if let Some((text, strength)) = v.hint(t) {
        let w = c.width(&text, (14.0, SEMI)) + 28.0;
        c.rect(Rect::around(193.5, 74.5, w, 29.0), 14.5, fade(v.theme.sheet, 0.8 * strength));
        c.text(&text, 193.5, 74.5, (14.0, SEMI), Align::Center, fade(v.theme.on, strength));
    }

    if v.filming.is_none() {
        for (i, (mode, name)) in NAMES.into_iter().enumerate() {
            let x = 193.5 + MODE_WIDTH * (i as f32 - v.slide.value(t));
            let rest = if over { v.theme.on } else { v.theme.sub };
            let color = if v.mode == mode { v.theme.accent } else { rest };
            c.text(name, x, 590.0, (15.0, SEMI), Align::Center, color);
        }
    }
    row(v, c, t, over);
    if v.mode == Mode::Pro {
        by_hand(v, c);
    }
    if v.mode != Mode::Pro || v.pro_tools {
        tools(v, c, over);
    }
    if v.trouble.is_some() {
        // nothing down here works until the camera does
        c.rect(Rect::new(0.0, PANEL, c.w, c.h - PANEL), 0.0, fade(BLACK, 1.0 - WEAK));
    }
}

fn picture(v: &Camera, c: &mut Canvas, area: Rect, t: i64) {
    c.rect(area, 16.0, rgb(0x111111));
    if v.trouble.is_some() {
        return;
    }
    let aspect = area.w / area.h;
    let (turn, mirror, closer) = v.preview.as_ref().map_or((0, false, 1.0), |p| (p.turn, p.mirror, v.closer()));
    if let Some(p) = v.pattern.as_ref().or(v.frames.back().map(|f| &*f.tex)) {
        c.picture(p, narrow(cover(p.w, p.h, aspect, turn, mirror), closer), area, 16.0, fade(WHITE, v.dawn.value(t)));
    }
    if let Some(f) = &v.frozen {
        // it follows the finger that zooms; what it does not hold, it cannot show
        let by = (v.zoom / f.zoom).max(1.0);
        let part = narrow(cover(f.tex.w, f.tex.h, aspect, 0, false), by);
        c.picture(&f.tex, part, area, 16.0, fade(WHITE, f.strength.value(t)));
    }
    if v.grid {
        let line = fade(WHITE, 0.53);
        for k in [1.0 / 3.0, 2.0 / 3.0] {
            c.rect(Rect::around(area.x + area.w * k, area.y + area.h / 2.0, 1.0, area.h), 0.0, line);
            c.rect(Rect::around(area.x + area.w / 2.0, area.y + area.h * k, area.w, 1.0), 0.0, line);
        }
    }
    if let Some(s) = &v.spot {
        let strength = (1.0 - ms(t - s.touched - RING_STAYS) as f32 / 200.0).clamp(0.0, 1.0);
        if strength > 0.0 {
            let k = 1.4 - 0.4 * ease(ms(t - s.born) as f32 / 180.0);
            c.ring(Rect::around(s.x, s.y, 76.0 * k, 76.0 * k), 20.0 * k, 1.5, fade(WHITE, strength));
            let x = s.x + if s.x > 290.0 { -62.0 } else { 62.0 };
            let sun = s.y - 48.0 * s.ev;
            // the line keeps clear of the sun
            for (from, to) in [(s.y - 60.0, sun - 15.0), (sun + 15.0, s.y + 60.0)] {
                if to > from {
                    c.rect(Rect::new(x - 1.0, from, 2.0, to - from), 1.0, fade(WHITE, 0.53 * strength));
                }
            }
            c.icon(icon::SUN_FILLED, x, sun, 24.0, fade(WHITE, strength));
        }
    }
    let blink = v.blink.value(t);
    if blink > 0.0 {
        c.rect(area, 16.0, fade(BLACK, blink));
    }
}

fn zoom(v: &Camera, c: &mut Canvas, moved: f32) {
    let was = Rect { y: if v.shape_was == Shape::Square { 439.0 } else { 500.0 }, ..pill(v) };
    let down = was.to(pill(v), moved).y - pill(v).y;
    c.rect(Rect { y: pill(v).y + down, ..pill(v) }, 24.0, fade(v.theme.sheet, 0.55));
    let best = ZOOMS.iter().rposition(|&z| z <= v.zoom + 0.01).unwrap_or(0);
    let short = |z: f32| format!("{}", (z * 10.0).round() / 10.0).trim_start_matches('0').to_string();
    for (i, z) in ZOOMS.into_iter().enumerate() {
        let r = zoom_button(v, i);
        let (x, y) = (r.x + 20.0, r.y + 20.0 + down);
        if i == best {
            c.rect(Rect { y: r.y + down, ..r }, 20.0, fade(v.theme.sheet, 0.8));
            c.text(&format!("{}×", short(v.zoom.max(WIDE))), x, y, (13.0, SEMI), Align::Center, v.theme.accent);
        } else {
            c.text(&short(z), x, y, (13.0, SEMI), Align::Center, WHITE);
        }
    }
}

fn qr(v: &Camera, c: &mut Canvas, text: &str, opens: bool) {
    let r = card(v);
    c.rect(r, 20.0, fade(v.theme.sheet, 0.9));
    c.icon(icon::QRCODE, r.x + 28.0, r.y + 28.0, 24.0, v.theme.on);
    let room = if opens { open_code(v).x - 12.0 } else { r.x + r.w - 16.0 } - (r.x + 52.0);
    let short = fitted(text, opens, |s| c.width(s, (15.0, SEMI)) <= room);
    c.text(&short, r.x + 52.0, r.y + 20.0, (15.0, SEMI), Align::Left, v.theme.on);
    c.text("QR Code", r.x + 52.0, r.y + 39.0, (12.0, Weight::Medium), Align::Left, v.theme.sub);
    if opens {
        let b = open_code(v);
        c.rect(b, 20.0, v.theme.accent);
        c.text("Open", b.x + b.w / 2.0, b.y + 20.0, (15.0, SEMI), Align::Center, v.theme.on_accent);
    }
}

/// The last photo, the shutter and the other camera.
fn row(v: &Camera, c: &mut Canvas, t: i64, over: bool) {
    c.rect(THUMB, 16.0, chip(&v.theme, over));
    if let Some(small) = &v.thumb {
        let ((x, y), k) = (THUMB.center(), v.pop.value(t));
        c.picture(small, cover(small.w, small.h, 1.0, 0, false), Rect::around(x, y, 56.0 * k, 56.0 * k), 16.0 * k, WHITE);
    }
    let k = if v.shutter.is_some() { 0.88 } else { 1.0 };
    if let Some(n) = &v.night {
        c.ring(SHUTTER, 42.0, 4.0, fade(WHITE, 0.25));
        let part = ((t - n.since) as f32 / NIGHT_LASTS as f32).min(1.0);
        // points so close that they are a line, from the top clockwise
        for k in 0..=(part * 180.0) as i32 {
            let (y, x) = (k as f32 * 2.0f32.to_radians()).sin_cos();
            c.rect(Rect::around(193.5 + 40.0 * y, 666.0 - 40.0 * x, 4.0, 4.0), 2.0, v.theme.accent);
        }
    } else {
        c.ring(SHUTTER, 42.0, 4.0, WHITE);
    }
    let (size, corner, color) = match (v.filming.is_some(), v.mode) {
        (true, _) => (34.0, 10.0, RED),
        (_, Mode::Video) => (66.0 * k, 33.0, RED),
        _ => (66.0 * k, 33.0, WHITE),
    };
    c.rect(Rect::around(193.5, 666.0, size, size), corner, color);
    if v.filming.is_none() {
        let (back, sign) = if under(v, FLIP) { (v.theme.accent, v.theme.on_accent) } else { (chip(&v.theme, over), v.theme.on) };
        c.rect(FLIP, 28.0, back);
        c.icon(icon::REFRESH, 319.0, 666.0, 24.0, sign);
    }
}
fn chip(theme: &Theme, over: bool) -> Color {
    fade(theme.chip, if over { 0.8 } else { 1.0 })
}
/// A finger is on it.
fn under(v: &Camera, r: Rect) -> bool {
    v.touching.is_some_and(|(x, y)| r.has(x, y))
}

fn tools(v: &Camera, c: &mut Canvas, over: bool) {
    let film = v.mode == Mode::Video;
    // the sign, the word, whether it is switched to something, whether it can be used
    let first = if film {
        (icon::BOLT, if v.light { "Light On" } else { "Light Off" }, v.light, true)
    } else {
        let works = v.flashes() && v.preview.as_ref().is_none_or(|p| p.has_flash);
        let sign = if v.flash == 2 { icon::BOLT_OFF } else { icon::BOLT };
        (sign, FLASHES[v.flash].1, v.flash == 1 && works, works)
    };
    let size = if film { ("16:9", false) } else { (SIZES[v.size].0, v.size > 0) };
    let list = if v.more {
        vec![
            (icon::CHEVRON_LEFT, "Back", false, true),
            (icon::QRCODE, "QR Codes", v.codes, true),
            (icon::ADJUSTMENTS, LOOKS[v.look].1, v.look > 0, true),
            (icon::MAP_PIN, "Location", v.settings.location && v.located, v.located),
            if v.settings.sound { (icon::VOLUME, "Sound", true, true) } else { (icon::VOLUME_OFF, "Sound", false, true) },
        ]
    } else {
        vec![
            first,
            (icon::STOPWATCH, TIMERS[v.timer].1, v.timer > 0, true),
            (icon::ASPECT_RATIO, size.0, size.1, !film),
            (icon::GRID_3X3, "Grid", v.grid, true),
            (icon::SETTINGS, "More", false, true),
        ]
    };
    for (i, (sign, word, set, works)) in list.into_iter().enumerate() {
        let r = tool(v, i);
        let (x, _) = r.center();
        let strength = if works { 1.0 } else { WEAK };
        let (back, front) = if set { (v.theme.accent, v.theme.on_accent) } else { (chip(&v.theme, over), fade(v.theme.on, strength)) };
        // the corners, the sign's middle and size, the word's middle and size; all smaller in a low row
        let [round, sign_at, sign_size, word_at, word_size] =
            if r.h < 60.0 { [16.0, 14.0, 17.0, 32.0, 11.0] } else { [20.0, 22.0, 22.0, 44.0, 12.0] };
        c.rect(r, round, back);
        if works && under(v, r) {
            c.rect(r, round, fade(WHITE, 0.15));
        }
        c.icon(sign, x, r.y + sign_at, sign_size, front);
        c.text(word, x, r.y + word_at, (word_size, SEMI), Align::Center, front);
    }
}

/// The four settings of the Pro mode, Tools, and the dial for the setting that is chosen. Tools has the tools there.
fn by_hand(v: &Camera, c: &mut Canvas) {
    let more = tab(4);
    c.rect(more, 16.0, chip(&v.theme, v.shape == Shape::Tall));
    c.icon(icon::TOOL, more.center().0, more.y + 14.0, 17.0, v.theme.sub);
    c.text("Tools", more.center().0, more.y + 30.0, (14.0, SEMI), Align::Center, v.theme.on);
    if v.pro_tools {
        c.ring(more, 16.0, 2.0, v.theme.accent);
    }
    for (i, (name, values)) in DIALS.into_iter().enumerate() {
        let r = tab(i);
        let (x, _) = r.center();
        let works = i != 3 || v.preview.as_ref().is_none_or(|p| p.has_focus);
        let strength = if works { 1.0 } else { WEAK };
        c.rect(r, 16.0, chip(&v.theme, v.shape == Shape::Tall));
        if i == v.dial && !v.pro_tools {
            c.ring(r, 16.0, 2.0, v.theme.accent);
        }
        c.text(name, x, r.y + 14.0, (12.0, Weight::Medium), Align::Center, fade(v.theme.sub, strength));
        c.text(values[v.dials[i]].0, x, r.y + 30.0, (14.0, SEMI), Align::Center, fade(v.theme.on, strength));
    }
    if v.pro_tools {
        return;
    }
    let r = Rect { h: 40.0, ..DIAL };
    c.rect(r, 16.0, chip(&v.theme, v.shape == Shape::Tall));
    let (mid, _) = r.center();
    let values = DIALS[v.dial].1;
    // three lines to a step; the ones of the values are longer
    for k in 0..=(values.len() - 1) * 3 {
        let x = mid + (k as f32 / 3.0 - v.dials[v.dial] as f32) * STEP;
        if x > r.x + 10.0 && x < r.x + r.w - 10.0 {
            let h = if k % 3 == 0 { 20.0 } else { 10.0 };
            c.rect(Rect::around(x, r.y + 20.0, 1.5, h), 0.75, fade(v.theme.sub, if k % 3 == 0 { 1.0 } else { 0.5 }));
        }
    }
    c.rect(Rect::around(mid, r.y + 20.0, 3.0, 30.0), 1.5, v.theme.accent);
}

fn trouble(theme: &Theme, c: &mut Canvas, [title, line, way_out]: [&str; 3]) {
    c.icon(icon::CAMERA_OFF, 193.5, 190.0, 48.0, theme.sub);
    c.text(title, 193.5, 244.0, (20.0, SEMI), Align::Center, theme.on);
    c.text(line, 193.5, 276.0, (15.0, Weight::Medium), Align::Center, theme.sub);
    c.text(way_out, 193.5, 298.0, (15.0, Weight::Medium), Align::Center, theme.sub);
    c.rect(AGAIN, 26.0, theme.accent);
    c.text("Try Again", 193.5, 356.0, (16.0, SEMI), Align::Center, theme.on_accent);
    c.rect(STOCK, 26.0, theme.chip);
    c.text("Open Original Camera", 193.5, 418.0, (16.0, SEMI), Align::Center, theme.on);
}
