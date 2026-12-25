//! Secure connections to servers people run themselves. A certificate is trusted when a public
//! authority or this computer does (many homes add an authority of their own to the system), or when
//! it's the very one the person said yes to for that server, having seen its fingerprint. Nothing else:
//! what's wrong with another one is remembered, so that they can be asked.

use crate::tr;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex, OnceLock};

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore,
    SignatureScheme, StreamOwned,
};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport,
};

/// Why a server's certificate isn't trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrong {
    /// It's from nobody this computer knows: most often the server made it itself.
    Unknown,
    /// It ran out, or isn't valid yet.
    Date,
    /// It's for another address.
    Name,
    /// Anything else.
    Other,
}

/// A certificate that wasn't trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// SHA-256 of it, as "AB:CD:…".
    pub fingerprint: String,
    pub wrong: Wrong,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The certificates people said yes to: a server's name, and which one.
static TRUSTED: Mutex<Option<HashSet<(String, String)>>> = Mutex::new(None);
/// The last one of each server that wasn't trusted.
static SHOWN: Mutex<Option<HashMap<String, Shown>>> = Mutex::new(None);

/// The one that each server showed last, if it's only trusted because somebody said yes to it.
static USED: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// What the person should know of a server whose certificate isn't trusted any more: that doesn't pass by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Odd {
    /// They said yes to one, and it shows another.
    Another,
    /// Its time is over.
    Old,
}

impl Odd {
    pub fn word(self) -> &'static str {
        match self {
            Odd::Another => "another",
            Odd::Old => "old",
        }
    }

    pub fn from(word: &str) -> Self {
        match word {
            "old" => Odd::Old,
            _ => Odd::Another,
        }
    }

    /// For the person.
    pub fn words(self) -> String {
        match self {
            Odd::Another => tr!(
                "Your server shows another certificate than the one you said yes to. If the server made a new one, sign in again to check it. If it didn't, this network may be answering in its place."
            ),
            Odd::Old => tr!(
                "Your server's certificate has run out, so nothing is sent to it for now. It has to be renewed on the server. (If it hasn't run out, check this computer's date.)"
            ),
        }
    }
}

thread_local! {
    /// Why the last one was turned away, for whoever asks right after it.
    static LAST: std::cell::Cell<Option<Odd>> = const { std::cell::Cell::new(None) };
}

/// What an error says about the server's certificate, if there's anything the person has to do about it. (With one that
/// nobody ever vouched for, it's most likely the network: a hotel's, say, that wants a sign-in first.)
pub fn why(e: &ureq::Error) -> Option<Odd> {
    let bad = |e: &rustls::Error| matches!(e, rustls::Error::InvalidCertificate(_));
    let is = match e {
        ureq::Error::Rustls(e) => bad(e),
        ureq::Error::Io(e) => e.get_ref().and_then(|e| e.downcast_ref()).is_some_and(bad),
        _ => false,
    };
    LAST.take().filter(|_| is)
}

/// From now on this very certificate is fine for that server.
pub fn trust(host: &str, fingerprint: &str) {
    let it = (host.to_lowercase(), fingerprint.to_string());
    lock(&TRUSTED).get_or_insert_default().insert(it);
}

/// The certificate a server showed that wasn't trusted, if that's what went wrong.
pub fn shown(host: &str) -> Option<Shown> {
    lock(&SHOWN).as_ref()?.get(&host.to_lowercase()).cloned()
}

/// The certificate that this server is only trusted with because the person said yes to it, perhaps for another account.
pub fn agreed_to(host: &str) -> Option<String> {
    lock(&USED).as_ref()?.get(&host.to_lowercase()).cloned()
}

pub fn forget_shown(host: &str) {
    if let Some(all) = lock(&SHOWN).as_mut() {
        all.remove(&host.to_lowercase());
    }
}

fn fingerprint(cert: &[u8]) -> String {
    let sum = ring::digest::digest(&ring::digest::SHA256, cert);
    let two: Vec<String> = sum.as_ref().iter().map(|b| format!("{b:02X}")).collect();
    two.join(":")
}

/// Where distributions keep the authorities the computer trusts.
const SYSTEM: [&str; 5] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

fn authorities() -> RootCertStore {
    let mut all = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    for file in SYSTEM {
        if let Ok(certs) = CertificateDer::pem_file_iter(file) {
            all.add_parsable_certificates(certs.flatten());
            break;
        }
    }
    all
}

#[derive(Debug)]
struct Judge(Arc<WebPkiServerVerifier>);

impl ServerCertVerifier for Judge {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        between: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let why = match self.0.verify_server_cert(cert, between, name, ocsp, now) {
            Ok(fine) => {
                if let Some(all) = lock(&USED).as_mut() {
                    all.remove(&name.to_str().to_lowercase());
                }
                return Ok(fine);
            }
            Err(e) => e,
        };
        let (host, print) = (name.to_str().to_lowercase(), fingerprint(cert));
        let known = |all: &HashSet<_>| all.contains(&(host.clone(), print.clone()));
        if lock(&TRUSTED).as_ref().is_some_and(known) {
            lock(&USED).get_or_insert_default().insert(host, print);
            return Ok(ServerCertVerified::assertion());
        }
        use CertificateError as C;
        let wrong = match &why {
            rustls::Error::InvalidCertificate(c) => match c {
                C::Expired
                | C::ExpiredContext { .. }
                | C::NotValidYet
                | C::NotValidYetContext { .. } => Wrong::Date,
                C::NotValidForName | C::NotValidForNameContext { .. } => Wrong::Name,
                C::UnknownIssuer => Wrong::Unknown,
                // (one that a server made itself often says that it's an authority)
                C::Other(e) if e.to_string().contains("CaUsedAsEndEntity") => Wrong::Unknown,
                _ => Wrong::Other,
            },
            _ => Wrong::Other,
        };
        let agreed = |all: &HashSet<(String, String)>| all.iter().any(|(h, _)| *h == host);
        LAST.set(match wrong {
            _ if lock(&TRUSTED).as_ref().is_some_and(agreed) => Some(Odd::Another),
            Wrong::Date => Some(Odd::Old),
            _ => None,
        });
        let it = Shown {
            fingerprint: print,
            wrong,
        };
        lock(&SHOWN).get_or_insert_default().insert(host, it);
        Err(why)
    }

    // (whoever shows a certificate must have its key too, also one that was said yes to)
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        sign: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, sign)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        sign: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, sign)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

fn config() -> Result<Arc<ClientConfig>, rustls::Error> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    if let Some(c) = CONFIG.get() {
        return Ok(c.clone());
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let judge =
        WebPkiServerVerifier::builder_with_provider(Arc::new(authorities()), provider.clone())
            .build()
            .map_err(|e| rustls::Error::General(e.to_string()))?;
    let c = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Judge(judge)))
        .with_no_client_auth();
    Ok(CONFIG.get_or_init(|| Arc::new(c)).clone())
}

/// Makes a connection secure, as ureq's own does, but for who is trusted.
#[derive(Debug, Default)]
pub struct Secure;

impl<In: Transport> Connector<In> for Secure {
    type Out = Either<In, Private>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(plain) = chained else {
            return Ok(None);
        };
        if !details.needs_tls() || plain.is_tls() {
            return Ok(Some(Either::A(plain)));
        }
        let host = details.uri.host().unwrap_or_default();
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let name = ServerName::try_from(host.to_string())
            .map_err(|_| ureq::Error::Tls("That's not a server's name"))?;
        let mut conn = ClientConnection::new(config()?, name)?;
        let mut sock = Line {
            most: details.timeout,
            line: Box::new(plain),
        };
        conn.complete_io(&mut sock)?;
        Ok(Some(Either::B(Private {
            buffers: LazyBuffers::new(
                details.config.input_buffer_size(),
                details.config.output_buffer_size(),
            ),
            stream: StreamOwned { conn, sock },
        })))
    }
}

/// The open line below a private one. (ureq has the same, but another one in each version.)
struct Line {
    most: NextTimeout,
    line: Box<dyn Transport>,
}

impl Read for Line {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        self.line
            .maybe_await_input(self.most)
            .map_err(|e| e.into_io())?;
        let from = self.line.buffers().input();
        let n = to.len().min(from.len());
        to[..n].copy_from_slice(&from[..n]);
        self.line.buffers().input_consume(n);
        Ok(n)
    }
}

impl Write for Line {
    fn write(&mut self, from: &[u8]) -> std::io::Result<usize> {
        let to = self.line.buffers().output();
        let n = from.len().min(to.len());
        to[..n].copy_from_slice(&from[..n]);
        self.line
            .transmit_output(n, self.most)
            .map_err(|e| e.into_io())?;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub struct Private {
    buffers: LazyBuffers,
    stream: StreamOwned<ClientConnection, Line>,
}

impl std::fmt::Debug for Private {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Private").finish()
    }
}

impl Transport for Private {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream.sock.most = timeout;
        self.stream.write_all(&self.buffers.output()[..amount])?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream.sock.most = timeout;
        let n = self.stream.read(self.buffers.input_append_buf())?;
        self.buffers.input_appended(n);
        Ok(n > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.sock.line.is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}
