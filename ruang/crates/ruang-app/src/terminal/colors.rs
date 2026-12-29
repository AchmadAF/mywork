//! The colours of terminal cells.

use gpui_kit::{Hsla, rgb};
use ruang_term::alacritty_terminal::{
    term::color::Colors,
    vte::ansi::{Color, NamedColor, Rgb},
};

const DARK: [u32; 16] = [
    0x2e3440, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xc8ccd4, 0x6b7280,
    0xf08a92, 0xb5e08f, 0xf5d58f, 0x82c4ff, 0xd99bec, 0x7bd3de, 0xffffff,
];
const LIGHT: [u32; 16] = [
    0x24292f, 0xb4232c, 0x1a7f37, 0x8a6100, 0x0a5fc2, 0x8038b8, 0x11737c, 0x6e7781, 0x57606a,
    0xc8323c, 0x22863a, 0x9a6d00, 0x1f6feb, 0x9148d1, 0x1b7f8a, 0x3b434b,
];

pub struct Palette {
    pub background: Hsla,
    foreground: Hsla,
    named: [u32; 16],
}

impl Palette {
    pub fn new(background: Hsla, foreground: Hsla, dark: bool) -> Self {
        Self { background, foreground, named: if dark { DARK } else { LIGHT } }
    }

    /// The colour to paint. `changed` holds those a program set itself.
    pub fn color(&self, color: Color, changed: &Colors, bold: bool) -> Hsla {
        match color {
            Color::Spec(color) => hsla(color),
            Color::Indexed(index) => {
                changed[usize::from(index)].map_or_else(|| self.indexed(index), hsla)
            }
            Color::Named(named) => {
                // Bold text in one of the first colours is bright by custom.
                let named = if bold && (named as usize) < 8 { named.to_bright() } else { named };
                if let Some(color) = changed[named] {
                    return hsla(color);
                }
                match named {
                    NamedColor::Background => self.background,
                    NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::Cursor => {
                        self.foreground
                    }
                    NamedColor::DimForeground => self.foreground.opacity(0.65),
                    named if (named as usize) < 16 => self.indexed(named as u8),
                    // The dim variants, in the order of the first eight.
                    named => {
                        let index = named as usize - NamedColor::DimBlack as usize;
                        self.indexed(index as u8).opacity(0.65)
                    }
                }
            }
        }
    }

    fn indexed(&self, index: u8) -> Hsla {
        rgb(match index {
            0..16 => self.named[usize::from(index)],
            index => extended(index),
        })
        .into()
    }
}

/// The colours after the first sixteen: a cube, then greys.
fn extended(index: u8) -> u32 {
    let index = u32::from(index);
    if index >= 232 {
        let grey = (index - 232) * 10 + 8;
        return grey << 16 | grey << 8 | grey;
    }
    let level = |step: u32| if step == 0 { 0 } else { step * 40 + 55 };
    let index = index - 16;
    level(index / 36) << 16 | level(index / 6 % 6) << 8 | level(index % 6)
}

fn hsla(color: Rgb) -> Hsla {
    rgb(u32::from(color.r) << 16 | u32::from(color.g) << 8 | u32::from(color.b)).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_usual_256_colours() {
        assert_eq!(extended(16), 0x000000);
        assert_eq!(extended(21), 0x0000ff);
        assert_eq!(extended(196), 0xff0000);
        assert_eq!(extended(231), 0xffffff);
        assert_eq!(extended(232), 0x080808);
        assert_eq!(extended(255), 0xeeeeee);
    }
}
