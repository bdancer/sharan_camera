//! Looks for QR codes in the live picture, a few times a second and on a thread of its own.
use std::sync::mpsc::{channel, Receiver, Sender};
use ui::{Canvas, Part, Tex};

/// Half of the live picture's size: a code across a tenth of it can still be read.
const SIZE: (i32, i32) = (540, 720);
const PAUSE: i64 = 400_000_000;
/// How long a code stays on the screen after it was last seen.
const STAYS: i64 = 2_500_000_000;

pub struct Qr {
    looks: Sender<Vec<u8>>,
    found: Receiver<Option<String>>,
    /// Drawn with the last frame and not fetched yet: fetching it at once would hold up the drawing.
    copy: Option<Tex>,
    next: i64,
    /// What it says, and when it was last seen.
    code: Option<(String, i64)>,
}
impl Qr {
    pub fn start() -> Qr {
        let ((looks, pictures), (tell, found)) = (channel::<Vec<u8>>(), channel());
        let body = move || {
            for px in pictures {
                let code = read(SIZE.0 as usize, SIZE.1 as usize, &px);
                let any = code.is_some();
                if tell.send(code).is_err() {
                    return;
                }
                if any {
                    ui::wake();
                }
            }
        };
        let _ = std::thread::Builder::new().name("QR codes".into()).spawn(body); // the camera works without it
        Qr { looks, found, copy: None, next: 0, code: None }
    }
    /// Call it with every new frame; `part` is what is seen of it, upright.
    pub fn look(&mut self, c: &mut Canvas, tex: &Tex, part: Part, t: i64) {
        if let Some(copy) = self.copy.take() {
            let _ = self.looks.send(c.pixels(&copy)); // without the thread nothing is found
            self.next = t + PAUSE;
        } else if t > self.next {
            self.copy = Some(c.copy(tex, part, SIZE.0, SIZE.1));
        }
    }
    pub fn code(&mut self, t: i64) -> Option<&str> {
        while let Ok(found) = self.found.try_recv() {
            if let Some(text) = found {
                self.code = Some((text, t));
            }
        }
        self.code.take_if(|c| c.1 + STAYS < t);
        self.code.as_ref().map(|c| c.0.as_str())
    }
    pub fn forget(&mut self) {
        (self.code, self.copy) = (None, None);
    }
}
fn read(w: usize, h: usize, rgba: &[u8]) -> Option<String> {
    let gray = |x, y| rgba.get((y * w + x) * 4..).and_then(|p| Some(((p.first()? / 4) + (p.get(1)? / 2)) + p.get(2)? / 4)).unwrap_or(0);
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(w, h, gray);
    let text = image.detect_grids().into_iter().find_map(|g| g.decode().ok().map(|d| d.1))?;
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    Some(text.trim().to_string()).filter(|t| !t.is_empty())
}

/// What a code says, in a few words, and whether the phone can open it. A web address that is not protected keeps
/// its `http://`, so that it can be told from one that is.
pub fn name(code: &str) -> (&str, bool) {
    for (scheme, hidden) in [("https://", true), ("http://", false), ("mailto:", true), ("tel:", true), ("geo:", true)] {
        if code.get(..scheme.len()).is_some_and(|s| s.eq_ignore_ascii_case(scheme)) {
            let rest = &code[scheme.len()..];
            let shown = if hidden { rest } else { code }.trim_end_matches('/');
            return (if rest.is_empty() { code } else { shown }, !rest.is_empty());
        }
    }
    (code, false)
}
/// The text made short enough to fit. A link keeps the name of its site whole as long as it can, and then the end of
/// it: that is where a look-alike gives itself away.
pub fn fitted(text: &str, link: bool, mut fits: impl FnMut(&str) -> bool) -> String {
    if fits(text) {
        return text.into();
    }
    let from = text.find("://").map_or(0, |i| i + 3);
    let site = if link { text[from..].find(['/', '?', '#']).map_or(text.len(), |i| from + i) } else { 0 };
    let (site, rest) = text.split_at(site);
    // ponytail: measures once per letter left out; codes hold a few hundred at most
    let mut rest: Vec<char> = rest.chars().collect();
    while rest.pop().is_some() {
        let short = format!("{site}{}…", rest.iter().collect::<String>());
        if fits(&short) {
            return short;
        }
    }
    let site: Vec<char> = site.chars().collect();
    let mut ends = (1..site.len()).map(|i| format!("…{}", site[i..].iter().collect::<String>()));
    ends.find(|s| fits(s)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    /// "https://sailfishos.org", one text line per row of modules.
    const CODE: &str = include_str!("../tests/qr.txt");
    #[test]
    fn reads_a_code() {
        let rows: Vec<&[u8]> = CODE.lines().map(str::as_bytes).collect();
        let px: Vec<u8> = (0..SIZE.0 * SIZE.1)
            .flat_map(|i| {
                let (x, y) = ((i % SIZE.0 - 100) / 6, (i / SIZE.0 - 200) / 6);
                let dark = x >= 0 && y >= 0 && rows.get(y as usize).and_then(|r| r.get(x as usize)) == Some(&b'#');
                let v = if dark { 40 } else { 200 };
                [v, v, v, 255]
            })
            .collect();
        assert_eq!(read(SIZE.0 as usize, SIZE.1 as usize, &px).as_deref(), Some("https://sailfishos.org"));
        assert_eq!(read(SIZE.0 as usize, SIZE.1 as usize, &vec![128; px.len()]), None);
        assert_eq!(read(SIZE.0 as usize, SIZE.1 as usize, &[]), None);
    }
    #[test]
    fn names() {
        assert_eq!(name("https://sailfishos.org/"), ("sailfishos.org", true));
        assert_eq!(name("HTTP://a.b/"), ("HTTP://a.b", true));
        assert_eq!(name("mailto:me@a.b"), ("me@a.b", true));
        assert_eq!(name("file:///etc/passwd"), ("file:///etc/passwd", false));
        assert_eq!(name("Grüße"), ("Grüße", false));
        assert_eq!(name("https://"), ("https://", false));
    }
    #[test]
    fn long_links_keep_their_site() {
        let fits = |n: usize| move |s: &str| s.chars().count() <= n;
        assert_eq!(fitted("a.b/c", true, fits(5)), "a.b/c");
        assert_eq!(fitted("shop.example/offers/today?id=1", true, fits(20)), "shop.example/offers…");
        assert_eq!(fitted("http://shop.example/offers", true, fits(20)), "http://shop.example…");
        // the end of the name tells whose site it is
        assert_eq!(fitted("bank.example.evil.example/login", true, fits(14)), "….evil.example");
        assert_eq!(fitted("A long text that leads nowhere", false, fits(10)), "A long te…");
        assert_eq!(fitted("abc", true, fits(0)), "");
    }
}
