//! Night photos: many frames of the same scene become one with less noise.
//!
//! Every frame is laid over the sharpest of the first ones: first as a whole on a small copy, then tile by tile in
//! finer and finer copies, which also follows small turns of the hand. Where a frame still looks different, because
//! something moved, it does not count. The rest is averaged, and the shadows are lifted a little.
use std::ffi::{c_int, c_uchar};
use std::sync::OnceLock;
use ui::sys::{Lib, V};

/// Side of a tile and of a block of the merged picture, in pixels of the full picture.
const TILE: usize = 256;
const BLOCK: usize = 16;
/// How much a block of a frame can count.
const FULL: u32 = 8;

/// One plane of a picture: brightness or one of the two colors.
#[derive(Clone, Default)]
struct Plane {
    w: usize,
    h: usize,
    px: Vec<u8>,
}
impl Plane {
    fn row(&self, y: usize) -> &[u8] {
        &self.px[y * self.w..][..self.w]
    }
    /// `by` times smaller, each pixel the mean of a square.
    fn smaller(&self, by: usize) -> Plane {
        let (w, h) = (self.w / by, self.h / by);
        let mut px = Vec::with_capacity(w * h);
        let mut sums = vec![0u32; w];
        for y in 0..h {
            sums.fill(0);
            for k in 0..by {
                for (s, b) in sums.iter_mut().zip(self.row(y * by + k).chunks_exact(by)) {
                    *s += b.iter().map(|&p| p as u32).sum::<u32>();
                }
            }
            px.extend(sums.iter().map(|s| (s / (by * by) as u32) as u8));
        }
        Plane { w, h, px }
    }
}
/// Brightness in full size, 2 and 8 times smaller.
struct Steps([Plane; 3]);
const SCALE: [usize; 3] = [1, 2, 8];
impl Steps {
    fn of(full: Plane) -> Steps {
        let half = full.smaller(2);
        let eighth = half.smaller(4);
        Steps([full, half, eighth])
    }
    /// How much neighbors differ: the sharper, the more.
    fn sharpness(&self) -> u64 {
        let p = &self.0[1];
        (0..p.h).map(|y| p.row(y)).map(|r| r.iter().zip(&r[1..]).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>()).sum()
    }
}

/// How different `b`, moved by `by`, is from `a` inside a rectangle (x, y, w, h), in every `skip`th row. Only what
/// both have is compared, and the result is per 1024 pixels.
fn difference(a: &Plane, b: &Plane, [x, y, w, h]: [usize; 4], by: [i32; 2], skip: usize) -> u64 {
    let range = |at: usize, n: usize, all: usize, by: i32| {
        let from = (at as i32).max(-by);
        (from, ((at + n).min(all) as i32).min(all as i32 - by))
    };
    let ((x0, x1), (y0, y1)) = (range(x, w, a.w, by[0]), range(y, h, a.h, by[1]));
    if x1 - x0 < 8 || y1 - y0 < 8 {
        return u64::MAX;
    }
    let n = (x1 - x0) as usize;
    let mut sum = 0u64;
    let mut rows = 0;
    for y in (y0..y1).step_by(skip) {
        let ra = &a.row(y as usize)[x0 as usize..][..n];
        let rb = &b.row((y + by[1]) as usize)[(x0 + by[0]) as usize..][..n];
        sum += ra.iter().zip(rb).map(|(a, b)| a.abs_diff(*b) as u32).sum::<u32>() as u64;
        rows += 1;
    }
    sum * 1024 / (rows * n as u64)
}
/// The best move near `start`. A move must be clearly better than `start` to win, so that empty walls stay put.
fn search(a: &Plane, b: &Plane, r: [usize; 4], start: [i32; 2], reach: i32, skip: usize) -> [i32; 2] {
    let first = difference(a, b, r, start, skip);
    let mut best = (first - first.min(u64::MAX - 1) / 64, start);
    for dy in -reach..=reach {
        for dx in -reach..=reach {
            let by = [start[0] + dx, start[1] + dy];
            let d = difference(a, b, r, by, skip);
            if d < best.0 {
                best = (d, by);
            }
        }
    }
    best.1
}
/// For every tile how far the frame has moved there, in pixels.
struct Moves {
    across: usize,
    tiles: Vec<[i32; 2]>,
}
impl Moves {
    fn find(a: &Steps, b: &Steps) -> Moves {
        let [full, half, eighth] = &a.0;
        let all = search(eighth, &b.0[2], [0, 0, eighth.w, eighth.h], [0, 0], 16, 1);
        let (across, down) = (full.w.div_ceil(TILE), full.h.div_ceil(TILE));
        let tiles = (0..across * down).map(|i| {
            let (tx, ty) = (i % across * TILE, i / across * TILE);
            let tile = |k: usize| [tx / SCALE[k], ty / SCALE[k], TILE / SCALE[k], TILE / SCALE[k]];
            let m = search(eighth, &b.0[2], tile(2), all, 4, 1).map(|m| m * 4);
            let m = search(half, &b.0[1], tile(1), m, 4, 1).map(|m| m * 2);
            search(full, &b.0[0], tile(0), m, 1, 2)
        });
        Moves { across, tiles: tiles.collect() }
    }
    /// At a place of the full picture, between the middles of the tiles around it.
    fn at(&self, x: usize, y: usize) -> [i32; 2] {
        let down = self.tiles.len() / self.across;
        let side = |p: usize, n: usize| {
            let t = ((p as f32 + BLOCK as f32 / 2.0) / TILE as f32 - 0.5).clamp(0.0, n as f32 - 1.0);
            (t as usize, (t as usize + 1).min(n - 1), t.fract())
        };
        let ((x0, x1, fx), (y0, y1, fy)) = (side(x, self.across), side(y, down));
        [0, 1].map(|k| {
            let t = |x: usize, y: usize| self.tiles[y * self.across + x][k] as f32;
            let (up, low) = (t(x0, y0) * (1.0 - fx) + t(x1, y0) * fx, t(x0, y1) * (1.0 - fx) + t(x1, y1) * fx);
            (up * (1.0 - fy) + low * fy).round() as i32
        })
    }
}

/// For every block how much a frame counts there, 0 to FULL: less where it differs more than its noise explains.
fn trust(a: [&Plane; 3], b: [&Plane; 3], moves: &Moves) -> Vec<u8> {
    let (across, down) = (a[0].w.div_ceil(BLOCK), a[0].h.div_ceil(BLOCK));
    let (sx, sy) = (a[0].w.div_ceil(a[1].w), a[0].h.div_ceil(a[1].h)); // 2 for colors at half size
    let mean = |p: &Plane, [x, y, w, h]: [usize; 4]| -> f32 {
        let sum: u32 = (y..y + h).map(|y| p.row(y)[x..][..w].iter().map(|&v| v as u32).sum::<u32>()).sum();
        sum as f32 / (w * h) as f32
    };
    // how bright a block is, and how far its brightness and its colors are off
    let seen: Vec<Option<(usize, [f32; 2])>> = (0..across * down)
        .map(|i| {
            let (x, y) = (i % across * BLOCK, i / across * BLOCK);
            let [dx, dy] = moves.at(x, y);
            let (bx, by) = (usize::try_from(x as i32 + dx).ok()?, usize::try_from(y as i32 + dy).ok()?);
            let fits = |x: usize, y: usize| x + BLOCK <= a[0].w && y + BLOCK <= a[0].h;
            if !fits(x, y) || !fits(bx, by) {
                return None;
            }
            // the means of squares of 4 x 4 pixels hold little noise
            let (mut light, mut off) = (0.0, 0.0);
            for cell in 0..16 {
                let (cx, cy) = (cell % 4 * 4, cell / 4 * 4);
                let (m, n) = (mean(a[0], [x + cx, y + cy, 4, 4]), mean(b[0], [bx + cx, by + cy, 4, 4]));
                light += m / 16.0;
                off += (m - n).abs() / 16.0;
            }
            let color = |k: usize| {
                let at = |x: usize, y: usize| [x / sx, y / sy, BLOCK / sx, BLOCK / sy];
                (mean(a[k], at(x, y)) - mean(b[k], at(bx, by))).abs()
            };
            Some((light as usize / 16, [off, color(1).max(color(2))]))
        })
        .collect();
    // most of a scene stands still, so the middle value of all blocks as bright as this one is the noise
    let noise: Vec<[f32; 2]> = (0..16)
        .map(|l| {
            [0, 1].map(|k| {
                let mut v: Vec<f32> = seen.iter().flatten().filter(|s| s.0.abs_diff(l) <= 1).map(|s| s.1[k]).collect();
                let mid = v.len() / 2;
                (if v.is_empty() { 0.0 } else { *v.select_nth_unstable_by(mid, f32::total_cmp).1 }).max(0.5)
            })
        })
        .collect();
    let weight = |(l, [light, color]): (usize, [f32; 2])| {
        // a single mean scatters more than sixteen together
        let (light, color) = ((3.0 - light / noise[l][0]) / 1.5, (6.0 - color / noise[l][1]) / 2.0);
        light.min(color).clamp(0.0, 1.0) * FULL as f32
    };
    seen.into_iter().map(|s| s.map_or(0, |s| weight(s).round() as u8)).collect()
}

/// The frames are added up here.
struct Sum {
    planes: [(usize, usize, Vec<u16>); 3],
    /// Per block.
    weights: Vec<u16>,
    across: usize,
}
impl Sum {
    fn new(first: [&Plane; 3]) -> Sum {
        let (across, down) = (first[0].w.div_ceil(BLOCK), first[0].h.div_ceil(BLOCK));
        let planes = first.map(|p| (p.w, p.h, p.px.iter().map(|&v| v as u16 * FULL as u16).collect()));
        Sum { planes, weights: vec![FULL as u16; across * down], across }
    }
    fn add(&mut self, frame: [&Plane; 3], moves: &Moves, trust: &[u8]) {
        let (across, full) = (self.across, (self.planes[0].0, self.planes[0].1));
        for (w, t) in self.weights.iter_mut().zip(trust) {
            *w += *t as u16;
        }
        for ((w, h, sum), p) in self.planes.iter_mut().zip(frame) {
            let (sx, sy) = (full.0.div_ceil(*w), full.1.div_ceil(*h)); // 2 for colors at half size
            let (bw, bh) = (BLOCK / sx, BLOCK / sy);
            let band = *w * bh;
            let rows: Vec<(usize, &mut [u16])> = sum.chunks_mut(band).enumerate().collect();
            // four threads, each with every fourth row of blocks
            let mut shares: [Vec<(usize, &mut [u16])>; 4] = Default::default();
            for (i, r) in rows {
                shares[i % 4].push((i, r));
            }
            std::thread::scope(|s| {
                for share in shares {
                    s.spawn(|| {
                        for (by, rows) in share {
                            for bx in 0..across {
                                let t = trust[by * across + bx] as u16;
                                if t == 0 {
                                    continue;
                                }
                                let [dx, dy] = moves.at(bx * BLOCK, by * BLOCK);
                                // colors at half size move by the nearest half
                                let (dx, dy) = ((dx as f32 / sx as f32).round() as i32, (dy as f32 / sy as f32).round() as i32);
                                let n = bw.min(w.saturating_sub(bx * bw));
                                for (k, row) in rows.chunks_exact_mut(*w).enumerate() {
                                    let y = ((by * bh + k) as i32 + dy).clamp(0, p.h as i32 - 1) as usize;
                                    let x = ((bx * bw) as i32 + dx).clamp(0, (p.w - n) as i32) as usize;
                                    for (s, v) in row[bx * bw..][..n].iter_mut().zip(&p.row(y)[x..][..n]) {
                                        *s += *v as u16 * t;
                                    }
                                }
                            }
                        }
                    });
                }
            });
        }
    }
    /// The mean, with lifted shadows.
    fn finish(self) -> [Plane; 3] {
        let full = (self.planes[0].0, self.planes[0].1);
        let lift: Vec<f32> = (0..256).map(|v| 1.0 + 0.45 * (1.0 - v as f32 / 255.0).powi(3)).collect();
        let curve: Vec<u8> = (0..256).map(|v| (v as f32 * lift[v]).round().min(255.0) as u8).collect();
        let mean = |s: u16, w: u16| (s + w / 2) / w;
        let [(yw, yh, ys), colors @ ..] = self.planes;
        let light: Vec<u8> =
            ys.iter().enumerate().map(|(i, &s)| mean(s, self.weights[i / yw / BLOCK * self.across + i % yw / BLOCK]) as u8).collect();
        let colors = colors.map(|(w, h, s)| {
            let (sx, sy) = (full.0.div_ceil(w), full.1.div_ceil(h));
            let px = s.iter().enumerate().map(|(i, &s)| {
                let (x, y) = (i % w * sx, i / w * sy);
                let c = mean(s, self.weights[y / BLOCK * self.across + x / BLOCK]) as f32 - 128.0;
                // brighter, but only half as much more colorful: the dark holds colored noise
                (128.0 + c * (1.0 + lift[light[y.min(yh - 1) * yw + x.min(yw - 1)] as usize]) / 2.0).round().clamp(0.0, 255.0) as u8
            });
            Plane { w, h, px: px.collect() }
        });
        let [u, v] = colors;
        [Plane { w: yw, h: yh, px: light.into_iter().map(|v| curve[v as usize]).collect() }, u, v]
    }
}

/// Merges frames that `read` gives one by one; the first few decide which one the others are laid over.
fn merge(n: usize, read: &(dyn Fn(usize) -> Option<[Plane; 3]> + Sync)) -> Option<[Plane; 3]> {
    let steps = |i: usize| read(i).map(|[y, u, v]| (i, Steps::of(y), [u, v]));
    let several = |frames: Vec<usize>| -> Vec<(usize, Steps, [Plane; 2])> {
        std::thread::scope(|s| {
            let all: Vec<_> = frames.into_iter().map(|i| s.spawn(move || steps(i))).collect();
            all.into_iter().filter_map(|t| t.join().ok().flatten()).collect()
        })
    };
    let mut ready = several((0..n.min(4)).collect());
    let best = (0..ready.len()).max_by_key(|&i| ready[i].1.sharpness())?;
    let (_, base, [bu, bv]) = ready.swap_remove(best);
    let mut sum = Sum::new([&base.0[0], &bu, &bv]);
    let mut next = 4;
    loop {
        // four at a time: each is 18 MB, and there are a few processors
        ready.retain(|f| (f.1 .0[0].w, f.1 .0[0].h, f.2[0].w) == (base.0[0].w, base.0[0].h, bu.w));
        let found: Vec<(Moves, Vec<u8>)> = std::thread::scope(|s| {
            let look = |(_, f, [u, v]): &(usize, Steps, [Plane; 2])| {
                let m = Moves::find(&base, f);
                let t = trust([&base.0[0], &bu, &bv], [&f.0[0], u, v], &m);
                (m, t)
            };
            let all: Vec<_> = ready.iter().map(|f| s.spawn(move || look(f))).collect();
            all.into_iter().filter_map(|t| t.join().ok()).collect()
        });
        for ((_, f, [u, v]), (m, t)) in ready.iter().zip(&found) {
            sum.add([&f.0[0], u, v], m, t);
        }
        if next >= n {
            return Some(sum.finish());
        }
        ready.clear();
        ready = several((next..n.min(next + 4)).collect());
        next += 4;
    }
}

ui::api!(Turbo {
    tj3Init(c_int) -> V;
    tj3Destroy(V);
    tj3Set(V, c_int, c_int) -> c_int;
    tj3Get(V, c_int) -> c_int;
    tj3DecompressHeader(V, *const u8, usize) -> c_int;
    tj3YUVPlaneWidth(c_int, c_int, c_int) -> c_int;
    tj3YUVPlaneHeight(c_int, c_int, c_int) -> c_int;
    tj3DecompressToYUVPlanes8(V, *const u8, usize, *const *mut c_uchar, *const c_int) -> c_int;
    tj3CompressFromYUVPlanes8(V, *const *const c_uchar, c_int, *const c_int, c_int, *mut *mut u8, *mut usize) -> c_int;
    tj3Free(*mut u8);
});
/// The numbers of turbojpeg.h for what can be set and asked.
const QUALITY: c_int = 3;
const SUBSAMPLING: c_int = 4;
const WIDTH: c_int = 5;
const HEIGHT: c_int = 6;
fn turbo() -> Option<&'static Turbo> {
    static TURBO: OnceLock<Option<Turbo>> = OnceLock::new();
    TURBO.get_or_init(|| Lib::open(c"libturbojpeg.so.0").and_then(|l| Turbo::load(|n| l.sym(n))).ok()).as_ref()
}
/// The three planes and how the colors are stored.
fn decode(jpeg: &[u8]) -> Option<([Plane; 3], c_int)> {
    let t = turbo()?;
    // SAFETY: the handle is made here and destroyed at the end; 1 is a handle for reading; the planes have the sizes
    // the library asks for
    unsafe {
        let h = (t.tj3Init)(1);
        let mut out = None;
        if (t.tj3DecompressHeader)(h, jpeg.as_ptr(), jpeg.len()) == 0 {
            let [w, ht, sub] = [WIDTH, HEIGHT, SUBSAMPLING].map(|k| (t.tj3Get)(h, k));
            let mut planes = [0, 1, 2].map(|k| {
                let (w, h) = ((t.tj3YUVPlaneWidth)(k, w, sub).max(0) as usize, (t.tj3YUVPlaneHeight)(k, ht, sub).max(0) as usize);
                Plane { w, h, px: vec![0; w * h] }
            });
            let (strides, to) = (planes.each_ref().map(|p| p.w as c_int), planes.each_mut().map(|p| p.px.as_mut_ptr()));
            let gray = planes[1].px.is_empty();
            if !gray && (t.tj3DecompressToYUVPlanes8)(h, jpeg.as_ptr(), jpeg.len(), to.as_ptr(), strides.as_ptr()) == 0 {
                out = Some((planes, sub));
            }
        }
        (t.tj3Destroy)(h);
        out
    }
}
fn encode(planes: &[Plane; 3], (w, h): (usize, usize), sub: c_int) -> Option<Vec<u8>> {
    let t = turbo()?;
    // SAFETY: as above; 0 is a handle for writing, and the library makes room for the result
    unsafe {
        let e = (t.tj3Init)(0);
        (t.tj3Set)(e, QUALITY, 93);
        (t.tj3Set)(e, SUBSAMPLING, sub);
        let (from, strides) = (planes.each_ref().map(|p| p.px.as_ptr()), planes.each_ref().map(|p| p.w as c_int));
        let (mut to, mut n) = (std::ptr::null_mut(), 0);
        let done = (t.tj3CompressFromYUVPlanes8)(e, from.as_ptr(), w as c_int, strides.as_ptr(), h as c_int, &mut to, &mut n) == 0;
        let out = (done && !to.is_null()).then(|| std::slice::from_raw_parts(to, n).to_vec());
        (t.tj3Free)(to);
        (t.tj3Destroy)(e);
        out
    }
}
/// One photo from many, with the first one's head. None: they cannot be merged, and the first is as good as it gets.
pub fn photo(frames: &[&[u8]]) -> Option<Vec<u8>> {
    // the first frame's size and colors hold for all
    let (first, sub) = decode(frames.first()?)?;
    let size = (first[0].w, first[0].h);
    drop(first);
    let merged = merge(frames.len(), &|i| decode(frames[i]).map(|d| d.0))?;
    let plain = encode(&merged, size, sub)?;
    // the head is the segment behind the first two bytes; ours has one of its own that gives way to it
    let segment = |j: &[u8]| Some(2..4 + u16::from_be_bytes([*j.get(4)?, *j.get(5)?]) as usize);
    let (head, own) = (segment(frames[0])?, segment(&plain)?);
    let mut out = plain[..2].to_vec();
    out.extend(frames[0].get(head)?);
    out.extend(plain.get(own.end..)?);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Soft shapes with some edges, seen from a hand that moves and turns, with noise.
    fn scene(w: usize, h: usize, [dx, dy, turn]: [f32; 3], noise: i32, seed: u32) -> Plane {
        let mut r = seed;
        let px = (0..w * h).map(|i| {
            let (x, y) = ((i % w) as f32 - w as f32 / 2.0, (i / w) as f32 - h as f32 / 2.0);
            let (x, y) = (x * turn.cos() - y * turn.sin() - dx, x * turn.sin() + y * turn.cos() - dy);
            let soft = 90.0 + 40.0 * (x / 37.0).sin() * (y / 29.0).cos() + 20.0 * ((x + y) / 11.0).sin();
            let edge = if ((x / 90.0).floor() + (y / 70.0).floor()) as i32 % 2 == 0 { 25.0 } else { 0.0 };
            r = r.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let grain = if noise == 0 { 0 } else { (r >> 16) as i32 % (2 * noise + 1) - noise };
            (soft + edge) as i32 + grain
        });
        Plane { w, h, px: px.map(|v| v.clamp(0, 255) as u8).collect() }
    }
    fn away(a: &Plane, b: &[f32]) -> f32 {
        let edge = 40;
        let inner = (edge..a.h - edge).flat_map(|y| (edge..a.w - edge).map(move |x| y * a.w + x));
        let (sum, n) = inner.fold((0.0, 0), |(s, n), i| (s + (a.px[i] as f32 - b[i]).powi(2), n + 1));
        (sum / n as f32).sqrt()
    }
    #[test]
    fn many_noisy_frames_become_a_clean_one() {
        let (w, h) = (1024, 768);
        let hand = |i: usize| [i as f32 * 3.0, i as f32 * -5.0, i as f32 * 0.0012];
        let gray = Plane { w: w / 2, h: h / 2, px: vec![140; w * h / 4] };
        let mut frames: Vec<Plane> = (0..8).map(|i| scene(w, h, hand(i), 30, 7 + i as u32)).collect();
        // something bright has come into one of them
        for y in 300..400 {
            frames[5].px[y * w + 500..][..120].fill(250);
        }
        // and in another one something as bright as what it covers, but of another color
        let mut red = gray.clone();
        for y in 60..110 {
            red.px[y * w / 2 + 80..][..60].fill(230);
        }
        let read = |i: usize| Some([frames[i].clone(), if i == 6 { red.clone() } else { gray.clone() }, gray.clone()]);
        let out = merge(8, &read).unwrap();
        // against each frame without noise, with the same curve: the best fit tells which one it was laid over
        let curve = |v: u8| v as f32 * (1.0 + 0.45 * (1.0 - v as f32 / 255.0).powi(3));
        let of = |noise, i: usize| scene(w, h, hand(i), noise, 7 + i as u32).px.into_iter().map(curve).collect::<Vec<f32>>();
        let left = (0..4).map(|i| away(&out[0], &of(0, i))).fold(f32::MAX, f32::min);
        let one = Plane { w, h, px: of(30, 0).iter().map(|v| *v as u8).collect() };
        let before = away(&one, &of(0, 0));
        assert!(left < before * 0.5, "noise {before} became {left}");
        // a few points at its edge may remain: there it is less than the noise of a block
        let colored = out[1].px.iter().filter(|&&v| !(138..=146).contains(&v)).count();
        assert!(colored < 60, "{colored} points took the color of something that passed by");
    }
    #[test]
    fn jpeg_there_and_back() {
        let [y, u] = [scene(640, 480, [0.0; 3], 0, 1), Plane { w: 320, h: 240, px: vec![100; 320 * 240] }];
        let (back, sub) = decode(&encode(&[y.clone(), u.clone(), u], (640, 480), 2).unwrap()).unwrap();
        assert_eq!((sub, back[0].w, back[1].w), (2, 640, 320));
        assert!(away(&back[0], &y.px.iter().map(|&v| v as f32).collect::<Vec<_>>()) < 3.0);
    }
}
