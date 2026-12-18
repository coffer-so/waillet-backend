use crate::{Failure, Result};

use std::{
    collections::VecDeque,
    net::IpAddr,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, SemaphorePermit};

const DAY: Duration = Duration::from_secs(86_400);
const MINUTE: Duration = Duration::from_secs(60);
type Calls = VecDeque<(Instant, IpAddr, Option<String>)>;

pub(super) struct Memory {
    chat: Mutex<Calls>,
    reads: Mutex<Calls>,
    inference: Semaphore,
    rpc: Semaphore,
}

impl Memory {
    pub fn new() -> Self {
        Self {
            chat: Mutex::default(),
            reads: Mutex::default(),
            inference: Semaphore::new(2),
            rpc: Semaphore::new(8),
        }
    }

    // Only the socket peer counts. A reverse proxy must also enforce its own client limit.
    pub fn reserve(&self, ip: IpAddr, address: Option<&str>) -> Result<SemaphorePermit<'_>> {
        let chat = address.is_some();
        let (slots, requests, budget, burst, per_ip, window) = if chat {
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
                    >= 30)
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
