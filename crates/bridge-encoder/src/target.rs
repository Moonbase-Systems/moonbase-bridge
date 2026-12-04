//! The RTMP address with the stream key, and the form that may be logged.

use std::fmt;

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
    fn redacts_the_key_inside_ffmpeg_output() {
        let target = Target::new("rtmp://live.twitch.tv/app", "live_123456_abc");
        let line = "[flv @ 0x1] failed to publish live_123456_abc";
        assert_eq!(target.redact_text(line), "[flv @ 0x1] failed to publish ****");
    }
}
