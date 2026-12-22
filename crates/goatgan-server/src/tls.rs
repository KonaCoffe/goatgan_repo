//! HTTPS on `server.listen` (`server.tls`, docs/architecture.md 8.2).
//!
//! The certificate chain and key are PEM files. A task looks at their
//! modification times every `reloadCheck` and swaps in the new pair when they
//! change; a pair that does not load (half-written, key and certificate that
//! do not match) is logged and the current one stays.
//!
//! With `selfSigned` instead of files the server issues the pair itself
//! ([`self_signed`]) and serves it the same way.
//!
//! [`listen`] wraps a bound TCP listener for `axum::serve`. Handshakes run in
//! their own tasks, so a slow client does not hold up the others.

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::server::TlsStream;
use tokio_util::sync::CancellationToken;

use crate::config::TlsConfig;

/// How long a client has to finish the handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The loaded certificate and what serves it.
pub struct Tls {
    resolver: Arc<Reloading>,
    acceptor: tokio_rustls::TlsAcceptor,
    reload_check: Duration,
}

impl Tls {
    /// Reads the files. A server with `server.tls` does not start without them.
    /// With `selfSigned` they are the pair under `data_dir/tls`, issued here
    /// for the host of `base_url` when it is missing or out of date.
    pub fn load(cfg: &TlsConfig, data_dir: &Path, base_url: &str) -> anyhow::Result<Self> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let (cert, key) = match (&cfg.cert, &cfg.key) {
            (Some(c), Some(k)) => (c.clone(), k.clone()),
            _ => self_signed(&data_dir.join("tls"), base_url)?,
        };
        let pair = read_pair(&cert, &key, &provider)?;
        let resolver = Arc::new(Reloading {
            current: RwLock::new(Arc::new(pair)),
            stamp: Mutex::new(stamp(&cert, &key)),
            cert,
            key,
            provider: provider.clone(),
        });
        let mut server = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("TLS protocol versions")?
            .with_no_client_auth()
            .with_cert_resolver(resolver.clone());
        server.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            resolver,
            acceptor: tokio_rustls::TlsAcceptor::from(Arc::new(server)),
            reload_check: cfg.reload_check,
        })
    }

    /// Checks the files every `reloadCheck` until `stop`.
    pub fn spawn_reloader(&self, stop: CancellationToken) {
        let r = self.resolver.clone();
        let every = self.reload_check;
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            tick.tick().await;
            loop {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = tick.tick() => {}
                }
                let r = r.clone();
                let _ = tokio::task::spawn_blocking(move || r.reload_if_changed()).await;
            }
        });
    }

    /// The certificate in use, for tests and logs.
    pub fn current(&self) -> Arc<CertifiedKey> {
        self.resolver.current.read().unwrap().clone()
    }
}

/// Serves the current pair, which [`Reloading::reload_if_changed`] replaces.
struct Reloading {
    current: RwLock<Arc<CertifiedKey>>,
    cert: PathBuf,
    key: PathBuf,
    /// Modification times of the two files when last read.
    stamp: Mutex<(Option<SystemTime>, Option<SystemTime>)>,
    provider: Arc<CryptoProvider>,
}

impl std::fmt::Debug for Reloading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reloading")
            .field("cert", &self.cert)
            .field("key", &self.key)
            .finish()
    }
}

impl ResolvesServerCert for Reloading {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.current.read().unwrap().clone())
    }
}

impl Reloading {
    fn reload_if_changed(&self) {
        let now = stamp(&self.cert, &self.key);
        {
            let mut last = self.stamp.lock().unwrap();
            if *last == now {
                return;
            }
            *last = now;
        }
        match read_pair(&self.cert, &self.key, &self.provider) {
            Ok(k) => {
                *self.current.write().unwrap() = Arc::new(k);
                tracing::info!(cert = %self.cert.display(), "TLS certificate reloaded");
            }
            Err(e) => {
                tracing::warn!(err = format!("{e:#}"), "TLS certificate files changed but do not load; keeping the current certificate");
            }
        }
    }
}

fn stamp(cert: &Path, key: &Path) -> (Option<SystemTime>, Option<SystemTime>) {
    let m = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    (m(cert), m(key))
}

fn read_pair(cert: &Path, key: &Path, provider: &CryptoProvider) -> anyhow::Result<CertifiedKey> {
    let chain = CertificateDer::pem_file_iter(cert)
        .and_then(|it| it.collect::<Result<Vec<_>, _>>())
        .with_context(|| format!("server.tls.cert {}", cert.display()))?;
    anyhow::ensure!(
        !chain.is_empty(),
        "server.tls.cert {}: no certificate in the file",
        cert.display()
    );
    let der = PrivateKeyDer::from_pem_file(key)
        .with_context(|| format!("server.tls.key {}", key.display()))?;
    let signing = provider
        .key_provider
        .load_private_key(der)
        .with_context(|| format!("server.tls.key {}: unsupported key", key.display()))?;
    let ck = CertifiedKey::new(chain, signing);
    ck.keys_match().with_context(|| {
        format!(
            "server.tls.key {} does not belong to the certificate {}",
            key.display(),
            cert.display()
        )
    })?;
    Ok(ck)
}

/// The certificate of a `selfSigned` server, under `data.dir/tls`. Clients
/// that should trust the server import this file.
pub const SELF_SIGNED_CERT: &str = "self-signed.pem";
const SELF_SIGNED_KEY: &str = "self-signed.key";
/// The names the certificate was issued for and when it ends (Unix seconds).
const SELF_SIGNED_INFO: &str = "self-signed.txt";
/// Clients on Apple systems refuse server certificates that last more than 825 days.
const SELF_SIGNED_DAYS: u64 = 820;
/// A start this close to the end issues the next certificate.
const SELF_SIGNED_RENEW_DAYS: u64 = 30;
const DAY: u64 = 86_400;

/// The certificate and key files of a `selfSigned` server in `dir`. They are
/// issued when they are missing, when the host of `base_url` is not among the
/// certificate's names, and in the certificate's last days. The certificate
/// signs nothing else (it is no CA) and is for server authentication only.
pub fn self_signed(dir: &Path, base_url: &str) -> anyhow::Result<(PathBuf, PathBuf)> {
    let (cert, key, info) = (
        dir.join(SELF_SIGNED_CERT),
        dir.join(SELF_SIGNED_KEY),
        dir.join(SELF_SIGNED_INFO),
    );
    let mut names = vec!["localhost".to_string(), "127.0.0.1".into(), "::1".into()];
    let host = reqwest::Url::parse(base_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_matches(['[', ']']).to_string()));
    if let Some(h) = host.filter(|h| !names.contains(h)) {
        names.push(h);
    }
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let today = secs / DAY;
    let listed = names.join("\n");
    let kept = std::fs::read_to_string(&info).unwrap_or_default();
    let current = kept.rsplit_once("\nuntil ").is_some_and(|(n, until)| {
        n == listed
            && until
                .trim()
                .parse::<u64>()
                .is_ok_and(|u| u > secs + SELF_SIGNED_RENEW_DAYS * DAY)
    });
    if current && cert.is_file() && key.is_file() {
        return Ok((cert, key));
    }

    let until = (today + SELF_SIGNED_DAYS) * DAY;
    let date = |days: u64| {
        let (y, m, d) = civil(days);
        rcgen::date_time_ymd(y, m, d)
    };
    let mut params =
        rcgen::CertificateParams::new(names.clone()).context("self-signed certificate names")?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, names.last().unwrap().as_str());
    params
        .distinguished_name
        .push(rcgen::DnType::OrganizationName, "Goatgan Repo");
    params.not_before = date(today);
    params.not_after = date(today + SELF_SIGNED_DAYS);
    params.is_ca = rcgen::IsCa::ExplicitNoCa;
    params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let pair = rcgen::KeyPair::generate().context("self-signed key")?;
    let issued = params
        .self_signed(&pair)
        .context("self-signed certificate")?;
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    // A new file, so it is private from the start whatever was there before.
    let _ = std::fs::remove_file(&key);
    crate::host::write_private(&key, &pair.serialize_pem())?;
    std::fs::write(&cert, issued.pem()).with_context(|| format!("write {}", cert.display()))?;
    std::fs::write(&info, format!("{listed}\nuntil {until}\n"))
        .with_context(|| format!("write {}", info.display()))?;
    tracing::info!(cert = %cert.display(), names = names.join(", "), days = SELF_SIGNED_DAYS, "issued a self-signed TLS certificate");
    Ok((cert, key))
}

/// Year, month and day of the day `days` after 1970-01-01.
fn civil(days: u64) -> (i32, u8, u8) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year as i32, month as u8, day as u8)
}

/// A TCP listener whose connections arrive after the TLS handshake.
pub struct TlsListener {
    rx: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    local: SocketAddr,
}

/// Accepts on `tcp` until `stop`, handing finished handshakes to the server.
pub fn listen(tcp: TcpListener, tls: &Tls, stop: CancellationToken) -> io::Result<TlsListener> {
    let local = tcp.local_addr()?;
    let (tx, rx) = mpsc::channel(64);
    let acceptor = tls.acceptor.clone();
    tokio::spawn(async move {
        loop {
            let (stream, peer) = tokio::select! {
                _ = stop.cancelled() => return,
                r = tcp.accept() => match r {
                    Ok(c) => c,
                    Err(e) => {
                        // Out of file descriptors and the like: wait, as axum does.
                        tracing::debug!(err = %e, "accept");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                },
            };
            let acceptor = acceptor.clone();
            let tx = tx.clone();
            tokio::spawn(async move {
                match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                    Ok(Ok(s)) => {
                        let _ = tx.send((s, peer)).await;
                    }
                    Ok(Err(e)) => tracing::debug!(%peer, err = %e, "TLS handshake"),
                    Err(_) => tracing::debug!(%peer, "TLS handshake timed out"),
                }
            });
        }
    });
    Ok(TlsListener { rx, local })
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.rx.recv().await {
            Some(c) => c,
            // The accept task ended: the server is stopping.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self.local)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn civil_dates() {
        assert_eq!(super::civil(0), (1970, 1, 1));
        assert_eq!(super::civil(59), (1970, 3, 1));
        assert_eq!(super::civil(19_782), (2024, 2, 29));
        assert_eq!(super::civil(20_809), (2026, 12, 22));
    }
}
