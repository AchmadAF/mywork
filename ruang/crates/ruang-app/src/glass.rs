//! The look of the app: panels of glass over a soft picture.
//!
//! The picture is the desktop's wallpaper, blurred once when the app starts.
//! Windows could blur what is behind the window itself, but only for windows
//! drawn in a way that would hide the web pages, and it would do so again at
//! every change behind them.

use std::{path::PathBuf, rc::Rc};

use gpui_kit::{
    base::{ResizeHandleRenderer, ResizeHandleState},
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
        background: "#f6f8fb", "#0a0a0a";
        foreground: "#10151d", "#fafafa";
        border: "#1018281f", "#ffffff1f";
        input: "#10182838", "#ffffff33";
        ring: "#2563eb", "#d4d4d4";
        caret: "#10151d", "#fafafa";
        muted: "#1018280f", "#ffffff14";
        muted_foreground: "#465163", "#a3a3a3";
        accent: "#10182814", "#ffffff1a";
        accent_foreground: "#10151d", "#ffffff";
        primary: "#2563eb", "#fafafa";
        primary_hover: "#1d57d6", "#e5e5e5";
        primary_active: "#1a4dbf", "#d4d4d4";
        primary_foreground: "#ffffff", "#0a0a0a";
        secondary: "#10182812", "#ffffff17";
        secondary_hover: "#1018281c", "#ffffff24";
        secondary_active: "#10182826", "#ffffff2e";
        secondary_foreground: "#10151d", "#fafafa";
        popover: "#fbfcfef7", "#171717f7";
        popover_foreground: "#10151d", "#fafafa";
        list: NONE, NONE;
        list_hover: "#10182810", "#ffffff14";
        list_active: "#2563eb24", "#ffffff26";
        list_active_border: "#2563eb80", "#ffffff59";
        selection: "#2563eb40", "#ffffff40";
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
        drag_border: "#2563eb", "#ffffff";
        overlay: "#10182840", "#00000099";
    );
    if let Some(highlight) = &mut config.highlight {
        // The editor lies on the glass too.
        highlight.editor_background = Some(transparent_black());
        // Long lines pass below the line numbers, which must cover them.
        highlight.editor_gutter_background =
            Some(rgb(if dark { 0x161616 } else { 0xe9edf4 }).into());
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
}

/// Room around a panel, half of what is between two.
pub const GAP: Pixels = px(4.);

/// Edges that catch the light, over a soft shadow.
fn rim(dark: bool) -> Vec<BoxShadow> {
    let shadow = |color: Hsla, down: f32, blur: f32, inset: bool| BoxShadow {
        color,
        offset: point(px(0.), px(down)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset,
    };
    let light = |alpha: f32| white().opacity(alpha);
    vec![
        shadow(black().opacity(if dark { 0.26 } else { 0.10 }), 4., 14., false),
        shadow(light(if dark { 0.07 } else { 0.35 }), 0., 22., true),
        shadow(light(if dark { 0.30 } else { 1. }), 1., 0., true),
    ]
}

/// What shows between two panels when the pointer can move them apart.
pub fn grip() -> ResizeHandleRenderer {
    Rc::new(|handle, _, cx| {
        let (length, alpha) = match handle.state() {
            state if state.is_active() => (44., 0.9),
            ResizeHandleState::Hovered => (28., 0.5),
            _ => (0., 0.),
        };
        let bar = div().flex_none().rounded(px(2.)).bg(cx.theme().foreground.opacity(alpha));
        let line = div().flex_none().flex();
        // The bar is wider than the line it is on, so it is moved back by half.
        Some(match handle.axis() {
            Axis::Horizontal => line
                .w(px(1.))
                .h_full()
                .items_center()
                .child(bar.w(px(3.)).h(px(length)).ml(px(-1.)))
                .into_any_element(),
            Axis::Vertical => line
                .h(px(1.))
                .w_full()
                .items_start()
                .justify_center()
                .child(bar.h(px(3.)).w(px(length)).mt(px(-1.)))
                .into_any_element(),
        })
    })
}

/// A panel of glass. `thick` glass is for text that is read for long.
pub fn panel(thick: bool, cx: &App) -> Div {
    let theme = cx.theme();
    let dark = theme.is_dark();
    let (top, bottom, edge, alpha) = match (dark, thick) {
        (true, true) => (0x1c1c1c, 0x0c0c0c, 0.16, 0.64),
        (true, false) => (0x1c1c1c, 0x0c0c0c, 0.16, 0.42),
        (false, true) => (0xffffff, 0xf3f6fb, 0.75, 0.74),
        (false, false) => (0xffffff, 0xf3f6fb, 0.75, 0.50),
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
pub fn picture(backdrop: Backdrop, dark: bool) -> RenderImage {
    let small = match backdrop {
        Backdrop::Wallpaper => wallpaper().unwrap_or_else(aurora),
        Backdrop::Aurora => aurora(),
    };
    // The dark glass is black and white, so the picture behind it is too.
    let small = if dark { monochrome(&small) } else { small };
    RenderImage::new(vec![Frame::new(soften(&small, dark))])
}

fn monochrome(picture: &RgbImage) -> RgbImage {
    RgbImage::from_fn(picture.width(), picture.height(), |x, y| {
        let [r, g, b] = picture.get_pixel(x, y).0;
        let grey = (f32::from(r) * 0.3 + f32::from(g) * 0.6 + f32::from(b) * 0.1).round() as u8;
        Rgb([grey, grey, grey])
    })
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

/// Blurs a picture, brings it to the brightness that suits the theme, and
/// enlarges it. The result has its colours in the order the renderer wants:
/// blue first.
fn soften(small: &RgbImage, dark: bool) -> RgbaImage {
    let grey = |[r, g, b]: [f32; 3]| r * 0.3 + g * 0.6 + b * 0.1;
    let soft = imageops::blur(small, 5.);
    let count = soft.pixels().len() as f32;
    let mean = soft.pixels().map(|pixel| grey(pixel.0.map(f32::from))).sum::<f32>() / count;
    // Glass over a dark picture would look like no glass at all, and over a
    // dark one in the light theme like dirt.
    let gain = (78. / mean.max(1.)).clamp(0.6, 3.);
    let fade = (50. / (255. - mean).max(1.)).min(1.);
    // Fading takes from the colours too, which this gives back.
    let strength = if dark { 1.5 } else { (1.3 / fade).min(4.) };

    let large = imageops::resize(&soft, LARGE.0, LARGE.1, FilterType::CatmullRom);
    RgbaImage::from_fn(LARGE.0, LARGE.1, |x, y| {
        let color = large.get_pixel(x, y).0.map(f32::from);
        let grey = grey(color);
        // A little noise, as a slow gradient would show its steps.
        let noise = (x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663)) >> 7 & 3;
        let [r, g, b] = color.map(|part| {
            let part = grey + (part - grey) * strength;
            let part = if dark { part * gain } else { 255. - (255. - part) * fade };
            (part + noise as f32 - 1.5).clamp(0., 255.) as u8
        });
        Pixel([b, g, r, 255])
    })
}

#[cfg(test)]
mod tests {
    // GPUI has a `test` of its own.
    use core::prelude::v1::test;

    use super::*;

    fn halves(left: [u8; 3], right: [u8; 3]) -> RgbImage {
        RgbImage::from_fn(SMALL.0, SMALL.1, |x, _| Rgb(if x < SMALL.0 / 2 { left } else { right }))
    }

    #[test]
    fn the_picture_is_soft_and_in_the_order_of_the_renderer() {
        let large = soften(&halves([120, 40, 40], [40, 40, 120]), true);
        assert_eq!(large.dimensions(), LARGE);
        let [blue, _, red, alpha] = large.get_pixel(10, 200).0;
        assert!(red > 2 * blue && alpha == 255);
        let steps = (1..LARGE.0).map(|x| {
            let red = |x| i32::from(large.get_pixel(x, 200).0[2]);
            (red(x) - red(x - 1)).abs()
        });
        assert!(steps.max().unwrap() < 12);
    }

    #[test]
    fn any_picture_suits_the_theme() {
        let mean = |picture: RgbaImage| {
            let sum: u32 = picture.pixels().map(|pixel| u32::from(pixel.0[1])).sum();
            sum / (LARGE.0 * LARGE.1)
        };
        for grey in [30, 128, 250] {
            let small = halves([grey; 3], [grey; 3]);
            assert!((60..160).contains(&mean(soften(&small, true))));
            assert!(mean(soften(&small, false)) > 195);
        }
    }
}
