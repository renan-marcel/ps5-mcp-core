//! Constant-time 6-digit PIN verification with 5-attempt / 30-second lockout.

use crate::{PIN_LEN, PIN_LOCKOUT_MS, PIN_MAX_TRIES};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthOutcome {
    Accepted,
    Rejected { remaining_tries: u32 },
    Locked { remaining_ms: u64 },
}

pub fn is_valid_pin_bytes(pin: &[u8]) -> bool {
    pin.len() == PIN_LEN && pin.iter().all(|b| b.is_ascii_digit())
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    let mut i = 0usize;
    while i < a.len() {
        diff |= a[i] ^ b[i];
        i += 1;
    }
    diff == 0
}

#[derive(Debug, Clone, Copy)]
pub struct AuthGuard {
    pin: [u8; PIN_LEN],
    failed_tries: u32,
    locked_until_ms: u64,
}

impl AuthGuard {
    pub const fn new(pin: [u8; PIN_LEN]) -> Self {
        Self {
            pin,
            failed_tries: 0,
            locked_until_ms: 0,
        }
    }

    pub fn pin(&self) -> &[u8; PIN_LEN] {
        &self.pin
    }

    pub fn failed_tries(&self) -> u32 {
        self.failed_tries
    }

    pub fn verify(&mut self, candidate: &[u8], now_ms: u64) -> AuthOutcome {
        if self.locked_until_ms > now_ms {
            return AuthOutcome::Locked {
                remaining_ms: self.locked_until_ms - now_ms,
            };
        }
        if self.locked_until_ms != 0 && now_ms >= self.locked_until_ms {
            self.locked_until_ms = 0;
            self.failed_tries = 0;
        }

        if candidate.len() == PIN_LEN && constant_time_eq(&self.pin, candidate) {
            self.failed_tries = 0;
            self.locked_until_ms = 0;
            return AuthOutcome::Accepted;
        }

        self.failed_tries = self.failed_tries.saturating_add(1);
        if self.failed_tries >= PIN_MAX_TRIES {
            self.locked_until_ms = now_ms.saturating_add(PIN_LOCKOUT_MS);
            return AuthOutcome::Locked {
                remaining_ms: PIN_LOCKOUT_MS,
            };
        }

        AuthOutcome::Rejected {
            remaining_tries: PIN_MAX_TRIES - self.failed_tries,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_pin_and_enforces_lockout() {
        assert!(is_valid_pin_bytes(b"561950"));
        assert!(!is_valid_pin_bytes(b"12345"));
        assert!(!is_valid_pin_bytes(b"12a456"));

        let mut g = AuthGuard::new(*b"561950");
        for i in 1..=4 {
            assert_eq!(
                g.verify(b"000000", 1_000),
                AuthOutcome::Rejected {
                    remaining_tries: PIN_MAX_TRIES - i
                }
            );
        }
        assert_eq!(
            g.verify(b"000000", 1_000),
            AuthOutcome::Locked {
                remaining_ms: PIN_LOCKOUT_MS
            }
        );
        assert_eq!(
            g.verify(b"561950", 10_000),
            AuthOutcome::Locked {
                remaining_ms: 21_000
            }
        );
        assert_eq!(g.verify(b"561950", 31_000), AuthOutcome::Accepted);
        assert_eq!(g.failed_tries(), 0);
    }
}
