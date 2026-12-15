//! Strict limits on failed logins. Only distinct wrong secrets are counted, so
//! a browser retrying one stale credential cannot lock out others behind the
//! same address, while guessing is locked out until the window expires.
//! Successful logins do not reset the count.
use crate::store::{Player, Store, StoreError};
use axum::{
    extract::{ConnectInfo, FromRequestParts},
    http::{request::Parts, HeaderMap, HeaderName},
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(15 * 60);
/// Bounds memory; clients beyond this are still checked against `global`.
const MAX_CLIENTS: usize = 65_536;

pub struct Throttle {
    per_client: u32,
    /// Failures from all clients together, against distributed guessing.
    global: Option<u32>,
    state: Mutex<State>,
}

struct State {
    /// Window start and fingerprints of the distinct secrets that failed.
    clients: BTreeMap<IpAddr, (Instant, Vec<u64>)>,
    /// Start of the global window and its failures; `None` before any failure.
    global: Option<(Instant, u32)>,
}

/// Admin token: 5 failures per client and 30 overall per 15 minutes.
pub static ADMIN: Throttle = Throttle::new(5, Some(30));
/// Player credentials: 10 failures per client per 15 minutes. No global cap,
/// so one attacker cannot lock every player out.
pub static PLAYER: Throttle = Throttle::new(10, None);

impl Throttle {
    const fn new(per_client: u32, global: Option<u32>) -> Self {
        Self {
            per_client,
            global,
            state: Mutex::new(State {
                clients: BTreeMap::new(),
                global: None,
            }),
        }
    }

    /// `Err(seconds)` while `client` (or everyone, past the global cap) is locked out.
    pub fn check(&self, client: IpAddr) -> Result<(), u64> {
        let s = self.lock();
        let now = Instant::now();
        let retry = |start: Instant| (WINDOW.saturating_sub(now - start)).as_secs().max(1);
        if let Some(max) = self.global {
            if let Some((start, n)) = s.global {
                if n >= max && now - start < WINDOW {
                    return Err(retry(start));
                }
            }
        }
        match s.clients.get(&client) {
            Some((start, seen))
                if seen.len() >= self.per_client as usize && now - *start < WINDOW =>
            {
                Err(retry(*start))
            }
            _ => Ok(()),
        }
    }

    /// Records a wrong `secret` from `client`; repeats of the same one are free.
    pub fn fail(&self, client: IpAddr, secret: &str) {
        let digest = Sha256::digest(secret.as_bytes());
        let fingerprint = u64::from_be_bytes(digest[..8].try_into().unwrap_or_default());
        let mut s = self.lock();
        let now = Instant::now();
        if s.clients.len() >= MAX_CLIENTS && !s.clients.contains_key(&client) {
            s.clients.retain(|_, (start, _)| now - *start < WINDOW);
        }
        if s.clients.len() < MAX_CLIENTS || s.clients.contains_key(&client) {
            let entry = s.clients.entry(client).or_insert((now, Vec::new()));
            if now - entry.0 >= WINDOW {
                *entry = (now, Vec::new());
            }
            if entry.1.contains(&fingerprint) {
                return;
            }
            if entry.1.len() < self.per_client as usize {
                entry.1.push(fingerprint);
            }
        }
        s.global = Some(match s.global {
            Some((start, n)) if now - start < WINDOW => (start, n + 1),
            _ => (now, 1),
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

static CLIENT_IP_HEADER: OnceLock<Option<HeaderName>> = OnceLock::new();
static MISSING_HEADER_WARNED: AtomicBool = AtomicBool::new(false);

/// `NFSU1_CLIENT_IP_HEADER` names the header a trusted reverse proxy sets
/// (`x-forwarded-for` uses only its last entry, which the proxy appended;
/// earlier entries are client-controlled). Set it
/// only when clients cannot reach the server except through that proxy.
pub fn configure_client_ip_header(name: Option<&str>) -> Result<(), String> {
    let header = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => Some(
            HeaderName::try_from(n.to_ascii_lowercase())
                .map_err(|_| "NFSU1_CLIENT_IP_HEADER is not a valid header name".to_string())?,
        ),
        None => None,
    };
    CLIENT_IP_HEADER
        .set(header)
        .map_err(|_| "client IP header configured twice".to_string())
}

/// The address failures are counted against. IPv6 clients are grouped by
/// /64, since one host usually controls a whole prefix.
pub fn client_ip(peer: SocketAddr, headers: &HeaderMap) -> IpAddr {
    let forwarded = CLIENT_IP_HEADER
        .get()
        .and_then(Option::as_ref)
        .and_then(|name| {
            let found = headers
                .get_all(name)
                .iter()
                .next_back()
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit(',').next())
                .and_then(|v| v.trim().parse::<IpAddr>().ok());
            if found.is_none() && !MISSING_HEADER_WARNED.swap(true, Ordering::Relaxed) {
                eprintln!("warning: request without a valid {name} header; using the peer address");
            }
            found
        });
    match forwarded.unwrap_or(peer.ip()).to_canonical() {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
        v4 => v4,
    }
}

/// Extractor for the client address used by the limits.
pub struct Client(pub IpAddr);

impl<S: Send + Sync> FromRequestParts<S> for Client {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map_or(SocketAddr::from(([0, 0, 0, 0], 0)), |c| c.0);
        Ok(Self(client_ip(peer, &parts.headers)))
    }
}

pub enum LoginError {
    /// Locked out; seconds until the window ends.
    Throttled(u64),
    /// No account has this credential (for example after a database reset).
    InvalidCredential,
    /// The account is banned.
    Restricted,
    /// The database failed; details are logged.
    Unavailable,
}

impl LoginError {
    pub fn message(&self) -> String {
        match self {
            Self::Throttled(secs) => format!(
                "Too many failed sign-in attempts; try again in {} min",
                secs.div_ceil(60)
            ),
            Self::InvalidCredential => "This server does not recognize your online account".into(),
            Self::Restricted => "Your online account is restricted".into(),
            Self::Unavailable => "The online service is unavailable; try again later".into(),
        }
    }

    /// Stable code clients use to choose a recovery action.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Throttled(_) => "throttled",
            Self::InvalidCredential => "invalid_credential",
            Self::Restricted => "restricted",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Authenticates a player credential, counting unknown credentials against
/// `client`. Restricted (banned) accounts are rejected without counting.
pub fn login_player(store: &Store, client: IpAddr, token: &str) -> Result<Player, LoginError> {
    PLAYER.check(client).map_err(LoginError::Throttled)?;
    store.authenticate(token).map_err(|error| match error {
        StoreError::Invalid(reason) if reason == "account restricted" => LoginError::Restricted,
        StoreError::Invalid(_) => {
            PLAYER.fail(client, token);
            LoginError::InvalidCredential
        }
        StoreError::Internal(detail) => {
            eprintln!("[online] sign-in: {detail}");
            LoginError::Unavailable
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locks_out_after_failures_per_client_and_globally() {
        let t = Throttle::new(2, Some(3));
        let (a, b) = ("192.0.2.1".parse().unwrap(), "192.0.2.2".parse().unwrap());
        t.fail(a, "x");
        t.fail(a, "x");
        assert!(t.check(a).is_ok(), "a repeated secret counts once");
        t.fail(a, "y");
        assert!(t.check(a).is_err());
        assert!(t.check(b).is_ok());
        t.fail(b, "z");
        assert!(t.check(b).is_err(), "global cap reached");
    }
}
