//! Firmware installer for ESP32 boards on their USB Serial/JTAG port: the ROM serial bootloader,
//! as esptool talks to it (no stub). A port of the Z2 Web SDR flasher (src/flasher.js), which
//! came from the SDR++ ESP-SDR module.
//!
//! Commands: SYNC, GET_SECURITY_INFO (chip check), SPI_ATTACH, SPI_SET_PARAMS,
//! FLASH_BEGIN / FLASH_DATA / FLASH_END, SPI_FLASH_MD5 (verify), WRITE_REG.
//!
//! The USB Serial/JTAG peripheral leaves the bus when the chip resets, so the board comes back
//! as a new device twice: in the ROM loader, and again with the new firmware. On Android that
//! is a new file descriptor; `reopen` returns the current one.

use crate::usb::{CdcPort, UsbId};
use std::time::{Duration, Instant};

/// One flash image at its offset
#[derive(Debug, Clone)]
pub struct Image {
    pub offset: u32,
    pub name: String,
    pub data: Vec<u8>,
}

/// ESP-IDF target name for a ROM chip ID
pub fn chip_name(id: u32) -> Option<&'static str> {
    ["esp32s3", "esp32c3", "esp32c6", "esp32c5", "esp32c61", "esp32h2", "esp32s2"].into_iter().find(|t| chip_id(t) == Some(id))
}

/// ROM chip IDs (esptool IMAGE_CHIP_ID) by ESP-IDF target name
pub fn chip_id(target: &str) -> Option<u32> {
    Some(match target {
        "esp32s3" => 9,
        "esp32c3" => 5,
        "esp32c6" => 13,
        "esp32c5" => 23,
        "esp32c61" => 20,
        "esp32h2" => 16,
        "esp32s2" => 2,
        _ => return None,
    })
}

pub fn md5_hex(data: &[u8]) -> String {
    let s: [u32; 16] = [7, 12, 17, 22, 5, 9, 14, 20, 4, 11, 16, 23, 6, 10, 15, 21];
    let k: Vec<u32> = (0..64).map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32).collect();
    let mut m = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend(bits.to_le_bytes());
    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in m.chunks(64) {
        let w: Vec<u32> = chunk.chunks(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(w[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(s[(i / 16) * 4 + i % 4]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    [a0, b0, c0, d0].iter().flat_map(|x| x.to_le_bytes()).map(|b| format!("{b:02x}")).collect()
}

fn slip(p: &[u8]) -> Vec<u8> {
    let mut o = vec![0xC0];
    for &b in p {
        match b {
            0xC0 => o.extend([0xDB, 0xDC]),
            0xDB => o.extend([0xDB, 0xDD]),
            _ => o.push(b),
        }
    }
    o.push(0xC0);
    o
}

fn le(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// The ROM loader on an open port
struct Rom {
    port: CdcPort,
    rx: Vec<u8>,
}

impl Rom {
    /// Next SLIP frame (unescaped), or None after the timeout
    fn frame(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        let end = Instant::now() + timeout;
        loop {
            if let Some(s) = self.rx.iter().position(|&b| b == 0xC0) {
                if let Some(e) = self.rx[s + 1..].iter().position(|&b| b == 0xC0).map(|e| e + s + 1) {
                    if e == s + 1 {
                        self.rx.drain(..=s);
                        continue;
                    }
                    let mut f = Vec::with_capacity(e - s);
                    let mut i = s + 1;
                    while i < e {
                        if self.rx[i] == 0xDB && i + 1 < e {
                            f.push(if self.rx[i + 1] == 0xDC { 0xC0 } else { 0xDB });
                            i += 2;
                        } else {
                            f.push(self.rx[i]);
                            i += 1;
                        }
                    }
                    self.rx.drain(..=e);
                    return Ok(Some(f));
                }
            } else {
                self.rx.clear(); // boot log text
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.port.read(&mut self.rx, 65536, left.min(Duration::from_millis(50))).map_err(|e| e.to_string())?;
        }
    }

    /// One command; returns its data without the status bytes, and the value field
    fn command(&mut self, op: u8, data: &[u8], checksum: u32, timeout: Duration) -> Result<(Vec<u8>, u32), String> {
        let mut pkt = vec![0x00, op];
        pkt.extend((data.len() as u16).to_le_bytes());
        pkt.extend(checksum.to_le_bytes());
        pkt.extend_from_slice(data);
        self.port.write(&slip(&pkt)).map_err(|e| e.to_string())?;
        let end = Instant::now() + timeout;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let Some(f) = (if left.is_zero() { None } else { self.frame(left)? }) else {
                return Err(format!("no answer to command 0x{op:02x}"));
            };
            if f.len() < 8 || f[0] != 0x01 || f[1] != op {
                continue; // late SYNC replies
            }
            let len = u16::from_le_bytes([f[2], f[3]]) as usize;
            if f.len() < 8 + len {
                continue;
            }
            let value = u32::from_le_bytes([f[4], f[5], f[6], f[7]]);
            let mut d = f[8..8 + len].to_vec();
            if d.len() >= 2 {
                // ROM loader: the data ends with 4 status bytes (status, error, 0, 0)
                let st = if d.len() >= 4 { d.len() - 4 } else { d.len() - 2 };
                if d[st] != 0 {
                    return Err(format!("command 0x{op:02x} failed (status {}, error 0x{:02x})", d[st], d[st + 1]));
                }
                d.truncate(st);
            }
            return Ok((d, value));
        }
    }

    fn sync(&mut self) -> bool {
        let mut d = vec![0x07, 0x07, 0x12, 0x20];
        d.extend([0x55; 32]);
        for _ in 0..12 {
            if self.command(0x08, &d, 0, Duration::from_millis(120)).is_ok() {
                std::thread::sleep(Duration::from_millis(100));
                self.port.flush_input();
                self.rx.clear();
                return true;
            }
        }
        false
    }
}

/// esptool's USB-JTAG-Serial reset into the loader: IO0 low via DTR, reset via RTS
fn reset_to_loader(port: &mut CdcPort) {
    let ms = |m| std::thread::sleep(Duration::from_millis(m));
    let _ = port.set_lines(false, false);
    ms(100);
    let _ = port.set_lines(true, false);
    ms(100);
    let _ = port.set_lines(true, true); // through (1,1), not (0,0)
    let _ = port.set_lines(false, true);
    ms(100);
    let _ = port.set_lines(false, false);
}

/// Flash `images` on the ESP32 at `id`. `reopen` waits for the board to come back after a
/// reset and returns where it is now (None = gone). `progress(stage, 0..1)`.
pub fn flash(
    id: UsbId,
    target: Option<&str>,
    load: &dyn Fn(&str) -> Result<(u32, Vec<Image>), String>,
    reopen: &mut dyn FnMut(Duration) -> Option<UsbId>,
    progress: &mut dyn FnMut(&str, f32),
) -> Result<(), String> {
    progress("Resetting into the bootloader", 0.0);
    {
        let mut port = CdcPort::open(&id).map_err(|e| format!("cannot open the board: {e}"))?;
        reset_to_loader(&mut port);
    }
    std::thread::sleep(Duration::from_millis(600));
    progress("Connecting to the bootloader", 0.02);
    let end = Instant::now() + Duration::from_secs(20);
    let mut rom = loop {
        if Instant::now() > end {
            return Err("the board did not come back in its bootloader".into());
        }
        let Some(now) = reopen(Duration::from_millis(500)) else { continue };
        let Ok(port) = CdcPort::open(&now) else {
            std::thread::sleep(Duration::from_millis(300));
            continue;
        };
        let mut rom = Rom { port, rx: Vec::new() };
        if rom.sync() {
            break rom;
        }
        // Still the application (the reset did not take): try once more
        reset_to_loader(&mut rom.port);
        drop(rom);
        std::thread::sleep(Duration::from_millis(600));
    };
    // Which chip? GET_SECURITY_INFO: flags u32, crypt count u8, key purposes [7], chip ID u32
    let rom_chip = rom.command(0x14, &[], 0, Duration::from_millis(1000)).ok().and_then(|(d, _)| (d.len() >= 16).then(|| u32::from_le_bytes([d[12], d[13], d[14], d[15]])));
    let target: String = match (target, rom_chip) {
        (Some(t), Some(got)) if chip_id(t).is_some_and(|w| w != got) => {
            return Err(format!("this board is not an {t} (ROM chip ID {got}): nothing was written"));
        }
        (Some(t), _) => t.to_string(),
        (None, Some(got)) => chip_name(got).ok_or_else(|| format!("unknown chip (ROM chip ID {got}): nothing was written"))?.to_string(),
        (None, None) => return Err("the bootloader did not say which chip this is: nothing was written".into()),
    };
    let target = target.as_str();
    progress(&format!("Found an {target}"), 0.04);
    let (flash_size, images) = load(target)?;
    let images = &images[..];
    rom.command(0x0D, &le(&[0, 0]), 0, Duration::from_secs(3)).map_err(|e| format!("SPI attach: {e}"))?;
    rom.command(0x0B, &le(&[0, flash_size, 64 << 10, 4 << 10, 256, 0xFFFF]), 0, Duration::from_secs(3)).map_err(|e| format!("SPI flash parameters: {e}"))?;
    const BLOCK: usize = 0x400;
    let total: usize = images.iter().map(|i| i.data.len()).sum::<usize>().max(1);
    let mut done = 0usize;
    for im in images {
        let size = im.data.len();
        let blocks = size.div_ceil(BLOCK);
        progress(&format!("Erasing {}", im.name), 0.05 + 0.85 * done as f32 / total as f32);
        rom.command(0x02, &le(&[size as u32, blocks as u32, BLOCK as u32, im.offset, 0]), 0, Duration::from_millis(10_000 + (size / 1024) as u64 * 60))
            .map_err(|e| format!("erase at 0x{:x}: {e}", im.offset))?;
        for seq in 0..blocks {
            let mut blk = vec![0xFFu8; BLOCK];
            let a = seq * BLOCK;
            let b = (a + BLOCK).min(size);
            blk[..b - a].copy_from_slice(&im.data[a..b]);
            let ck = blk.iter().fold(0xEFu32, |c, &x| c ^ x as u32);
            let mut d = le(&[BLOCK as u32, seq as u32, 0, 0]);
            d.extend_from_slice(&blk);
            let mut err = String::new();
            for _ in 0..3 {
                match rom.command(0x03, &d, ck, Duration::from_secs(3)) {
                    Ok(_) => {
                        err.clear();
                        break;
                    }
                    Err(e) => err = e,
                }
            }
            if !err.is_empty() {
                return Err(format!("write {} block {seq}: {err}", im.name));
            }
            if seq % 8 == 7 || seq + 1 == blocks {
                progress(&format!("Writing {}", im.name), 0.05 + 0.85 * (done + b) as f32 / total as f32);
            }
        }
        done += size;
        progress(&format!("Verifying {}", im.name), 0.05 + 0.85 * done as f32 / total as f32);
        let (r, _) = rom
            .command(0x13, &le(&[im.offset, size as u32, 0, 0]), 0, Duration::from_millis(8000 + (size / 1024) as u64 * 10))
            .map_err(|e| format!("verify {}: {e}", im.name))?;
        let got = if r.len() >= 32 { String::from_utf8_lossy(&r[..32]).to_lowercase() } else { r.iter().map(|b| format!("{b:02x}")).collect() };
        if got != md5_hex(&im.data) {
            return Err(format!("verify {}: MD5 mismatch", im.name));
        }
    }
    progress("Starting the new firmware", 0.95);
    let _ = rom.command(0x04, &le(&[1]), 0, Duration::from_secs(2)); // FLASH_END, stay in the loader
    if target == "esp32s3" {
        // Entering the loader over USB Serial/JTAG latches "force download boot"
        // (RTC_CNTL_OPTION1_REG bit 0): clear it as esptool does, or the board stays in the ROM
        let _ = rom.command(0x09, &le(&[0x6000_812C, 0, 1, 0]), 0, Duration::from_millis(500));
    }
    let _ = rom.port.set_lines(false, true);
    std::thread::sleep(Duration::from_millis(200));
    let _ = rom.port.set_lines(false, false);
    std::thread::sleep(Duration::from_millis(200));
    progress("Done", 1.0);
    Ok(())
}

/// `flash_args` as the ESP-SDR export writes it: "--flash-size 4MB" and "0x10000 dir/app.bin" lines.
/// Returns the flash size in bytes and (offset, path) pairs.
pub fn parse_flash_args(text: &str) -> (u32, Vec<(u32, String)>) {
    let tok: Vec<&str> = text.split_whitespace().collect();
    let mut size = 4 << 20;
    let mut parts = Vec::new();
    let mut i = 0;
    while i < tok.len() {
        let t = tok[i];
        if (t == "--flash-size" || t == "--flash_size") && i + 1 < tok.len() {
            if let Some(mb) = tok[i + 1].strip_suffix("MB").and_then(|m| m.parse::<u32>().ok()) {
                size = mb << 20;
            }
            i += 2;
        } else if let Some(h) = t.strip_prefix("0x") {
            if let (Ok(off), Some(name)) = (u32::from_str_radix(h, 16), tok.get(i + 1)) {
                parts.push((off, name.to_string()));
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    parts.sort_by_key(|p| p.0);
    (size, parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_reference_values() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"The quick brown fox jumps over the lazy dog"), "9e107d9d372bb6826bd81d3542a419d6");
        let big: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect();
        assert_eq!(md5_hex(&big).len(), 32);
    }

    #[test]
    fn slip_escapes_the_frame_bytes() {
        assert_eq!(slip(&[1, 0xC0, 2, 0xDB]), vec![0xC0, 1, 0xDB, 0xDC, 2, 0xDB, 0xDD, 0xC0]);
    }

    #[test]
    fn reads_flash_args() {
        let (size, parts) = parse_flash_args("--flash-mode dio\n--flash-freq 80m\n--flash-size 2MB\n0x8000 esp32c6/1-partition-table.bin\n0x0 esp32c6/0-bootloader.bin\n0x10000 esp32c6/2-esp_sdr.bin\n");
        assert_eq!(size, 2 << 20);
        assert_eq!(parts[0], (0, "esp32c6/0-bootloader.bin".to_string()));
        assert_eq!(parts.len(), 3);
        assert_eq!(chip_id("esp32c5"), Some(23));
    }
}
