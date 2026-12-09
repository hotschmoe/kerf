use crate::annot::{self, AnnBox, AnnKind, Env, Landing, SheetInfo};
use crate::compile;
use crate::drawing::{DimMeta, Drawing, Item, KeyedEntry, LayerDef, NoteMeta};
use crate::font::{self, Font};
use crate::geom::{self, Box};
use crate::iso::{self, Iso};
use crate::json::{self, Value};
use crate::math;
use crate::model::{Diag, Diags, Level, Prism};
use crate::num;
use crate::pen;
use crate::plan;
use crate::route::{DEFAULT_WORK_LIMIT, Work};
use crate::scene::{self, Scene};
use crate::section::{FillFault, Section};
use crate::style::{Role, Style};
use crate::units;
use crate::view::{self, Kind, NotesSide, NotesStyle, ViewSpec};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub fn collect_layers(items: &[Item], st: &Style) -> Vec<LayerDef> {
    let mut out = Vec::new();
    for key in pen::DRAW_ORDER {
        let Some(l) = st.layer_by_key(key) else { continue };
        if items.iter().any(|it| it.layer() == l.name) {
            out.push(LayerDef { name: l.name.clone(), lineweight_mm: l.lineweight_mm, linetype: l.linetype.clone() });
        }
    }
    out
}

pub fn meta_string<'a>(doc: &'a Value, key: &str) -> &'a str {
    doc.get("meta").and_then(|m| m.get(key)).and_then(Value::str).unwrap_or("")
}

pub fn code_basis(doc: &Value, st: &Style) -> String {
    if let Some(j) = doc.get("meta").and_then(|m| m.get("jurisdiction")) {
        let code = j.get("code").and_then(Value::str).unwrap_or("");
        if !code.is_empty() {
            if let Some(ed) = j.get("edition").and_then(Value::num).and_then(num::to_int::<i64>) {
                return format!("{code} {ed}");
            }
            return code.to_string();
        }
    }
    if !st.default_code.is_empty() {
        return match st.default_edition {
            Some(ed) => format!("{} {ed}", st.default_code),
            None => st.default_code.clone(),
        };
    }
    String::new()
}

fn fixed(x: f64, dp: usize) -> String {
    if !x.is_finite() {
        return "0".to_string();
    }
    let neg = x < 0.0;
    let text = format!("{}", x.abs());
    let (int_part, frac_part) = text.split_once('.').unwrap_or((&text, ""));
    let mut digits: Vec<u8> = int_part.bytes().collect();
    digits.extend(frac_part.bytes().chain(core::iter::repeat(b'0')).take(dp));
    let round_up = frac_part.as_bytes().get(dp).is_some_and(|&d| d >= b'5');
    if round_up {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, b'1');
                break;
            }
            i -= 1;
            if digits[i] == b'9' {
                digits[i] = b'0';
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    let (ip, fp) = digits.split_at(digits.len() - dp);
    let mut s = String::new();
    if neg && digits.iter().any(|&d| d != b'0') {
        s.push('-');
    }
    s.extend(ip.iter().map(|&d| d as char));
    if dp > 0 {
        s.push('.');
        s.extend(fp.iter().map(|&d| d as char));
    }
    s
}

#[derive(Default)]
struct FitInfo {
    ann: Vec<AnnBox>,
    title: Box,
}

pub const STANDARD_SCALES: [f64; 7] = [4.0, 8.0, 12.0, 16.0, 24.0, 32.0, 48.0];

const FRAME_CLEAR_IN: f64 = 0.125;

pub fn fit_area(st: &Style) -> (f64, f64) {
    fit_area_of(st, st.sheet_w_in, st.sheet_h_in)
}

pub fn fit_area_of(st: &Style, w: f64, h: f64) -> (f64, f64) {
    (w - 2.0 * st.margin_in - 2.0 * FRAME_CLEAR_IN, h - 2.0 * st.margin_in - st.title_block_h_in - 2.0 * FRAME_CLEAR_IN)
}

struct Culprit {
    name: String,
    ext: f64,
    kind: Option<AnnKind>,
    id: String,
}

fn side_culprit(fit: &FitInfo, crop: Box, side: u8) -> Culprit {
    let mut best = Culprit { name: "the crop itself".to_string(), ext: 0.0, kind: None, id: String::new() };
    let mut notes_ext: f64 = 0.0;
    let mut nnotes = 0usize;
    for b in &fit.ann {
        let e = side_ext(b.bbox, crop, side);
        if b.kind == AnnKind::Note {
            nnotes += 1;
            notes_ext = notes_ext.max(e);
            continue;
        }
        if e > best.ext + 1e-9 {
            let name = match b.kind {
                AnnKind::Dim => format!("dimension '{}'", b.id),
                AnnKind::List => "the DETAIL NOTES list".to_string(),
                AnnKind::Table => format!("table '{}'", b.id),
                _ => format!("label '{}'", b.id),
            };
            best = Culprit { name, ext: e, kind: Some(b.kind), id: b.id.clone() };
        }
    }
    if notes_ext > best.ext + 1e-9 {
        best = Culprit {
            name: format!("the notes column ({nnotes} notes)"),
            ext: notes_ext,
            kind: Some(AnnKind::Note),
            id: String::new(),
        };
    }
    let te = side_ext(fit.title, crop, side);
    if te > best.ext + 1e-9 {
        if best.ext > 1e-9 {
            best.name = format!("{} and the view title under it", best.name);
            best.ext = te;
        } else {
            best = Culprit {
                name: "the view title (bubble, title, scale)".to_string(),
                ext: te,
                kind: None,
                id: "title".to_string(),
            };
        }
    }
    best
}

fn side_ext(b: Box, crop: Box, side: u8) -> f64 {
    if b.is_empty() {
        return 0.0;
    }
    match side {
        b'l' => (crop.x0 - b.x0).max(0.0),
        b'r' => (b.x1 - crop.x1).max(0.0),
        b't' => (b.y1 - crop.y1).max(0.0),
        _ => (crop.y0 - b.y0).max(0.0),
    }
}

fn fmt_num(n: f64) -> String {
    json::number_string(math::round(n * 10.0) / 10.0)
}

fn sheet_fix(st: &Style, spec: &ViewSpec, width: f64, height: f64) -> String {
    let w = math::ceil(width + 2.0 * (st.margin_in + FRAME_CLEAR_IN));
    let h = math::ceil(height + 2.0 * (st.margin_in + FRAME_CLEAR_IN) + st.title_block_h_in);
    if w <= 60.0 && h <= 60.0 {
        format!(
            "enlarge the single-view sheet: {{\"op\":\"update\",\"path\":\"views/{}\",\"value\":{{\"sheet\":[{},{}]}}}}; ",
            spec.id,
            fmt_num(w.max(5.0)),
            fmt_num(h.max(5.0))
        )
    } else {
        format!(
            "content exceeds the 60-inch sheet limit; split the tables/notes into another view with {{\"op\":\"add\",\"path\":\"views\",\"value\":{{\"id\":\"{}_CONT\",\"kind\":\"schedule\",\"title\":\"CONTINUED\",\"annotations\":[]}}}}, then move excess annotations there; ",
            spec.id
        )
    }
}

fn dim_offset_fix(fit: &FitInfo, big: &Culprit, need: f64, nfix: &mut usize, fixes: &mut String) {
    for b in &fit.ann {
        if b.kind == AnnKind::Dim && b.id == big.id {
            let sg = if b.offset >= 0.0 { 1.0 } else { -1.0 };
            let no = b.offset - sg * need.min(b.offset.abs() - 1.0);
            *nfix += 1;
            let sep = if *nfix > 1 { "; " } else { "" };
            fixes.push_str(&format!(
                "{sep}{}) change dim '{}' offset from {} to {}",
                *nfix,
                b.id,
                fmt_num(b.offset),
                fmt_num(no)
            ));
        }
    }
}

#[derive(Clone, Copy)]
struct Frame<'a> {
    scale_text: &'a str,
    scale: f64,
    crop: Box,
    bounds: Box,
    aw: f64,
    ah: f64,
}

fn view_fit(
    st: &Style,
    spec: &ViewSpec,
    frame: &Frame,
    fit: &FitInfo,
    culprits: Option<(String, String)>,
    diags: &Diags,
) {
    let Frame { scale_text, scale, crop, bounds, aw, ah } = *frame;
    let view_id = spec.id;
    let leader = spec.notes_style.unwrap_or(st.notes_mode) == NotesStyle::Leader;
    let pw = (bounds.x1 - bounds.x0) / scale;
    let ph = (bounds.y1 - bounds.y0) / scale;
    let ow = (pw - aw).max(0.0);
    let oh = (ph - ah).max(0.0);
    let cw = crop.width() / scale;
    let ch = crop.height() / scale;
    let mut msg = format!(
        "view {view_id} with notes, dimensions and title needs {} x {} paper inches but the sheet area is {} x {} (inside the frame, above the title block, 1/8\" clear of both) at scale {}. Overflow by edge (sheet centered on the view): left {}\", right {}\", top {}\", bottom {}\".",
        fixed(pw, 2),
        fixed(ph, 2),
        fixed(aw, 2),
        fixed(ah, 2),
        scale_text,
        fixed(ow / 2.0, 2),
        fixed(ow / 2.0, 2),
        fixed(oh / 2.0, 2),
        fixed(oh / 2.0, 2)
    );
    let mut fixes = sheet_fix(st, spec, pw, ph);
    let mut nfix = 0usize;
    if let Some((m, f)) = culprits {
        msg.push_str(&m);
        if !f.is_empty() {
            nfix += 1;
            fixes.push_str(&format!("{nfix}) {f}"));
        }
    }
    let lc = side_culprit(fit, crop, b'l');
    let rc = side_culprit(fit, crop, b'r');
    let tc = side_culprit(fit, crop, b't');
    let bc = side_culprit(fit, crop, b'b');
    let sep = |nfix: usize| if nfix > 1 { "; " } else { "" };
    if ow > 0.0 {
        msg.push_str(&format!(
            " Width: crop {}\" + left side {}\" ({}) + right side {}\" ({}).",
            fixed(cw, 2),
            fixed(lc.ext / scale, 2),
            lc.name,
            fixed(rc.ext / scale, 2),
            rc.name
        ));
        let big = if lc.ext >= rc.ext { &lc } else { &rc };
        let need = ow * scale;
        if cw > ow + 0.5 {
            nfix += 1;
            fixes.push_str(&format!(
                "{}{nfix}) narrow crop.x by {} in (now [{}, {}])",
                sep(nfix),
                fmt_num(need),
                fmt_num(crop.x0),
                fmt_num(crop.x1)
            ));
        }
        match big.kind {
            Some(AnnKind::Dim) => dim_offset_fix(fit, big, need, &mut nfix, &mut fixes),
            Some(AnnKind::Table) => {
                nfix += 1;
                fixes.push_str(&format!(
                    "{}{nfix}) table '{}' is paper sized: narrow its columns (columns[k].width) or move it (\"at\")",
                    sep(nfix),
                    big.id
                ));
            }
            Some(AnnKind::Note) if leader && spec.notes_side == NotesSide::Both => {
                nfix += 1;
                let (keep, drop) = if lc.ext >= rc.ext { ("right", "left") } else { ("left", "right") };
                fixes.push_str(&format!(
                    "{}{nfix}) set notes_side to \"{keep}\" to drop the {drop} notes column (saves about {}\" if the height allows)",
                    sep(nfix),
                    fixed(lc.ext.min(rc.ext) / scale, 2)
                ));
            }
            Some(AnnKind::List) if matches!(spec.notes_side, NotesSide::Left | NotesSide::Right) => {
                nfix += 1;
                fixes.push_str(&format!(
                    "{}{nfix}) set notes_side to \"above\" to put the DETAIL NOTES list above the drawing",
                    sep(nfix)
                ));
            }
            _ => {}
        }
        if matches!(big.kind, Some(AnnKind::Note | AnnKind::List)) {
            nfix += 1;
            fixes.push_str(&format!(
                "{}{nfix}) shorten the longest notes (they wrap at {} characters)",
                sep(nfix),
                st.wrap_cols()
            ));
        }
    }
    if oh > 0.0 {
        msg.push_str(&format!(
            " Height: crop {}\" + above {}\" ({}) + below {}\" ({}).",
            fixed(ch, 2),
            fixed(tc.ext / scale, 2),
            tc.name,
            fixed(bc.ext / scale, 2),
            bc.name
        ));
        let need = oh * scale;
        if ch > oh + 0.5 {
            nfix += 1;
            fixes.push_str(&format!(
                "{}{nfix}) shorten crop.y by {} in (now [{}, {}])",
                sep(nfix),
                fmt_num(need),
                fmt_num(crop.y0),
                fmt_num(crop.y1)
            ));
        }
        let big = if tc.ext >= bc.ext { &tc } else { &bc };
        match big.kind {
            Some(AnnKind::Dim) => dim_offset_fix(fit, big, need, &mut nfix, &mut fixes),
            Some(AnnKind::Table) => {
                nfix += 1;
                fixes.push_str(&format!(
                    "{}{nfix}) table '{}' is paper sized: narrow its columns (columns[k].width) or move it (\"at\")",
                    sep(nfix),
                    big.id
                ));
            }
            Some(AnnKind::List) if !matches!(spec.notes_side, NotesSide::Left | NotesSide::Right) => {
                nfix += 1;
                fixes.push_str(&format!(
                    "{}{nfix}) set notes_side to \"right\" or \"left\" to put the DETAIL NOTES list beside the drawing",
                    sep(nfix)
                ));
            }
            Some(AnnKind::Note) if leader && spec.notes_side != NotesSide::Both => {
                nfix += 1;
                fixes.push_str(&format!(
                    "{}{nfix}) set notes_side to \"both\" to split the notes over two columns (adds about {}\" of width)",
                    sep(nfix),
                    fixed(0.0 + (st.gutter_in + st.wrap_chars * st.text_height_in * 0.75), 2)
                ));
            }
            _ => {}
        }
        if big.kind.is_none() && big.id == "title" {
            nfix += 1;
            fixes.push_str(&format!(
                "{}{nfix}) the view title (bubble, title, scale) sits below the lowest annotation: shorten the crop or the notes column, raise the lowest dimension, or use a smaller scale",
                sep(nfix)
            ));
        }
    }
    if ow > 0.15 * aw || oh > 0.15 * ah {
        let extra_w = pw - cw;
        let extra_h = ph - ch;
        let pick = STANDARD_SCALES
            .iter()
            .copied()
            .find(|&s2| s2 > scale && crop.width() / s2 + extra_w <= aw && crop.height() / s2 + extra_h <= ah);
        let sc = pick.unwrap_or_else(|| {
            math::ceil((crop.width() / (aw - extra_w).max(0.5)).max(crop.height() / (ah - extra_h).max(0.5)))
        });
        nfix += 1;
        let lab = if pick.is_some() { units::scale_label(sc) } else { format!("1:{}", fixed(sc, 0)) };
        fixes.push_str(&format!("{}{nfix}) use a smaller scale (e.g. {lab})", sep(nfix)));
    }
    if nfix == 0 {
        fixes.push_str("shorten the notes or shrink the crop");
    }
    diags.add_fix(Level::Warning, "W_VIEW_FIT", Some(view_id), Some(&format!("views/{view_id}")), msg, fixes);
}

fn schedule_fit(st: &Style, spec: &ViewSpec, need: (f64, f64), area: (f64, f64), fit: &FitInfo, diags: &Diags) {
    let view_id = spec.id;
    let ((pw, ph), (aw, ah)) = (need, area);
    let mut parts: Vec<String> = Vec::new();
    for b in &fit.ann {
        let what = match b.kind {
            AnnKind::Table => format!("table '{}'", b.id),
            AnnKind::List => format!("the {} list", spec.notes_title.unwrap_or("DETAIL NOTES")),
            AnnKind::Label => format!("label '{}'", b.id),
            _ => continue,
        };
        parts.push(format!("{what} {} x {}", fixed(b.bbox.width(), 2), fixed(b.bbox.height(), 2)));
    }
    let mut fixes: Vec<String> = Vec::new();
    if pw > aw + 1e-6 {
        fixes.push(
            "narrow the widest table (smaller columns[k].width, or remove widths so long text wraps)".to_string(),
        );
        if matches!(spec.notes_side, NotesSide::Left | NotesSide::Right) {
            fixes.push("set notes_side to \"above\" to put the notes list above the tables".to_string());
        }
    }
    if ph > ah + 1e-6 {
        fixes.push(
            "split the tallest table: move some of its rows to a second table in another schedule view".to_string(),
        );
        if !matches!(spec.notes_side, NotesSide::Left | NotesSide::Right) {
            fixes.push("set notes_side to \"right\" to put the notes list beside the tables".to_string());
        }
    }
    let fixes: Vec<String> = fixes.iter().enumerate().map(|(k, f)| format!("{}) {f}", k + 1)).collect();
    diags.add_fix(
        Level::Warning,
        "W_VIEW_FIT",
        Some(view_id),
        Some(&format!("views/{view_id}")),
        format!(
            "schedule view {view_id} with its title needs {} x {} paper inches but the sheet area is {} x {} (inside the frame, above the title block, 1/8\" clear of both). Content (paper inches): {}.",
            fixed(pw, 2),
            fixed(ph, 2),
            fixed(aw, 2),
            fixed(ah, 2),
            parts.join("; ")
        ),
        sheet_fix(st, spec, pw, ph) + &fixes.join("; "),
    );
}

struct SecPass {
    items: Vec<Item>,
    bounds: Box,
    detail: Box,
    fit: FitInfo,
    unverified: bool,
    unverified_count: u32,
    notes_meta: Vec<NoteMeta>,
    dims_meta: Vec<DimMeta>,
    keyed: Vec<KeyedEntry>,
    /// The layout moved a note to the other column to keep its leader out of a cut member (SPEC 30.3).
    sided: bool,
}

#[derive(Clone, Copy, Default)]
pub struct ViewOpts<'a> {
    pub keys: Option<&'a [(String, u32)]>,
    /// `keys` are a layout's numbers used on the view's own sheet: the view still draws its own DETAIL NOTES list.
    pub own_list: bool,
    pub in_layout: bool,
    pub fit: Option<(f64, f64)>,
    pub iso_factor: Option<f64>,
    pub trial: bool,
}

fn title_wrap(items: Box, crop: Box, sc: f64) -> f64 {
    let mut b = items;
    b.add_box(crop);
    (b.width() - 0.775 * sc).max(3.0 * sc)
}

fn sheet_title_wrap(items: Box, crop: Box, sc: f64, width: f64) -> f64 {
    let left = if items.is_empty() { crop.x0 } else { items.x0.min(crop.x0) };
    ((width - 0.775) * sc - (crop.x0 - left)).max(0.5 * sc)
}

const GLYPH_INFO: &str = "some characters are not in the plotter font and were replaced by '?' (dashes, quotes, x-sign and fractions are folded automatically)";

#[derive(Clone, Copy)]
struct SectionInputs<'a> {
    st: &'a Style,
    scene: &'a Scene<'a>,
    prisms: &'a [Prism],
    font: &'a Font,
    doc: &'a Value,
    diags: &'a Diags,
    work: &'a Work,
    keys: Option<&'a [(String, u32)]>,
    in_layout: bool,
    plain_sides: bool,
    own_list: bool,
    area: (f64, f64),
}

fn fill_fault_diags(faults: &[FillFault], view_id: &str, diags: &Diags) {
    let mut seen: Vec<(&str, &str)> = Vec::new();
    for f in faults {
        let key = (f.host.as_str(), f.hole.as_str());
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let (host, hole) = key;
        let (msg, fix) = if f.lost {
            (
                format!(
                    "'{host}': subtracting embedded '{hole}' from its cut fill in view {view_id} removed more area than '{hole}' has (a polygon boolean fault), so '{host}' keeps its whole fill and '{hole}' draws over it"
                ),
                format!(
                    "nothing is missing from the drawing; please report this file. If '{hole}' must read as a hole in '{host}', move '{hole}' 1/64\" off the edge it shares with '{host}'"
                ),
            )
        } else {
            (
                format!("'{host}' draws no cut fill in view {view_id}: embedded '{hole}' covers all of its cut"),
                format!(
                    "move or resize '{host}' or '{hole}' so '{host}' shows, or delete '{host}' if '{hole}' replaces it"
                ),
            )
        };
        diags.add_fix(Level::Warning, "W_CUT_FILL", Some(host), Some(&format!("views/{view_id}")), msg, fix);
    }
}

fn own_cells_diags(scene: &Scene, own: &[plan::OwnCells], view_id: &str, diags: &Diags) {
    for o in own {
        let Some(wall) = scene.comps.get(o.wall as usize) else {
            continue;
        };
        let pieces: Vec<&str> =
            o.pieces.iter().filter_map(|&i| scene.comps.get(i as usize).map(|c| c.id.as_str())).collect();
        let ops: Vec<String> =
            pieces.iter().map(|id| format!("{{\"op\":\"remove\",\"path\":\"components/{id}\"}}")).collect();
        diags.add_fix(
            Level::Info,
            "I_CMU_PLAN_UNITS",
            Some(&wall.id),
            Some(&format!("views/{view_id}")),
            format!("view {view_id}: wall '{}' keeps its two face shells because legacy CMU webs are drawn separately; overlapping CMU/grout/mortar pieces: {}",wall.id,pieces.join(", ")),
            format!("migrate this plan by removing the surrogate pieces in one batch (re-point any notes or anchors that target them in that batch): [{}]. Native cmu_wall draws the units and grouted cells; retain reinforcement, use grout reinforced for vertical bars and bond_beams for horizontal courses, then review the plan and cutaway iso",ops.join(",")),
        );
    }
}

fn nails_hidden_diags(hidden: &[crate::section::NailsHidden], spec: &ViewSpec, diags: &Diags) {
    let plan = spec.kind == Kind::Plan;
    let (key, plane) = if plan { ("cut_y", "cut_y") } else { ("cut_z", "cut plane") };
    for h in hidden {
        let vid = spec.id;
        if spec.kind == Kind::Elevation {
            diags.add_fix(
                Level::Warning,
                "W_NAIL_HIDDEN",
                Some(&h.id),
                Some(&format!("views/{vid}")),
                format!("'{}' draws none of its fasteners in view {vid}: members that are not in its `members` lie in front of all of them", h.id),
                format!("omit the members in front from this view, or keep the nailing out of it: {{\"op\":\"update\",\"path\":\"views/{vid}\",\"value\":{{\"omit\":[\"{}\"]}}}} (add to the existing omit list)", h.id),
            );
            continue;
        }
        diags.add_fix(
            Level::Warning,
            "W_NAIL_HIDDEN",
            Some(&h.id),
            Some(&format!("views/{vid}")),
            format!(
                "'{}' draws none of its fasteners in view {vid}: every one in the window is in front of the {plane} at {} or inside a cut solid that is not one of its members",
                h.id,
                fmt_num(spec.cut_z)
            ),
            format!(
                "put the {plane} in front of the members: {{\"op\":\"update\",\"path\":\"views/{vid}\",\"value\":{{\"{key}\":{}}}}}{}; or keep it out of this view: {{\"op\":\"update\",\"path\":\"views/{vid}\",\"value\":{{\"omit\":[\"{}\"]}}}} (add to the existing omit list)",
                fmt_num(h.clear),
                if plan { "" } else { " or \"kind\": \"elevation\"" },
                h.id
            ),
        );
    }
}

fn iso_nails_hidden_diags(hidden: &[iso::NailsHidden], scene: &Scene, spec: &ViewSpec, diags: &Diags) {
    let vid = spec.id;
    let view_op = |key: &str, value: &str| {
        format!("{{\"op\":\"update\",\"path\":\"views/{vid}\",\"value\":{{\"{key}\":{value}}}}}")
    };
    let from = match spec.from {
        view::From::FrontRight => "front_right",
        view::From::FrontLeft => "front_left",
        view::From::BackRight => "back_right",
        view::From::BackLeft => "back_left",
    };
    for h in hidden {
        let comp = scene.find(&h.id);
        let node = comp.map(|c| c.node);
        let flip = comp.is_some_and(|c| c.built.nail_flip);
        let pattern = node.and_then(|n| n.get("pattern")).and_then(Value::str).unwrap_or("face");
        let members: Vec<&str> = node
            .and_then(|n| n.get("members"))
            .and_then(Value::arr)
            .map_or(Vec::new(), |a| a.iter().filter_map(Value::str).collect());
        let comp_op = |key: &str, value: &str| {
            format!("{{\"op\":\"update\",\"path\":\"components/{}\",\"value\":{{\"{key}\":{value}}}}}", h.id)
        };
        let mut fixes: Vec<String> = Vec::new();
        let mut push = |f: String| {
            if !fixes.contains(&f) {
                fixes.push(f);
            }
        };
        let mut why: Vec<String> = Vec::new();
        for r in &h.why {
            if let Some(x) = &r.against {
                let head = format!("the heads on the {} face of '{}' are covered by '", r.face, r.on);
                match why.iter_mut().find(|w| w.starts_with(&head)) {
                    Some(w) => {
                        if !w.contains(&format!("'{x}'")) {
                            w.push_str(&format!(" and '{x}'"));
                        }
                    }
                    None => why.push(format!("{head}{x}'")),
                }
                continue;
            }
            match &r.under {
                None => {
                    why.push(format!(
                        "the heads on the {} face of '{}' are turned away from this view (from {from}{})",
                        r.face,
                        r.on,
                        if r.face == "bottom" { "; an iso looks from above" } else { "" }
                    ));
                    let opposite = match r.face {
                        "left" => "right",
                        "right" => "left",
                        "front" => "back",
                        "back" => "front",
                        "top" => "bottom",
                        _ => "top",
                    };
                    if pattern == "face" && flip && members.len() >= 2 {
                        let rev: Vec<String> = members.iter().rev().map(|m| format!("\"{m}\"")).collect();
                        push(format!(
                            "drive them from the other side (heads on the far face of '{}'): {}",
                            members[members.len() - 1],
                            comp_op("members", &format!("[{}]", rev.join(",")))
                        ));
                    } else if pattern == "toenail" && !h.why.iter().any(|o| o.face == opposite && o.on == r.on) {
                        push(format!(
                            "start them on the {opposite} face: {}",
                            comp_op("faces", &format!("[\"{opposite}\"]"))
                        ));
                    }
                    let toward = match r.face {
                        "left" => Some(if from.starts_with("back") { "back_left" } else { "front_left" }),
                        "right" => Some(if from.starts_with("back") { "back_right" } else { "front_right" }),
                        "front" => Some(if from.ends_with("left") { "front_left" } else { "front_right" }),
                        "back" => Some(if from.ends_with("left") { "back_left" } else { "back_right" }),
                        _ => None,
                    };
                    if let Some(q) = toward {
                        push(format!("look from that side: {}", view_op("from", &format!("\"{q}\""))));
                    }
                }
                Some(u) => {
                    let head = format!("the heads on the {} face of '{}' are under '", r.face, r.on);
                    match why.iter_mut().find(|w| w.starts_with(&head)) {
                        Some(w) => w.push_str(&format!(", '{u}'")),
                        None => why.push(format!("{head}{u}'")),
                    }
                    let uid = u.split('#').next().unwrap_or(u);
                    if uid != r.on {
                        push(format!(
                            "leave '{uid}' out of this view: {} (add to the existing omit list)",
                            view_op("omit", &format!("[\"{uid}\"]"))
                        ));
                    }
                }
            }
        }
        let on = h.why.first().map_or("", |r| r.on.as_str());
        push(format!(
            "keep the nailing out of this view and give the schedule in a note on '{on}': {} (add to the existing omit list)",
            view_op("omit", &format!("[\"{}\"]", h.id))
        ));
        diags.add_fix(
            Level::Warning,
            "W_NAIL_HIDDEN",
            Some(&h.id),
            Some(&format!("views/{vid}")),
            format!(
                "'{}' draws none of its fasteners in view {vid}: {}",
                h.id,
                why.iter()
                    .map(|w| if w.contains(" are covered by ") {
                        format!("{w}, which lies against that face (no view can show them)")
                    } else {
                        w.clone()
                    })
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
            fixes.join("; or "),
        );
    }
}

pub fn view_title(st: &Style, spec: &ViewSpec) -> String {
    let (template, words): (&str, &[&str]) = match spec.kind {
        Kind::Plan => (&st.plan_title, &["PLAN", "PLANS"]),
        Kind::Elevation => (&st.elevation_title, &["ELEVATION", "ELEVATIONS", "ELEV."]),
        _ => return spec.title.to_string(),
    };
    let upper = spec.title.to_ascii_uppercase();
    let named = upper.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.')).any(|w| words.contains(&w));
    if named || !template.contains("{title}") {
        return spec.title.to_string();
    }
    let out = template.replace("{title}", spec.title);
    out.trim_matches(|c: char| c == ' ' || c == '-').to_string()
}

/// The pass with the automatic note sides (SPEC 30.3), or without them when only that one fits `area` at this scale.
fn sided_pass(inp: SectionInputs, spec: &ViewSpec, area: (f64, f64)) -> SecPass {
    let fits = |p: &SecPass| {
        (p.bounds.x1 - p.bounds.x0) / spec.scale <= area.0 + 1e-6
            && (p.bounds.y1 - p.bounds.y0) / spec.scale <= area.1 + 1e-6
    };
    let td = Diags::new();
    let pass = section_pass(SectionInputs { diags: &td, ..inp }, spec);
    if inp.in_layout && pass.sided && !fits(&pass) {
        let plain_diags = Diags::new();
        let plain = section_pass(SectionInputs { diags: &plain_diags, plain_sides: true, ..inp }, spec);
        if fits(&plain) {
            inp.diags.extend(plain_diags.take().into_iter().map(|mut d| {
                if d.code == "W_LEADER_HIT" && d.message.contains("crosses the cut") {
                    d.fix = d.fix.map(|f| f + "; the view then needs a smaller scale, which is why the layout did not move the note itself");
                }
                d
            }));
            return plain;
        }
    }
    inp.diags.extend(td.take());
    pass
}

fn section_pass(inp: SectionInputs, spec: &ViewSpec) -> SecPass {
    let SectionInputs { st, scene, prisms, font, doc, diags, work, keys, in_layout, plain_sides, own_list, area } = inp;
    let scale = spec.scale;
    let mut sec = Section::new(scene, spec, prisms);
    sec.build();
    fill_fault_diags(&sec.fill_faults, spec.id, diags);
    nails_hidden_diags(&sec.nails_hidden, spec, diags);
    let mut base_items = sec.finish();
    base_items.extend(sec.region_items());
    let mut env = Env::new(st, font, scene, spec, scale, spec.crop, diags, Landing::Section(&mut sec));
    env.work = Some(work);
    env.verify_fixes = !in_layout;
    env.list_height = Some((area.1 - 1.0).max(0.5));
    env.auto_side = !plain_sides;
    env.shared_keys = keys;
    env.own_list = own_list;
    env.doc = Some(doc);
    env.doc_views = doc.get("views").and_then(Value::arr).unwrap_or(&[]);
    let ann = annot::annotate(&mut env, &mut base_items);
    let unverified = env.unverified;
    let sided = env.sided;
    let mut all: Vec<Item> = base_items;
    all.extend(ann);
    let mut tcrop = spec.crop;
    let ab = annot::items_box(font, &all);
    if !ab.is_empty() && ab.y0 < tcrop.y0 {
        tcrop.y0 = ab.y0;
    }
    let scale_text = units::scale_label(if spec.scale == 0.0 || spec.members.none { 0.0 } else { scale });
    let shown_title = view_title(st, spec);
    let info = SheetInfo {
        number: &spec.number,
        title: &shown_title,
        scale_text: &scale_text,
        sheet: meta_string(doc, "sheet"),
        unverified,
        wrap_w: if in_layout {
            title_wrap(ab, spec.crop, scale)
        } else {
            sheet_title_wrap(ab, spec.crop, scale, area.0)
        },
    };
    let mut detail = annot::items_box(font, &all);
    detail.add_box(spec.crop);
    let title_from = all.len();
    annot::title_items(&mut env, &info, tcrop, &mut all);
    let fit = FitInfo { ann: env.ann_boxes.clone(), title: annot::items_box(font, &all[title_from..]) };
    if env.unknown_glyph {
        diags.add(Level::Info, "I_GLYPH", Some(spec.id), None, GLYPH_INFO.to_string());
    }
    let mut bounds = annot::items_box(font, &all);
    bounds.add_box(spec.crop);
    let keyed = core::mem::take(&mut env.keyed_out);
    let unverified_count = env.unverified_count;
    let notes_meta = core::mem::take(&mut env.notes_meta);
    let dims_meta = core::mem::take(&mut env.dims_meta);
    SecPass { items: all, bounds, detail, fit, unverified, unverified_count, notes_meta, dims_meta, keyed, sided }
}

fn schedule_pass(inp: SectionInputs, spec: &ViewSpec) -> SecPass {
    let SectionInputs { st, scene, font, doc, diags, work, keys, in_layout, own_list, area, .. } = inp;
    let mut sec = Section::new(scene, spec, &[]);
    let origin = Box { x0: 0.0, y0: 0.0, x1: 0.0, y1: 0.0 };
    let mut env = Env::new(st, font, scene, spec, 1.0, origin, diags, Landing::Section(&mut sec));
    env.work = Some(work);
    env.verify_fixes = !in_layout;
    env.list_height = Some((area.1 - 1.0).max(0.5));
    env.shared_keys = keys;
    env.own_list = own_list;
    env.doc = Some(doc);
    env.doc_views = doc.get("views").and_then(Value::arr).unwrap_or(&[]);
    let mut all = annot::annotate(&mut env, &mut []);
    let unverified = env.unverified;
    let mut detail = annot::items_box(font, &all);
    if detail.is_empty() {
        detail = origin;
    }
    let scale_text = units::scale_label(0.0);
    let info = SheetInfo {
        number: &spec.number,
        title: spec.title,
        scale_text: &scale_text,
        sheet: meta_string(doc, "sheet"),
        unverified,
        wrap_w: if in_layout { title_wrap(detail, detail, 1.0) } else { (area.0 - 0.775).max(0.5) },
    };
    let title_from = all.len();
    annot::title_items(&mut env, &info, detail, &mut all);
    let fit = FitInfo { ann: env.ann_boxes.clone(), title: annot::items_box(font, &all[title_from..]) };
    if env.unknown_glyph {
        diags.add(Level::Info, "I_GLYPH", Some(spec.id), None, GLYPH_INFO.to_string());
    }
    let mut bounds = annot::items_box(font, &all);
    bounds.add_box(detail);
    let keyed = core::mem::take(&mut env.keyed_out);
    let unverified_count = env.unverified_count;
    let notes_meta = core::mem::take(&mut env.notes_meta);
    let dims_meta = core::mem::take(&mut env.dims_meta);
    SecPass {
        items: all,
        bounds,
        detail,
        fit,
        unverified,
        unverified_count,
        notes_meta,
        dims_meta,
        keyed,
        sided: false,
    }
}

pub fn auto_crop(prisms: &[Prism], cut_z: f64) -> Box {
    let mut solid = Box::default();
    let mut any = Box::default();
    for p in prisms {
        let is_cut = p.z0 < cut_z - 1e-9 && p.z1 > cut_z + 1e-9;
        if !is_cut && p.z1 > cut_z + 1e-9 {
            continue;
        }
        let mut b = Box::default();
        for l in &p.loops {
            b.add_box(geom::points_box(l));
        }
        b.add_box(geom::points_box(&p.line_pts));
        b.add_box(geom::points_box(&p.centerline));
        if b.is_empty() {
            continue;
        }
        any.add_box(b);
        if p.role != Role::Soil {
            solid.add_box(b);
        }
    }
    let mut b = if solid.is_empty() { any } else { solid };
    if b.is_empty() {
        b = Box { x0: -6.0, y0: -6.0, x1: 6.0, y1: 6.0 };
    }
    let m = 6.0;
    Box { x0: b.x0 - m, y0: b.y0 - m, x1: b.x1 + m, y1: b.y1 + m }
}

fn annotated_ids<'a>(spec: &ViewSpec<'a>) -> Vec<&'a str> {
    fn walk<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
        match v {
            Value::String(s) => {
                let id = s.find(['@', '.', '#']).map_or(s.as_str(), |k| &s[..k]);
                if !id.is_empty() && !out.contains(&id) {
                    out.push(id);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            Value::Object(m) => m.iter().filter(|e| e.key != "text" && e.key != "id").for_each(|e| walk(&e.value, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for an in spec.annotations {
        walk(an, &mut out);
    }
    out
}

fn crop_culprits(scene: &Scene, prisms: &[Prism], spec: &ViewSpec, crop: Box) -> Option<(String, String)> {
    let cut_z = spec.cut_z;
    let view_id = spec.id;
    let mut boxes: Vec<(u32, Box)> = Vec::new();
    for p in prisms {
        let is_cut = p.z0 < cut_z - 1e-9 && p.z1 > cut_z + 1e-9;
        if (!is_cut && p.z1 > cut_z + 1e-9) || p.role == Role::Soil {
            continue;
        }
        let mut b = Box::default();
        for l in &p.loops {
            b.add_box(geom::points_box(l));
        }
        b.add_box(geom::points_box(&p.line_pts));
        b.add_box(geom::points_box(&p.centerline));
        if b.is_empty() {
            continue;
        }
        match boxes.iter_mut().find(|(c, _)| *c == p.comp) {
            Some((_, cb)) => cb.add_box(b),
            None => boxes.push((p.comp, b)),
        }
    }
    let name = |c: u32| scene.comps.get(c as usize).map_or("?", |cc| cc.id.as_str());
    let named = annotated_ids(spec);
    let ids_text = |cs: &[u32]| {
        let mut v: Vec<String> = cs.iter().take(8).map(|&c| format!("'{}'", name(c))).collect();
        if cs.len() > 8 {
            v.push(format!("{} more", cs.len() - 8));
        }
        v.join(", ")
    };
    for on_x in [true, false] {
        let span = |b: &Box| if on_x { (b.x0, b.x1) } else { (b.y0, b.y1) };
        let gap_min = 24.0;
        let mut order: Vec<usize> = (0..boxes.len()).collect();
        crate::sort::stable(&mut order, |&a, &b| span(&boxes[a].1).0 < span(&boxes[b].1).0);
        let mut groups: Vec<(Vec<u32>, f64, f64)> = Vec::new();
        for &i in &order {
            let (c, b) = boxes[i];
            let (lo, hi) = span(&b);
            match groups.last_mut() {
                Some(g) if lo <= g.2 + gap_min => {
                    g.0.push(c);
                    g.2 = g.2.max(hi);
                }
                _ => groups.push((alloc::vec![c], lo, hi)),
            }
        }
        if groups.len() < 2 {
            continue;
        }
        let rank = |g: &(Vec<u32>, f64, f64)| (g.0.iter().filter(|&&c| named.contains(&name(c))).count(), g.0.len());
        let main = (0..groups.len()).fold(0, |m, k| if rank(&groups[k]) > rank(&groups[m]) { k } else { m });
        let mut stray: Vec<u32> = Vec::new();
        for (k, g) in groups.iter().enumerate() {
            if k != main {
                stray.extend(&g.0);
            }
        }
        stray.sort_unstable();
        let axis = if on_x { "x" } else { "y" };
        let (m0, m1) = (groups[main].1, groups[main].2);
        let mut quoted: Vec<String> = spec.members.omit.iter().map(|o| format!("\"{o}\"")).collect();
        quoted.extend(stray.iter().map(|&c| format!("\"{}\"", name(c))));
        let msg = format!(
            " The auto crop spans {axis} {}..{} because {} lie apart from the main group of components ({axis} {}..{}).",
            units::fmt_ft_in(if on_x { crop.x0 } else { crop.y0 }),
            units::fmt_ft_in(if on_x { crop.x1 } else { crop.y1 }),
            ids_text(&stray),
            units::fmt_ft_in(m0),
            units::fmt_ft_in(m1)
        );
        let fix = format!(
            "if view {view_id} should not draw them (another scenario), add them to its omit: {{\"op\":\"update\",\"path\":\"views/{view_id}\",\"value\":{{\"omit\":[{}]}}}}; otherwise set an explicit crop",
            quoted.join(", ")
        );
        return Some((msg, fix));
    }
    if boxes.is_empty() {
        return None;
    }
    let mut edges: Vec<String> = Vec::new();
    for (side, pick) in [("left", 0u8), ("right", 1), ("bottom", 2), ("top", 3)] {
        let val = |b: &Box| match pick {
            0 => -b.x0,
            1 => b.x1,
            2 => -b.y0,
            _ => b.y1,
        };
        let best = boxes.iter().map(|(_, b)| val(b)).fold(f64::NEG_INFINITY, f64::max);
        let at: Vec<u32> = boxes.iter().filter(|(_, b)| val(b) >= best - 1e-6).map(|(c, _)| *c).collect();
        edges.push(format!("{side} {}", ids_text(&at)));
    }
    Some((format!(" The auto crop (components + 6\") is set by: {}.", edges.join("; ")), String::new()))
}

struct SecResolved {
    scale: f64,
    crop: Box,
    scale_text: String,
    pass: SecPass,
}

fn ref_crop(inp: SectionInputs, spec: &ViewSpec) -> Box {
    let mut probe = spec.clone();
    probe.crop = Box { x0: 0.0, y0: 0.0, x1: 0.0, y1: 0.0 };
    if !probe.has_scale {
        probe.scale = 12.0;
    }
    let td = Diags::new();
    let pass = section_pass(SectionInputs { diags: &td, ..inp }, &probe);
    let ids: Vec<&str> = spec.annotations.iter().filter_map(|an| an.get("id").and_then(Value::str)).collect();
    let mut b = Box::default();
    for it in pass.items.iter().filter(|it| ids.contains(&it.src())) {
        b.add_box(annot::items_box(inp.font, core::slice::from_ref(it)));
    }
    if b.is_empty() {
        return probe.crop;
    }
    let (cx, cy) = ((b.x0 + b.x1) * 0.5, (b.y0 + b.y1) * 0.5);
    Box { x0: cx, y0: cy, x1: cx, y1: cy }
}

fn resolve_section(inp: SectionInputs, spec: &ViewSpec) -> SecResolved {
    let SectionInputs { prisms, diags, .. } = inp;
    let mut rs = spec.clone();
    if !spec.has_crop {
        rs.crop = if spec.members.none { ref_crop(inp, spec) } else { auto_crop(prisms, spec.cut_z) };
    }
    if spec.has_scale {
        let pass = sided_pass(inp, &rs, inp.area);
        return SecResolved { scale: rs.scale, crop: rs.crop, scale_text: rs.scale_text.to_string(), pass };
    }
    let (aw, ah) = inp.area;
    let mut last: Option<SecResolved> = None;
    let mut last_diags: Vec<Diag> = Vec::new();
    for (k, &sc) in STANDARD_SCALES.iter().enumerate() {
        let is_last = k + 1 == STANDARD_SCALES.len();
        if !is_last && (rs.crop.width() / sc > aw + 1e-6 || rs.crop.height() / sc > ah + 1e-6) {
            continue;
        }
        rs.scale = sc;
        let td = Diags::new();
        let trial_work = Work::new(DEFAULT_WORK_LIMIT);
        let pass = sided_pass(SectionInputs { diags: &td, work: &trial_work, ..inp }, &rs, (aw, ah));
        last_diags = td.take();
        let pw = (pass.bounds.x1 - pass.bounds.x0) / sc;
        let ph = (pass.bounds.y1 - pass.bounds.y0) / sc;
        let fits = pw <= aw + 1e-6 && ph <= ah + 1e-6;
        last = Some(SecResolved { scale: sc, crop: rs.crop, scale_text: units::scale_label(sc), pass });
        if fits {
            break;
        }
    }
    diags.extend(last_diags);
    if let Some(r) = last {
        r
    } else {
        let pass = sided_pass(inp, &rs, inp.area);
        SecResolved { scale: rs.scale, crop: rs.crop, scale_text: rs.scale_text.to_string(), pass }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Resolved {
    pub crop: Box,
    pub scale: f64,
}

pub fn resolve_spec(doc: &Value, st: &Style, scene: &Scene, spec: &ViewSpec) -> Resolved {
    let same = Resolved { crop: spec.crop, scale: spec.scale };
    if !spec.kind.is_flat() || (spec.has_crop && spec.has_scale) {
        return same;
    }
    build_from_scene(doc, st, scene, spec, &Diags::new()).map_or(same, |d| Resolved { crop: d.crop, scale: d.scale })
}

pub struct FlatView<'a> {
    pub scene: Option<Scene<'a>>,
    pub prisms: Vec<Prism>,
    pub spec: ViewSpec<'a>,
    pub own_cells: Vec<plan::OwnCells>,
}

pub fn flat_view<'a>(scene: &Scene<'a>, spec: &ViewSpec<'a>) -> FlatView<'a> {
    let prisms = compile::view_prisms(scene, &spec.members);
    let mut fs = spec.clone();
    match spec.kind {
        Kind::Plan => {
            let cut = spec.cut_y.unwrap_or_else(|| plan::default_cut_y(&prisms));
            fs.cut_z = cut;
            let (prisms, own_cells) = plan::prisms(scene, &prisms, cut);
            FlatView { prisms, scene: Some(plan::scene(scene)), spec: fs, own_cells }
        }
        Kind::Elevation => {
            fs.cut_z = f64::INFINITY;
            let prisms = plan::footprints_in_section(plan::xz_bars_in_section(prisms, fs.cut_z), fs.cut_z);
            FlatView { scene: None, prisms, spec: fs, own_cells: Vec::new() }
        }
        _ => {
            let prisms = plan::footprints_in_section(plan::xz_bars_in_section(prisms, fs.cut_z), fs.cut_z);
            FlatView { scene: None, prisms, spec: fs, own_cells: Vec::new() }
        }
    }
}

pub fn build<'a>(doc: &Value, st: &'a Style, view_id: &str, diags: &Diags) -> Option<Drawing<'a>> {
    let Some(vnode) = view::find_view(doc, view_id) else {
        let ids = view::view_ids(doc);
        diags.add(
            Level::Error,
            "E_REF_UNKNOWN",
            Some(view_id),
            Some("views"),
            format!("no view with id '{view_id}'. Views: {}", scene::join_ids(&ids)),
        );
        return None;
    };
    let idx = doc
        .get("views")
        .and_then(Value::arr)
        .and_then(|vs| vs.iter().rposition(|v| v.get("id").and_then(Value::str) == Some(view_id)))
        .unwrap_or(0);
    let spec = crate::layout::view_spec(doc, vnode, idx, diags)?;
    let scene = compile::compile(doc, st, diags);
    build_from_scene(doc, st, &scene, &spec, diags)
}

pub fn build_from_scene<'a>(
    doc: &Value,
    st: &'a Style,
    scene: &Scene,
    spec: &ViewSpec,
    diags: &Diags,
) -> Option<Drawing<'a>> {
    let sheets = match spec.sheet {
        Some(size) => alloc::vec![size],
        None => {
            let first = (st.sheet_w_in, st.sheet_h_in);
            let mut sizes = alloc::vec![first];
            sizes.extend(
                crate::layout::SHEETS
                    .iter()
                    .filter(|&&(w, h, _)| w >= first.0 && h >= first.1 && (w, h) != first)
                    .map(|&(w, h, _)| (w, h)),
            );
            sizes
        }
    };
    let mut picked = None;
    for (w, h) in sheets {
        let area = fit_area_of(st, w, h);
        let td = Diags::new();
        let opts = ViewOpts { fit: Some(area), trial: true, ..ViewOpts::default() };
        let d = build_with(doc, st, scene, spec, &td, opts)?;
        let fits = (d.bounds[2] - d.bounds[0]) / d.scale <= area.0 + 1e-6
            && (d.bounds[3] - d.bounds[1]) / d.scale <= area.1 + 1e-6;
        let reached = spec.has_scale || !spec.kind.is_flat() || d.scale <= 12.0;
        let better = picked.as_ref().is_none_or(|(_, _, _, old_fit, old_scale): &(f64, f64, ViewOpts, bool, f64)| {
            !fits && !old_fit || fits && (!old_fit || d.scale < *old_scale)
        });
        if better {
            picked = Some((w, h, opts, fits, d.scale));
        }
        if fits && reached {
            break;
        }
    }
    let (w, h, opts, _, _) = picked?;
    let mut d = build_with(doc, st, scene, spec, diags, ViewOpts { trial: false, ..opts })?;
    d.sheet_size = Some((w, h));
    if (w, h) != (st.sheet_w_in, st.sheet_h_in) {
        diags.add_fix(
            Level::Info,
            "I_VIEW_SHEET",
            Some(spec.id),
            Some(&format!("views/{}/sheet", spec.id)),
            format!(
                "single-view sheet {}: {} x {} paper inches at {}; fitted with the notes, tables and wrapped title",
                spec.id,
                fmt_num(w),
                fmt_num(h),
                d.scale_label
            ),
            format!(
                "keep this paper size: {{\"op\":\"update\",\"path\":\"views/{}\",\"value\":{{\"sheet\":[{},{}]}}}}",
                spec.id,
                fmt_num(w),
                fmt_num(h)
            ),
        );
        d.diagnostics = diags.to_vec();
    }
    Some(d)
}

pub fn build_with<'a>(
    doc: &Value,
    st: &'a Style,
    scene: &Scene,
    spec: &ViewSpec,
    diags: &Diags,
    opts: ViewOpts,
) -> Option<Drawing<'a>> {
    let view_id = spec.id;
    let sheet_keys =
        if opts.in_layout || opts.keys.is_some() { None } else { crate::layout::sheet_keys(doc, st, view_id) };
    let opts = match &sheet_keys {
        Some(k) => ViewOpts { keys: Some(k), own_list: true, ..opts },
        None => opts,
    };
    let fv = flat_view(scene, spec);
    own_cells_diags(scene, &fv.own_cells, view_id, diags);
    let scene = fv.scene.as_ref().unwrap_or(scene);
    let prisms = &fv.prisms;
    let work = Work::new(DEFAULT_WORK_LIMIT);
    let font = font::for_style(st);
    let font = &font;
    let items: Vec<Item>;
    let mut scale: f64;
    let bounds: Box;
    let unverified: bool;
    let unverified_count: u32;
    let notes_meta: Vec<NoteMeta>;
    let dims_meta: Vec<DimMeta>;
    let crop_out: Box;
    let detail: Box;
    let fit: FitInfo;
    let keyed: Vec<KeyedEntry>;
    let scale_text: String;
    if spec.kind == Kind::Schedule {
        let pass = schedule_pass(
            SectionInputs {
                st,
                scene,
                prisms,
                font,
                doc,
                diags,
                work: &work,
                keys: opts.keys,
                in_layout: opts.in_layout,
                plain_sides: false,
                own_list: opts.own_list,
                area: opts.fit.unwrap_or_else(|| fit_area(st)),
            },
            spec,
        );
        keyed = pass.keyed;
        scale = 1.0;
        scale_text = units::scale_label(0.0);
        crop_out = pass.detail;
        unverified = pass.unverified;
        unverified_count = pass.unverified_count;
        notes_meta = pass.notes_meta;
        dims_meta = pass.dims_meta;
        items = pass.items;
        bounds = pass.bounds;
        detail = pass.detail;
        fit = pass.fit;
    } else if spec.kind.is_flat() {
        let rs = resolve_section(
            SectionInputs {
                st,
                scene,
                prisms,
                font,
                doc,
                diags,
                work: &work,
                keys: opts.keys,
                in_layout: opts.in_layout,
                plain_sides: false,
                own_list: opts.own_list,
                area: opts.fit.unwrap_or_else(|| fit_area(st)),
            },
            &fv.spec,
        );
        scale = rs.scale;
        crop_out = rs.crop;
        scale_text = rs.scale_text;
        let pass = rs.pass;
        unverified = pass.unverified;
        unverified_count = pass.unverified_count;
        notes_meta = pass.notes_meta;
        dims_meta = pass.dims_meta;
        items = pass.items;
        bounds = pass.bounds;
        detail = pass.detail;
        fit = pass.fit;
        keyed = pass.keyed;
    } else {
        scale_text = spec.scale_text.to_string();
        let mut trial = 0usize;
        let mut fitted = 0.0;
        let mut need = 0.0f64;
        loop {
            let tdiags = Diags::new();
            let mut iso = Iso::default();
            let factor = match opts.iso_factor {
                Some(f) => f,
                None if trial == 0 => 0.0,
                None => (fitted + 0.5 * trial as f64).max(need),
            };
            let res = iso::build(&mut iso, scene, spec, st, factor);
            iso_nails_hidden_diags(&iso.nails_hidden, scene, spec, &tdiags);
            if trial == 0 {
                fitted = res.scale;
            }
            scale = res.scale;
            let mut res = res;
            let regions = iso.region_items();
            let mut env = Env::new(st, font, scene, spec, scale, res.crop, &tdiags, Landing::Iso(&iso));
            env.work = Some(&work);
            env.verify_fixes = !opts.in_layout;
            let area = opts.fit.unwrap_or_else(|| fit_area(st));
            env.list_height = Some((area.1 - 1.0).max(0.5));
            env.shared_keys = opts.keys;
            env.own_list = opts.own_list;
            env.doc = Some(doc);
            env.doc_views = doc.get("views").and_then(Value::arr).unwrap_or(&[]);
            let ann = annot::annotate(&mut env, &mut res.items);
            let un = env.unverified;
            let mut all: Vec<Item> = res.items;
            all.extend(regions);
            all.extend(ann);
            let mut tcrop = res.crop;
            let ab = annot::items_box(font, &all);
            if !ab.is_empty() && ab.y0 < tcrop.y0 {
                tcrop.y0 = ab.y0;
            }
            let label = units::scale_label(if spec.scale == 0.0 { 0.0 } else { scale });
            let shown_title = view_title(st, spec);
            let info = SheetInfo {
                number: &spec.number,
                title: &shown_title,
                scale_text: &label,
                sheet: meta_string(doc, "sheet"),
                unverified: un,
                wrap_w: if opts.in_layout {
                    title_wrap(ab, res.crop, scale)
                } else {
                    sheet_title_wrap(ab, res.crop, scale, area.0)
                },
            };
            let mut det = annot::items_box(font, &all);
            det.add_box(res.crop);
            let title_from = all.len();
            annot::title_items(&mut env, &info, tcrop, &mut all);
            let fit_t = FitInfo { ann: env.ann_boxes.clone(), title: annot::items_box(font, &all[title_from..]) };
            let kd = core::mem::take(&mut env.keyed_out);
            if env.unknown_glyph {
                tdiags.add(Level::Info, "I_GLYPH", Some(view_id), None, GLYPH_INFO.to_string());
            }
            let mut b = annot::items_box(font, &all);
            b.add_box(res.crop);
            let pw = (b.x1 - b.x0) / scale;
            let ph = (b.y1 - b.y0) / scale;
            let (aw, ah) = opts.fit.unwrap_or_else(|| fit_area(st));
            let fits = pw <= aw + 1e-6 && ph <= ah + 1e-6;
            if !fits {
                let (gw, gh) = (res.crop.width(), res.crop.height());
                let (room_w, room_h) = (aw - (pw - gw / scale), ah - (ph - gh / scale));
                if room_w > 0.5 && room_h > 0.5 {
                    need = (gw / room_w).max(gh / room_h);
                }
            }
            if fits || spec.scale != 0.0 || opts.iso_factor.is_some() || trial >= 16 {
                diags.extend(tdiags.take());
                items = all;
                bounds = b;
                unverified = un;
                unverified_count = env.unverified_count;
                notes_meta = core::mem::take(&mut env.notes_meta);
                dims_meta = core::mem::take(&mut env.dims_meta);
                crop_out = res.crop;
                detail = det;
                fit = fit_t;
                keyed = kd;
                break;
            }
            trial += 1;
        }
    }
    {
        let pw = (bounds.x1 - bounds.x0) / scale;
        let ph = (bounds.y1 - bounds.y0) / scale;
        let (aw, ah) = opts.fit.unwrap_or_else(|| fit_area(st));
        let checked = !opts.in_layout && !opts.trial;
        if checked && (pw > aw + 1e-6 || ph > ah + 1e-6) {
            let culprits = if spec.kind.is_flat() && !spec.has_crop {
                crop_culprits(scene, prisms, &fv.spec, crop_out)
            } else {
                None
            };
            if spec.kind == Kind::Schedule {
                schedule_fit(st, spec, (pw, ph), (aw, ah), &fit, diags);
            } else {
                let frame = Frame { scale_text: &scale_text, scale, crop: crop_out, bounds, aw, ah };
                view_fit(st, spec, &frame, &fit, culprits, diags);
            }
        }
    }
    let layers = collect_layers(&items, st);
    let label = units::scale_label(if spec.scale == 0.0 || spec.members.none { 0.0 } else { scale });
    let mut d = Drawing::new(
        doc.get("id").and_then(Value::str).unwrap_or("").to_string(),
        spec.id.to_string(),
        spec.kind,
        scale,
        [bounds.x0, bounds.y0, bounds.x1, bounds.y1],
        st,
    );
    d.items = items;
    d.layers = layers;
    d.diagnostics = diags.to_vec();
    d.number = spec.number.clone();
    d.title = view_title(st, spec);
    d.scale_label = label;
    d.sheet_no = meta_string(doc, "sheet").to_string();
    d.date = meta_string(doc, "date").to_string();
    d.code_basis = code_basis(doc, st);
    d.crop = crop_out;
    d.detail_bounds = detail;
    d.has_unverified = unverified;
    d.unverified_count = unverified_count;
    d.notes_meta = notes_meta;
    d.dims_meta = dims_meta;
    d.author = meta_string(doc, "author").to_string();
    d.project = meta_string(doc, "project").to_string();
    d.doc_title = doc.get("title").and_then(Value::str).unwrap_or("").to_string();
    d.keyed = keyed;
    Some(d)
}
