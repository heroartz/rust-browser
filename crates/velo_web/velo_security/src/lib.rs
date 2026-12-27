//! `velo-security` — Same-Origin Policy (SOP), registrable Site Keys (eTLD+1),
//! COOP/COEP/CORP isolation headers, Mixed Content, W3C Subresource Integrity (SRI),
//! Site Isolation (`OriginLock` + `SiteIsolationManager`), Windows Sandbox
//! (`Win32JobObject`, `RestrictedTokenHandle`, AppContainer probe), and Validated IPC
//! (`SharedMemRingBuffer` + `NamedPipeEndpoint`).

pub mod ipc;
pub mod isolation;
pub mod policy;
pub mod win32_sandbox;

#[cfg(windows)]
pub use ipc::NamedPipeEndpoint;
pub use ipc::{
    DEFAULT_MAX_IPC_PAYLOAD_BYTES, IPC_FRAME_MAGIC, IPC_HEADER_BYTES, IPC_PROTOCOL_VERSION,
    IpcBrokerAction, IpcError, IpcFrame, IpcMessageType, SharedMemRingBuffer, decode_ipc_frame,
    encode_ipc_frame, validate_broker_packet, validate_ipc_header,
};
pub use isolation::{
    OriginLock, RendererAssignment, RendererProcessId, RendererSlot, SiteIsolationManager,
};
pub use policy::{
    BrowsingContextDecision, CoepPolicy, CoopPolicy, CorpPolicy, MixedContentDecision,
    MixedContentKind, PolicyViolation, SecurityOrigin, SiteKey, SriError, check_corp_and_coep,
    check_mixed_content, check_same_origin, compute_sri_sha256, compute_sri_sha384,
    compute_sri_sha512, evaluate_coop_coep_navigation, is_cross_origin_isolated,
    registrable_domain, verify_sri,
};
pub use win32_sandbox::{
    AppContainerProbe, JobAccounting, RendererSandbox, SandboxError, SandboxLimits,
    SandboxSecurityLevel, probe_appcontainer_support,
};
#[cfg(windows)]
pub use win32_sandbox::{RestrictedTokenHandle, Win32JobObject};

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use velo_net::ParsedUrl;

    #[test]
    fn sop_site_keys_and_site_isolation_origin_lock_enforce_strict_boundaries() {
        let app_a = SecurityOrigin::from_url_str("https://app.example.co.uk/home").expect("a");
        let api_a = SecurityOrigin::from_url_str("https://api.example.co.uk/v1").expect("api");
        let bank_b = SecurityOrigin::from_url_str("https://login.bank.com.tr/auth").expect("b");
        let opaque = SecurityOrigin::opaque(42);

        // eTLD+1 registrable domain extraction
        assert_eq!(registrable_domain("app.example.co.uk"), "example.co.uk");
        assert_eq!(registrable_domain("login.bank.com.tr"), "bank.com.tr");
        assert_eq!(registrable_domain("127.0.0.1"), "127.0.0.1");
        assert!(app_a.is_same_site(&api_a));
        assert!(!app_a.is_same_origin(&api_a));
        assert!(check_same_origin(&app_a, &api_a).is_err());
        assert!(check_same_origin(&app_a, &app_a).is_ok());

        // Site Isolation allocates distinct renderers per site & rejects cross-origin spoofing
        let mut mgr = SiteIsolationManager::new();
        let r_a = mgr.assign_for_navigation(
            None,
            None,
            &app_a,
            CoopPolicy::UnsafeNone,
            CoepPolicy::UnsafeNone,
        );
        let r_api = mgr.assign_for_navigation(
            Some(r_a.renderer_id),
            Some(&app_a),
            &api_a,
            CoopPolicy::UnsafeNone,
            CoepPolicy::UnsafeNone,
        );
        let r_b = mgr.assign_for_navigation(
            Some(r_a.renderer_id),
            Some(&app_a),
            &bank_b,
            CoopPolicy::UnsafeNone,
            CoepPolicy::UnsafeNone,
        );

        assert!(r_a.spawned_new_process);
        assert_eq!(r_a.renderer_id, r_api.renderer_id); // same site (`https://example.co.uk`)
        assert_ne!(r_a.renderer_id, r_b.renderer_id); // cross site gets isolated renderer
        assert!(mgr.verify_renderer_access(r_a.renderer_id, &app_a).is_ok());
        assert!(
            mgr.verify_renderer_access(r_a.renderer_id, &bank_b)
                .is_err()
        );
        assert!(
            mgr.verify_renderer_access(r_b.renderer_id, &opaque)
                .is_err()
        );
    }

    #[test]
    fn coop_coep_corp_and_mixed_content_decisions_follow_isolation_rules() {
        let origin_a = SecurityOrigin::from_url_str("https://app.velo.test/").expect("a");
        let origin_cdn = SecurityOrigin::from_url_str("https://cdn.other.test/").expect("cdn");

        // Navigating from normal page to COOP:same-origin + COEP:require-corp swaps group + process
        let mut mgr = SiteIsolationManager::new();
        let normal = mgr.assign_for_navigation(
            None,
            None,
            &origin_a,
            CoopPolicy::UnsafeNone,
            CoepPolicy::UnsafeNone,
        );
        let isolated = mgr.assign_for_navigation(
            Some(normal.renderer_id),
            Some(&origin_a),
            &origin_a,
            CoopPolicy::SameOrigin,
            CoepPolicy::RequireCorp,
        );
        assert!(isolated.swap_browsing_context_group);
        assert!(isolated.clear_opener);
        assert!(isolated.cross_origin_isolated);
        assert!(isolated.spawned_new_process);
        assert_ne!(normal.renderer_id, isolated.renderer_id);
        // ExactOrigin lock blocks even same-site subdomain on cross-origin isolated renderer!
        let sub_a = SecurityOrigin::from_url_str("https://sub.velo.test/").expect("sub");
        assert!(
            mgr.verify_renderer_access(isolated.renderer_id, &sub_a)
                .is_err()
        );

        // CORP + COEP enforcement
        assert!(
            check_corp_and_coep(
                &origin_a,
                &origin_cdn,
                Some(CorpPolicy::SameOrigin),
                CoepPolicy::UnsafeNone,
                false,
            )
            .is_err()
        );
        assert!(
            check_corp_and_coep(&origin_a, &origin_cdn, None, CoepPolicy::RequireCorp, false,)
                .is_err()
        );
        assert!(
            check_corp_and_coep(
                &origin_a,
                &origin_cdn,
                Some(CorpPolicy::CrossOrigin),
                CoepPolicy::RequireCorp,
                false,
            )
            .is_ok()
        );

        // Mixed Content: active HTTP blocked on HTTPS page; passive image upgraded; localhost allowed
        let http_script = ParsedUrl::parse("http://evil.test/a.js").expect("url");
        let http_local = ParsedUrl::parse("http://127.0.0.1:8080/dev.js").expect("local");
        assert_eq!(
            check_mixed_content(&origin_a, &http_script, MixedContentKind::BlockableActive),
            MixedContentDecision::Block
        );
        assert_eq!(
            check_mixed_content(
                &origin_a,
                &http_script,
                MixedContentKind::OptionallyBlockable
            ),
            MixedContentDecision::UpgradeToHttps
        );
        assert_eq!(
            check_mixed_content(&origin_a, &http_local, MixedContentKind::BlockableActive),
            MixedContentDecision::Allow
        );
    }

    #[test]
    fn sri_verifies_sha256_sha384_sha512_and_enforces_strongest_algorithm() {
        let script = b"console.log('velo-sri-verified');";
        let h256 = compute_sri_sha256(script);
        let h384 = compute_sri_sha384(script);
        let h512 = compute_sri_sha512(script);

        assert!(verify_sri(&h256, script).is_ok());
        assert!(verify_sri(&h384, script).is_ok());
        assert!(verify_sri(&h512, script).is_ok());
        assert!(verify_sri(&format!("{h256}?ct=application/javascript"), script).is_ok());

        // Tampered payload rejected
        assert!(verify_sri(&h256, b"console.log('tampered');").is_err());

        // Strongest algorithm precedence: valid sha256 + bad sha512 MUST fail (W3C SRI)
        let bad_512 = compute_sri_sha512(b"different");
        let mixed = format!("{h256} {bad_512}");
        assert_eq!(
            verify_sri(&mixed, script),
            Err(SriError::DigestMismatch {
                algorithm: "sha512"
            })
        );
    }

    #[test]
    fn win32_sandbox_enforces_job_object_limits_and_cleans_up_child_on_drop() {
        let limits = SandboxLimits {
            memory_limit_bytes: 256 * 1024 * 1024,
            max_active_processes: 1,
            kill_on_job_close: true,
            disable_ui_access: true,
        };
        let sandbox =
            RendererSandbox::with_limits("https://isolated.velo.test", limits).expect("sandbox");
        assert_eq!(sandbox.site_origin(), "https://isolated.velo.test");
        assert_eq!(sandbox.limits(), limits);

        #[cfg(windows)]
        {
            assert!(sandbox.has_restricted_token());
            assert!(matches!(
                sandbox.security_level(),
                SandboxSecurityLevel::AppContainerAndJob
                    | SandboxSecurityLevel::RestrictedTokenAndJob
            ));
            let acct_before = sandbox.query_accounting().expect("accounting before");
            assert_eq!(acct_before.active_processes, 0);

            // Spawn `ping.exe` directly as the single permitted process inside the Job Object
            // (so `max_active_processes = 1` allows it without spawning a sub-shell) and verify
            // dropping the sandbox terminates it immediately via `KILL_ON_JOB_CLOSE` (< 2s vs 30s)!
            let started = std::time::Instant::now();
            let mut child = sandbox
                .spawn_child_in_job("ping.exe", &["-n", "30", "127.0.0.1"])
                .expect("spawn child in job");
            let acct_live = sandbox.query_accounting().expect("accounting live");
            assert_eq!(acct_live.active_processes, 1);

            drop(sandbox);
            let _status = child.wait().expect("child exited when job closed");
            assert!(
                started.elapsed() < std::time::Duration::from_secs(5),
                "expected KILL_ON_JOB_CLOSE to terminate 30s child immediately"
            );

            // Also verify explicit `terminate_all(42)` propagates exact exit code
            let sb2 = RendererSandbox::with_limits("https://kill.velo.test", limits).expect("sb2");
            let mut child2 = sb2
                .spawn_child_in_job("ping.exe", &["-n", "30", "127.0.0.1"])
                .expect("spawn child2");
            sb2.terminate_all(42).expect("terminate job");
            let status2 = child2.wait().expect("wait child2");
            assert_eq!(status2.code(), Some(42));
        }
    }

    #[test]
    fn ipc_ring_buffer_named_pipe_and_broker_kill_policy_reject_malformed_or_oversized_frames() {
        let mut mgr = SiteIsolationManager::new();
        let origin_a = SecurityOrigin::from_url_str("https://a.velo.test/").expect("a");
        let origin_evil = SecurityOrigin::from_url_str("https://evil.other.test/").expect("evil");
        let assigned = mgr.assign_for_navigation(
            None,
            None,
            &origin_a,
            CoopPolicy::UnsafeNone,
            CoepPolicy::UnsafeNone,
        );
        let rid = assigned.renderer_id;

        // 1. Valid frame roundtrip over Windows shared-memory ring buffer
        #[cfg(windows)]
        let mut ring = SharedMemRingBuffer::new_win32_shared(256, 128).expect("win32 shared ring");
        #[cfg(not(windows))]
        let mut ring = SharedMemRingBuffer::new_in_memory(256, 128);

        let good_frame = IpcFrame {
            msg_type: IpcMessageType::Navigate,
            sender_renderer_id: rid.0 as u32,
            payload: b"https://a.velo.test/page".to_vec(),
        };
        ring.push_frame(&good_frame).expect("push valid");
        assert_eq!(
            ring.pop_frame().expect("pop valid"),
            Some(good_frame.clone())
        );

        // 2. Oversized frame rejected before allocation
        let too_big = IpcFrame {
            msg_type: IpcMessageType::FrameReady,
            sender_renderer_id: rid.0 as u32,
            payload: vec![0xAA; 512],
        };
        assert!(matches!(
            ring.push_frame(&too_big),
            Err(IpcError::PayloadTooLarge { len: 512, max: 128 })
        ));

        // 3. Corrupted magic injected into ring buffer is rejected cleanly
        let mut corrupt = encode_ipc_frame(&good_frame, 128).expect("encode");
        corrupt[0] = b'X';
        ring.push_raw_bytes(&corrupt).expect("inject raw");
        assert_eq!(ring.pop_frame(), Err(IpcError::InvalidMagic));

        // 4. Broker kill policy terminates renderer on spoofed OriginLock or oversized wire packet
        let raw_good = encode_ipc_frame(&good_frame, 128).expect("encode");
        assert_eq!(
            validate_broker_packet(&mut mgr, rid, &raw_good, 128, Some(&origin_a)),
            IpcBrokerAction::Accept(good_frame)
        );
        assert!(mgr.get(rid).expect("slot").alive);

        // Claiming cross-site `origin_evil` from renderer locked to `velo.test` triggers immediate termination!
        let spoof_action =
            validate_broker_packet(&mut mgr, rid, &raw_good, 128, Some(&origin_evil));
        assert!(matches!(
            spoof_action,
            IpcBrokerAction::TerminateRenderer { renderer_id, .. } if renderer_id == rid
        ));
        assert!(!mgr.get(rid).expect("slot").alive);

        // 5. Real Windows Named Pipe roundtrip + oversized header rejection
        #[cfg(windows)]
        {
            let suffix = format!("velo_sec_test_{}", std::process::id());
            let server = NamedPipeEndpoint::create_server(&suffix, 64).expect("pipe server");
            let suffix_c = suffix.clone();
            let client_thread = std::thread::spawn(move || {
                let client = NamedPipeEndpoint::connect_client(&suffix_c, 64).expect("pipe client");
                client
                    .send_frame(&IpcFrame {
                        msg_type: IpcMessageType::Heartbeat,
                        sender_renderer_id: 7,
                        payload: b"ping".to_vec(),
                    })
                    .expect("send valid");
                // Send raw frame claiming 99999 bytes (exceeds 64-byte cap)
                let mut bogus = [0_u8; IPC_HEADER_BYTES];
                bogus[0..4].copy_from_slice(&IPC_FRAME_MAGIC);
                bogus[4..6].copy_from_slice(&IPC_PROTOCOL_VERSION.to_le_bytes());
                bogus[6..8].copy_from_slice(&(IpcMessageType::ConsoleLog as u16).to_le_bytes());
                bogus[8..12].copy_from_slice(&7_u32.to_le_bytes());
                bogus[12..16].copy_from_slice(&99_999_u32.to_le_bytes());
                client.write_all_raw(&bogus).expect("send bogus header");
            });

            server.accept_client().expect("accept");
            let msg = server.recv_frame().expect("recv heartbeat");
            assert_eq!(msg.msg_type, IpcMessageType::Heartbeat);
            assert_eq!(msg.payload, b"ping");

            assert!(matches!(
                server.recv_frame(),
                Err(IpcError::PayloadTooLarge {
                    len: 99_999,
                    max: 64
                })
            ));
            client_thread.join().expect("client join");
        }
    }
}
