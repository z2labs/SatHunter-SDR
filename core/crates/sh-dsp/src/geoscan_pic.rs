//! A Geoscan picture from its parts: a 640 x 480 JPEG file (baseline, 4:2:2, no restart markers) sent
//! in pieces of 54 bytes, each with its offset. Parts get lost, so an ordinary JPEG reader stops at
//! the first hole. Here every unbroken run of bytes is decoded for itself: the Huffman code falls
//! into step again after some blocks, the end of the run tells which start was right, and the place
//! and the brightness come from the runs next to it.

use std::collections::BTreeMap;

pub const W: usize = 640;
pub const H: usize = 480;
const MCUS: usize = (W / 16) * (H / 8);
const ROW: usize = W / 16;
/// Bytes in one part
pub const PART: usize = 54;
/// The camera's JPEG header, the same in every picture: used when the first parts are missing
static HEADER: &[u8; 623] = include_bytes!("geoscan_jpeg_header.bin");
/// Typical bytes per MCU, before the length of this picture is known
const BYTES_PER_MCU: f64 = 12.0;

const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50,
    43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

type Huff = Vec<(u8, u8)>;

struct Tables {
    q: [[f32; 64]; 2],
    dc: [Huff; 2],
    ac: [Huff; 2],
}

fn tables(h: &[u8]) -> Option<Tables> {
    let mut t = Tables { q: [[0.0; 64]; 2], dc: Default::default(), ac: Default::default() };
    let mut p = 2;
    while p + 4 <= h.len() {
        let (m, l) = (h[p + 1], (h[p + 2] as usize) << 8 | h[p + 3] as usize);
        let s = h.get(p + 4..p + 2 + l)?;
        match m {
            0xdb => {
                for s in s.chunks_exact(65) {
                    for k in 0..64 {
                        t.q[(s[0] & 1) as usize][k] = s[1 + k] as f32;
                    }
                }
            }
            0xc4 => {
                let mut s = s;
                while s.len() > 17 {
                    let mut v = vec![(0u8, 0u8); 65536];
                    let (mut code, mut k) = (0usize, 17);
                    for len in 1..=16usize {
                        for _ in 0..s[len] {
                            let a = code << (16 - len);
                            v.get_mut(a..a + (1 << (16 - len)))?.fill((len as u8, *s.get(k)?));
                            k += 1;
                            code += 1;
                        }
                        code <<= 1;
                    }
                    let n = (s[0] & 1) as usize;
                    if s[0] & 0x10 == 0 { t.dc[n] = v } else { t.ac[n] = v }
                    s = &s[k..];
                }
            }
            _ => {}
        }
        p += 2 + l;
    }
    (t.dc.iter().chain(&t.ac).all(|v| !v.is_empty()) && t.q.iter().all(|q| q[0] > 0.0)).then_some(t)
}

struct Bits<'a> {
    d: &'a [u8],
    n: usize,
}

impl Bits<'_> {
    fn look(&self, p: usize) -> usize {
        let b = |k: usize| *self.d.get(k).unwrap_or(&0) as usize;
        let k = p >> 3;
        ((b(k) << 16 | b(k + 1) << 8 | b(k + 2)) >> (8 - (p & 7))) & 0xffff
    }
    /// `s` bits as a JPEG coefficient
    fn coef(&self, p: usize, s: usize) -> i32 {
        let v = (self.look(p) >> (16 - s)) as i32;
        if v >> (s - 1) == 1 { v } else { v - (1 << s) + 1 }
    }
}

/// A block: its part of the MCU (0, 1 = luma, 2 = Cb, 3 = Cr) the coefficients (DC as difference)
/// and the bit it starts at
type Block = (u8, [i16; 64], usize);

/// Blocks from bit `p`, part `ph` on, up to the end of the data; none = the code broke before it
fn parse(t: &Tables, b: &Bits, mut p: usize, mut ph: u8, limit: usize) -> Option<Vec<Block>> {
    let mut out = Vec::new();
    while p < limit {
        let c = (ph >> 1) as usize;
        let from = p;
        let mut k = [0i16; 64];
        let (l, v) = t.dc[c][b.look(p)];
        if l == 0 {
            return (b.n - p < 16).then_some(out);
        }
        if v > 11 {
            return None;
        }
        p += l as usize;
        if v > 0 {
            k[0] = b.coef(p, v as usize) as i16;
            p += v as usize;
        }
        let mut i = 1usize;
        while i < 64 {
            let (l, v) = t.ac[c][b.look(p)];
            if p >= b.n {
                return Some(out);
            }
            if l == 0 {
                return (b.n - p < 16).then_some(out);
            }
            p += l as usize;
            let (r, s) = ((v >> 4) as usize, (v & 15) as usize);
            if s == 0 {
                match r {
                    15 => i += 16,
                    0 => break,
                    _ => return None,
                }
                continue;
            }
            i += r;
            if i > 63 {
                return None;
            }
            k[ZIGZAG[i] as usize] = b.coef(p, s) as i16;
            p += s;
            i += 1;
        }
        if p > b.n {
            return Some(out);
        }
        out.push((ph, k, from));
        ph = (ph + 1) & 3;
    }
    Some(out)
}

fn idct(k: &[f32; 64], cos: &[[f32; 8]; 8]) -> [f32; 64] {
    let mut a = [0f32; 64];
    for v in 0..8 {
        for x in 0..8 {
            a[v * 8 + x] = (0..8).map(|u| k[v * 8 + u] * cos[x][u]).sum();
        }
    }
    let mut o = [0f32; 64];
    for x in 0..8 {
        for y in 0..8 {
            o[y * 8 + x] = (0..8).map(|v| a[v * 8 + x] * cos[y][v]).sum();
        }
    }
    o
}

type Mcu = [[f32; 64]; 4];

/// Whole MCUs of a run of blocks, brightness and colour relative to the first
fn mcus(t: &Tables, blocks: &[Block]) -> Vec<Mcu> {
    let mut cos = [[0f32; 8]; 8];
    for (x, r) in cos.iter_mut().enumerate() {
        for (u, c) in r.iter_mut().enumerate() {
            let s = if u == 0 { 0.125f32.sqrt() } else { 0.5 };
            *c = s * ((2 * x + 1) as f32 * u as f32 * std::f32::consts::PI / 16.0).cos();
        }
    }
    let mut qn = [[0f32; 64]; 2];
    for c in 0..2 {
        for i in 0..64 {
            qn[c][ZIGZAG[i] as usize] = t.q[c][i];
        }
    }
    let skip = blocks.iter().position(|b| b.0 == 0).unwrap_or(blocks.len());
    let mut dc = [0f32; 3];
    blocks[skip..]
        .chunks_exact(4)
        .map(|m| {
            let mut o = [[0f32; 64]; 4];
            for (j, (_, k, _)) in m.iter().enumerate() {
                let (c, d) = (j >> 1, j.saturating_sub(1));
                dc[d] += k[0] as f32;
                let mut f = [0f32; 64];
                for i in 0..64 {
                    f[i] = k[i] as f32 * qn[c][i];
                }
                f[0] = dc[d] * qn[c][0];
                o[j] = idct(&f, &cos);
            }
            o
        })
        .collect()
}

fn mean(b: &[f32; 64]) -> f32 {
    b.iter().sum::<f32>() / 64.0
}

/// Mean of each of the three colours of an MCU
fn means(m: &Mcu) -> [f32; 3] {
    [(mean(&m[0]) + mean(&m[1])) / 2.0, mean(&m[2]), mean(&m[3])]
}

/// Brightness of the top and the bottom line of an MCU
fn edges(m: &Mcu) -> [[f32; 16]; 2] {
    [0, 56].map(|l| std::array::from_fn(|x| m[x / 8][l + x % 8]))
}

fn median(v: &mut [f32]) -> f32 {
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

/// What a part brought
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pushed {
    New,
    Known,
    /// Two parts in a row say something else than those kept for their places: this is another
    /// picture under the same number, and the caller starts afresh
    OtherPicture,
}

/// The parts of one picture
#[derive(Clone, Default)]
pub struct Picture {
    parts: BTreeMap<u32, [u8; PART]>,
    /// those whose packet had bits repaired: mostly right, a good one takes the place
    weak: std::collections::BTreeSet<u32>,
    clash: u32,
}

/// The picture as far as it can be drawn
pub struct Drawn {
    /// 640 x 480 RGB, dark grey where parts are missing
    pub rgb: Vec<u8>,
    /// Share of the area drawn, 0..1
    pub area: f64,
}

impl Picture {
    /// Take a part (`good` = its packet needed no repair)
    pub fn push(&mut self, offset: u32, data: &[u8; PART], good: bool) -> Pushed {
        // no picture is near 256 kB; parts lie on multiples of 54
        if offset as usize % PART != 0 || offset > 262_144 {
            return Pushed::Known;
        }
        let weak = self.weak.contains(&offset);
        match self.parts.get(&offset) {
            Some(d) if good && !weak && d != data => {
                self.clash += 1;
                return if self.clash < 2 { Pushed::Known } else { Pushed::OtherPicture };
            }
            Some(_) if !good || !weak => return Pushed::Known,
            _ => {}
        }
        if good {
            self.clash = 0;
            self.weak.remove(&offset);
        } else {
            self.weak.insert(offset);
        }
        self.parts.insert(offset, *data);
        Pushed::New
    }

    pub fn parts(&self) -> usize {
        self.parts.len()
    }

    /// Parts of the whole file, when its last one is here
    pub fn total(&self) -> Option<usize> {
        let (o, d) = self.parts.iter().next_back()?;
        let prev = o.checked_sub(PART as u32).and_then(|p| self.parts.get(&p)).map(|p| p[PART - 1]);
        (end_of(prev, d).is_some()).then_some(*o as usize / PART + 1)
    }

    /// The JPEG file when no part is missing
    pub fn jpeg(&self) -> Option<Vec<u8>> {
        (self.total()? == self.parts.len() && self.weak.is_empty()).then(|| {
            let mut v: Vec<u8> = self.parts.values().flatten().copied().collect();
            let e = v.windows(2).rposition(|w| w == [0xff, 0xd9]).unwrap_or(v.len() - 2);
            v.truncate(e + 2);
            v
        })
    }

    fn tables(&self) -> Option<Tables> {
        let n = HEADER.len().div_ceil(PART);
        let own: Vec<u8> = (0..n).map_while(|k| self.parts.get(&((k * PART) as u32))).flatten().copied().take(HEADER.len()).collect();
        (own.len() == HEADER.len()).then(|| tables(&own)).flatten().or_else(|| tables(HEADER))
    }

    pub fn draw(&self) -> Option<Drawn> {
        let t = self.tables()?;
        // unbroken runs: file offset, bytes
        let mut runs: Vec<(usize, Vec<u8>)> = Vec::new();
        for (o, d) in &self.parts {
            let o = *o as usize;
            match runs.last_mut() {
                Some((s, v)) if *s + v.len() == o => v.extend(d),
                _ => runs.push((o, d.to_vec())),
            }
        }
        struct Run {
            at: usize,
            end: usize,
            m: Vec<Mcu>,
            fixed: Option<usize>,
            /// brightness known (from the picture's first block)
            exact: bool,
        }
        let mut rs: Vec<Run> = Vec::new();
        for (o, v) in runs {
            let end = o + v.len();
            let first = o <= HEADER.len();
            let body = if first { v.get(HEADER.len() - o..).unwrap_or(&[]) } else { &v[..] };
            let eoi = (0..body.len().saturating_sub(1)).find(|&k| body[k] == 0xff && body[k + 1] == 0xd9);
            let body = &body[..eoi.unwrap_or(body.len())];
            // FF 00 stands for FF
            let mut raw = Vec::with_capacity(body.len());
            let mut ff = false;
            for &b in body {
                if !(ff && b == 0) {
                    raw.push(b);
                }
                ff = b == 0xff;
            }
            let bits = Bits { d: &raw, n: raw.len() * 8 };
            let best = if first { parse(&t, &bits, 0, 0, bits.n) } else { find(&t, &bits, eoi.is_some()) };
            let Some(bl) = best else { continue };
            let m = mcus(&t, &bl);
            // one or two blocks alone say nothing
            if m.len() < 3 && !first {
                continue;
            }
            let fixed = if first { Some(0) } else { eoi.map(|_| MCUS.saturating_sub(m.len())) };
            rs.push(Run { at: o.max(HEADER.len()), end, m, fixed, exact: first });
        }
        if rs.is_empty() {
            return None;
        }
        let mut img: Vec<Option<Mcu>> = vec![None; MCUS];
        let mut avg: Vec<Option<([f32; 3], [[f32; 16]; 2])>> = vec![None; MCUS];
        let known: usize = rs.iter().map(|r| r.m.len()).sum();
        let bytes: usize = rs.iter().map(|r| r.end - r.at).sum();
        // from the length of the file when it is known
        let per = self.total().map(|n| (n * PART - HEADER.len()) as f64 / MCUS as f64).unwrap_or_else(|| if known > 200 { bytes as f64 / known as f64 } else { BYTES_PER_MCU });
        let mut placed: Vec<Option<usize>> = vec![None; rs.len()];
        let lay = |img: &mut Vec<Option<Mcu>>, avg: &mut Vec<Option<([f32; 3], [[f32; 16]; 2])>>, m: &[Mcu], g: usize, of: [f32; 3]| {
            for (k, x) in m.iter().enumerate().take(MCUS - g.min(MCUS)) {
                let mut x = *x;
                for (j, b) in x.iter_mut().enumerate() {
                    b.iter_mut().for_each(|v| *v += of[j.saturating_sub(1)]);
                }
                avg[g + k] = Some((means(&x), edges(&x)));
                img[g + k] = Some(x);
            }
        };
        // a run nobody can tell the brightness of: middle of the scale, neutral colours
        let centre = |m: &[Mcu]| {
            let a: Vec<[f32; 3]> = m.iter().map(means).collect();
            let mut c = [0f32; 3];
            for (k, c) in c.iter_mut().enumerate() {
                *c = -median(&mut a.iter().map(|v| v[k]).collect::<Vec<_>>());
            }
            c
        };
        for (n, r) in rs.iter().enumerate() {
            if let (Some(g), true) = (r.fixed, r.exact) {
                lay(&mut img, &mut avg, &r.m, g, [0.0; 3]);
                placed[n] = Some(g);
            }
        }
        // the end of the file, or else the longest run, is the next to stand on
        if placed.iter().all(|p| p.is_none()) {
            let n = rs.iter().position(|r| r.fixed.is_some()).unwrap_or_else(|| (0..rs.len()).max_by_key(|&k| rs[k].m.len()).unwrap_or(0));
            let g = rs[n].fixed.unwrap_or_else(|| (((rs[n].at - HEADER.len()) as f64 / per) as usize).min(MCUS.saturating_sub(rs[n].m.len())));
            let c = centre(&rs[n].m);
            lay(&mut img, &mut avg, &rs[n].m, g, c);
            placed[n] = Some(g);
        }
        // then always the run nearest to a placed one
        while let Some((n, near)) = (0..rs.len())
            .filter(|&n| placed[n].is_none())
            .flat_map(|n| (0..rs.len()).filter(|&k| placed[k].is_some()).map(move |k| (n, k)))
            .min_by_key(|&(n, k)| if k < n { rs[n].at - rs[k].end } else { rs[k].at - rs[n].end })
        {
            let (r, k) = (&rs[n], &rs[near]);
            let kg = placed[near].unwrap_or(0) as f64;
            let l = r.m.len();
            let (gap, guess) = if near < n {
                let gap = (r.at - k.end) as f64;
                (gap, kg + k.m.len() as f64 + gap / per)
            } else {
                let gap = (k.at - r.end) as f64;
                (gap, kg - gap / per - l as f64)
            };
            let room = MCUS.saturating_sub(l);
            let reach = (10.0 + 2.0 * gap / per).min(150.0);
            let (lo, hi) = match r.fixed {
                Some(g) => (g, g),
                None => ((guess - reach).clamp(0.0, room as f64) as usize, (guess + reach).clamp(0.0, room as f64) as usize),
            };
            let a: Vec<_> = r.m.iter().map(|m| (means(m), edges(m))).collect();
            let mut best: Option<(f32, usize, [f32; 3])> = None;
            for g in lo..=hi {
                if (g..(g + l).min(MCUS)).any(|x| img[x].is_some()) {
                    continue;
                }
                // against the lines above and below
                let mut d: [Vec<f32>; 3] = Default::default();
                for (x, a) in a.iter().enumerate().take(MCUS - g) {
                    for (o, side) in [((g + x).checked_sub(ROW), 0), (Some(g + x + ROW), 1)] {
                        let Some(Some(v)) = o.and_then(|o| avg.get(o)) else { continue };
                        (0..16).for_each(|p| d[0].push(v.1[1 - side][p] - a.1[side][p]));
                        (1..3).for_each(|c| d[c].push(v.0[c] - a.0[c]));
                    }
                }
                if d[1].len() < 6 {
                    continue;
                }
                let of = [median(&mut d[0]), median(&mut d[1]), median(&mut d[2])];
                let e = (0..3).map(|c| d[c].iter().map(|v| (v - of[c]).abs()).sum::<f32>() / d[c].len() as f32).sum::<f32>();
                // a little weight for the expected place
                let e = e + 0.01 * (g as f32 - guess as f32).abs();
                if best.is_none_or(|b| e < b.0) {
                    best = Some((e, g, of));
                }
            }
            let (g, of) = match best {
                Some((_, g, of)) => (g, of),
                None => (r.fixed.unwrap_or(guess.clamp(0.0, room as f64) as usize), centre(&r.m)),
            };
            // never over a neighbour that is there already
            let free = (g..(g + l).min(MCUS)).take_while(|&x| img[x].is_none()).count();
            lay(&mut img, &mut avg, &r.m[..free.min(l)], g, of);
            placed[n] = Some(g);
        }
        let mut rgb = vec![40u8; W * H * 3];
        let mut lift = 0f32;
        if !rs.iter().any(|r| r.exact) {
            // brightness only relative: the darkest and the brightest in the middle of the scale
            let mut y: Vec<f32> = img.iter().flatten().flat_map(|m| m[0].iter().step_by(5).copied()).collect();
            y.sort_by(f32::total_cmp);
            lift = -(y[y.len() / 200] + y[y.len() - 1 - y.len() / 200]) / 2.0;
        }
        for (n, m) in img.iter().enumerate() {
            let Some(m) = m else { continue };
            let (r, c) = (n / ROW * 8, n % ROW * 16);
            for y in 0..8 {
                for x in 0..16 {
                    let l = m[x / 8][y * 8 + x % 8] + 128.0 + lift;
                    let (u, v) = (m[2][y * 8 + x / 2], m[3][y * 8 + x / 2]);
                    let p = ((r + y) * W + c + x) * 3;
                    rgb[p] = (l + 1.402 * v) as u8;
                    rgb[p + 1] = (l - 0.344 * u - 0.714 * v) as u8;
                    rgb[p + 2] = (l + 1.772 * u) as u8;
                }
            }
        }
        let area = img.iter().flatten().count() as f64 / MCUS as f64;
        Some(Drawn { rgb, area })
    }
}

/// Where the JPEG's end mark begins in a part (0 also when it straddles from the part before)
fn end_of(prev: Option<u8>, d: &[u8; PART]) -> Option<usize> {
    if prev == Some(0xff) && d[0] == 0xd9 {
        return Some(0);
    }
    d.windows(2).position(|w| w == [0xff, 0xd9])
}

/// Blocks of a run whose start is not known: every start bit and part of the MCU is tried. The wrong
/// ones fall into step with the right one sooner or later, so the block borders most of them pass
/// through are the true ones; the blocks before that are not used
fn find(t: &Tables, b: &Bits, last: bool) -> Option<Vec<Block>> {
    // the first 750 bytes are enough to choose
    let limit = b.n.min(6_000);
    let mut votes: std::collections::HashMap<(usize, u8), u32> = Default::default();
    let mut c: Vec<Vec<Block>> = Vec::new();
    for p in 0..b.n.min(200) {
        for ph in 0..4 {
            let Some(q) = parse(t, b, p, ph, limit) else { continue };
            if q.len() < 8 {
                continue;
            }
            q.iter().for_each(|x| *votes.entry((x.2, x.0)).or_default() += 1);
            c.push(q);
        }
    }
    let score = |q: &Vec<Block>| q.iter().rev().take(8).map(|x| votes[&(x.2, x.0)]).sum::<u32>();
    let most = c.iter().map(score).max()? / 8;
    let q = c.iter().filter(|q| score(q) / 8 == most).max_by_key(|q| q.len())?;
    let s = q.iter().find(|x| votes[&(x.2, x.0)] * 3 >= most)?;
    let q = parse(t, b, s.2, s.0, b.n)?;
    // the file ends with a whole MCU
    (!last || q.last().is_some_and(|x| x.0 == 3)).then_some(q)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A drawn landscape, coded with the camera's tables
    static SCENE: &[u8] = include_bytes!("../testdata/geoscan_scene.jpg");

    fn parts(v: &[u8]) -> Vec<(u32, [u8; PART])> {
        v.chunks(PART)
            .enumerate()
            .map(|(k, c)| {
                let mut d = [0; PART];
                d[..c.len()].copy_from_slice(c);
                ((k * PART) as u32, d)
            })
            .collect()
    }

    fn diff(a: &Drawn, b: &Drawn) -> f64 {
        // where b is drawn
        let mut s = (0.0, 0.0);
        for (x, y) in a.rgb.chunks(3).zip(b.rgb.chunks(3)) {
            if y != [40, 40, 40] {
                s.0 += (0..3).map(|c| (x[c] as f64 - y[c] as f64).abs()).sum::<f64>() / 3.0;
                s.1 += 1.0;
            }
        }
        s.0 / s.1
    }

    #[test]
    fn whole_and_with_holes() {
        let mut p = Picture::default();
        let all = parts(SCENE);
        all.iter().for_each(|(o, d)| assert_eq!(p.push(*o, d, true), Pushed::New));
        assert_eq!((p.total(), p.jpeg().as_deref()), (Some(all.len()), Some(SCENE)));
        let whole = p.draw().unwrap();
        assert_eq!(whole.area, 1.0);
        // the sky is blue, the ground green
        assert!(whole.rgb[2] > whole.rgb[0] && whole.rgb[W * (H - 4) * 3 + 1] > whole.rgb[W * (H - 4) * 3 + 2]);

        // every 25th part lost: all falls into place
        let lose = |gone: &dyn Fn(usize) -> bool| {
            let mut h = Picture::default();
            all.iter().enumerate().filter(|(k, _)| !gone(*k)).for_each(|(_, (o, d))| assert_eq!(h.push(*o, d, true), Pushed::New));
            assert!(h.jpeg().is_none());
            h.draw().unwrap()
        };
        let holes = lose(&|k| k % 25 == 24);
        let e = diff(&whole, &holes);
        assert!(holes.area > 0.85 && e < 7.0, "{} {e}", holes.area);
        // six parts of plain sky in a row (108 blocks) as well: what follows may be a block aside
        let hole = lose(&|k| k % 25 == 24 || (100..106).contains(&k));
        let e = diff(&whole, &hole);
        assert!(hole.area > 0.85 && e < 16.0, "{} {e}", hole.area);

        // the beginning never came: the known header serves
        let mut h = Picture::default();
        all.iter().skip(60).for_each(|(o, d)| assert_eq!(h.push(*o, d, true), Pushed::New));
        let late = h.draw().unwrap();
        assert!(late.area > 0.5 && late.area < 1.0, "{}", late.area);
    }

    #[test]
    fn another_picture() {
        use Pushed::*;
        let mut p = Picture::default();
        let mut put = |o, fill, good| p.push(o, &[fill; PART], good);
        assert_eq!([put(540, 1, true), put(540, 1, true), put(594, 1, true)], [New, Known, New]);
        assert_eq!([put(540, 2, true), put(594, 2, true)], [Known, OtherPicture]);
        assert_eq!(put(541, 2, true), Known);
        // a repaired packet fills a hole, gives way to a good one and disturbs nothing
        assert_eq!([put(648, 3, false), put(648, 4, false), put(648, 1, true), put(648, 3, false)], [New, Known, New, Known]);
        assert_eq!((p.parts(), p.parts[&648]), (3, [1; PART]));
        assert!(Picture::default().draw().is_none());
    }
}
