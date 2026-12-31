//! Native GTA 6 Art Deco font extraction from the title's GFx font library
//! (`DefineFont3` tags).
//!
//! When the UI runtime hands over the title's font movie (`font_lib_efigs.swf` /
//! `gfxfontlib.swf`), [`take`] extracts `gta_art_deco_bold` vector outlines and
//! converts them into [`Glyph`]s in y-up em coordinates matching the host GDI
//! font loader. Key-cap labels automatically use the title's own typography when
//! available, falling back seamlessly to the host font for any missing symbol.

use std::collections::HashMap;
use std::sync::OnceLock;

use darner_formats::gfx::{Contour, Edge};

use super::{EmPoint, Glyph};

const DEFINE_FONT_3: u16 = 75;
const END: u16 = 0;
const BOLD_FACE: &str = "gta_art_deco_bold";
const EM_UNITS: f64 = 20480.0;

struct GameFont {
    glyphs: HashMap<char, Glyph>,
}

static GAME_FONT: OnceLock<GameFont> = OnceLock::new();

/// Whether the title's font has already been captured.
#[allow(dead_code)]
pub(crate) fn is_loaded() -> bool {
    GAME_FONT.get().is_some()
}

/// A glyph from the title's own Art Deco bold face, if captured and present.
#[allow(dead_code)]
pub(crate) fn glyph(character: char) -> Option<Glyph> {
    GAME_FONT.get()?.glyphs.get(&character).cloned()
}

/// Scans an uncompressed `GFX`/`FWS` movie for `gta_art_deco_bold` (`DefineFont3`)
/// and keeps its outlines for subsequent key-cap redraws.
#[allow(dead_code)]
pub(crate) fn take(movie: &[u8]) -> bool {
    if GAME_FONT.get().is_some() {
        return true;
    }
    let Some(found) = parse_font_movie(movie) else {
        return false;
    };
    let taken = GAME_FONT.set(found).is_ok();
    if taken {
        #[cfg(windows)]
        tracing::info!("prompts: captured native GTA Art Deco font for key caps");
    }
    taken
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(*bytes.get(at..)?.first_chunk()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*bytes.get(at..)?.first_chunk()?))
}

fn parse_font_movie(movie: &[u8]) -> Option<GameFont> {
    if movie.get(..3)? != b"GFX" && movie.get(..3)? != b"FWS" {
        return None;
    }
    let rect_bits = usize::from(movie.get(8)? >> 3);
    let mut at = 8 + (5 + 4 * rect_bits).div_ceil(8) + 4;
    while at + 2 <= movie.len() {
        let head = u16_at(movie, at)?;
        let code = head >> 6;
        let (body, len) = if head & 0x3F == 0x3F {
            (at.checked_add(6)?, usize::try_from(u32_at(movie, at + 2)?).ok()?)
        } else {
            (at.checked_add(2)?, usize::from(head & 0x3F))
        };
        let end = body.checked_add(len)?;
        if end > movie.len() {
            return None;
        }
        if code == DEFINE_FONT_3 {
            let tag = movie.get(body..end)?;
            let name_len = usize::from(*tag.get(4)?);
            let name = tag.get(5..5 + name_len)?;
            let name = std::str::from_utf8(name).ok()?.trim_end_matches('\0');
            if name == BOLD_FACE
                && let Some(parsed) = parse_define_font_3(tag)
            {
                return Some(parsed);
            }
        }
        if code == END {
            break;
        }
        at = end;
    }
    None
}

fn parse_define_font_3(tag: &[u8]) -> Option<GameFont> {
    let flags = *tag.get(2)?;
    let name_len = usize::from(*tag.get(4)?);
    let mut at = 5 + name_len;
    let count = usize::from(u16_at(tag, at)?);
    if count == 0 {
        return None;
    }
    at += 2;
    let table = at;
    let wide_offsets = flags & 0x08 != 0;
    let wide_codes = flags & 0x04 != 0;
    let offset = |index: usize| -> Option<usize> {
        if wide_offsets {
            usize::try_from(u32_at(tag, table.checked_add(4 * index)?)?).ok()
        } else {
            Some(usize::from(u16_at(tag, table.checked_add(2 * index)?)?))
        }
    };
    let code_table = table.checked_add(offset(count)?)?;
    let code_width = if wide_codes { 2 } else { 1 };
    let layout = code_table.checked_add(count.checked_mul(code_width)?)?;
    let mut glyphs = HashMap::with_capacity(count);
    for i in 0..count {
        let code = if wide_codes {
            u32::from(u16_at(tag, code_table + 2 * i)?)
        } else {
            u32::from(*tag.get(code_table + i)?)
        };
        let advance_units = if flags & 0x80 != 0 {
            f64::from(u16_at(tag, layout.checked_add(6 + 2 * i)?)?.cast_signed())
        } else {
            EM_UNITS * 0.6
        };
        let Some(character) = char::from_u32(code) else {
            continue;
        };
        let Some(raw) = decode_glyph_shape(tag, table.checked_add(offset(i)?)?) else {
            continue;
        };
        if raw.is_empty() || advance_units <= 0.0 {
            continue;
        }
        // Convert SWF y-down coordinates into y-up em coordinates expected by
        // `prompts::label`, orienting outer contours clockwise in y-up and
        // inner counters counter-clockwise.
        let y_up: Vec<Contour<EmPoint>> = raw
            .iter()
            .map(|c| c.map(|[x, y]| [x / EM_UNITS, -y / EM_UNITS]))
            .collect();
        let oriented = orient_y_up(y_up);
        glyphs.insert(
            character,
            Glyph {
                contours: oriented,
                advance_ems: advance_units / EM_UNITS,
            },
        );
    }
    (!glyphs.is_empty()).then_some(GameFont { glyphs })
}

struct BitReader<'a> {
    bytes: &'a [u8],
    bit: usize,
}

impl BitReader<'_> {
    fn unsigned(&mut self, count: u32) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            let byte = *self.bytes.get(self.bit / 8)?;
            value = (value << 1) | u32::from((byte >> (7 - self.bit % 8)) & 1);
            self.bit += 1;
        }
        Some(value)
    }

    fn signed(&mut self, count: u32) -> Option<i32> {
        let value = self.unsigned(count)?;
        Some(if count > 0 && value & (1 << (count - 1)) != 0 {
            (i64::from(value) - (1i64 << count)) as i32
        } else {
            value as i32
        })
    }
}

fn decode_glyph_shape(tag: &[u8], at: usize) -> Option<Vec<Contour<EmPoint>>> {
    let mut bits = BitReader {
        bytes: tag.get(at..)?,
        bit: 0,
    };
    let fill_bits = bits.unsigned(4)?;
    let line_bits = bits.unsigned(4)?;
    let mut contours: Vec<Contour<EmPoint>> = Vec::new();
    let (mut x, mut y) = (0i32, 0i32);
    let point = |x: i32, y: i32| [f64::from(x), f64::from(y)];
    loop {
        if bits.unsigned(1)? == 0 {
            let flags = bits.unsigned(5)?;
            if flags == 0 {
                break;
            }
            if flags & 1 != 0 {
                let n = bits.unsigned(5)?;
                x = bits.signed(n)?;
                y = bits.signed(n)?;
                contours.push(Contour {
                    start: point(x, y),
                    edges: Vec::new(),
                });
            }
            if flags & 2 != 0 {
                bits.unsigned(fill_bits)?;
            }
            if flags & 4 != 0 {
                bits.unsigned(fill_bits)?;
            }
            if flags & 8 != 0 {
                bits.unsigned(line_bits)?;
            }
            if flags & 16 != 0 {
                return None;
            }
            continue;
        }
        if contours.is_empty() {
            contours.push(Contour {
                start: point(x, y),
                edges: Vec::new(),
            });
        }
        let current = contours.last_mut()?;
        if bits.unsigned(1)? == 1 {
            let n = bits.unsigned(4)? + 2;
            let (dx, dy) = if bits.unsigned(1)? == 1 {
                (bits.signed(n)?, bits.signed(n)?)
            } else if bits.unsigned(1)? == 1 {
                (0, bits.signed(n)?)
            } else {
                (bits.signed(n)?, 0)
            };
            x = x.checked_add(dx)?;
            y = y.checked_add(dy)?;
            current.edges.push(Edge::Line(point(x, y)));
        } else {
            let n = bits.unsigned(4)? + 2;
            let cx = x.checked_add(bits.signed(n)?)?;
            let cy = y.checked_add(bits.signed(n)?)?;
            x = cx.checked_add(bits.signed(n)?)?;
            y = cy.checked_add(bits.signed(n)?)?;
            current.edges.push(Edge::Curve {
                control: point(cx, cy),
                to: point(x, y),
            });
        }
    }
    for contour in &mut contours {
        if contour.edges.last().map(|e| e.points()[1]) != Some(contour.start)
            && !contour.edges.is_empty()
        {
            contour.edges.push(Edge::Line(contour.start));
        }
    }
    contours.retain(|c| c.edges.len() >= 2);
    Some(contours)
}

fn vertices(contour: &Contour<EmPoint>) -> Vec<EmPoint> {
    std::iter::once(contour.start)
        .chain(contour.edges.iter().map(|e| e.points()[1]))
        .collect()
}

/// Twice the signed area in y-up coordinates: negative = clockwise, positive = counter-clockwise.
fn signed_area_y_up(pts: &[EmPoint]) -> f64 {
    pts.windows(2).map(|w| w[0][0] * w[1][1] - w[1][0] * w[0][1]).sum()
}

fn point_in_poly(pts: &[EmPoint], [x, y]: EmPoint) -> bool {
    let mut inside = false;
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if (a[1] > y) != (b[1] > y) && x < a[0] + (y - a[1]) * (b[0] - a[0]) / (b[1] - a[1]) {
            inside = !inside;
        }
    }
    inside
}

fn reversed_em(contour: &Contour<EmPoint>) -> Contour<EmPoint> {
    let mut ends = vec![contour.start];
    ends.extend(contour.edges.iter().map(|e| e.points()[1]));
    let n = contour.edges.len();
    let edges = (0..n)
        .rev()
        .map(|i| match contour.edges[i] {
            Edge::Line(_) => Edge::Line(ends[i]),
            Edge::Curve { control, .. } => Edge::Curve {
                control,
                to: ends[i],
            },
        })
        .collect();
    Contour {
        start: ends[n],
        edges,
    }
}

/// Ensures even-nesting (outer) contours run clockwise in y-up coordinates
/// (`signed_area_y_up < 0`) and odd-nesting (hole) contours run counter-clockwise,
/// matching the GDI outline convention assumed by `prompts::label`.
fn orient_y_up(contours: Vec<Contour<EmPoint>>) -> Vec<Contour<EmPoint>> {
    let rings: Vec<Vec<EmPoint>> = contours.iter().map(vertices).collect();
    contours
        .into_iter()
        .enumerate()
        .map(|(i, contour)| {
            let probe = rings[i][0];
            let depth = rings
                .iter()
                .enumerate()
                .filter(|&(j, other)| j != i && point_in_poly(other, probe))
                .count();
            let cw_y_up = signed_area_y_up(&rings[i]) < 0.0;
            if cw_y_up == (depth % 2 == 0) {
                contour
            } else {
                reversed_em(&contour)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orient_y_up_makes_outer_clockwise_and_hole_counter_clockwise() {
        let outer = Contour {
            start: [0.0, 0.0],
            edges: vec![
                Edge::Line([1.0, 0.0]),
                Edge::Line([1.0, 1.0]),
                Edge::Line([0.0, 1.0]),
                Edge::Line([0.0, 0.0]),
            ],
        };
        let hole = Contour {
            start: [0.25, 0.25],
            edges: vec![
                Edge::Line([0.25, 0.75]),
                Edge::Line([0.75, 0.75]),
                Edge::Line([0.75, 0.25]),
                Edge::Line([0.25, 0.25]),
            ],
        };
        let fixed = orient_y_up(vec![outer, hole]);
        assert!(signed_area_y_up(&vertices(&fixed[0])) < 0.0, "outer CW in y-up");
        assert!(signed_area_y_up(&vertices(&fixed[1])) > 0.0, "hole CCW in y-up");
    }

    #[test]
    fn rejects_non_gfx_or_missing_face() {
        assert!(parse_font_movie(b"not a movie").is_none());
        let empty = b"GFX\x0b\x0f\0\0\0\0\0\x1e\x01\0\0\0";
        assert!(parse_font_movie(empty).is_none());
    }
}
