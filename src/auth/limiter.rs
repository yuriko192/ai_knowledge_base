use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use crate::error::{EngineError, Result};

const FREE_FAILURES: u32 = 5;
const MAX_DELAY: Duration = Duration::from_secs(300);
const FORGET_AFTER: Duration = Duration::from_secs(3600);

#[derive(Debug, Default)]
struct Address {
    failures: u32,
    last_failure: Option<Instant>,
    running: bool,
}

impl Address {
    fn expired(&self, now: Instant) -> bool {
        self.last_failure
            .is_none_or(|at| now.saturating_duration_since(at) >= FORGET_AFTER)
    }

    fn remaining_delay(&self, now: Instant) -> Option<Duration> {
        let doublings = self.failures.checked_sub(FREE_FAILURES)?;
        let delay = Duration::from_secs(1 << doublings.min(9)).min(MAX_DELAY);
        let waited = now.saturating_duration_since(self.last_failure?);
        delay.checked_sub(waited).filter(|left| !left.is_zero())
    }
}

type Addresses = Arc<Mutex<HashMap<IpAddr, Address>>>;

fn lock(addresses: &Addresses) -> MutexGuard<'_, HashMap<IpAddr, Address>> {
    addresses.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Slows down password guessing, separately for each client address.
#[derive(Debug, Default, Clone)]
pub struct Limiter {
    addresses: Addresses,
}

impl Limiter {
    pub fn begin(&self, ip: IpAddr) -> Result<Attempt> {
        let now = Instant::now();
        let mut addresses = lock(&self.addresses);
        addresses.retain(|_, address| address.running || !address.expired(now));
        let address = addresses.entry(ip).or_default();
        let wait = if address.running {
            Some(Duration::from_secs(1))
        } else {
            address.remaining_delay(now)
        };
        if let Some(wait) = wait {
            return Err(EngineError::TooManyAttempts {
                retry_after_secs: wait.as_millis().div_ceil(1000) as u64,
            });
        }
        address.running = true;
        Ok(Attempt {
            addresses: Arc::clone(&self.addresses),
            ip,
        })
    }
}

/// Owned, so that it can move into the blocking task that checks the password. A client that
/// disconnects would otherwise drop it before the failure is counted.
#[derive(Debug)]
#[must_use]
pub struct Attempt {
    addresses: Addresses,
    ip: IpAddr,
}

impl Attempt {
    pub fn succeeded(self) {
        if let Some(address) = lock(&self.addresses).get_mut(&self.ip) {
            address.failures = 0;
            address.last_failure = None;
        }
    }

    pub fn failed(self) {
        if let Some(address) = lock(&self.addresses).get_mut(&self.ip) {
            address.failures = address.failures.saturating_add(1);
            address.last_failure = Some(Instant::now());
        }
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if let Some(address) = lock(&self.addresses).get_mut(&self.ip) {
            address.running = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 0, 1));
    const TWO: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 0, 2));

    fn retry_after(limiter: &Limiter, ip: IpAddr) -> Option<u64> {
        match limiter.begin(ip) {
            Ok(_) => None,
            Err(EngineError::TooManyAttempts { retry_after_secs }) => Some(retry_after_secs),
            Err(err) => panic!("{err}"),
        }
    }

    #[test]
    fn the_sixth_attempt_waits_but_not_from_another_address() {
        let limiter = Limiter::default();
        for _ in 0..FREE_FAILURES {
            limiter.begin(ONE).unwrap().failed();
        }
        assert_eq!(retry_after(&limiter, ONE), Some(1));
        assert_eq!(retry_after(&limiter, TWO), None);
    }

    #[test]
    fn the_wait_doubles_up_to_five_minutes() {
        let at = Instant::now();
        let wait = |failures| {
            let address = Address {
                failures,
                last_failure: Some(at),
                running: false,
            };
            address.remaining_delay(at).map(|left| left.as_secs())
        };
        assert_eq!(
            [4, 5, 6, 7, 13, 14, u32::MAX].map(wait),
            [
                None,
                Some(1),
                Some(2),
                Some(4),
                Some(256),
                Some(300),
                Some(300)
            ]
        );
    }

    #[test]
    fn a_wait_ends_and_failures_are_forgotten_after_an_hour() {
        let at = Instant::now();
        let address = Address {
            failures: 7,
            last_failure: Some(at),
            running: false,
        };
        let after = |seconds| at + Duration::from_secs(seconds);
        assert_eq!(
            address.remaining_delay(after(3)),
            Some(Duration::from_secs(1))
        );
        assert_eq!(address.remaining_delay(after(4)), None);
        assert!(!address.expired(after(3599)));
        assert!(address.expired(after(3600)));
    }

    #[test]
    fn a_success_resets_the_failures() {
        let limiter = Limiter::default();
        for _ in 0..FREE_FAILURES - 1 {
            limiter.begin(ONE).unwrap().failed();
        }
        limiter.begin(ONE).unwrap().succeeded();
        limiter.begin(ONE).unwrap().failed();
        assert_eq!(retry_after(&limiter, ONE), None);
    }

    #[test]
    fn one_address_has_one_attempt_at_a_time() {
        let limiter = Limiter::default();
        let running = limiter.begin(ONE).unwrap();
        assert_eq!(retry_after(&limiter, ONE), Some(1));
        assert_eq!(retry_after(&limiter, TWO), None);
        drop(running);
        assert_eq!(retry_after(&limiter, ONE), None);
    }
}
