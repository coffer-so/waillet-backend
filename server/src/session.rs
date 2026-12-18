use crate::{App, Failure, Result};
use axum::{
    extract::{ConnectInfo, FromRequestParts},
    http::{request::Parts, HeaderMap},
};

use std::{
    collections::VecDeque,
    net::{IpAddr, SocketAddr},
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, SemaphorePermit};

const DAY: Duration = Duration::from_secs(86_400);
const MINUTE: Duration = Duration::from_secs(60);
type Calls = VecDeque<(Instant, IpAddr, Option<String>)>;

fn single_ip(raw: &str) -> Result<IpAddr> {
    let ip = raw
        .parse::<IpAddr>()
        .map_err(|_| Failure::Invalid)?
        .to_canonical();
    if ip.is_unspecified() || ip.is_multicast() || ip == std::net::Ipv4Addr::BROADCAST {
        return Err(Failure::Invalid);
    }
    Ok(ip)
}

pub(super) fn trusted_proxy() -> Result<Option<IpAddr>> {
    std::env::var_os("WAILLET_TRUSTED_PROXY_IP")
        .map(|value| single_ip(value.to_str().ok_or(Failure::Invalid)?))
        .transpose()
}

// Only the exact socket peer may supply X-Real-IP. The proxy must replace
// the incoming header after authenticating the edge that provided it.
fn visitor_ip(peer: IpAddr, trusted: Option<IpAddr>, headers: &HeaderMap) -> Result<IpAddr> {
    let peer = peer.to_canonical();
    if trusted != Some(peer) {
        return Ok(peer);
    }
    let mut values = headers.get_all("x-real-ip").iter();
    let value = values.next().ok_or(Failure::Invalid)?;
    if values.next().is_some() {
        return Err(Failure::Invalid);
    }
    single_ip(value.to_str().map_err(|_| Failure::Invalid)?)
}

pub(super) struct Visitor(pub IpAddr);

impl FromRequestParts<App> for Visitor {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, state: &App) -> Result<Self> {
        let ConnectInfo(peer) = ConnectInfo::<SocketAddr>::from_request_parts(parts, state)
            .await
            .map_err(|_| Failure::Unavailable)?;
        visitor_ip(peer.ip(), state.trusted_proxy, &parts.headers).map(Self)
    }
}

pub(super) struct Memory {
    demo: bool,
    chat: Mutex<Calls>,
    reads: Mutex<Calls>,
    opened: Mutex<VecDeque<(Instant, String, bool)>>,
    inference: Semaphore,
    pub(crate) faq: Semaphore,
    rpc: Semaphore,
}

impl Memory {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::with_demo(false)
    }
    pub fn with_demo(demo: bool) -> Self {
        Self {
            demo,
            chat: Mutex::default(),
            reads: Mutex::default(),
            opened: Mutex::default(),
            inference: Semaphore::new(2),
            faq: Semaphore::new(4),
            rpc: Semaphore::new(8),
        }
    }

    // Bound the queue by admitting through reserve(ip,None) first.
    pub fn admit_open(&self, address: &str, evm: bool) -> Result<()> {
        let mut recent = self.opened.lock().unwrap();
        let now = Instant::now();
        recent.retain(|(at, _, _)| now.duration_since(*at) < Duration::from_secs(10));
        if recent
            .iter()
            .any(|(_, key, chain)| key == address && *chain == evm)
        {
            return Err(Failure::Cooldown);
        }
        recent.push_back((now, address.to_owned(), evm));
        Ok(())
    }

    pub fn reserve(&self, ip: IpAddr, address: Option<&str>) -> Result<SemaphorePermit<'_>> {
        let chat = address.is_some();
        let (slots, requests, budget, burst, per_ip, window) = if chat && self.demo {
            (&self.inference, &self.chat, 1000, 20, 18, DAY)
        } else if chat {
            (&self.inference, &self.chat, 1000, 20, 5, DAY)
        } else {
            (&self.rpc, &self.reads, 120, 120, 30, MINUTE)
        };
        let slot = slots.try_acquire().map_err(|_| Failure::Busy)?;
        let mut list = requests.lock().unwrap();
        let now = Instant::now();
        let ip = match ip.to_canonical() {
            IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & (u128::MAX << 64)).into()),
            v4 => v4,
        };
        list.retain(|(at, _, _)| now.duration_since(*at) < window);
        let minute = list
            .iter()
            .rev()
            .take_while(|(at, _, _)| now.duration_since(*at) < MINUTE);
        if list.len() >= budget
            || minute.clone().count() >= burst
            || minute
                .filter(|(_, net, owner)| *net == ip || (chat && address == owner.as_deref()))
                .count()
                >= per_ip
            || (chat
                && list
                    .iter()
                    .filter(|(_, net, owner)| *net == ip || address == owner.as_deref())
                    .count()
                    >= if self.demo { 300 } else { 30 })
        {
            return Err(Failure::Busy);
        }
        list.push_back((now, ip, address.map(str::to_owned)));
        Ok(slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(n: u8) -> IpAddr {
        [192, 0, 2, n].into()
    }

    #[test]
    fn proxy_accepts_only_one_literal_ip_from_the_configured_peer() {
        let proxy = peer(1);
        let mut headers = HeaderMap::new();
        for field in ["forwarded", "x-forwarded-for", "cf-connecting-ip"] {
            headers.insert(field, "203.0.113.8".parse().unwrap());
        }
        let from_proxy = |h: &HeaderMap| visitor_ip(proxy, Some(proxy), h);
        assert!(from_proxy(&headers).is_err());
        for malformed in [
            "",
            " 192.0.2.3",
            "192.0.2.3 ",
            "192.0.2.3, 192.0.2.4",
            "visitor.invalid",
            "192.0.2.3:1234",
            "[2001:db8::1]",
            "192.0.2.0/24",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "ff02::1",
            "::ffff:0.0.0.0",
        ] {
            headers.insert("x-real-ip", malformed.parse().unwrap());
            assert!(matches!(from_proxy(&headers), Err(Failure::Invalid)));
        }
        headers.insert(
            "x-real-ip",
            axum::http::HeaderValue::from_bytes(&[0xff]).unwrap(),
        );
        assert!(from_proxy(&headers).is_err());
        headers.insert("x-real-ip", "::ffff:192.0.2.3".parse().unwrap());
        assert_eq!(from_proxy(&headers).unwrap(), peer(3));
        assert_eq!(
            visitor_ip("::ffff:192.0.2.1".parse().unwrap(), Some(proxy), &headers).unwrap(),
            peer(3)
        );
        headers.append("X-Real-IP", "192.0.2.3".parse().unwrap());
        assert!(from_proxy(&headers).is_err());
        assert_eq!(visitor_ip(proxy, None, &headers).unwrap(), proxy);
        assert_eq!(visitor_ip(peer(2), Some(proxy), &headers).unwrap(), peer(2));
    }

    #[test]
    fn proxy_chat_quotas_follow_network_and_wallet_independently() {
        let memory = Memory::new();
        let proxy = peer(1);
        let allowed = |ip: &str, owner: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("x-real-ip", ip.parse().unwrap());
            let visitor = visitor_ip(proxy, Some(proxy), &headers).unwrap();
            memory.reserve(visitor, Some(owner)).is_ok()
        };
        for _ in 0..5 {
            assert!(allowed("2001:db8::1", "first"));
        }
        assert!(!allowed("2001:db8::2", "second"));
        assert!(!allowed("2001:db8:1::1", "first"));
        assert!(allowed("2001:db8:1::1", "second"));
    }

    #[test]
    fn unrelated_wallets_share_burst_capacity_but_not_read_slots() {
        let limits = Memory::new();
        for n in 1..=20 {
            drop(
                limits
                    .reserve(peer(n), Some(&format!("wallet-{n}")))
                    .unwrap(),
            );
        }
        assert!(matches!(
            limits.reserve(peer(21), Some("next")),
            Err(Failure::Busy)
        ));
        let reads: Vec<_> = (1..=8)
            .map(|n| limits.reserve(peer(n), None).unwrap())
            .collect();
        assert!(matches!(limits.reserve(peer(9), None), Err(Failure::Busy)));
        drop(reads);
        drop(limits.reserve(peer(9), None).unwrap());
    }

    #[test]
    fn daily_caps_survive_minute_rollover_then_expire() {
        let limits = Memory::new();
        let now = Instant::now();
        // Thirty valid calls distributed over six previous minute windows.
        for minute in (1..=6).rev() {
            for _ in 0..5 {
                limits.chat.lock().unwrap().push_back((
                    now - MINUTE * minute,
                    peer(1),
                    Some("owner".into()),
                ));
            }
        }
        assert!(matches!(
            limits.reserve(peer(2), Some("owner")),
            Err(Failure::Busy)
        ));
        assert!(matches!(
            limits.reserve(peer(1), Some("other")),
            Err(Failure::Busy)
        ));
        drop(limits.reserve(peer(2), Some("other")).unwrap());
        {
            let mut list = limits.chat.lock().unwrap();
            list.clear();
            for n in (1..=1000).rev() {
                list.push_back((now - MINUTE * n, peer((n % 200) as u8), Some(n.to_string())));
            }
        }
        assert!(matches!(
            limits.reserve(peer(210), Some("new")),
            Err(Failure::Busy)
        ));
        limits.chat.lock().unwrap().front_mut().unwrap().0 = now - DAY;
        drop(limits.reserve(peer(210), Some("new")).unwrap());
        assert_eq!(limits.chat.lock().unwrap().len(), 1000);
        // Read fixtures use a shorter window and collapse mapped IPv4 addresses.
        for _ in 0..30 {
            drop(limits.reserve(peer(1), None).unwrap());
        }
        let mapped = "::ffff:192.0.2.1".parse().unwrap();
        assert!(matches!(limits.reserve(mapped, None), Err(Failure::Busy)));
        for row in limits.reads.lock().unwrap().iter_mut() {
            row.0 = now - MINUTE;
        }
        drop(limits.reserve(mapped, None).unwrap());
        assert_eq!(limits.reads.lock().unwrap().len(), 1);
    }
}
