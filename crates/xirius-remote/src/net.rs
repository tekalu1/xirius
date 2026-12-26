//! The settings, protocol names and close codes, and how an endpoint is made.

use std::{fmt, str::FromStr, time::Duration};

#[cfg(test)]
use tokio::time::timeout;

use iroh::{
    Endpoint, RelayMode, RelayUrl, SecretKey,
    address_lookup::{AddrFilter, DnsAddressLookup, PkarrPublisher, PkarrResolver},
    endpoint::{
        ConnectError, ConnectingError, ConnectionError, EndpointHooks, IdleTimeout,
        NetReportConfig, PortmapperConfig, QuicTransportConfig, VarInt, presets,
    },
};

use crate::{code::CODE_LIFETIME, frame::FrameError, hello::Hello};

/// The setting that turns the remote link on. Until it is on, nothing is made or sent.
pub const PREF_PREVIEW: &str = "remote.preview";
/// The setting holding a relay's URL; empty means the developer's public relays.
pub const PREF_RELAY: &str = "remote.relay";

/// The protocol of a registered device operating a host.
pub const REMOTE_ALPN: &[u8] = b"xirius-remote/1";
/// The protocol of a device redeeming a pairing code; offered only while a code is open.
pub const PAIR_ALPN: &[u8] = b"xirius-pair/1";

/// Why a connection was closed, sent as the QUIC application close code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum CloseCode {
    /// Stopped by one of the two.
    Normal = 0,
    /// The key is not registered on the host.
    UnknownKey = 1,
    /// The key was revoked on the host.
    Revoked = 2,
    /// Another device is operating the host.
    Busy = 3,
    /// The versions differ.
    Version = 4,
    /// No pairing code is open, or it was used up.
    PairingClosed = 5,
    /// The same device connected again; the older link is closed.
    Replaced = 6,
    /// The other side sent something out of order, too large or malformed.
    Protocol = 7,
    /// The host stopped accepting remote links.
    NotAccepting = 8,
    /// The host took its song back (「ここで操作する」): the operating device does not
    /// connect again until it is asked to.
    TakenBack = 9,
}

impl CloseCode {
    pub(crate) fn var(self) -> VarInt {
        VarInt::from_u32(self as u32)
    }

    pub(crate) fn from_code(code: VarInt) -> Option<CloseCode> {
        Some(match code.into_inner() {
            0 => CloseCode::Normal,
            1 => CloseCode::UnknownKey,
            2 => CloseCode::Revoked,
            3 => CloseCode::Busy,
            4 => CloseCode::Version,
            5 => CloseCode::PairingClosed,
            6 => CloseCode::Replaced,
            7 => CloseCode::Protocol,
            8 => CloseCode::NotAccepting,
            9 => CloseCode::TakenBack,
            _ => return None,
        })
    }

    /// The code the other side closed with, if it closed with one of ours.
    pub(crate) fn of(e: &ConnectionError) -> Option<CloseCode> {
        match e {
            ConnectionError::ApplicationClosed(c) => CloseCode::from_code(c.error_code),
            _ => None,
        }
    }

    pub(crate) fn of_connect(e: &ConnectError) -> Option<CloseCode> {
        match e {
            ConnectError::Connection { source, .. }
            | ConnectError::Connecting {
                source: ConnectingError::ConnectionError { source, .. },
                ..
            } => CloseCode::of(source),
            _ => None,
        }
    }
}

/// Which relay carries the link when no direct path is found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayChoice {
    /// The developer's public relays; hosts are found through the public DNS, which holds
    /// only the relay's URL.
    Default,
    /// One relay of the person's own. The DNS is not used; the relay's URL travels in the
    /// pairing code and is kept in the list of hosts.
    Custom(RelayUrl),
}

impl RelayChoice {
    /// Reads `remote.relay`: empty is the default relays.
    pub fn parse(text: &str) -> Result<RelayChoice, SettingsError> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(RelayChoice::Default);
        }
        let url = RelayUrl::from_str(text).map_err(|_| SettingsError::RelayUrl)?;
        match url.scheme() {
            "https" | "http" => Ok(RelayChoice::Custom(url)),
            _ => Err(SettingsError::RelayUrl),
        }
    }
}

/// Where the endpoint talks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Network {
    /// Through the relay chosen, with direct paths found by iroh.
    Public(RelayChoice),
    /// Only on 127.0.0.1, with no relay, no DNS, no router mapping and no probes: nothing
    /// leaves the machine. For tests.
    Loopback,
}

/// The remote link's settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// `remote.preview`. Off: no key, no endpoint, nothing sent.
    pub enabled: bool,
    pub network: Network,
}

impl Settings {
    /// From the two settings' values.
    pub fn from_values(preview: bool, relay: &str) -> Result<Settings, SettingsError> {
        Ok(Settings {
            enabled: preview,
            network: Network::Public(RelayChoice::parse(relay)?),
        })
    }

    /// On, and only on this machine (tests).
    pub fn loopback() -> Settings {
        Settings {
            enabled: true,
            network: Network::Loopback,
        }
    }

    /// The relay put in pairing codes, the one hosts are reached through without the DNS.
    pub(crate) fn code_relay(&self) -> Option<RelayUrl> {
        match &self.network {
            Network::Public(RelayChoice::Custom(url)) => Some(url.clone()),
            _ => None,
        }
    }
}

/// A setting that could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsError {
    RelayUrl,
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SettingsError::RelayUrl => write!(
                f,
                "{PREF_RELAY} は https:// で始まる中継の URL か、空にしてください"
            ),
        }
    }
}

impl std::error::Error for SettingsError {}

/// Times that tests shorten, and the versions sent in `Hello`.
#[derive(Clone, Debug)]
pub struct Options {
    /// Sent in `Hello`; [`Hello::current`] outside tests.
    pub hello: Hello,
    /// How long a pairing code is accepted.
    pub code_lifetime: Duration,
    /// How long one side waits for the other's `Hello`, answer or pairing message.
    pub handshake_timeout: Duration,
    /// How long connecting once may take, for a pairing code or an update asked: tried once,
    /// it waits for a slow first lookup of the host.
    pub connect_timeout: Duration,
    /// How long one attempt of a link that keeps trying may take to connect. Short: a host that
    /// is back is reached by the next attempt, not after a long one to a host that was gone.
    pub attempt_timeout: Duration,
    /// The first wait before reconnecting; doubled each failure.
    pub retry_first: Duration,
    /// The longest wait between reconnection attempts.
    pub retry_max: Duration,
    /// How long a link hears nothing at all from the other side before it is taken as lost (the
    /// other PC gone, asleep, or off the network). Counted again from the first keep-alive
    /// sent after the last word, so a link is found lost about [`Options::keep_alive`] later.
    pub idle_timeout: Duration,
    /// How often a link that has nothing to send says it is there, below the network's own
    /// level: what keeps [`Options::idle_timeout`] from running out while both are there.
    pub keep_alive: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            hello: Hello::current(),
            code_lifetime: CODE_LIFETIME,
            handshake_timeout: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(15),
            attempt_timeout: Duration::from_secs(5),
            retry_first: Duration::from_secs(1),
            retry_max: Duration::from_secs(3),
            // Found lost about ten seconds after the last word; a few seconds without the
            // network (Wi-Fi coming back, a slow relay) do not end the link.
            idle_timeout: Duration::from_secs(8),
            keep_alive: Duration::from_secs(2),
        }
    }
}

/// Why the remote link could not do what was asked. Holds no keys, codes or secrets.
#[derive(Debug)]
pub enum LinkError {
    /// `remote.preview` is off; nothing was made.
    Disabled,
    /// The key or the lists could not be read or saved.
    Store(std::io::Error),
    /// The endpoint could not be made.
    Bind(String),
    /// The link or the endpoint is closed.
    Closed,
    /// A frame could not be read or written.
    Frame(FrameError),
    /// The other side did not answer in time.
    Timeout,
    /// Another Xirius on this computer has the remote link's folder open.
    InUse,
    /// This device is not accepting remote links now ([`crate::Host::set_accepting`]).
    NotAccepting,
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LinkError::Disabled => f.write_str("遠隔の操作は有効になっていません"),
            LinkError::Store(e) => write!(f, "遠隔の設定を読み書きできません: {e}"),
            LinkError::Bind(e) => write!(f, "通信の口を開けません: {e}"),
            LinkError::Closed => f.write_str("接続は閉じています"),
            LinkError::Frame(e) => e.fmt(f),
            LinkError::Timeout => f.write_str("相手から答えがありません"),
            LinkError::InUse => f.write_str("ほかの Xirius が遠隔の接続を使っています"),
            LinkError::NotAccepting => f.write_str("遠隔の受け付けが切になっています"),
        }
    }
}

impl std::error::Error for LinkError {}

impl From<std::io::Error> for LinkError {
    fn from(e: std::io::Error) -> Self {
        LinkError::Store(e)
    }
}

impl From<FrameError> for LinkError {
    fn from(e: FrameError) -> Self {
        LinkError::Frame(e)
    }
}

/// The pkarr publisher used with the default relays: it publishes the relay's URL and never an
/// IP address, whatever the endpoint's own filter is.
pub fn dns_publisher(pkarr_relay: url::Url) -> iroh::address_lookup::PkarrPublisherBuilder {
    PkarrPublisher::builder(pkarr_relay).addr_filter(AddrFilter::relay_only())
}

/// An endpoint with no check, for tests.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct NoHooks;

#[cfg(test)]
impl EndpointHooks for NoHooks {}

/// The links' timing: lost after `idle_timeout` without a word, kept up meanwhile by a word
/// every `keep_alive`.
fn transport(options: &Options) -> Result<QuicTransportConfig, LinkError> {
    let idle = IdleTimeout::try_from(options.idle_timeout)
        .map_err(|_| LinkError::Bind("idle timeout out of range".into()))?;
    Ok(QuicTransportConfig::builder()
        .max_idle_timeout(Some(idle))
        .keep_alive_interval(options.keep_alive)
        // iroh keeps each path up by itself, no less often than this.
        .default_path_keep_alive_interval(options.keep_alive)
        .build())
}

/// Makes the endpoint for `settings`. The caller has checked `settings.enabled`.
pub(crate) async fn bind(
    settings: &Settings,
    options: &Options,
    key: SecretKey,
    alpns: Vec<Vec<u8>>,
    hooks: Option<impl EndpointHooks + 'static>,
) -> Result<Endpoint, LinkError> {
    let mut builder = Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .transport_config(transport(options)?)
        .alpns(alpns);
    builder = match &settings.network {
        Network::Loopback => builder
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .map_err(|e| LinkError::Bind(e.to_string()))?
            .clear_address_lookup()
            .portmapper_config(PortmapperConfig::Disabled)
            .net_report_config(NetReportConfig::minimal()),
        Network::Public(RelayChoice::Default) => {
            let pkarr = url::Url::parse(iroh::address_lookup::N0_DNS_PKARR_RELAY_PROD)
                .map_err(|e| LinkError::Bind(e.to_string()))?;
            builder
                .relay_mode(RelayMode::Default)
                .addr_filter(AddrFilter::relay_only())
                .address_lookup(dns_publisher(pkarr))
                .address_lookup(PkarrResolver::n0_dns())
                .address_lookup(DnsAddressLookup::n0_dns())
        }
        Network::Public(RelayChoice::Custom(url)) => builder
            .relay_mode(RelayMode::custom([url.clone()]))
            .clear_address_lookup(),
    };
    if let Some(hooks) = hooks {
        builder = builder.hooks(hooks);
    }
    builder
        .bind()
        .await
        .map_err(|e| LinkError::Bind(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_relay_setting_is_read() {
        assert_eq!(RelayChoice::parse("  ").unwrap(), RelayChoice::Default);
        assert!(matches!(
            RelayChoice::parse("https://relay.example.org").unwrap(),
            RelayChoice::Custom(_)
        ));
        assert!(RelayChoice::parse("relay.example.org").is_err());
        assert!(RelayChoice::parse("ftp://relay.example.org").is_err());
        let off = Settings::from_values(false, "").unwrap();
        assert!(!off.enabled);
        assert_eq!(off.code_relay(), None);
    }

    #[test]
    fn close_codes_read_back() {
        for code in [
            CloseCode::Normal,
            CloseCode::UnknownKey,
            CloseCode::Revoked,
            CloseCode::Busy,
            CloseCode::Version,
            CloseCode::PairingClosed,
            CloseCode::Replaced,
            CloseCode::Protocol,
            CloseCode::NotAccepting,
            CloseCode::TakenBack,
        ] {
            assert_eq!(CloseCode::from_code(code.var()), Some(code));
        }
        assert_eq!(CloseCode::from_code(VarInt::from_u32(99)), None);
    }

    /// What the default relays' setting would publish to the public DNS, caught on this
    /// machine: the endpoint's addresses include IPv4 and IPv6 ones, and none reaches the
    /// packet.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_public_dns_record_holds_the_relay_and_no_ip_address() {
        use iroh::{
            TransportAddr,
            address_lookup::{AddressLookup, AddressLookupBuilder, EndpointData},
        };
        use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            let (head_end, length) = loop {
                let n = sock.read(&mut buf).await.unwrap();
                assert!(n > 0, "the request ended early");
                req.extend_from_slice(&buf[..n]);
                if let Some(end) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&req[..end]).to_ascii_lowercase();
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .map(|v| v.trim().parse::<usize>().unwrap())
                        .unwrap_or(0);
                    break (end + 4, length);
                }
            };
            while req.len() < head_end + length {
                let n = sock.read(&mut buf).await.unwrap();
                assert!(n > 0);
                req.extend_from_slice(&buf[..n]);
            }
            sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                .await
                .unwrap();
            let head = String::from_utf8_lossy(&req[..head_end]).into_owned();
            (head, req[head_end..head_end + length].to_vec())
        });

        let key = SecretKey::generate();
        let id = key.public();
        let ep = bind(
            &Settings::loopback(),
            &Options::default(),
            key,
            Vec::new(),
            None::<NoHooks>,
        )
        .await
        .unwrap();
        let publisher = dns_publisher(format!("http://127.0.0.1:{port}/pkarr").parse().unwrap())
            .into_address_lookup(&ep)
            .unwrap();
        let relay: RelayUrl = "https://relay.example.org./".parse().unwrap();
        let v4 = SocketAddr::from((Ipv4Addr::new(203, 0, 113, 77), 41641));
        let v6 = SocketAddr::from((
            Ipv6Addr::new(0x2001, 0xdb8, 0xabcd, 0, 0, 0, 0, 0x77),
            41641,
        ));
        publisher.publish(&EndpointData::new(vec![
            TransportAddr::Ip(v4),
            TransportAddr::Ip(v6),
            TransportAddr::Relay(relay.clone()),
        ]));

        let (head, payload) = timeout(Duration::from_secs(20), server)
            .await
            .unwrap()
            .unwrap();
        assert!(head.starts_with("PUT /pkarr/"), "{head}");
        assert!(head.contains(&id.to_z32()));
        let packet = iroh_dns::pkarr::SignedPacket::from_relay_payload(&id, &payload).unwrap();
        let info =
            iroh_dns::endpoint_info::EndpointInfo::from_pkarr_signed_packet(&packet).unwrap();
        assert_eq!(info.relay_urls().collect::<Vec<_>>(), vec![&relay]);
        assert_eq!(info.ip_addrs().count(), 0);
        // Not even as bytes or text somewhere in the packet.
        for needle in [
            &[203u8, 0, 113, 77][..],
            &v6.ip().to_string().into_bytes(),
            b"203.0.113.77",
            &[0x20, 0x01, 0x0d, 0xb8, 0xab, 0xcd],
            b"41641",
        ] {
            assert!(
                !payload.windows(needle.len()).any(|w| w == needle),
                "{needle:?}"
            );
        }
        ep.close().await;
    }
}
