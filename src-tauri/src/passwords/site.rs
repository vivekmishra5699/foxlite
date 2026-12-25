//! Which site a saved password belongs to, and on which pages it may be
//! offered.
//!
//! A password is kept for an *origin* — scheme, host, port — taken from
//! WebKit (`WKFrameInfo.securityOrigin`), never from what a page says. It is
//! offered on that origin, on the same host with or without `www.`, and on
//! the https version of a site it was saved on over http. Never the other
//! way round: what was saved over https isn't offered on an unencrypted
//! page, and other subdomains get nothing (`evil.github.io` is not
//! `you.github.io`).

use url::{Host, Url};

/// Scheme, host and port of a page or frame.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Site {
    https: bool,
    /// Lower-case, punycode; IPv6 in brackets.
    host: String,
    port: u16,
}

/// How well a saved site fits a page (lower is better).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fit {
    Exact,
    /// `www.example.com` and `example.com`.
    Www,
    /// Saved over http, the page is https.
    Upgraded,
}

impl Site {
    /// From an address or an origin; only http(s) sites have one.
    pub fn parse(url: &str) -> Option<Site> {
        let url = Url::parse(url.trim()).ok()?;
        let https = match url.scheme() {
            "https" => true,
            "http" => false,
            _ => return None,
        };
        let host = match url.host()? {
            Host::Ipv6(ip) => format!("[{ip}]"),
            other => other.to_string(),
        };
        let host = host.trim_end_matches('.').to_string();
        (!host.is_empty()).then_some(Site {
            https,
            host,
            port: url.port_or_known_default()?,
        })
    }

    /// From the parts of a `WKSecurityOrigin` / `NSURLProtectionSpace`
    /// (port 0 = the scheme's default).
    pub fn from_parts(scheme: &str, host: &str, port: i64) -> Option<Site> {
        if host.is_empty() || host.contains(['/', '@', '?', '#', '\\']) {
            return None;
        }
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        match port {
            0 => Site::parse(&format!("{scheme}://{host}/")),
            1..=65535 => Site::parse(&format!("{scheme}://{host}:{port}/")),
            _ => None,
        }
    }

    /// What a person typed in Settings: an address, or just a host (https).
    pub fn typed(text: &str) -> Option<Site> {
        let text = text.trim();
        if text.contains("://") {
            return Site::parse(text);
        }
        (!text.is_empty() && !text.contains(char::is_whitespace))
            .then(|| Site::parse(&format!("https://{text}")))
            .flatten()
    }

    /// `https://example.com`, `http://localhost:3000`.
    /// The host, IPv6 without brackets.
    pub fn host(&self) -> &str {
        self.host.trim_matches(['[', ']'])
    }

    pub fn origin(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        format!("{scheme}://{}", self.name())
    }

    /// `example.com`, `localhost:3000`: what people read.
    pub fn name(&self) -> String {
        if self.port == if self.https { 443 } else { 80 } {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn bare_host(&self) -> &str {
        self.host
            .strip_prefix("www.")
            .filter(|rest| rest.contains('.'))
            .unwrap_or(&self.host)
    }

    /// May a password saved for `self` be offered on `page`?
    pub fn fits(&self, page: &Site) -> Option<Fit> {
        if self == page {
            return Some(Fit::Exact);
        }
        if self.bare_host() != page.bare_host() {
            return None;
        }
        if self.https == page.https && self.port == page.port {
            return Some(Fit::Www);
        }
        let upgraded = !self.https && self.port == 80 && page.https && page.port == 443;
        upgraded.then_some(Fit::Upgraded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(s: &str) -> Site {
        Site::parse(s).unwrap()
    }

    #[test]
    fn sites_come_from_web_addresses_only() {
        assert_eq!(
            site("https://Example.COM/login?x=1").origin(),
            "https://example.com"
        );
        assert_eq!(site("http://localhost:3000/a").name(), "localhost:3000");
        assert_eq!(site("https://example.com:443/").name(), "example.com");
        assert_eq!(
            site("https://bücher.example/").name(),
            "xn--bcher-kva.example"
        );
        assert_eq!(site("https://example.com./").name(), "example.com");
        assert_eq!(site("https://[::1]:8443/").origin(), "https://[::1]:8443");
        for bad in [
            "file:///etc/passwd",
            "tauri://localhost",
            "about:blank",
            "data:text/html,x",
            "",
            "example.com",
        ] {
            assert_eq!(Site::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn webkit_origin_parts() {
        let s = |a, b, c| Site::from_parts(a, b, c).map(|s| s.origin());
        assert_eq!(s("https", "example.com", 0).unwrap(), "https://example.com");
        assert_eq!(
            s("https", "example.com", 443).unwrap(),
            "https://example.com"
        );
        assert_eq!(s("http", "::1", 8080).unwrap(), "http://[::1]:8080");
        // A sandboxed frame has an opaque origin: no host.
        assert_eq!(s("", "", 0), None);
        assert_eq!(s("https", "", 0), None);
        assert_eq!(s("https", "a@evil.example", 0), None);
        assert_eq!(s("https", "example.com", 70000), None);
    }

    #[test]
    fn typed_sites() {
        assert_eq!(
            Site::typed(" example.com ").unwrap().origin(),
            "https://example.com"
        );
        assert_eq!(
            Site::typed("http://router.local/x").unwrap().origin(),
            "http://router.local"
        );
        assert_eq!(Site::typed("two words"), None);
        assert_eq!(Site::typed(""), None);
        assert_eq!(Site::typed("ftp://x.example"), None);
    }

    #[test]
    fn where_a_password_may_be_offered() {
        let fits = |saved: &str, page: &str| site(saved).fits(&site(page));
        assert_eq!(
            fits("https://a.example", "https://a.example/x"),
            Some(Fit::Exact)
        );
        assert_eq!(
            fits("https://a.example", "https://www.a.example"),
            Some(Fit::Www)
        );
        assert_eq!(
            fits("https://www.a.example", "https://a.example"),
            Some(Fit::Www)
        );
        assert_eq!(
            fits("http://a.example", "https://a.example"),
            Some(Fit::Upgraded)
        );
        // Never from https down to http.
        assert_eq!(fits("https://a.example", "http://a.example"), None);
        // Other hosts, subdomains, ports and lookalikes: nothing.
        for (saved, page) in [
            ("https://a.example", "https://login.a.example"),
            ("https://login.a.example", "https://a.example"),
            ("https://you.github.io", "https://evil.github.io"),
            ("https://a.example", "https://a.example:8443"),
            ("http://localhost:3000", "http://localhost:4000"),
            ("http://a.example:8080", "https://a.example"),
            ("https://a.example", "https://a.example.evil.example"),
            ("https://xn--a.example", "https://a.example"),
            ("https://www.com", "https://com"),
        ] {
            let (s, p) = (Site::parse(saved), Site::parse(page));
            if let (Some(s), Some(p)) = (s, p) {
                assert_eq!(s.fits(&p), None, "{saved} on {page}");
            }
        }
        assert!(Fit::Exact < Fit::Www && Fit::Www < Fit::Upgraded);
    }
}
