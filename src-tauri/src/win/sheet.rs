//! What Foxlite's windows look like: a pane of frosted glass in the colours
//! of the theme. Light falls through it from the top left, in the theme's
//! first colour, and from the right in its second; below that it is deep and
//! quiet. A fine grain lies over it, and its edge is bright. (In a theme
//! somebody made, `custom_theme`, from where they want it.)
//!
//! It is painted, once: nothing of what is behind the window shows through,
//! no graphics card has to work for it, and a window that is moved costs
//! nothing. One that is sized is painted anew, a few milliseconds.
//!
//! The window is seen between and behind Foxlite's own surfaces: under the
//! tabs, around the page, through the home page and Settings. What can't let
//! it through (menus, the panes of `pane`) takes its colours from the theme
//! as well: `theme.css` has the same ones (`--g-base`, `--g-left`,
//! `--g-right`; a test compares them). Main thread.

use std::cell::Cell;

use tauri::AppHandle;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{GetSysColor, COLOR_WINDOW, HDC};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

use super::pane;
use crate::custom_theme::{Cast, CustomTheme};

/// Red, green, blue: 0…255.
type Rgb = [f32; 3];

#[derive(Clone, Copy, PartialEq)]
struct Shades {
    base: u32,
    left: u32,
    right: u32,
}

const fn shades(base: u32, left: u32, right: u32) -> Shades {
    Shades { base, left, right }
}

/// The colour themes, in the order of `appearance.js`: dark, then light.
const THEMES: [(&str, [Shades; 2]); 5] = [
    (
        "ink",
        [
            shades(0x000000, 0x191a1d, 0x111215),
            shades(0xffffff, 0xeff0f2, 0xf4f5f6),
        ],
    ),
    (
        "foxlite",
        [
            shades(0x0f0d12, 0x532f1b, 0x262e3d),
            shades(0xf1f0f4, 0xf3d2c3, 0xd9e0ec),
        ],
    ),
    (
        "midnight",
        [
            shades(0x090e1a, 0x213767, 0x00324c),
            shades(0xedf1fb, 0xc8dbfe, 0xc8e4f8),
        ],
    ),
    (
        "aurora",
        [
            shades(0x051015, 0x004434, 0x2e2552),
            shades(0xeaf2f7, 0xbae6d5, 0xdfdbfc),
        ],
    ),
    (
        "dusk",
        [
            shades(0x110b17, 0x5e2422, 0x322353),
            shades(0xf3eff9, 0xffccc7, 0xe1dafd),
        ],
    ),
];

fn rgb(c: u32) -> Rgb {
    [c >> 16, c >> 8, c].map(|v| (v & 0xff) as f32)
}

fn mix(a: Rgb, b: Rgb, part: f32) -> Rgb {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * part)
}

fn bytes(c: Rgb) -> (u8, u8, u8) {
    let [r, g, b] = c.map(|v| v.round().clamp(0.0, 255.0) as u8);
    (r, g, b)
}

/// What windows are painted in.
#[derive(Clone, Copy, PartialEq)]
struct Worn {
    /// Dark, light.
    shades: [Shades; 2],
    /// Where its lights are, if somebody has said so.
    cast: Option<Cast>,
    grain: f32,
}

impl Worn {
    /// The theme of this name (none: the first).
    fn named(id: &str) -> Worn {
        let theme = THEMES.iter().find(|(name, _)| *name == id);
        Worn {
            shades: theme.unwrap_or(&THEMES[0]).1,
            cast: None,
            grain: 1.0,
        }
    }

    fn made(theme: &CustomTheme) -> Worn {
        let of = |dark: bool| {
            let [base, left, right] = theme.shades(dark);
            shades(base, left, right)
        };
        Worn {
            shades: [of(true), of(false)],
            cast: Some(theme.cast()),
            grain: theme.grain(),
        }
    }
}

thread_local! {
    static WORN: Cell<Worn> = const {
        Cell::new(Worn { shades: THEMES[0].1, cast: None, grain: 1.0 })
    };
    /// A contrast theme of Windows': its colour, and nothing else.
    static PLAIN: Cell<Option<u32>> = const { Cell::new(None) };
}

// ---- the light ---------------------------------------------------------------------

/// How much there is of a light at `v`, whose middle is at `middle` and which
/// reaches about as far as `reach`.
fn glow(v: f32, middle: f32, reach: f32) -> f32 {
    let d = (v - middle) / reach;
    (-d * d).exp()
}

/// Where lights meet they mix, and don't get any brighter than each is: `sum`
/// of them there comes to this much.
fn whole(sum: f32) -> f32 {
    1.0 / sum.max(1.0)
}

/// How strong each of the three lights is in one column, or in one row: the
/// one at the top left, the one at the top right, and what is left of that at
/// the bottom. (Both together are their product.)
type Lights = [f32; 3];

/// A window of this size, in this look.
#[derive(Clone, Copy)]
pub struct Sheet {
    w: i32,
    h: i32,
    scale: f32,
    base: Rgb,
    /// How far the lights take it from there.
    left: Rgb,
    right: Rgb,
    cast: Option<Cast>,
    grain: f32,
    dark: bool,
}

impl Sheet {
    /// `w`, `h`: physical pixels.
    pub fn new((w, h): (i32, i32), scale: f64, dark: bool) -> Sheet {
        let worn = WORN.with(Cell::get);
        let s = match PLAIN.with(Cell::get) {
            Some(c) => shades(c, c, c),
            None => worn.shades[usize::from(!dark)],
        };
        let base = rgb(s.base);
        let from_base = |c: u32| {
            let c = rgb(c);
            std::array::from_fn(|i| c[i] - base[i])
        };
        Sheet {
            w,
            h,
            scale: scale as f32,
            base,
            left: from_base(s.left),
            right: from_base(s.right),
            cast: worn.cast,
            grain: worn.grain,
            dark,
        }
    }

    fn column(&self, x: i32) -> Lights {
        let x = (x as f32 + 0.5) / self.w.max(1) as f32;
        if let Some(c) = self.cast {
            return [
                glow(x, c.first[0], c.reach),
                glow(x, c.second[0], c.reach),
                0.0,
            ];
        }
        [glow(x, 0.06, 0.5), glow(x, 1.0, 0.46), glow(x, 0.82, 0.5)]
    }

    fn row(&self, y: i32) -> Lights {
        if let Some(c) = self.cast {
            let y = (y as f32 + 0.5) / self.h.max(1) as f32;
            return [
                glow(y, c.first[1], c.reach),
                glow(y, c.second[1], c.reach),
                0.0,
            ];
        }
        let y = (y as f32 + 0.5) / self.scale;
        let low = self.h as f32 / self.scale + 40.0;
        [
            glow(y, -40.0, 430.0),
            0.95 * glow(y, -20.0, 380.0),
            0.55 * glow(y, low, 260.0),
        ]
    }

    fn lit(&self, column: Lights, row: Lights) -> Rgb {
        let left = column[0] * row[0];
        let right = column[1] * row[1] + column[2] * row[2];
        let all = whole(left + right);
        let (left, right) = (left * all, right * all);
        std::array::from_fn(|i| self.base[i] + self.left[i] * left + self.right[i] * right)
    }

    /// Its colour at a pixel of the window (without the grain).
    pub fn at(&self, x: i32, y: i32) -> (u8, u8, u8) {
        bytes(self.lit(self.column(x), self.row(y)))
    }

    /// …of its edge, where that is as near to the top as `up` (0…1) says.
    pub fn edge_at(&self, x: i32, y: i32, up: f64, part: f64) -> (u8, u8, u8) {
        let c = self.lit(self.column(x), self.row(y));
        bytes(self.edge(c, up as f32, part as f32))
    }

    /// Light catches the edge of glass, most of all the upper one. (In a light
    /// look what shows is its shadow.)
    fn edge(&self, c: Rgb, up: f32, part: f32) -> Rgb {
        if PLAIN.with(Cell::get).is_some() {
            return c;
        }
        if self.dark {
            mix(c, [255.0; 3], (0.075 + 0.085 * up) * part)
        } else {
            mix(c, [30.0, 25.0, 50.0], (0.13 - 0.04 * up) * part)
        }
    }

    /// Paint `area` of the window. `line`: how wide its edge is (0: it has
    /// none, it fills the screen).
    pub fn paint(&self, to: HDC, area: RECT, line: i32) {
        let area = RECT {
            left: area.left.max(0),
            top: area.top.max(0),
            right: area.right.min(self.w),
            bottom: area.bottom.min(self.h),
        };
        let wide = area.right - area.left;
        if wide <= 0 {
            return;
        }
        let columns: Vec<Lights> = (area.left..area.right).map(|x| self.column(x)).collect();
        // (In bands: all of a large window at once would take a lot of memory
        // for that moment.)
        const BAND: i32 = 64;
        let mut top = area.top;
        while top < area.bottom {
            let high = BAND.min(area.bottom - top);
            pane::paint_bits(to, (area.left, top), (wide, high), |pixels| {
                for (y, row) in (top..).zip(pixels.chunks_exact_mut(wide as usize)) {
                    self.paint_row(row, &columns, area.left, y, line);
                }
            });
            top += high;
        }
    }

    fn paint_row(&self, to: &mut [[u8; 4]], columns: &[Lights], left: i32, y: i32, line: i32) {
        let [first, second, low] = self.row(y);
        let (base, a, b, rough) = (self.base, self.left, self.right, self.grain);
        // (The grain is a square that repeats.)
        let grain = &GRAIN[(y as usize % SIDE) * SIDE..][..SIDE];
        let parts = to.chunks_mut(SIDE).zip(columns.chunks(SIDE));
        for (to, columns) in parts {
            for ((to, c), grain) in to.iter_mut().zip(columns).zip(grain) {
                let (p, q) = (c[0] * first, c[1] * second + c[2] * low);
                let all = whole(p + q);
                let (p, q, grain) = (p * all, q * all, grain * rough);
                // (Half: rounded, not cut.)
                let v = |i: usize| (base[i] + a[i] * p + b[i] * q + grain + 0.5) as u8;
                *to = [v(2), v(1), v(0), 255];
            }
        }
        if line <= 0 {
            return;
        }
        let edge = |to: &mut [u8; 4], up: f32| {
            let c = self.edge([to[2], to[1], to[0]].map(f32::from), up, 1.0);
            let (r, g, b) = bytes(c);
            *to = [b, g, r, 255];
        };
        if y < line || y >= self.h - line {
            let up = if y < line { 1.0 } else { 0.0 };
            to.iter_mut().for_each(|p| edge(p, up));
            return;
        }
        for x in (0..line).chain(self.w - line..self.w) {
            if let Some(p) = usize::try_from(x - left).ok().and_then(|x| to.get_mut(x)) {
                edge(p, 0.0);
            }
        }
    }
}

// ---- the grain ---------------------------------------------------------------------

/// How many pixels its square is wide.
const SIDE: usize = 64;

/// It does two things. Dark colours that change this slowly would show as
/// stripes, for want of shades between them; the grain dissolves those. And a
/// little more of it is what makes glass frosted.
static GRAIN: [f32; SIDE * SIDE] = grain();

const fn grain() -> [f32; SIDE * SIDE] {
    let mut rough = [0.0f32; SIDE * SIDE];
    let mut seed = 0x9E37_79B9u32;
    let mut i = 0;
    while i < rough.len() {
        // (The sum of two dice: mostly small, seldom large.)
        let mut dice = 0;
        while dice < 2 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            rough[i] += (seed >> 8) as f32 / 16_777_216.0 - 0.5;
            dice += 1;
        }
        i += 1;
    }
    // Less what is around each pixel: fine, without spots.
    let mut fine = [0.0f32; SIDE * SIDE];
    let mut i = 0;
    while i < fine.len() {
        let (x, y) = (i % SIDE, i / SIDE);
        let (right, below) = ((x + 1) % SIDE, (y + 1) % SIDE);
        let (left, above) = ((x + SIDE - 1) % SIDE, (y + SIDE - 1) % SIDE);
        let around = rough[y * SIDE + right]
            + rough[y * SIDE + left]
            + rough[below * SIDE + x]
            + rough[above * SIDE + x];
        fine[i] = (rough[i] - around / 4.0) * STRENGTH;
        i += 1;
    }
    fine
}

const STRENGTH: f32 = 1.5;

// ---- for what lies on it -----------------------------------------------------------

/// The one colour of a pane that floats over a page (`pane::look`), as the
/// menus have it (`--panel`, theme.css).
pub fn panel(dark: bool) -> (u8, u8, u8) {
    let s = Sheet::new((1, 1), 1.0, dark);
    let half: Rgb = std::array::from_fn(|i| s.base[i] + s.left[i] * 0.55);
    bytes(if dark {
        mix(half, [255.0; 3], 0.035)
    } else {
        mix(half, [255.0; 3], 0.78)
    })
}

/// What Windows is told the window's colour is: for the moment before
/// anything is painted, and for windows with a title bar.
pub fn plain(dark: bool) -> (u8, u8, u8) {
    let s = Sheet::new((1, 1), 1.0, dark);
    bytes(std::array::from_fn(|i| s.base[i] + s.left[i] * 0.5))
}

#[cfg(test)]
pub fn names() -> impl Iterator<Item = &'static str> {
    THEMES.iter().map(|(id, _)| *id)
}

// ---- which one ---------------------------------------------------------------------

/// The colour of windows in a contrast theme of Windows', if there is one.
fn contrast_theme() -> Option<u32> {
    let mut about = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    let to = std::ptr::from_mut(&mut about).cast();
    let how = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
    let r = unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, about.cbSize, Some(to), how) };
    (r.is_ok() && about.dwFlags.contains(HCF_HIGHCONTRASTON)).then(|| {
        let [red, green, blue, _] = unsafe { GetSysColor(COLOR_WINDOW) }.to_le_bytes();
        u32::from_be_bytes([0, red, green, blue])
    })
}

/// Before the first window opens, and when a setting changed, of Foxlite's or
/// of Windows'. Did that change anything?
pub fn choose(app: &AppHandle) -> bool {
    let worn = {
        let s = crate::store::lock(app);
        match s.settings.own_theme() {
            Some(theme) => Worn::made(theme),
            None => Worn::named(&s.settings.palette),
        }
    };
    let plain = contrast_theme();
    let same = PLAIN.with(|p| p.replace(plain)) == plain;
    wear(worn) || !same
}

/// Wear one that is being made. Is it another than before?
pub fn try_on(theme: &CustomTheme) -> bool {
    wear(Worn::made(theme))
}

fn wear(worn: Worn) -> bool {
    WORN.with(|w| w.replace(worn)) != worn
}

#[cfg(test)]
mod tests {
    use super::*;

    const CSS: &str = include_str!("../../../src/theme.css");
    const JS: &str = include_str!("../../../src/appearance.js");

    /// `--name` of a theme, as theme.css has it.
    fn css(id: &str, dark: bool, name: &str) -> Option<u32> {
        let head = if dark {
            format!("[data-palette=\"{id}\"] {{")
        } else {
            format!("[data-theme=\"light\"] [data-palette=\"{id}\"] {{")
        };
        let css = CSS.replace("\r\n", "\n");
        let from = css.match_indices(&head).find(|(at, _)| {
            // (The dark one stands on a line of its own.)
            css[..*at].ends_with('\n')
        })?;
        let block = css[from.0..].split('}').next()?;
        let (_, value) = block.split_once(&format!("--{name}: #"))?;
        u32::from_str_radix(&value[..6], 16).ok()
    }

    #[test]
    fn theme_css_and_the_theme_picker_have_the_same_themes() {
        for (id, both) in THEMES {
            for (dark, s) in [true, false].into_iter().zip(both) {
                for (name, c) in [("g-base", s.base), ("g-left", s.left), ("g-right", s.right)] {
                    assert_eq!(css(id, dark, name), Some(c), "{id} {dark} {name}");
                }
            }
        }
        let ids: Vec<&str> = JS
            .split("{ id: \"")
            .skip(1)
            .filter_map(|p| p.split('"').next())
            .collect();
        assert_eq!(ids, THEMES.map(|(id, _)| id));
    }

    fn luminance(c: Rgb) -> f32 {
        let l = c.map(|v| match v / 255.0 {
            v if v <= 0.04045 => v / 12.92,
            v => ((v + 0.055) / 1.055).powf(2.4),
        });
        0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2]
    }

    fn contrast(a: Rgb, b: Rgb) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_reads_everywhere_on_every_theme() {
        for (id, both) in THEMES {
            for (dark, s) in [true, false].into_iter().zip(both) {
                let of = |name: &str| rgb(css(id, dark, name).expect(name));
                let (text, dim, accent) = (of("p-text"), of("p-dim"), of("p-accent"));
                // The lightest (or darkest) places, bare and with a field on it.
                for place in [s.base, s.left, s.right].map(rgb) {
                    let field = mix(place, [255.0; 3], if dark { 0.075 } else { 0.55 });
                    for on in [place, field] {
                        let r = [text, dim, accent].map(|c| contrast(c, on));
                        assert!(r[0] >= 7.0 && r[1] >= 4.5, "{id} {dark}: {r:?}");
                        // (Lines, symbols, rings.)
                        assert!(r[2] >= 4.0, "{id} {dark}: accent {r:?}");
                    }
                }
                wear(Worn::named(id));
                let (r, g, b) = panel(dark);
                assert!(contrast(dim, [r, g, b].map(f32::from)) >= 4.5);
                assert!(contrast(accent, of("p-accent-text")) >= 5.0, "{id} {dark}");
            }
        }
    }

    fn sheet() -> Sheet {
        Sheet::new((1200, 800), 1.0, true)
    }

    fn row(s: &Sheet, y: i32, line: i32) -> Vec<[u8; 4]> {
        let columns: Vec<Lights> = (0..s.w).map(|x| s.column(x)).collect();
        let mut to = vec![[0; 4]; s.w as usize];
        s.paint_row(&mut to, &columns, 0, y, line);
        to
    }

    #[test]
    fn it_has_no_stripes() {
        // Without grain a row of dark colours stays the same for many pixels
        // and then takes a step, right across the window.
        for y in [120, 400, 700] {
            let row = row(&sheet(), y, 0);
            let mut same = 0;
            for two in row.windows(2) {
                same = if two[0] == two[1] { same + 1 } else { 0 };
                assert!(same < 24, "{y}");
            }
        }
    }

    #[test]
    fn the_grain_is_too_fine_to_change_a_colour() {
        let sum: f32 = GRAIN.iter().sum();
        assert!((sum / GRAIN.len() as f32).abs() < 0.02);
        assert!(GRAIN.iter().all(|v| v.abs() < 3.0));
        // Nothing wraps around, at the darkest and the lightest there is.
        for dark in [true, false] {
            wear(Worn::named("ink"));
            let s = Sheet::new((600, 400), 1.0, dark);
            for y in (0..400).step_by(7) {
                for p in row(&s, y, 0) {
                    assert!(p[..3].iter().all(|v| (*v < 40) == dark), "{p:?}");
                }
            }
        }
        wear(Worn::named("ink"));
    }

    /// One somebody made, with its lights at the sides, and as strong and
    /// rough as they get.
    fn made() -> CustomTheme {
        crate::custom_theme::Wish {
            angle: 90,
            strength: 100,
            spread: 30,
            frost: 100,
            ..Default::default()
        }
        .into()
    }

    #[test]
    fn a_theme_somebody_made_is_painted_as_they_set_it() {
        assert!(try_on(&made()) && !try_on(&made()));
        let s = sheet();
        let [base, left, right] = made().shades(true).map(rgb);
        // Its first light on the right, its second on the left.
        let near = |x: i32, c: Rgb| {
            let (r, g, b) = s.at(x, 400);
            let far = [r, g, b].map(f32::from).into_iter().zip(c);
            far.map(|(a, b)| (a - b).abs()).fold(0.0, f32::max) < 14.0
        };
        assert!(near(1199, left) && near(0, right) && !near(1199, right));
        // Nowhere lighter than its lightest.
        let most = [base, left, right].map(luminance);
        let most = most.into_iter().fold(0.0, f32::max);
        for (x, y) in (0..1200).step_by(40).zip((0..800).step_by(25).cycle()) {
            let (r, g, b) = s.at(x, y);
            assert!(luminance([r, g, b].map(f32::from)) <= most + 0.004);
        }
        what_is_painted_is_what_at_says(20);
        wear(Worn::named("ink"));
    }

    #[test]
    fn the_edge_is_brighter_than_the_glass() {
        let s = sheet();
        let sum = |p: [u8; 4]| p[..3].iter().map(|v| u32::from(*v)).sum::<u32>();
        let (with, without) = (row(&s, 0, 1), row(&s, 0, 0));
        assert!((0..1200).all(|x| sum(with[x]) > sum(without[x])));
        let (with, without) = (row(&s, 300, 1), row(&s, 300, 0));
        assert!(sum(with[0]) > sum(without[0]) && sum(with[1199]) > sum(without[1199]));
        assert_eq!(with[1..1199], without[1..1199]);
    }

    #[test]
    fn a_theme_is_painted_as_at_says() {
        what_is_painted_is_what_at_says(3);
    }

    fn what_is_painted_is_what_at_says(grain: u8) {
        let s = sheet();
        for y in [3, 250, 790] {
            for (x, p) in (0..).zip(row(&s, y, 0)) {
                let (r, g, b) = s.at(x, y);
                let near = |a: u8, b: u8| a.abs_diff(b) <= grain;
                assert!(near(p[2], r) && near(p[1], g) && near(p[0], b));
            }
        }
    }
}
