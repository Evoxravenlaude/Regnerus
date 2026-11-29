//! Picture cards, after mntin's `ui::cards`: a canvas in mntin's dark
//! palette, DejaVu text drawn with `ab_glyph`, encoded as PNG. Every card is
//! a pure function of the numbers handed to it, and every caller keeps a text
//! screen to fall back on when drawing or sending fails.
//!
//! The home card holds little: the mode, one figure (realised result in
//! that mode), and three counts. The details stay in the caption.

use ab_glyph::{Font as _, FontRef, PxScale, ScaleFont, point};
use image::{Rgba, RgbaImage};

const WIDTH: u32 = 1200;
const HEIGHT: u32 = 630;
const MARGIN: i32 = 64;

type Color = Rgba<u8>;

// mntin's palette.
const BG: Color = Rgba([14, 16, 22, 255]);
const SURFACE: Color = Rgba([22, 25, 34, 255]);
const LINE: Color = Rgba([40, 45, 60, 255]);
const TEXT: Color = Rgba([235, 237, 243, 255]);
const MUTED: Color = Rgba([139, 145, 165, 255]);
const DIM: Color = Rgba([92, 98, 118, 255]);
const ACCENT: Color = Rgba([96, 150, 255, 255]);
const GOOD: Color = Rgba([72, 199, 142, 255]);
const BAD: Color = Rgba([255, 99, 99, 255]);

static REGULAR: &[u8] = include_bytes!("../../assets/fonts/DejaVuSans.ttf");
static BOLD: &[u8] = include_bytes!("../../assets/fonts/DejaVuSans-Bold.ttf");

/// What the home card shows.
#[derive(Clone, Debug, PartialEq)]
pub struct HomeCard {
    pub live: bool,
    /// Realised result of closed copies in the mode shown, in lamports.
    pub pnl_lamports: i64,
    pub closed: usize,
    pub won: usize,
    pub following: usize,
    pub open: usize,
    pub candidates: usize,
    pub now: i64,
}

struct Canvas {
    img: RgbaImage,
    regular: FontRef<'static>,
    bold: FontRef<'static>,
}

/// How a piece of text sits on its x: from the left, centred, or from the right.
#[derive(Clone, Copy)]
enum Align {
    Left,
    Center,
    Right,
}

fn blend(under: Color, over: Color, coverage: f32) -> Color {
    let a = (coverage.clamp(0.0, 1.0) * over[3] as f32 / 255.0).clamp(0.0, 1.0);
    let mix = |u: u8, o: u8| (u as f32 + (o as f32 - u as f32) * a).round() as u8;
    Rgba([mix(under[0], over[0]), mix(under[1], over[1]), mix(under[2], over[2]), 255])
}

impl Canvas {
    fn new() -> Result<Canvas, String> {
        Ok(Canvas {
            img: RgbaImage::from_pixel(WIDTH, HEIGHT, BG),
            regular: FontRef::try_from_slice(REGULAR).map_err(|e| format!("regular font: {e}"))?,
            bold: FontRef::try_from_slice(BOLD).map_err(|e| format!("bold font: {e}"))?,
        })
    }

    fn put(&mut self, x: i32, y: i32, color: Color, coverage: f32) {
        if x >= 0 && y >= 0 && (x as u32) < WIDTH && (y as u32) < HEIGHT {
            let under = *self.img.get_pixel(x as u32, y as u32);
            self.img.put_pixel(x as u32, y as u32, blend(under, color, coverage));
        }
    }

    /// A filled rectangle with rounded corners, anti-aliased at the corners.
    fn panel(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, radius: i32, fill: Color) {
        let r = radius as f32;
        for y in y0..y1 {
            for x in x0..x1 {
                let cx = if x < x0 + radius {
                    (x0 + radius) as f32
                } else if x >= x1 - radius {
                    (x1 - radius) as f32 - 1.0
                } else {
                    x as f32 + 0.5
                };
                let cy = if y < y0 + radius {
                    (y0 + radius) as f32
                } else if y >= y1 - radius {
                    (y1 - radius) as f32 - 1.0
                } else {
                    y as f32 + 0.5
                };
                let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                let distance = (dx * dx + dy * dy).sqrt();
                let coverage = (r + 0.5 - distance).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    self.put(x, y, fill, coverage);
                }
            }
        }
    }

    fn width(&self, text: &str, size: f32, bold: bool) -> f32 {
        let font = if bold { &self.bold } else { &self.regular };
        let scaled = font.as_scaled(PxScale::from(size));
        let mut width = 0.0;
        let mut last = None;
        for c in text.chars() {
            let id = scaled.glyph_id(c);
            if let Some(prev) = last {
                width += scaled.kern(prev, id);
            }
            width += scaled.h_advance(id);
            last = Some(id);
        }
        width
    }

    /// Text with its baseline at `y`.
    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, x: i32, y: i32, text: &str, size: f32, bold: bool, color: Color, align: Align) {
        let width = self.width(text, size, bold);
        let start = match align {
            Align::Left => x as f32,
            Align::Center => x as f32 - width / 2.0,
            Align::Right => x as f32 - width,
        };
        let font = if bold { self.bold.clone() } else { self.regular.clone() };
        let scaled = font.as_scaled(PxScale::from(size));
        let mut pen = start;
        let mut last = None;
        let mut drawn = Vec::new();
        for c in text.chars() {
            let id = scaled.glyph_id(c);
            if let Some(prev) = last {
                pen += scaled.kern(prev, id);
            }
            let glyph = id.with_scale_and_position(PxScale::from(size), point(pen, y as f32));
            pen += scaled.h_advance(id);
            last = Some(id);
            if let Some(outlined) = font.outline_glyph(glyph) {
                drawn.push(outlined);
            }
        }
        for outlined in drawn {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, coverage| {
                self.put(bounds.min.x as i32 + gx as i32, bounds.min.y as i32 + gy as i32, color, coverage);
            });
        }
    }

    fn encode(self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new_with_quality(&mut out, image::codecs::png::CompressionType::Best, image::codecs::png::FilterType::Adaptive);
        image::ImageEncoder::write_image(encoder, self.img.as_raw(), WIDTH, HEIGHT, image::ExtendedColorType::Rgba8).map_err(|e| e.to_string())?;
        Ok(out)
    }
}

/// `+1.2345 SOL`, four places at most, trailing zeros dropped.
fn sol(lamports: i64) -> String {
    let sign = match lamports.signum() {
        1 => "+",
        -1 => "−",
        _ => "",
    };
    format!("{sign}{} SOL", crate::util::fmt_units(lamports.unsigned_abs(), 9, 4))
}

/// The home card's PNG bytes.
pub fn home_card(view: &HomeCard) -> Result<Vec<u8>, String> {
    let mut canvas = Canvas::new()?;
    let right = WIDTH as i32 - MARGIN;

    // Brand and mode.
    canvas.text(MARGIN, 96, "REGNERUS", 30.0, true, TEXT, Align::Left);
    let (pill, pill_color) = if view.live { ("LIVE", BAD) } else { ("PAPER", ACCENT) };
    let pill_w = canvas.width(pill, 22.0, true) as i32 + 44;
    canvas.panel(right - pill_w, 66, right, 106, 20, pill_color);
    canvas.text(right - pill_w / 2, 94, pill, 22.0, true, BG, Align::Center);
    canvas.panel(MARGIN, 128, right, 130, 0, LINE);

    // The one figure.
    let mode = if view.live { "LIVE" } else { "PAPER" };
    canvas.text(MARGIN, 192, &format!("REALISED RESULT · {mode}"), 22.0, false, MUTED, Align::Left);
    let figure_color = match view.pnl_lamports.signum() {
        1 => GOOD,
        -1 => BAD,
        _ => TEXT,
    };
    canvas.text(MARGIN, 292, &sol(view.pnl_lamports), 92.0, true, figure_color, Align::Left);
    let rate = if view.closed == 0 { String::from("no copies closed yet") } else { format!("{} closed · {:.0}% won", view.closed, view.won as f64 * 100.0 / view.closed as f64) };
    canvas.text(MARGIN, 344, &rate, 28.0, false, MUTED, Align::Left);

    // Three counts.
    let gap = 24;
    let tile_w = (right - MARGIN - 2 * gap) / 3;
    for (i, (value, label)) in [(view.following, "FOLLOWING"), (view.open, "OPEN COPIES"), (view.candidates, "CANDIDATES")].iter().enumerate() {
        let x0 = MARGIN + i as i32 * (tile_w + gap);
        canvas.panel(x0, 396, x0 + tile_w, 540, 18, SURFACE);
        canvas.text(x0 + 32, 474, &value.to_string(), 56.0, true, TEXT, Align::Left);
        canvas.text(x0 + 32, 514, label, 20.0, false, MUTED, Align::Left);
    }

    let clock = chrono::DateTime::from_timestamp(view.now, 0).map(|t| t.format("%H:%M UTC").to_string()).unwrap_or_default();
    canvas.text(right, 596, &format!("Updated {clock}"), 20.0, false, DIM, Align::Right);
    canvas.encode()
}
