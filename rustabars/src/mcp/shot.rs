//! Terminal-style PNG screenshots of run output, drawn with the Hack font egui ships.

use ab_glyph::{Font, FontRef, PxScale, ScaleFont, point};
use anyhow::Result;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// The `$ command` line.
    Prompt,
    Out,
    Err,
    /// A highlighted (proving) line.
    Hit,
    /// A marker for skipped lines.
    Gap,
}

pub struct Row {
    pub kind: Kind,
    pub text: String,
}

type Rgb = [u8; 3];
const BG: Rgb = [0x1e, 0x1f, 0x24];
const BAR: Rgb = [0x2d, 0x2f, 0x36];
const TITLE: Rgb = [0xa8, 0xab, 0xb3];
const OUT: Rgb = [0xd6, 0xd8, 0xdc];
const ERR: Rgb = [0xff, 0x8a, 0x80];
const PROMPT: Rgb = [0x7e, 0xe7, 0x87];
const CMD: Rgb = [0xff, 0xff, 0xff];
const HIT_BG: Rgb = [0x5a, 0x4a, 0x10];
const HIT_FG: Rgb = [0xff, 0xe0, 0x82];
const HIT_MARK: Rgb = [0xff, 0xc1, 0x07];
const GAP: Rgb = [0x6b, 0x6f, 0x78];
const DOTS: [Rgb; 3] = [[0xff, 0x5f, 0x57], [0xfe, 0xbc, 0x2e], [0x28, 0xc8, 0x40]];

const PX: f32 = 15.0;
const PAD: usize = 14;
const BAR_H: usize = 30;
/// Most wrapped rows drawn; a longer capture is cut with a marker.
const MAX_ROWS: usize = 600;

struct Canvas {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

impl Canvas {
    fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, c: Rgb) {
        for yy in y..(y + h).min(self.h) {
            for xx in x..(x + w).min(self.w) {
                let i = (yy * self.w + xx) * 3;
                self.px[i..i + 3].copy_from_slice(&c);
            }
        }
    }

    fn blend(&mut self, x: i32, y: i32, c: Rgb, a: f32) {
        if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h {
            return;
        }
        let i = (y as usize * self.w + x as usize) * 3;
        let a = a.clamp(0.0, 1.0);
        for (p, c) in self.px[i..i + 3].iter_mut().zip(c) {
            *p = (*p as f32 * (1.0 - a) + c as f32 * a).round() as u8;
        }
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32, c: Rgb) {
        for y in (cy - r - 1.0) as i32..=(cy + r + 1.0) as i32 {
            for x in (cx - r - 1.0) as i32..=(cx + r + 1.0) as i32 {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                self.blend(x, y, c, r + 0.5 - d);
            }
        }
    }

    fn text(&mut self, font: &FontRef, x: f32, baseline: f32, s: &str, c: Rgb) {
        let sf = font.as_scaled(PxScale::from(PX));
        let adv = sf.h_advance(font.glyph_id('M'));
        for (i, ch) in s.chars().enumerate() {
            let id = font.glyph_id(ch);
            let id = if id.0 == 0 && !ch.is_whitespace() { font.glyph_id('?') } else { id };
            let g = id.with_scale_and_position(PX, point(x + i as f32 * adv, baseline));
            if let Some(o) = font.outline_glyph(g) {
                let b = o.px_bounds();
                o.draw(|gx, gy, cov| self.blend(b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32, c, cov));
            }
        }
    }
}

/// Splits `s` into rows of at most `cols` characters (at least one row).
fn wrap(s: &str, cols: usize) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return vec![String::new()];
    }
    chars.chunks(cols).map(|c| c.iter().collect()).collect()
}

/// Draws a terminal window with `title` and `rows`, wrapping at `cols` columns. Returns the
/// PNG bytes, width and height.
pub fn render(title: &str, rows: &[Row], cols: usize) -> Result<(Vec<u8>, usize, usize)> {
    let font = FontRef::try_from_slice(epaint_default_fonts::HACK_REGULAR)?;
    let sf = font.as_scaled(PxScale::from(PX));
    let adv = sf.h_advance(font.glyph_id('M'));
    let line_h = (sf.ascent() - sf.descent() + sf.line_gap()).ceil().max(PX + 3.0) as usize;

    // Lay out: (kind, text, first row of its line).
    let mut laid: Vec<(Kind, String, bool)> = Vec::new();
    for r in rows {
        let text = if r.kind == Kind::Prompt { format!("$ {}", r.text) } else { r.text.clone() };
        for (i, part) in wrap(&text, cols).into_iter().enumerate() {
            laid.push((r.kind, part, i == 0));
        }
    }
    if laid.len() > MAX_ROWS {
        let more = laid.len() - MAX_ROWS;
        laid.truncate(MAX_ROWS);
        laid.push((Kind::Gap, format!("\u{2026} {more} more rows not shown (narrow the selection)"), true));
    }
    let used = laid.iter().map(|l| l.1.chars().count()).max().unwrap_or(0).max(48).min(cols);
    let w = PAD * 2 + (used as f32 * adv).ceil() as usize + 6;
    let h = BAR_H + PAD * 2 + laid.len().max(1) * line_h;
    let mut cv = Canvas { w, h, px: vec![0; w * h * 3] };
    cv.fill(0, 0, w, h, BG);
    cv.fill(0, 0, w, BAR_H, BAR);
    for (i, c) in DOTS.iter().enumerate() {
        cv.circle(PAD as f32 + 6.0 + i as f32 * 20.0, BAR_H as f32 / 2.0, 6.0, *c);
    }
    let max_title = ((w as f32 - 2.0 * (PAD as f32 + 66.0)) / adv).max(8.0) as usize;
    let t: String = if title.chars().count() > max_title {
        title.chars().take(max_title - 1).chain(['\u{2026}']).collect()
    } else {
        title.to_string()
    };
    let tx = (w as f32 - t.chars().count() as f32 * adv) / 2.0;
    cv.text(&font, tx.max(PAD as f32 + 66.0), BAR_H as f32 / 2.0 + sf.ascent() / 2.0 - 2.0, &t, TITLE);

    let base = (sf.ascent() + (line_h as f32 - (sf.ascent() - sf.descent())) / 2.0).round();
    for (i, (kind, text, first)) in laid.iter().enumerate() {
        let y = BAR_H + PAD + i * line_h;
        let bl = y as f32 + base;
        let x = PAD as f32 + 3.0;
        match kind {
            Kind::Prompt if *first => {
                cv.text(&font, x, bl, "$", PROMPT);
                cv.text(&font, x + 2.0 * adv, bl, text.get(2..).unwrap_or(""), CMD);
            }
            Kind::Prompt => cv.text(&font, x, bl, text, CMD),
            Kind::Hit => {
                cv.fill(PAD - 4, y, w - 2 * PAD + 8, line_h, HIT_BG);
                cv.fill(PAD - 4, y, 3, line_h, HIT_MARK);
                cv.text(&font, x, bl, text, HIT_FG);
            }
            Kind::Out => cv.text(&font, x, bl, text, OUT),
            Kind::Err => cv.text(&font, x, bl, text, ERR),
            Kind::Gap => cv.text(&font, x, bl, text, GAP),
        }
    }

    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header()?;
        wr.write_image_data(&cv.px)?;
    }
    Ok((out, w, h))
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648() {
        for (i, o) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }

    #[test]
    fn renders_png_and_wraps() {
        let rows = vec![
            Row { kind: Kind::Prompt, text: "nxc smb 10.0.0.1".into() },
            Row { kind: Kind::Out, text: "x".repeat(130) },
            Row { kind: Kind::Hit, text: "signing:False".into() },
        ];
        let (png, w, h) = render("10.0.0.1 \u{2014} SMB", &rows, 60).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        assert!(w > 400 && h > BAR_H + 4 * 15, "{w}x{h}");
        assert_eq!(wrap("abcdef", 4), vec!["abcd", "ef"]);
    }
}
