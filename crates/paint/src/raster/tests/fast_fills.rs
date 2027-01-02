//! The fast fills (`raster/solid.rs`, `raster/rounded.rs`) and the composite
//! of a layer with an opacity (`raster/composite.rs`) against tiny-skia's,
//! through the rasterizer: random boxes, radii, colors, clips, opacity
//! groups, scales and scroll offsets, over opaque and translucent pixels
//! (M30 step 8a). The cases `FAST_FILL_CASES` and `FAST_FILL_SEED` run more.

use super::*;
use crate::raster::solid::GENERAL_FILLS_ONLY;
use swb_style::BorderStyle;

struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % u64::from(n.max(1))) as u32
    }

    /// A length in `0..max`, whole for two of three.
    fn length(&mut self, max: f32) -> f32 {
        let v = self.below(1 << 16) as f32 / 65536.0 * max;
        if self.below(3) < 2 { v.round() } else { v }
    }

    fn color(&mut self) -> Rgba {
        let alpha = match self.below(3) {
            0 => 255,
            _ => self.below(256) as u8,
        };
        let mut c = || self.below(256) as u8;
        Rgba::new(c(), c(), c(), alpha)
    }

    /// A box around a target of `size` px, sometimes much larger than it.
    fn rect(&mut self, size: f32) -> Rect {
        let most = if self.below(5) == 0 { 12_000.0 } else { size };
        Rect::new(
            self.length(size * 1.4) - size * 0.4,
            self.length(size * 1.4) - size * 0.4,
            self.length(most),
            self.length(most),
        )
    }

    /// Corner radii that fit a box: all equal (also half a side), or each
    /// its own, with square and degenerate corners.
    fn radii(&mut self, r: &Rect) -> Radii {
        let half = r.width.min(r.height) / 2.0;
        let most = half.min([3.0, 12.0, 40.0, 1e4][self.below(4) as usize]);
        match self.below(4) {
            0 => [(0.0, 0.0); 4],
            1 => [(half, half); 4],
            2 => {
                let v = self.length(most).min(half);
                [(v, v); 4]
            }
            _ => std::array::from_fn(|_| match self.below(5) {
                0 => (0.0, 0.0),
                1 => (self.length(most).min(half), 0.0),
                _ => (self.length(most).min(half), self.length(most).min(half)),
            }),
        }
    }
}

/// A list of boxes in clips and opacity groups.
fn random_items(dice: &mut Dice, size: f32) -> Vec<DisplayItem> {
    use BorderStyle::{Dashed, Double, Groove, Inset, Solid};
    let mut items = Vec::new();
    let mut open = Vec::new();
    for _ in 0..=dice.below(5) {
        match dice.below(4) {
            0 => {
                items.push(DisplayItem::PushClip(dice.rect(size)));
                open.push(DisplayItem::PopClip);
            }
            1 => {
                items.push(DisplayItem::PushOpacity {
                    opacity: dice.below(1001) as f32 / 1000.0,
                    blend: MixBlendMode::Normal,
                    bounds: dice.rect(size),
                    fixed_bounds: None,
                    escapes_clips: false,
                });
                open.push(DisplayItem::PopOpacity);
            }
            _ => {}
        }
        let rect = dice.rect(size);
        let radii = dice.radii(&rect);
        let color = dice.color();
        items.push(if dice.below(3) == 0 {
            // Mostly the widths of pages. The sides of a box fit into it.
            let same = dice.below(2) == 0;
            let first = [1, 1, 2, 3, 8, 30][dice.below(6) as usize] as f32;
            let widths: [f32; 4] = std::array::from_fn(|side| {
                let size = if side % 2 == 0 {
                    rect.height
                } else {
                    rect.width
                };
                let width = if same { first } else { dice.below(7) as f32 };
                width.min((size / 2.0).floor())
            });
            let uniform = dice.below(2) == 0;
            let style = [Solid, Double][dice.below(2) as usize];
            let mut styles = [style; 4];
            let mut colors = [color; 4];
            if !uniform {
                let all = [
                    Solid,
                    Solid,
                    Solid,
                    Solid,
                    Dashed,
                    BorderStyle::None,
                    Groove,
                    Inset,
                ];
                styles = styles.map(|_| all[dice.below(8) as usize]);
                colors = colors.map(|c| match dice.below(4) {
                    0 => c,
                    1 => Rgba::TRANSPARENT,
                    _ => dice.color(),
                });
            }
            DisplayItem::Border {
                rect,
                widths,
                colors,
                styles,
                radii,
            }
        } else {
            DisplayItem::Rect { rect, radii, color }
        });
    }
    items.extend(open.into_iter().rev());
    items
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

#[test]
fn random_fills_equal_tiny_skias() {
    let mut dice = Dice(number("FAST_FILL_SEED", 0x3c6e_f372_fe94_f82a));
    for case in 0..number("FAST_FILL_CASES", 3_000) {
        // A few targets are longer than the parts that tiny-skia draws a
        // large surface in.
        let (width, height) = match dice.below(400) {
            0 => (9_000, 40),
            1 => (40, 16_384),
            2 => (300, 1),
            _ => (20 + dice.below(200), 20 + dice.below(200)),
        };
        let scale = [1.0, 1.0, 1.25, 1.5, 2.0][dice.below(5) as usize];
        let size = width.max(height) as f32 / scale;
        let list = DisplayList {
            items: random_items(&mut dice, size),
        };
        let scroll = Point::new(0.0, dice.below(300) as f32 / scale);
        let params = RasterParams {
            scroll,
            viewport_scroll: scroll,
            scale,
        };
        let mut backdrop = Pixmap::new(width, height).unwrap();
        let kind = dice.below(3);
        for (i, px) in backdrop
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            let a = [0, 255, (i * 31 % 256) as u8][kind as usize];
            let c = |v: usize| (v % 256) as u8 % a.max(1);
            *px = if a == 0 {
                [0; 4]
            } else {
                [c(i * 7), c(i * 3), a / 2, a]
            };
        }
        let mut fonts = FontContext::for_tests();
        let mut draw = |general: bool| {
            GENERAL_FILLS_ONLY.with(|g| g.set(general));
            let mut target = backdrop.clone();
            rasterize(&list, &mut target, params, &mut fonts, &NoImages);
            GENERAL_FILLS_ONLY.with(|g| g.set(false));
            target
        };
        let (fast, general) = (draw(false), draw(true));
        for (i, (a, b)) in fast
            .pixels()
            .iter()
            .zip(general.pixels())
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .take(12)
        {
            eprintln!(
                "XX {} {} {a:?} {b:?} {:?}",
                i as u32 % width,
                i as u32 / width,
                backdrop.pixels()[i]
            );
        }
        assert!(
            fast.data() == general.data(),
            "case {case}, {width} x {height}, {params:?}: {list:?}"
        );
    }
}
