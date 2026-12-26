//! A device authorization (RFC 8628): started by a client, decided by a person, and polled by
//! the client until it is decided or expires.

use crate::domain::provider::client::ClientId;
use crate::domain::provider::id::Subject;
use crate::domain::provider::scope::Scope;
use crate::domain::provider::secret::SecretHash;
use crate::domain::provider::user_code::UserCode;

/// What a person decides for a device authorization.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Decision {
    /// The person signed in as the subject approves it: the client's tokens name that subject.
    Approve(Subject),
    /// The person refuses it.
    Deny,
}

/// What a person is shown of a pending device authorization before they decide it: which client
/// asks, for what, under the code they typed (RFC 8628, section 5.4).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DeviceRequest {
    /// The code the person typed.
    pub user_code: UserCode,
    /// The client that started it.
    pub client_id: ClientId,
    /// The scope the client asked for.
    pub scope: Scope,
}

/// Where a device authorization stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeviceState {
    /// Nobody has decided yet.
    Pending,
    /// Decided: see [`Decision`].
    Decided(Decision),
}

/// A device authorization, as the store keeps it until it expires or its tokens are issued.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DeviceAuthorization {
    /// The hash of the device code the client polls with.
    pub device_code: SecretHash,
    /// The code the person types to decide it.
    pub user_code: UserCode,
    /// The client that started it.
    pub client_id: ClientId,
    /// The scope the client asked for.
    pub scope: Scope,
    /// When it expires, in Unix seconds.
    pub expires_at: i64,
    /// The fewest seconds the client waits between two polls.
    pub interval: u32,
    /// When the client last polled, in Unix seconds, if it has.
    pub last_polled_at: Option<i64>,
    /// Where it stands.
    pub state: DeviceState,
}

/// What a poll at the token endpoint finds (RFC 8628, section 3.5).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PollOutcome {
    /// Nobody has decided yet: `authorization_pending`.
    Pending,
    /// The client polled sooner than the interval after its last poll: `slow_down`.
    SlowDown,
    /// The device code expired: `expired_token`.
    Expired,
    /// The person refused it: `access_denied`.
    Denied,
    /// The person approved it for the subject: the tokens are issued.
    Approved(Subject),
}

impl DeviceAuthorization {
    /// What a poll at `now` finds, the authorization being as it stood before that poll. An expired
    /// code is expired whatever was decided, and a decided one is answered however fast the client
    /// polled.
    #[must_use]
    pub fn poll(&self, now: i64) -> PollOutcome {
        if now >= self.expires_at {
            return PollOutcome::Expired;
        }
        match self.state {
            DeviceState::Decided(Decision::Approve(subject)) => PollOutcome::Approved(subject),
            DeviceState::Decided(Decision::Deny) => PollOutcome::Denied,
            DeviceState::Pending => {
                let too_soon = self
                    .last_polled_at
                    .is_some_and(|last| now - last < i64::from(self.interval));
                if too_soon {
                    PollOutcome::SlowDown
                } else {
                    PollOutcome::Pending
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::provider::id::ID_RANDOM_BYTES;

    fn authorization(last_polled_at: Option<i64>, state: DeviceState) -> DeviceAuthorization {
        DeviceAuthorization {
            device_code: SecretHash::of("device-code"),
            user_code: "BCDFGHJK".parse().unwrap(),
            client_id: "ch".parse().unwrap(),
            scope: "openid".parse().unwrap(),
            expires_at: 1_000,
            interval: 5,
            last_polled_at,
            state,
        }
    }

    #[test]
    fn a_pending_authorization_asks_to_slow_down_only_within_the_interval() {
        let polled = authorization(Some(500), DeviceState::Pending);

        assert_eq!(polled.poll(504), PollOutcome::SlowDown);
        assert_eq!(polled.poll(505), PollOutcome::Pending);
        assert_eq!(
            authorization(None, DeviceState::Pending).poll(500),
            PollOutcome::Pending
        );
    }

    #[test]
    fn a_decided_authorization_answers_its_decision_however_soon_it_is_polled() {
        let subject = Subject::new_v7(1, [1; ID_RANDOM_BYTES]);
        let approved = authorization(Some(500), DeviceState::Decided(Decision::Approve(subject)));
        let denied = authorization(Some(500), DeviceState::Decided(Decision::Deny));

        assert_eq!(approved.poll(501), PollOutcome::Approved(subject));
        assert_eq!(denied.poll(501), PollOutcome::Denied);
    }

    #[test]
    fn an_expired_authorization_is_expired_even_when_approved() {
        let subject = Subject::new_v7(1, [1; ID_RANDOM_BYTES]);
        let approved = authorization(None, DeviceState::Decided(Decision::Approve(subject)));

        assert_eq!(approved.poll(999), PollOutcome::Approved(subject));
        assert_eq!(approved.poll(1_000), PollOutcome::Expired);
    }
}
