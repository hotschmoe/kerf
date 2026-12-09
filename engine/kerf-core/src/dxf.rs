use crate::annot::text::text_poly;
use crate::drawing::{Align, Drawing, FillItem, HatchItem, Item, NoteMeta, PathItem, TextItem, VAlign};
use crate::font::Font;
use crate::geom::{self, Pt, V2};
use crate::json;
use crate::math;
use crate::pen::{LayerKey, Pen};
use crate::style::Style;
use alloc::string::String;
use alloc::vec::Vec;
use core::f64::consts::PI;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DxfTarget {
    Standard,
    Archicad,
}

const MODEL_SPACE_HANDLE: &str = "1F";
const PAPER_SPACE_HANDLE: &str = "1B";

struct Writer {
    out: Vec<u8>,
    next_handle: u32,
}

fn push_int(out: &mut Vec<u8>, v: i64) {
    let mut tmp = [0u8; 20];
    let mut i = tmp.len();
    let mut n = v.unsigned_abs();
    loop {
        i -= 1;
        tmp[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if v < 0 {
        out.push(b'-');
    }
    out.extend_from_slice(&tmp[i..]);
}

impl Writer {
    fn new() -> Writer {
        Writer { out: Vec::new(), next_handle: 0x100 }
    }

    fn code(&mut self, c: u32) {
        push_int(&mut self.out, i64::from(c));
        self.out.push(b'\n');
    }

    fn lit(&mut self, pairs: &[(u32, &str)]) {
        for &(c, v) in pairs {
            self.s(c, v);
        }
    }

    fn s(&mut self, c: u32, v: &str) {
        self.code(c);
        self.out.extend_from_slice(v.as_bytes());
        self.out.push(b'\n');
    }

    fn i(&mut self, c: u32, v: i64) {
        self.code(c);
        push_int(&mut self.out, v);
        self.out.push(b'\n');
    }

    fn f(&mut self, c: u32, v: f64) {
        self.code(c);
        let mut b = [0u8; 40];
        self.out.extend_from_slice(fmt_f(&mut b, v).as_bytes());
        self.out.push(b'\n');
    }

    fn hex(&mut self, c: u32, v: u32) {
        self.code(c);
        let mut tmp = [0u8; 8];
        let mut i = tmp.len();
        let mut n = v;
        loop {
            i -= 1;
            tmp[i] = b"0123456789ABCDEF"[(n & 15) as usize];
            n >>= 4;
            if n == 0 {
                break;
            }
        }
        self.out.extend_from_slice(&tmp[i..]);
        self.out.push(b'\n');
    }

    fn handle(&mut self) {
        let h = self.next_handle;
        self.next_handle += 1;
        self.hex(5, h);
    }
}

pub fn fmt_f(buf: &mut [u8; 40], x: f64) -> &str {
    json::fmt_fixed(buf, x, 6)
}

const STD_LINEWEIGHTS: [i32; 24] =
    [0, 5, 9, 13, 15, 18, 20, 25, 30, 35, 40, 50, 53, 60, 70, 80, 90, 100, 106, 120, 140, 158, 200, 211];

pub fn lineweight_for(mm: f64) -> i32 {
    let target = mm * 100.0;
    let mut best = 0;
    let mut bd = 1e9;
    for w in STD_LINEWEIGHTS {
        let d = (f64::from(w) - target).abs();
        if d < bd {
            bd = d;
            best = w;
        }
    }
    best
}

fn linetype_name(pen: &str) -> String {
    if pen == "hidden" {
        return String::from("DASHED");
    }
    let mut out = String::from("KERF_");
    out.extend(pen.chars().map(|c| c.to_ascii_uppercase()));
    out
}

fn pen_lt(st: &Style, pen: Pen) -> Option<String> {
    let p = st.pen(pen)?;
    p.dash_mm.as_ref()?;
    Some(linetype_name(pen.name()))
}

fn entity_header(w: &mut Writer, etype: &str, layer: &str, lw: i32, lt: Option<&str>) {
    w.s(0, etype);
    w.handle();
    w.s(330, MODEL_SPACE_HANDLE);
    w.lit(&[(100, "AcDbEntity")]);
    w.s(8, layer);
    if let Some(l) = lt {
        w.s(6, l);
    }
    w.i(370, i64::from(lw));
}

fn lwpoly(w: &mut Writer, layer: &str, lw: i32, lt: Option<&str>, closed: bool, pts: &[Pt]) {
    if pts.len() < 2 {
        return;
    }
    entity_header(w, "LWPOLYLINE", layer, lw, lt);
    w.lit(&[(100, "AcDbPolyline")]);
    w.i(90, pts.len() as i64);
    w.i(70, i64::from(closed));
    w.lit(&[(43, "0")]);
    for p in pts {
        w.f(10, p.x);
        w.f(20, p.y);
        if p.b != 0.0 {
            w.f(42, p.b);
        }
    }
}

fn flatten_hatch_loop(l: &[Pt]) -> Option<Vec<Pt>> {
    let mut raw: Vec<Pt> = Vec::new();
    if l.len() == 2 && (l[0].b.abs() - 1.0).abs() < 1e-3 && (l[1].b.abs() - 1.0).abs() < 1e-3 {
        let cx = 0.5 * (l[0].x + l[1].x);
        let cy = 0.5 * (l[0].y + l[1].y);
        let r = l[0].v().dist(l[1].v()) * 0.5;
        if r <= 1e-6 {
            return None;
        }
        let sgn = if l[0].b >= 0.0 { 1.0 } else { -1.0 };
        let a0 = math::atan2(l[0].y - cy, l[0].x - cx);
        for i in 0..16 {
            let ang = a0 + sgn * (f64::from(i) * 2.0 * PI / 16.0);
            raw.push(Pt::new(cx + r * math::cos(ang), cy + r * math::sin(ang)));
        }
    } else if l.iter().any(|p| p.b != 0.0) {
        let n = l.len();
        for i in 0..n {
            let a = l[i];
            let b = l[(i + 1) % n];
            raw.push(Pt::new(a.x, a.y));
            if a.b != 0.0 {
                let sweep = 4.0 * math::atan(a.b);
                let steps = (math::ceil(sweep.abs() / (PI / 8.0)) as usize).max(2);
                let d = a.v().dist(b.v());
                if d > 1e-9 {
                    let mid = a.v().mid(b.v());
                    let dir = b.v().sub(a.v()).scale(1.0 / d);
                    let perp = V2::init(-dir.y, dir.x);
                    let h = d * (1.0 - a.b * a.b) / (4.0 * a.b);
                    let c = mid.add(perp.scale(h));
                    let r = a.v().dist(c);
                    let a0 = math::atan2(a.y - c.y, a.x - c.x);
                    for s in 1..steps {
                        let ang = a0 + sweep * (s as f64 / steps as f64);
                        raw.push(Pt::new(c.x + r * math::cos(ang), c.y + r * math::sin(ang)));
                    }
                }
            }
        }
    } else {
        raw.extend(l.iter().map(|p| Pt::new(p.x, p.y)));
    }
    let mut clean: Vec<Pt> = Vec::with_capacity(raw.len());
    for p in raw {
        if clean.last().is_none_or(|q| q.v().dist(p.v()) > 1e-6) {
            clean.push(p);
        }
    }
    while clean.len() > 1 && clean.first().is_some_and(|a| clean.last().is_some_and(|b| a.v().dist(b.v()) <= 1e-6)) {
        clean.pop();
    }
    if clean.len() < 3 {
        return None;
    }
    let vs: Vec<V2> = clean.iter().map(|p| p.v()).collect();
    if geom::signed_area_v(&vs).abs() <= 1e-8 {
        return None;
    }
    Some(clean)
}

fn hatch_boundary(w: &mut Writer, loops: &[Vec<Pt>]) {
    w.i(91, loops.len() as i64);
    for (k, l) in loops.iter().enumerate() {
        w.i(92, if k == 0 { 3 } else { 2 });
        let has_b = l.iter().any(|p| p.b != 0.0);
        w.i(72, i64::from(has_b));
        w.lit(&[(73, "1")]);
        w.i(93, l.len() as i64);
        for p in l {
            w.f(10, p.x);
            w.f(20, p.y);
            if has_b {
                w.f(42, p.b);
            }
        }
        w.lit(&[(97, "0")]);
    }
}

fn hatch_boundary_simple(w: &mut Writer, l: &[Pt]) {
    w.lit(&[(91, "1"), (92, "3"), (72, "0"), (73, "1")]);
    w.i(93, l.len() as i64);
    for p in l {
        w.f(10, p.x);
        w.f(20, p.y);
    }
    w.lit(&[(97, "0")]);
}

fn hatch_header(w: &mut Writer, layer: &str, lw: i32, name: &str, solid: bool) {
    entity_header(w, "HATCH", layer, lw, None);
    w.lit(&[(100, "AcDbHatch"), (10, "0"), (20, "0"), (30, "0"), (210, "0"), (220, "0"), (230, "1")]);
    w.s(2, name);
    w.i(70, i64::from(solid));
    w.lit(&[(71, "0")]);
}

struct Entities {
    bytes: Vec<u8>,
    next_handle: u32,
    ext: geom::Box,
}

fn entities(d: &Drawing<'_>, font: &Font, target: DxfTarget) -> Entities {
    let mut w = Writer::new();
    let mut ext = geom::Box::default();
    let mut emitted_notes: Vec<&str> = Vec::new();
    for item in &d.items {
        match item {
            Item::Path(p) => path_entity(&mut w, d.style, p, &mut ext),
            Item::Fill(f) => fill_entity(&mut w, d.style, f, target, &mut ext),
            Item::Hatch(h) => hatch_entity(&mut w, d, h, target, &mut ext),
            Item::Text(t) => match target {
                DxfTarget::Standard => text_entity(&mut w, d.style, font, t, &mut ext),
                DxfTarget::Archicad => {
                    if let Some(nm) = d.notes_meta.iter().find(|nm| nm.id == t.src) {
                        if !emitted_notes.contains(&nm.id.as_str()) {
                            emitted_notes.push(nm.id.as_str());
                            mtext_note_entity(&mut w, d.style, nm, &mut ext);
                        }
                    } else {
                        mtext_single_entity(&mut w, d.style, font, t, &mut ext);
                    }
                }
            },
            Item::Region(_) => {}
        }
    }
    if ext.is_empty() {
        ext = geom::Box { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };
    }
    Entities { bytes: w.out, next_handle: w.next_handle, ext }
}

fn path_entity(w: &mut Writer, st: &Style, p: &PathItem, ext: &mut geom::Box) {
    let lw = lineweight_for(st.pen_width_mm(p.pen));
    lwpoly(w, &p.layer, lw, pen_lt(st, p.pen).as_deref(), p.closed, &p.pts);
    ext.add_box(geom::points_box(&p.pts));
}

fn fill_entity(w: &mut Writer, st: &Style, f: &FillItem, target: DxfTarget, ext: &mut geom::Box) {
    if target == DxfTarget::Archicad {
        let Some(outer) = f.loops.first().and_then(|l| flatten_hatch_loop(l)) else {
            return;
        };
        hatch_header(w, &f.layer, lineweight_for(st.pen_width_mm(Pen::Cut)), "SOLID", true);
        hatch_boundary_simple(w, &outer);
        w.lit(&[(75, "0"), (76, "1"), (98, "0")]);
        ext.add_box(geom::points_box(&outer));
        return;
    }
    hatch_header(w, &f.layer, lineweight_for(st.pen_width_mm(Pen::Cut)), "SOLID", true);
    hatch_boundary(w, &f.loops);
    w.lit(&[(75, "0"), (76, "1"), (98, "0")]);
    for l in &f.loops {
        ext.add_box(geom::points_box(l));
    }
}

fn hatch_entity(w: &mut Writer, d: &Drawing<'_>, h: &HatchItem, target: DxfTarget, ext: &mut geom::Box) {
    if h.loops.is_empty() {
        return;
    }
    let st = d.style;
    let simple = if target == DxfTarget::Archicad {
        let Some(outer) = h.loops.first().and_then(|l| flatten_hatch_loop(l)) else {
            return;
        };
        Some(outer)
    } else {
        None
    };
    hatch_header(w, &h.layer, lineweight_for(st.pen_width_mm(h.pen)), &h.pattern, false);
    if let Some(ref outer) = simple {
        hatch_boundary_simple(w, outer);
    } else {
        hatch_boundary(w, &h.loops);
    }
    w.lit(&[(75, "0"), (76, "1")]);
    w.f(52, h.angle);
    w.lit(&[(41, "1"), (77, "0")]);
    let k = d.scale * h.scale;
    if let Some(p) = st.pattern(&h.pattern) {
        w.i(78, p.families.len() as i64);
        for fam in &p.families {
            w.f(53, fam.angle);
            w.f(43, fam.x0 * k);
            w.f(44, fam.y0 * k);
            w.f(45, fam.dx * k);
            w.f(46, fam.dy * k);
            w.i(79, fam.dashes.len() as i64);
            for dash in &fam.dashes {
                w.f(49, dash * k);
            }
        }
    } else {
        w.i(78, 0);
    }
    w.lit(&[(98, "0")]);
    if let Some(ref outer) = simple {
        ext.add_box(geom::points_box(outer));
    } else {
        for l in &h.loops {
            ext.add_box(geom::points_box(l));
        }
    }
}

fn mtext_payload(w: &mut Writer, text: &str) {
    let encoded = text.replace('°', "%%d");
    let mut rest = encoded.as_str();
    while rest.len() > 250 {
        let mut split = 250;
        while split > 0 && !rest.is_char_boundary(split) {
            split -= 1;
        }
        w.s(3, &rest[..split]);
        rest = &rest[split..];
    }
    w.s(1, rest);
}

#[allow(clippy::too_many_arguments)]
fn emit_mtext(
    w: &mut Writer,
    st: &Style,
    layer: &str,
    pen: Pen,
    ax: f64,
    ay: f64,
    h: f64,
    box_w: f64,
    attach: i64,
    rot: f64,
    text: &str,
) {
    entity_header(w, "MTEXT", layer, lineweight_for(st.pen_width_mm(pen)), None);
    w.lit(&[(100, "AcDbMText")]);
    w.f(10, ax);
    w.f(20, ay);
    w.lit(&[(30, "0")]);
    w.f(40, h);
    // Slight headroom on reference rectangle width prevents secondary wrapping in DXF viewers
    // while keeping explicit \P line breaks authoritative.
    w.f(41, if box_w > 0.0 { box_w * 1.25 } else { 0.0 });
    w.i(71, attach);
    w.lit(&[(72, "5")]);
    mtext_payload(w, text);
    w.s(7, &st.dxf_style);
    if rot != 0.0 {
        w.f(50, rot);
    }
    w.lit(&[(73, "1")]);
    // DXF MTEXT group 44 multiplies the standard 5/3 (1.6667x) baseline pitch.
    w.f(44, st.line_spacing * 0.6);
}

fn mtext_note_entity(w: &mut Writer, st: &Style, nm: &NoteMeta, ext: &mut geom::Box) {
    if nm.lines.is_empty() {
        return;
    }
    let attach = match nm.anchor_type.as_str() {
        "LeftTop" => 1,
        "RightTop" => 3,
        "MiddleMiddle" => 5,
        "MiddleBottom" => 8,
        _ => 1,
    };
    let joined = nm.lines.join("\\P");
    emit_mtext(w, st, &nm.layer, nm.pen, nm.anchor_xy_in[0], nm.anchor_xy_in[1], nm.h, nm.box_w, attach, 0.0, &joined);
    ext.add_point(nm.bbox_in[0], nm.bbox_in[1]);
    ext.add_point(nm.bbox_in[2], nm.bbox_in[3]);
}

fn mtext_single_entity(w: &mut Writer, st: &Style, font: &Font, t: &TextItem, ext: &mut geom::Box) {
    if t.s.is_empty() {
        return;
    }
    let ang = t.rot * (PI / 180.0);
    let up = V2::init(-math::sin(ang), math::cos(ang));
    let (attach, ax, ay) = match (t.align, t.valign) {
        (Align::Center, VAlign::Baseline) => (8, t.x, t.y),
        (Align::Center, VAlign::Middle) => (5, t.x, t.y),
        (Align::Left, VAlign::Baseline) => (1, t.x + up.x * t.h, t.y + up.y * t.h),
        (Align::Right, VAlign::Baseline) => (3, t.x + up.x * t.h, t.y + up.y * t.h),
        (Align::Left, VAlign::Middle) => (1, t.x + up.x * 0.5 * t.h, t.y + up.y * 0.5 * t.h),
        (Align::Right, VAlign::Middle) => (3, t.x + up.x * 0.5 * t.h, t.y + up.y * 0.5 * t.h),
    };
    let bw = font.width(&t.s, t.h);
    emit_mtext(w, st, &t.layer, t.pen, ax, ay, t.h, bw, attach, t.rot, &t.s);
    for p in text_poly(font, t, 0.0) {
        ext.add_point(p.x, p.y);
    }
}

fn text_entity(w: &mut Writer, st: &Style, font: &Font, t: &TextItem, ext: &mut geom::Box) {
    if t.s.is_empty() {
        return;
    }
    entity_header(w, "TEXT", &t.layer, lineweight_for(st.pen_width_mm(t.pen)), None);
    w.lit(&[(100, "AcDbText")]);
    w.f(10, t.x);
    w.f(20, t.y);
    w.lit(&[(30, "0")]);
    w.f(40, t.h);
    w.s(1, &t.s.replace('°', "%%d"));
    if t.rot != 0.0 {
        w.f(50, t.rot);
    }
    w.s(7, &st.dxf_style);
    let ha = match t.align {
        Align::Left => 0,
        Align::Center => 1,
        Align::Right => 2,
    };
    let va = match t.valign {
        VAlign::Baseline => 0,
        VAlign::Middle => 2,
    };
    if ha != 0 || va != 0 {
        w.i(72, ha);
        w.f(11, t.x);
        w.f(21, t.y);
        w.lit(&[(31, "0")]);
    }
    w.lit(&[(100, "AcDbText")]);
    if va != 0 {
        w.i(73, va);
    }
    for p in text_poly(font, t, 0.0) {
        ext.add_point(p.x, p.y);
    }
}

fn header(o: &mut Writer, ext: &geom::Box, handle_seed: u32) {
    o.lit(&[(0, "SECTION"), (2, "HEADER"), (9, "$ACADVER"), (1, "AC1015"), (9, "$HANDSEED")]);
    o.hex(5, handle_seed);
    o.lit(&[(9, "$INSUNITS"), (70, "1"), (9, "$MEASUREMENT"), (70, "0"), (9, "$LTSCALE"), (40, "1"), (9, "$EXTMIN")]);
    o.f(10, ext.x0);
    o.f(20, ext.y0);
    o.lit(&[(30, "0"), (9, "$EXTMAX")]);
    o.f(10, ext.x1);
    o.f(20, ext.y1);
    o.lit(&[(30, "0"), (0, "ENDSEC"), (0, "SECTION"), (2, "CLASSES"), (0, "ENDSEC")]);
}

fn table_vport(o: &mut Writer, ext: &geom::Box) {
    o.lit(&[
        (0, "TABLE"),
        (2, "VPORT"),
        (5, "8"),
        (330, "0"),
        (100, "AcDbSymbolTable"),
        (70, "1"),
        (0, "VPORT"),
        (5, "30"),
        (330, "8"),
        (100, "AcDbSymbolTableRecord"),
        (100, "AcDbViewportTableRecord"),
        (2, "*ACTIVE"),
        (70, "0"),
        (10, "0"),
        (20, "0"),
        (11, "1"),
        (21, "1"),
    ]);
    let cx = (ext.x0 + ext.x1) / 2.0;
    let cy = (ext.y0 + ext.y1) / 2.0;
    o.f(12, cx);
    o.f(22, cy);
    o.lit(&[
        (13, "0"),
        (23, "0"),
        (14, "10"),
        (24, "10"),
        (15, "10"),
        (25, "10"),
        (16, "0"),
        (26, "0"),
        (36, "1"),
        (17, "0"),
        (27, "0"),
        (37, "0"),
    ]);
    o.f(40, (ext.y1 - ext.y0).max(1.0) * 1.1);
    o.f(41, ((ext.x1 - ext.x0) / (ext.y1 - ext.y0).max(1.0)).max(0.1));
    o.lit(&[
        (42, "50"),
        (43, "0"),
        (44, "0"),
        (50, "0"),
        (51, "0"),
        (71, "0"),
        (72, "100"),
        (73, "1"),
        (74, "3"),
        (75, "0"),
        (76, "0"),
        (77, "0"),
        (78, "0"),
        (0, "ENDTAB"),
    ]);
}

fn table_ltype(o: &mut Writer, d: &Drawing<'_>) {
    let st = d.style;
    let mut lts: Vec<(String, &[f64])> = Vec::new();
    for p in &st.pens {
        let Some(dm) = p.dash_mm.as_deref() else { continue };
        let used = d.items.iter().any(|it| matches!(it, Item::Path(x) if x.pen.name() == p.name));
        if used || p.name == "hidden" {
            lts.push((linetype_name(&p.name), dm));
        }
    }
    o.lit(&[(0, "TABLE"), (2, "LTYPE"), (5, "5"), (330, "0"), (100, "AcDbSymbolTable")]);
    o.i(70, 3 + lts.len() as i64);
    o.lit(&[
        (0, "LTYPE"),
        (5, "14"),
        (330, "5"),
        (100, "AcDbSymbolTableRecord"),
        (100, "AcDbLinetypeTableRecord"),
        (2, "BYBLOCK"),
        (70, "0"),
        (3, ""),
        (72, "65"),
        (73, "0"),
        (40, "0"),
        (0, "LTYPE"),
        (5, "15"),
        (330, "5"),
        (100, "AcDbSymbolTableRecord"),
        (100, "AcDbLinetypeTableRecord"),
        (2, "BYLAYER"),
        (70, "0"),
        (3, ""),
        (72, "65"),
        (73, "0"),
        (40, "0"),
        (0, "LTYPE"),
        (5, "16"),
        (330, "5"),
        (100, "AcDbSymbolTableRecord"),
        (100, "AcDbLinetypeTableRecord"),
        (2, "CONTINUOUS"),
        (70, "0"),
        (3, "Solid line"),
        (72, "65"),
        (73, "0"),
        (40, "0"),
    ]);
    for (idx, (name, dm)) in lts.iter().enumerate() {
        o.lit(&[(0, "LTYPE")]);
        o.hex(5, 0x40 + idx as u32);
        o.lit(&[(330, "5"), (100, "AcDbSymbolTableRecord"), (100, "AcDbLinetypeTableRecord")]);
        o.s(2, name);
        o.lit(&[(70, "0")]);
        o.s(3, name);
        o.lit(&[(72, "65")]);
        o.i(73, dm.len() as i64);
        let total: f64 = dm.iter().map(|x| x / 25.4 * d.scale).sum();
        o.f(40, total);
        for (k, x) in dm.iter().enumerate() {
            let len = x / 25.4 * d.scale;
            o.f(49, if k % 2 == 0 { len } else { -len });
            o.lit(&[(74, "0")]);
        }
    }
    o.lit(&[(0, "ENDTAB")]);
}

fn table_layer(o: &mut Writer, d: &Drawing<'_>) {
    o.lit(&[(0, "TABLE"), (2, "LAYER"), (5, "2"), (330, "0"), (100, "AcDbSymbolTable")]);
    o.i(70, 1 + d.layers.len() as i64);
    o.lit(&[
        (0, "LAYER"),
        (5, "10"),
        (330, "2"),
        (100, "AcDbSymbolTableRecord"),
        (100, "AcDbLayerTableRecord"),
        (2, "0"),
        (70, "0"),
        (62, "7"),
        (6, "CONTINUOUS"),
        (370, "-3"),
    ]);
    for (idx, l) in d.layers.iter().enumerate() {
        o.lit(&[(0, "LAYER")]);
        o.hex(5, 0x50 + idx as u32);
        o.lit(&[(330, "2"), (100, "AcDbSymbolTableRecord"), (100, "AcDbLayerTableRecord")]);
        o.s(2, &l.name);
        o.lit(&[(70, "0"), (62, "7")]);
        o.s(6, if l.linetype == "DASHED" { "DASHED" } else { "CONTINUOUS" });
        o.i(370, i64::from(lineweight_for(l.lineweight_mm)));
    }
    o.lit(&[(0, "ENDTAB")]);
}

fn table_style(o: &mut Writer, st: &Style) {
    o.lit(&[
        (0, "TABLE"),
        (2, "STYLE"),
        (5, "3"),
        (330, "0"),
        (100, "AcDbSymbolTable"),
        (70, "2"),
        (0, "STYLE"),
        (5, "11"),
        (330, "3"),
        (100, "AcDbSymbolTableRecord"),
        (100, "AcDbTextStyleTableRecord"),
        (2, "STANDARD"),
        (70, "0"),
        (40, "0"),
        (41, "1"),
        (50, "0"),
        (71, "0"),
        (42, "0.2"),
        (3, "txt"),
        (4, ""),
        (0, "STYLE"),
        (5, "12"),
        (330, "3"),
        (100, "AcDbSymbolTableRecord"),
        (100, "AcDbTextStyleTableRecord"),
    ]);
    o.s(2, &st.dxf_style);
    o.lit(&[(70, "0"), (40, "0")]);
    o.f(41, st.text_width_factor);
    o.lit(&[(50, "0"), (71, "0"), (42, "0.2")]);
    o.s(3, &st.dxf_font);
    o.lit(&[(4, ""), (0, "ENDTAB")]);
}

fn tables_view_ucs(o: &mut Writer) {
    o.lit(&[
        (0, "TABLE"),
        (2, "VIEW"),
        (5, "6"),
        (330, "0"),
        (100, "AcDbSymbolTable"),
        (70, "0"),
        (0, "ENDTAB"),
        (0, "TABLE"),
        (2, "UCS"),
        (5, "7"),
        (330, "0"),
        (100, "AcDbSymbolTable"),
        (70, "0"),
        (0, "ENDTAB"),
    ]);
}

fn table_appid(o: &mut Writer) {
    o.lit(&[
        (0, "TABLE"),
        (2, "APPID"),
        (5, "9"),
        (330, "0"),
        (100, "AcDbSymbolTable"),
        (70, "1"),
        (0, "APPID"),
        (5, "13"),
        (330, "9"),
        (100, "AcDbSymbolTableRecord"),
        (100, "AcDbRegAppTableRecord"),
        (2, "ACAD"),
        (70, "0"),
        (0, "ENDTAB"),
    ]);
}

fn table_dimstyle(o: &mut Writer) {
    o.lit(&[
        (0, "TABLE"),
        (2, "DIMSTYLE"),
        (5, "A"),
        (330, "0"),
        (100, "AcDbSymbolTable"),
        (70, "1"),
        (100, "AcDbDimStyleTable"),
        (71, "1"),
        (0, "DIMSTYLE"),
        (105, "17"),
        (330, "A"),
        (100, "AcDbSymbolTableRecord"),
        (100, "AcDbDimStyleTableRecord"),
        (2, "STANDARD"),
        (70, "0"),
        (340, "17"),
        (0, "ENDTAB"),
    ]);
}

fn table_block_record(o: &mut Writer) {
    o.lit(&[
        (0, "TABLE"),
        (2, "BLOCK_RECORD"),
        (5, "1"),
        (330, "0"),
        (100, "AcDbSymbolTable"),
        (70, "2"),
        (0, "BLOCK_RECORD"),
        (5, MODEL_SPACE_HANDLE),
        (330, "1"),
        (100, "AcDbSymbolTableRecord"),
        (100, "AcDbBlockTableRecord"),
        (2, "*Model_Space"),
        (70, "0"),
        (280, "1"),
        (281, "0"),
        (0, "BLOCK_RECORD"),
        (5, PAPER_SPACE_HANDLE),
        (330, "1"),
        (100, "AcDbSymbolTableRecord"),
        (100, "AcDbBlockTableRecord"),
        (2, "*Paper_Space"),
        (70, "0"),
        (280, "1"),
        (281, "0"),
        (0, "ENDTAB"),
        (0, "ENDSEC"),
    ]);
}

fn blocks_section(o: &mut Writer) {
    o.lit(&[
        (0, "SECTION"),
        (2, "BLOCKS"),
        (0, "BLOCK"),
        (5, "20"),
        (330, MODEL_SPACE_HANDLE),
        (100, "AcDbEntity"),
        (8, "0"),
        (100, "AcDbBlockBegin"),
        (2, "*Model_Space"),
        (70, "0"),
        (10, "0"),
        (20, "0"),
        (30, "0"),
        (3, "*Model_Space"),
        (1, ""),
        (0, "ENDBLK"),
        (5, "21"),
        (330, MODEL_SPACE_HANDLE),
        (100, "AcDbEntity"),
        (8, "0"),
        (100, "AcDbBlockEnd"),
        (0, "BLOCK"),
        (5, "22"),
        (330, PAPER_SPACE_HANDLE),
        (100, "AcDbEntity"),
        (67, "1"),
        (8, "0"),
        (100, "AcDbBlockBegin"),
        (2, "*Paper_Space"),
        (70, "0"),
        (10, "0"),
        (20, "0"),
        (30, "0"),
        (3, "*Paper_Space"),
        (1, ""),
        (0, "ENDBLK"),
        (5, "23"),
        (330, PAPER_SPACE_HANDLE),
        (100, "AcDbEntity"),
        (67, "1"),
        (8, "0"),
        (100, "AcDbBlockEnd"),
        (0, "ENDSEC"),
    ]);
}

fn objects_section(o: &mut Writer) {
    o.lit(&[
        (0, "SECTION"),
        (2, "OBJECTS"),
        (0, "DICTIONARY"),
        (5, "C"),
        (330, "0"),
        (100, "AcDbDictionary"),
        (281, "1"),
        (3, "ACAD_GROUP"),
        (350, "D"),
        (0, "DICTIONARY"),
        (5, "D"),
        (330, "C"),
        (100, "AcDbDictionary"),
        (281, "1"),
        (0, "ENDSEC"),
        (0, "EOF"),
    ]);
}

#[allow(dead_code)]
pub fn render(d: &Drawing<'_>, font: &Font) -> Vec<u8> {
    render_with(d, font, DxfTarget::Standard)
}

pub fn render_with(d: &Drawing<'_>, font: &Font, target: DxfTarget) -> Vec<u8> {
    let ent = entities(d, font, target);
    let mut o = Writer::new();
    header(&mut o, &ent.ext, ent.next_handle);
    o.lit(&[(0, "SECTION"), (2, "TABLES")]);
    table_vport(&mut o, &ent.ext);
    table_ltype(&mut o, d);
    table_layer(&mut o, d);
    table_style(&mut o, d.style);
    tables_view_ucs(&mut o);
    table_appid(&mut o);
    table_dimstyle(&mut o);
    table_block_record(&mut o);
    blocks_section(&mut o);
    o.lit(&[(0, "SECTION"), (2, "ENTITIES")]);
    o.out.extend_from_slice(&ent.bytes);
    o.lit(&[(0, "ENDSEC")]);
    objects_section(&mut o);
    o.out
}

fn push_f4(out: &mut Vec<u8>, x: f64) {
    let r = math::round(x * 10000.0) / 10000.0;
    json::push_number(out, if r == 0.0 { 0.0 } else { r });
}

fn push_f2(out: &mut Vec<u8>, x: f64) {
    let r = math::round(x * 100.0) / 100.0;
    json::push_number(out, if r == 0.0 { 0.0 } else { r });
}

fn push_f1(out: &mut Vec<u8>, x: f64) {
    let r = math::round(x * 10.0) / 10.0;
    json::push_number(out, if r == 0.0 { 0.0 } else { r });
}

fn push_box2(out: &mut Vec<u8>, b: &geom::Box) {
    out.push(b'[');
    push_f2(out, b.x0);
    out.push(b',');
    push_f2(out, b.y0);
    out.push(b',');
    push_f2(out, b.x1);
    out.push(b',');
    push_f2(out, b.y1);
    out.push(b']');
}

/// Companion `.meta.json` sidecar for CAD/BIM importers (e.g. Archicad Tapir).
/// Contains exact model and total bounding boxes (excluding `S-ANNO-TTLB`), scale denominator,
/// paper text height and paper size in mm, unverified citation count, and structured note/dim anchors.
pub fn meta_json(d: &Drawing<'_>, font: &Font) -> Vec<u8> {
    let st = d.style;
    let title_layer = st.layer_name(LayerKey::Title);
    let notes_layer = st.layer_name(LayerKey::Notes);
    let dims_layer = st.layer_name(LayerKey::Dims);
    let mut model_box = geom::Box::default();
    let mut total_box = geom::Box::default();
    let add_item_box = |bx: &mut geom::Box, it: &Item| match it {
        Item::Path(p) if p.closed => bx.add_box(geom::loop_box(&p.pts)),
        Item::Path(p) => {
            bx.add_box(geom::points_box(&p.pts));
            for w in p.pts.windows(2) {
                geom::seg_box_into(bx, w[0].v(), w[1].v(), w[0].b);
            }
        }
        Item::Fill(f) => {
            for l in &f.loops {
                bx.add_box(geom::points_box(l));
            }
        }
        Item::Hatch(h) => {
            for l in &h.loops {
                bx.add_box(geom::points_box(l));
            }
        }
        Item::Text(t) => {
            for p in text_poly(font, t, 0.0) {
                bx.add_point(p.x, p.y);
            }
        }
        Item::Region(_) => {}
    };
    for it in &d.items {
        let is_title = it.layer() == title_layer
            || it.src().starts_with("title:")
            || it.src() == "footnote"
            || it.src() == "sheet";
        if is_title {
            continue;
        }
        add_item_box(&mut total_box, it);
        let is_anno = it.layer() == notes_layer || it.layer() == dims_layer;
        if !is_anno {
            add_item_box(&mut model_box, it);
        }
    }
    for nm in &d.notes_meta {
        total_box.add_point(nm.bbox_in[0], nm.bbox_in[1]);
        total_box.add_point(nm.bbox_in[2], nm.bbox_in[3]);
    }
    if model_box.is_empty() {
        model_box = if !d.crop.is_empty() { d.crop } else { geom::Box { x0: 0.0, y0: 0.0, x1: 0.0, y1: 0.0 } };
    }
    if total_box.is_empty() {
        total_box = model_box;
    }
    let pad = [2.0_f64, 2.0_f64];
    let scale = if d.scale > 0.0 { d.scale } else { 1.0 };
    let paper_w_mm = ((total_box.width() + 2.0 * pad[0]) / scale) * 25.4;
    let paper_h_mm = ((total_box.height() + 2.0 * pad[1]) / scale) * 25.4;
    let paper_text_h_mm = st.text_height_in * 25.4;
    let title = if d.title.is_empty() { &d.doc_title } else { &d.title };

    let mut out = Vec::new();
    let s = |out: &mut Vec<u8>, k: &str| out.extend_from_slice(k.as_bytes());
    s(&mut out, "{\n  \"schema_version\": \"1.0\",\n  \"detail_id\": ");
    json::write_string(&mut out, &d.doc);
    s(&mut out, ",\n  \"view_id\": ");
    json::write_string(&mut out, &d.view);
    s(&mut out, ",\n  \"title\": ");
    json::write_string(&mut out, title);
    s(&mut out, ",\n  \"units\": \"in\",\n  \"scale_label\": ");
    json::write_string(&mut out, &d.scale_label);
    s(&mut out, ",\n  \"scale_denom\": ");
    json::push_number(&mut out, scale);
    s(&mut out, ",\n  \"paper_text_height_mm\": ");
    push_f4(&mut out, paper_text_h_mm);
    s(&mut out, ",\n  \"model_bbox_in\": ");
    push_box2(&mut out, &model_box);
    s(&mut out, ",\n  \"total_bbox_in\": ");
    push_box2(&mut out, &total_box);
    s(&mut out, ",\n  \"recommended_pad_in\": [2.0, 2.0],\n  \"paper_size_mm\": [");
    push_f1(&mut out, paper_w_mm);
    s(&mut out, ", ");
    push_f1(&mut out, paper_h_mm);
    s(&mut out, "],\n  \"unverified_citations\": ");
    push_int(&mut out, i64::from(d.unverified_count));
    s(&mut out, ",\n  \"notes\": [");
    for (i, nm) in d.notes_meta.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        s(&mut out, "\n    {\n      \"id\": ");
        json::write_string(&mut out, &nm.id);
        s(&mut out, ",\n      \"text\": ");
        json::write_string(&mut out, &nm.text);
        s(&mut out, ",\n      \"lines\": [");
        for (j, ln) in nm.lines.iter().enumerate() {
            if j > 0 {
                s(&mut out, ", ");
            }
            json::write_string(&mut out, ln);
        }
        s(&mut out, "],\n      \"side\": ");
        json::write_string(&mut out, &nm.side);
        s(&mut out, ",\n      \"align\": ");
        json::write_string(&mut out, &nm.align);
        s(&mut out, ",\n      \"anchor_type\": ");
        json::write_string(&mut out, &nm.anchor_type);
        s(&mut out, ",\n      \"anchor_xy_in\": [");
        push_f2(&mut out, nm.anchor_xy_in[0]);
        s(&mut out, ", ");
        push_f2(&mut out, nm.anchor_xy_in[1]);
        s(&mut out, "],\n      \"bbox_in\": [");
        push_f2(&mut out, nm.bbox_in[0]);
        s(&mut out, ", ");
        push_f2(&mut out, nm.bbox_in[1]);
        s(&mut out, ", ");
        push_f2(&mut out, nm.bbox_in[2]);
        s(&mut out, ", ");
        push_f2(&mut out, nm.bbox_in[3]);
        s(&mut out, "],\n      \"leader_pts_in\": [");
        for (j, pt) in nm.leader_pts_in.iter().enumerate() {
            if j > 0 {
                s(&mut out, ", ");
            }
            out.push(b'[');
            push_f2(&mut out, pt[0]);
            s(&mut out, ", ");
            push_f2(&mut out, pt[1]);
            out.push(b']');
        }
        s(&mut out, "],\n      \"target\": ");
        json::write_string(&mut out, &nm.target);
        s(&mut out, "\n    }");
    }
    if !d.notes_meta.is_empty() {
        s(&mut out, "\n  ");
    }
    s(&mut out, "],\n  \"dims\": [");
    for (i, dm) in d.dims_meta.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        s(&mut out, "\n    {\n      \"id\": ");
        json::write_string(&mut out, &dm.id);
        s(&mut out, ",\n      \"text\": ");
        json::write_string(&mut out, &dm.text);
        s(&mut out, ",\n      \"anchor_xy_in\": [");
        push_f2(&mut out, dm.anchor_xy_in[0]);
        s(&mut out, ", ");
        push_f2(&mut out, dm.anchor_xy_in[1]);
        s(&mut out, "],\n      \"rotation_deg\": ");
        push_f2(&mut out, dm.rotation_deg);
        s(&mut out, ",\n      \"anchor_type\": ");
        json::write_string(&mut out, &dm.anchor_type);
        s(&mut out, ",\n      \"needs_white_halo\": ");
        s(&mut out, if dm.needs_white_halo { "true" } else { "false" });
        s(&mut out, "\n    }");
    }
    if !d.dims_meta.is_empty() {
        s(&mut out, "\n  ");
    }
    s(&mut out, "]\n}\n");
    out
}
