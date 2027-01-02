use super::*;

fn mls_device(user: &str, device: &str) -> DeviceCapabilities {
    DeviceCapabilities {
        user_id: user.to_string(),
        device_id: device.to_string(),
        algorithms: vec![MLS_ALGORITHM.to_string(), LEGACY_MEGOLM_ALGORITHM.to_string()],
    }
}

fn legacy_device(user: &str, device: &str) -> DeviceCapabilities {
    DeviceCapabilities {
        user_id: user.to_string(),
        device_id: device.to_string(),
        algorithms: vec![LEGACY_MEGOLM_ALGORITHM.to_string()],
    }
}

#[test]
fn envelope_validates_and_pins_algorithm() {
    let envelope = MlsOverMatrixEnvelope::new(
        MlsMessageKind::PrivateMessage,
        b"group-1",
        1,
        "@alice:example.org",
        "ALICE1",
        b"opaque-msl-message",
    )
    .unwrap();
    assert!(!envelope.is_to_device());
    let json = serde_json::to_value(&envelope).unwrap();
    assert_eq!(json["algorithm"], MLS_ALGORITHM);

    let mut classical = envelope.clone();
    classical.algorithm = LEGACY_MEGOLM_ALGORITHM.to_string();
    assert!(matches!(classical.validate(), Err(MlsInteropError::UnsupportedAlgorithm(_))));

    // Missing PQ/MLS payload or invalid base64 fails closed.
    let mut bad_payload = envelope.clone();
    bad_payload.payload = "not-base64!!".to_string();
    assert!(matches!(bad_payload.validate(), Err(MlsInteropError::InvalidBase64("payload"))));
    let mut zero_epoch = envelope;
    zero_epoch.epoch = 0;
    assert!(matches!(zero_epoch.validate(), Err(MlsInteropError::InvalidEpoch { .. })));
}

#[test]
fn migration_blocks_until_all_devices_upgrade_and_rejects_legacy_clients() {
    let alice = mls_device("@alice:example.org", "ALICE1");
    let bob_legacy = legacy_device("@bob:example.org", "BOB1");
    let bob_mls = mls_device("@bob:example.org", "BOB2");
    let mut room = RoomMlsMigration::new();

    // Cannot activate from legacy without announcing.
    assert!(matches!(
        room.apply(MlsMigrationEvent::Activate, std::slice::from_ref(&alice)),
        Err(MlsInteropError::InvalidTransition { .. })
    ));
    // MLS events rejected before announcement.
    assert_eq!(room.check_encrypted_event(MLS_ALGORITHM, &alice), Err(MlsInteropError::MlsNotEnabled));

    let outcome = room
        .apply(MlsMigrationEvent::Announce { grace_deadline_ms: 10_000 }, &[alice.clone(), bob_legacy.clone()])
        .unwrap();
    assert_eq!(outcome.legacy_devices, vec!["@bob:example.org:BOB1".to_string()]);

    // During grace, legacy devices still work but get a warning; MLS works for capable devices.
    assert_eq!(
        room.check_encrypted_event(LEGACY_MEGOLM_ALGORITHM, &bob_legacy).unwrap(),
        EncryptionDecision::AllowedLegacyWithWarning
    );
    assert_eq!(
        room.check_encrypted_event(MLS_ALGORITHM, &bob_legacy),
        Err(MlsInteropError::DeviceNotCapable {
            user_id: "@bob:example.org".to_string(),
            device_id: "BOB1".to_string(),
            algorithm: MLS_ALGORITHM.to_string(),
        })
    );

    // Activation blocked while BOB1 lacks MLS.
    assert!(matches!(
        room.apply(MlsMigrationEvent::Activate, &[alice.clone(), bob_legacy.clone()]),
        Err(MlsInteropError::MigrationBlockedByLegacyClients { .. })
    ));
    assert!(matches!(room.state(), MlsMigrationState::Announcing { .. }));

    // After Bob's legacy device is removed and MLS device present, activation succeeds.
    let outcome = room.apply(MlsMigrationEvent::Activate, &[alice.clone(), bob_mls.clone()]).unwrap();
    assert_eq!(outcome.state, MlsMigrationState::Active { epoch: 1 });

    // Active: legacy client send is rejected; MLS accepted.
    assert!(matches!(
        room.check_encrypted_event(LEGACY_MEGOLM_ALGORITHM, &bob_legacy),
        Err(MlsInteropError::LegacyClientRejected { ref user_id, ref device_id, .. })
            if user_id == "@bob:example.org" && device_id == "BOB1"
    ));
    assert_eq!(room.check_encrypted_event(MLS_ALGORITHM, &bob_mls), Ok(EncryptionDecision::AllowedMls));
}

#[test]
fn rollback_is_safe_only_before_epoch_advances_and_can_reannounce() {
    let alice = mls_device("@alice:example.org", "ALICE1");
    let mut room = RoomMlsMigration::new();
    room.apply(MlsMigrationEvent::Announce { grace_deadline_ms: 5_000 }, std::slice::from_ref(&alice)).unwrap();
    room.apply(MlsMigrationEvent::Activate, std::slice::from_ref(&alice)).unwrap();

    // Epoch advances -> rollback must fail closed.
    room.apply(MlsMigrationEvent::RecordEpoch { epoch: 2 }, std::slice::from_ref(&alice)).unwrap();
    assert_eq!(
        room.apply(MlsMigrationEvent::Rollback { reason: "incident".to_string() }, std::slice::from_ref(&alice)),
        Err(MlsInteropError::RollbackUnsafe { current_epoch: 2 })
    );
    assert!(matches!(room.state(), MlsMigrationState::Active { epoch: 2 }));

    // Fresh room rollback before any commit is allowed.
    let mut fresh = RoomMlsMigration::new();
    fresh.apply(MlsMigrationEvent::Announce { grace_deadline_ms: 5_000 }, std::slice::from_ref(&alice)).unwrap();
    fresh.apply(MlsMigrationEvent::Activate, std::slice::from_ref(&alice)).unwrap();
    let outcome = fresh
        .apply(MlsMigrationEvent::Rollback { reason: "client regression".to_string() }, std::slice::from_ref(&alice))
        .unwrap();
    assert_eq!(outcome.state, MlsMigrationState::RolledBack { reason: "client regression".to_string() });
    // After rollback MLS is rejected and legacy is accepted again.
    assert_eq!(fresh.check_encrypted_event(MLS_ALGORITHM, &alice), Err(MlsInteropError::MlsRolledBack));
    assert_eq!(fresh.check_encrypted_event(LEGACY_MEGOLM_ALGORITHM, &alice), Ok(EncryptionDecision::AllowedLegacy));
    // Re-announce after rollback works.
    assert!(fresh.apply(MlsMigrationEvent::Announce { grace_deadline_ms: 1 }, &[alice]).is_ok());
}

#[test]
fn epoch_ordering_rejects_replay_and_out_of_order() {
    let mut group = MlsGroupInteropState::new("Z3JvdXAtMQ==", 1);
    let app = MlsOverMatrixEnvelope::new(
        MlsMessageKind::PrivateMessage,
        b"group-1",
        1,
        "@alice:example.org",
        "ALICE1",
        b"application",
    )
    .unwrap();
    group.accept(&app).unwrap();
    // Duplicate delivery of an already-applied commit is rejected.
    let commit = MlsOverMatrixEnvelope::new(
        MlsMessageKind::PublicMessage,
        b"group-1",
        2,
        "@alice:example.org",
        "ALICE1",
        b"COMMIT-epoch-2",
    )
    .unwrap();
    group.accept(&commit).unwrap();
    assert_eq!(group.epoch(), 2);
    assert_eq!(
        group.accept(&commit),
        Err(MlsInteropError::DuplicateDelivery { group_id: "Z3JvdXAtMQ==".to_string(), epoch: 2 })
    );

    // Stale epoch application message is rejected.
    assert!(matches!(group.accept(&app), Err(MlsInteropError::UnexpectedEpoch { expected: 2, actual: 1, .. })));

    // Skipping an epoch (2 -> 4) is rejected.
    let skipped = MlsOverMatrixEnvelope::new(
        MlsMessageKind::PrivateMessage,
        b"group-1",
        4,
        "@alice:example.org",
        "ALICE1",
        b"future",
    )
    .unwrap();
    assert!(matches!(group.accept(&skipped), Err(MlsInteropError::UnexpectedEpoch { expected: 2, actual: 4, .. })));
}

#[test]
fn offline_device_receives_queued_welcome_and_commits_in_order() {
    let welcome = MlsOverMatrixEnvelope::new(
        MlsMessageKind::Welcome,
        b"group-1",
        1,
        "@alice:example.org",
        "ALICE1",
        b"welcome-bytes",
    )
    .unwrap();
    let commit = MlsOverMatrixEnvelope::new(
        MlsMessageKind::GroupInfo,
        b"group-1",
        1,
        "@alice:example.org",
        "ALICE1",
        b"group-info-bytes",
    )
    .unwrap();
    let mut queue = ToDeviceQueue::default();
    queue.enqueue("BOB1", welcome.clone()).unwrap();
    queue.enqueue("BOB1", commit.clone()).unwrap();
    assert_eq!(queue.pending_count("BOB1"), 2);

    // Timeline envelope must not be accepted by the to-device queue.
    let timeline = MlsOverMatrixEnvelope::new(
        MlsMessageKind::PrivateMessage,
        b"group-1",
        1,
        "@alice:example.org",
        "ALICE1",
        b"app",
    )
    .unwrap();
    assert!(queue.enqueue("BOB1", timeline).is_err());

    let delivered = queue.deliver("BOB1");
    assert_eq!(delivered, vec![welcome, commit]);
    assert_eq!(queue.pending_count("BOB1"), 0);
}

#[test]
fn legacy_client_cannot_process_mls_envelope() {
    // Old clients only know Olm/Megolm; meeting an `m.mls.v1` event must
    // fail closed rather than discard or misinterpret it.
    let legacy = legacy_device("@bob:example.org", "BOB1");
    let envelope = MlsOverMatrixEnvelope::new(
        MlsMessageKind::PrivateMessage,
        b"group-1",
        1,
        "@alice:example.org",
        "ALICE1",
        b"ciphertext",
    )
    .unwrap();
    let legacy_supports = legacy.algorithms.iter().any(|a| a == &envelope.algorithm);
    assert!(!legacy_supports, "legacy client must not claim MLS support");
    assert_eq!(
        RoomMlsMigration::new().check_encrypted_event(&envelope.algorithm, &legacy),
        Err(MlsInteropError::MlsNotEnabled)
    );
}
