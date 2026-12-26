//! The device authorization grant: starting one for a client and recording a person's decision.

use crate::domain::people::attempt::{AttemptKey, RequestSource};
use crate::domain::provider::device::{Decision, DeviceAuthorization, DeviceRequest, DeviceState};
use crate::domain::provider::scope::Scope;
use crate::domain::provider::secret::Secret;
use crate::domain::provider::user_code::UserCode;
use crate::port::driven::provider::grant_store::GrantStoreError;
use crate::port::driving::provider::device_flow::{
    DeviceDecisionError, DeviceFlow, DeviceStart, DeviceStartError,
};
use crate::use_case::provider::{Provider, random};

/// How many user codes are drawn before giving up, where each one drawn is taken by an
/// authorization that has not expired.
const USER_CODE_ATTEMPTS: usize = 3;

#[async_trait::async_trait]
impl DeviceFlow for Provider {
    async fn start(
        &self,
        client_id: &str,
        scope: Option<&str>,
        source: RequestSource,
        now: i64,
    ) -> Result<DeviceStart, DeviceStartError> {
        let client = self
            .settings
            .clients
            .get(client_id)
            .ok_or(DeviceStartError::InvalidClient)?;
        if !client.takes_device_grant() {
            return Err(DeviceStartError::UnauthorizedClient);
        }
        let scope: Scope = scope
            .unwrap_or_default()
            .parse()
            .map_err(DeviceStartError::InvalidScope)?;
        // A request refused above keeps nothing, so only one that will is counted.
        let limit = self.settings.device_starts;
        if !self
            .directory
            .admit(&AttemptKey::device_authorization(source), limit, now)
            .await
            .map_err(DeviceStartError::Directory)?
        {
            return Err(DeviceStartError::TooManyRequests {
                window: limit.window,
            });
        }
        let lifetimes = self.settings.lifetimes;
        for _ in 0..USER_CODE_ATTEMPTS {
            let device_code = Secret::from_random(random().ok_or(DeviceStartError::Entropy)?);
            let user_code = UserCode::from_random(random().ok_or(DeviceStartError::Entropy)?);
            let authorization = DeviceAuthorization {
                device_code: device_code.hash(),
                user_code,
                client_id: client.id().clone(),
                scope: scope.clone(),
                expires_at: now + i64::from(lifetimes.device_code),
                interval: lifetimes.poll_interval,
                last_polled_at: None,
                state: DeviceState::Pending,
            };
            match self
                .store
                .put_device_authorization(&authorization, now)
                .await
            {
                Ok(()) => {
                    let verification_uri = self.settings.verification_uri.clone();
                    return Ok(DeviceStart {
                        verification_uri_complete: format!(
                            "{verification_uri}?user_code={}",
                            user_code.as_stored()
                        ),
                        verification_uri,
                        device_code,
                        user_code,
                        expires_in: lifetimes.device_code,
                        interval: lifetimes.poll_interval,
                    });
                }
                Err(GrantStoreError::UserCodeTaken) => {}
                Err(error @ GrantStoreError::Unavailable(_)) => {
                    return Err(DeviceStartError::Store(error));
                }
            }
        }
        Err(DeviceStartError::Store(GrantStoreError::UserCodeTaken))
    }

    async fn pending(
        &self,
        user_code: &str,
        now: i64,
    ) -> Result<DeviceRequest, DeviceDecisionError> {
        let user_code: UserCode = user_code
            .parse()
            .map_err(|_| DeviceDecisionError::UnknownCode)?;
        self.store
            .pending_device_authorization(&user_code, now)
            .await
            .map_err(DeviceDecisionError::Store)?
            .ok_or(DeviceDecisionError::UnknownCode)
    }

    async fn decide(
        &self,
        user_code: &str,
        decision: Decision,
        now: i64,
    ) -> Result<(), DeviceDecisionError> {
        let user_code: UserCode = user_code
            .parse()
            .map_err(|_| DeviceDecisionError::UnknownCode)?;
        let decided = self
            .store
            .decide_device_authorization(&user_code, decision, now)
            .await
            .map_err(DeviceDecisionError::Store)?;
        if decided {
            Ok(())
        } else {
            Err(DeviceDecisionError::UnknownCode)
        }
    }
}
