use super::common::{
    Ctx, fmt_ft_in, length_or_until, material_ok, material_or, one_prism, parse_actual, parse_sawn, quad_of,
    until_length,
};
use crate::geom::{Box, V2, Xf};
use crate::model::{self, Built, Prism};
use crate::params::{ParamEnum, param_enum, params};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

param_enum! { pub enum Product { Sawn = "sawn", Lvl = "lvl", Psl = "psl", Lsl = "lsl", Glulam = "glulam" } }
param_enum! { pub enum Run { Z = "z", X = "x", Y = "y" } }
param_enum! { pub enum Orient { Upright = "upright", Flat = "flat" } }
param_enum! { pub enum Face { Wide = "wide", Narrow = "narrow" } }
param_enum! { pub enum Barrier { SillSeal = "sill_seal", Membrane = "membrane" } }
param_enum! { pub enum Align { Center = "center", Top = "top", Bottom = "bottom" } }

params! {
    pub struct Params {
        size: Str => { desc: "sawn nominal \"TxD\": T 1, 2, 3, 4 with D 3..14 (\"1x4\", \"2x10\", \"3x8\", \"4x12\"), T 6, 8 with D 6..12 (\"6x6\", \"8x10\"); or actual \"1.75x11.875\" (thickness x depth) for lvl/psl/lsl/glulam" },
        product: Enum(Product) = Product::Sawn => { desc: "sawn | lvl | psl | lsl | glulam" },
        run: Enum(Run) = Run::Z => { desc: "axis the length runs along: z (seen end-on in section), x or y" },
        orient: Enum(Orient) = Orient::Upright => { desc: "run z only: upright (depth vertical) or flat (depth horizontal)" },
        face: Enum(Face) = Face::Wide => { desc: "run x/y only: face seen by the viewer: wide (depth in-plane) or narrow (thickness in-plane)" },
        length: OptRaw => { def: "required for run x/y", desc: "member length (inches or ft-in string); alternative: `until`. Run z: optional, the member is then that long along z, centered on `z` when it is a number, else on the first section view's cut_z (default: spans the doc run; `\"z\": [z0, z1]` sets both ends)" },
        until: OptRaw => { desc: "run x/y alternative to length: a Ref (or {ref, offset}); the member grows from its placement anchor along its run axis until its far end reaches the Ref's coordinate on that axis (anchor *_left grows right, *_right left, top_* down, bottom_* up; center anchors are an error; length and until together are E_PARAM). Example jack stud: \"at\": {\"anchor\": \"top_left\", \"to\": \"beam@bottom_left\"}, \"until\": \"bottom_plate@top_left\". Run z: rips the in-plane depth (bottom_* grows up, top_* down) to the Ref's y, at most the nominal depth: eave blocking \"until\": \"truss@heel_block_top\"" },
        plies: Int(u8, 1, 8) = 1 => { desc: "built-up members; plies stack along X for run z, along Z otherwise; draws ply lines" },
        treated: Bool = false => { desc: "preservative treated (material wood_treated; W_UNTREATED_CONTACT checks)" },
        blocking: Bool = false => { desc: "discontinuous member: section mark is one diagonal instead of an X" },
        grade: Str = "" => { def: "null", desc: "free text e.g. \"#2 DF-L\" for notes" },
        from: OptRaw => { desc: "two-point member (brace, kicker, truss web, outlooker): a point (Ref, {ref, offset} or [x, y]) where the member starts; with `to` it gives the length and angle (no `at`/`length`/`until`/`rotate`/`slope`; run defaults to x). An end at a Ref to a member is cut to the face of that member it meets (trim), so a brace from \"tie@top_center\" to \"chord@bottom_center\" bears flat on both. Example: \"from\": \"tie@top_center\", \"to\": \"top_chord@bottom_center\"" },
        to: OptRaw => { desc: "two-point member: the point where it ends (see `from`)" },
        align: OptEnum(Align) => { def: "center", desc: "two-point member: which line of it runs from `from` to `to`: center (centerline), top or bottom (the face left / right of the from->to direction)" },
        cuts: OptRaw => { desc: "run x/y (seen lengthwise): end cuts, seat cut, curves and notches, applied to the profile (section, plan, elevation, iso, checks): {type: square|plumb|level, end: start|end|both}, {type: bevel, end, angle (deg from square) | line: [p, q]}, {type: trim, end, to: id} (end cut to the face of `to`), {type: birdmouth, on: plate, seat | heel, tail} (seat on the plate's top; without `at` the member is placed on it; anchors seat_outer, seat_inner, heel_bottom; W_BIRDMOUTH_DEPTH past 1/3 of the depth), {type: notch, at: top_left|top_right|bottom_left|bottom_right|top|bottom, w, d, x} or {type: notch, by: id}, {type: hole, d, x, y} (a bored hole: diameter, distance along from the start end, height of the centre above the bottom face, default mid-depth; anchors hole_k_center/top/bottom/start/end, notch_k_start/end/inner_start/inner_end; W_HOLE_LIMIT / W_NOTCH_LIMIT past the IRC R502.8.1 / R602.6 limits), {type: curve, end: start|end, edge: bottom|top, length, depth, shape: concave|convex|ogee|chamfer} (curved/beveled rafter tail or timber corbel profile with wood grain). Cut corners: anchors start_top, start_bottom, end_top, end_bottom. `kerf schema cuts`" },
        barrier: OptEnum(Barrier) => { desc: "sill_seal | membrane: draws a 1/8\" sealer strip under the member (part `barrier`, material sill_seal) and the member sits on top of it, so bottom_* anchors are the strip underside and the member top is 1/8\" higher than without. Clears W_UNTREATED_CONTACT for untreated wood on concrete/CMU (put it on the wood member that bears on the masonry; add a note, e.g. `SILL SEALER`)" },
    }
}

pub fn build(ctx: &mut Ctx) -> Option<Built> {
    let lp = ctx.p.parse::<Params>()?;
    let size = lp.size.as_str();
    let treated = lp.treated;
    let is_sawn = lp.product == Product::Sawn;
    let Some(sz) = parse_sawn(size).or_else(|| parse_actual(size)) else {
        ctx.p.fail("size", format!("size \"{size}\" is not recognised. Use sawn nominal \"TxD\" (1x, 2x, 3x, 4x: depth 3..14, e.g. \"2x10\", \"3x8\"; 6x, 8x: depth 6..12, e.g. \"6x8\"), or an actual \"thickness x depth\" such as \"1.75x9.25\""));
        return None;
    };
    let run = if ctx.span.is_some() && lp.run == Run::Z { Run::X } else { lp.run };
    let plies = usize::from(lp.plies);
    let n_plies = f64::from(lp.plies);
    let mut length = 0.0;
    let mut until_note = String::new();
    let mut ripped = None;
    if run == Run::Z && ctx.p.has("until") {
        let rip = until_length(ctx, "y", &mut until_note)?;
        let full = if lp.orient == Orient::Flat { sz.t * n_plies } else { sz.d };
        if rip > full + 1e-6 {
            ctx.p.fail(
                "until",
                format!(
                    "'until' on run z lumber rips its depth to reach the Ref: it needs {} but a {size} {} is {} deep; use a deeper size (or an anchor nearer the Ref)",
                    fmt_ft_in(rip),
                    lp.orient.tag(),
                    fmt_ft_in(full)
                ),
            );
            return None;
        }
        ripped = Some(rip);
    }
    let mut z_length = None;
    if run == Run::Z && ctx.p.has("length") {
        z_length = Some(ctx.p.len_pos("length", None, "length of a run z member along z, e.g. 24")?);
    }
    if run != Run::Z {
        length = length_or_until(
            ctx,
            run.tag(),
            "lumber with run x or y needs its length, e.g. \"length\": 92.625, or \"until\": \"other@anchor\"",
            &mut until_note,
        )?;
    }
    if !ctx.p.ok {
        return None;
    }

    let t = sz.t;
    let d = sz.d;
    let w;
    let h;
    let mut nat = z_length;
    let mut quads: Vec<[V2; 4]> = Vec::new();
    let mut ply_lines: Vec<[V2; 2]> = Vec::new();
    let wide = lp.face == Face::Wide;
    if run == Run::Z {
        if lp.orient != Orient::Flat {
            w = t * n_plies;
            h = ripped.unwrap_or(d);
            for k in 0..plies {
                let x0 = k as f64 * t;
                quads.push(quad_of(x0, 0.0, x0 + t, h));
                if k > 0 {
                    ply_lines.push([V2::init(x0, 0.0), V2::init(x0, h)]);
                }
            }
        } else {
            w = d;
            h = ripped.unwrap_or(t * n_plies);
            for k in 0..plies {
                let y0 = k as f64 * t;
                if y0 >= h - 1e-9 {
                    break;
                }
                quads.push(quad_of(0.0, y0, w, (y0 + t).min(h)));
                if k > 0 {
                    ply_lines.push([V2::init(0.0, y0), V2::init(w, y0)]);
                }
            }
        }
    } else {
        let along_x = run == Run::X;
        let in_plane = if wide { d } else { t * n_plies };
        let out_of_plane = if wide { t * n_plies } else { d };
        nat = Some(out_of_plane);
        if along_x {
            w = length;
            h = in_plane;
        } else {
            w = in_plane;
            h = length;
        }
        if !wide && plies > 1 {
            for k in 1..plies {
                let o = k as f64 * t;
                if along_x {
                    ply_lines.push([V2::init(0.0, o), V2::init(w, o)]);
                } else {
                    ply_lines.push([V2::init(o, 0.0), V2::init(o, h)]);
                }
            }
        }
    }
    let material = if !is_sawn {
        "wood_engineered"
    } else if treated {
        "wood_treated"
    } else {
        "wood"
    };
    if !material_ok(ctx, "material", material) {
        return None;
    }
    let prism = Prism {
        material: material.into(),
        loops: model::one_loop(model::rect_loop(0.0, 0.0, w, h)),
        quads: if run == Run::Z { quads } else { Vec::new() },
        blocking: lp.blocking,
        ply_lines,
        ..Prism::default()
    };
    let mut info = String::from("lumber ");
    if plies > 1 {
        info.push_str(&format!("({plies}) "));
    }
    let pt = if treated { " PT" } else { "" };
    if run == Run::Z {
        info.push_str(&format!("{size}{pt} {} run z", lp.orient.tag()));
        if let Some(r) = ripped {
            info.push_str(&format!(" ripped to {}{until_note}", fmt_ft_in(r)));
        }
        if let Some(l) = z_length {
            info.push_str(&format!(" L={}", fmt_ft_in(l)));
        }
    } else {
        info.push_str(&format!(
            "{size} {}{pt} {} run {} L={}{until_note}",
            run.tag(),
            lp.face.tag(),
            run.tag(),
            fmt_ft_in(length)
        ));
    }
    if let Some(bk) = lp.barrier {
        let seal_t = 0.125;
        let raised = prism.transform(&Xf::translate(0.0, seal_t));
        let strip = Prism {
            part: "barrier".into(),
            material: material_or(ctx, "sill_seal", "generic").into(),
            loops: model::one_loop(model::rect_loop(0.0, 0.0, w, seal_t)),
            ..Prism::default()
        };
        info.push_str(&format!(" + {}", bk.tag()));
        return Some(Built {
            prisms: alloc::vec![strip, raised],
            box_: Box { x0: 0.0, y0: 0.0, x1: w, y1: h + seal_t },
            nat_z: nat,
            info,
            ..Built::default()
        });
    }
    Some(Built {
        prisms: one_prism(prism),
        box_: Box { x0: 0.0, y0: 0.0, x1: w, y1: h },
        nat_z: nat,
        info,
        ..Built::default()
    })
}
