//! Telemetry of Hors 1 (Khors-1, NORAD 57188): the CAN messages inside the 38k4 frames
//! ([`crate::geoscan::Hors38k4Deframer`]), the block transfer on top of them and the fields that
//! could be identified. No public description exists; everything here was worked out on one pass
//! recorded on 2026-12-25 (75 frames, 193 messages). docs/HORS.md has the evidence and says for
//! each field how sure it is.
//!
//! - Frame (97 bytes): message count (0 - 8), then 12-byte messages, 0xAA filler.
//! - Message: 32-bit little-endian id, 8 data bytes. Id bits 0-7 node, 8-14 constant per node,
//!   15-22 `kind`, 23 set on the data message of a pair, 24-27 sequence counter.
//! - Block transfer, pairs of messages with the same counter: a header (4-byte block name, u32
//!   offset 0, 8, 16 ...; `kind` = CRC-8 over header data, data and length) and a data message
//!   (`kind` = number of valid bytes). The last pair has the CRC-32 of the block in place of
//!   the offset, `kind` 9 and the data u32 0, u32 block length.

/// Block name of node 0x11's 105-byte block (radio settings, attitude, temperatures)
pub const BLOCK_MAIN: [u8; 4] = [0x72, 0x2f, 0x54, 0x72];
/// Block name of node 0x09's 62-byte block
pub const BLOCK_09: [u8; 4] = [0x72, 0x2f, 0x54, 0x45];
/// The satellite's clock counts seconds from 2000-01-01 00:00:00 UTC
pub const EPOCH_2000: i64 = 946_684_800;

const NODE_MAIN: u8 = 0x11;
/// `kind` of the data message that closes a block
const KIND_END: u8 = 9;
/// Largest block accepted (the counter has 4 bits, so 15 chunks + the end pair)
const MAX_LEN: usize = 120;
/// An unfinished block is given up after this many seconds (a whole one takes about 1 s)
const BLOCK_TIMEOUT_S: f64 = 15.0;

/// One CAN message of the downlink
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanMsg {
    pub id: u32,
    pub data: [u8; 8],
}

impl CanMsg {
    pub fn node(&self) -> u8 {
        self.id as u8
    }
    /// Id bits 15-22: CRC-8 (block header), length (block data) or message type
    pub fn kind(&self) -> u8 {
        (self.id >> 15) as u8
    }
    pub fn is_data(&self) -> bool {
        self.id & (1 << 23) != 0
    }
    pub fn counter(&self) -> u8 {
        ((self.id >> 24) & 15) as u8
    }
    fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.data[at..at + 4].try_into().unwrap())
    }
}

/// The CAN messages of one frame (none when the count byte or the size is not plausible)
pub fn messages(frame: &[u8]) -> Vec<CanMsg> {
    let n = frame.first().copied().unwrap_or(0) as usize;
    if n > 8 || frame.len() < 1 + 12 * n {
        return Vec::new();
    }
    frame[1..1 + 12 * n]
        .chunks_exact(12)
        .map(|c| CanMsg { id: u32::from_le_bytes(c[..4].try_into().unwrap()), data: c[4..].try_into().unwrap() })
        .collect()
}

/// CRC-8 of a block pair: poly 0x31, init 0xFF, MSB first, over the header's 8 data bytes, the
/// data message's 8 bytes and its `kind` byte
pub fn pair_crc(header: &CanMsg, data: &CanMsg) -> u8 {
    let mut c = 0xffu8;
    for b in header.data.iter().chain(&data.data).copied().chain([data.kind()]) {
        c ^= b;
        for _ in 0..8 {
            c = if c & 0x80 != 0 { (c << 1) ^ 0x31 } else { c << 1 };
        }
    }
    c
}

/// CRC-32 (IEEE 802.3, as zip): the block check
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 };
        }
    }
    !c
}

/// A block as far as it was received
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub node: u8,
    pub name: [u8; 4],
    /// None: that byte was not received
    pub bytes: Vec<Option<u8>>,
    /// Length and CRC-32 from the closing pair
    pub end: Option<(usize, u32)>,
    /// Time of its first message (the caller's clock, s)
    pub time: f64,
}

impl Block {
    /// The block's bytes when all of them are there and the CRC-32 agrees
    pub fn verified(&self) -> Option<Vec<u8>> {
        let (len, crc) = self.end?;
        let v: Vec<u8> = self.bytes.get(..len)?.iter().copied().collect::<Option<_>>()?;
        (crc32(&v) == crc).then_some(v)
    }

    pub fn received(&self) -> usize {
        self.bytes.iter().flatten().count()
    }

    fn get<const N: usize>(&self, at: usize) -> Option<[u8; N]> {
        let mut out = [0; N];
        for (k, o) in out.iter_mut().enumerate() {
            *o = (*self.bytes.get(at + k)?)?;
        }
        Some(out)
    }
    pub fn u32(&self, at: usize) -> Option<u32> {
        self.get(at).map(u32::from_le_bytes)
    }
    fn i8s<const N: usize>(&self, at: usize) -> Option<[i8; N]> {
        self.get::<N>(at).map(|b| b.map(|x| x as i8))
    }

    /// The satellite's clock (both blocks start with it), unix time
    pub fn clock(&self) -> Option<i64> {
        self.u32(0).map(|s| s as i64 + EPOCH_2000)
    }

    /// The identified fields of node 0x11's block
    pub fn main(&self) -> Option<MainBlock> {
        (self.node == NODE_MAIN && self.name == BLOCK_MAIN).then(|| MainBlock {
            clock: self.clock(),
            freq_hz: [self.u32(0x13), self.u32(0x17)],
            rates: [self.u32(0x1b), self.u32(0x1f), self.u32(0x23), self.u32(0x27)],
            can_sent: self.u32(0x34),
            fixed_vector: self.i8s(0x3e).map(|v| v.map(|x| x as f64 / 100.0)),
            rate_dps: self.i8s(0x41).map(|v| v.map(|x| x as f64 / 10.0)),
            vector: self.i8s(0x44).map(|v| v.map(|x| x as f64 / 100.0)),
            temps_c: self.i8s(0x4b).map(|v| v.map(|t: i8| (t != -128).then_some(t))),
        })
    }
}

/// Identified fields of node 0x11's block; None = not received. docs/HORS.md: which of them are
/// confirmed and which only likely.
#[derive(Clone, Debug, PartialEq)]
pub struct MainBlock {
    /// Confirmed: the satellite's clock (unix time)
    pub clock: Option<i64>,
    /// Confirmed values (435.300 MHz twice); which one is receive and which transmit is not known
    pub freq_hz: [Option<u32>; 2],
    /// Confirmed as the radio's bit rates for 38400 and 9600; what each entry is for is not known
    pub rates: [Option<u32>; 4],
    /// Confirmed: counts the CAN messages the satellite sends down
    pub can_sent: Option<u32>,
    /// Likely a unit vector (its length is 1.00), constant over the pass
    pub fixed_vector: Option<[f64; 3]>,
    /// Likely the angular rate, deg/s (agrees with how `vector` turns)
    pub rate_dps: Option<[f64; 3]>,
    /// A unit vector (length 1.00 in all blocks) in body axes; to what it points is not known
    pub vector: Option<[f64; 3]>,
    /// Likely temperatures in deg C (None: -128, no sensor); where they are is not known
    pub temps_c: Option<[Option<i8>; 8]>,
}

fn list<T>(v: &[T], f: impl Fn(&T) -> String) -> String {
    v.iter().map(f).collect::<Vec<_>>().join(" ")
}

impl MainBlock {
    /// One line for the decoder panel; "?" marks the fields that are only likely
    pub fn text(&self) -> String {
        let mut p = Vec::new();
        if let Some(t) = self.clock {
            p.push(format!("sat clock {}", utc(t)));
        }
        if let [Some(a), Some(b)] = self.freq_hz {
            p.push(format!("radio {:.3} / {:.3} MHz", a as f64 / 1e6, b as f64 / 1e6));
        }
        if self.rates.iter().all(|r| r.is_some()) {
            p.push(format!("{} bd", self.rates.iter().flatten().map(|r| r.to_string()).collect::<Vec<_>>().join(" / ")));
        }
        if let Some(n) = self.can_sent {
            p.push(format!("{n} CAN msgs sent"));
        }
        if let Some(t) = self.temps_c {
            p.push(format!("temp? {} C", list(&t, |t| t.map_or("-".into(), |t| t.to_string()))));
        }
        if let Some(r) = self.rate_dps {
            p.push(format!("turn rate? {} deg/s", list(&r, |x| format!("{x:.1}"))));
        }
        if let Some(v) = self.vector {
            p.push(format!("unit vector {}", list(&v, |x| format!("{x:.2}"))));
        }
        p.join(" | ")
    }
}

/// "2026-12-25 20:11:00 UTC"
pub fn utc(t: i64) -> String {
    let (days, s) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    // civil date from days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC", s / 3600, s / 60 % 60, s % 60)
}

/// What came out of a frame
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// A block, whole (CRC-32 checked: [`Block::verified`]) or given up with parts missing
    Block(Block),
    /// A message outside the block transfer
    Msg(CanMsg),
}

impl Item {
    /// One line for the frame list
    pub fn text(&self) -> String {
        match self {
            Item::Block(b) => {
                let part = match (b.verified(), b.end) {
                    (Some(_), _) => String::new(),
                    (None, Some((len, _))) => format!(" ({} of {len} bytes)", b.received()),
                    (None, None) => format!(" ({} bytes, no end)", b.received()),
                };
                let body = match b.main() {
                    Some(m) => m.text(),
                    None => b.clock().map(|t| format!("sat clock {}", utc(t))).unwrap_or_default(),
                };
                format!("node {:02x} block{part}: {body}", b.node)
            }
            Item::Msg(m) => match (m.node(), m.kind()) {
                (0x08, 0x91) => {
                    let d = m.data;
                    format!("node 08 date 20{:02}-{:02}-{:02} {:02}:{:02}:{:02} UTC", d[0], d[1], d[2], d[3], d[4], d[5])
                }
                (0x32, 0xe0) => format!("node 32 memory {:04x}: {}", m.word(0), hex(&m.data[4..])),
                (n, k) => format!("node {n:02x} type {k:02x}: {}", hex(&m.data)),
            },
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

struct Open {
    block: Block,
    /// Counter of the pair at offset 0: tells the block from the next one
    base: u8,
}

/// Collects the CAN messages of the frames into blocks. The frames may come out of order (they
/// do: a burst's frames are not sent by offset only) and some may be missing.
#[derive(Default)]
pub struct HorsTelemetry {
    /// Block headers waiting for their data message
    headers: Vec<(f64, CanMsg)>,
    open: Vec<Open>,
    /// The last verified node 0x11 block
    pub last: Option<MainBlock>,
    /// Verified blocks
    pub blocks: u64,
}

impl HorsTelemetry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one CRC-checked frame received at `time` (s, any epoch)
    pub fn push(&mut self, time: f64, frame: &[u8]) -> Vec<Item> {
        let mut out = Vec::new();
        self.headers.retain(|h| (time - h.0).abs() < BLOCK_TIMEOUT_S);
        let (old, keep) = std::mem::take(&mut self.open).into_iter().partition(|o| (time - o.block.time).abs() >= BLOCK_TIMEOUT_S);
        self.open = keep;
        self.give_up(old, &mut out);
        for m in messages(frame) {
            if m.is_data() {
                let pair = self.headers.iter().position(|(_, h)| {
                    h.node() == m.node() && h.counter() == m.counter() && pair_crc(h, &m) == h.kind()
                });
                match pair {
                    Some(k) => {
                        let h = self.headers.remove(k).1;
                        self.add(time, h, m, &mut out);
                    }
                    None => out.push(Item::Msg(m)),
                }
            } else if [BLOCK_MAIN, BLOCK_09].iter().any(|n| m.data.starts_with(n)) {
                self.headers.push((time, m));
            } else {
                out.push(Item::Msg(m));
            }
        }
        out
    }

    /// The signal is over: the unfinished blocks
    pub fn flush(&mut self) -> Vec<Item> {
        let mut out = Vec::new();
        self.headers.clear();
        let old = std::mem::take(&mut self.open);
        self.give_up(old, &mut out);
        out
    }

    fn give_up(&mut self, old: Vec<Open>, out: &mut Vec<Item>) {
        out.extend(old.into_iter().map(|o| Item::Block(o.block)));
    }

    fn add(&mut self, time: f64, h: CanMsg, d: CanMsg, out: &mut Vec<Item>) {
        let name: [u8; 4] = h.data[..4].try_into().unwrap();
        let end = d.kind() == KIND_END;
        // the closing pair follows the last chunk
        let at = if end { d.word(4) } else { h.word(4) } as usize;
        if at > MAX_LEN || (!end && (at % 8 != 0 || d.kind() > 8)) {
            return;
        }
        let base = h.counter().wrapping_sub(at.div_ceil(8) as u8) & 15;
        let k = match self.open.iter().position(|o| o.block.node == h.node() && o.block.name == name && o.base == base) {
            Some(k) => k,
            None => {
                let block = Block { node: h.node(), name, bytes: Vec::new(), end: None, time };
                self.open.push(Open { block, base });
                self.open.len() - 1
            }
        };
        let b = &mut self.open[k].block;
        if end {
            b.end = Some((at, h.word(4)));
        } else {
            let n = d.kind() as usize;
            if b.bytes.len() < at + n {
                b.bytes.resize(at + n, None);
            }
            for (slot, v) in b.bytes[at..at + n].iter_mut().zip(d.data) {
                *slot = Some(v);
            }
        }
        if b.verified().is_some() {
            let b = self.open.remove(k).block;
            self.blocks += 1;
            if let Some(m) = b.main() {
                self.last = Some(m);
            }
            out.push(Item::Block(b));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 75 frames of the pass of 2026-12-25 (time in the recording, data)
    fn frames() -> Vec<(f64, Vec<u8>)> {
        include_str!("../testdata/hors1_frames.txt")
            .lines()
            .filter_map(|l| {
                let (head, hex) = l.split_once(" 97 B: ")?;
                let t = head.split("t=").nth(1)?.split('s').next()?.trim().parse().ok()?;
                Some((t, (0..97).map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap()).collect()))
            })
            .collect()
    }

    fn decode(f: &[(f64, Vec<u8>)]) -> (HorsTelemetry, Vec<Item>) {
        let mut h = HorsTelemetry::new();
        let mut out: Vec<Item> = f.iter().flat_map(|(t, b)| h.push(*t, b)).collect();
        out.extend(h.flush());
        (h, out)
    }

    fn blocks(items: &[Item]) -> Vec<&Block> {
        items.iter().filter_map(|i| if let Item::Block(b) = i { Some(b) } else { None }).collect()
    }

    #[test]
    fn check_values() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc(EPOCH_2000 + 59 * 86_400), "2000-02-29 00:00:00 UTC");
    }

    #[test]
    fn every_pair_passes_its_crc() {
        let f = frames();
        assert_eq!(f.len(), 75);
        let m: Vec<CanMsg> = f.iter().flat_map(|(_, b)| messages(b)).collect();
        assert_eq!(m.len(), 193);
        let pairs: Vec<_> = m.windows(2).filter(|w| w[1].is_data()).collect();
        assert_eq!(pairs.len(), 88);
        for w in pairs {
            assert!(!w[0].is_data() && w[0].counter() == w[1].counter());
            assert_eq!(pair_crc(&w[0], &w[1]), w[0].kind());
        }
    }

    #[test]
    fn blocks_of_the_pass() {
        let (h, items) = decode(&frames());
        let b = blocks(&items);
        // node 11 six times (the first and the last with parts missing), node 09 once
        assert_eq!(b.len(), 7);
        assert_eq!(h.blocks, 5);
        assert_eq!(b.iter().filter(|b| b.verified().is_some_and(|v| v.len() == 105)).count(), 4);
        assert_eq!(b.iter().filter(|b| b.node == 9 && b.verified().is_some_and(|v| v.len() == 62)).count(), 1);
        // recording start (unix) + time of the block: the satellite's clock is 1 - 3 s behind
        for b in &b {
            if let Some(c) = b.clock() {
                let late = 1_798_229_332.8 + b.time - c as f64;
                assert!((0.5..3.5).contains(&late), "{late}");
            }
        }
    }

    #[test]
    fn fields() {
        let (h, items) = decode(&frames());
        let m: Vec<MainBlock> = blocks(&items).iter().filter_map(|b| b.main()).collect();
        let last = h.last.unwrap();
        assert_eq!(utc(last.clock.unwrap()), "2026-12-25 20:11:33 UTC");
        assert_eq!(last.freq_hz, [Some(435_300_000); 2]);
        assert_eq!(last.rates, [Some(2400), Some(38_400), Some(9600), Some(9600)]);
        assert_eq!(last.temps_c.unwrap(), [Some(30), Some(14), Some(21), Some(11), Some(37), None, Some(22), Some(12)]);
        // messages between the blocks: 30 per node 11 block, + 2 of node 08, + 18 of node 09
        let sent: Vec<u32> = m.iter().filter_map(|m| m.can_sent).collect();
        assert_eq!(sent.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>(), [32, 48, 30, 30]);
        // the vector has length 1 in every block
        let len = |v: [f64; 3]| v.iter().map(|x| x * x).sum::<f64>().sqrt();
        let v: Vec<f64> = m.iter().filter_map(|m| m.vector).map(len).collect();
        assert_eq!(v.len(), 6);
        assert!(v.iter().all(|l| (l - 1.0).abs() < 0.005), "{v:?}");
        assert!(last.text().starts_with("sat clock 2026-12-25 20:11:33 UTC | radio 435.300 / 435.300 MHz | 2400 / 38400 / 9600 / 9600 bd |"), "{}", last.text());
    }

    #[test]
    fn other_messages() {
        let (_, items) = decode(&frames());
        let t: Vec<String> = items.iter().filter(|i| matches!(i, Item::Msg(_))).map(|i| i.text()).collect();
        assert_eq!(t.len(), 17);
        assert!(t.contains(&"node 08 date 2026-12-25 20:10:19 UTC".to_string()));
        assert!(t.contains(&"node 32 memory 0584: 5a85c132".to_string()));
    }

    #[test]
    fn missing_and_shuffled_frames() {
        // the frames of the block at t = 99.5 s backwards: the same block
        let mut f: Vec<_> = frames().into_iter().filter(|f| (99.0..101.0).contains(&f.0)).collect();
        f.reverse();
        let (h, items) = decode(&f);
        assert_eq!((h.blocks, items.len()), (1, 1));
        // one frame lost: no verified block, what is there is kept
        let gone = f.remove(3).1;
        let (h, items) = decode(&f);
        assert_eq!((h.blocks, h.last.is_none(), items.len()), (0, true, 1));
        assert!(items[0].text().contains(" of 105 bytes)"), "{}", items[0].text());
        // a wrong byte does not get into a block
        let mut bad = gone;
        bad[18] ^= 1;
        f.push((100.1, bad));
        assert_eq!(decode(&f).0.blocks, 0);
        // junk
        assert!(messages(&[]).is_empty() && messages(&[0xff; 97]).is_empty() && messages(&[8; 20]).is_empty());
    }
}
