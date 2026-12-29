//! The look of the app: panels of glass over a soft picture.
//!
//! The picture is the desktop's wallpaper, blurred once when the app starts.
//! Windows could blur what is behind the window itself, but only for windows
//! drawn in a way that would hide the web pages, and it would do so again at
//! every change behind them.

use std::{path::PathBuf, rc::Rc};

use gpui_kit::{
    component::{ActiveTheme as _, Theme, ThemeConfig, ThemeMode, ThemeRegistry},
    *,
};
use image::{
    DynamicImage, Frame, ImageReader, Rgb, RgbImage, Rgba as Pixel, RgbaImage,
    imageops::{self, FilterType},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backdrop {
    /// The desktop's own picture.
    #[default]
    Wallpaper,
    Aurora,
}

const NONE: &str = "#00000000";

/// The colours that differ from the ones the components come with, as
/// (light, dark).
macro_rules! colors {
    ($colors:expr, $dark:expr, $($field:ident: $light:expr, $night:expr;)*) => {
        $($colors.$field = Some(if $dark { $night } else { $light }.into());)*
    };
}

fn config(base: &ThemeConfig, dark: bool) -> ThemeConfig {
    let mut config = base.clone();
    config.name = if dark { "Kaca gelap" } else { "Kaca terang" }.into();
    config.radius = Some(8);
    config.radius_lg = Some(14);
    colors!(config.colors, dark,
        background: "#f6f8fb", "#0e1116";
        foreground: "#10151d", "#f2f5fa";
        border: "#1018281f", "#ffffff1f";
        input: "#10182838", "#ffffff33";
        ring: "#2563eb", "#5b93ff";
        caret: "#10151d", "#f2f5fa";
        muted: "#1018280f", "#ffffff14";
        muted_foreground: "#465163", "#aab5c5";
        accent: "#10182814", "#ffffff1a";
        accent_foreground: "#10151d", "#ffffff";
        primary: "#2563eb", "#2f6bea";
        primary_hover: "#1d57d6", "#2a61d8";
        primary_active: "#1a4dbf", "#2559c9";
        primary_foreground: "#ffffff", "#ffffff";
        secondary: "#10182812", "#ffffff17";
        secondary_hover: "#1018281c", "#ffffff24";
        secondary_active: "#10182826", "#ffffff2e";
        secondary_foreground: "#10151d", "#f2f5fa";
        popover: "#fbfcfef7", "#181c24f7";
        popover_foreground: "#10151d", "#f2f5fa";
        list: NONE, NONE;
        list_hover: "#10182810", "#ffffff14";
        list_active: "#2563eb24", "#4c8dff3d";
        list_active_border: "#2563eb80", "#5b93ff99";
        selection: "#2563eb40", "#4c8dff59";
        sidebar: NONE, NONE;
        sidebar_border: NONE, NONE;
        tab_bar: NONE, NONE;
        title_bar: NONE, NONE;
        title_bar_border: NONE, NONE;
        status_bar: NONE, NONE;
        status_bar_border: NONE, NONE;
        scrollbar: NONE, NONE;
        scrollbar_thumb: "#10182840", "#ffffff38";
        scrollbar_thumb_hover: "#10182866", "#ffffff59";
        drag_border: "#2563eb", "#5b93ff";
        overlay: "#10182840", "#05070b99";
    );
    if let Some(highlight) = &mut config.highlight {
        // The editor lies on the glass too.
        highlight.editor_background = Some(transparent_black());
        highlight.editor_active_line =
            Some(if dark { white().opacity(0.06) } else { black().opacity(0.05) });
    }
    config
}

/// Changes the whole app to the light or the dark glass.
pub fn apply(dark: bool, cx: &mut App) {
    let registry = ThemeRegistry::global(cx);
    let light_theme = Rc::new(config(registry.default_light_theme(), false));
    let dark_theme = Rc::new(config(registry.default_dark_theme(), true));
    let theme = Theme::global_mut(cx);
    // A theme brings its own size of text along.
    let text = theme.mono_font_size;
    theme.light_theme = light_theme;
    theme.dark_theme = dark_theme;
    Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    Theme::global_mut(cx).mono_font_size = text;
    // The room between two panels is enough of a handle.
    cx.global_mut::<gpui_kit::base::Theme>().resizable.handle = Some(transparent_black());
}

/// Room around a panel, half of what is between two.
pub const GAP: Pixels = px(4.);

fn rim(dark: bool) -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: black().opacity(if dark { 0.28 } else { 0.10 }),
            offset: point(px(0.), px(4.)),
            blur_radius: px(14.),
            spread_radius: px(-2.),
            inset: false,
        },
        // Light that catches the upper edge.
        BoxShadow {
            color: white().opacity(if dark { 0.20 } else { 0.95 }),
            offset: point(px(0.), px(1.)),
            blur_radius: px(0.),
            spread_radius: px(0.),
            inset: true,
        },
    ]
}

/// A panel of glass. `thick` glass is for text that is read for long.
pub fn panel(thick: bool, cx: &App) -> Div {
    let theme = cx.theme();
    let dark = theme.is_dark();
    let (top, bottom, edge, alpha) = match (dark, thick) {
        (true, true) => (0x1b212c, 0x0d1016, 0.13, 0.70),
        (true, false) => (0x1b212c, 0x0d1016, 0.13, 0.48),
        (false, true) => (0xffffff, 0xf3f6fb, 0.75, 0.80),
        (false, false) => (0xffffff, 0xf3f6fb, 0.75, 0.58),
    };
    let tint = |color: u32| Hsla::from(rgb(color)).opacity(alpha);
    div()
        .size_full()
        .overflow_hidden()
        .rounded(px(14.))
        .border_1()
        .border_color(white().opacity(edge))
        .bg(linear_gradient(
            180.,
            linear_color_stop(tint(top), 0.),
            linear_color_stop(tint(bottom), 1.),
        ))
        .shadow(rim(dark))
}

/// A small raised piece of glass, such as the tab that is open.
pub fn raised<T: Styled>(element: T, cx: &App) -> T {
    let dark = cx.theme().is_dark();
    let (top, bottom, edge) = if dark { (0.24, 0.12, 0.22) } else { (0.98, 0.82, 1.) };
    element
        .bg(linear_gradient(
            180.,
            linear_color_stop(white().opacity(top), 0.),
            linear_color_stop(white().opacity(bottom), 1.),
        ))
        .border_1()
        .border_color(white().opacity(edge))
        .shadow(vec![BoxShadow {
            color: black().opacity(if dark { 0.25 } else { 0.12 }),
            offset: point(px(0.), px(1.)),
            blur_radius: px(4.),
            spread_radius: px(0.),
            inset: false,
        }])
}

// The picture.

/// A picture this small is blurred at once, and blurring it hides its size.
const SMALL: (u32, u32) = (96, 60);
const LARGE: (u32, u32) = (640, 400);

/// Makes the picture behind the glass. Takes a moment, so not while drawing.
pub fn picture(backdrop: Backdrop) -> RenderImage {
    let small = match backdrop {
        Backdrop::Wallpaper => wallpaper().unwrap_or_else(aurora),
        Backdrop::Aurora => aurora(),
    };
    RenderImage::new(vec![Frame::new(soften(&small))])
}

fn wallpaper() -> Option<RgbImage> {
    // Windows keeps the picture in use here, whatever it was made from.
    let folder = PathBuf::from(std::env::var_os("APPDATA")?);
    let path = folder.join("Microsoft/Windows/Themes/TranscodedWallpaper");
    let picture = ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    Some(DynamicImage::thumbnail_exact(&picture, SMALL.0, SMALL.1).to_rgb8())
}

/// Broad lights over a night sky.
fn aurora() -> RgbImage {
    const SKY: [f32; 3] = [20., 24., 44.];
    // Where each light is, how far it reaches, and its colour.
    const LIGHTS: [(f32, f32, f32, [f32; 3]); 4] = [
        (0.15, 0.10, 0.42, [72., 96., 255.]),
        (0.85, 0.20, 0.40, [168., 72., 232.]),
        (0.60, 0.95, 0.45, [16., 168., 184.]),
        (0.05, 0.90, 0.35, [232., 88., 136.]),
    ];
    RgbImage::from_fn(SMALL.0, SMALL.1, |x, y| {
        let (x, y) = (x as f32 / SMALL.0 as f32, y as f32 / SMALL.1 as f32);
        let mut color = SKY;
        for (at_x, at_y, reach, light) in LIGHTS {
            let distance = ((x - at_x).powi(2) + (y - at_y).powi(2)) / (reach * reach);
            let strength = 0.75 * (-2. * distance).exp();
            for (part, light) in color.iter_mut().zip(light) {
                *part += (light - *part) * strength;
            }
        }
        Rgb(color.map(|part| part as u8))
    })
}

/// Blurs a picture, makes its colours stronger, and enlarges it. The result
/// has its colours in the order the renderer wants: blue first.
fn soften(small: &RgbImage) -> RgbaImage {
    let soft = imageops::blur(small, 5.);
    let large = imageops::resize(&soft, LARGE.0, LARGE.1, FilterType::CatmullRom);
    RgbaImage::from_fn(LARGE.0, LARGE.1, |x, y| {
        let color = large.get_pixel(x, y).0.map(f32::from);
        let grey = color[0] * 0.3 + color[1] * 0.6 + color[2] * 0.1;
        // A little noise, as a slow gradient would show its steps.
        let noise = (x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663)) >> 7 & 3;
        let [r, g, b] = color
            .map(|part| (grey + (part - grey) * 1.4 + noise as f32 - 1.5).clamp(0., 255.) as u8);
        Pixel([b, g, r, 255])
    })
}

#[cfg(test)]
mod tests {
    // GPUI has a `test` of its own.
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn the_picture_is_soft_and_in_the_order_of_the_renderer() {
        // Half red, half blue.
        let small = RgbImage::from_fn(SMALL.0, SMALL.1, |x, _| {
            if x < SMALL.0 / 2 { Rgb([200, 40, 40]) } else { Rgb([40, 40, 200]) }
        });
        let large = soften(&small);
        assert_eq!(large.dimensions(), LARGE);
        let [blue, _, red, alpha] = large.get_pixel(10, 200).0;
        assert!(red > 180 && blue < 60 && alpha == 255);
        let steps = (1..LARGE.0).map(|x| {
            let red = |x| i32::from(large.get_pixel(x, 200).0[2]);
            (red(x) - red(x - 1)).abs()
        });
        assert!(steps.max().unwrap() < 12);
    }
}
