//! `Text`: a `String` for the few big, short-lived texts of a refresh (rules
//! as JSON, 25 MB or so in all) whose memory really goes back to the system.
//!
//! What a program frees, macOS' allocator keeps for later until the whole
//! system runs short, and on macOS 27 it can't be asked to let go
//! (`malloc_zone_pressure_relief` does nothing): after a refresh Foxlite
//! would stay 70 MB bigger than before. So these texts get pages of their
//! own, which are unmapped as soon as they are dropped.

use std::io::{self, BufRead};
use std::ops::Deref;

use pages::Pages;

#[derive(Default)]
pub struct Text {
    /// The first `len` bytes are UTF-8.
    pages: Pages,
    len: usize,
}

impl Text {
    #[cfg(any(not(windows), test))]
    pub fn push_str(&mut self, s: &str) {
        self.push_bytes(s.as_bytes());
    }

    /// (Callers see to it that the whole is UTF-8 in the end.)
    fn push_bytes(&mut self, bytes: &[u8]) {
        let end = self.len + bytes.len();
        if end > self.pages.bytes().len() {
            // Untouched pages take no memory, so there is no harm in asking
            // for more than needed.
            self.pages.grow(end.next_power_of_two().max(1 << 20));
        }
        self.pages.bytes_mut()[self.len..end].copy_from_slice(bytes);
        self.len = end;
    }

    /// The next line of `from`, without its line break. `None`: no more.
    pub fn read_line(from: &mut impl BufRead) -> io::Result<Option<Text>> {
        let mut line = Text::default();
        loop {
            let buf = from.fill_buf()?;
            if buf.is_empty() && line.len == 0 {
                return Ok(None);
            }
            let end = buf.iter().position(|b| *b == b'\n');
            line.push_bytes(&buf[..end.unwrap_or(buf.len())]);
            let done = end.is_some() || buf.is_empty();
            let used = end.map_or(buf.len(), |i| i + 1);
            from.consume(used);
            if done {
                break;
            }
        }
        match std::str::from_utf8(&line.pages.bytes()[..line.len]) {
            Ok(_) => Ok(Some(line)),
            Err(e) => Err(io::Error::new(io::ErrorKind::InvalidData, e)),
        }
    }
}

impl Deref for Text {
    type Target = str;

    fn deref(&self) -> &str {
        // SAFETY: only ever filled from `&str`s, or checked by `read_line`
        // before anybody else sees it.
        unsafe { std::str::from_utf8_unchecked(&self.pages.bytes()[..self.len]) }
    }
}

#[cfg(unix)]
mod pages {
    use std::ptr::{self, NonNull};

    /// Zeroed memory straight from the system.
    pub struct Pages {
        start: NonNull<u8>,
        size: usize,
    }

    // SAFETY: owned memory, like a `Box<[u8]>`.
    unsafe impl Send for Pages {}
    unsafe impl Sync for Pages {}

    impl Default for Pages {
        fn default() -> Self {
            Pages {
                start: NonNull::dangling(),
                size: 0,
            }
        }
    }

    impl Pages {
        pub fn bytes(&self) -> &[u8] {
            // SAFETY: `size` mapped, zero-initialised bytes (or none).
            unsafe { std::slice::from_raw_parts(self.start.as_ptr(), self.size) }
        }

        pub fn bytes_mut(&mut self) -> &mut [u8] {
            // SAFETY: as above, and borrowed mutably.
            unsafe { std::slice::from_raw_parts_mut(self.start.as_ptr(), self.size) }
        }

        /// To `size` (> 0) bytes, keeping what is there.
        pub fn grow(&mut self, size: usize) {
            // SAFETY: a fresh private mapping, at an address of the system's
            // choosing.
            let start = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    size,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON,
                    -1,
                    0,
                )
            };
            let start = match NonNull::new(start.cast::<u8>()) {
                Some(start) if start.as_ptr().cast() != libc::MAP_FAILED => start,
                // Out of memory: what `String` would do.
                _ => std::alloc::handle_alloc_error(
                    std::alloc::Layout::array::<u8>(size)
                        .unwrap_or(std::alloc::Layout::new::<u8>()),
                ),
            };
            let mut new = Pages { start, size };
            let old = self.bytes();
            new.bytes_mut()[..old.len()].copy_from_slice(old);
            *self = new; // unmaps the old pages
        }
    }

    impl Drop for Pages {
        fn drop(&mut self) {
            if self.size > 0 {
                // SAFETY: our own mapping, and nothing borrows it any more.
                unsafe { libc::munmap(self.start.as_ptr().cast(), self.size) };
            }
        }
    }
}

#[cfg(not(unix))]
mod pages {
    #[derive(Default)]
    pub struct Pages(Vec<u8>);

    impl Pages {
        pub fn bytes(&self) -> &[u8] {
            &self.0
        }

        pub fn bytes_mut(&mut self) -> &mut [u8] {
            &mut self.0
        }

        pub fn grow(&mut self, size: usize) {
            self.0.resize(size, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_and_keeps_its_contents() {
        let mut text = Text::default();
        assert_eq!(&*text, "");
        let mut same = String::new();
        for i in 0..300_000 {
            let word = format!("{i}ü,");
            text.push_str(&word);
            same.push_str(&word);
        }
        assert!(text.len() > 2 << 20 && *text == *same);
    }

    #[test]
    fn reads_lines() {
        let long = "ä".repeat(1 << 20);
        let file = format!("one\n\n{long}\nlast");
        // (Pieces that split characters.)
        let mut from = io::BufReader::with_capacity(4097, file.as_bytes());
        for line in ["one", "", &long, "last"] {
            let got = Text::read_line(&mut from).unwrap().unwrap();
            assert!(*got == *line);
        }
        assert!(Text::read_line(&mut from).unwrap().is_none());
        assert!(Text::read_line(&mut &b"\xff\xfe\n"[..]).is_err());
    }
}
