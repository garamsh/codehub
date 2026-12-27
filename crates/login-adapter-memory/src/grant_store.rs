//! The provider's state in a mutex, forgotten with the process.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use login::domain::provider::device::{Decision, DeviceAuthorization, DeviceRequest, DeviceState};
use login::domain::provider::grant::{AccessToken, AuthorizationCode, Grant, RefreshToken};
use login::domain::provider::id::{GrantId, Subject};
use login::domain::provider::secret::SecretHash;
use login::domain::provider::user_code::UserCode;
use login::port::driven::provider::grant_store::{CodeRedemption, GrantStore, GrantStoreError};

/// A [`GrantStore`] in memory.
#[derive(Debug, Default)]
pub struct MemoryGrantStore {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    devices: Vec<DeviceAuthorization>,
    codes: Vec<KeptCode>,
    grants: HashMap<GrantId, Grant>,
    refresh: HashMap<SecretHash, RefreshToken>,
    access: HashMap<SecretHash, AccessToken>,
    /// Who is suspended.
    suspended: HashSet<Subject>,
}

/// An authorization code as kept until it expires.
#[derive(Debug)]
struct KeptCode {
    code: AuthorizationCode,
    /// Whether it was redeemed.
    redeemed: bool,
    /// Whether it was presented again after it was redeemed.
    presented_again: bool,
    /// The grant created for it.
    grant: Option<GrantId>,
}

impl State {
    /// Forgets the device authorizations and authorization codes the person named `subject`
    /// approved.
    fn forget_approvals(&mut self, subject: &Subject) {
        self.devices
            .retain(|kept| kept.state != DeviceState::Decided(Decision::Approve(*subject)));
        self.codes.retain(|kept| kept.code.subject != *subject);
    }

    /// Forgets the grants whose every token expired by `now`, with their tokens, and the access
    /// tokens that expired.
    fn forget_expired_grants(&mut self, now: i64) {
        self.grants.retain(|_, grant| grant.expires_at > now);
        let grants = &self.grants;
        self.refresh
            .retain(|_, token| grants.contains_key(&token.grant_id));
        self.access
            .retain(|_, token| grants.contains_key(&token.grant_id) && token.expires_at > now);
    }
}

impl MemoryGrantStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Suspends the person named `subject`: every grant that names them is revoked and
    /// what they approved forgotten, and no grant is kept or refreshed for them until
    /// [`MemoryGrantStore::unsuspend`].
    pub fn suspend(&self, subject: &Subject) {
        let mut state = self.state();
        state.suspended.insert(*subject);
        state.forget_approvals(subject);
        for grant in state.grants.values_mut() {
            if grant.subject == *subject {
                grant.revoked = true;
            }
        }
    }

    /// Ends the suspension of the person named `subject`; their grants stay revoked,
    /// and an approval recorded beside the suspension is forgotten too.
    pub fn unsuspend(&self, subject: &Subject) {
        let mut state = self.state();
        state.suspended.remove(subject);
        state.forget_approvals(subject);
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait::async_trait]
impl GrantStore for MemoryGrantStore {
    async fn put_device_authorization(
        &self,
        authorization: &DeviceAuthorization,
        now: i64,
    ) -> Result<(), GrantStoreError> {
        let mut state = self.state();
        state.devices.retain(|kept| kept.expires_at > now);
        if state
            .devices
            .iter()
            .any(|kept| kept.user_code == authorization.user_code)
        {
            return Err(GrantStoreError::UserCodeTaken);
        }
        state.devices.push(authorization.clone());
        Ok(())
    }

    async fn pending_device_authorization(
        &self,
        user_code: &UserCode,
        now: i64,
    ) -> Result<Option<DeviceRequest>, GrantStoreError> {
        let state = self.state();
        let pending = state.devices.iter().find(|kept| {
            kept.user_code == *user_code
                && kept.state == DeviceState::Pending
                && kept.expires_at > now
        });
        Ok(pending.map(|kept| DeviceRequest {
            user_code: kept.user_code,
            client_id: kept.client_id.clone(),
            scope: kept.scope.clone(),
        }))
    }

    async fn decide_device_authorization(
        &self,
        user_code: &UserCode,
        decision: Decision,
        now: i64,
    ) -> Result<bool, GrantStoreError> {
        let mut state = self.state();
        let pending = state.devices.iter_mut().find(|kept| {
            kept.user_code == *user_code
                && kept.state == DeviceState::Pending
                && kept.expires_at > now
        });
        Ok(pending.is_some_and(|kept| {
            kept.state = DeviceState::Decided(decision);
            true
        }))
    }

    async fn poll_device_authorization(
        &self,
        device_code: &SecretHash,
        now: i64,
    ) -> Result<Option<DeviceAuthorization>, GrantStoreError> {
        let mut state = self.state();
        let kept = state
            .devices
            .iter_mut()
            .find(|kept| kept.device_code == *device_code);
        Ok(kept.map(|kept| {
            let before = kept.clone();
            kept.last_polled_at = Some(now);
            before
        }))
    }

    async fn take_device_authorization(
        &self,
        device_code: &SecretHash,
    ) -> Result<bool, GrantStoreError> {
        let mut state = self.state();
        let approved = state.devices.iter().position(|kept| {
            kept.device_code == *device_code
                && matches!(kept.state, DeviceState::Decided(Decision::Approve(_)))
        });
        Ok(approved.is_some_and(|index| {
            state.devices.remove(index);
            true
        }))
    }

    async fn put_authorization_code(
        &self,
        code: &AuthorizationCode,
        now: i64,
    ) -> Result<(), GrantStoreError> {
        let mut state = self.state();
        state.codes.retain(|kept| kept.code.expires_at > now);
        state.codes.push(KeptCode {
            code: code.clone(),
            redeemed: false,
            presented_again: false,
            grant: None,
        });
        Ok(())
    }

    async fn redeem_authorization_code(
        &self,
        code: &SecretHash,
    ) -> Result<CodeRedemption, GrantStoreError> {
        let mut state = self.state();
        let State { codes, grants, .. } = &mut *state;
        let Some(kept) = codes.iter_mut().find(|kept| kept.code.code == *code) else {
            return Ok(CodeRedemption::Unknown);
        };
        if !kept.redeemed {
            kept.redeemed = true;
            return Ok(CodeRedemption::Redeemed(kept.code.clone()));
        }
        kept.presented_again = true;
        if let Some(grant) = kept.grant.and_then(|id| grants.get_mut(&id)) {
            grant.revoked = true;
        }
        Ok(CodeRedemption::PresentedAgain)
    }

    async fn create_grant(
        &self,
        grant: &Grant,
        refresh: Option<&RefreshToken>,
        access: &AccessToken,
        code: Option<&SecretHash>,
        now: i64,
    ) -> Result<bool, GrantStoreError> {
        let mut state = self.state();
        if state.suspended.contains(&grant.subject) {
            return Ok(false);
        }
        if let Some(code) = code {
            let Some(kept) = state.codes.iter_mut().find(|kept| {
                kept.code.code == *code
                    && kept.redeemed
                    && !kept.presented_again
                    && kept.grant.is_none()
            }) else {
                return Ok(false);
            };
            kept.grant = Some(grant.id);
        }
        state.forget_expired_grants(now);
        state.grants.insert(grant.id, grant.clone());
        if let Some(refresh) = refresh {
            state.refresh.insert(refresh.token, refresh.clone());
        }
        state.access.insert(access.token, access.clone());
        Ok(true)
    }

    async fn refresh_token(
        &self,
        token: &SecretHash,
    ) -> Result<Option<(RefreshToken, Grant)>, GrantStoreError> {
        let state = self.state();
        Ok(state.refresh.get(token).and_then(|token| {
            state
                .grants
                .get(&token.grant_id)
                .map(|grant| (token.clone(), grant.clone()))
        }))
    }

    async fn rotate_refresh_token(
        &self,
        used: &SecretHash,
        next: &RefreshToken,
        access: &AccessToken,
        now: i64,
    ) -> Result<bool, GrantStoreError> {
        let mut state = self.state();
        let State {
            grants,
            refresh,
            access: access_tokens,
            suspended,
            ..
        } = &mut *state;
        let Some(token) = refresh.get_mut(used) else {
            return Ok(false);
        };
        let Some(grant) = grants.get_mut(&token.grant_id) else {
            return Ok(false);
        };
        if token.used
            || now >= token.expires_at
            || grant.revoked
            || suspended.contains(&grant.subject)
        {
            return Ok(false);
        }
        token.used = true;
        grant.expires_at = next.expires_at.max(access.expires_at);
        refresh.insert(next.token, next.clone());
        access_tokens.insert(access.token, access.clone());
        Ok(true)
    }

    async fn revoke_grant(&self, grant: &GrantId) -> Result<(), GrantStoreError> {
        if let Some(grant) = self.state().grants.get_mut(grant) {
            grant.revoked = true;
        }
        Ok(())
    }

    async fn access_token(
        &self,
        token: &SecretHash,
    ) -> Result<Option<(AccessToken, Grant)>, GrantStoreError> {
        let state = self.state();
        Ok(state.access.get(token).and_then(|token| {
            state
                .grants
                .get(&token.grant_id)
                .map(|grant| (token.clone(), grant.clone()))
        }))
    }
}
