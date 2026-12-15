use crate::html::Html;
pub const WIDTH: f64 = 1000.0;
pub const LEFT: f64 = 130.0;
#[must_use]
pub fn num(x: f64) -> String {
    if x.is_finite() { format!("{x:.1}") } else { "0.0".into() }
}
#[derive(Debug, Clone, Copy)]
pub struct Scale {
    lo: u64,
    hi: u64,
}
impl Scale {
    #[must_use]
    pub fn new(lo: u64, hi: u64) -> Scale {
        let lo = lo.min(u64::MAX - 1);
        Scale { lo, hi: hi.max(lo + 1) }
    }
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn x(&self, v: u64) -> f64 {
        let v = v.clamp(self.lo, self.hi);
        LEFT + (v - self.lo) as f64 / (self.hi - self.lo) as f64 * (WIDTH - LEFT - 10.0)
    }
    #[must_use]
    pub fn span(&self) -> (u64, u64) {
        (self.lo, self.hi)
    }
}
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn duration(ns: u64) -> String {
    let f = ns as f64;
    if ns >= 1_000_000_000 {
        format!("{:.2} s", f / 1e9)
    } else if ns >= 1_000_000 {
        format!("{:.1} ms", f / 1e6)
    } else if ns >= 1_000 {
        format!("{:.0} µs", f / 1e3)
    } else {
        format!("{ns} ns")
    }
}
pub fn figure(h: &mut Html, height: f64, name: &str, inner: impl FnOnce(&mut Html)) {
    let vb = format!("0 0 {} {}", num(WIDTH), num(height));
    h.el(
        "svg",
        &[
            ("xmlns", "http://www.w3.org/2000/svg"),
            ("viewBox", &vb),
            ("role", "img"),
            ("aria-label", name),
            ("class", "chart"),
        ],
        inner,
    );
}
pub fn rect(h: &mut Html, x: f64, y: f64, w: f64, ht: f64, class: &str, tip: Option<&[u8]>) {
    let (x, y, w, ht) = (num(x), num(y), num(w.max(0.8)), num(ht));
    let attrs = [("x", x.as_str()), ("y", &y), ("width", &w), ("height", &ht), ("class", class)];
    match tip {
        Some(t) => h.el("rect", &attrs, |h| h.leaf_bytes("title", &[], t)),
        None => h.void("rect", &attrs),
    }
}
pub fn line(
    h: &mut Html,
    (x1, y1): (f64, f64),
    (x2, y2): (f64, f64),
    class: &str,
    tip: Option<&[u8]>,
) {
    let (a, b, c, d) = (num(x1), num(y1), num(x2), num(y2));
    let attrs = [("x1", a.as_str()), ("y1", &b), ("x2", &c), ("y2", &d), ("class", class)];
    match tip {
        Some(t) => h.el("line", &attrs, |h| h.leaf_bytes("title", &[], t)),
        None => h.void("line", &attrs),
    }
}
pub fn text(h: &mut Html, x: f64, y: f64, class: &str, s: &str) {
    h.leaf("text", &[("x", &num(x)), ("y", &num(y)), ("class", class)], s);
}
pub fn axis(h: &mut Html, s: &Scale, y: f64, origin: u64, unit: fn(u64) -> String) {
    let (lo, hi) = s.span();
    line(h, (LEFT, y), (WIDTH - 10.0, y), "axis", None);
    for k in 0..=4u64 {
        let v = lo + u64::try_from(u128::from(hi - lo) * u128::from(k) / 4).unwrap_or(hi - lo);
        let x = s.x(v);
        line(h, (x, y), (x, y + 4.0), "axis", None);
        text(h, x, y + 15.0, "tick", &unit(v.saturating_sub(origin)));
    }
}
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn sin_cos_turn(num: u64, den: u64) -> (f64, f64) {
    let den = den.max(1);
    let t = u128::from(num % den) * 4;
    let q = t / u128::from(den);
    let r = (t % u128::from(den)) as f64 / den as f64;
    let phi = r * std::f64::consts::FRAC_PI_2;
    let (mut s, mut c) = (0.0, 0.0);
    let mut term = 1.0;
    for k in 1..=26u32 {
        let k = f64::from(k);
        match (k as u32 - 1) % 4 {
            0 => c += term,
            1 => s += term,
            2 => c -= term,
            _ => s -= term,
        }
        term = term * phi / k;
    }
    match q {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}
#[must_use]
pub fn decade(x: u64) -> u32 {
    x.max(1).ilog10()
}
#[must_use]
pub fn decade_up(x: u64) -> u32 {
    let d = decade(x);
    if 10u64.pow(d) == x.max(1) { d } else { d + 1 }
}
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn log10(x: u64) -> f64 {
    let x = x.max(1);
    let d = decade(x);
    let m = x as f64 / pow10(d);
    let (m, d) = if m >= 10.0 { (m / 10.0, d + 1) } else { (m, d) };
    let y = m.sqrt().sqrt().sqrt();
    let z = (y - 1.0) / (y + 1.0);
    let z2 = z * z;
    let mut sum = 0.0;
    let mut p = z;
    for k in 0..12u32 {
        sum += p / f64::from(2 * k + 1);
        p *= z2;
    }
    f64::from(d) + 16.0 * sum / std::f64::consts::LN_10
}
fn pow10(d: u32) -> f64 {
    (0..d).fold(1.0, |p, _| p * 10.0)
}
