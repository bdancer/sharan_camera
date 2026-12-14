//! The choices that are remembered: `camera.conf` in the folder that Sailfish OS gives this app, a line for each,
//! such as `location on`. Without the file, or with a line nobody understands, it is as at first.
use crate::app::SIZES;
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Settings {
    /// Photos get the last known place.
    pub location: bool,
    pub sound: bool,
    /// The photos' form, one of app::SIZES.
    pub size: usize,
    pub grid: bool,
}
impl Default for Settings {
    fn default() -> Settings {
        Settings { location: false, sound: true, size: 0, grid: false }
    }
}
/// The sandbox hides every other folder. The names are those in install/camera.desktop.
const FILE: &str = "io.bnblab.sharan/camera/camera.conf";
fn file(name: &str) -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    Some(dir.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?.join(name))
}
impl Settings {
    pub fn load() -> Settings {
        // version 0.1.0 had it one folder higher
        let text = [FILE, "camera.conf"].into_iter().find_map(|name| std::fs::read_to_string(file(name)?).ok());
        text.map_or_else(Settings::default, |s| Settings::read(&s))
    }
    pub fn save(&self) -> std::io::Result<()> {
        let file = file(FILE).ok_or(std::io::ErrorKind::NotFound)?;
        file.parent().map_or(Ok(()), std::fs::create_dir_all)?;
        let part = file.with_extension("part");
        std::fs::write(&part, self.written())?;
        std::fs::rename(part, file)
    }
    fn read(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            match line.trim() {
                "location on" => s.location = true,
                "shutter sound off" => s.sound = false,
                "grid on" => s.grid = true,
                line => {
                    let size = line.strip_prefix("size ").and_then(|v| SIZES.iter().position(|s| s.0 == v));
                    s.size = size.unwrap_or(s.size);
                }
            }
        }
        s
    }
    fn written(&self) -> String {
        let word = |on| if on { "on" } else { "off" };
        let size = SIZES.get(self.size).map_or("", |s| s.0);
        format!("location {}\nshutter sound {}\nsize {size}\ngrid {}\n", word(self.location), word(self.sound), word(self.grid))
    }
}

#[cfg(test)]
mod tests {
    use super::Settings;
    #[test]
    fn come_back_as_they_were() {
        for (location, sound, size, grid) in [(false, true, 0, false), (true, false, 1, true), (true, true, 2, false)] {
            let s = Settings { location, sound, size, grid };
            assert_eq!(Settings::read(&s.written()), s);
        }
        // a file of an older version, and a size nobody knows
        assert_eq!(Settings::read("location off\nshutter sound on\nsize 3:2\n"), Settings::default());
        assert_eq!(Settings::read("nonsense\nlocation maybe"), Settings::default());
    }
}
