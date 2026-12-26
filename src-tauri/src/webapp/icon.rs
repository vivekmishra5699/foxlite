//! The app's icon: a macOS-style rounded-rect plate (Big Sur+ grid: an
//! 824 pt plate on a 1024 pt canvas, soft shadow), with the site's icon on
//! it — full-bleed when the source is a full square picture (Apple touch
//! icons, maskable icons, anything with opaque corners), or centred as a
//! glyph when it is a bare logo on transparency. With no usable icon, the
//! first letter of the name on a coloured plate.
//!
//! Decoding uses ImageIO (PNG, JPEG, GIF, ICO and WebP only — sniffed,
//! size-checked from the header, decoded at most 1024 px; see `sniff` and
//! `pick_image`), drawing uses AppKit (`NSBitmapImageRep` encodes PNG), so
//! no image crate is needed. (On Windows it is WIC and Direct2D:
//! `win/icons.rs`.) The decisions — corners, content box, colours,
//! geometry — are pure functions over RGBA bytes, tested on their own.

/// What the icon is drawn from.
pub struct Source {
    pub bytes: Vec<u8>,
    /// Declared full-bleed (maskable / Apple touch icon).
    pub full_bleed: bool,
}

/// Name, colours and seed for the plate and the letter fallback.
pub struct Look {
    pub name: String,
    /// Stable seed for the letter colour (the host).
    pub seed: String,
    /// Manifest `background_color`, if any.
    pub background: Option<(u8, u8, u8)>,
    /// Manifest / meta `theme_color`, if any.
    pub theme: Option<(u8, u8, u8)>,
}

// ---- pure decisions -------------------------------------------------------------

/// Plate geometry on an `s`-px canvas: (inset, plate edge, corner radius).
/// (On Windows icons fill their square, but for a little.)
pub fn plate(s: f64) -> (f64, f64, f64) {
    let (margin, round) = if cfg!(windows) {
        (32.0, 0.2)
    } else {
        (100.0, 0.225)
    };
    let inset = s * margin / 1024.0;
    let edge = s - 2.0 * inset;
    (inset, edge, edge * round)
}

/// Alpha at (x, y) of a premultiplied RGBA bitmap.
fn alpha(rgba: &[u8], stride: usize, x: usize, y: usize) -> u8 {
    rgba.get(y * stride + x * 4 + 3).copied().unwrap_or(0)
}

/// Are all four corners (3×3 px blocks) opaque? Then the picture fills its
/// square and should fill the plate.
pub fn corners_opaque(rgba: &[u8], w: usize, h: usize, stride: usize) -> bool {
    if w < 8 || h < 8 {
        return false;
    }
    let block = |x0: usize, y0: usize| {
        let mut sum = 0u32;
        for y in y0..y0 + 3 {
            for x in x0..x0 + 3 {
                sum += alpha(rgba, stride, x, y) as u32;
            }
        }
        sum / 9
    };
    [(0, 0), (w - 3, 0), (0, h - 3), (w - 3, h - 3)]
        .iter()
        .all(|&(x, y)| block(x, y) >= 240)
}

/// Bounding box (x0, y0, x1, y1; exclusive ends, top-left origin) of the
/// visible pixels, or `None` when nothing is visible.
pub fn content_box(
    rgba: &[u8],
    w: usize,
    h: usize,
    stride: usize,
) -> Option<(usize, usize, usize, usize)> {
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            if alpha(rgba, stride, x, y) >= 24 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
}

/// Mean lightness (0…1) of the clearly visible pixels (premultiplied RGBA).
pub fn mean_luma(rgba: &[u8], w: usize, h: usize, stride: usize) -> Option<f64> {
    let (mut sum, mut n) = (0.0, 0u32);
    for y in 0..h {
        for x in 0..w {
            let i = y * stride + x * 4;
            let Some(px) = rgba.get(i..i + 4) else {
                continue;
            };
            if px[3] < 128 {
                continue;
            }
            let a = px[3] as f64 / 255.0;
            let c = |v: u8| (v as f64 / 255.0 / a).min(1.0);
            sum += 0.2126 * c(px[0]) + 0.7152 * c(px[1]) + 0.0722 * c(px[2]);
            n += 1;
        }
    }
    (n > 0).then_some(sum / n as f64)
}

pub(crate) fn luma((r, g, b): (u8, u8, u8)) -> f64 {
    (0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64) / 255.0
}

/// Plate colour behind a glyph: the manifest's background colour, else
/// white — unless the glyph itself is (nearly) white, which would vanish:
/// then the theme colour when dark enough, else a near-black.
pub fn plate_color(
    background: Option<(u8, u8, u8)>,
    theme: Option<(u8, u8, u8)>,
    glyph_luma: Option<f64>,
) -> (u8, u8, u8) {
    let bg = background.unwrap_or((255, 255, 255));
    let light_glyph = glyph_luma.is_some_and(|l| l > 0.88);
    if light_glyph && luma(bg) > 0.75 {
        return theme.filter(|t| luma(*t) < 0.5).unwrap_or((31, 31, 35));
    }
    bg
}

/// The letter for the fallback icon: the name's first letter or digit.
pub fn letter_of(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "W".into())
}

/// A pleasant plate colour picked from `seed` (stable per site).
pub fn letter_color(seed: &str) -> (u8, u8, u8) {
    const PALETTE: [(u8, u8, u8); 10] = [
        (0xD9, 0x7B, 0x32), // amber (Foxlite)
        (0x4C, 0x8D, 0xFF), // blue
        (0x3F, 0xAE, 0x9F), // teal
        (0x4C, 0xB2, 0x7A), // green
        (0x9B, 0x7C, 0xF0), // violet
        (0xE2, 0x67, 0x8F), // rose
        (0xE0, 0x5A, 0x47), // red
        (0x2A, 0x84, 0x52), // forest
        (0x24, 0x79, 0xAD), // ocean
        (0x6B, 0x67, 0x78), // graphite
    ];
    // FNV-1a: stable across runs and builds (unlike `DefaultHasher`).
    let mut h: u32 = 0x811c_9dc5;
    for b in seed.to_ascii_lowercase().bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    PALETTE[(h as usize) % PALETTE.len()]
}

/// How a decoded source is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plan {
    pub full_bleed: bool,
    /// Visible part of the source as fractions (x0, y0, x1, y1), top-left
    /// origin — transparent margins are trimmed for glyphs.
    pub crop: (f64, f64, f64, f64),
    /// Share of the plate a glyph's longer side takes.
    pub glyph_scale: f64,
    pub plate: (u8, u8, u8),
}

/// A premultiplied RGBA rendering of a source, stretched to a square.
pub struct Sample<'a> {
    pub rgba: &'a [u8],
    pub w: usize,
    pub h: usize,
    pub stride: usize,
}

/// Decide how to draw a source from a rendering of it, its pixel size and
/// aspect ratio.
pub fn plan(
    sample: &Sample,
    px: u32,
    aspect: f64,
    declared_full_bleed: bool,
    look: &Look,
) -> Option<Plan> {
    let Sample { rgba, w, h, stride } = *sample;
    let (x0, y0, x1, y1) = content_box(rgba, w, h, stride)?;
    let square = (0.9..=1.1).contains(&aspect);
    let full_bleed = square && (declared_full_bleed || corners_opaque(rgba, w, h, stride));
    let crop = if full_bleed {
        (0.0, 0.0, 1.0, 1.0)
    } else {
        (
            x0 as f64 / w as f64,
            y0 as f64 / h as f64,
            x1 as f64 / w as f64,
            y1 as f64 / h as f64,
        )
    };
    // Small sources are kept small so they don't turn to mush.
    let glyph_scale = if px >= 64 { 0.64 } else { 0.44 };
    Some(Plan {
        full_bleed,
        crop,
        glyph_scale,
        plate: plate_color(look.background, look.theme, mean_luma(rgba, w, h, stride)),
    })
}

/// Smallest source (px) worth drawing; anything smaller gets the letter.
pub const MIN_SOURCE_PX: u32 = 32;

// ---- what is decoded at all ---------------------------------------------------------
//
// Icons are chosen by the site and decoded in the browser process before the
// user has said yes, so only plain raster formats get that far, and only at a
// sane size: the type is sniffed from the bytes (never the server's type or
// the URL), the pixel size is read from the header with ImageIO before any
// pixel is decoded, and the picture is then decoded through ImageIO's
// thumbnail API at no more than the largest icon size.

/// Raster formats an icon is drawn from. Not SVG or PDF (AppKit would run
/// its vector engines on them), nor TIFF, HEIC, PSD and the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
    Gif,
    WebP,
    Ico,
}

impl Format {
    /// ImageIO's type identifier for the format (`CGImageSourceGetType`),
    /// which must agree with the sniffed one.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn uti(self) -> &'static str {
        match self {
            Format::Png => "public.png",
            Format::Jpeg => "public.jpeg",
            Format::Gif => "com.compuserve.gif",
            Format::WebP => "org.webmproject.webp",
            Format::Ico => "com.microsoft.ico",
        }
    }
}

/// The format of `bytes`, from their magic number.
pub fn sniff(bytes: &[u8]) -> Option<Format> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Format::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Format::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(Format::Gif)
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some(Format::WebP)
    } else if bytes.len() >= 6
        && bytes.starts_with(&[0, 0, 1, 0])
        && u16::from_le_bytes([bytes[4], bytes[5]]) > 0
    {
        // ICONDIR: reserved 0, type 1 (icon, not cursor), count > 0.
        Some(Format::Ico)
    } else {
        None
    }
}

/// Largest side (px) of a source picture the installer decodes. A 4 MB
/// file can claim (and, compressed, really hold) 20 000 × 20 000 px — over
/// a gigabyte once decoded.
pub const MAX_SOURCE_PX: u64 = 4096;

/// Most images a file may hold (an ICO's sizes) for it to be looked at.
pub const MAX_IMAGES: usize = 64;

/// Is a `w`×`h` px picture small enough to decode?
pub fn size_ok(w: u64, h: u64) -> bool {
    (1..=MAX_SOURCE_PX).contains(&w) && (1..=MAX_SOURCE_PX).contains(&h)
}

/// Which image of a file to draw, from each image's pixel size as its
/// header gives it (`None`: unknown): the largest — or nothing when there
/// are none, too many, or any of them is of unknown or excessive size.
pub fn pick_image(sizes: &[Option<(u64, u64)>]) -> Option<usize> {
    if sizes.is_empty() || sizes.len() > MAX_IMAGES {
        return None;
    }
    let mut best: Option<(usize, u64)> = None;
    for (i, s) in sizes.iter().enumerate() {
        let (w, h) = (*s)?;
        if !size_ok(w, h) {
            return None;
        }
        if best.is_none_or(|(_, area)| w * h > area) {
            best = Some((i, w * h));
        }
    }
    best.map(|(i, _)| i)
}

/// Largest size an icon is drawn at (`bundle::ICON_SIZES`): sources are
/// decoded at most this big.
pub const DECODE_PX: u64 = 1024;

// ---- AppKit ---------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;

    use objc2::encode::{Encode, Encoding};
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::{ns_string, NSPoint, NSRect, NSSize, NSString};

    use super::{
        letter_color, letter_of, pick_image, plan, plate, sniff, Format, Look, Plan, Source,
        DECODE_PX, MAX_IMAGES, MIN_SOURCE_PX,
    };

    /// NSCompositingOperationSourceOver / NSImageInterpolationHigh /
    /// NSBitmapImageFileTypePNG.
    const SOURCE_OVER: usize = 2;
    const INTERPOLATION_HIGH: usize = 3;
    const PNG: usize = 4;

    #[link(name = "ImageIO", kind = "framework")]
    extern "C" {
        fn CGImageSourceCreateWithData(data: *const c_void, options: *const c_void) -> *mut c_void;
        fn CGImageSourceGetType(source: *mut c_void) -> *const c_void;
        fn CGImageSourceGetCount(source: *mut c_void) -> usize;
        fn CGImageSourceCopyPropertiesAtIndex(
            source: *mut c_void,
            index: usize,
            options: *const c_void,
        ) -> *mut c_void;
        fn CGImageSourceCreateThumbnailAtIndex(
            source: *mut c_void,
            index: usize,
            options: *const c_void,
        ) -> *mut c_void;
        static kCGImagePropertyPixelWidth: *const c_void;
        static kCGImagePropertyPixelHeight: *const c_void;
        static kCGImageSourceShouldCache: *const c_void;
        static kCGImageSourceCreateThumbnailFromImageAlways: *const c_void;
        static kCGImageSourceCreateThumbnailWithTransform: *const c_void;
        static kCGImageSourceThumbnailMaxPixelSize: *const c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    /// An owned (+1) Core Foundation object, released on drop.
    struct Cf(*mut c_void);

    impl Drop for Cf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    /// A `CGImageRef` as an Objective-C argument (`^{CGImage=}`).
    #[repr(transparent)]
    struct CGImageRef(*mut c_void);

    unsafe impl Encode for CGImageRef {
        const ENCODING: Encoding = Encoding::Pointer(&Encoding::Struct("CGImage", &[]));
    }

    /// A CF constant (a CFString key) as an object.
    unsafe fn key(k: *const c_void) -> &'static AnyObject {
        &*(k as *const AnyObject)
    }

    /// An ImageIO source over `bytes` that holds an allowed format (sniffed,
    /// and confirmed by ImageIO), and the image of it to draw with its pixel
    /// size — read from the header, nothing decoded yet.
    unsafe fn inspect(bytes: &[u8]) -> Option<(Cf, usize, u64, u64)> {
        if bytes.is_empty() || bytes.len() > super::super::install::ICON_CAP {
            return None;
        }
        let format = sniff(bytes)?;
        let data: Retained<AnyObject> = msg_send![
            class!(NSData),
            dataWithBytes: bytes.as_ptr() as *const c_void,
            length: bytes.len()
        ];
        let no_cache: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), new];
        let off: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithBool: false];
        let _: () = msg_send![&*no_cache, setObject: &*off, forKey: key(kCGImageSourceShouldCache)];
        // NSData / NSDictionary and CFData / CFDictionary are toll-free
        // bridged.
        let source = Cf(CGImageSourceCreateWithData(
            Retained::as_ptr(&data) as *const c_void,
            Retained::as_ptr(&no_cache) as *const c_void,
        ));
        if source.0.is_null() {
            return None;
        }
        let kind = CGImageSourceGetType(source.0) as *const NSString;
        if kind.as_ref().is_none_or(|k| k.to_string() != format.uti()) {
            return None;
        }
        let count = CGImageSourceGetCount(source.0);
        // A GIF's frames share its size; only the first is drawn.
        let count = if format == Format::Gif {
            count.min(1)
        } else {
            count
        };
        if count > MAX_IMAGES {
            return None;
        }
        let sizes: Vec<Option<(u64, u64)>> = (0..count)
            .map(|i| {
                let props = Cf(CGImageSourceCopyPropertiesAtIndex(
                    source.0,
                    i,
                    std::ptr::null(),
                ));
                let dict = (props.0 as *const AnyObject).as_ref()?;
                let dim = |k: *const c_void| -> Option<u64> {
                    let n: *mut AnyObject = msg_send![dict, objectForKey: key(k)];
                    let n = n.as_ref()?;
                    let is_number: bool = msg_send![n, isKindOfClass: class!(NSNumber)];
                    if !is_number {
                        return None;
                    }
                    let v: i64 = msg_send![n, longLongValue];
                    u64::try_from(v).ok()
                };
                Some((
                    dim(kCGImagePropertyPixelWidth)?,
                    dim(kCGImagePropertyPixelHeight)?,
                ))
            })
            .collect();
        let index = pick_image(&sizes)?;
        let (w, h) = sizes[index]?;
        Some((source, index, w, h))
    }

    /// A blank (transparent) RGBA bitmap of `w`×`h` pixels.
    unsafe fn bitmap(w: usize, h: usize) -> Option<Retained<AnyObject>> {
        let rep: Option<Retained<AnyObject>> = msg_send![
            msg_send![class!(NSBitmapImageRep), alloc],
            initWithBitmapDataPlanes: std::ptr::null_mut::<*mut u8>(),
            pixelsWide: w as isize,
            pixelsHigh: h as isize,
            bitsPerSample: 8isize,
            samplesPerPixel: 4isize,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: ns_string!("NSDeviceRGBColorSpace"),
            bytesPerRow: 0isize,
            bitsPerPixel: 0isize
        ];
        let rep = rep?;
        let data: *mut u8 = msg_send![&*rep, bitmapData];
        let stride: isize = msg_send![&*rep, bytesPerRow];
        if data.is_null() || stride <= 0 {
            return None;
        }
        std::ptr::write_bytes(data, 0, stride as usize * h);
        Some(rep)
    }

    /// The bitmap's bytes and row stride.
    unsafe fn pixels(rep: &AnyObject, h: usize) -> (&[u8], usize) {
        let data: *mut u8 = msg_send![rep, bitmapData];
        let stride: isize = msg_send![rep, bytesPerRow];
        let stride = stride.max(0) as usize;
        if data.is_null() {
            return (&[], stride);
        }
        (std::slice::from_raw_parts(data, stride * h), stride)
    }

    /// Run `draw` with `rep` as the current graphics context.
    unsafe fn draw_into(rep: &AnyObject, draw: impl FnOnce()) -> bool {
        let ctx: Option<Retained<AnyObject>> = msg_send![
            class!(NSGraphicsContext),
            graphicsContextWithBitmapImageRep: rep
        ];
        let Some(ctx) = ctx else {
            return false;
        };
        let _: () = msg_send![class!(NSGraphicsContext), saveGraphicsState];
        let _: () = msg_send![class!(NSGraphicsContext), setCurrentContext: &*ctx];
        let _: () = msg_send![&*ctx, setImageInterpolation: INTERPOLATION_HIGH];
        draw();
        let _: () = msg_send![&*ctx, flushGraphics];
        let _: () = msg_send![class!(NSGraphicsContext), restoreGraphicsState];
        true
    }

    unsafe fn png_of(rep: &AnyObject) -> Option<Vec<u8>> {
        let props: Retained<AnyObject> = msg_send![class!(NSDictionary), dictionary];
        let data: Option<Retained<AnyObject>> =
            msg_send![rep, representationUsingType: PNG, properties: &*props];
        let data = data?;
        let len: usize = msg_send![&*data, length];
        let bytes: *const std::ffi::c_void = msg_send![&*data, bytes];
        if bytes.is_null() || len == 0 {
            return None;
        }
        Some(std::slice::from_raw_parts(bytes as *const u8, len).to_vec())
    }

    unsafe fn color(rgb: (u8, u8, u8), a: f64) -> Retained<AnyObject> {
        msg_send![
            class!(NSColor),
            colorWithSRGBRed: rgb.0 as f64 / 255.0,
            green: rgb.1 as f64 / 255.0,
            blue: rgb.2 as f64 / 255.0,
            alpha: a
        ]
    }

    /// A decoded source picture.
    struct Image {
        image: Retained<AnyObject>,
        /// Size in points (what drawing uses).
        size: NSSize,
        /// Pixel width of the source (before it was decoded smaller).
        px: u32,
    }

    /// Decode an allowed source (`inspect`) through ImageIO's thumbnail
    /// API, at most `DECODE_PX` on its longer side.
    unsafe fn decode(bytes: &[u8]) -> Option<Image> {
        let (source, index, w, h) = inspect(bytes)?;
        let opts: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), new];
        let yes: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithBool: true];
        let no: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithBool: false];
        let max: Retained<AnyObject> = msg_send![
            class!(NSNumber),
            numberWithUnsignedLongLong: w.max(h).min(DECODE_PX)
        ];
        for (k, v) in [
            (kCGImageSourceCreateThumbnailFromImageAlways, &yes),
            (kCGImageSourceCreateThumbnailWithTransform, &yes),
            (kCGImageSourceThumbnailMaxPixelSize, &max),
            (kCGImageSourceShouldCache, &no),
        ] {
            let _: () = msg_send![&*opts, setObject: &**v, forKey: key(k)];
        }
        let cg = Cf(CGImageSourceCreateThumbnailAtIndex(
            source.0,
            index,
            Retained::as_ptr(&opts) as *const c_void,
        ));
        if cg.0.is_null() {
            return None;
        }
        // NSZeroSize: the image's size in points is its pixel size.
        let image: Option<Retained<AnyObject>> = msg_send![
            msg_send![class!(NSImage), alloc],
            initWithCGImage: CGImageRef(cg.0),
            size: NSSize::new(0.0, 0.0)
        ];
        let image = image?;
        let size: NSSize = msg_send![&*image, size];
        if size.width < 1.0 || size.height < 1.0 {
            return None;
        }
        Some(Image {
            image,
            size,
            px: w as u32,
        })
    }

    /// Analyse a source: draw it stretched into a 96 px square and decide.
    unsafe fn analyse(img: &Image, declared_full_bleed: bool, look: &Look) -> Option<Plan> {
        const A: usize = 96;
        let rep = bitmap(A, A)?;
        let dst = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(A as f64, A as f64));
        if !draw_into(&rep, || draw_image(&img.image, dst, None)) {
            return None;
        }
        let (rgba, stride) = pixels(&rep, A);
        let sample = super::Sample {
            rgba,
            w: A,
            h: A,
            stride,
        };
        plan(
            &sample,
            img.px,
            img.size.width / img.size.height,
            declared_full_bleed,
            look,
        )
    }

    /// Draw `image` into `dst`; `src` (image points, bottom-left origin)
    /// picks a part of it (`None` = all).
    unsafe fn draw_image(image: &AnyObject, dst: NSRect, src: Option<NSRect>) {
        let src = src.unwrap_or(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)));
        let _: () = msg_send![
            image,
            drawInRect: dst,
            fromRect: src,
            operation: SOURCE_OVER,
            fraction: 1.0f64,
            respectFlipped: true,
            hints: std::ptr::null::<AnyObject>()
        ];
    }

    unsafe fn plate_path(s: f64) -> Retained<AnyObject> {
        let (inset, edge, radius) = plate(s);
        let rect = NSRect::new(NSPoint::new(inset, inset), NSSize::new(edge, edge));
        msg_send![
            class!(NSBezierPath),
            bezierPathWithRoundedRect: rect,
            xRadius: radius,
            yRadius: radius
        ]
    }

    /// Fill the plate (with its soft shadow on larger sizes).
    unsafe fn fill_plate(s: f64, fill: (u8, u8, u8)) -> Retained<AnyObject> {
        let path = plate_path(s);
        let _: () = msg_send![class!(NSGraphicsContext), saveGraphicsState];
        if s > 32.0 {
            let shadow: Retained<AnyObject> = msg_send![class!(NSShadow), new];
            let _: () = msg_send![&*shadow, setShadowOffset: NSSize::new(0.0, -s * 0.0098)];
            let _: () = msg_send![&*shadow, setShadowBlurRadius: s * 0.0195];
            let _: () = msg_send![&*shadow, setShadowColor: &*color((0, 0, 0), 0.3)];
            let _: () = msg_send![&*shadow, set];
        }
        let _: () = msg_send![&*color(fill, 1.0), setFill];
        let _: () = msg_send![&*path, fill];
        let _: () = msg_send![class!(NSGraphicsContext), restoreGraphicsState];
        path
    }

    /// The source on its plate, at `s` px.
    unsafe fn render_source(img: &Image, p: &Plan, s: f64) -> Option<Vec<u8>> {
        let rep = bitmap(s as usize, s as usize)?;
        let (inset, edge, _) = plate(s);
        let (iw, ih) = (img.size.width, img.size.height);
        let ok = draw_into(&rep, || {
            let path = fill_plate(
                s,
                if p.full_bleed {
                    (255, 255, 255)
                } else {
                    p.plate
                },
            );
            let _: () = msg_send![class!(NSGraphicsContext), saveGraphicsState];
            let _: () = msg_send![&*path, addClip];
            if p.full_bleed {
                // Aspect-fill the plate, cropping the longer side.
                let side = iw.min(ih);
                let src = NSRect::new(
                    NSPoint::new((iw - side) / 2.0, (ih - side) / 2.0),
                    NSSize::new(side, side),
                );
                let dst = NSRect::new(NSPoint::new(inset, inset), NSSize::new(edge, edge));
                draw_image(&img.image, dst, Some(src));
            } else {
                let (x0, y0, x1, y1) = p.crop;
                // Crop in image points (bottom-left origin).
                let src = NSRect::new(
                    NSPoint::new(x0 * iw, (1.0 - y1) * ih),
                    NSSize::new((x1 - x0) * iw, (y1 - y0) * ih),
                );
                let (cw, ch) = (src.size.width.max(1e-6), src.size.height.max(1e-6));
                let box_edge = edge * p.glyph_scale;
                let k = box_edge / cw.max(ch);
                let (dw, dh) = (cw * k, ch * k);
                let dst = NSRect::new(
                    NSPoint::new((s - dw) / 2.0, (s - dh) / 2.0),
                    NSSize::new(dw, dh),
                );
                draw_image(&img.image, dst, Some(src));
            }
            let _: () = msg_send![class!(NSGraphicsContext), restoreGraphicsState];
        });
        if !ok {
            return None;
        }
        png_of(&rep)
    }

    /// The letter fallback at `s` px.
    unsafe fn render_letter(look: &Look, s: f64) -> Option<Vec<u8>> {
        let rep = bitmap(s as usize, s as usize)?;
        let fill = look
            .theme
            .filter(|t| super::luma(*t) < 0.6)
            .unwrap_or_else(|| letter_color(&look.seed));
        let letter = letter_of(&look.name);
        let ok = draw_into(&rep, || {
            let _ = fill_plate(s, fill);
            let (_, edge, _) = plate(s);
            // NSFontWeightSemibold.
            let font: Retained<AnyObject> =
                msg_send![class!(NSFont), systemFontOfSize: edge * 0.56, weight: 0.3f64];
            let attrs: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), new];
            // NSFontAttributeName / NSForegroundColorAttributeName.
            let _: () = msg_send![&*attrs, setObject: &*font, forKey: ns_string!("NSFont")];
            let _: () = msg_send![
                &*attrs,
                setObject: &*color((255, 255, 255), 1.0),
                forKey: ns_string!("NSColor")
            ];
            let text = NSString::from_str(&letter);
            let size: NSSize = msg_send![&*text, sizeWithAttributes: &*attrs];
            // Centre the capital (not the line box): the baseline sits half
            // a cap height below the middle; the drawing origin is the line
            // box's bottom, a descender (negative) below the baseline.
            let cap: f64 = msg_send![&*font, capHeight];
            let descender: f64 = msg_send![&*font, descender];
            let at = NSPoint::new((s - size.width) / 2.0, (s - cap) / 2.0 + descender);
            let _: () = msg_send![&*text, drawAtPoint: at, withAttributes: &*attrs];
        });
        if !ok {
            return None;
        }
        png_of(&rep)
    }

    /// Are `bytes` an allowed picture (format, size) that decodes into
    /// something worth drawing? Its pixel size if so.
    pub fn probe(bytes: &[u8]) -> Option<u32> {
        autoreleasepool(|_| unsafe {
            let img = decode(bytes)?;
            (img.px >= MIN_SOURCE_PX).then_some(img.px)
        })
    }

    /// One icon at `s` px: the source when it decodes and has something to
    /// show, else the letter.
    pub fn render(src: Option<&Source>, look: &Look, s: u32) -> Option<Vec<u8>> {
        render_set_sizes(src, look, &[s]).and_then(|mut v| v.pop().map(|(_, png)| png))
    }

    /// The icon at every size in `sizes`.
    pub fn render_set_sizes(
        src: Option<&Source>,
        look: &Look,
        sizes: &[u32],
    ) -> Option<Vec<(u32, Vec<u8>)>> {
        autoreleasepool(|_| unsafe {
            let drawn = src.and_then(|src| {
                let img = decode(&src.bytes).filter(|i| i.px >= MIN_SOURCE_PX)?;
                let plan = analyse(&img, src.full_bleed, look)?;
                Some((img, plan))
            });
            let mut out = Vec::with_capacity(sizes.len());
            for &s in sizes {
                let png = match &drawn {
                    Some((img, plan)) => render_source(img, plan, s as f64),
                    None => render_letter(look, s as f64),
                }?;
                out.push((s, png));
            }
            Some(out)
        })
    }
}

#[cfg(windows)]
use crate::win::icons as imp;

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use super::{Look, Source};

    pub fn probe(_bytes: &[u8]) -> Option<u32> {
        None
    }
    pub fn render(_src: Option<&Source>, _look: &Look, _s: u32) -> Option<Vec<u8>> {
        None
    }
    pub fn render_set_sizes(
        _src: Option<&Source>,
        _look: &Look,
        _sizes: &[u32],
    ) -> Option<Vec<(u32, Vec<u8>)>> {
        None
    }
}

pub use imp::{probe, render, render_set_sizes};

#[cfg(test)]
mod tests {
    use super::*;

    /// An RGBA square: `f(x, y)` → pixel.
    fn img(n: usize, f: impl Fn(usize, usize) -> [u8; 4]) -> Vec<u8> {
        let mut v = Vec::with_capacity(n * n * 4);
        for y in 0..n {
            for x in 0..n {
                v.extend_from_slice(&f(x, y));
            }
        }
        v
    }

    fn look() -> Look {
        Look {
            name: "example".into(),
            seed: "example.com".into(),
            background: None,
            theme: None,
        }
    }

    #[test]
    fn only_raster_formats_are_sniffed() {
        let png = include_bytes!("../../icons/128x128.png");
        assert_eq!(sniff(png), Some(Format::Png));
        assert_eq!(
            sniff(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10]),
            Some(Format::Jpeg)
        );
        assert_eq!(sniff(b"GIF89a\x01\x00\x01\x00"), Some(Format::Gif));
        assert_eq!(sniff(b"GIF87a\x01\x00\x01\x00"), Some(Format::Gif));
        assert_eq!(sniff(b"RIFF\x1a\0\0\0WEBPVP8L"), Some(Format::WebP));
        assert_eq!(sniff(&[0, 0, 1, 0, 1, 0, 16, 16]), Some(Format::Ico));
        // Not: SVG (even with an XML prolog or as text/plain), PDF, a
        // cursor, an empty icon directory, RIFF that isn't WebP, TIFF, HTML.
        for bad in [
            &b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"[..],
            b"<?xml version=\"1.0\"?><svg/>",
            b"%PDF-1.7\n",
            &[0, 0, 2, 0, 1, 0, 16, 16],
            &[0, 0, 1, 0, 0, 0],
            b"RIFF\x1a\0\0\0WAVEfmt ",
            b"II*\0\x08\0\0\0",
            b"<!doctype html>",
            b"",
            b"\x89PN",
        ] {
            assert_eq!(sniff(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
        assert_eq!(Format::WebP.uti(), "org.webmproject.webp");
    }

    #[test]
    fn oversized_or_unknown_pictures_are_refused() {
        assert!(size_ok(1, 1) && size_ok(4096, 4096) && size_ok(4096, 1));
        assert!(!size_ok(4097, 16) && !size_ok(16, 4097));
        assert!(!size_ok(20_000, 20_000));
        assert!(!size_ok(0, 16) && !size_ok(16, 0));
        // The largest image of an icon file is drawn…
        assert_eq!(
            pick_image(&[Some((16, 16)), Some((256, 256)), Some((32, 32))]),
            Some(1)
        );
        assert_eq!(pick_image(&[Some((512, 512))]), Some(0));
        // …but one oversized or unreadable image refuses the file.
        assert_eq!(pick_image(&[Some((16, 16)), Some((20_000, 20_000))]), None);
        assert_eq!(pick_image(&[Some((16, 16)), None]), None);
        assert_eq!(pick_image(&[]), None);
        assert_eq!(pick_image(&vec![Some((16, 16)); MAX_IMAGES + 1]), None);
        assert_eq!(pick_image(&vec![Some((16, 16)); MAX_IMAGES]), Some(0));
    }

    /// A grayscale PNG of `w`×`h` px (zlib "stored" blocks, so no deflate
    /// is needed to make one).
    #[cfg(any(target_os = "macos", windows))]
    fn gray_png(w: u32, h: u32) -> Vec<u8> {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut c = 0xFFFF_FFFFu32;
            for &b in bytes {
                c ^= b as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 {
                        0xEDB8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    };
                }
            }
            !c
        }
        fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let mut body = kind.to_vec();
            body.extend_from_slice(data);
            out.extend_from_slice(&body);
            out.extend_from_slice(&crc32(&body).to_be_bytes());
        }
        // Each row: filter byte 0, then mid-grey pixels.
        let mut raw = Vec::new();
        for _ in 0..h {
            raw.push(0);
            raw.extend(std::iter::repeat_n(0x80u8, w as usize));
        }
        let mut z = vec![0x78, 0x01];
        let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
        for (i, b) in blocks.iter().enumerate() {
            z.push(u8::from(i + 1 == blocks.len()));
            z.extend_from_slice(&(b.len() as u16).to_le_bytes());
            z.extend_from_slice(&(!(b.len() as u16)).to_le_bytes());
            z.extend_from_slice(b);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &x in &raw {
            a = (a + x as u32) % 65_521;
            b = (b + a) % 65_521;
        }
        z.extend_from_slice(&((b << 16) | a).to_be_bytes());
        let mut ihdr = w.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut png, b"IHDR", &ihdr);
        chunk(&mut png, b"IDAT", &z);
        chunk(&mut png, b"IEND", &[]);
        png
    }

    /// The system's own decoder: allowed formats decode, the size limit holds
    /// before anything is decoded, SVG / PDF never reach a decoder.
    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn the_system_gates_type_and_size() {
        assert_eq!(probe(&gray_png(64, 64)), Some(64));
        assert_eq!(probe(&gray_png(4096, 1)), Some(4096));
        assert_eq!(probe(&gray_png(4097, 1)), None, "too wide");
        assert_eq!(probe(&gray_png(1, 4097)), None, "too tall");
        // A PNG inside an icon file decodes as the icon.
        let png = include_bytes!("../../icons/128x128.png");
        let mut ico = vec![0, 0, 1, 0, 1, 0, 0, 0, 0, 0, 1, 0, 32, 0];
        ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
        ico.extend_from_slice(&22u32.to_le_bytes());
        ico.extend_from_slice(png);
        assert_eq!(probe(&ico), Some(128));
        // …and an oversized PNG inside one is refused like a bare one.
        let big = gray_png(4097, 1);
        let mut big_ico = ico[..14].to_vec();
        big_ico.extend_from_slice(&(big.len() as u32).to_le_bytes());
        big_ico.extend_from_slice(&22u32.to_le_bytes());
        big_ico.extend_from_slice(&big);
        assert_eq!(probe(&big_ico), None);
        // A header without image data has no size: refused.
        let header_only = gray_png(64, 64);
        let ihdr_end = 8 + 25;
        let mut no_data = header_only[..ihdr_end].to_vec();
        no_data.extend_from_slice(&header_only[header_only.len() - 12..]);
        assert_eq!(probe(&no_data), None);
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512"><rect width="512" height="512" fill="red"/></svg>"#;
        assert_eq!(probe(svg), None, "SVG is never decoded");
        assert_eq!(
            probe(b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF"),
            None
        );
        // A file that claims to be PNG but isn't one, as the system sees it.
        assert_eq!(probe(b"\x89PNG\r\n\x1a\n<svg/>"), None);
    }

    #[test]
    fn full_squares_and_glyphs_are_told_apart() {
        let opaque = img(32, |_, _| [200, 10, 10, 255]);
        assert!(corners_opaque(&opaque, 32, 32, 128));
        // A disc on transparency: corners clear.
        let disc = img(32, |x, y| {
            let (dx, dy) = (x as f64 - 15.5, y as f64 - 15.5);
            if dx * dx + dy * dy < 100.0 {
                [0, 0, 0, 255]
            } else {
                [0, 0, 0, 0]
            }
        });
        assert!(!corners_opaque(&disc, 32, 32, 128));
        let (x0, y0, x1, y1) = content_box(&disc, 32, 32, 128).unwrap();
        assert!(
            x0 >= 5 && y0 >= 5 && x1 <= 27 && y1 <= 27,
            "{x0},{y0},{x1},{y1}"
        );
        assert!(content_box(&img(16, |_, _| [0; 4]), 16, 16, 64).is_none());
        let s = |rgba| Sample {
            rgba,
            w: 32,
            h: 32,
            stride: 128,
        };
        let p = plan(&s(&disc), 512, 1.0, false, &look()).unwrap();
        assert!(!p.full_bleed);
        assert!(p.crop.0 > 0.1 && p.crop.2 < 0.9, "margins trimmed");
        assert_eq!(p.glyph_scale, 0.64);
        let q = plan(&s(&opaque), 40, 1.0, false, &look()).unwrap();
        assert!(q.full_bleed);
        assert_eq!(q.crop, (0.0, 0.0, 1.0, 1.0));
        // Declared full-bleed, but a wide banner: drawn as a glyph.
        let wide = plan(&s(&disc), 512, 2.0, true, &look()).unwrap();
        assert!(!wide.full_bleed);
        // Small sources are drawn smaller.
        assert_eq!(
            plan(&s(&disc), 48, 1.0, false, &look())
                .unwrap()
                .glyph_scale,
            0.44
        );
    }

    #[test]
    fn white_glyphs_get_a_dark_plate() {
        let white = img(16, |x, _| if x < 8 { [255, 255, 255, 255] } else { [0; 4] });
        let l = mean_luma(&white, 16, 16, 64).unwrap();
        assert!(l > 0.99);
        assert_eq!(plate_color(None, None, Some(l)), (31, 31, 35));
        assert_eq!(plate_color(None, Some((10, 20, 60)), Some(l)), (10, 20, 60));
        assert_eq!(
            plate_color(None, Some((250, 250, 250)), Some(l)),
            (31, 31, 35)
        );
        assert_eq!(plate_color(None, None, Some(0.2)), (255, 255, 255));
        assert_eq!(plate_color(Some((1, 2, 3)), None, Some(0.2)), (1, 2, 3));
        // Premultiplied half-transparent white still reads as white.
        let half = img(4, |_, _| [128, 128, 128, 128]);
        assert!(mean_luma(&half, 4, 4, 16).unwrap() > 0.99);
        assert!(mean_luma(&img(4, |_, _| [0; 4]), 4, 4, 16).is_none());
    }

    #[test]
    fn letters_and_colours_are_stable() {
        assert_eq!(letter_of("gmail"), "G");
        assert_eq!(letter_of("  ✨ 2fa"), "2");
        assert_eq!(letter_of("é"), "É");
        assert_eq!(letter_of("—"), "W");
        assert_eq!(letter_color("github.com"), letter_color("GitHub.com"));
        let distinct: std::collections::HashSet<_> =
            ["a.com", "b.com", "c.com", "d.com", "e.com", "f.com"]
                .iter()
                .map(|s| letter_color(s))
                .collect();
        assert!(distinct.len() >= 3, "seeds spread over the palette");
    }

    #[cfg(not(windows))]
    #[test]
    fn plate_follows_the_macos_grid() {
        let (inset, edge, radius) = plate(1024.0);
        assert_eq!(inset, 100.0);
        assert_eq!(edge, 824.0);
        assert!((radius - 185.4).abs() < 0.1);
        let (i, e, _) = plate(16.0);
        assert!((i * 2.0 + e - 16.0).abs() < 1e-9);
    }

    /// Real rendering, off the main thread like the installer does:
    /// the app's own icon on a plate, and the letter fallback. Each PNG has
    /// the requested size and clear corners (outside the plate).
    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn renders_pngs_with_the_system() {
        let src = Source {
            bytes: include_bytes!("../../icons/128x128.png").to_vec(),
            full_bleed: false,
        };
        assert_eq!(probe(&src.bytes), Some(128));
        assert_eq!(probe(b"not an image"), None);
        let set = std::thread::spawn(move || {
            let l = look();
            let a = render_set_sizes(Some(&src), &l, &[16, 128, 1024]).unwrap();
            let b = render_set_sizes(None, &l, &[64]).unwrap();
            (a, b)
        })
        .join()
        .unwrap();
        for (s, png) in set.0.iter().chain(set.1.iter()) {
            assert_eq!(
                super::super::bundle::png_size(png),
                Some((*s, *s)),
                "size {s}"
            );
        }
        // A broken source falls back to the letter rather than failing.
        let junk = Source {
            bytes: vec![1, 2, 3],
            full_bleed: false,
        };
        let png = render(Some(&junk), &look(), 32).unwrap();
        assert_eq!(super::super::bundle::png_size(&png), Some((32, 32)));
        // …and only a broken one: the others are drawn.
        assert_eq!(png, render(None, &look(), 32).unwrap());
        for bytes in [
            include_bytes!("../../icons/128x128.png").to_vec(),
            gray_png(64, 64),
        ] {
            let whole = Source {
                bytes,
                full_bleed: false,
            };
            assert_ne!(png, render(Some(&whole), &look(), 32).unwrap());
        }
    }
}
