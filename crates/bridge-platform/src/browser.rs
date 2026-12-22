//! What a browser source shows, as a [`BrowserKey`], and which addresses it may open.
//!
//! The address of an overlay often holds a secret (an alert box token). Nothing here prints more
//! than scheme and host: not `Debug`, not an error, not a log line.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use bridge_project::{BrowserSource, address_origin};

use crate::live::LiveError;

/// The longest address Studio accepts.
pub const MAX_ADDRESS_LEN: usize = 2048;

pub use bridge_contract::source_error_code::{BROWSER_CRASHED, PAGE_FAILED};

/// The longest side of a page in pixels. A key can ask for any size, and every page gets textures.
pub const MAX_PAGE_SIDE: u32 = 4096;

/// Pages that consumers show at once, at most.
pub(crate) const MAX_SHOWN_PAGES: usize = 8;

/// Pixels of all pages that consumers show, together: four 4K pages (3840 by 2160), about 400 MB of
/// shared textures.
pub(crate) const MAX_SHOWN_PIXELS: u64 = 4 * 3840 * 2160;

/// Pages nobody shows that stay open for their linger time, at most. The oldest close first.
pub(crate) const MAX_IDLE_PAGES: usize = 8;

/// Whether one more shown page of `page` pixels fits beside the pages `shown`. Idle pages are not
/// in `shown`. `unsupported` when it does not. The text never holds an address.
pub(crate) fn admit(shown: impl IntoIterator<Item = (u32, u32)>, page: (u32, u32)) -> Result<(), LiveError> {
    let area = |(width, height): (u32, u32)| u64::from(width) * u64::from(height);
    let (count, pixels) = shown.into_iter().fold((0_usize, 0_u64), |(count, pixels), size| {
        (count + 1, pixels + area(size))
    });
    let why = if count >= MAX_SHOWN_PAGES {
        format!("at most {MAX_SHOWN_PAGES} pages can be shown at once")
    } else if pixels + area(page) > MAX_SHOWN_PIXELS {
        format!("the pages shown at once may hold at most {MAX_SHOWN_PIXELS} pixels")
    } else {
        return Ok(());
    };
    Err(LiveError {
        code: bridge_contract::source_error_code::UNSUPPORTED,
        message: why,
    })
}

/// Whether one more page of `page` pixels fits beside the pages `shown`, by the limits
/// [`SourceManager`](crate::SourceManager) applies. The scene preview asks before it opens a page,
/// so that it takes no room a Program page needs.
pub fn pages_fit(shown: impl IntoIterator<Item = (u32, u32)>, page: (u32, u32)) -> bool {
    admit(shown, page).is_ok()
}

/// Where the browser engine keeps its files, and which port is Bridge's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserSettings {
    /// A folder for the browser's user data, used by this Bridge only (`{local data}/browser/{port}`).
    pub data_folder: std::path::PathBuf,
    /// The port Bridge listens on. The page rules (S4) keep pages away from it.
    pub bridge_port: u16,
}

/// Why an address is refused. The text never holds the address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    /// No address.
    #[error("the page has no address")]
    Empty,
    /// More than [`MAX_ADDRESS_LEN`] characters.
    #[error("the page address is longer than {MAX_ADDRESS_LEN} characters")]
    TooLong,
    /// White space or a control character inside.
    #[error("the page address holds white space or a control character")]
    Whitespace,
    /// Not `http://` or `https://`.
    #[error("the page address is not an http or https address")]
    Scheme,
    /// A user name or password in front of the host.
    #[error("the page address holds a user name or password")]
    Credentials,
    /// No host, a host that is not plain ASCII, or a port that is not a number.
    #[error("the page address has no usable host")]
    Host,
    /// A loopback host on the port Bridge listens on.
    #[error("the page address points at Bridge itself")]
    BridgeItself,
}

/// An address that passed [`check_address`]: trimmed, `http(s)://`, with a host.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PageAddress(String);

impl PageAddress {
    /// The whole address, for the browser engine only. Never log it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PageAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&address_origin(&self.0))
    }
}

/// Whether `address` may be the main address of a page, and the address to open.
///
/// Studio's rules (`isBrowserPageUrl`) plus: `://` after the scheme, no user or password, a plain
/// ASCII host, and not a loopback host on `bridge_port`. A name that only resolves to loopback is
/// not seen here.
pub fn check_address(address: &str, bridge_port: u16) -> Result<PageAddress, AddressError> {
    parse(address, Some(bridge_port))
}

/// [`check_address`], where `bridge_port` is `None` when Bridge's own port is not to be refused.
fn parse(address: &str, bridge_port: Option<u16>) -> Result<PageAddress, AddressError> {
    let address = address.trim();
    if address.is_empty() {
        return Err(AddressError::Empty);
    }
    // Studio counts UTF-16 units, as JavaScript does.
    if address.encode_utf16().count() > MAX_ADDRESS_LEN {
        return Err(AddressError::TooLong);
    }
    if address.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(AddressError::Whitespace);
    }
    let lower_start = |prefix: &str| {
        address
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    };
    let (rest, default_port) = if lower_start("https://") {
        (&address["https://".len()..], 443)
    } else if lower_start("http://") {
        (&address["http://".len()..], 80)
    } else {
        return Err(AddressError::Scheme);
    };
    // A backslash ends the authority in a browser, as a slash does. Do not guess which.
    let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    if rest[end..].starts_with('\\') {
        return Err(AddressError::Host);
    }
    let authority = &rest[..end];
    if authority.contains('@') {
        return Err(AddressError::Credentials);
    }
    let (host, port) = host_and_port(authority, default_port)?;
    if bridge_port == Some(port) && host.is_loopback() {
        return Err(AddressError::BridgeItself);
    }
    Ok(PageAddress(address.to_owned()))
}

/// Whether a request of a page, to `http`, `https`, `ws` or `wss`, goes to a loopback host on
/// `bridge_port`. A user name in front of the host does not hide it, and an address whose host
/// cannot be read counts as yes: the page rules refuse what they cannot place.
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the page rules of the Windows engine")
)]
pub(crate) fn points_at_bridge(uri: &str, bridge_port: u16) -> bool {
    let uri = uri.trim();
    let starts = |prefix: &str| {
        uri.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    };
    let (rest, default_port) = if starts("https://") {
        (&uri["https://".len()..], 443)
    } else if starts("http://") {
        (&uri["http://".len()..], 80)
    } else if starts("wss://") {
        (&uri["wss://".len()..], 443)
    } else if starts("ws://") {
        (&uri["ws://".len()..], 80)
    } else {
        return false;
    };
    let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let authority = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    match host_and_port(authority, default_port) {
        Ok((host, port)) => port == bridge_port && host.is_loopback(),
        Err(_) => true,
    }
}

/// The host and port of an authority without a user name.
fn host_and_port(authority: &str, default_port: u16) -> Result<(Host, u16), AddressError> {
    let (host, port) = if let Some(inside) = authority.strip_prefix('[') {
        let (inside, after) = inside.split_once(']').ok_or(AddressError::Host)?;
        let port = match after {
            "" => None,
            after => Some(after.strip_prefix(':').ok_or(AddressError::Host)?),
        };
        (
            Host::V6(inside.parse::<Ipv6Addr>().map_err(|_| AddressError::Host)?),
            port,
        )
    } else {
        let (name, port) = match authority.rsplit_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (authority, None),
        };
        (host_name(name)?, port)
    };
    let port = match port {
        None | Some("") => default_port,
        Some(digits) if digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            digits.parse::<u16>().map_err(|_| AddressError::Host)?
        }
        Some(_) => return Err(AddressError::Host),
    };
    Ok((host, port))
}

/// The host of an address, as far as the loopback check needs to know it.
enum Host {
    /// A name that is not a number.
    Name {
        loopback: bool,
    },
    V4(Ipv4Addr),
    V6(Ipv6Addr),
}

impl Host {
    fn is_loopback(&self) -> bool {
        // `0.0.0.0/8` reaches this computer on Windows, and so does `::`.
        let local = |address: Ipv4Addr| address.is_loopback() || address.octets()[0] == 0;
        match self {
            Self::Name { loopback } => *loopback,
            Self::V4(address) => local(*address),
            Self::V6(address) => {
                address.is_loopback() || address.is_unspecified() || address.to_ipv4().is_some_and(local)
            }
        }
    }
}

/// A host that is not in brackets: a name, or an IPv4 address in any form a browser reads
/// (`127.1`, `2130706433`, `0x7f.1`, `0177.0.0.1`).
fn host_name(name: &str) -> Result<Host, AddressError> {
    let name = name.to_ascii_lowercase();
    let name = name.trim_end_matches('.');
    let plain = !name.is_empty()
        && name.is_ascii()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.' || byte == b'_');
    if !plain || name.starts_with('.') || name.contains("..") {
        return Err(AddressError::Host);
    }
    let last = name.rsplit('.').next().unwrap_or_default();
    if !is_number(last) {
        return Ok(Host::Name {
            loopback: name == "localhost" || name.ends_with(".localhost"),
        });
    }
    // The last label is a number: a browser reads the whole host as an IPv4 address or refuses it.
    let parts: Vec<&str> = name.split('.').collect();
    if parts.len() > 4 {
        return Err(AddressError::Host);
    }
    let mut value: u64 = 0;
    for (index, part) in parts.iter().enumerate() {
        let number = number(part).ok_or(AddressError::Host)?;
        if index + 1 == parts.len() {
            let room = 1_u64 << (8 * (5 - parts.len()));
            if number >= room {
                return Err(AddressError::Host);
            }
            value = (value << (8 * (5 - parts.len()))) | number;
        } else {
            if number > 255 {
                return Err(AddressError::Host);
            }
            value = (value << 8) | number;
        }
    }
    let value = u32::try_from(value).map_err(|_| AddressError::Host)?;
    Ok(Host::V4(Ipv4Addr::from(value)))
}

/// Whether a label is written as a number: decimal, `0x` hexadecimal or leading-zero octal.
fn is_number(label: &str) -> bool {
    match label.strip_prefix("0x") {
        Some(hex) => hex.bytes().all(|byte| byte.is_ascii_hexdigit()),
        None => !label.is_empty() && label.bytes().all(|byte| byte.is_ascii_digit()),
    }
}

/// The value of a numeric label, `None` when it is empty of digits or too large.
fn number(label: &str) -> Option<u64> {
    let (digits, radix) = if let Some(hex) = label.strip_prefix("0x") {
        (hex, 16)
    } else if label.len() > 1 && label.starts_with('0') {
        (&label[1..], 8)
    } else {
        (label, 10)
    };
    if digits.is_empty() {
        // `0x` alone is zero, as in a browser.
        return (radix == 16).then_some(0);
    }
    u64::from_str_radix(digits, radix).ok()
}

/// Whether a frame inside a page may navigate to `address`: `http(s)`, `about:`, `data:`, `blob:`.
pub fn check_frame_address(address: &str) -> bool {
    ["http://", "https://", "about:", "data:", "blob:"]
        .iter()
        .any(|prefix| {
            address
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        })
}

/// The size of the page in pixels. Studio's `browserPageViewport`: an address with the default
/// 500 by 500 uses the output size.
pub fn page_size(source: &BrowserSource, output: (u32, u32)) -> (u32, u32) {
    // Studio's `Math.max(size, 1)`; a fraction rounds, and what is no number is one pixel.
    let whole = |value: f64| -> u32 {
        if !value.is_finite() {
            return 1;
        }
        // Clamped to the range of `u32` first, so the cast is exact.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let whole = value.round().clamp(1.0, f64::from(u32::MAX)) as u32;
        whole
    };
    // Studio's own test of an address (`resolveBrowserPageUrl`), not Bridge's: the same page
    // decides the size in the editor and on Program.
    let uses_output = parse(&source.url, None).is_ok()
        && source.width.to_bits() == 500.0_f64.to_bits()
        && source.height.to_bits() == 500.0_f64.to_bits()
        && output.0 > 0
        && output.1 > 0;
    if uses_output {
        output
    } else {
        (whole(source.width), whole(source.height))
    }
}

/// What makes one page. Two sources with equal keys share one page. `audio` is left out so that
/// sound does not reload the page, and `zoom` is ignored.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct BrowserKey {
    /// The address.
    pub url: PageAddress,
    /// Page width in pixels.
    pub width: u32,
    /// Page height in pixels.
    pub height: u32,
    /// Reload when the page comes back on screen.
    pub refresh_on_activate: bool,
    /// Reload every this many milliseconds, at least 1000.
    pub interval_ms: Option<u32>,
    /// Skip the cache on reload.
    pub bypass_cache: bool,
}

impl BrowserKey {
    /// The key of `source`, or why its address is refused. `None` when it has no address.
    pub fn new(source: &BrowserSource, output: (u32, u32), bridge_port: u16) -> Option<Result<Self, AddressError>> {
        if source.url.trim().is_empty() {
            return None;
        }
        let (width, height) = page_size(source, output);
        let refresh = &source.refresh_settings;
        // At least a second; no period, or one that is not positive, means never.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let interval_ms = refresh
            .interval_ms
            .filter(|ms| ms.is_finite() && *ms > 0.0)
            .map(|ms| ms.round().clamp(1000.0, f64::from(u32::MAX)) as u32);
        Some(check_address(&source.url, bridge_port).map(|url| Self {
            url,
            width,
            height,
            refresh_on_activate: refresh.refresh_on_activate,
            interval_ms,
            bypass_cache: refresh.bypass_cache,
        }))
    }
}

impl BrowserKey {
    /// `unsupported` when a side of the page is larger than [`MAX_PAGE_SIDE`].
    pub fn check_size(&self) -> Result<(), LiveError> {
        if self.width > MAX_PAGE_SIDE || self.height > MAX_PAGE_SIDE {
            return Err(LiveError {
                code: bridge_contract::source_error_code::UNSUPPORTED,
                message: format!("a page may be at most {MAX_PAGE_SIDE} pixels on a side"),
            });
        }
        Ok(())
    }
}

/// What a `ProcessFailed` event of the browser engine means for the page. `kind` is the value of
/// `COREWEBVIEW2_PROCESS_FAILED_KIND`.
///
/// The browser process (0), the renderer of the page (1) and a renderer that does not answer (2)
/// end the page. The GPU process (6) restarts by itself and frames go on, and a utility, helper or
/// sub frame process (3, 4, 5, 7, 8, 9) leaves the page standing.
pub fn process_failure(kind: i32) -> Option<LiveError> {
    let what = match kind {
        0 => "the browser process stopped",
        1 => "the page's process stopped",
        2 => "the page's process does not answer",
        _ => return None,
    };
    Some(LiveError {
        code: BROWSER_CRASHED,
        message: what.to_owned(),
    })
}

impl fmt::Debug for BrowserKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BrowserKey")
            .field("url", &self.url)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("refresh_on_activate", &self.refresh_on_activate)
            .field("interval_ms", &self.interval_ms)
            .field("bypass_cache", &self.bypass_cache)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORT: u16 = 9473;

    fn source(url: &str, width: f64, height: f64) -> BrowserSource {
        serde_json::from_value(serde_json::json!({
            "url": url,
            "width": width,
            "height": height,
            "refreshSettings": { "intervalMs": null, "refreshOnActivate": false, "bypassCache": false }
        }))
        .expect("source")
    }

    #[test]
    fn a_request_to_bridges_port_is_recognised() {
        for uri in [
            "http://127.0.0.1:9473/x",
            "HTTP://LOCALHOST:9473/",
            "ws://localhost:9473/ws",
            "wss://[::1]:9473/",
            "http://0.0.0.0:9473",
            "http://2130706433:9473/",
            "http://0x7f.1:9473/",
            "http://user:pw@127.0.0.1:9473/",
            "http://127.0.0.1.:9473/",
            "http://a.localhost:9473/",
            "http://127.0.0.1:9473?x=1",
            // Cannot be read: refused.
            "http://exa%6dple.com:9473/",
            "http://:9473/",
        ] {
            assert!(points_at_bridge(uri, PORT), "{uri}");
        }
        assert!(points_at_bridge("http://127.0.0.1/", 80));
        assert!(points_at_bridge("https://localhost/", 443));
        for uri in [
            "http://127.0.0.1:9474/x",
            "http://example.com:9473/",
            "https://example.com/",
            "http://127.0.0.1/",
            "data:text/html,127.0.0.1:9473",
            "file:///C:/x.html",
            "blob:http://example.com/1",
            "about:blank",
            "",
        ] {
            assert!(!points_at_bridge(uri, PORT), "{uri}");
        }
    }

    #[test]
    fn an_address_with_another_scheme_is_refused() {
        for address in [
            "javascript:alert(1)",
            "file:///C:/x.html",
            "ftp://example.com/",
            "data:text/html,hi",
            "chrome://settings",
            "view-source:https://example.com",
            "//evil.example",
            "/overlay/lab",
            "not-a-url",
            "http:example.com",
            "https:/example.com",
            "https:\\\\example.com",
            "ws://example.com",
        ] {
            assert_eq!(check_address(address, PORT), Err(AddressError::Scheme), "{address}");
        }
        assert_eq!(check_address("", PORT), Err(AddressError::Empty));
        assert_eq!(check_address("   ", PORT), Err(AddressError::Empty));
        assert_eq!(
            check_address("https://example.com/a b", PORT),
            Err(AddressError::Whitespace)
        );
        assert_eq!(
            check_address(&format!("https://example.com/{}", "a".repeat(2048)), PORT),
            Err(AddressError::TooLong)
        );
        assert_eq!(
            check_address("https://user:pw@example.com/", PORT),
            Err(AddressError::Credentials)
        );
        assert_eq!(check_address("https:///path", PORT), Err(AddressError::Host));
        assert_eq!(check_address("https://exa%6dple.com/", PORT), Err(AddressError::Host));
        assert_eq!(
            check_address("https://example.com:http/", PORT),
            Err(AddressError::Host)
        );
        assert_eq!(
            check_address("https://example.com:99999/", PORT),
            Err(AddressError::Host)
        );
        // The scheme is not case sensitive, and the address is trimmed like Studio does.
        let ok = check_address("  HTTPS://Example.com/a?b=c#d ", PORT).expect("accepted");
        assert_eq!(ok.as_str(), "HTTPS://Example.com/a?b=c#d");
        assert!(check_address("http://example.com", PORT).is_ok());
        assert!(check_address(&format!("https://example.com/{}", "a".repeat(2048 - 20)), PORT).is_ok());
        // Frames: web pages and the empty kinds, nothing that reads a file or runs script.
        for allowed in [
            "https://example.com/",
            "http://example.com",
            "about:blank",
            "data:text/html,x",
            "blob:https://example.com/id",
        ] {
            assert!(check_frame_address(allowed), "{allowed}");
        }
        for refused in [
            "file:///C:/x",
            "javascript:alert(1)",
            "ftp://example.com",
            "chrome://settings",
            "ws://x",
            "",
            "//x",
        ] {
            assert!(!check_frame_address(refused), "{refused}");
        }
    }

    #[test]
    fn bridges_own_port_is_refused() {
        for host in [
            "localhost",
            "LOCALHOST",
            "localhost.",
            "app.localhost",
            "127.0.0.1",
            "127.1",
            "127.0.1",
            "2130706433",
            "0x7f.1",
            "0177.0.0.1",
            "127.255.255.254",
            "0.0.0.0",
            "0",
            "[::1]",
            "[::]",
            "[0:0:0:0:0:0:0:1]",
            "[::ffff:127.0.0.1]",
            "[::ffff:7f00:1]",
        ] {
            for address in [format!("http://{host}:{PORT}/x"), format!("https://{host}:{PORT}")] {
                assert_eq!(
                    check_address(&address, PORT),
                    Err(AddressError::BridgeItself),
                    "{address}"
                );
            }
        }
        // The default port counts as the port when Bridge listens there.
        assert_eq!(check_address("http://localhost/x", 80), Err(AddressError::BridgeItself));
        assert_eq!(check_address("https://127.0.0.1", 443), Err(AddressError::BridgeItself));
        assert_eq!(
            check_address("http://localhost:80", 80),
            Err(AddressError::BridgeItself)
        );
        // Another port, or another host, is a page like any other.
        assert!(check_address("http://localhost:3000/overlay", PORT).is_ok());
        assert!(check_address("http://127.0.0.1/", PORT).is_ok());
        assert!(check_address("http://[::1]:9474/", PORT).is_ok());
        assert!(check_address("http://example.com:9473/", PORT).is_ok());
        assert!(check_address("http://localhost.example.com:9473/", PORT).is_ok());
        assert!(check_address("http://notlocalhost:9473/", PORT).is_ok());
        assert!(check_address("http://192.168.1.5:9473/", PORT).is_ok());
        // A number that is not an address is no page at all.
        assert_eq!(check_address("http://256.256.256.256/", PORT), Err(AddressError::Host));
        assert_eq!(check_address("http://1.2.3.4.5/", PORT), Err(AddressError::Host));
        assert_eq!(check_address("http://[::1/", PORT), Err(AddressError::Host));
    }

    #[test]
    fn a_default_size_page_uses_the_output_size() {
        let output = (1920, 1080);
        // The same cases as Studio's `browserPageViewport` spec.
        assert_eq!(
            page_size(&source("https://streamelements.com/overlay/a/b", 500.0, 500.0), output),
            (1920, 1080)
        );
        assert_eq!(page_size(&source("", 500.0, 500.0), output), (500, 500));
        assert_eq!(
            page_size(
                &source("https://streamlabs.com/alert-box/v3/demo", 800.0, 600.0),
                output
            ),
            (800, 600)
        );
        // An address Studio would not use, and a missing output size, keep the stored size.
        assert_eq!(page_size(&source("/overlay/lab", 500.0, 500.0), output), (500, 500));
        assert_eq!(
            page_size(&source("https://example.com", 500.0, 500.0), (0, 0)),
            (500, 500)
        );
        // Only the pair counts: 500 by 501 is a size the operator chose.
        assert_eq!(
            page_size(&source("https://example.com", 500.0, 501.0), output),
            (500, 501)
        );
        // `Math.max(x, 1)`, and no size that is not a number.
        assert_eq!(page_size(&source("https://example.com", 0.0, -5.0), output), (1, 1));
        assert_eq!(
            page_size(&source("https://example.com", 800.4, 600.6), output),
            (800, 601)
        );
        let mut broken = source("https://example.com", 800.0, 100.0);
        broken.width = f64::NAN;
        assert_eq!(page_size(&broken, output), (1, 100));
    }

    #[test]
    fn a_key_never_prints_the_address() {
        let secret = "https://user:pw@Alerts.Example.com:8443/box/SECRET?token=SECRET#SECRET";
        let source = source(secret, 800.0, 600.0);
        // The key refuses the user, so build the key from the same address without it.
        assert_eq!(
            BrowserKey::new(&source, (1920, 1080), PORT),
            Some(Err(AddressError::Credentials))
        );
        let address =
            check_address("https://Alerts.Example.com:8443/box/SECRET?token=SECRET#SECRET", PORT).expect("ok");
        let key = BrowserKey {
            url: address.clone(),
            width: 800,
            height: 600,
            refresh_on_activate: true,
            interval_ms: Some(5000),
            bypass_cache: false,
        };
        for text in [
            format!("{key:?}"),
            format!("{key:#?}"),
            format!("{address:?}"),
            format!("{:?}", Some(&key)),
            format!("{:?}", crate::SessionKey::Browser(key.clone())),
            format!("{:?}", AddressError::Credentials),
        ] {
            assert!(
                !text.contains("SECRET") && !text.contains("token") && !text.contains("8443"),
                "{text}"
            );
        }
        assert!(format!("{key:?}").contains("https://alerts.example.com"));
        for error in [
            AddressError::Empty,
            AddressError::TooLong,
            AddressError::Whitespace,
            AddressError::Scheme,
            AddressError::Credentials,
            AddressError::Host,
            AddressError::BridgeItself,
        ] {
            assert!(!error.to_string().contains("://"), "{error}");
        }
    }

    #[test]
    fn a_page_side_over_4096_is_unsupported() {
        let key = |width, height| BrowserKey {
            url: check_address("https://example.com/overlay", PORT).expect("address"),
            width,
            height,
            refresh_on_activate: false,
            interval_ms: None,
            bypass_cache: false,
        };
        assert!(key(4096, 4096).check_size().is_ok());
        assert!(key(1, 1).check_size().is_ok());
        for (width, height) in [(4097, 100), (100, 4097), (u32::MAX, 1)] {
            let error = key(width, height).check_size().expect_err("too large");
            assert_eq!(error.code, "unsupported");
            assert!(!error.message.contains("example.com"), "{}", error.message);
        }
    }

    #[test]
    fn only_a_lost_browser_or_page_process_fails_the_page() {
        for kind in [0, 1, 2] {
            let error = process_failure(kind).expect("the page is lost");
            assert_eq!(error.code, BROWSER_CRASHED, "kind {kind}");
        }
        // The GPU process restarts by itself: frames go on (trial: kind 6).
        for kind in [3, 4, 5, 6, 7, 8, 9, -1, 100] {
            assert!(process_failure(kind).is_none(), "kind {kind}");
        }
    }

    #[test]
    fn a_key_follows_the_page_and_nothing_else() {
        let mut source = source("https://example.com/a", 800.0, 600.0);
        let key = |source: &BrowserSource| {
            BrowserKey::new(source, (1920, 1080), PORT)
                .expect("address")
                .expect("key")
        };
        let base = key(&source);
        assert_eq!((base.width, base.height, base.interval_ms), (800, 600, None));
        // Sound and zoom do not reload the page.
        source.audio = true;
        source.zoom = 2.0;
        assert_eq!(key(&source), base);
        // An interval below a second is a second, and no interval is none.
        source.refresh_settings.interval_ms = Some(10.0);
        assert_eq!(key(&source).interval_ms, Some(1000));
        source.refresh_settings.interval_ms = Some(0.0);
        assert_eq!(key(&source).interval_ms, None);
        source.refresh_settings.interval_ms = Some(60_000.0);
        assert_eq!(key(&source).interval_ms, Some(60_000));
        source.refresh_settings.interval_ms = None;
        source.refresh_settings.refresh_on_activate = true;
        assert_ne!(key(&source), base);
        source.refresh_settings.refresh_on_activate = false;
        source.refresh_settings.bypass_cache = true;
        assert_ne!(key(&source), base);
        source.refresh_settings.bypass_cache = false;
        source.url = "  ".to_owned();
        assert!(BrowserKey::new(&source, (1920, 1080), PORT).is_none());
    }
}
