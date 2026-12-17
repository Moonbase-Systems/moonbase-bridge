//! Where one `ffmpeg` run writes: the RTMP address with the stream key, or a file. The forms that
//! may be logged.

use std::fmt;
use std::path::Path;

/// Server address and stream key. `Debug` and `Display` hide the key.
#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    url: String,
    key: String,
}

/// What replaces a secret in logs.
pub const MASK: &str = "****";

impl Target {
    /// A target from the project settings. Trailing slashes of `url` are dropped.
    pub fn new(url: &str, key: &str) -> Self {
        Self {
            url: url.trim().trim_end_matches('/').to_owned(),
            key: key.trim().to_owned(),
        }
    }

    /// The address `ffmpeg` publishes to: `url/key`, or `url` when the key is empty.
    pub fn full(&self) -> String {
        if self.key.is_empty() {
            self.url.clone()
        } else {
            format!("{}/{}", self.url, self.key)
        }
    }

    /// The address for logs and `details`: the key and any password in the address are masked.
    pub fn redacted(&self) -> String {
        let url = mask_password(&self.url);
        if self.key.is_empty() {
            url
        } else {
            format!("{url}/{MASK}")
        }
    }

    /// Masks the key and the address password wherever they appear in `text`, for `ffmpeg` output.
    pub fn redact_text(&self, text: &str) -> String {
        let mut text = text.replace(&self.full(), &self.redacted());
        if self.key.len() >= 4 {
            text = text.replace(&self.key, MASK);
        }
        if let Some(password) = password(&self.url) {
            text = text.replace(password, MASK);
        }
        text
    }
}

impl fmt::Debug for Target {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.redacted())
    }
}

impl fmt::Display for Target {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.redacted())
    }
}

/// A recording path that is not valid UTF-8. `ffmpeg` gets its arguments as text, and a lossy
/// conversion would write the file somewhere else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotUtf8Path;

impl fmt::Display for NotUtf8Path {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the recording path is not valid UTF-8")
    }
}

impl std::error::Error for NotUtf8Path {}

/// What a run writes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// A publication: address and stream key.
    Rtmp(Target),
    /// A recording: the path of the file, as text (see [`Destination::file`]).
    File(String),
    /// Nowhere: `-f null -`. A benchmark encodes to measure the speed and keeps nothing.
    Discard,
}

impl Destination {
    /// A file destination. An error when `path` is not valid UTF-8.
    pub fn file(path: &Path) -> Result<Self, NotUtf8Path> {
        path.to_str().map(|path| Self::File(path.to_owned())).ok_or(NotUtf8Path)
    }

    /// The last argument of `ffmpeg`. A file gets `file:` in front, so a name like `a:b` or one
    /// that starts with `-` is never read as a protocol or an option.
    pub fn full(&self) -> String {
        match self {
            Self::Rtmp(target) => target.full(),
            Self::File(path) => format!("file:{path}"),
            Self::Discard => "-".to_owned(),
        }
    }

    /// The form for logs and `details`: the key and any password are masked. A path is no secret.
    pub fn redacted(&self) -> String {
        match self {
            Self::Rtmp(target) => target.redacted(),
            Self::File(path) => path.clone(),
            Self::Discard => "-".to_owned(),
        }
    }

    /// Masks secrets wherever they appear in `text`, for `ffmpeg` output.
    pub fn redact_text(&self, text: &str) -> String {
        match self {
            Self::Rtmp(target) => target.redact_text(text),
            Self::File(_) | Self::Discard => text.to_owned(),
        }
    }
}

impl fmt::Display for Destination {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.redacted())
    }
}

/// The password in `scheme://user:password@host/...`, if any.
fn password(url: &str) -> Option<&str> {
    let rest = &url[url.find("://")? + 3..];
    let authority = &rest[..rest.find('/').unwrap_or(rest.len())];
    let userinfo = &authority[..authority.rfind('@')?];
    let password = &userinfo[userinfo.find(':')? + 1..];
    (!password.is_empty()).then_some(password)
}

fn mask_password(url: &str) -> String {
    match password(url) {
        Some(password) => url.replacen(&format!(":{password}@"), &format!(":{MASK}@"), 1),
        None => url.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_the_key() {
        let target = Target::new(" rtmp://a.rtmp.youtube.com/live2/ ", " abcd-1234 ");
        assert_eq!(target.full(), "rtmp://a.rtmp.youtube.com/live2/abcd-1234");
        assert_eq!(target.redacted(), "rtmp://a.rtmp.youtube.com/live2/****");
        assert_eq!(format!("{target:?}"), "rtmp://a.rtmp.youtube.com/live2/****");
    }

    #[test]
    fn an_empty_key_publishes_to_the_address() {
        let target = Target::new("rtmp://127.0.0.1:1935/live/moonbase", "");
        assert_eq!(target.full(), "rtmp://127.0.0.1:1935/live/moonbase");
        assert_eq!(target.redacted(), "rtmp://127.0.0.1:1935/live/moonbase");
    }

    #[test]
    fn masks_a_password_in_the_address() {
        let target = Target::new("rtmps://user:secret@ingest.example/app", "key-123");
        assert_eq!(target.redacted(), "rtmps://user:****@ingest.example/app/****");
        let line = "rtmps://user:secret@ingest.example/app/key-123: Input/output error";
        assert_eq!(
            target.redact_text(line),
            "rtmps://user:****@ingest.example/app/****: Input/output error"
        );
    }

    #[test]
    fn a_destination_masks_only_what_is_secret() {
        let rtmp = Destination::Rtmp(Target::new("rtmp://live.twitch.tv/app", "live_123456_abc"));
        assert_eq!(rtmp.full(), "rtmp://live.twitch.tv/app/live_123456_abc");
        assert_eq!(rtmp.to_string(), "rtmp://live.twitch.tv/app/****");
        let file = Destination::file(Path::new("/home/ola/Wideo/Wywiad z Żółwiem.mkv")).expect("utf-8");
        assert_eq!(file.full(), "file:/home/ola/Wideo/Wywiad z Żółwiem.mkv");
        assert_eq!(file.to_string(), "/home/ola/Wideo/Wywiad z Żółwiem.mkv");
        assert_eq!(file.redact_text("a line"), "a line");
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_utf8_is_refused() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let path = Path::new(OsStr::from_bytes(b"/tmp/\xff.mkv"));
        assert_eq!(Destination::file(path), Err(NotUtf8Path));
    }

    #[test]
    fn redacts_the_key_inside_ffmpeg_output() {
        let target = Target::new("rtmp://live.twitch.tv/app", "live_123456_abc");
        let line = "[flv @ 0x1] failed to publish live_123456_abc";
        assert_eq!(target.redact_text(line), "[flv @ 0x1] failed to publish ****");
    }
}
