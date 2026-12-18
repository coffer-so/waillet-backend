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
type Calls = VecDeque<(Instant, IpAddr, Option<String>, bool)>;

// Two demo users on one network can each send one turn every two seconds.
// The persistent signer gate remains authoritative across processes.
const DEMO_PER_MINUTE: usize = 80;
const DEMO_PER_DAY: usize = 4_000;
const DEMO_MATCH_MINUTE: usize = 60;
const DEMO_MATCH_DAY: usize = 1_200;
const DEMO_SLOTS: usize = 4;
const DEMO_GUEST_SLOTS: usize = 2;

fn network(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & (u128::MAX << 64)).into()),
        v4 => v4,
    }
}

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

#[derive(Default)]
struct AuthWindow(Mutex<VecDeque<(Instant, IpAddr)>>);

impl AuthWindow {
    fn admit(&self, ip: IpAddr, total: usize, per_network: usize) -> Result<()> {
        let ip = network(ip);
        let mut recent = self.0.lock().unwrap();
        let now = Instant::now();
        recent.retain(|(at, _)| now.duration_since(*at) < MINUTE);
        if recent.len() >= total
            || recent.iter().filter(|(_, key)| *key == ip).count() >= per_network
        {
            return Err(Failure::Busy);
        }
        recent.push_back((now, ip));
        Ok(())
    }
}

pub(super) struct Memory {
    demo: bool,
    chat: Mutex<Calls>,
    reads: Mutex<Calls>,
    opened: Mutex<VecDeque<(Instant, String, bool)>>,
    inference: Semaphore,
    guest: Semaphore,
    registrations: AuthWindow,
    login_checks: AuthWindow,
    rejected_auth: AuthWindow,
    challenge_slots: Semaphore,
    login_slots: Semaphore,
    pub(crate) faq: Semaphore,
    rpc: Semaphore,
}

impl Memory {
    pub fn with_demo(demo: bool) -> Self {
        Self {
            demo,
            chat: Mutex::default(),
            reads: Mutex::default(),
            opened: Mutex::default(),
            inference: Semaphore::new(if demo { DEMO_SLOTS } else { 2 }),
            guest: Semaphore::new(if demo { DEMO_GUEST_SLOTS } else { 1 }),
            registrations: AuthWindow::default(),
            login_checks: AuthWindow::default(),
            rejected_auth: AuthWindow::default(),
            challenge_slots: Semaphore::new(2),
            login_slots: Semaphore::new(2),
            faq: Semaphore::new(4),
            rpc: Semaphore::new(8),
        }
    }

    // Keep malformed requests and rejected credentials out of the signed read pool.
    pub fn check_auth<T, E: axum::response::IntoResponse>(
        &self,
        ip: IpAddr,
        checked: std::result::Result<T, E>,
    ) -> axum::response::Result<T> {
        match checked {
            Ok(value) => Ok(value),
            Err(error) => {
                self.rejected_auth.admit(ip, 120, 30)?;
                Err(error.into())
            }
        }
    }

    // A surge of new challenges cannot occupy the slots needed to redeem existing nonces.
    pub fn challenge(&self, ip: IpAddr) -> Result<SemaphorePermit<'_>> {
        let permit = self
            .challenge_slots
            .try_acquire()
            .map_err(|_| Failure::Busy)?;
        self.registrations.admit(ip, 60, 12)?;
        Ok(permit)
    }

    pub fn login(&self, ip: IpAddr) -> Result<SemaphorePermit<'_>> {
        let permit = self.login_slots.try_acquire().map_err(|_| Failure::Busy)?;
        self.login_checks.admit(ip, 60, 12)?;
        Ok(permit)
    }

    // Reserve half the slots and a quarter of both windows for enrolled signers.
    pub fn reserve_wallet(
        &self,
        ip: IpAddr,
        address: &str,
        enrolled: bool,
    ) -> Result<(SemaphorePermit<'_>, Option<SemaphorePermit<'_>>)> {
        if enrolled {
            return Ok((self.reserve(ip, Some(address))?, None));
        }
        let permit = self.guest.try_acquire().map_err(|_| Failure::Busy)?;
        let global = self.reserve_as(ip, Some(address), true)?;
        Ok((global, Some(permit)))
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
        self.reserve_as(ip, address, false)
    }

    fn reserve_as(
        &self,
        ip: IpAddr,
        address: Option<&str>,
        guest: bool,
    ) -> Result<SemaphorePermit<'_>> {
        let chat = address.is_some();
        let (slots, requests, budget, burst, per_ip, window) = if chat && self.demo {
            (
                &self.inference,
                &self.chat,
                DEMO_PER_DAY,
                DEMO_PER_MINUTE,
                DEMO_MATCH_MINUTE,
                DAY,
            )
        } else if chat {
            (&self.inference, &self.chat, 1000, 20, 5, DAY)
        } else {
            (&self.rpc, &self.reads, 120, 120, 30, MINUTE)
        };
        let slot = slots.try_acquire().map_err(|_| Failure::Busy)?;
        let mut list = requests.lock().unwrap();
        let now = Instant::now();
        let ip = network(ip);
        list.retain(|(at, _, _, _)| now.duration_since(*at) < window);
        let minute = list
            .iter()
            .rev()
            .take_while(|(at, _, _, _)| now.duration_since(*at) < MINUTE);
        // Preserve the aggregate ceiling across tiers. Unregistered callers
        // sharing a NAT cannot spend the registered network's allowance.
        let matching = |(_, net, owner, open): &&(Instant, IpAddr, Option<String>, bool)| {
            (*net == ip && *open == guest) || (chat && address == owner.as_deref())
        };
        if (guest
            && (list.iter().filter(|row| row.3).count() >= budget * 3 / 4
                || minute.clone().filter(|row| row.3).count() >= burst * 3 / 4))
            || list.len() >= budget
            || minute.clone().count() >= burst
            || minute.filter(matching).count() >= per_ip
            || (chat
                && list.iter().filter(matching).count()
                    >= if self.demo { DEMO_MATCH_DAY } else { 30 })
        {
            return Err(Failure::Busy);
        }
        list.push_back((now, ip, address.map(str::to_owned), guest));
        Ok(slot)
    }

    #[cfg(test)]
    pub fn new() -> Self {
        Self::with_demo(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(n: u8) -> IpAddr {
        [192, 0, 2, n].into()
    }

    #[test]
    fn open_clients_cannot_spend_the_reserved_slots() {
        let m = Memory::new();
        let _first = m.reserve_wallet(peer(1), "first", false).unwrap();
        assert!(m.reserve_wallet(peer(2), "second", false).is_err());
        assert!(m.reserve_wallet(peer(3), "registered", true).is_ok());
        drop(_first);
        for i in 2..=15 {
            drop(
                m.reserve_wallet(peer(i), &format!("guest-{i}"), false)
                    .unwrap(),
            );
        }
        assert!(m.reserve_wallet(peer(16), "extra", false).is_err());
        assert!(m.reserve_wallet(peer(17), "registered", true).is_ok());
        let before = Instant::now() - 2 * MINUTE;
        *m.chat.lock().unwrap() =
            VecDeque::from(vec![(before, peer(2), Some("open".into()), true); 750]);
        assert!(m.reserve_wallet(peer(18), "another", false).is_err());
        assert!(m.reserve_wallet(peer(19), "registered", true).is_ok());
    }

    #[test]
    fn demo_leaves_two_slots_and_a_quarter_of_both_windows_for_enrolled_wallets() {
        let m = Memory::with_demo(true);
        let first = m.reserve_wallet(peer(1), "one", false).unwrap();
        let second = m.reserve_wallet(peer(1), "two", false).unwrap();
        assert!(m.reserve_wallet(peer(2), "three", false).is_err());
        let third = m.reserve_wallet(peer(1), "three", true).unwrap();
        let fourth = m.reserve_wallet(peer(1), "four", true).unwrap();
        assert!(m.reserve_wallet(peer(1), "five", true).is_err());
        drop((first, second, third, fourth));
        for i in 2..60 {
            drop(
                m.reserve_wallet(peer(1), &format!("guest-{i}"), false)
                    .unwrap(),
            );
        }
        assert!(m.reserve_wallet(peer(2), "another", false).is_err());
        for i in 2..20 {
            drop(
                m.reserve_wallet(peer(1), &format!("registered-{i}"), true)
                    .unwrap(),
            );
        }
        assert!(m.reserve_wallet(peer(2), "overflow", true).is_err());
        let before = Instant::now() - 2 * MINUTE;
        *m.chat.lock().unwrap() =
            VecDeque::from(vec![(before, peer(2), Some("guest".into()), true); 3000]);
        assert!(m.reserve_wallet(peer(1), "one", false).is_err());
        assert!(m.reserve_wallet(peer(1), "one", true).is_ok());
        m.chat
            .lock()
            .unwrap()
            .resize(4000, (before, peer(2), Some("member".into()), false));
        assert!(m.reserve_wallet(peer(3), "other", true).is_err());
    }

    #[test]
    fn demo_network_and_wallet_caps_do_not_affect_open_or_faq() {
        let m = Memory::with_demo(true);
        for i in 0..60 {
            drop(
                m.reserve_wallet(peer(1), &format!("member-{i}"), true)
                    .unwrap(),
            );
        }
        assert!(m.reserve_wallet(peer(1), "extra", true).is_err());
        assert!(m.reserve_wallet(peer(2), "extra", true).is_ok());
        let before = Instant::now() - 2 * MINUTE;
        *m.chat.lock().unwrap() =
            VecDeque::from(vec![(before, peer(1), Some("member".into()), false); 1200]);
        assert!(m.reserve_wallet(peer(2), "member", true).is_err());
        assert!(m.reserve_wallet(peer(1), "other", true).is_err());
        assert!(m.reserve_wallet(peer(2), "other", true).is_ok());
        assert!(m.reserve(peer(1), None).is_ok());
        m.admit_open("member", false).unwrap();
        assert!(matches!(
            m.admit_open("member", false),
            Err(Failure::Cooldown)
        ));
        assert_eq!(m.faq.available_permits(), 4);
    }

    #[test]
    fn separate_challenge_capacity_preserves_existing_wallet_reads() {
        let m = Memory::new();
        for n in 1..=12 {
            drop(
                m.challenge(format!("2001:db8::{n}").parse().unwrap())
                    .unwrap(),
            );
        }
        assert!(m.challenge("2001:db8::ab".parse().unwrap()).is_err());
        for i in 1..=48 {
            drop(m.challenge(peer(i)).unwrap());
        }
        assert!(m.challenge(peer(70)).is_err());
        assert!(m.reserve(peer(70), None).is_ok());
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
    fn registered_network_pool_survives_shared_nat_exhaustion() {
        let m = Memory::new();
        for n in 1..=5 {
            drop(
                m.reserve_wallet(peer(1), &format!("guest-{n}"), false)
                    .unwrap(),
            );
        }
        assert!(m.reserve_wallet(peer(1), "another-guest", false).is_err());
        assert!(m.reserve_wallet(peer(1), "enrolled", true).is_ok());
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
                    false,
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
                list.push_back((
                    now - MINUTE * n,
                    peer((n % 200) as u8),
                    Some(n.to_string()),
                    false,
                ));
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
