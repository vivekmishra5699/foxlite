//! A web app's icon (`webapp/icon.rs`) with what Windows has for pictures:
//! WIC reads and writes them, Direct2D draws, DirectWrite sets the letter.

use windows::core::{Interface, GUID};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{
    CoCreateInstance, IStream, CLSCTX_INPROC_SERVER, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
};
use windows::Win32::UI::Shell::SHCreateMemStream;

use super::dialogs::Com;
use crate::webapp::icon::{
    letter_color, letter_of, luma, pick_image, plan, plate, sniff, Format, Look, Plan, Sample,
    Source, DECODE_PX, MAX_IMAGES, MIN_SOURCE_PX,
};

type Res<T> = windows::core::Result<T>;

/// What draws, on this thread.
struct Kit {
    wic: IWICImagingFactory,
    d2d: ID2D1Factory,
    write: IDWriteFactory,
    _com: Com,
}

impl Kit {
    fn new() -> Res<Kit> {
        let com = Com::new();
        unsafe {
            Ok(Kit {
                wic: CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?,
                d2d: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
                write: DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED)?,
                _com: com,
            })
        }
    }
}

fn container(format: Format) -> GUID {
    match format {
        Format::Png => GUID_ContainerFormatPng,
        Format::Jpeg => GUID_ContainerFormatJpeg,
        Format::Gif => GUID_ContainerFormatGif,
        Format::WebP => GUID_ContainerFormatWebp,
        Format::Ico => GUID_ContainerFormatIco,
    }
}

/// A picture that was read.
struct Image {
    bitmap: IWICBitmap,
    w: u32,
    h: u32,
    /// Its width in the file.
    px: u32,
}

/// `source` in the one format Direct2D and this file work with. Goes last:
/// WIC's scaler answers in another one (BGRA, not premultiplied) than it was
/// given.
fn premultiplied(kit: &Kit, source: &impl Interface) -> Res<IWICBitmapSource> {
    unsafe {
        let to = kit.wic.CreateFormatConverter()?;
        to.Initialize(
            &source.cast::<IWICBitmapSource>()?,
            &GUID_WICPixelFormat32bppPRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        to.cast()
    }
}

/// Read an allowed picture (`webapp::icon::sniff`), no larger than is ever
/// drawn. Its size is known, and found to be sane, before a pixel is
/// decoded.
fn decode(kit: &Kit, bytes: &[u8]) -> Option<Image> {
    if bytes.is_empty() || bytes.len() > crate::webapp::install::ICON_CAP {
        return None;
    }
    let format = sniff(bytes)?;
    unsafe {
        let stream = SHCreateMemStream(Some(bytes))?;
        // Only the reader for what it was found to be.
        let decoder = kit
            .wic
            .CreateDecoder(&container(format), std::ptr::null())
            .ok()?;
        decoder
            .Initialize(&stream, WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let count = match format {
            Format::Gif => 1, // (its frames share a size; the first is drawn)
            _ => decoder.GetFrameCount().ok()? as usize,
        };
        if count > MAX_IMAGES {
            return None;
        }
        let size = |i: usize| {
            let (mut w, mut h) = (0, 0);
            let frame = decoder.GetFrame(i as u32).ok()?;
            frame.GetSize(&mut w, &mut h).ok()?;
            Some((u64::from(w), u64::from(h)))
        };
        let sizes: Vec<_> = (0..count).map(size).collect();
        let index = pick_image(&sizes)?;
        let (w, h) = sizes[index]?;
        let frame = decoder.GetFrame(index as u32).ok()?;
        let rgba = premultiplied(kit, &frame).ok()?;
        let k = (DECODE_PX as f64 / w.max(h) as f64).min(1.0);
        let fit = |v: u64| ((v as f64 * k).round() as u32).max(1);
        let (sw, sh) = (fit(w), fit(h));
        let source: IWICBitmapSource = if k < 1.0 {
            let small = kit.wic.CreateBitmapScaler().ok()?;
            small
                .Initialize(&rgba, sw, sh, WICBitmapInterpolationModeFant)
                .ok()?;
            premultiplied(kit, &small).ok()?
        } else {
            rgba
        };
        let bitmap = kit
            .wic
            .CreateBitmapFromSource(&source, WICBitmapCacheOnLoad)
            .ok()?;
        Some(Image {
            bitmap,
            w: sw,
            h: sh,
            px: w as u32,
        })
    }
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x as f32,
        top: y as f32,
        right: (x + w) as f32,
        bottom: (y + h) as f32,
    }
}

fn color((r, g, b): (u8, u8, u8)) -> D2D1_COLOR_F {
    let c = |v: u8| f32::from(v) / 255.0;
    D2D1_COLOR_F {
        r: c(r),
        g: c(g),
        b: c(b),
        a: 1.0,
    }
}

/// A see-through square of `s` pixels with what `draw` puts on it.
fn draw(kit: &Kit, s: u32, paint: impl FnOnce(&ID2D1RenderTarget) -> Res<()>) -> Res<IWICBitmap> {
    unsafe {
        let to =
            kit.wic
                .CreateBitmap(s, s, &GUID_WICPixelFormat32bppPRGBA, WICBitmapCacheOnLoad)?;
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let target = kit.d2d.CreateWicBitmapRenderTarget(&to, &properties)?;
        target.BeginDraw();
        target.Clear(Some(&D2D1_COLOR_F::default()));
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let painted = paint(&target);
        target.EndDraw(None, None)?;
        painted?;
        Ok(to)
    }
}

/// Part `src` of `image` (in its pixels) onto `dst`, in small steps: a
/// picture shrunk to a fraction in one go would be jagged.
fn place(
    kit: &Kit,
    target: &ID2D1RenderTarget,
    image: &Image,
    src: (f64, f64, f64, f64),
    dst: D2D_RECT_F,
) -> Res<()> {
    let (x, y, w, h) = src;
    let part = WICRect {
        X: x.floor() as i32,
        Y: y.floor() as i32,
        Width: (w.round() as i32).clamp(1, image.w as i32 - x.floor() as i32),
        Height: (h.round() as i32).clamp(1, image.h as i32 - y.floor() as i32),
    };
    unsafe {
        let clip = kit.wic.CreateBitmapClipper()?;
        clip.Initialize(&image.bitmap, &part)?;
        let (dw, dh) = (dst.right - dst.left, dst.bottom - dst.top);
        let small = kit.wic.CreateBitmapScaler()?;
        small.Initialize(
            &clip,
            (dw.round() as u32).max(1),
            (dh.round() as u32).max(1),
            WICBitmapInterpolationModeFant,
        )?;
        let bitmap = target.CreateBitmapFromWicBitmap(&premultiplied(kit, &small)?, None)?;
        let how = D2D1_BITMAP_INTERPOLATION_MODE_LINEAR;
        target.DrawBitmap(&bitmap, Some(&dst), 1.0, how, None);
    }
    Ok(())
}

/// Do `f` with only the plate to draw on, which is filled with `fill`.
fn on_plate(
    kit: &Kit,
    target: &ID2D1RenderTarget,
    s: f64,
    fill: (u8, u8, u8),
    f: impl FnOnce() -> Res<()>,
) -> Res<()> {
    let (inset, edge, radius) = plate(s);
    let shape = D2D1_ROUNDED_RECT {
        rect: rect(inset, inset, edge, edge),
        radiusX: radius as f32,
        radiusY: radius as f32,
    };
    unsafe {
        let brush = target.CreateSolidColorBrush(&color(fill), None)?;
        target.FillRoundedRectangle(&shape, &brush);
        let mask: ID2D1Geometry = kit.d2d.CreateRoundedRectangleGeometry(&shape)?.cast()?;
        let layer = target.CreateLayer(None)?;
        let all = D2D1_LAYER_PARAMETERS {
            contentBounds: D2D_RECT_F {
                left: f32::MIN,
                top: f32::MIN,
                right: f32::MAX,
                bottom: f32::MAX,
            },
            geometricMask: std::mem::ManuallyDrop::new(Some(mask)),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: windows_numerics::Matrix3x2::identity(),
            opacity: 1.0,
            ..Default::default()
        };
        target.PushLayer(&all, &layer);
        let done = f();
        target.PopLayer();
        drop(std::mem::ManuallyDrop::into_inner(all.geometricMask));
        done
    }
}

/// How to draw a picture, from a look at a small copy of it.
fn analyse(kit: &Kit, image: &Image, full_bleed: bool, look: &Look) -> Option<Plan> {
    const A: usize = 96;
    let all = (0.0, 0.0, f64::from(image.w), f64::from(image.h));
    let to = rect(0.0, 0.0, A as f64, A as f64);
    let small = draw(kit, A as u32, |t| place(kit, t, image, all, to)).ok()?;
    let mut rgba = vec![0u8; A * A * 4];
    unsafe { small.CopyPixels(std::ptr::null(), (A * 4) as u32, &mut rgba) }.ok()?;
    let sample = Sample {
        rgba: &rgba,
        w: A,
        h: A,
        stride: A * 4,
    };
    let aspect = f64::from(image.w) / f64::from(image.h);
    plan(&sample, image.px, aspect, full_bleed, look)
}

fn picture(kit: &Kit, image: &Image, p: &Plan, s: u32) -> Res<IWICBitmap> {
    let size = f64::from(s);
    let (inset, edge, _) = plate(size);
    let (iw, ih) = (f64::from(image.w), f64::from(image.h));
    draw(kit, s, |t| {
        if p.full_bleed {
            // It fills the plate; of a longer side the middle.
            let side = iw.min(ih);
            let src = ((iw - side) / 2.0, (ih - side) / 2.0, side, side);
            let dst = rect(inset, inset, edge, edge);
            return on_plate(kit, t, size, (255, 255, 255), || {
                place(kit, t, image, src, dst)
            });
        }
        let (x0, y0, x1, y1) = p.crop;
        let (cw, ch) = ((x1 - x0) * iw, (y1 - y0) * ih);
        let k = edge * p.glyph_scale / cw.max(ch).max(1e-6);
        let (dw, dh) = (cw * k, ch * k);
        let dst = rect((size - dw) / 2.0, (size - dh) / 2.0, dw, dh);
        on_plate(kit, t, size, p.plate, || {
            place(kit, t, image, (x0 * iw, y0 * ih, cw, ch), dst)
        })
    })
}

fn letter(kit: &Kit, look: &Look, s: u32) -> Res<IWICBitmap> {
    let size = f64::from(s);
    let fill = look
        .theme
        .filter(|t| luma(*t) < 0.6)
        .unwrap_or_else(|| letter_color(&look.seed));
    let text: Vec<u16> = letter_of(&look.name).encode_utf16().collect();
    let (_, edge, _) = plate(size);
    let em = edge * 0.56;
    draw(kit, s, |t| {
        on_plate(kit, t, size, fill, || unsafe {
            let font = kit.write.CreateTextFormat(
                windows::core::w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                em as f32,
                windows::core::w!("en-us"),
            )?;
            font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            let side = s as f32;
            let line = kit.write.CreateTextLayout(&text, &font, side, side)?;
            // The capital in the middle, not its line: half its height
            // below the middle is the baseline. (Segoe UI's capitals are
            // 0.7 em high.)
            let mut metrics = [DWRITE_LINE_METRICS::default(); 4];
            let mut n = 0;
            line.GetLineMetrics(Some(&mut metrics), &mut n)?;
            let top = (size + em * 0.7) / 2.0 - f64::from(metrics[0].baseline);
            let white = t.CreateSolidColorBrush(&color((255, 255, 255)), None)?;
            let at = windows_numerics::Vector2 {
                X: 0.0,
                Y: top as f32,
            };
            t.DrawTextLayout(at, &line, &white, D2D1_DRAW_TEXT_OPTIONS_NONE);
            Ok(())
        })
    })
}

fn png(kit: &Kit, bitmap: &IWICBitmap) -> Res<Vec<u8>> {
    unsafe {
        let stream: IStream = SHCreateMemStream(None).ok_or_else(windows::core::Error::empty)?;
        let encoder = kit
            .wic
            .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or_else(windows::core::Error::empty)?;
        frame.Initialize(None)?;
        let straight = kit.wic.CreateFormatConverter()?;
        straight.Initialize(
            bitmap,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let mut format = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut format)?;
        frame.WriteSource(&straight, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
        let mut about = STATSTG::default();
        stream.Stat(&mut about, STATFLAG_NONAME)?;
        let mut out = vec![0u8; about.cbSize as usize];
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut got = 0;
        let to = out.as_mut_ptr().cast();
        stream.Read(to, out.len() as u32, Some(&mut got)).ok()?;
        out.truncate(got as usize);
        Ok(out)
    }
}

/// Is this a picture worth drawing? Its width if so.
pub fn probe(bytes: &[u8]) -> Option<u32> {
    // (The kit outlives the picture: with it goes what the picture is made
    // of.)
    let kit = Kit::new().ok()?;
    let image = decode(&kit, bytes)?;
    (image.px >= MIN_SOURCE_PX).then_some(image.px)
}

pub fn render(src: Option<&Source>, look: &Look, s: u32) -> Option<Vec<u8>> {
    render_set_sizes(src, look, &[s]).and_then(|mut v| v.pop().map(|(_, png)| png))
}

/// The icon at every size in `sizes`.
pub fn render_set_sizes(
    src: Option<&Source>,
    look: &Look,
    sizes: &[u32],
) -> Option<Vec<(u32, Vec<u8>)>> {
    let kit = Kit::new().ok()?;
    let drawn = src.and_then(|src| {
        let image = decode(&kit, &src.bytes).filter(|i| i.px >= MIN_SOURCE_PX)?;
        let plan = analyse(&kit, &image, src.full_bleed, look)?;
        Some((image, plan))
    });
    let one = |s: u32| {
        let bitmap = match &drawn {
            Some((image, plan)) => picture(&kit, image, plan, s),
            None => letter(&kit, look, s),
        };
        match bitmap.and_then(|b| png(&kit, &b)) {
            Ok(png) => Some((s, png)),
            Err(e) => {
                crate::dbg_log!("web app: an icon of {s} px: {e}");
                None
            }
        }
    };
    sizes.iter().map(|s| one(*s)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A square PNG of one colour (premultiplied RGBA).
    fn square(kit: &Kit, px: u32, rgba: [u8; 4]) -> Vec<u8> {
        let all = rgba.repeat((px * px) as usize);
        let format = GUID_WICPixelFormat32bppPRGBA;
        let bitmap = unsafe {
            kit.wic
                .CreateBitmapFromMemory(px, px, &format, px * 4, &all)
                .unwrap()
        };
        png(kit, &bitmap).unwrap()
    }

    /// What `render` makes of it at `s` px: the pixels in the corner and in
    /// the middle.
    fn drawn(kit: &Kit, bytes: Vec<u8>, s: u32) -> [[u8; 4]; 2] {
        let look = Look {
            name: "example".into(),
            seed: "example.com".into(),
            background: Some((255, 255, 255)),
            theme: None,
        };
        let source = Source {
            bytes,
            full_bleed: false,
        };
        let made = decode(kit, &render(Some(&source), &look, s).unwrap()).unwrap();
        [0, s as i32 / 2].map(|at| {
            let mut one = [0; 4];
            let at = WICRect {
                X: at,
                Y: at,
                Width: 1,
                Height: 1,
            };
            unsafe { made.bitmap.CopyPixels(&at, 4, &mut one).unwrap() };
            one
        })
    }

    #[test]
    fn a_picture_is_drawn_in_its_colours() {
        let kit = Kit::new().unwrap();
        // Smaller than it is drawn, and so large that it is read smaller.
        for px in [64, 1024, DECODE_PX as u32 * 2] {
            for s in [16, 256] {
                let [corner, middle] = drawn(&kit, square(&kit, px, [200, 100, 20, 255]), s);
                assert_eq!(corner, [0; 4], "{px} px at {s}: outside the plate");
                assert_eq!(middle, [200, 100, 20, 255], "{px} px at {s}");
            }
            // Half see-through red on the white plate.
            let [_, [r, g, b, a]] = drawn(&kit, square(&kit, px, [128, 0, 0, 128]), 256);
            assert!(r > 250 && a == 255, "{px} px: {r} {a}");
            assert!((125..=130).contains(&g) && g == b, "{px} px: {g} {b}");
        }
    }
}
