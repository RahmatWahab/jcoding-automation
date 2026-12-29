use crate::secrets::{constant_time_eq, decode_lower_hex_32, encode_lower_hex};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::sync::Arc;
use std::time::Instant;

pub const MAX_ACTIVE_GRANTS: usize = 1_024;
pub const MAX_TTL_MS: u64 = 86_400_000;
pub const MAX_REQUESTS: u32 = 4_096;
pub const MAX_OUTPUT_TOKENS: u32 = 131_072;
pub const MAX_MODEL_BYTES: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantRequest {
    pub route: String,
    pub model: String,
    pub ttl_ms: u64,
    pub max_requests: u32,
    pub max_output_tokens: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantError {
    InvalidRoute,
    InvalidModel,
    InvalidPolicy,
    CapacityExhausted,
    RandomUnavailable,
    IdentifierExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Revocation {
    Revoked,
    NotFound,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReserveError {
    Unauthorized,
    Expired,
    Exhausted,
}

#[derive(PartialEq, Eq)]
pub struct GrantCreated {
    grant_id: String,
    run_token: String,
}

impl fmt::Debug for GrantCreated {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("GrantCreated([REDACTED])")
    }
}

impl GrantCreated {
    pub fn grant_id(&self) -> &str {
        &self.grant_id
    }

    pub fn run_token(&self) -> &str {
        &self.run_token
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Reservation {
    grant_id: String,
    route: String,
    model: String,
    max_output_tokens: u32,
    expires_at_ms: u64,
    remaining_requests: u32,
}

impl fmt::Debug for Reservation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Reservation([REDACTED])")
    }
}

impl Reservation {
    pub fn grant_id(&self) -> &str {
        &self.grant_id
    }

    pub fn route(&self) -> &str {
        &self.route
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn max_output_tokens(&self) -> u32 {
        self.max_output_tokens
    }

    pub fn expires_at_ms(&self) -> u64 {
        self.expires_at_ms
    }

    pub fn remaining_requests(&self) -> u32 {
        self.remaining_requests
    }
}

pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

pub struct MonotonicClock {
    origin: Instant,
}

impl MonotonicClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for MonotonicClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for MonotonicClock {
    fn now_ms(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RandomError;

pub trait RandomSource: Send {
    fn fill(&mut self, output: &mut [u8]) -> Result<(), RandomError>;
}

pub struct OsRandom {
    file: File,
}

impl OsRandom {
    pub fn open() -> Result<Self, RandomError> {
        let file = File::open("/dev/urandom").map_err(|_| RandomError)?;
        Ok(Self { file })
    }
}

impl RandomSource for OsRandom {
    fn fill(&mut self, output: &mut [u8]) -> Result<(), RandomError> {
        self.file.read_exact(output).map_err(|_| RandomError)
    }
}

struct Grant {
    token: [u8; 32],
    route: String,
    model: String,
    expires_at_ms: u64,
    max_requests: u32,
    max_output_tokens: u32,
    used_requests: u32,
}

pub struct GrantAuthority {
    route_ids: BTreeSet<String>,
    grants: BTreeMap<String, Grant>,
    clock: Arc<dyn Clock>,
    random: Box<dyn RandomSource>,
}

impl GrantAuthority {
    pub fn new(
        route_ids: BTreeSet<String>,
        clock: Arc<dyn Clock>,
        random: Box<dyn RandomSource>,
    ) -> Self {
        Self {
            route_ids,
            grants: BTreeMap::new(),
            clock,
            random,
        }
    }

    pub fn create(&mut self, request: GrantRequest) -> Result<GrantCreated, GrantError> {
        if !self.route_ids.contains(&request.route) {
            return Err(GrantError::InvalidRoute);
        }
        if !is_valid_model(&request.model) {
            return Err(GrantError::InvalidModel);
        }
        if !(1..=MAX_TTL_MS).contains(&request.ttl_ms)
            || !(1..=MAX_REQUESTS).contains(&request.max_requests)
            || !(1..=MAX_OUTPUT_TOKENS).contains(&request.max_output_tokens)
        {
            return Err(GrantError::InvalidPolicy);
        }

        let now = self.clock.now_ms();
        self.grants.retain(|_, grant| now < grant.expires_at_ms);
        if self.grants.len() >= MAX_ACTIVE_GRANTS {
            return Err(GrantError::CapacityExhausted);
        }

        const GENERATION_ATTEMPTS: usize = 8;
        for _ in 0..GENERATION_ATTEMPTS {
            let mut material = [0_u8; 48];
            self.random
                .fill(&mut material)
                .map_err(|_| GrantError::RandomUnavailable)?;
            let grant_id = encode_lower_hex(&material[..16]);
            let mut token = [0_u8; 32];
            token.copy_from_slice(&material[16..]);
            if self.grants.contains_key(&grant_id)
                || self
                    .grants
                    .values()
                    .any(|grant| constant_time_eq(&grant.token, &token))
            {
                continue;
            }

            self.grants.insert(
                grant_id.clone(),
                Grant {
                    token,
                    route: request.route,
                    model: request.model,
                    expires_at_ms: now.saturating_add(request.ttl_ms),
                    max_requests: request.max_requests,
                    max_output_tokens: request.max_output_tokens,
                    used_requests: 0,
                },
            );
            return Ok(GrantCreated {
                grant_id,
                run_token: encode_lower_hex(&token),
            });
        }
        Err(GrantError::IdentifierExhausted)
    }

    pub fn revoke(&mut self, grant_id: &str) -> Revocation {
        self.grants
            .remove(grant_id)
            .map_or(Revocation::NotFound, |_grant| Revocation::Revoked)
    }

    pub fn active_grant_count(&self) -> usize {
        self.grants.len()
    }

    pub fn reserve_token(&mut self, run_token: &str) -> Result<Reservation, ReserveError> {
        let candidate =
            decode_lower_hex_32(run_token.as_bytes()).ok_or(ReserveError::Unauthorized)?;
        let mut matched_grant = None;
        for (grant_id, grant) in &self.grants {
            if constant_time_eq(&grant.token, &candidate) {
                matched_grant = Some(grant_id.clone());
            }
        }
        let grant_id = matched_grant.ok_or(ReserveError::Unauthorized)?;
        let now = self.clock.now_ms();

        let expired = self
            .grants
            .get(&grant_id)
            .is_none_or(|grant| now >= grant.expires_at_ms);
        if expired {
            self.grants.remove(&grant_id);
            return Err(ReserveError::Expired);
        }

        let grant = self
            .grants
            .get_mut(&grant_id)
            .ok_or(ReserveError::Unauthorized)?;
        if grant.used_requests >= grant.max_requests {
            return Err(ReserveError::Exhausted);
        }
        grant.used_requests += 1;
        Ok(Reservation {
            grant_id,
            route: grant.route.clone(),
            model: grant.model.clone(),
            max_output_tokens: grant.max_output_tokens,
            expires_at_ms: grant.expires_at_ms,
            remaining_requests: grant.max_requests - grant.used_requests,
        })
    }
}

pub fn is_valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= MAX_MODEL_BYTES
        && model.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::{
        is_valid_model, Clock, GrantAuthority, GrantError, GrantRequest, RandomError, RandomSource,
        ReserveError, Revocation, MAX_ACTIVE_GRANTS, MAX_MODEL_BYTES, MAX_OUTPUT_TOKENS,
        MAX_REQUESTS, MAX_TTL_MS,
    };
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Barrier, Mutex};
    use std::thread;

    struct FixedClock {
        now: AtomicU64,
    }

    impl FixedClock {
        fn new(now: u64) -> Self {
            Self {
                now: AtomicU64::new(now),
            }
        }

        fn set(&self, now: u64) {
            self.now.store(now, Ordering::SeqCst);
        }
    }

    impl Clock for FixedClock {
        fn now_ms(&self) -> u64 {
            self.now.load(Ordering::SeqCst)
        }
    }

    struct DeterministicRandom {
        state: u64,
    }

    impl DeterministicRandom {
        fn new(seed: u64) -> Self {
            Self { state: seed }
        }
    }

    impl RandomSource for DeterministicRandom {
        fn fill(&mut self, output: &mut [u8]) -> Result<(), RandomError> {
            for byte in output {
                self.state = self
                    .state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                *byte = (self.state >> 56) as u8;
            }
            Ok(())
        }
    }

    struct FailingRandom;

    impl RandomSource for FailingRandom {
        fn fill(&mut self, _output: &mut [u8]) -> Result<(), RandomError> {
            Err(RandomError)
        }
    }

    struct ConstantRandom;

    impl RandomSource for ConstantRandom {
        fn fill(&mut self, output: &mut [u8]) -> Result<(), RandomError> {
            output.fill(7);
            Ok(())
        }
    }

    fn routes() -> BTreeSet<String> {
        ["primary".to_owned()].into_iter().collect()
    }

    fn request() -> GrantRequest {
        GrantRequest {
            route: "primary".into(),
            model: "model-a".into(),
            ttl_ms: 10_000,
            max_requests: 2,
            max_output_tokens: 1_024,
        }
    }

    fn make_authority(clock: Arc<FixedClock>) -> GrantAuthority {
        GrantAuthority::new(routes(), clock, Box::new(DeterministicRandom::new(17)))
    }

    #[test]
    fn create_authorizes_exact_quota_and_revoke_is_idempotent() {
        let clock = Arc::new(FixedClock::new(100));
        let mut authority = make_authority(clock);
        let created = authority.create(request()).unwrap();
        assert_eq!(created.grant_id().len(), 32);
        assert_eq!(created.run_token().len(), 64);

        let first = authority.reserve_token(created.run_token()).unwrap();
        assert_eq!(first.route(), "primary");
        assert_eq!(first.model(), "model-a");
        assert_eq!(first.max_output_tokens(), 1_024);
        assert_eq!(first.remaining_requests(), 1);
        authority.reserve_token(created.run_token()).unwrap();
        assert_eq!(
            authority.reserve_token(created.run_token()),
            Err(ReserveError::Exhausted)
        );

        assert_eq!(authority.revoke(created.grant_id()), Revocation::Revoked);
        assert_eq!(authority.revoke(created.grant_id()), Revocation::NotFound);
        assert_eq!(
            authority.reserve_token(created.run_token()),
            Err(ReserveError::Unauthorized)
        );
        assert_eq!(
            authority.revoke("ffffffffffffffffffffffffffffffff"),
            Revocation::NotFound
        );
    }

    #[test]
    fn rejects_invalid_route_model_and_policy_without_allocating() {
        let clock = Arc::new(FixedClock::new(0));
        let mut authority = make_authority(clock);
        assert!(is_valid_model(&"m".repeat(MAX_MODEL_BYTES)));
        assert!(!is_valid_model(&"m".repeat(MAX_MODEL_BYTES + 1)));
        assert!(!is_valid_model(""));
        assert!(!is_valid_model("model\u{7f}"));

        let mut invalid = request();
        invalid.route = "unknown".into();
        assert_eq!(authority.create(invalid), Err(GrantError::InvalidRoute));

        let mut invalid = request();
        invalid.model = "contains space".into();
        assert_eq!(authority.create(invalid), Err(GrantError::InvalidModel));

        for (ttl_ms, max_requests, max_output_tokens) in [
            (0, 1, 1),
            (MAX_TTL_MS + 1, 1, 1),
            (1, 0, 1),
            (1, MAX_REQUESTS + 1, 1),
            (1, 1, 0),
            (1, 1, MAX_OUTPUT_TOKENS + 1),
        ] {
            let invalid = GrantRequest {
                ttl_ms,
                max_requests,
                max_output_tokens,
                ..request()
            };
            assert_eq!(authority.create(invalid), Err(GrantError::InvalidPolicy));
        }
        assert!(authority.grants.is_empty());
    }

    #[test]
    fn expiry_is_checked_at_the_exact_deadline_and_restart_starts_empty() {
        let clock = Arc::new(FixedClock::new(10));
        let mut authority = make_authority(clock.clone());
        let first = authority.create(request()).unwrap();
        clock.set(10_009);
        authority.reserve_token(first.run_token()).unwrap();
        clock.set(10_010);
        assert_eq!(
            authority.reserve_token(first.run_token()),
            Err(ReserveError::Expired)
        );

        let restarted = make_authority(clock);
        assert!(restarted.grants.is_empty());
    }

    #[test]
    fn unknown_and_duplicate_identifiers_do_not_mutate_other_grants() {
        let clock = Arc::new(FixedClock::new(0));
        let mut authority = make_authority(clock);
        let first = authority.create(request()).unwrap();
        let second = authority.create(request()).unwrap();
        assert_ne!(first.grant_id(), second.grant_id());
        assert_ne!(first.run_token(), second.run_token());

        assert_eq!(authority.revoke("unknown"), Revocation::NotFound);
        assert_eq!(authority.revoke(first.grant_id()), Revocation::Revoked);
        assert_eq!(authority.revoke(first.grant_id()), Revocation::NotFound);
        authority.reserve_token(second.run_token()).unwrap();
        assert_eq!("primary", authority.grants[second.grant_id()].route);
    }

    #[test]
    fn deterministic_randomness_failure_or_collision_allocates_nothing_partial() {
        let clock = Arc::new(FixedClock::new(0));
        let mut failing = GrantAuthority::new(routes(), clock.clone(), Box::new(FailingRandom));
        assert_eq!(
            failing.create(request()),
            Err(GrantError::RandomUnavailable)
        );
        assert!(failing.grants.is_empty());

        let mut constant = GrantAuthority::new(routes(), clock, Box::new(ConstantRandom));
        constant.create(request()).unwrap();
        assert_eq!(
            constant.create(request()),
            Err(GrantError::IdentifierExhausted)
        );
        assert_eq!(constant.grants.len(), 1);
    }

    #[test]
    fn grant_capacity_is_bounded_and_imperfect_randoms_retry_without_overwrite() {
        let clock = Arc::new(FixedClock::new(0));
        let mut authority = make_authority(clock);
        for _ in 0..MAX_ACTIVE_GRANTS {
            authority.create(request()).unwrap();
        }
        assert_eq!(
            authority.create(request()),
            Err(GrantError::CapacityExhausted)
        );
        assert_eq!(authority.grants.len(), MAX_ACTIVE_GRANTS);
    }

    #[test]
    fn barrier_synchronized_concurrency_keeps_ids_tokens_and_quota_exact() {
        let clock = Arc::new(FixedClock::new(0));
        let authority = Arc::new(Mutex::new(make_authority(clock)));
        let barrier = Arc::new(Barrier::new(32));
        let mut workers = Vec::new();
        for _ in 0..32 {
            let authority = Arc::clone(&authority);
            let barrier = Arc::clone(&barrier);
            workers.push(thread::spawn(move || {
                barrier.wait();
                authority.lock().unwrap().create(request()).unwrap()
            }));
        }
        let created: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        let ids: BTreeSet<_> = created
            .iter()
            .map(|grant| grant.grant_id().to_owned())
            .collect();
        let tokens: BTreeSet<_> = created
            .iter()
            .map(|grant| grant.run_token().to_owned())
            .collect();
        assert_eq!(ids.len(), 32);
        assert_eq!(tokens.len(), 32);

        let token = created[0].run_token().to_owned();
        let quota_barrier = Arc::new(Barrier::new(24));
        let mut reservations = Vec::new();
        for _ in 0..24 {
            let authority = Arc::clone(&authority);
            let quota_barrier = Arc::clone(&quota_barrier);
            let token = token.clone();
            reservations.push(thread::spawn(move || {
                quota_barrier.wait();
                authority.lock().unwrap().reserve_token(&token)
            }));
        }
        let mut success = 0;
        let mut exhausted = 0;
        for worker in reservations {
            match worker.join().unwrap() {
                Ok(_) => success += 1,
                Err(ReserveError::Exhausted) => exhausted += 1,
                Err(error) => panic!("unexpected reservation outcome: {error:?}"),
            }
        }
        assert_eq!(success, 2);
        assert_eq!(exhausted, 22);
    }
}
