//! Pictures of pages, as `agent.rs` gets them from the DevTools protocol:
//! read, with parts painted over or cut out, made smaller and written again
//! (WIC). On a thread that may take its time.

use windows::core::Interface;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{
    CoCreateInstance, IStream, CLSCTX_INPROC_SERVER, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
};
use windows::Win32::UI::Shell::SHCreateMemStream;

use super::dialogs::Com;

type Res<T> = windows::core::Result<T>;

/// The most pixels taken (a page is never asked for at more).
const MOST: usize = 160_000_000;

/// Four bytes a pixel: blue, green, red and one that says nothing.
pub struct Picture {
    w: usize,
    h: usize,
    bgr: Vec<u8>,
}

/// (`Com` first: what is made with it goes before it.)
pub(super) fn factory() -> Res<(Com, IWICImagingFactory)> {
    let com = Com::new();
    let wic = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
    Ok((com, wic))
}

fn words(e: windows::core::Error) -> String {
    format!("the picture could not be made ({:#010x})", e.code().0)
}

impl Picture {
    pub fn read(png: &[u8]) -> Result<Picture, String> {
        read(png).map_err(words)
    }

    pub fn size(&self) -> (f64, f64) {
        (self.w as f64, self.h as f64)
    }

    /// Paint these boxes (x, y, width, height) grey.
    pub fn cover(&mut self, boxes: &[(f64, f64, f64, f64)]) {
        for &b in boxes {
            let (x, y, w, h) = self.within(b);
            for row in y..y + h {
                let from = (row * self.w + x) * 4;
                self.bgr[from..from + w * 4].fill(0x80);
            }
        }
    }

    /// The whole pixels of a box that are in the picture.
    fn within(&self, (x, y, w, h): (f64, f64, f64, f64)) -> (usize, usize, usize, usize) {
        let span = |at: f64, len: f64, all: usize| {
            let start = at.clamp(0.0, all as f64).floor() as usize;
            let end = (at + len).clamp(0.0, all as f64).ceil() as usize;
            (start, end.saturating_sub(start))
        };
        let ((x, w), (y, h)) = (span(x, w, self.w), span(y, h, self.h));
        (x, y, w, h)
    }

    /// Only this box of it.
    pub fn cut(&self, part: (f64, f64, f64, f64)) -> Result<Picture, String> {
        let (x, y, w, h) = self.within(part);
        if w == 0 || h == 0 {
            return Err("that part of the page is not in view".into());
        }
        let row = |r: usize| {
            let from = (r * self.w + x) * 4;
            &self.bgr[from..from + w * 4]
        };
        Ok(Picture {
            w,
            h,
            bgr: (y..y + h).flat_map(row).copied().collect(),
        })
    }

    /// As a PNG no wider than `width`: its bytes, width and height.
    pub fn png(&self, width: f64) -> Result<(Vec<u8>, u32, u32), String> {
        self.write(width).map_err(words)
    }

    fn write(&self, width: f64) -> Res<(Vec<u8>, u32, u32)> {
        let (w, h) = self.size();
        let (to_w, to_h) = match width.round().max(1.0) {
            most if w > most + 1.0 => (most, (h * most / w).round().max(1.0)),
            _ => (w, h),
        };
        let (to_w, to_h) = (to_w as u32, to_h as u32);
        let (_com, wic) = factory()?;
        unsafe {
            let whole = wic.CreateBitmapFromMemory(
                self.w as u32,
                self.h as u32,
                &GUID_WICPixelFormat32bppBGR,
                (self.w * 4) as u32,
                &self.bgr,
            )?;
            let source: IWICBitmapSource = if (to_w, to_h) == (self.w as u32, self.h as u32) {
                whole.cast()?
            } else {
                let small = wic.CreateBitmapScaler()?;
                small.Initialize(&whole, to_w, to_h, WICBitmapInterpolationModeFant)?;
                small.cast()?
            };
            let plain = wic.CreateFormatConverter()?;
            plain.Initialize(
                &source,
                &GUID_WICPixelFormat24bppBGR,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            let stream: IStream =
                SHCreateMemStream(None).ok_or_else(windows::core::Error::empty)?;
            let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
            let frame = frame.ok_or_else(windows::core::Error::empty)?;
            frame.Initialize(None)?;
            frame.SetSize(to_w, to_h)?;
            let mut format = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut format)?;
            frame.WriteSource(&plain, std::ptr::null())?;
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
            Ok((out, to_w, to_h))
        }
    }
}

fn read(png: &[u8]) -> Res<Picture> {
    let (_com, wic) = factory()?;
    unsafe {
        let stream = SHCreateMemStream(Some(png)).ok_or_else(windows::core::Error::empty)?;
        let decoder = wic.CreateDecoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        decoder.Initialize(&stream, WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        let (w, h) = (w as usize, h as usize);
        if w == 0 || h == 0 || w.saturating_mul(h) > MOST {
            return Err(windows::core::Error::empty());
        }
        let plain = wic.CreateFormatConverter()?;
        plain.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppBGR,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let mut bgr = vec![0u8; w * h * 4];
        plain.CopyPixels(std::ptr::null(), (w * 4) as u32, &mut bgr)?;
        Ok(Picture { w, h, bgr })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::policy::Covers;

    fn red(w: usize, h: usize) -> Picture {
        let bgr = [0, 0, 255, 0].repeat(w * h);
        Picture { w, h, bgr }
    }

    fn at(p: &Picture, x: usize, y: usize) -> [u8; 3] {
        let i = (y * p.w + x) * 4;
        [p.bgr[i + 2], p.bgr[i + 1], p.bgr[i]]
    }

    #[test]
    fn pictures_are_scaled_to_the_asked_width() {
        let (png, w, h) = red(400, 200).png(400.0).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!((w, h), (400, 200));
        let (png, w, h) = red(400, 200).png(100.0).unwrap();
        assert_eq!((w, h), (100, 50));
        let back = Picture::read(&png).unwrap();
        assert_eq!(back.size(), (100.0, 50.0));
        assert_eq!(at(&back, 50, 25), [255, 0, 0]);
        // Never larger than it is.
        let (_, w, h) = red(30, 20).png(300.0).unwrap();
        assert_eq!((w, h), (30, 20));
        assert!(Picture::read(b"no picture").is_err());
    }

    #[test]
    fn covers_are_painted_over() {
        // A field near the top left of a page of 200 × 100, at two pixels
        // for each of its own.
        let covers = |height: f64| {
            Covers::read(serde_json::json!({
                "width": 200, "height": height, "all": true, "boxes": [[20, 10, 50, 12]]
            }))
            .unwrap()
        };
        let mut p = red(400, 200);
        let (size, all) = (p.size(), (0.0, 0.0, 400.0, 200.0));
        p.cover(&covers(100.0).pixels(size, all, size).unwrap());
        for (x, y) in [(40, 20), (139, 20), (40, 43), (139, 43)] {
            assert_eq!(at(&p, x, y), [0x80; 3], "{x},{y} is still to be seen");
        }
        for (x, y) in [(30, 30), (150, 30), (90, 10), (90, 50), (90, 170)] {
            assert_eq!(at(&p, x, y), [255, 0, 0], "{x},{y} is not a field's");
        }
        assert!(covers(80.0).pixels(size, all, size).is_err());
        // Boxes that reach past the edges.
        p.cover(&[(390.0, -5.0, 100.0, 10.0), (500.0, 10.0, 5.0, 5.0)]);
        assert_eq!(at(&p, 399, 0), [0x80; 3]);
    }

    #[test]
    fn parts_are_cut_out() {
        let mut p = red(40, 30);
        p.cover(&[(10.0, 20.0, 5.0, 5.0)]);
        let part = p.cut((9.6, 19.6, 6.0, 6.0)).unwrap();
        assert_eq!(part.size(), (7.0, 7.0));
        assert_eq!(at(&part, 0, 0), [255, 0, 0]);
        assert_eq!(at(&part, 1, 1), [0x80; 3]);
        assert_eq!(at(&part, 5, 5), [0x80; 3]);
        assert_eq!(at(&part, 6, 6), [255, 0, 0]);
        assert!(p.cut((40.0, 0.0, 10.0, 10.0)).is_err());
    }
}
