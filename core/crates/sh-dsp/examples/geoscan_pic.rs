//! Draw a Geoscan picture from its parts: lines of "offset hex" -> PPM.
//! cargo run --release --example geoscan_pic -- parts.txt out.ppm
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut p = sh_dsp::geoscan_pic::Picture::default();
    for l in std::fs::read_to_string(&a[1]).unwrap().lines() {
        let (o, h) = l.split_once(' ').unwrap();
        let mut d = [0u8; 54];
        d.iter_mut().enumerate().for_each(|(k, d)| *d = u8::from_str_radix(&h[2 * k..2 * k + 2], 16).unwrap());
        p.push(o.parse().unwrap(), &d, true);
    }
    let t = std::time::Instant::now();
    let d = p.draw().unwrap();
    println!("{} of {:?} parts, {:.0} % drawn, {:.0} ms", p.parts(), p.total(), d.area * 100.0, t.elapsed().as_secs_f64() * 1e3);
    let mut v = format!("P6\n{} {}\n255\n", sh_dsp::geoscan_pic::W, sh_dsp::geoscan_pic::H).into_bytes();
    v.extend(&d.rgb);
    std::fs::write(&a[2], v).unwrap();
}
