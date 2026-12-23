//! How the Miniserver connection is secured, and remembering what the first
//! connection learned about it.
//!
//! `miniserver.tls` picks the mode:
//!
//! * `loxonecloud` - a Generation 2 Miniserver reached by IP presents a public
//!   certificate for `*.{serial}.dyndns.loxonecloud.com`. The chain is checked
//!   against the public roots and the name against the serial instead of the
//!   address dialled. Without a configured serial the first certificate teaches
//!   it, and loxInFlux writes it to `config.toml`, so that happens once.
//! * `loxonecloud-offline` - as `loxonecloud`, for a Miniserver without
//!   internet access, which cannot renew its certificate: an expired one is
//!   accepted, but only with the key in `cert_sha256`. loxInFlux writes that key
//!   itself from the last certificate that passed in full, or, when there is
//!   none yet, from the first expired one, once.
//! * `webpki` - a publicly trusted certificate for the name in `host`.
//! * `pinned` - only the key in `cert_sha256`, for a certificate the operator
//!   uploaded in Loxone Config. loxInFlux never writes that field in this mode.
//! * `off` - plain http, for a Miniserver without TLS (Generation 1).
//! * `auto`, the default - `loxonecloud` on port 443, whatever `port` says:
//!   a configuration from before TLS keeps working with a Generation 2
//!   Miniserver and is never downgraded to plain http. A different `port` is
//!   ignored with a warning; there is deliberately no fallback to http, which
//!   anyone able to block 443 could force. `tls_verify = true`, the old
//!   setting, makes it `webpki` on 443, as before.

use crate::config::{Config, Miniserver};
use TlsSetting as Mode;
use anyhow::{Context, Result, bail};
use loxwebsocket::{ExpiredCertificates, LoxoneCloudOptions, TlsMode};
use serde::Deserialize;
use std::io::Write;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(try_from = "String")]
pub enum TlsSetting {
    #[default]
    Auto,
    LoxoneCloud,
    LoxoneCloudOffline,
    WebPki,
    Pinned,
    Off,
}
impl TryFrom<String> for TlsSetting {
    type Error = String;
    fn try_from(value: String) -> std::result::Result<Self, Self::Error> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "loxonecloud" => Ok(Self::LoxoneCloud),
            "loxonecloud-offline" => Ok(Self::LoxoneCloudOffline),
            "webpki" => Ok(Self::WebPki),
            "pinned" => Ok(Self::Pinned),
            "off" => Ok(Self::Off),
            _ => Err("miniserver.tls must be auto, loxonecloud, loxonecloud-offline, webpki, pinned or off".into()),
        }
    }
}
impl TlsSetting {
    fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::LoxoneCloud => "loxonecloud",
            Self::LoxoneCloudOffline => "loxonecloud-offline",
            Self::WebPki => "webpki",
            Self::Pinned => "pinned",
            Self::Off => "off",
        }
    }
}

/// Where the WebSocket goes, and how what answers there is checked.
#[derive(Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub url: String,
    pub tls: TlsMode,
    pub plaintext: bool,
    /// Chosen by `auto`, which connects over TLS on 443 only.
    pub auto: bool,
    /// The configured port that `auto` ignored in favour of 443.
    pub ignored_port: Option<u16>,
    /// A Loxone Cloud mode: the learned serial and key are written back.
    pub remembers: bool,
}

/// The configured serial: twelve hex digits, `:` and `-` ignored, upper case.
pub fn parse_serial(text: &str) -> Option<String> {
    let digits: String = text
        .trim()
        .chars()
        .filter(|c| !matches!(c, ':' | '-'))
        .collect();
    (digits.len() == 12 && digits.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| digits.to_ascii_uppercase())
}

/// A SHA-256 fingerprint: 64 hex digits, `:` ignored.
pub fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    let digits: Vec<u8> = text.trim().bytes().filter(|b| *b != b':').collect();
    if digits.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (byte, pair) in out.iter_mut().zip(digits.as_chunks::<2>().0) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

pub fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An optional string that the file spells as `""` when unset.
pub fn set(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

impl Endpoint {
    /// The URL and TLS policy for the configured Miniserver, or what
    /// contradicts itself in the configuration.
    pub fn resolve(ms: &Miniserver) -> Result<Self> {
        let mut mode = ms.tls;
        let (port, ignored_port) = match mode {
            Mode::Auto => (443, (ms.port != 443).then_some(ms.port)),
            _ => (ms.port, None),
        };
        if ms.tls_verify {
            match mode {
                Mode::Auto => mode = Mode::WebPki,
                Mode::WebPki => {}
                other => bail!(
                    "miniserver.tls_verify = true is the old spelling of tls = \"webpki\" and contradicts tls = \"{}\"; remove tls_verify",
                    other.name()
                ),
            }
        }
        let serial = match set(&ms.serial) {
            None => None,
            Some(text) => Some(parse_serial(text).with_context(|| {
                format!(
                    "miniserver.serial must be the Miniserver's serial number, twelve hex digits such as 504F94A00000, got '{text}'"
                )
            })?),
        };
        let fingerprint = match set(&ms.cert_sha256) {
            None => None,
            Some(text) => Some(parse_sha256(text).with_context(|| {
                format!(
                    "miniserver.cert_sha256 is not a SHA-256 fingerprint (64 hex digits): '{text}'"
                )
            })?),
        };
        let plain_port = mode == Mode::Off;
        if fingerprint.is_some() && (plain_port || mode == Mode::WebPki) {
            bail!(
                "miniserver.cert_sha256 is set, but tls = \"{}\" does not use it; clear it",
                if ms.tls_verify && mode == Mode::WebPki {
                    "webpki (tls_verify = true)"
                } else {
                    mode.name()
                }
            );
        }
        let host = if ms.host.contains(':') && !ms.host.starts_with('[') {
            format!("[{}]", ms.host)
        } else {
            ms.host.clone()
        };
        if plain_port {
            return Ok(Self {
                url: match port {
                    80 => format!("http://{host}"),
                    p => format!("http://{host}:{p}"),
                },
                // Unused over http.
                tls: TlsMode::default(),
                plaintext: true,
                auto: false,
                ignored_port: None,
                remembers: false,
            });
        }
        // Without a serial or a known key, the first expired certificate from
        // any Loxone Miniserver would teach its own serial and key for good.
        if mode == Mode::LoxoneCloudOffline && serial.is_none() && fingerprint.is_none() {
            bail!(
                "miniserver.tls = \"loxonecloud-offline\" needs miniserver.serial (from the device or Loxone Config) until a certificate key is on file"
            );
        }
        if port == 80 {
            bail!(
                "miniserver.tls is \"{}\", but port 80 is plain http; TLS is served on 443",
                mode.name()
            );
        }
        let cloud = |expired: ExpiredCertificates| {
            let mut options = LoxoneCloudOptions::default().with_expired(expired);
            if let Some(serial) = &serial {
                options = options.with_serial(serial.clone());
            }
            if let Some(key) = fingerprint {
                options = options.with_known_spki(key);
            }
            TlsMode::LoxoneCloud(options)
        };
        let tls = match mode {
            Mode::Auto | Mode::LoxoneCloud => cloud(ExpiredCertificates::Reject),
            Mode::LoxoneCloudOffline => cloud(ExpiredCertificates::KnownKeyOrFirstContact),
            Mode::WebPki => TlsMode::WebPki,
            Mode::Pinned => TlsMode::Pinned {
                spki_sha256: fingerprint.context(
                    "miniserver.tls is \"pinned\" but miniserver.cert_sha256 is empty; the README shows how to take it from the certificate file you uploaded",
                )?,
            },
            Mode::Off => unreachable!("plain modes returned above"),
        };
        Ok(Self {
            url: match port {
                443 => format!("https://{host}"),
                p => format!("https://{host}:{p}"),
            },
            remembers: matches!(tls, TlsMode::LoxoneCloud(_)),
            tls,
            plaintext: false,
            auto: ms.tls == Mode::Auto,
            ignored_port,
        })
    }

    /// One line on how the connection is checked, for the startup log.
    pub fn describe(&self, ms: &Miniserver) {
        if let Some(port) = self.ignored_port {
            tracing::warn!(
                configured_port = port,
                url = %self.url,
                "miniserver.port is ignored: tls = \"auto\" always connects with TLS on 443. Set miniserver.port = 443 to silence this. A Generation 1 Miniserver without TLS needs tls = \"off\" (with its port); TLS on another port needs an explicit mode such as tls = \"loxonecloud\""
            );
        }
        if self.plaintext {
            tracing::warn!(
                url = %self.url,
                "Miniserver connection without TLS (tls = \"off\"): values and the configuration cross the network readable, and whoever can intercept the traffic can take over the login. Only for a Generation 1 Miniserver on a network you trust"
            );
            return;
        }
        match &self.tls {
            TlsMode::LoxoneCloud(_) => match set(&ms.serial) {
                Some(serial) => {
                    tracing::info!(url = %self.url, serial, "Miniserver certificate checked against its serial")
                }
                None => {
                    tracing::info!(url = %self.url, "Miniserver certificate checked against the public roots; its serial is learned on this first connection and saved")
                }
            },
            TlsMode::Pinned { .. } => {
                tracing::info!(url = %self.url, "Miniserver certificate pinned to miniserver.cert_sha256")
            }
            _ => {
                tracing::info!(url = %self.url, "Miniserver certificate checked against the public roots and the host name")
            }
        }
    }
}

/// The client's connect error, with what usually causes it when the
/// certificate was refused. None of the hints may send anyone to read a
/// fingerprint off this connection: whoever made it fail could be the one
/// answering, and would then be pinned.
pub fn explain(error: &loxwebsocket::Error, endpoint: &Endpoint) -> String {
    use loxwebsocket::Error as E;
    let detail = error.to_string();
    let hint = match error {
        // `auto` only ever dials TLS on 443: a Generation 1 Miniserver (no
        // TLS) or a forwarded port is the usual reason it finds nothing there,
        // whatever port the file names.
        E::Io(_) | E::Http(_) | E::WebSocket(_) | E::Timeout(_) | E::Closed(_) if endpoint.auto => {
            let ignored = endpoint
                .ignored_port
                .map(|port| format!(" and ignores miniserver.port = {port}"))
                .unwrap_or_default();
            return format!(
                "{detail} (tls = \"auto\" connects with TLS on port 443 only{ignored}. A Generation 1 Miniserver without TLS needs tls = \"off\" with its port; TLS on another port needs an explicit mode such as tls = \"loxonecloud\")"
            );
        }
        // The library's own text offers turning admin access off, which
        // loxInFlux cannot do: it has to read the configuration.
        loxwebsocket::Error::AdminAccessDenied => {
            return "the Miniserver user has no right to Loxone Config. loxInFlux reads the deployed configuration, which firmware 17.3.12.11 and later hand out only to such a user: give miniserver.user that right in the user management of Loxone Config, or configure a user that has it".to_owned();
        }
        loxwebsocket::Error::TlsPinMismatch { .. } => {
            "the certificate's key is not the one in miniserver.cert_sha256"
        }
        loxwebsocket::Error::PlaintextNotAllowed => {
            "a Miniserver without TLS (Generation 1) needs miniserver.tls = \"off\""
        }
        loxwebsocket::Error::Tls(_) => {
            let lower = detail.to_ascii_lowercase();
            if lower.contains("expired") || lower.contains("notvalidyet") {
                "the Miniserver's certificate is outside its validity period. It renews it through ca.loxonecloud.com every few months, so check that the Miniserver reaches the internet and that this host's clock is right. For a Miniserver kept offline on purpose, miniserver.tls = \"loxonecloud-offline\" accepts the expired certificate with the key loxInFlux knows; if that mode is already set, the key is not the one in miniserver.cert_sha256 - see the README before clearing it"
            } else if lower.contains("notvalidforname") || lower.contains("not valid for name") {
                "the certificate is not for the configured miniserver.serial (or, with webpki, for the name in miniserver.host) - check both. If both are right, something other than this Miniserver is answering"
            } else if lower.contains("unknownissuer") || lower.contains("unknown issuer") {
                "no public root vouches for the certificate. If this connection worked before and nobody uploaded a certificate in Loxone Config, something other than the Miniserver may be answering - do not work around it. If you uploaded your own, use miniserver.tls = \"pinned\" with the fingerprint taken from that file, see the README"
            } else if lower.contains("applicationverificationfailure") {
                "the certificate's key is not the one in miniserver.cert_sha256"
            } else {
                "a Miniserver without TLS (Generation 1) needs miniserver.tls = \"off\""
            }
        }
        _ => return detail,
    };
    format!("{detail} ({hint})")
}

/// What [`remember`] changed in the file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Remembered {
    pub serial: bool,
    pub key: bool,
}

/// Write a learned serial and certificate key into the `[miniserver]` table of
/// the configuration file, editing only those two entries.
///
/// Decided against the file as it is now, not as it was loaded: a serial that
/// is set is never replaced, and outside the Loxone Cloud modes nothing is
/// written - under `pinned`, `cert_sha256` is the operator's own pin. The
/// edited file has to load as a valid configuration, or it is not written.
pub fn remember(path: &Path, serial: Option<&str>, key: Option<&[u8; 32]>) -> Result<Remembered> {
    // Follow a symlink so the link stays one and the target is replaced.
    let target =
        std::fs::canonicalize(path).with_context(|| format!("Resolving {}", path.display()))?;
    let raw = std::fs::read_to_string(&target)
        .with_context(|| format!("Reading {}", target.display()))?;
    let current = Config::parse(&raw).context("The configuration file no longer loads")?;
    let ms = &current.miniserver;
    let mut done = Remembered::default();
    if !Endpoint::resolve(ms).is_ok_and(|e| e.remembers) {
        return Ok(done);
    }
    let mut document: toml_edit::DocumentMut =
        raw.parse().context("Parsing the configuration file")?;
    let table = document
        .entry("miniserver")
        .or_insert(toml_edit::table())
        .as_table_like_mut()
        .context("[miniserver] is not a table")?;
    if let Some(serial) = serial
        && set(&ms.serial).is_none()
    {
        table.insert("serial", toml_edit::value(serial));
        done.serial = true;
    }
    if let Some(key) = key
        && set(&ms.cert_sha256).and_then(parse_sha256).as_ref() != Some(key)
    {
        table.insert("cert_sha256", toml_edit::value(hex(key)));
        done.key = true;
    }
    if done == Remembered::default() {
        return Ok(done);
    }
    let text = document.to_string();
    Config::parse(&text).context("The edited configuration would not load; nothing was written")?;
    write_replacing(&target, text.as_bytes())?;
    Ok(done)
}

/// Replace `target` with `contents` through a temporary file in the same
/// directory, so a crash leaves the old file or the new one, never half of
/// the one with the passwords. Mode and, where permitted, owner are carried
/// over.
///
/// A file that is not writable is refused before any of that: a rename would
/// replace it regardless of its own permissions, and a read-only file is how
/// an operator says it must not change. Where no temporary file can be made
/// or renamed (a directory loxInFlux may not write, a file bind-mounted on its
/// own) the file is written in place instead.
fn write_replacing(target: &Path, contents: &[u8]) -> Result<()> {
    let context = || format!("Writing {}", target.display());
    let meta = std::fs::metadata(target).with_context(context)?;
    // Opened for writing, not truncated: only the permission is asked.
    drop(
        std::fs::OpenOptions::new()
            .write(true)
            .open(target)
            .with_context(context)?,
    );
    let name = target
        .file_name()
        .context("config path has no file name")?
        .to_string_lossy();
    let temp = target.with_file_name(format!(".{name}.loxinflux-{}", std::process::id()));
    let replaced = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.set_permissions(meta.permissions())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // Best effort: only root may hand a file to someone else.
            let _ = std::os::unix::fs::fchown(&file, Some(meta.uid()), Some(meta.gid()));
        }
        file.write_all(contents)?;
        file.sync_all()?;
        std::fs::rename(&temp, target)
    })();
    if replaced.is_err() {
        let _ = std::fs::remove_file(&temp);
        std::fs::write(target, contents).with_context(context)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ab00000000000000000000000000000000000000000000000000000000000001";

    fn ms(port: u16, tls: &str) -> Miniserver {
        Miniserver {
            host: "10.0.0.1".into(),
            port,
            tls: TlsSetting::try_from(tls.to_owned()).unwrap(),
            ..Default::default()
        }
    }
    fn refusal(m: &Miniserver) -> String {
        format!("{:#}", Endpoint::resolve(m).unwrap_err())
    }

    #[test]
    fn auto_always_uses_tls_on_443() {
        for port in [80, 8080, 443] {
            let e = Endpoint::resolve(&ms(port, "auto")).unwrap();
            assert_eq!(e.url, "https://10.0.0.1", "port {port}");
            assert_eq!(e.tls, TlsMode::LoxoneCloud(LoxoneCloudOptions::default()));
            assert!(!e.plaintext && e.remembers);
            assert_eq!(e.ignored_port, (port != 443).then_some(port));
        }
        let mut v6 = ms(80, "auto");
        v6.host = "::1".into();
        assert_eq!(Endpoint::resolve(&v6).unwrap().url, "https://[::1]");
        // A remembered key belongs to auto too, which is a Loxone Cloud mode.
        let mut known = ms(80, "auto");
        known.cert_sha256 = Some(KEY.into());
        assert!(Endpoint::resolve(&known).is_ok());
    }

    #[test]
    fn tls_verify_still_means_webpki() {
        let mut m = ms(80, "auto");
        m.tls_verify = true;
        let e = Endpoint::resolve(&m).unwrap();
        assert_eq!(
            (e.url.as_str(), &e.tls),
            ("https://10.0.0.1", &TlsMode::WebPki)
        );
        assert!(!e.remembers);
        let mut m = ms(443, "loxonecloud");
        m.tls_verify = true;
        assert!(refusal(&m).contains("remove tls_verify"));
    }

    #[test]
    fn explicit_modes_do_what_they_say() {
        let mut m = ms(8443, " LoxoneCloud ");
        m.serial = Some("50:4F:94:a0:00:00".into());
        m.cert_sha256 = Some(KEY.into());
        let e = Endpoint::resolve(&m).unwrap();
        assert_eq!(e.url, "https://10.0.0.1:8443");
        let TlsMode::LoxoneCloud(online) = e.tls else {
            panic!()
        };
        assert_eq!(online.serial.as_deref(), Some("504F94A00000"));
        assert_eq!(online.expired, ExpiredCertificates::Reject);
        assert_eq!(online.known_spki_sha256.map(|k| k[0]), Some(0xab));

        m.tls = TlsSetting::LoxoneCloudOffline;
        let TlsMode::LoxoneCloud(offline) = Endpoint::resolve(&m).unwrap().tls else {
            panic!()
        };
        assert_eq!(offline.expired, ExpiredCertificates::KnownKeyOrFirstContact);

        m.tls = TlsSetting::Pinned;
        let pinned = Endpoint::resolve(&m).unwrap();
        assert!(matches!(pinned.tls, TlsMode::Pinned { spki_sha256 } if spki_sha256[31] == 1));
        assert!(!pinned.remembers);

        assert_eq!(
            Endpoint::resolve(&ms(443, "webpki")).unwrap().tls,
            TlsMode::WebPki
        );
        let off = Endpoint::resolve(&ms(8080, "off")).unwrap();
        assert_eq!(off.url, "http://10.0.0.1:8080");
        assert!(off.plaintext && off.ignored_port.is_none() && !off.remembers);
    }

    #[test]
    fn contradictions_are_refused() {
        assert!(refusal(&ms(443, "pinned")).contains("cert_sha256 is empty"));
        assert!(refusal(&ms(80, "loxonecloud")).contains("TLS is served on 443"));
        assert!(refusal(&ms(443, "loxonecloud-offline")).contains("needs miniserver.serial"));
        let mut known = ms(443, "loxonecloud-offline");
        known.cert_sha256 = Some(KEY.into());
        assert!(Endpoint::resolve(&known).is_ok(), "a known key suffices");
        for (port, mode) in [(443, "webpki"), (80, "off")] {
            let mut m = ms(port, mode);
            m.cert_sha256 = Some(KEY.into());
            assert!(refusal(&m).contains("does not use it"), "{mode}");
        }
        let mut m = ms(443, "loxonecloud");
        m.cert_sha256 = Some("abc".into());
        assert!(refusal(&m).contains("not a SHA-256"));
        m.cert_sha256 = Some(String::new());
        m.serial = Some("504F94".into());
        assert!(refusal(&m).contains("twelve hex digits"));
        m.serial = Some(" ".into());
        assert!(Endpoint::resolve(&m).is_ok(), "blank means unset");
    }

    #[test]
    fn hints_never_send_anyone_to_pin_what_answered() {
        let explicit = Endpoint::resolve(&ms(443, "loxonecloud")).unwrap();
        let tls = |s: &str| explain(&loxwebsocket::Error::Tls(s.into()), &explicit);
        let expired = tls("invalid peer certificate: Expired");
        assert!(expired.contains("clock") && expired.contains("loxonecloud-offline"));
        assert!(tls("invalid peer certificate: NotValidForName").contains("miniserver.serial"));
        assert!(tls("invalid peer certificate: UnknownIssuer").contains("do not work around it"));
        assert!(tls("received corrupt message").contains("tls = \"off\""));
        let refused = || loxwebsocket::Error::Io(std::io::ErrorKind::ConnectionRefused.into());
        let on_80 = Endpoint::resolve(&ms(80, "auto")).unwrap();
        let gen1 = explain(&refused(), &on_80);
        assert!(gen1.contains("ignores miniserver.port = 80") && gen1.contains("tls = \"off\""));
        // Already on 443 under auto: still the hint, without a port to blame.
        let on_443 = Endpoint::resolve(&ms(443, "auto")).unwrap();
        let hint = explain(&refused(), &on_443);
        assert!(
            hint.contains("443 only.") && !hint.contains("ignores"),
            "{hint}"
        );
        // A refused login is not a port question.
        let login = loxwebsocket::Error::CredentialsRejected { code: 401 };
        assert_eq!(explain(&login, &on_443), login.to_string());
        assert_eq!(explain(&refused(), &explicit), refused().to_string());
        assert!(
            explain(&loxwebsocket::Error::PlaintextNotAllowed, &explicit).contains("tls = \"off\"")
        );
        assert_eq!(
            explain(&loxwebsocket::Error::Timeout("x".into()), &explicit),
            loxwebsocket::Error::Timeout("x".into()).to_string()
        );
        // loxInFlux cannot turn admin access off, so it never suggests that.
        let admin = explain(&loxwebsocket::Error::AdminAccessDenied, &on_443);
        assert!(admin.contains("Loxone Config") && !admin.contains("turn admin access off"));
    }

    fn file(contents: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, contents).unwrap();
        (dir, path)
    }
    const KEY_BYTES: [u8; 32] = {
        let mut k = [0u8; 32];
        k[0] = 0xab;
        k[31] = 1;
        k
    };

    #[test]
    fn remember_edits_only_its_two_entries() {
        let original = "# my notes\n[miniserver]\nhost = \"10.0.0.1\" # the house\nport = 443\npassword = \"secret\"\n\n[telegraf]\nport = 8094\n";
        let (_dir, path) = file(original);
        let done = remember(&path, Some("504F94A00000"), Some(&KEY_BYTES)).unwrap();
        assert_eq!(
            done,
            Remembered {
                serial: true,
                key: true
            }
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# my notes\n[miniserver]\nhost = \"10.0.0.1\" # the house\n"));
        assert!(
            text.contains("serial = \"504F94A00000\"")
                && text.contains(&format!("cert_sha256 = \"{KEY}\""))
        );
        assert!(text.contains("[telegraf]\nport = 8094"));
        let loaded = Config::parse(&text).unwrap();
        assert_eq!(set(&loaded.miniserver.serial), Some("504F94A00000"));

        // Nothing new: nothing written. A configured serial is never replaced.
        assert_eq!(
            remember(&path, Some("504F94A00000"), Some(&KEY_BYTES)).unwrap(),
            Remembered::default()
        );
        let done = remember(&path, Some("504F94FFFFFF"), None).unwrap();
        assert!(!done.serial);
        // A renewed certificate replaces the key.
        let mut renewed = KEY_BYTES;
        renewed[5] = 7;
        assert!(remember(&path, None, Some(&renewed)).unwrap().key);
    }

    #[test]
    fn remember_leaves_other_modes_alone() {
        for original in [
            format!("[miniserver]\nport = 443\ntls = \"pinned\"\ncert_sha256 = \"{KEY}\"\n"),
            "[miniserver]\nport = 443\ntls = \"webpki\"\n".to_owned(),
            "[miniserver]\nport = 80\ntls = \"off\"\n".to_owned(),
            "[miniserver]\nport = 443\ntls_verify = true\n".to_owned(),
        ] {
            let (_dir, path) = file(&original);
            assert_eq!(
                remember(&path, Some("504F94A00000"), Some(&[9; 32])).unwrap(),
                Remembered::default()
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }
    }

    #[cfg(unix)]
    #[test]
    fn remember_keeps_the_mode_and_respects_a_read_only_file() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let (dir, path) = file("[miniserver]\nport = 443\n");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        remember(&path, Some("504F94A00000"), None).unwrap();
        assert_eq!(mode(&path), 0o600);

        // A read-only file in a writable directory: a rename could replace
        // it, but the operator said no. Root may write regardless.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        if let Err(error) = remember(&path, None, Some(&KEY_BYTES)) {
            assert!(format!("{error:#}").contains("Writing"), "{error:#}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
            assert_eq!(mode(&path), 0o400);
        }

        // A writable file in a directory loxInFlux may not write: in place.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = remember(&path, None, Some(&KEY_BYTES));
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.unwrap().key);
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("cert_sha256")
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no temporary file left"
        );
    }
}
