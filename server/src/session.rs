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
                    .filter(|(_, net, owner)| *net == ip || (chat && address == owner.as_deref()))
                    .count()
                    >= 30)
        {
            return Err(Failure::Busy);
        }
        list.push_back((now, ip, address.map(str::to_owned)));
        Ok(slot)
    }
}
