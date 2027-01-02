//! MLS-over-Matrix transport envelope, capability gating and migration state
//! machine (Top 10 #7).
//!
//! This module covers the *Matrix layer* of an MLS rollout: opaque RFC 9420
//! `MLSMessage` envelopes carried in Matrix events, device capability gating,
//! Megolm -> MLS migration with legacy-client rejection, epoch ordering and a
//! safe rollback boundary. The homeserver never decrypts MLS payloads.
//!
//! Protocol-level MLS cryptography (RFC 9420 group state machine, Welcome,
//! Commit, TreeKEM) is delivered by a client MLS stack (e.g. OpenMLS) that is
//! not a dependency of this crate yet; see
//! `docs/synapse-rust/next-gen-e2ee-design-drafts-2027-01-02.md` ADR-007 for
//! the dependency gate. Tests here exercise Matrix-level interoperability:
//! envelope wire format, capability enforcement, migration/rollback and
//! epoch/replay/offline-delivery behavior.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use thiserror::Error;

/// Matrix room encryption algorithm identifier for MLS.
pub const MLS_ALGORITHM: &str = "m.mls.v1";
/// Legacy Olm algorithm identifier (1:1 rooms).
pub const LEGACY_OLM_ALGORITHM: &str = "m.olm.v1.curve25519-aes-sha2";
/// Legacy Megolm algorithm identifier (group rooms).
pub const LEGACY_MEGOLM_ALGORITHM: &str = "m.megolm.v1.aes-sha2";
/// Maximum accepted epoch drift before a message is treated as stale/forked.
const MAX_EPOCH_GAP: u64 = 1;

/// Errors produced by MLS-over-Matrix validation, migration and delivery.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum MlsInteropError {
    /// The algorithm identifier is not supported by this room state.
    #[error("unsupported encryption algorithm: {0}")]
    UnsupportedAlgorithm(String),
    /// A required envelope field is empty.
    #[error("mls envelope field is empty: {0}")]
    EmptyField(&'static str),
    /// A base64 field was malformed.
    #[error("mls envelope field is not valid base64: {0}")]
    InvalidBase64(&'static str),
    /// The epoch does not make sense for this message kind.
    #[error("invalid epoch {epoch} for MLS message kind {kind:?}")]
    InvalidEpoch {
        /// Message kind.
        kind: MlsMessageKind,
        /// Provided epoch.
        epoch: u64,
    },
    /// MLS has not been activated in this room.
    #[error("MLS is not active in this room")]
    MlsNotEnabled,
    /// MLS was rolled back in this room.
    #[error("MLS rollout was rolled back in this room")]
    MlsRolledBack,
    /// A legacy client attempted to keep using Megolm after MLS activation.
    #[error("legacy client {user_id}:{device_id} is not allowed to send {algorithm} after MLS activation")]
    LegacyClientRejected {
        /// Sender user ID.
        user_id: String,
        /// Sender device ID.
        device_id: String,
        /// Attempted legacy algorithm.
        algorithm: String,
    },
    /// The sending device did not advertise the MLS capability.
    #[error("device {user_id}:{device_id} does not advertise {algorithm}")]
    DeviceNotCapable {
        /// Sender user ID.
        user_id: String,
        /// Sender device ID.
        device_id: String,
        /// Required algorithm.
        algorithm: String,
    },
    /// Activation is blocked because devices still lack MLS capability.
    #[error("MLS migration blocked by legacy devices: {}", legacy_devices.join(", "))]
    MigrationBlockedByLegacyClients {
        /// Devices that do not advertise MLS, formatted `user:device`.
        legacy_devices: Vec<String>,
    },
    /// The migration event is not valid from the current state.
    #[error("invalid MLS migration transition from {from} on event {event}")]
    InvalidTransition {
        /// Current state name.
        from: &'static str,
        /// Rejected event name.
        event: &'static str,
    },
    /// Grace period for announcing the migration was not positive.
    #[error("MLS migration grace period must be positive")]
    InvalidGracePeriod,
    /// Rollback after MLS epoch advancement could fork the group.
    #[error("cannot roll back MLS after epoch advanced to {current_epoch}")]
    RollbackUnsafe {
        /// Current group epoch.
        current_epoch: u64,
    },
    /// The message belongs to a different MLS group.
    #[error("unexpected MLS group: expected {expected}, got {actual}")]
    WrongGroup {
        /// Expected group identifier.
        expected: String,
        /// Received group identifier.
        actual: String,
    },
    /// A commit or epoch-bearing message arrived out of order.
    #[error("unexpected MLS epoch for group {group_id}: expected {expected}, got {actual}")]
    UnexpectedEpoch {
        /// Group identifier.
        group_id: String,
        /// Expected epoch.
        expected: u64,
        /// Received epoch.
        actual: u64,
    },
    /// The same MLS message was delivered twice.
    #[error("duplicate MLS message delivery for group {group_id} epoch {epoch}")]
    DuplicateDelivery {
        /// Group identifier.
        group_id: String,
        /// Message epoch.
        epoch: u64,
    },
}

/// RFC 9420 `MLSMessage` content kinds carried over Matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MlsMessageKind {
    /// `KeyPackage` fetched/claimed from a device (epoch 0).
    KeyPackage,
    /// `Welcome` sent to-device to join a group.
    Welcome,
    /// `GroupInfo` sent to-device for external joins.
    GroupInfo,
    /// `PublicMessage` (proposals/commits/application, epoch >= 1).
    PublicMessage,
    /// `PrivateMessage` (encrypted proposals/commits/application, epoch >= 1).
    PrivateMessage,
}

impl MlsMessageKind {
    fn requires_epoch(&self) -> bool {
        matches!(self, Self::Welcome | Self::GroupInfo | Self::PublicMessage | Self::PrivateMessage)
    }

    fn is_to_device(&self) -> bool {
        matches!(self, Self::KeyPackage | Self::Welcome | Self::GroupInfo)
    }
}

/// MLS-over-Matrix wire content. The homeserver treats `payload` as opaque
/// ciphertext and never decrypts it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MlsOverMatrixEnvelope {
    /// Must be exactly [`MLS_ALGORITHM`].
    pub algorithm: String,
    /// MLS message kind.
    pub kind: MlsMessageKind,
    /// Base64-encoded MLS group ID.
    pub group_id: String,
    /// Group epoch (0 for KeyPackage, >=1 for group messages).
    pub epoch: u64,
    /// Sending user ID (for room events this is the server-authenticated sender).
    pub sender_user_id: String,
    /// Sending device ID.
    pub sender_device_id: String,
    /// Base64-encoded RFC 9420 `MLSMessage` bytes.
    pub payload: String,
}

impl MlsOverMatrixEnvelope {
    /// Build and validate an envelope.
    pub fn new(
        kind: MlsMessageKind,
        group_id: &[u8],
        epoch: u64,
        sender_user_id: &str,
        sender_device_id: &str,
        payload: &[u8],
    ) -> Result<Self, MlsInteropError> {
        let envelope = Self {
            algorithm: MLS_ALGORITHM.to_string(),
            kind,
            group_id: STANDARD.encode(group_id),
            epoch,
            sender_user_id: sender_user_id.to_string(),
            sender_device_id: sender_device_id.to_string(),
            payload: STANDARD.encode(payload),
        };
        envelope.validate()?;
        Ok(envelope)
    }

    /// Fail-closed structural validation (algorithm pinning, base64, epoch).
    pub fn validate(&self) -> Result<(), MlsInteropError> {
        if self.algorithm != MLS_ALGORITHM {
            return Err(MlsInteropError::UnsupportedAlgorithm(self.algorithm.clone()));
        }
        if self.group_id.is_empty() {
            return Err(MlsInteropError::EmptyField("group_id"));
        }
        if self.sender_user_id.is_empty() {
            return Err(MlsInteropError::EmptyField("sender_user_id"));
        }
        if self.sender_device_id.is_empty() {
            return Err(MlsInteropError::EmptyField("sender_device_id"));
        }
        if self.payload.is_empty() {
            return Err(MlsInteropError::EmptyField("payload"));
        }
        let group = STANDARD.decode(&self.group_id).map_err(|_| MlsInteropError::InvalidBase64("group_id"))?;
        if group.is_empty() {
            return Err(MlsInteropError::EmptyField("group_id"));
        }
        let payload = STANDARD.decode(&self.payload).map_err(|_| MlsInteropError::InvalidBase64("payload"))?;
        if payload.is_empty() {
            return Err(MlsInteropError::EmptyField("payload"));
        }
        if self.kind.requires_epoch() && self.epoch == 0 {
            return Err(MlsInteropError::InvalidEpoch { kind: self.kind, epoch: self.epoch });
        }
        Ok(())
    }

    /// Whether this envelope is routed to-device rather than the room timeline.
    pub fn is_to_device(&self) -> bool {
        self.kind.is_to_device()
    }
}

/// Device-level encryption capabilities advertised via `/keys/upload` or
/// capability exchange.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCapabilities {
    /// Matrix user ID.
    pub user_id: String,
    /// Matrix device ID.
    pub device_id: String,
    /// Supported encryption algorithms.
    pub algorithms: Vec<String>,
}

impl DeviceCapabilities {
    /// Whether the device advertises MLS support.
    pub fn supports_mls(&self) -> bool {
        self.algorithms.iter().any(|algorithm| algorithm == MLS_ALGORITHM)
    }
}

/// Room encryption rollout state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MlsMigrationState {
    /// Legacy Megolm/Olm only.
    LegacyMegolm,
    /// Migration announced; legacy devices receive a deprecation warning.
    Announcing {
        /// Deadline (ms) by which legacy devices must upgrade.
        grace_deadline_ms: i64,
    },
    /// MLS active; legacy encrypted events are rejected.
    Active {
        /// Current MLS group epoch.
        epoch: u64,
    },
    /// Rolled back to legacy encryption with a recorded reason.
    RolledBack {
        /// Operator/client visible rollback reason.
        reason: String,
    },
}

/// Migration state machine event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MlsMigrationEvent {
    /// Announce the upcoming MLS migration.
    Announce {
        /// Grace deadline in milliseconds.
        grace_deadline_ms: i64,
    },
    /// Activate MLS after verifying every known device supports it.
    Activate,
    /// Record an MLS epoch advance (commit) observed in the room.
    RecordEpoch {
        /// New group epoch.
        epoch: u64,
    },
    /// Roll back to legacy encryption.
    Rollback {
        /// Reason for rollback.
        reason: String,
    },
}

/// Outcome of an encrypted-event policy check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncryptionDecision {
    /// MLS message accepted.
    AllowedMls,
    /// Legacy message accepted during the announcement grace window.
    AllowedLegacyWithWarning,
    /// Legacy message accepted in legacy/rolled-back state.
    AllowedLegacy,
}

/// Result of a successful state transition, including devices needing upgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionOutcome {
    /// New state.
    pub state: MlsMigrationState,
    /// Legacy devices that still need to upgrade (empty when all capable).
    pub legacy_devices: Vec<String>,
}

/// Per-room MLS migration state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomMlsMigration {
    state: MlsMigrationState,
    latest_epoch: u64,
    activated_epoch: u64,
}

impl Default for RoomMlsMigration {
    fn default() -> Self {
        Self::new()
    }
}

impl RoomMlsMigration {
    /// Start in legacy Megolm state.
    pub fn new() -> Self {
        Self { state: MlsMigrationState::LegacyMegolm, latest_epoch: 0, activated_epoch: 0 }
    }

    /// Current state.
    pub fn state(&self) -> &MlsMigrationState {
        &self.state
    }

    /// Current MLS epoch (0 before activation).
    pub fn current_epoch(&self) -> u64 {
        self.latest_epoch
    }

    /// Apply a migration event, enforcing all capability gates.
    pub fn apply(
        &mut self,
        event: MlsMigrationEvent,
        devices: &[DeviceCapabilities],
    ) -> Result<TransitionOutcome, MlsInteropError> {
        match (self.state.clone(), event) {
            (
                MlsMigrationState::LegacyMegolm | MlsMigrationState::RolledBack { .. },
                MlsMigrationEvent::Announce { grace_deadline_ms },
            ) => {
                if grace_deadline_ms <= 0 {
                    return Err(MlsInteropError::InvalidGracePeriod);
                }
                let legacy = legacy_devices(devices);
                self.state = MlsMigrationState::Announcing { grace_deadline_ms };
                Ok(TransitionOutcome { state: self.state.clone(), legacy_devices: legacy })
            }
            (MlsMigrationState::Announcing { .. }, MlsMigrationEvent::Activate) => {
                let legacy = legacy_devices(devices);
                if !legacy.is_empty() {
                    return Err(MlsInteropError::MigrationBlockedByLegacyClients { legacy_devices: legacy });
                }
                self.latest_epoch = 1;
                self.activated_epoch = 1;
                self.state = MlsMigrationState::Active { epoch: self.latest_epoch };
                Ok(TransitionOutcome { state: self.state.clone(), legacy_devices: Vec::new() })
            }
            (MlsMigrationState::Active { epoch }, MlsMigrationEvent::RecordEpoch { epoch: next }) => {
                let expected = epoch + MAX_EPOCH_GAP;
                if next != expected {
                    return Err(MlsInteropError::UnexpectedEpoch {
                        group_id: String::from("<room>"),
                        expected,
                        actual: next,
                    });
                }
                self.latest_epoch = next;
                self.state = MlsMigrationState::Active { epoch: next };
                Ok(TransitionOutcome { state: self.state.clone(), legacy_devices: Vec::new() })
            }
            (
                MlsMigrationState::Announcing { .. } | MlsMigrationState::Active { .. },
                MlsMigrationEvent::Rollback { reason },
            ) => {
                if reason.trim().is_empty() {
                    return Err(MlsInteropError::EmptyField("reason"));
                }
                if matches!(self.state, MlsMigrationState::Active { .. }) && self.latest_epoch != self.activated_epoch {
                    return Err(MlsInteropError::RollbackUnsafe { current_epoch: self.latest_epoch });
                }
                self.state = MlsMigrationState::RolledBack { reason };
                Ok(TransitionOutcome { state: self.state.clone(), legacy_devices: legacy_devices(devices) })
            }
            (state, event) => {
                Err(MlsInteropError::InvalidTransition { from: state_name(&state), event: event_name(&event) })
            }
        }
    }

    /// Enforce which encryption algorithm a device may use in the current state.
    pub fn check_encrypted_event(
        &self,
        algorithm: &str,
        sender: &DeviceCapabilities,
    ) -> Result<EncryptionDecision, MlsInteropError> {
        match (&self.state, algorithm) {
            (MlsMigrationState::LegacyMegolm | MlsMigrationState::RolledBack { .. }, MLS_ALGORITHM) => {
                if matches!(self.state, MlsMigrationState::RolledBack { .. }) {
                    Err(MlsInteropError::MlsRolledBack)
                } else {
                    Err(MlsInteropError::MlsNotEnabled)
                }
            }
            (
                MlsMigrationState::LegacyMegolm | MlsMigrationState::RolledBack { .. },
                LEGACY_OLM_ALGORITHM | LEGACY_MEGOLM_ALGORITHM,
            ) => Ok(EncryptionDecision::AllowedLegacy),
            (MlsMigrationState::LegacyMegolm | MlsMigrationState::RolledBack { .. }, other) => {
                Err(MlsInteropError::UnsupportedAlgorithm(other.to_string()))
            }
            (MlsMigrationState::Announcing { .. }, MLS_ALGORITHM) => {
                if sender.supports_mls() {
                    Ok(EncryptionDecision::AllowedMls)
                } else {
                    Err(MlsInteropError::DeviceNotCapable {
                        user_id: sender.user_id.clone(),
                        device_id: sender.device_id.clone(),
                        algorithm: MLS_ALGORITHM.to_string(),
                    })
                }
            }
            (MlsMigrationState::Announcing { .. }, LEGACY_OLM_ALGORITHM | LEGACY_MEGOLM_ALGORITHM) => {
                Ok(EncryptionDecision::AllowedLegacyWithWarning)
            }
            (MlsMigrationState::Announcing { .. }, other) => {
                Err(MlsInteropError::UnsupportedAlgorithm(other.to_string()))
            }
            (MlsMigrationState::Active { .. }, MLS_ALGORITHM) => {
                if sender.supports_mls() {
                    Ok(EncryptionDecision::AllowedMls)
                } else {
                    Err(MlsInteropError::DeviceNotCapable {
                        user_id: sender.user_id.clone(),
                        device_id: sender.device_id.clone(),
                        algorithm: MLS_ALGORITHM.to_string(),
                    })
                }
            }
            (MlsMigrationState::Active { .. }, LEGACY_OLM_ALGORITHM | LEGACY_MEGOLM_ALGORITHM) => {
                Err(MlsInteropError::LegacyClientRejected {
                    user_id: sender.user_id.clone(),
                    device_id: sender.device_id.clone(),
                    algorithm: algorithm.to_string(),
                })
            }
            (MlsMigrationState::Active { .. }, other) => Err(MlsInteropError::UnsupportedAlgorithm(other.to_string())),
        }
    }
}

fn legacy_devices(devices: &[DeviceCapabilities]) -> Vec<String> {
    devices
        .iter()
        .filter(|device| !device.supports_mls())
        .map(|device| format!("{}:{}", device.user_id, device.device_id))
        .collect()
}

fn state_name(state: &MlsMigrationState) -> &'static str {
    match state {
        MlsMigrationState::LegacyMegolm => "legacy_megolm",
        MlsMigrationState::Announcing { .. } => "announcing",
        MlsMigrationState::Active { .. } => "active",
        MlsMigrationState::RolledBack { .. } => "rolled_back",
    }
}

fn event_name(event: &MlsMigrationEvent) -> &'static str {
    match event {
        MlsMigrationEvent::Announce { .. } => "announce",
        MlsMigrationEvent::Activate => "activate",
        MlsMigrationEvent::RecordEpoch { .. } => "record_epoch",
        MlsMigrationEvent::Rollback { .. } => "rollback",
    }
}

/// Per-group delivery state used by tests and clients to enforce epoch
/// ordering, reject replays and stage offline to-device delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MlsGroupInteropState {
    group_id: String,
    epoch: u64,
    applied_commits: BTreeMap<u64, String>,
}

impl MlsGroupInteropState {
    /// Create state for a freshly joined group at `epoch`.
    pub fn new(group_id: &str, epoch: u64) -> Self {
        Self { group_id: group_id.to_string(), epoch, applied_commits: BTreeMap::new() }
    }

    /// Current epoch.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Accept a group message: application messages must match the current
    /// epoch; commits/proposals must be exactly `current + 1` and are applied
    /// once. Duplicate deliveries are rejected.
    pub fn accept(&mut self, envelope: &MlsOverMatrixEnvelope) -> Result<(), MlsInteropError> {
        envelope.validate()?;
        if envelope.group_id != self.group_id {
            return Err(MlsInteropError::WrongGroup {
                expected: self.group_id.clone(),
                actual: envelope.group_id.clone(),
            });
        }
        if self.applied_commits.values().any(|payload| payload == &envelope.payload) {
            return Err(MlsInteropError::DuplicateDelivery { group_id: self.group_id.clone(), epoch: envelope.epoch });
        }
        match envelope.kind {
            MlsMessageKind::PrivateMessage | MlsMessageKind::PublicMessage => {
                if envelope.epoch == self.epoch {
                    Ok(())
                } else if envelope.epoch == self.epoch + 1 {
                    // Epoch-advancing commit: apply once and advance the group epoch.
                    self.applied_commits.insert(envelope.epoch, envelope.payload.clone());
                    self.epoch = envelope.epoch;
                    Ok(())
                } else {
                    Err(MlsInteropError::UnexpectedEpoch {
                        group_id: self.group_id.clone(),
                        expected: self.epoch,
                        actual: envelope.epoch,
                    })
                }
            }
            MlsMessageKind::Welcome | MlsMessageKind::GroupInfo | MlsMessageKind::KeyPackage => {
                Err(MlsInteropError::InvalidEpoch { kind: envelope.kind, epoch: envelope.epoch })
            }
        }
    }
}

/// Offline to-device queue model (Matrix `to_device` delivery semantics):
/// messages for an offline device are queued and delivered once on reconnect.
#[derive(Debug, Default)]
pub struct ToDeviceQueue {
    pending: BTreeMap<String, VecDeque<MlsOverMatrixEnvelope>>,
}

impl ToDeviceQueue {
    /// Queue a to-device envelope for a device.
    pub fn enqueue(&mut self, target_device: &str, envelope: MlsOverMatrixEnvelope) -> Result<(), MlsInteropError> {
        if !envelope.is_to_device() {
            return Err(MlsInteropError::UnsupportedAlgorithm("not a to-device MLS message".to_string()));
        }
        envelope.validate()?;
        self.pending.entry(target_device.to_string()).or_default().push_back(envelope);
        Ok(())
    }

    /// Deliver all queued envelopes in order when the device reconnects.
    pub fn deliver(&mut self, target_device: &str) -> Vec<MlsOverMatrixEnvelope> {
        self.pending.remove(target_device).map_or_else(Vec::new, |queue| queue.into_iter().collect())
    }

    /// Number of pending envelopes for a device.
    pub fn pending_count(&self, target_device: &str) -> usize {
        self.pending.get(target_device).map_or(0, VecDeque::len)
    }
}

#[cfg(test)]
#[path = "mls_over_matrix/tests.rs"]
mod tests;
