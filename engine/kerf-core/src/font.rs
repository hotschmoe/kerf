use crate::geom::V2;
use crate::math;
use crate::style::Style;
use alloc::vec::Vec;
use core::f64::consts::PI;

#[derive(Clone, Copy, Debug)]
pub struct Glyph {
    pub adv: f64,
    strokes: &'static [&'static [[i8; 2]]],
}

include!(concat!(env!("OUT_DIR"), "/font_data.rs"));

#[derive(Clone, Copy, Debug)]
pub struct Font {
    pub cap: f64,
    ascii: &'static [Glyph; 95],
    pub width_factor: f64,
    pub mono_ratio: Option<f64>,
}

#[allow(dead_code)]
static EMBEDDED: Font = Font { cap: CAP, ascii: &ASCII, width_factor: 1.0, mono_ratio: None };

#[allow(dead_code)]
pub fn embedded() -> &'static Font {
    &EMBEDDED
}

pub fn for_style(st: &Style) -> Font {
    Font { cap: CAP, ascii: &ASCII, width_factor: st.text_width_factor, mono_ratio: st.mono_width_ratio }
}

impl Font {
    fn ascii_at(&self, c: u8) -> &Glyph {
        &self.ascii[(c - 32) as usize]
    }

    pub fn glyph(&self, cp: u32) -> &Glyph {
        match cp {
            32..=126 => &self.ascii[(cp - 32) as usize],
            0x2014 => &EMDASH,
            0x2013 => &ENDASH,
            0xB0 => &DEGREE,
            0xD7 => &TIMES,
            0xB1 => &PLUSMINUS,
            0x201C | 0x201D => self.ascii_at(b'"'),
            0x2018 | 0x2019 => self.ascii_at(b'\''),
            0xA0 => &self.ascii[0],
            _ => self.ascii_at(b'?'),
        }
    }

    pub fn width(&self, text: impl AsRef<[u8]>, h: f64) -> f64 {
        self.width_units(text) * h / self.cap
    }

    pub fn width_units(&self, text: impl AsRef<[u8]>) -> f64 {
        if let Some(mr) = self.mono_ratio {
            let count = utf8_iter(text.as_ref()).count() as f64;
            return count * (mr * self.cap) * self.width_factor;
        }
        let mut w = 0.0;
        for cp in utf8_iter(text.as_ref()) {
            w += self.glyph(cp).adv;
        }
        if self.width_factor == 1.0 { w } else { w * self.width_factor }
    }

    pub fn strokes_of(&self, out: &mut Vec<Vec<V2>>, text: impl AsRef<[u8]>, h: f64) {
        let k = h / self.cap;
        let wf = self.width_factor;
        let mono_adv = self.mono_ratio.map(|mr| mr * self.cap * wf);
        let mut x = 0.0;
        for cp in utf8_iter(text.as_ref()) {
            let g = self.glyph(cp);
            let adv = mono_adv.unwrap_or(if wf == 1.0 { g.adv } else { g.adv * wf });
            let sx = if mono_adv.is_some() { if g.adv > 0.0 && g.adv > adv { adv / g.adv } else { 1.0 } } else { wf };
            let ox = if mono_adv.is_some() { ((adv - g.adv * sx) * 0.5).max(0.0) } else { 0.0 };
            if cp == 0xB0 {
                out.push(
                    (0..9)
                        .map(|i| {
                            let ang = f64::from(i) * PI / 4.0;
                            let p = V2::init(5.0 + 3.2 * math::cos(ang), 17.5 + 3.2 * math::sin(ang));
                            V2::init((x + ox + p.x * sx) * k, p.y * k)
                        })
                        .collect(),
                );
            }
            for s in g.strokes {
                out.push(
                    s.iter().map(|&[px, py]| V2::init((x + ox + f64::from(px) * sx) * k, f64::from(py) * k)).collect(),
                );
            }
            x += adv;
        }
    }
}

pub struct Utf8Iter<'a> {
    s: &'a [u8],
    i: usize,
}

impl Iterator for Utf8Iter<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        let c = *self.s.get(self.i)?;
        let n = match c {
            0x00..=0x7F => 1,
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => {
                self.i += 1;
                return Some('?' as u32);
            }
        };
        if self.i + n > self.s.len() {
            self.i = self.s.len();
            return Some('?' as u32);
        }
        if let Some(cp) = decode(&self.s[self.i..self.i + n]) {
            self.i += n;
            Some(cp)
        } else {
            self.i += 1;
            Some('?' as u32)
        }
    }
}

fn decode(b: &[u8]) -> Option<u32> {
    let cont = |x: u8| (x & 0xC0 == 0x80).then_some(u32::from(x & 0x3F));
    match *b {
        [a] => Some(u32::from(a)),
        [a, b1] => {
            let cp = u32::from(a & 0x1F) << 6 | cont(b1)?;
            (cp >= 0x80).then_some(cp)
        }
        [a, b1, b2] => {
            let cp = u32::from(a & 0x0F) << 12 | cont(b1)? << 6 | cont(b2)?;
            (cp >= 0x800 && !(0xD800..=0xDFFF).contains(&cp)).then_some(cp)
        }
        [a, b1, b2, b3] => {
            let cp = u32::from(a & 0x07) << 18 | cont(b1)? << 12 | cont(b2)? << 6 | cont(b3)?;
            (0x10000..=0x10FFFF).contains(&cp).then_some(cp)
        }
        _ => None,
    }
}

pub fn utf8_iter(s: &[u8]) -> Utf8Iter<'_> {
    Utf8Iter { s, i: 0 }
}
