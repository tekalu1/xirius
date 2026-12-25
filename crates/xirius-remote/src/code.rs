//! The one-time pairing code (remote-host design § 5-2).
//!
//! `xirius-pair:1:` and then, in base64url, the host's public key (32 bytes), a single-use
//! secret (16 bytes) and the relay the host is reached through (the rest, as text; empty when the
//! host uses the default relays, which the DNS finds). A code lives 10 minutes, is used once, and
//! is closed by 5 wrong secrets. The text and the secret never appear in `Debug` or errors.

use std::{
    fmt,
    str::FromStr,
    time::{Duration, Instant},
};

use iroh::{PublicKey, RelayUrl};
use zeroize::Zeroize;

/// The start of every code.
pub const CODE_PREFIX: &str = "xirius-pair:1:";
/// How long a code is accepted.
pub const CODE_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// Wrong secrets that close a code.
pub const CODE_ATTEMPTS: u32 = 5;

const SECRET_LEN: usize = 16;
/// Longer text is not a code; it is refused before it is decoded.
const TEXT_LIMIT: usize = 1024;
const RELAY_LIMIT: usize = 512;

/// The 16-byte single-use secret. Wiped when dropped, hidden from `Debug`.
#[derive(Clone)]
pub(crate) struct Secret([u8; SECRET_LEN]);

impl Secret {
    pub(crate) fn generate() -> Result<Self, CodeError> {
        let mut bytes = [0u8; SECRET_LEN];
        getrandom::fill(&mut bytes).map_err(|_| CodeError::Random)?;
        Ok(Secret(bytes))
    }

    pub(crate) fn as_bytes(&self) -> &[u8; SECRET_LEN] {
        &self.0
    }

    /// Compares without stopping at the first different byte.
    pub(crate) fn matches(&self, given: &[u8]) -> bool {
        given.len() == SECRET_LEN
            && self
                .0
                .iter()
                .zip(given)
                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                == 0
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// Why a pasted code was not read. The text holds none of the code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeError {
    /// Not a code: wrong start, wrong characters or wrong length.
    Malformed,
    /// A code of a newer pairing version.
    NewerVersion,
    /// The system gave no random bytes.
    Random,
}

impl fmt::Display for CodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            CodeError::Malformed => "接続コードの形が違います",
            CodeError::NewerVersion => "新しいバージョンの Xirius で作られた接続コードです",
            CodeError::Random => "接続コードを作れません",
        })
    }
}

impl std::error::Error for CodeError {}

/// A pairing code, made by the host or read from pasted text.
#[derive(Clone)]
pub struct PairCode {
    host: PublicKey,
    secret: Secret,
    relay: Option<RelayUrl>,
}

impl fmt::Debug for PairCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairCode")
            .field("host", &self.host.fmt_short().to_string())
            .finish_non_exhaustive()
    }
}

impl PairCode {
    pub(crate) fn new(host: PublicKey, secret: Secret, relay: Option<RelayUrl>) -> Self {
        PairCode {
            host,
            secret,
            relay,
        }
    }

    /// The host the code connects to.
    pub fn host(&self) -> PublicKey {
        self.host
    }

    /// The relay the host was reached through when the code was made.
    pub fn relay(&self) -> Option<&RelayUrl> {
        self.relay.as_ref()
    }

    pub(crate) fn secret(&self) -> &Secret {
        &self.secret
    }

    /// The text shown on the host and pasted on the other device. Not `Display`, so that it is
    /// not formatted into a log by accident.
    pub fn to_text(&self) -> String {
        let relay = self
            .relay
            .as_ref()
            .map(|r| r.to_string())
            .unwrap_or_default();
        let mut bytes = Vec::with_capacity(32 + SECRET_LEN + relay.len());
        bytes.extend_from_slice(self.host.as_bytes());
        bytes.extend_from_slice(self.secret.as_bytes());
        bytes.extend_from_slice(relay.as_bytes());
        let text = format!(
            "{CODE_PREFIX}{}",
            data_encoding::BASE64URL_NOPAD.encode(&bytes)
        );
        bytes.zeroize();
        text
    }

    /// Reads pasted text. Line breaks and spaces mixed in by copying are removed first.
    pub fn parse(text: &str) -> Result<PairCode, CodeError> {
        if text.len() > TEXT_LIMIT * 4 {
            return Err(CodeError::Malformed);
        }
        let mut compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let result = Self::parse_compact(&compact);
        compact.zeroize();
        result
    }

    fn parse_compact(text: &str) -> Result<PairCode, CodeError> {
        if text.len() > TEXT_LIMIT {
            return Err(CodeError::Malformed);
        }
        let Some(body) = text.strip_prefix(CODE_PREFIX) else {
            return Err(match text.strip_prefix("xirius-pair:") {
                Some(rest) if rest.split(':').next().is_some_and(is_newer_version) => {
                    CodeError::NewerVersion
                }
                _ => CodeError::Malformed,
            });
        };
        let mut bytes = data_encoding::BASE64URL_NOPAD
            .decode(body.as_bytes())
            .map_err(|_| CodeError::Malformed)?;
        let parsed = Self::from_bytes(&bytes);
        bytes.zeroize();
        parsed
    }

    fn from_bytes(bytes: &[u8]) -> Result<PairCode, CodeError> {
        if bytes.len() < 32 + SECRET_LEN || bytes.len() > 32 + SECRET_LEN + RELAY_LIMIT {
            return Err(CodeError::Malformed);
        }
        let (key, rest) = bytes.split_at(32);
        let (secret, relay) = rest.split_at(SECRET_LEN);
        let host = PublicKey::try_from(key).map_err(|_| CodeError::Malformed)?;
        let secret = Secret(secret.try_into().map_err(|_| CodeError::Malformed)?);
        let relay = match relay {
            [] => None,
            text => Some(
                std::str::from_utf8(text)
                    .ok()
                    .and_then(|t| RelayUrl::from_str(t).ok())
                    .ok_or(CodeError::Malformed)?,
            ),
        };
        Ok(PairCode {
            host,
            secret,
            relay,
        })
    }
}

fn is_newer_version(version: &str) -> bool {
    version.parse::<u32>().is_ok_and(|v| v > 1)
}

/// The host's open code: its secret, when it stops, and the wrong secrets seen.
#[derive(Debug)]
pub(crate) struct Pairing {
    secret: Secret,
    expires: Instant,
    failures: u32,
}

/// What a secret given to an open code did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Redeem {
    /// Right; the code is used up.
    Accepted,
    /// Wrong; the code stays open.
    Wrong,
    /// Wrong, expired or used up; the code is closed.
    Closed,
}

impl Pairing {
    pub(crate) fn new(secret: Secret, lifetime: Duration) -> Self {
        Pairing {
            secret,
            expires: Instant::now() + lifetime,
            failures: 0,
        }
    }

    pub(crate) fn live(&self) -> bool {
        Instant::now() < self.expires && self.failures < CODE_ATTEMPTS
    }

    /// Checks a secret. The caller drops the pairing unless [`Redeem::Wrong`] is returned.
    pub(crate) fn redeem(&mut self, given: &[u8]) -> Redeem {
        if !self.live() {
            return Redeem::Closed;
        }
        if self.secret.matches(given) {
            return Redeem::Accepted;
        }
        self.failures += 1;
        if self.live() {
            Redeem::Wrong
        } else {
            Redeem::Closed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    fn code(relay: Option<&str>) -> PairCode {
        PairCode::new(
            SecretKey::generate().public(),
            Secret::generate().unwrap(),
            relay.map(|r| r.parse().unwrap()),
        )
    }

    #[test]
    fn a_code_reads_back_with_line_breaks_and_spaces_mixed_in() {
        let original = code(Some("https://relay.example.org./"));
        let text = original.to_text();
        assert!(text.starts_with(CODE_PREFIX));
        let (a, b) = text.split_at(text.len() / 2);
        let pasted = format!("  {a}\r\n {b}\t\n");
        let read = PairCode::parse(&pasted).unwrap();
        assert_eq!(read.host(), original.host());
        assert_eq!(read.relay(), original.relay());
        assert!(read.secret().matches(original.secret().as_bytes()));
    }

    #[test]
    fn a_code_without_a_relay_is_about_a_hundred_characters() {
        let text = code(None).to_text();
        assert!(text.len() <= 100, "{}", text.len());
        assert!(PairCode::parse(&text).unwrap().relay().is_none());
    }

    #[test]
    fn broken_codes_are_refused_without_panicking() {
        // Without a relay, so a cut or added end cannot still read as a relay's URL.
        let good = code(None).to_text();
        let cases = [
            String::new(),
            "xirius-pair:1:".into(),
            "xirius-pair:2:AAAA".into(),
            "xirius-pair:1:!!!!".into(),
            good[..good.len() - 7].into(),
            format!("{good}AAAA"),
            good.replace("xirius-pair:1:", "xirius-pair:0:"),
            "x".repeat(100_000),
            format!("{CODE_PREFIX}{}", "A".repeat(2000)),
        ];
        for case in cases {
            assert!(PairCode::parse(&case).is_err(), "{case:.40}");
        }
        assert_eq!(
            PairCode::parse("xirius-pair:2:AAAA").unwrap_err(),
            CodeError::NewerVersion
        );
    }

    #[test]
    fn debug_shows_neither_the_code_nor_the_secret() {
        let code = code(None);
        let text = code.to_text();
        let body = &text[CODE_PREFIX.len()..];
        let shown = format!("{code:?} {:?}", code.secret());
        assert!(!shown.contains(body));
        let secret = data_encoding::BASE64URL_NOPAD.encode(code.secret().as_bytes());
        let hex = data_encoding::HEXLOWER.encode(code.secret().as_bytes());
        assert!(!shown.contains(&secret[..12]) && !shown.contains(&hex[..12]));
        for b in code.secret().as_bytes() {
            assert!(!shown.contains(&format!("{b}, ")) || *b < 10);
        }
    }

    #[test]
    fn a_pairing_is_used_once_and_closed_by_five_wrong_secrets() {
        let secret = Secret::generate().unwrap();
        let right = *secret.as_bytes();
        let mut pairing = Pairing::new(secret, CODE_LIFETIME);
        for _ in 0..CODE_ATTEMPTS - 1 {
            assert_eq!(pairing.redeem(&[0; 16]), Redeem::Wrong);
        }
        assert_eq!(pairing.redeem(&[0; 16]), Redeem::Closed);
        assert_eq!(pairing.redeem(&right), Redeem::Closed);

        let secret = Secret::generate().unwrap();
        let right = *secret.as_bytes();
        let mut pairing = Pairing::new(secret, CODE_LIFETIME);
        assert_eq!(pairing.redeem(&right[..15]), Redeem::Wrong);
        assert_eq!(pairing.redeem(&right), Redeem::Accepted);
    }

    #[test]
    fn an_expired_pairing_refuses_the_right_secret() {
        let secret = Secret::generate().unwrap();
        let right = *secret.as_bytes();
        let mut pairing = Pairing::new(secret, Duration::ZERO);
        assert!(!pairing.live());
        assert_eq!(pairing.redeem(&right), Redeem::Closed);
    }
}
