//! When the extension may sign in to Eufy.
//!
//! Each sign-in can sign out another program on the account, can send the person a verification
//! code, and, when repeated, makes Eufy ask for a CAPTCHA. So the stored session is used for as
//! long as it lasts, automatic attempts are rare, and none is made when only a person can finish
//! it. The record is kept between runs.

use std::time::Duration;

use irori_cloud::{Budget, Period};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::settings::Account;

/// Sign-ins a day (UTC), those a person asks for included.
pub const SIGN_INS_A_DAY: u64 = 6;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ledger {
    /// Which account this is about.
    account: String,
    sign_ins: Budget,
    /// Unix seconds.
    tried_at: Option<u64>,
    /// Eufy asked for something only a person can give: a verification code or a CAPTCHA.
    pub needs_person: bool,
}

/// Why no sign-in is made now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotNow {
    NeedsPerson,
    /// Too soon after the last one.
    Wait(Duration),
    /// The day's are used up.
    Spent(Duration),
}

impl Ledger {
    /// The stored record when it's about this account, or a new one.
    pub fn restored(stored: Option<serde_json::Value>, account: &Account, now: u64) -> Self {
        let name = fingerprint(account);
        let stored = stored
            .and_then(|value| serde_json::from_value::<Ledger>(value).ok())
            .filter(|ledger| ledger.account == name);
        Self {
            sign_ins: Budget::restored(
                stored.as_ref().map(|ledger| ledger.sign_ins.clone()),
                Period::Day,
                SIGN_INS_A_DAY,
                now,
            ),
            tried_at: stored.as_ref().and_then(|ledger| ledger.tried_at),
            needs_person: stored.is_some_and(|ledger| ledger.needs_person),
            account: name,
        }
    }

    /// Whether a sign-in may be made now. A person who asks doesn't wait for the gap between two
    /// automatic ones.
    pub fn may_sign_in(&mut self, asked: bool, gap: Duration, now: u64) -> Result<(), NotNow> {
        self.sign_ins.roll(now);
        if self.sign_ins.remaining() == 0 {
            let wait = self.sign_ins.resets_at().saturating_sub(now) + 60;
            return Err(NotNow::Spent(Duration::from_secs(wait)));
        }
        if asked {
            return Ok(());
        }
        if self.needs_person {
            return Err(NotNow::NeedsPerson);
        }
        let since = self.tried_at.map_or(u64::MAX, |at| now.saturating_sub(at));
        if since < gap.as_secs() {
            return Err(NotNow::Wait(Duration::from_secs(gap.as_secs() - since)));
        }
        Ok(())
    }

    /// Counts one, before it's made: a crash right after can't forget it.
    pub fn tried(&mut self, now: u64) {
        self.sign_ins.spend(1, now);
        self.tried_at = Some(now);
    }

    /// Whether the last one was less than `span` ago.
    pub fn tried_within(&self, span: Duration, now: u64) -> bool {
        self.tried_at
            .is_some_and(|at| now.saturating_sub(at) < span.as_secs())
    }

    /// The last one certainly reached nobody, so it doesn't count for the day.
    pub fn reached_nobody(&mut self, now: u64) {
        self.sign_ins.refund(1, now);
    }
}

/// A name for the account that isn't its email address: for the record, and for the directory
/// that holds its session.
pub fn fingerprint(account: &Account) -> String {
    let digest = Sha256::digest(format!("{}|{}", account.email, account.country).as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use irori_cloud::Secret;

    const NOON: u64 = 1_798_200_000;
    const GAP: Duration = Duration::from_secs(900);

    fn account(email: &str) -> Account {
        Account {
            email: email.into(),
            password: Secret::from("x".to_owned()),
            country: "JP".into(),
        }
    }

    #[test]
    fn automatic_sign_ins_keep_their_distance_across_restarts_and_a_person_may_ask() {
        let mut ledger = Ledger::restored(None, &account("a@example.com"), NOON);
        assert_eq!(ledger.may_sign_in(false, GAP, NOON), Ok(()));
        ledger.tried(NOON);
        let stored = serde_json::to_value(&ledger).expect("json");
        let mut again = Ledger::restored(Some(stored), &account("a@example.com"), NOON + 60);
        assert_eq!(
            again.may_sign_in(false, GAP, NOON + 60),
            Err(NotNow::Wait(Duration::from_secs(840)))
        );
        assert_eq!(again.may_sign_in(true, GAP, NOON + 60), Ok(()));
        for _ in 1..SIGN_INS_A_DAY {
            again.tried(NOON + 60);
        }
        assert!(matches!(
            again.may_sign_in(true, GAP, NOON + 60),
            Err(NotNow::Spent(_))
        ));
    }

    #[test]
    fn a_code_nobody_entered_is_not_asked_for_again() {
        let mut ledger = Ledger::restored(None, &account("a@example.com"), NOON);
        ledger.needs_person = true;
        let stored = serde_json::to_value(&ledger).expect("json");
        let mut same = Ledger::restored(Some(stored.clone()), &account("a@example.com"), NOON);
        assert_eq!(same.may_sign_in(false, GAP, NOON), Err(NotNow::NeedsPerson));
        let mut other = Ledger::restored(Some(stored), &account("b@example.com"), NOON);
        assert_eq!(other.may_sign_in(false, GAP, NOON), Ok(()));
    }
}
