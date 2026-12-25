//! The first message on the operation stream, and the host's answer (remote-host design § 2-5).
//!
//! Both sides send the link's protocol version, the song format version and the app version.
//! Until updating the host from the other device exists (W11), the two connect only when all
//! three match; otherwise the host answers with its own versions so both can be shown.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The version of what this crate sends on the link. Raised when the frames or the
/// [`Hello`] exchange change.
pub const PROTOCOL_VERSION: u32 = 1;

/// The versions a device runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    /// The song format (`xirius_core::store::FORMAT_VERSION`).
    pub format: u32,
    /// The app's version, e.g. `1.1.0-beta.52`.
    pub app: String,
}

impl Hello {
    /// This build's versions.
    pub fn current() -> Self {
        Hello {
            protocol: PROTOCOL_VERSION,
            format: xirius_core::store::FORMAT_VERSION,
            app: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }

    /// Whether the two can connect: the MVP needs every version to match (§ 2-5).
    pub fn matches(&self, other: &Hello) -> bool {
        self == other
    }
}

impl fmt::Display for Hello {
    /// The app version, as shown to the person ("ホスト 1.1.0-beta.60 / 手元 1.1.0-beta.61").
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.app.is_empty() {
            write!(f, "形式 {} / 通信 {}", self.format, self.protocol)
        } else {
            f.write_str(&self.app)
        }
    }
}

/// The host's answer to a [`Hello`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum HelloReply {
    /// Connected. The operation stream now carries the next work's messages.
    Ok { host: Hello },
    /// The versions differ; the link is closed after this answer.
    Version { host: Hello },
    /// Another device is operating the host; the link is closed after this answer.
    Busy,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reply_reads_back_and_unknown_replies_are_errors() {
        for reply in [
            HelloReply::Ok {
                host: Hello::current(),
            },
            HelloReply::Version {
                host: Hello::current(),
            },
            HelloReply::Busy,
        ] {
            let text = serde_json::to_string(&reply).unwrap();
            assert_eq!(serde_json::from_str::<HelloReply>(&text).unwrap(), reply);
        }
        assert!(serde_json::from_str::<HelloReply>(r#"{"reply":"later"}"#).is_err());
    }

    #[test]
    fn any_different_version_does_not_match() {
        let here = Hello::current();
        assert!(here.matches(&Hello::current()));
        for other in [
            Hello {
                protocol: PROTOCOL_VERSION + 1,
                ..Hello::current()
            },
            Hello {
                format: here.format + 1,
                ..Hello::current()
            },
            Hello {
                app: "0.0.1".into(),
                ..Hello::current()
            },
        ] {
            assert!(!here.matches(&other));
        }
    }
}
