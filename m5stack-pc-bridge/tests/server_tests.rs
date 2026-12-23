use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use m5stack_pc_bridge::{
    app_config::AgentConfig,
    audit_log,
    power::{PowerAction, accepted_sleep_result},
    server::{PowerExecutor, router, router_with_power},
};
use serde_json::Value;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use time::OffsetDateTime;
use tower::ServiceExt;

mod common;
use common::{SECRET, config, sign_request};

fn config_nondry() -> AgentConfig {
    AgentConfig {
        dry_run: false,
        ..config()
    }
}

fn signed_post(path: &str, nonce: &str, body: &str) -> Request<Body> {
    let timestamp = OffsetDateTime::now_utc().unix_timestamp();
    let signature = sign_request(SECRET, "POST", path, timestamp, nonce, body.as_bytes());

    Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .header("x-timestamp", timestamp.to_string())
        .header("x-nonce", nonce)
        .header("x-signature", signature)
        .body(Body::from(body.to_owned()))
        .unwrap()
}

/// audit.log の実体を触るテスト同士を直列化する錠。
/// fail-closed テストでは audit.log の場所へ一時的にディレクトリを置くため、
/// 同じファイルへ追記する他のテストと並行すると互いを壊す。
/// リクエスト跨ぎで保持するため、stdではなくtokioのMutexを使う。
static AUDIT_PATH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn status_returns_online_agent_health() {
    let app = router(config());
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["agent_online"], true);
    assert_eq!(json["agent"], "m5stack-pc-bridge");
    assert_eq!(json["status"], "ok");
}

#[tokio::test]
async fn reboot_accepts_signed_request_and_stays_dry_run() {
    let _audit_guard = AUDIT_PATH_LOCK.lock().await;
    let app = router(config());
    let response = app
        .oneshot(signed_post(
            "/reboot",
            "server-nonce-1",
            r#"{"confirm":true}"#,
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["action"], "reboot");
    assert_eq!(json["dry_run"], true);
    assert!(
        json["command"]
            .as_array()
            .is_some_and(|cmd| !cmd.is_empty()),
        "reboot response has non-empty command: {json:?}"
    );
    assert_eq!(json["result"], "ok");
}

#[tokio::test]
async fn reboot_rejects_signed_request_without_confirm_true() {
    let app = router(config());
    let response = app
        .oneshot(signed_post(
            "/reboot",
            "server-nonce-1b",
            r#"{"confirm":false}"#,
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
    assert_eq!(&bytes[..], b"confirm must be true");
}

#[tokio::test]
async fn sleep_accepts_signed_request_and_stays_dry_run() {
    let _audit_guard = AUDIT_PATH_LOCK.lock().await;
    let app = router(config());
    let response = app
        .oneshot(signed_post(
            "/sleep",
            "server-nonce-sleep-1",
            r#"{"confirm":true}"#,
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["action"], "sleep");
    assert_eq!(json["dry_run"], true);
    assert!(
        json["command"]
            .as_array()
            .is_some_and(|cmd| !cmd.is_empty()),
        "sleep response has non-empty command: {json:?}"
    );
    // sleepの200は実行成功ではなく受理(実行開始)の意味。
    assert_eq!(json["result"], "accepted");
}

#[tokio::test]
async fn sleep_rejects_signed_request_without_confirm_true() {
    let app = router(config());
    let response = app
        .oneshot(signed_post(
            "/sleep",
            "server-nonce-sleep-1b",
            r#"{"confirm":false}"#,
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn sleep_rejects_signature_made_for_shutdown() {
    let app = router(config());
    let body = r#"{"confirm":true}"#;
    let timestamp = OffsetDateTime::now_utc().unix_timestamp();
    let nonce = "server-nonce-sleep-reuse-path";
    let secret = b"local-development-secret";
    let signature = sign_request(
        secret,
        "POST",
        "/shutdown",
        timestamp,
        nonce,
        body.as_bytes(),
    );

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/sleep")
                .header("content-type", "application/json")
                .header("x-timestamp", timestamp.to_string())
                .header("x-nonce", nonce)
                .header("x-signature", signature)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn sleep_appends_audit_log_on_success() {
    let _audit_guard = AUDIT_PATH_LOCK.lock().await;
    let audit_path = audit_log::path();
    let before = std::fs::read_to_string(&audit_path).unwrap_or_default();

    let app = router(config());
    let response = app
        .oneshot(signed_post(
            "/sleep",
            "server-nonce-sleep-audit",
            r#"{"confirm":true}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let after = std::fs::read_to_string(&audit_path).unwrap();
    let appended = after.get(before.len()..).unwrap_or(&after);
    assert!(
        appended.contains("action=sleep")
            && appended.contains("dry_run=true")
            && appended.contains("result="),
        "audit log gained no sleep line: {appended:?}"
    );
}

#[tokio::test]
async fn shutdown_rejects_missing_auth_headers() {
    let app = router(config());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/shutdown")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn shutdown_rejects_replayed_nonce() {
    let _audit_guard = AUDIT_PATH_LOCK.lock().await;
    let app = router(config());
    let first = app
        .clone()
        .oneshot(signed_post(
            "/shutdown",
            "server-nonce-2",
            r#"{"confirm":true}"#,
        ))
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);

    let second = app
        .oneshot(signed_post(
            "/shutdown",
            "server-nonce-2",
            r#"{"confirm":true}"#,
        ))
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::UNAUTHORIZED);
}

/// `/reboot` 用の署名を `/shutdown` へ転用すると401になること。
/// canonical string に PATH が含まれることをエンドポイント越しに守る。
#[tokio::test]
async fn shutdown_rejects_signature_made_for_reboot() {
    let app = router(config());
    let body = r#"{"confirm":true}"#;
    let timestamp = OffsetDateTime::now_utc().unix_timestamp();
    let nonce = "server-nonce-reuse-path";
    let secret = b"local-development-secret";
    let signature = sign_request(secret, "POST", "/reboot", timestamp, nonce, body.as_bytes());

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/shutdown")
                .header("content-type", "application/json")
                .header("x-timestamp", timestamp.to_string())
                .header("x-nonce", nonce)
                .header("x-signature", signature)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// POST 用の署名を `GET /firmware` へ転用すると401になること。
/// 同一パス(`/firmware`)でメソッドだけを変えるため、canonical string に
/// METHOD が含まれることを分離して守る。
#[tokio::test]
async fn firmware_rejects_post_signature_for_get() {
    let app = router(config());
    let timestamp = OffsetDateTime::now_utc().unix_timestamp();
    let nonce = "server-nonce-reuse-method";
    let secret = b"local-development-secret";
    let signature = sign_request(secret, "POST", "/firmware", timestamp, nonce, b"");

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/firmware")
                .header("x-timestamp", timestamp.to_string())
                .header("x-nonce", nonce)
                .header("x-signature", signature)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// 認証→検証の順序を固定する: 署名もbodyも壊れているときは401になる。
/// `command` を認証/検証/実行に分けても認証を先に行う順序は変えない。
#[tokio::test]
async fn reboot_returns_401_when_signature_and_body_are_both_bad() {
    let app = router(config());
    let body = "not-json";
    let timestamp = OffsetDateTime::now_utc().unix_timestamp();
    let nonce = "server-nonce-auth-first";
    let mut signature = sign_request(
        b"local-development-secret",
        "POST",
        "/reboot",
        timestamp,
        nonce,
        body.as_bytes(),
    );
    let last = signature.pop().expect("signature is not empty");
    signature.push(if last == '0' { '1' } else { '0' });

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/reboot")
                .header("content-type", "application/json")
                .header("x-timestamp", timestamp.to_string())
                .header("x-nonce", nonce)
                .header("x-signature", signature)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// nonceの使い回し拒否が電源操作とfirmware配信で共有されることを固定する。
/// 片方で使ったnonceはもう片方でも401になる。認証に使うnonce storeが
/// 両経路で同じものであることを経路越しに守る。firmware配信はmanifestと
/// バイナリの両方を見る(片方だけが別storeになっても落ちるようにする)。
#[tokio::test]
async fn nonce_reuse_across_power_and_firmware_is_rejected() {
    use m5stack_pc_bridge::{firmware::FirmwarePaths, server::router_with_firmware_paths};
    let _audit_guard = AUDIT_PATH_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("firmware.bin"), b"fake-firmware-image").unwrap();
    let paths = FirmwarePaths {
        bin: dir.path().join("firmware.bin"),
        version: dir.path().join("firmware.version"),
    };
    let app = router_with_firmware_paths(config(), paths);
    let secret = b"local-development-secret";

    for (path, nonce) in [
        ("/firmware/manifest", "server-nonce-shared-reuse-manifest"),
        ("/firmware", "server-nonce-shared-reuse-binary"),
    ] {
        let body = r#"{"confirm":true}"#;
        let first = app
            .clone()
            .oneshot(signed_post("/reboot", nonce, body))
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::OK, "{path}");

        let timestamp = OffsetDateTime::now_utc().unix_timestamp();
        let signature = sign_request(secret, "GET", path, timestamp, nonce, b"");
        let second = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(path)
                    .header("x-timestamp", timestamp.to_string())
                    .header("x-nonce", nonce)
                    .header("x-signature", signature)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
}

/// `CommandRequest` の `#[serde(deny_unknown_fields)]` を固定する。
/// 未知フィールド付きbodyは400になる。denyを外すとdry_run成功(200)に
/// なってしまい、このテストが落ちる。
#[tokio::test]
async fn reboot_rejects_unknown_json_fields() {
    let app = router(config());
    let response = app
        .oneshot(signed_post(
            "/reboot",
            "server-nonce-unknown-field",
            r#"{"confirm":true,"unexpected":1}"#,
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// `DefaultBodyLimit::max(128)` を固定する。128Bを大きく超えるbodyは
/// 413になる。上限を外すとdry_run成功(200)になってしまい落ちる。
#[tokio::test]
async fn reboot_rejects_oversized_body() {
    // JSONとして有効なまま膨らませる(末尾の空白はserde_jsonが無視する)。
    // 未知フィールドを足すとdeny_unknown_fieldsの400と混ざるため使わない。
    let mut body = r#"{"confirm":true}"#.to_string();
    while body.len() <= 256 {
        body.push(' ');
    }
    assert!(body.len() > 128);

    let app = router(config());
    let response = app
        .oneshot(signed_post("/reboot", "server-nonce-oversize", &body))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

/// 電源操作の成功時に監査ログへ追記されることを固定する。
/// サーバ側の事前 `audit_log::append` を削除すると行が増えなくなり落ちる。
#[tokio::test]
async fn reboot_appends_audit_log_on_success() {
    let _audit_guard = AUDIT_PATH_LOCK.lock().await;
    let audit_path = audit_log::path();
    let before = std::fs::read_to_string(&audit_path).unwrap_or_default();

    let app = router(config());
    let response = app
        .oneshot(signed_post(
            "/reboot",
            "server-nonce-audit-append",
            r#"{"confirm":true}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let after = std::fs::read_to_string(&audit_path).unwrap();
    let appended = after.get(before.len()..).unwrap_or(&after);
    assert!(
        appended.contains("action=reboot")
            && appended.contains("dry_run=true")
            && appended.contains("result="),
        "audit log gained no reboot line: {appended:?}"
    );
}

/// fail-closedを固定する: 監査ログを残せないとき電源操作は実行せず500になる。
/// 事前appendの削除やエラーの握り潰しがあると200になってしまい落ちる。
/// 署名は正しいものを使うため、認証を通過したうえでの500であることも守る。
#[tokio::test]
async fn reboot_returns_500_when_audit_log_is_unwritable() {
    let _audit_guard = AUDIT_PATH_LOCK.lock().await;
    let _blocker = AuditPathBlocker::install();

    let app = router(config());
    let response = app
        .oneshot(signed_post(
            "/reboot",
            "server-nonce-audit-fail-closed",
            r#"{"confirm":true}"#,
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
    let body = String::from_utf8_lossy(&bytes);
    assert!(
        body.contains("failed to write audit log"),
        "fail-closed response should mention audit log: {body:?}"
    );
}

#[tokio::test]
async fn sleep_returns_500_when_audit_log_is_unwritable() {
    let _audit_guard = AUDIT_PATH_LOCK.lock().await;
    let _blocker = AuditPathBlocker::install();

    let app = router(config());
    let response = app
        .oneshot(signed_post(
            "/sleep",
            "server-nonce-sleep-audit-fail-closed",
            r#"{"confirm":true}"#,
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
    let body = String::from_utf8_lossy(&bytes);
    assert!(
        body.contains("failed to write audit log"),
        "fail-closed response should mention audit log: {body:?}"
    );
}

#[tokio::test]
async fn reboot_returns_500_when_power_execution_fails() {
    let _audit_guard = AUDIT_PATH_LOCK.lock().await;
    let calls: Arc<Mutex<Vec<(PowerAction, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let power: PowerExecutor = {
        let calls = Arc::clone(&calls);
        Arc::new(move |action, dry_run| {
            calls.lock().unwrap().push((action, dry_run));
            Err(anyhow::anyhow!("simulated power failure"))
        })
    };
    let paths = m5stack_pc_bridge::firmware::FirmwarePaths::from_exe_dir();
    let app = router_with_power(config_nondry(), paths, power);
    let response = app
        .oneshot(signed_post(
            "/reboot",
            "server-nonce-power-fail",
            r#"{"confirm":true}"#,
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    let body = String::from_utf8_lossy(&bytes);
    assert!(
        body.contains("power command failed"),
        "power failure should map to 500: {body:?}"
    );
    assert_eq!(*calls.lock().unwrap(), vec![(PowerAction::Reboot, false)]);
}

#[tokio::test]
async fn only_real_power_blocks_sleep_during_execution() {
    let _audit_guard = AUDIT_PATH_LOCK.lock().await;
    for dry_run in [true, false] {
        let started = Arc::new(tokio::sync::Notify::new());
        let signal = Arc::clone(&started);
        let (release, wait) = std::sync::mpsc::channel();
        let wait = Mutex::new(wait);
        let power: PowerExecutor = Arc::new(move |action, dry| {
            assert_eq!(action, PowerAction::Reboot);
            assert_eq!(dry, dry_run);
            signal.notify_one();
            wait.lock().unwrap().recv_timeout(Duration::from_secs(5))?;
            anyhow::bail!("simulated reboot failure")
        });
        let paths = m5stack_pc_bridge::firmware::FirmwarePaths::from_exe_dir();
        let app = router_with_power(
            AgentConfig {
                dry_run,
                ..config()
            },
            paths,
            power,
        );
        let body = r#"{"confirm":true}"#;
        let reboot = tokio::spawn(app.clone().oneshot(signed_post("/reboot", "first", body)));
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap();
        let response = app
            .oneshot(signed_post("/sleep", "second", body))
            .await
            .unwrap();
        release.send(()).unwrap();
        assert_eq!(
            reboot.await.unwrap().unwrap().status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        let expected = if dry_run {
            StatusCode::OK
        } else {
            StatusCode::CONFLICT
        };
        assert_eq!(response.status(), expected);
    }
}

#[tokio::test]
async fn sleep_blocks_power_until_resume_or_failure() {
    let _audit_guard = AUDIT_PATH_LOCK.lock().await;
    for fail in [false, true] {
        let (started, running) = std::sync::mpsc::channel();
        let (resume, wait) = std::sync::mpsc::channel();
        let wait = Mutex::new(wait);
        let power: PowerExecutor = Arc::new(move |action, dry_run| {
            assert!(!dry_run);
            if action == PowerAction::Sleep {
                started.send(())?;
                wait.lock().unwrap().recv_timeout(Duration::from_secs(5))?;
                if fail {
                    anyhow::bail!("simulated sleep failure");
                }
            }
            Ok(accepted_sleep_result(false))
        });
        let paths = m5stack_pc_bridge::firmware::FirmwarePaths::from_exe_dir();
        let app = router_with_power(config_nondry(), paths, power);
        let post = |path: &str, nonce: &str| {
            app.clone()
                .oneshot(signed_post(path, nonce, r#"{"confirm":true}"#))
        };
        assert_eq!(
            post("/sleep", "reserve").await.unwrap().status(),
            StatusCode::OK
        );
        assert_eq!(
            post("/reboot", "reserved").await.unwrap().status(),
            StatusCode::CONFLICT
        );
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        for path in ["/shutdown", "/sleep", "/reboot"] {
            assert_eq!(
                post(path, path.trim_start_matches('/'))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::CONFLICT
            );
        }
        resume.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        for attempt in 0.. {
            let response = post("/reboot", &format!("after-{attempt}")).await.unwrap();
            if response.status() == StatusCode::OK {
                break;
            }
            assert_eq!(response.status(), StatusCode::CONFLICT);
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[tokio::test]
async fn sleep_nondry_returns_accepted_without_blocking() {
    let _audit_guard = AUDIT_PATH_LOCK.lock().await;
    let audit_path = audit_log::path();
    let before = std::fs::read_to_string(&audit_path).unwrap_or_default();
    let invoked = Arc::new(AtomicBool::new(false));
    let power: PowerExecutor = {
        let invoked = Arc::clone(&invoked);
        Arc::new(move |action, dry_run| {
            assert_eq!(action, PowerAction::Sleep);
            assert!(!dry_run);
            invoked.store(true, Ordering::SeqCst);
            Ok(accepted_sleep_result(false))
        })
    };
    let paths = m5stack_pc_bridge::firmware::FirmwarePaths::from_exe_dir();
    let app = router_with_power(config_nondry(), paths, power);
    let response = app
        .oneshot(signed_post(
            "/sleep",
            "server-nonce-sleep-nondry",
            r#"{"confirm":true}"#,
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["action"], "sleep");
    assert_eq!(json["dry_run"], false);
    assert_eq!(json["result"], "accepted");

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let after = std::fs::read_to_string(&audit_path).unwrap_or_default();
        let appended = after.get(before.len()..).unwrap_or(&after);
        if appended.contains("action=sleep") && appended.contains("result=ok") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "background sleep executor did not finish: {appended:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(invoked.load(Ordering::SeqCst));
}

#[tokio::test]
async fn reboot_returns_401_for_non_numeric_timestamp() {
    let app = router(config());
    let body = r#"{"confirm":true}"#;
    let timestamp = "not-a-number";
    let nonce = "server-nonce-bad-timestamp";
    let secret = b"local-development-secret";
    let signature = sign_request(
        secret,
        "POST",
        "/reboot",
        1_700_000_000,
        nonce,
        body.as_bytes(),
    );

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/reboot")
                .header("content-type", "application/json")
                .header("x-timestamp", timestamp)
                .header("x-nonce", nonce)
                .header("x-signature", signature)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn reboot_returns_401_for_empty_and_blank_nonce() {
    for (nonce, header_value) in [
        ("server-nonce-empty-sig", ""),
        ("server-nonce-blank-sig", "   "),
    ] {
        let app = router(config());
        let body = r#"{"confirm":true}"#;
        let timestamp = OffsetDateTime::now_utc().unix_timestamp();
        let secret = b"local-development-secret";
        let signature = sign_request(secret, "POST", "/reboot", timestamp, nonce, body.as_bytes());

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/reboot")
                    .header("content-type", "application/json")
                    .header("x-timestamp", timestamp.to_string())
                    .header("x-nonce", header_value)
                    .header("x-signature", signature)
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "nonce={header_value:?}"
        );
    }
}

#[tokio::test]
async fn reboot_returns_401_for_blank_signature() {
    let app = router(config());
    let body = r#"{"confirm":true}"#;
    let timestamp = OffsetDateTime::now_utc().unix_timestamp();

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/reboot")
                .header("content-type", "application/json")
                .header("x-timestamp", timestamp.to_string())
                .header("x-nonce", "server-nonce-blank-sig")
                .header("x-signature", "   ")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// audit.logの場所をディレクトリで塞ぎ、`append` を必ず失敗させる仕掛け。
/// Dropで元に戻すため、assert失敗時も後続テストを壊さない。
struct AuditPathBlocker {
    path: std::path::PathBuf,
    backup: std::path::PathBuf,
    had_file: bool,
}

impl AuditPathBlocker {
    fn install() -> Self {
        let path = audit_log::path();
        let backup = path.with_extension("log.test-backup");
        // 過去の異常終了で塞ぎっぱなしの場合は掃除する。
        if path.is_dir() {
            std::fs::remove_dir(&path).unwrap();
        }
        // 異常終了で復元されなかった退避があれば先に戻す。
        if !path.exists() && backup.is_file() {
            std::fs::rename(&backup, &path).unwrap();
        }
        let had_file = path.is_file();
        if had_file {
            std::fs::rename(&path, &backup).unwrap();
        }
        std::fs::create_dir(&path).unwrap();
        Self {
            path,
            backup,
            had_file,
        }
    }
}

impl Drop for AuditPathBlocker {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.path);
        if self.had_file {
            let _ = std::fs::rename(&self.backup, &self.path);
        }
    }
}
