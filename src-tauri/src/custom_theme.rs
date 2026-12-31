//! The colour themes people make themselves and give a name (Settings ▸
//! Appearance, and Customise on the home page): two lights and what they fall
//! on, the angle they come from, how strong they are, how far they reach, how
//! frosted the glass is.
//!
//! Any colour may be chosen, and still everything can be read, dark and
//! light: what is chosen is brought to where text stands out from it, and the
//! text is made to stand out from that. The numbers are OKLCH: lightness as
//! the eye has it, chroma, hue.
//!
//! `win/sheet.rs` paints the window from one; the pages get it as `css`, which
//! says for `[data-palette="own-3"]` what theme.css says for the others.

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::store::{self, Dirty, Settings};

/// As many as somebody may have.
const MOST: usize = 24;
const LONGEST_NAME: usize = 40;

/// What was chosen. Colours are "#rrggbb".
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct Wish {
    /// Its number, for good. 0: it has none yet.
    pub id: u32,
    pub name: String,
    /// The light that falls in from `angle`…
    pub first: String,
    /// …the one from the other side…
    pub second: String,
    /// …and what they fall on.
    pub back: String,
    /// Buttons and highlights. "": like `first`.
    pub accent: String,
    /// Degrees, clockwise from the top.
    pub angle: u16,
    /// 0…100, all three.
    pub strength: u8,
    pub spread: u8,
    pub frost: u8,
}

impl Default for Wish {
    fn default() -> Self {
        Wish {
            id: 0,
            name: "My theme".into(),
            first: "#e07a3f".into(),
            second: "#5c76a8".into(),
            back: "#0f0d12".into(),
            accent: String::new(),
            angle: 315,
            strength: 65,
            spread: 40,
            frost: 25,
        }
    }
}

/// A [`Wish`] that can be worn.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(from = "Wish")]
pub struct CustomTheme {
    #[serde(flatten)]
    pub wish: Wish,
    /// Made from it, never read back.
    css: Css,
}

/// Declarations for the dark look and for the light one.
#[derive(Clone, Serialize, PartialEq, Debug)]
pub struct Css {
    pub dark: String,
    pub light: String,
}

impl From<Wish> for CustomTheme {
    fn from(mut wish: Wish) -> Self {
        let whole = Wish::default();
        for (colour, or) in [
            (&mut wish.first, whole.first),
            (&mut wish.second, whole.second),
            (&mut wish.back, whole.back),
            (&mut wish.accent, String::new()),
        ] {
            if hex(colour).is_none() {
                *colour = or;
            }
        }
        let name: String = wish.name.chars().filter(|c| !c.is_control()).collect();
        wish.name = match name.trim() {
            "" => whole.name,
            name => name.chars().take(LONGEST_NAME).collect(),
        };
        wish.angle %= 360;
        for part in [&mut wish.strength, &mut wish.spread, &mut wish.frost] {
            *part = (*part).min(100);
        }
        let css = Css {
            dark: css(&wish, true),
            light: css(&wish, false),
        };
        CustomTheme { wish, css }
    }
}

/// The ones that can be read: one that can't mustn't take all settings with it.
pub fn lenient<'de, D>(from: D) -> Result<Vec<CustomTheme>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let all = Vec::<serde_json::Value>::deserialize(from)?;
    let themes = all.into_iter().map(serde_json::from_value);
    Ok(themes.filter_map(Result::ok).collect())
}

impl CustomTheme {
    /// What the setting for the colour theme says when this one is on.
    fn palette(&self) -> String {
        format!("own-{}", self.wish.id)
    }

    /// The colours of what lies on it, for Foxlite's own pages.
    #[cfg(windows)]
    pub fn css(&self) -> &Css {
        &self.css
    }

    /// What the window is painted in: what the lights fall on, and how it
    /// looks where each of them is brightest.
    #[cfg(windows)]
    pub fn shades(&self, dark: bool) -> [u32; 3] {
        let c = Colours::of(&self.wish, dark);
        [c.base, c.left, c.right]
    }

    #[cfg(windows)]
    pub fn cast(&self) -> Cast {
        Cast::of(&self.wish)
    }

    /// How much grain there is, of what the other themes have. (Never none:
    /// it dissolves stripes.)
    #[cfg(windows)]
    pub fn grain(&self) -> f32 {
        let frost = f32::from(self.wish.frost) / 100.0;
        0.7 + 6.0 * frost * frost
    }
}

// ---- where the lights are ----------------------------------------------------------

/// Where the middle of each light is, and how far they reach: parts of the
/// window's width and height.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Cast {
    pub first: [f32; 2],
    pub second: [f32; 2],
    pub reach: f32,
}

impl Cast {
    fn of(wish: &Wish) -> Cast {
        let (x, y) = f32::from(wish.angle).to_radians().sin_cos();
        let y = -y;
        // From the middle to a little beyond the window's edge.
        let far = 0.53 / x.abs().max(y.abs());
        Cast {
            first: [0.5 + x * far, 0.5 + y * far],
            second: [0.5 - x * far, 0.5 - y * far],
            reach: 0.26 + 0.64 * f32::from(wish.spread) / 100.0,
        }
    }

    /// The same in CSS (theme.css, `--glass`).
    fn css(&self) -> String {
        let light = |[x, y]: [f32; 2], name: &str| {
            let part = |p: u8| format!("color-mix(in srgb,var({name}) {p}%,transparent)");
            format!(
                "radial-gradient({0:.0}% {0:.0}% at {1:.1}% {2:.1}%,var({name}),{3} 25%,{4} 50%,{5} 75%,transparent)",
                self.reach * 200.0,
                x * 100.0,
                y * 100.0,
                part(78),
                part(37),
                part(10),
            )
        };
        let (first, second) = (
            light(self.first, "--g-left"),
            light(self.second, "--g-right"),
        );
        format!("{first},{second},var(--g-base)")
    }
}

// ---- its colours -------------------------------------------------------------------

struct Colours {
    base: u32,
    left: u32,
    right: u32,
    text: u32,
    dim: u32,
    accent: u32,
    label: u32,
    /// Surfaces of a window that isn't painted (theme.css).
    bg: u32,
    elev: u32,
    sink: u32,
}

impl Colours {
    fn of(wish: &Wish, dark: bool) -> Colours {
        let colour = |c: &str| Lch::from(hex(c).unwrap_or_default());
        let (first, second, back) = (
            colour(&wish.first),
            colour(&wish.second),
            colour(&wish.back),
        );
        let base = if dark {
            back.within(0.0, 0.2, 0.05)
        } else {
            let l = if back.l > 0.9 { back.l } else { 0.957 };
            Lch { l, ..back }.within(0.0, 1.0, 0.016)
        };
        let strength = f64::from(wish.strength) / 100.0;
        let lit = |light: Lch| {
            let full = if dark {
                light.within(0.0, 0.4, 0.13)
            } else {
                let paler = Lch {
                    c: light.c * 0.6,
                    ..light
                };
                paler.within(0.85, 1.0, 0.08)
            };
            base.towards(full, strength).colour()
        };
        let (left, right) = (lit(first), lit(second));
        let base_is = base.colour();
        // Where something has to be read: on the glass, bare and with a field
        // on it.
        let on: Vec<Rgb> = [base_is, left, right]
            .into_iter()
            .map(rgb)
            .flat_map(|c| [c, over(c, if dark { 0.075 } else { 0.55 })])
            .collect();
        let ink = |l: f64, c: f64, h: f64, least: f64| {
            let mut ink = Lch { l, c, h };
            let step = if dark { 0.01 } else { -0.01 };
            while on.iter().any(|on| contrast(rgb(ink.colour()), *on) < least)
                && (0.0..=1.0).contains(&(ink.l + step))
            {
                ink.l += step;
            }
            ink.colour()
        };
        let (c, h) = (base.c, base.h);
        let mark = match hex(&wish.accent) {
            Some(own) => Lch::from(own),
            None => first,
        };
        let accent = if dark {
            ink(mark.l.max(0.74), mark.c.min(0.17), mark.h, 4.2)
        } else {
            ink(mark.l.min(0.52), mark.c.min(0.2), mark.h, 4.7)
        };
        let deep = Lch {
            l: 0.2,
            c: 0.05,
            h: mark.h,
        };
        let label = [deep.colour(), 0xff_ffff]
            .into_iter()
            .max_by(|a, b| {
                let on = |c: &u32| contrast(rgb(*c), rgb(accent));
                on(a).total_cmp(&on(b))
            })
            .unwrap_or_default();
        let at = |l: f64, part: f64| Lch { l, c: c * part, h }.colour();
        let small = c.min(0.008);
        if dark {
            Colours {
                base: base_is,
                left,
                right,
                text: ink(0.955, small, h, 7.2),
                dim: ink(0.785, c.min(0.02), h, 4.6),
                accent,
                label,
                bg: at(0.195, 0.9),
                elev: at(0.262, 1.3),
                sink: at(0.15, 0.8),
            }
        } else {
            Colours {
                base: base_is,
                left,
                right,
                text: ink(0.235, small, h, 7.2),
                dim: ink(0.455, c.min(0.02), h, 4.6),
                accent,
                label,
                bg: at(0.948, 0.9),
                elev: 0xff_ffff,
                sink: at(0.905, 1.4),
            }
        }
    }
}

fn css(wish: &Wish, dark: bool) -> String {
    let c = Colours::of(wish, dark);
    let names = [
        ("--p-bg", c.bg),
        ("--p-elev", c.elev),
        ("--p-sink", c.sink),
        ("--p-text", c.text),
        ("--p-dim", c.dim),
        ("--p-accent", c.accent),
        ("--p-accent-text", c.label),
        ("--g-base", c.base),
        ("--g-left", c.left),
        ("--g-right", c.right),
    ];
    let mut css: String = names
        .iter()
        .map(|(name, c)| format!("{name}:#{c:06x};"))
        .collect();
    css.push_str(&format!("--glass:{};", Cast::of(wish).css()));
    css
}

// ---- colour ------------------------------------------------------------------------

type Rgb = [f64; 3];

#[derive(Clone, Copy)]
struct Lch {
    l: f64,
    c: f64,
    /// Radians.
    h: f64,
}

fn hex(c: &str) -> Option<u32> {
    let digits = c.strip_prefix('#').filter(|d| d.len() == 6)?;
    u32::from_str_radix(digits, 16).ok()
}

/// 0…1, as they are written.
fn rgb(c: u32) -> Rgb {
    [c >> 16, c >> 8, c].map(|v| f64::from(v & 0xff) / 255.0)
}

fn linear(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// `part` of white over it.
fn over(c: Rgb, part: f64) -> Rgb {
    c.map(|v| v + (1.0 - v) * part)
}

fn contrast(a: Rgb, b: Rgb) -> f64 {
    let light = |c: Rgb| {
        let [r, g, b] = c.map(linear);
        0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
    };
    let (a, b) = (light(a), light(b));
    a.max(b) / a.min(b)
}

impl From<u32> for Lch {
    fn from(c: u32) -> Self {
        let [r, g, b] = rgb(c).map(linear);
        let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
        let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
        let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
        let light = 0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s;
        let a = 1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s;
        let b = 0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s;
        Lch {
            l: light,
            c: a.hypot(b),
            h: b.atan2(a),
        }
    }
}

impl Lch {
    fn within(self, least: f64, most: f64, chroma: f64) -> Lch {
        Lch {
            l: self.l.clamp(least, most),
            c: self.c.min(chroma),
            h: self.h,
        }
    }

    /// `part` of the way to `to`, in a straight line.
    fn towards(self, to: Lch, part: f64) -> Lch {
        let mix = |a: f64, b: f64| a + (b - a) * part;
        let a = mix(self.c * self.h.cos(), to.c * to.h.cos());
        let b = mix(self.c * self.h.sin(), to.c * to.h.sin());
        Lch {
            l: mix(self.l, to.l),
            c: a.hypot(b),
            h: b.atan2(a),
        }
    }

    /// The nearest colour a screen has: as light, and of this hue.
    fn colour(self) -> u32 {
        let mut c = self.c;
        loop {
            let (a, b) = (c * self.h.cos(), c * self.h.sin());
            let l = (self.l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
            let m = (self.l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
            let s = (self.l - 0.0894841775 * a - 1.291485548 * b).powi(3);
            let out = [
                4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
                -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
                -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
            ];
            if c > 0.001 && out.iter().any(|v| !(-0.0005..=1.0005).contains(v)) {
                c *= 0.97;
                continue;
            }
            return out.into_iter().fold(0, |all, v| {
                let v = v.clamp(0.0, 1.0);
                let v = if v <= 0.0031308 {
                    v * 12.92
                } else {
                    1.055 * v.powf(1.0 / 2.4) - 0.055
                };
                (all << 8) | (v * 255.0).round() as u32
            });
        }
    }
}

// ---- making them -------------------------------------------------------------------

impl Settings {
    /// The one that is on, if it is one of somebody's own.
    pub fn own_theme(&self) -> Option<&CustomTheme> {
        self.own_themes.iter().find(|t| t.palette() == self.palette)
    }

    /// Keep `theme`: a new one, or a change to one there is. It is what is
    /// worn then. None: there are too many.
    fn keep_theme(&mut self, mut theme: CustomTheme) -> Option<u32> {
        if theme.wish.id == 0 {
            let last = self.own_themes.iter().map(|t| t.wish.id).max();
            theme.wish.id = last.unwrap_or(0) + 1;
        }
        let (id, palette) = (theme.wish.id, theme.palette());
        match self.own_themes.iter().position(|t| t.wish.id == id) {
            Some(at) => self.own_themes[at] = theme,
            None if self.own_themes.len() < MOST => self.own_themes.push(theme),
            None => return None,
        }
        if self.palette != palette {
            // (A theme brings its own accent.)
            self.palette = palette;
            self.accent.clear();
        }
        Some(id)
    }

    fn drop_theme(&mut self, id: u32) {
        if self.own_theme().is_some_and(|t| t.wish.id == id) {
            self.palette = Settings::default().palette;
        }
        self.own_themes.retain(|t| t.wish.id != id);
    }
}

/// Wear `theme` at once, without keeping it: every move of a control comes
/// here. What it is let go at is saved.
#[tauri::command]
pub fn try_theme(app: AppHandle, theme: CustomTheme) {
    #[cfg(windows)]
    crate::win::frame::try_on(&theme);
    let _ = app.emit("theme-tried", theme);
}

/// Save it, under its name. Returns its number.
#[tauri::command]
pub fn save_theme(app: AppHandle, theme: CustomTheme) -> Result<u32, String> {
    let id = store::lock(&app).settings.keep_theme(theme);
    let id = id.ok_or("too many themes")?;
    changed(&app);
    Ok(id)
}

#[tauri::command]
pub fn delete_theme(app: AppHandle, id: u32) {
    store::lock(&app).settings.drop_theme(id);
    changed(&app);
}

fn changed(app: &AppHandle) {
    store::touch(app, Dirty::Settings);
    #[cfg(windows)]
    crate::win::frame::dress(app);
    crate::tabs::emit_chrome_data(app);
    let _ = app.emit("settings-changed", ());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(first: &str, second: &str, back: &str) -> Wish {
        Wish {
            first: first.into(),
            second: second.into(),
            back: back.into(),
            ..Default::default()
        }
    }

    #[test]
    fn colours_come_back_as_they_were() {
        for c in [0x000000, 0xffffff, 0xe07a3f, 0x00ff00, 0x0000ff, 0x808080] {
            assert_eq!(Lch::from(c).colour(), c, "{c:06x}");
        }
    }

    #[test]
    fn everything_can_be_read_whatever_is_chosen() {
        let steps = ["00", "55", "aa", "ff"];
        let all: Vec<String> = (0..64)
            .map(|i| {
                let [r, g, b] = [i / 16, i / 4 % 4, i % 4].map(|v: usize| steps[v]);
                format!("#{r}{g}{b}")
            })
            .collect();
        for (i, first) in all.iter().enumerate() {
            let (second, back) = (&all[i * 7 % 64], &all[i * 29 % 64]);
            for strength in [0, 65, 100] {
                for accent in ["", second] {
                    let wish = Wish {
                        strength,
                        accent: accent.into(),
                        ..of(first, second, back)
                    };
                    for dark in [true, false] {
                        let c = Colours::of(&wish, dark);
                        for place in [c.base, c.left, c.right].map(rgb) {
                            for on in [place, over(place, if dark { 0.075 } else { 0.55 })] {
                                let of = |c: u32| contrast(rgb(c), on);
                                let r = [of(c.text), of(c.dim), of(c.accent)];
                                let enough = r[0] >= 7.0 && r[1] >= 4.5 && r[2] >= 4.0;
                                assert!(enough, "{wish:?} {dark} {r:?}");
                            }
                        }
                        assert!(contrast(rgb(c.accent), rgb(c.label)) >= 4.5, "{wish:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_light_comes_from_where_it_is_set() {
        let at = |angle| {
            let Cast { first, second, .. } = Cast::of(&Wish {
                angle,
                ..Default::default()
            });
            assert!((first[0] + second[0] - 1.0).abs() < 1e-4, "opposite");
            first.map(|v| (v * 100.0).round() as i32)
        };
        assert_eq!(at(0), [50, -3]); // top
        assert_eq!(at(90), [103, 50]); // right
        assert_eq!(at(180), [50, 103]);
        assert_eq!(at(315), [-3, -3]); // the top left corner
    }

    #[test]
    fn people_have_as_many_as_they_like_under_names_of_theirs() {
        let named = |name: &str, id| {
            CustomTheme::from(Wish {
                id,
                name: name.into(),
                ..Default::default()
            })
        };
        let mut s = Settings {
            accent: "#57c785".into(),
            ..Default::default()
        };
        assert_eq!(s.keep_theme(named("Night drive", 0)), Some(1));
        assert_eq!(s.palette, "own-1");
        assert!(s.accent.is_empty());
        assert_eq!(s.keep_theme(named("  日本 \u{1f98a}\n ", 0)), Some(2));
        assert_eq!(s.own_theme().unwrap().wish.name, "日本 \u{1f98a}");
        // Another name for the first.
        s.keep_theme(named("Dawn", 1));
        let names = |s: &Settings| -> Vec<String> {
            let all = s.own_themes.iter();
            all.map(|t| t.wish.name.clone()).collect()
        };
        assert_eq!(names(&s), ["Dawn", "日本 \u{1f98a}"]);
        // One that isn't on goes; then the one that is.
        s.drop_theme(2);
        assert_eq!(s.palette, "own-1");
        s.drop_theme(1);
        assert_eq!((s.palette.as_str(), s.own_themes.len()), ("ink", 0));
        for _ in 0..MOST {
            assert!(s.keep_theme(named("", 0)).is_some());
        }
        assert_eq!(s.keep_theme(named("one more", 0)), None);
        assert_eq!(names(&s)[0], "My theme");
        assert_eq!(named(&"x".repeat(200), 0).wish.name.len(), LONGEST_NAME);
    }

    #[test]
    fn what_cannot_be_is_put_right() {
        let read = |json: &str| serde_json::from_str::<CustomTheme>(json).unwrap();
        let theme = read(r#"{"first":"red;}","second":"","angle":725,"strength":250,"css":1}"#);
        let whole = Wish::default();
        assert_eq!(theme.wish.first, whole.first);
        assert_eq!(theme.wish.second, whole.second);
        assert_eq!((theme.wish.angle, theme.wish.strength), (5, 100));
        // Saved and read again it is the same.
        let again = read(&serde_json::to_string(&theme).unwrap());
        assert_eq!(again, theme);
        let some = r#"{"own_themes":[{"id":4,"name":"A"},{"angle":"up"},7]}"#;
        let some: Settings = serde_json::from_str(some).unwrap();
        assert_eq!(some.own_themes.len(), 1);
        assert!(theme.css.dark.contains("--g-left:#") && !theme.css.dark.contains('}'));
    }
}
