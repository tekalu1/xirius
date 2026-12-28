//! The first message on the operation stream, and the host's answer.
//!
//! Both sides send the link's protocol version, the song format version and the app version.
//! The two connect only when all three match; otherwise the host answers with its own versions
//! so both can be shown, and with whether it can be updated from the other device
//! ([`crate::update`]).

use std::fmt;

use serde::{Deserialize, Serialize};

/// The version of what this crate sends on the link. Raised when the frames or the
/// [`Hello`] exchange change.
pub const PROTOCOL_VERSION: u32 = 6;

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

    /// Whether the two can connect: for now every version must match.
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
    /// The versions differ; the link is closed after this answer, unless it asked for an
    /// update the host takes ([`crate::update`]). `update`: the host can be updated from the
    /// device, and how it stands; absent from a host without that work.
    Version {
        host: Hello,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        update: Option<crate::update::Offer>,
    },
    /// Another device is operating the host; the link is closed after this answer.
    Busy,
    /// The versions match, and the device asked for an update: there is none to make. Sent
    /// only to an update's ask, so never to a device without that work.
    Current { host: Hello },
    /// The versions match, and the host took the ask to close a song ([`crate::close`]): how it
    /// goes follows. Sent only to such an ask, so never to a device without that work.
    Closing { host: Hello },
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
                update: None,
            },
            HelloReply::Version {
                host: Hello::current(),
                update: Some(crate::update::Offer {
                    cannot: Some("録音中です".into()),
                    ..Default::default()
                }),
            },
            HelloReply::Busy,
            HelloReply::Current {
                host: Hello::current(),
            },
            HelloReply::Closing {
                host: Hello::current(),
            },
        ] {
            let text = serde_json::to_string(&reply).unwrap();
            assert_eq!(serde_json::from_str::<HelloReply>(&text).unwrap(), reply);
        }
        assert!(serde_json::from_str::<HelloReply>(r#"{"reply":"later"}"#).is_err());
    }

    /// The reply of a version before the update from afar, and the one a version without it
    /// reads: each side still sees "the versions differ" and both versions.
    #[test]
    fn a_version_reply_reads_the_same_across_versions_with_and_without_the_update() {
        // What a host without the work sends: no offer.
        let old = r#"{"reply":"version","host":{"protocol":2,"format":1,"app":"1.1.0"}}"#;
        let HelloReply::Version { host, update } = serde_json::from_str(old).unwrap() else {
            panic!("a version reply");
        };
        assert_eq!(host.app, "1.1.0");
        assert_eq!(update, None);
        // What this work sends reads on a version without it, which knows only `host`.
        #[derive(Deserialize, PartialEq, Debug)]
        #[serde(tag = "reply", rename_all = "snake_case")]
        enum OldReply {
            Ok { host: Hello },
            Version { host: Hello },
            Busy,
        }
        let new = HelloReply::Version {
            host: Hello::current(),
            update: Some(crate::update::Offer {
                running: true,
                ..Default::default()
            }),
        };
        let text = serde_json::to_string(&new).unwrap();
        assert_eq!(
            serde_json::from_str::<OldReply>(&text).unwrap(),
            OldReply::Version {
                host: Hello::current()
            }
        );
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
