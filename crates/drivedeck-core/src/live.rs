//! A connection to an account's server that stays open, on which the server tells of something the moment it happens. It
//! begins like any other question (with the same certificate, and through the same Tailscale), and then the answer doesn't end.

use std::io::{Error, ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ureq::Timeout;
use ureq::unversioned::transport::{
    Buffers, ConnectProxyConnector, ConnectionDetails, Connector, NextTimeout, TcpConnector,
    Transport,
};

type Slot = Arc<Mutex<Option<Box<dyn Transport>>>>;

/// Gives the line back when ureq is through with it, which then would close it.
#[derive(Debug)]
struct Keep(Slot);

#[derive(Debug)]
struct Kept {
    line: Option<Box<dyn Transport>>,
    to: Slot,
}

impl<In: Transport> Connector<In> for Keep {
    type Out = Kept;

    fn connect(
        &self,
        _: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Kept>, ureq::Error> {
        Ok(chained.map(|l| Kept {
            line: Some(Box::new(l)),
            to: self.0.clone(),
        }))
    }
}

impl Kept {
    fn line(&mut self) -> &mut dyn Transport {
        self.line.as_deref_mut().expect("until it's dropped")
    }
}

impl Transport for Kept {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.line().buffers()
    }
    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.line().transmit_output(amount, timeout)
    }
    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.line().await_input(timeout)
    }
    fn is_open(&mut self) -> bool {
        self.line().is_open()
    }
    fn is_tls(&self) -> bool {
        self.line.as_deref().is_some_and(|l| l.is_tls())
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        *self.to.lock().unwrap_or_else(|e| e.into_inner()) = self.line.take();
    }
}

/// What's read and written once the server has agreed. Reading gives up with `WouldBlock` after `wait`, and can be tried again.
#[derive(Debug)]
pub struct Live {
    line: Box<dyn Transport>,
    pub wait: Duration,
    /// When it's set, nothing is read any more, also not the rest of what came half
    pub over: Arc<AtomicBool>,
}

/// What the server said to "can this one stay open?", and the line, if it can.
pub struct Answer {
    pub status: u16,
    /// For how long it wants to be left alone
    pub after: Option<Duration>,
    /// Its `Sec-WebSocket-Accept`
    pub accept: String,
    pub line: Option<Live>,
}

/// Asks `url` to go on as a WebSocket. Nobody's sign-in goes along.
pub fn open(url: &str, key: &str) -> Result<Answer, ureq::Error> {
    let slot = Slot::default();
    let config = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .max_idle_connections(0)
        .build();
    let connector =
        ().chain(crate::tailnet::Way)
            .chain(ConnectProxyConnector::default())
            .chain(TcpConnector::default())
            .chain(crate::trust::Secure)
            .chain(Keep(slot.clone()));
    let agent = ureq::Agent::with_parts(config, connector, crate::tailnet::Names::default());
    let r = agent
        .get(url)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", key)
        .call()?;
    let of = |h: &str| Some(r.headers().get(h)?.to_str().ok()?.trim().to_string());
    let mut a = Answer {
        status: r.status().as_u16(),
        after: of("retry-after")
            .and_then(|s| s.parse().ok())
            .map(Duration::from_secs),
        accept: of("sec-websocket-accept").unwrap_or_default(),
        line: None,
    };
    drop((r, agent));
    let line = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    if a.status == 101 {
        a.line = line.map(|line| Live {
            line,
            wait: Duration::from_secs(1),
            over: Default::default(),
        });
    }
    Ok(a)
}

fn within(t: Duration) -> NextTimeout {
    NextTimeout {
        after: t.into(),
        reason: Timeout::Global,
    }
}

impl Read for Live {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        if self.over.load(Ordering::Relaxed) {
            return Err(Error::from(ErrorKind::ConnectionAborted));
        }
        if self.line.buffers().input().is_empty() {
            match self.line.await_input(within(self.wait)) {
                Ok(true) => {}
                Ok(false) => return Ok(0),
                Err(ureq::Error::Timeout(_)) => return Err(Error::from(ErrorKind::WouldBlock)),
                Err(e) => return Err(e.into_io()),
            }
        }
        let from = self.line.buffers().input();
        let n = to.len().min(from.len());
        to[..n].copy_from_slice(&from[..n]);
        self.line.buffers().input_consume(n);
        Ok(n)
    }
}

impl Write for Live {
    fn write(&mut self, from: &[u8]) -> std::io::Result<usize> {
        let to = self.line.buffers().output();
        let n = from.len().min(to.len());
        to[..n].copy_from_slice(&from[..n]);
        let t = within(Duration::from_secs(20));
        self.line.transmit_output(n, t).map_err(|e| e.into_io())?;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Nobody can guess these.
pub fn dice(to: &mut [u8]) {
    use ring::rand::SecureRandom;
    let _ = ring::rand::SystemRandom::new().fill(to);
}
