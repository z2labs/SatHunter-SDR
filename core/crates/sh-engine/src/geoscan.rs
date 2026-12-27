//! What comes out of the Geoscan 9k6 packets: the last telemetry of the satellite in words, and its
//! pictures. The parts of a picture are kept in `<dir>/geoscan_pics`, so that a later pass can
//! fill the holes.
use sh_dsp::geoscan_pic::{Picture, Pushed, PART};
use sh_dsp::geoscan_tm::{parse, sender, Packet};
use std::io::Write;
use std::path::{Path, PathBuf};

/// A picture grows for this long; later the same number means a new one
const SAME_PICTURE_S: f64 = 3.0 * 86_400.0;
const KEEP: usize = 40;
const WEAK: u32 = 1 << 31;
/// Telemetry is shown for this long after it came
const SHOW_S: f64 = 900.0;

pub struct Pic {
    pub norad: u64,
    pub name: &'static str,
    pub file: u16,
    pub last: f64,
    pub pic: Picture,
    path: PathBuf,
}

pub struct Geoscan {
    dir: PathBuf,
    loaded: bool,
    pub pics: Vec<Pic>,
    /// (time, norad, text) of the last beacon and the last position
    beacon: Option<(f64, u64, String)>,
    position: Option<(f64, u64, String)>,
}

impl Geoscan {
    pub fn new(dir: &Path) -> Self {
        Geoscan { dir: dir.join("geoscan_pics"), loaded: false, pics: Vec::new(), beacon: None, position: None }
    }

    /// The pictures of the days before. File name: norad_file_unixtime.bin; per part offset (u32 LE; highest
    /// bit = the packet had bits repaired), bytes
    fn load(&mut self) {
        if std::mem::replace(&mut self.loaded, true) {
            return;
        }
        let mut v: Vec<(u64, PathBuf)> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Some((e.path().file_stem()?.to_str()?.rsplit('_').next()?.parse().ok()?, e.path())))
            .collect();
        v.sort();
        while v.len() > KEEP {
            let _ = std::fs::remove_file(v.remove(0).1);
        }
        for (t, path) in v {
            let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
            let mut p = name.split('_');
            let (Some(norad), Some(file)) = (p.next().and_then(|s| s.parse().ok()), p.next().and_then(|s| u16::from_str_radix(s, 16).ok())) else { continue };
            let Some(s) = sh_dsp::geoscan_tm::SATS.iter().find(|s| s.0 == norad) else { continue };
            let mut pic = Picture::default();
            for r in std::fs::read(&path).unwrap_or_default().chunks_exact(4 + PART) {
                let mut d = [0; PART];
                d.copy_from_slice(&r[4..]);
                let o = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
                pic.push(o & !WEAK, &d, o & WEAK == 0);
            }
            self.pics.push(Pic { norad, name: s.1, file, last: t as f64, pic, path });
        }
    }

    /// Take a frame; its text for the list. `good` = the check needed no repair
    pub fn push(&mut self, now: f64, f: &[u8], good: bool) -> String {
        let Some(p) = parse(f) else { return sh_dsp::smog::ascii_runs(f) };
        let from = sender(f);
        let text = p.text();
        let norad = from.map(|s| s.0).unwrap_or(0);
        match &p {
            // a repaired packet may hold a wrong bit
            Packet::Beacon(_) | Packet::Position(_) if !good => {}
            Packet::Beacon(_) => self.beacon = Some((now, norad, text.clone())),
            Packet::Position(Some(_)) => self.position = Some((now, norad, text.clone())),
            Packet::Position(None) => {}
            Packet::Picture { file, offset, data } => {
                if let Some(s) = from {
                    self.part(now, s, *file, *offset, data, good);
                }
            }
        }
        match from {
            Some(s) if !matches!(p, Packet::Beacon(_)) => format!("{} {text}", s.1),
            _ => text,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn part(&mut self, now: f64, (norad, name): (u64, &'static str), file: u16, offset: u32, data: &[u8; PART], good: bool) {
        self.load();
        let k = self.pics.iter().rposition(|p| p.norad == norad && p.file == file && now - p.last < SAME_PICTURE_S);
        let had = k.map(|k| self.pics[k].pic.push(offset, data, good));
        let k = k.filter(|_| had != Some(Pushed::OtherPicture));
        let new = had != Some(Pushed::Known);
        let k = k.unwrap_or_else(|| {
            let path = self.dir.join(format!("{norad}_{file:04x}_{}.bin", now as u64));
            let mut pic = Picture::default();
            pic.push(offset, data, good);
            self.pics.push(Pic { norad, name, file, last: now, pic, path });
            if self.pics.len() > KEEP {
                let _ = std::fs::remove_file(self.pics.remove(0).path);
            }
            self.pics.len() - 1
        });
        self.pics[k].last = now;
        if new {
            let _ = std::fs::create_dir_all(&self.dir);
            if let Ok(mut w) = std::fs::OpenOptions::new().create(true).append(true).open(&self.pics[k].path) {
                let mut r = (offset | if good { 0 } else { WEAK }).to_le_bytes().to_vec();
                r.extend(data);
                let _ = w.write_all(&r);
            }
        }
    }

    /// The last beacon and position of the satellites heard now
    pub fn telemetry(&self, now: f64) -> Option<String> {
        let v: Vec<&str> = [&self.beacon, &self.position].into_iter().flatten().filter(|x| (now - x.0).abs() < SHOW_S).map(|x| x.2.as_str()).collect();
        (!v.is_empty()).then(|| v.join("\n"))
    }

    /// The picture to show: the one coming in now, else the last of the selected satellite
    pub fn picture(&mut self, now: f64, selected: Option<u64>) -> Option<&Pic> {
        self.load();
        self.pics.iter().filter(|p| (now - p.last).abs() < SHOW_S || Some(p.norad) == selected).max_by(|a, b| a.last.total_cmp(&b.last))
    }
}

/// Satellites that share a frequency, told apart by the callsign of their frames
pub fn by_callsign(src: &str) -> Option<u64> {
    match src.split('-').next()?.trim() {
        "DP2TOA" => Some(69872),
        "DP2TOB" => Some(69914),
        "DP2TOC" => Some(69906),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(id: u8, file: [u8; 2], offset: u32, fill: u8) -> Vec<u8> {
        let mut f = vec![id, 0x98, 0x43, 0x1c, 0xee, 0x31, 0x6f, 0x6b, 0x6f];
        f.extend(offset.to_le_bytes());
        f.extend(file);
        f.extend([fill; PART]);
        f.extend([0; 3]);
        f
    }

    #[test]
    fn pictures_grow_over_passes() {
        let d = std::env::temp_dir().join(format!("sathunter-geoscan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let mut g = Geoscan::new(&d);
        assert_eq!(g.push(1e9, &part(0x0c, [0, 0], 540, 1), true), "Geoscan-2 picture 0000, bytes 540 - 593");
        g.push(1e9 + 1.0, &part(0x0c, [0, 0], 594, 1), true);
        g.push(1e9 + 1.0, &part(0x0c, [0, 0], 594, 1), true);
        g.push(1e9 + 1.0, &part(0x0c, [0, 0], 648, 1), false); // repaired: fills a hole
        g.push(1e9 + 2.0, &part(0x0f, [1, 0], 0, 1), true);
        assert_eq!(g.pics.iter().map(|p| (p.name, p.file, p.pic.parts())).collect::<Vec<_>>(), [("Geoscan-2", 0, 3), ("Geoscan-5", 0x100, 1)]);
        // the app restarted, the next pass fills in
        let mut g = Geoscan::new(&d);
        assert_eq!(g.picture(1e9 + 6000.0, Some(64890)).unwrap().pic.parts(), 3);
        assert!(g.picture(1e9 + 6000.0, Some(25544)).is_none());
        g.push(1e9 + 6000.0, &part(0x0c, [0, 0], 702, 1), true);
        assert_eq!(g.picture(1e9 + 6000.0, None).unwrap().pic.parts(), 4);
        // the same number with other contents: a new picture
        g.push(1e9 + 6001.0, &part(0x0c, [0, 0], 540, 2), true);
        g.push(1e9 + 6001.0, &part(0x0c, [0, 0], 594, 2), true);
        assert_eq!((g.pics.len(), g.picture(1e9 + 6001.0, Some(64890)).unwrap().pic.parts()), (3, 1));
        assert_eq!(std::fs::read_dir(d.join("geoscan_pics")).unwrap().count(), 3);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn callsigns() {
        assert_eq!((by_callsign("DP2TOB-1"), by_callsign("DP2TOC"), by_callsign("HA7DCD")), (Some(69914), Some(69906), None));
    }
}
