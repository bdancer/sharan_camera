//! --bench: what the user would feel, in numbers. Five single photos, twenty as fast as the camera can, and the
//! time every frame took.
use crate::save::Saved;
use std::path::PathBuf;
use ui::sys::{clock, ms};

const SINGLE: usize = 5;
const BURST: usize = 20;

#[derive(Default)]
pub struct Bench {
    light: bool,
    asked: usize,
    next: i64,
    times: Vec<[i64; 4]>, // touched, exposed, in memory, saved
    bytes: usize,
    failed: usize,
    /// The photos this run has written, to be deleted when the writer is done with them.
    pub remove: Vec<PathBuf>,
}
impl Bench {
    /// Once: is there light at all?
    pub fn wants_light(&self) -> bool {
        !self.light
    }
    /// How many times the shutter is pressed now; None when everything is measured.
    pub fn step(&mut self, t: i64, first: i64, light: Option<(f32, f32)>) -> Option<usize> {
        if first == 0 {
            return Some(0);
        }
        if t < first + 1_500_000_000 {
            return Some(0); // exposure and focus settle
        }
        if let Some((mean, spread)) = light {
            self.light = true;
            let what = if spread > 3.0 { "a picture" } else { "FLAT: covered or dark" };
            eprintln!("preview brightness {mean:.0} of 255, spread {spread:.0}: {what}");
        }
        let there = self.times.len() + self.failed;
        if there < self.asked {
            self.next = t + 300_000_000;
            return Some(0);
        }
        if t < self.next {
            return Some(0);
        }
        let n = match self.asked {
            n if n < SINGLE => 1,
            SINGLE => BURST,
            _ => {
                self.report();
                return None;
            }
        };
        self.asked += n;
        Some(n)
    }
    pub fn saved(&mut self, s: Saved, keep: bool) {
        let p = s.photo;
        match s.result {
            Ok(path) => {
                self.times.push([p.shot.touched, p.exposed, p.arrived, s.at]);
                self.bytes += p.jpeg.len();
                if !keep {
                    self.remove.push(path);
                }
            }
            Err(_) => self.failed += 1,
        }
    }
    fn report(&self) {
        let (single, burst) = self.times.split_at(SINGLE.min(self.times.len()));
        for (k, what) in ["", "exposure starts", "photo in memory", "photo saved"].into_iter().enumerate().skip(1) {
            let mut v: Vec<i64> = single.iter().map(|t| t[k] - t[0]).collect();
            v.sort_unstable();
            if let (Some(a), Some(m), Some(b)) = (v.first(), v.get(v.len() / 2), v.last()) {
                eprintln!("{what:>16} {:4.0} ms after the touch ({:.0} to {:.0})", ms(*m), ms(*a), ms(*b));
            }
        }
        for (k, what) in [(2, "taken"), (3, "saved")] {
            if let (Some(a), Some(b)) = (burst.iter().map(|t| t[k]).min(), burst.iter().map(|t| t[k]).max()) {
                eprintln!("{what:>16} {:4.1} photos a second, {} at once", (burst.len() - 1) as f64 * 1e3 / ms(b - a), burst.len());
            }
        }
        eprintln!("{:>16} {} kB a photo, {} failed", "size", self.bytes / 1000 / self.times.len().max(1), self.failed);
    }
}

/// Milliseconds from the process' start to now.
pub fn before_main() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let ticks = stat.rsplit(')').next().and_then(|s| s.split_whitespace().nth(19)?.parse::<i64>().ok());
    ticks.map_or(0.0, |t| ms(clock(7)) - t as f64 * 10.0)
}
