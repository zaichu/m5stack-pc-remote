use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use tokio::{
    net::TcpListener,
    sync::{Mutex, OwnedMutexGuard},
};

use crate::{
    alert::AlertNotifier,
    app_config::AgentConfig,
    audit_log,
    auth::{AuthConfig, AuthError, NonceStore, verify_request},
    firmware::{self, FirmwarePaths},
    power::{
        PowerAction, PowerResult, accepted_sleep_result, allow_real_power_if_configured,
        run_power_action,
    },
};
use wake_check::PowerAction as SharedPowerAction;

/// `SetSuspendState` はスリープからの復帰まで戻らないため、`/sleep` は
/// 受理応答(200)を先に返し、別スレッドで遅延実行する。firmware側の
/// `REQUEST_TIMEOUT`(3秒)より先に応答を届けるための措置。
/// 応答の書き込み中にスリープすると応答が届かないため、実行前にこの秒数だけ
/// 待つ(500ms〜1s程度)。値を変えたらこのコメントの根拠も更新する。
const SLEEP_RESPONSE_GRACE: Duration = Duration::from_millis(750);

#[derive(Clone)]
pub struct AppState {
    auth: Arc<AuthConfig>,
    nonces: Arc<NonceStore>,
    dry_run: bool,
    /// 電源実行の差し替え口。本番は `run_power_action`、結合テストは
    /// 記録だけのmockを渡す。テストが本物のexecutorに届かない根拠の1つ。
    power: PowerExecutor,
    power_lock: Arc<Mutex<()>>,
    /// 認証失敗アラートの送信先。config未設定なら None(通知しないだけ)。
    alert: Option<Arc<AlertNotifier>>,
    /// テストで時刻を固定するためのクロック。
    clock: Arc<dyn Fn() -> time::OffsetDateTime + Send + Sync>,
    /// firmware配信ファイルの配置。既定は実行ファイルと同じディレクトリ。
    firmware: FirmwarePaths,
}

/// 電源実行の差し替え口。本番は本物のexecutor、結合テストは記録だけのmock。
pub type PowerExecutor =
    Arc<dyn Fn(PowerAction, bool) -> anyhow::Result<PowerResult> + Send + Sync>;

fn default_power_executor() -> PowerExecutor {
    Arc::new(run_power_action)
}

#[derive(Clone)]
struct RequestAuth {
    auth_key: Arc<AuthConfig>,
    nonces: Arc<NonceStore>,
    clock: Arc<dyn Fn() -> time::OffsetDateTime + Send + Sync>,
}

impl AppState {
    fn request_auth(&self) -> RequestAuth {
        RequestAuth {
            auth_key: Arc::clone(&self.auth),
            nonces: Arc::clone(&self.nonces),
            clock: Arc::clone(&self.clock),
        }
    }

    // request_auth() と意図的に同じsecretを指す。
    fn firmware_signing_key(&self) -> &[u8] {
        &self.auth.secret
    }
}

#[derive(Debug, Serialize)]
struct StatusResponse {
    agent_online: bool,
    agent: &'static str,
    status: &'static str,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandRequest {
    confirm: bool,
}

pub fn router(config: AgentConfig) -> Router {
    router_with_firmware_paths(config, FirmwarePaths::from_exe_dir())
}

/// テスト用に配信ファイルの配置を差し替えられるrouter。
/// `router` は実行ファイル横の `firmware.bin` を使うが、テストバイナリの
/// 配置に依存したテストは並行実行で競合するため、統合テストでは
/// 一時ディレクトリを指すこの関数を使う。
pub fn router_with_firmware_paths(config: AgentConfig, firmware: FirmwarePaths) -> Router {
    router_with_power(config, firmware, default_power_executor())
}

/// テスト用に電源実行まで差し替えられるrouter。渡すexecutorは記録だけの
/// mockにし、本物の `shutdown.exe`/`SetSuspendState` へ届けないこと。
pub fn router_with_power(
    config: AgentConfig,
    firmware: FirmwarePaths,
    power: PowerExecutor,
) -> Router {
    let alert = AlertNotifier::from_config(&config).map(Arc::new);
    let state = AppState {
        auth: Arc::new(AuthConfig {
            secret: config.shared_secret.into_bytes(),
            allowed_skew_seconds: config.allowed_skew_seconds,
        }),
        nonces: Arc::new(NonceStore::default()),
        dry_run: config.dry_run,
        power,
        power_lock: Arc::default(),
        alert,
        clock: Arc::new(time::OffsetDateTime::now_utc),
        firmware,
    };

    let mut router = Router::new()
        .route("/status", get(status))
        // firmware配信は読み取り専用(GETのみ)だがHMAC認証を要求する。
        // AGENTS.md「LAN内だからという理由で無認証APIを追加しない」に従う。
        // version列挙やバイナリ取得をLAN内任意端末へ開くと脆弱性探査の材料になる。
        // 電源操作の権限は渡さない(confirm不要・電源操作を実行しない)。
        .route("/firmware/manifest", get(firmware_manifest))
        .route("/firmware", get(firmware_binary));
    for action in SharedPowerAction::ALL {
        router = match action {
            SharedPowerAction::Reboot => router.route(action.path(), post(reboot)),
            SharedPowerAction::Shutdown => router.route(action.path(), post(shutdown)),
            SharedPowerAction::Sleep => router.route(action.path(), post(sleep)),
        };
    }
    router.layer(DefaultBodyLimit::max(128)).with_state(state)
}

pub async fn serve(config: AgentConfig) -> anyhow::Result<()> {
    serve_with_shutdown(config, std::future::pending()).await
}

/// `shutdown` が完了すると、進行中のリクエストを終えてから止まる(graceful shutdown)。
/// Windows Serviceとして動く場合、SCMのSTOP制御をこの`shutdown`へつなぐ。
pub async fn serve_with_shutdown(
    config: AgentConfig,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    allow_real_power_if_configured(config.dry_run);
    let addr: SocketAddr = config.bind.parse()?;
    let listener = TcpListener::bind(addr).await?;
    axum::serve(listener, router(config))
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}

async fn status() -> Json<StatusResponse> {
    Json(StatusResponse {
        agent_online: true,
        agent: "m5stack-pc-bridge",
        status: "ok",
    })
}

/// `GET /firmware/manifest`。配信中firmwareのメタ情報とHMAC署名を返す。
/// ファイルが無いときは404(500にしない)。署名の組み立ては
/// `firmware::build_manifest` が `pc-remote-signing` へ委譲する。
async fn firmware_manifest(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if let Err(err) = verify_headers(&state.request_auth(), &method, &uri, &headers, b"") {
        tracing::warn!("firmware manifest authentication failed: {err}");
        if let Some(alert) = state.alert.as_ref() {
            alert.record_auth_failure();
        }
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    // 読み込みはblocking I/O(数MB級)のためblockingスレッドへ逃がす。
    let outcome = tokio::task::spawn_blocking({
        let state = state.clone();
        let signing_key = state.firmware_signing_key().to_owned();
        move || firmware::build_manifest(&state.firmware, &signing_key)
    })
    .await;

    match outcome {
        Ok(Ok(manifest)) => (StatusCode::OK, Json(manifest)).into_response(),
        Ok(Err(firmware::ManifestError::Io(err))) if err.kind() == std::io::ErrorKind::NotFound => {
            (StatusCode::NOT_FOUND, "firmware not found").into_response()
        }
        Ok(Err(firmware::ManifestError::Io(err))) => {
            tracing::error!("failed to read firmware: {err}");
            (StatusCode::INTERNAL_SERVER_ERROR, "failed to read firmware").into_response()
        }
        Ok(Err(firmware::ManifestError::Format(err))) => {
            tracing::error!("failed to format firmware manifest timestamp: {err}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to build firmware manifest",
            )
                .into_response()
        }
        Ok(Err(firmware::ManifestError::Signing(err))) => {
            tracing::error!("failed to sign firmware manifest: {err}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to build firmware manifest",
            )
                .into_response()
        }
        Err(join_err) => {
            tracing::error!("firmware manifest task failed: {join_err}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "firmware manifest task failed",
            )
                .into_response()
        }
    }
}

/// `GET /firmware`。firmwareバイナリ本体を返す。
/// ファイルが無いときは404(500にしない)。
async fn firmware_binary(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if let Err(err) = verify_headers(&state.request_auth(), &method, &uri, &headers, b"") {
        tracing::warn!("firmware download authentication failed: {err}");
        if let Some(alert) = state.alert.as_ref() {
            alert.record_auth_failure();
        }
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    let outcome = tokio::task::spawn_blocking(move || firmware::read_bin(&state.firmware)).await;

    match outcome {
        Ok(Ok(bytes)) => (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
            bytes,
        )
            .into_response(),
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            (StatusCode::NOT_FOUND, "firmware not found").into_response()
        }
        Ok(Err(err)) => {
            tracing::error!("failed to read firmware: {err}");
            (StatusCode::INTERNAL_SERVER_ERROR, "failed to read firmware").into_response()
        }
        Err(join_err) => {
            tracing::error!("firmware download task failed: {join_err}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "firmware download task failed",
            )
                .into_response()
        }
    }
}

async fn reboot(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    command(state, method, uri, headers, body, PowerAction::Reboot).await
}

async fn shutdown(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    command(state, method, uri, headers, body, PowerAction::Shutdown).await
}

async fn sleep(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    command(state, method, uri, headers, body, PowerAction::Sleep).await
}

/// `command`のblockingパートでの失敗。どちらも500を返すが、`Audit`は
/// 電源操作を実行していないことを意味する。
enum CommandFailure {
    Audit(std::io::Error),
    Power(anyhow::Error),
}

async fn command(
    state: AppState,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
    action: PowerAction,
) -> Response {
    if let Err(err) = verify_headers(&state.request_auth(), &method, &uri, &headers, &body) {
        tracing::warn!("power command authentication failed: {err}");
        if let Some(alert) = state.alert.as_ref() {
            alert.record_auth_failure();
        }
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let _request = match parse_command_body(&body) {
        Ok(request) => request,
        Err(CommandBodyError::InvalidJson) => {
            return (StatusCode::BAD_REQUEST, "request body must be valid JSON").into_response();
        }
        Err(CommandBodyError::ConfirmNotTrue) => {
            return (StatusCode::BAD_REQUEST, "confirm must be true").into_response();
        }
    };

    let guard = if state.dry_run {
        None
    } else {
        let Ok(guard) = Arc::clone(&state.power_lock).try_lock_owned() else {
            return (StatusCode::CONFLICT, "power operation in progress").into_response();
        };
        Some(guard)
    };

    // sleepだけは受理応答を先に返すため、排他も実行スレッドに渡す。
    // reboot/shutdownは従来どおり実行完了後に200を返す。
    if action == PowerAction::Sleep {
        return sleep_accepted(&state, guard).await;
    }
    execute_power_action(&state, action, guard).await
}

enum CommandBodyError {
    InvalidJson,
    ConfirmNotTrue,
}

fn parse_command_body(body: &Bytes) -> Result<CommandRequest, CommandBodyError> {
    let Ok(request) = serde_json::from_slice::<CommandRequest>(body) else {
        return Err(CommandBodyError::InvalidJson);
    };
    if !request.confirm {
        return Err(CommandBodyError::ConfirmNotTrue);
    }
    Ok(request)
}

async fn execute_power_action(
    state: &AppState,
    action: PowerAction,
    guard: Option<OwnedMutexGuard<()>>,
) -> Response {
    // 監査ログも電源操作(shutdown.exeの起動)もblocking I/Oのため、
    // asyncワーカーを塞がないようblockingスレッドへ逃がす。fail-closed
    // (監査ログを残せないなら電源操作しない)の順序はこのクロージャ内で維持する。
    let dry_run = state.dry_run;
    let power = Arc::clone(&state.power);
    let outcome = tokio::task::spawn_blocking(move || -> Result<PowerResult, CommandFailure> {
        let _guard = guard;
        audit_log::append(action.slug(), dry_run, "accepted").map_err(CommandFailure::Audit)?;

        let result = power(action, dry_run);
        let label = if result.is_ok() { "ok" } else { "failed" };
        if let Err(err) = audit_log::append(action.slug(), dry_run, label) {
            tracing::error!("failed to write audit log result: {err}");
        }
        result.map_err(CommandFailure::Power)
    })
    .await;

    match outcome {
        Ok(Ok(result)) => (StatusCode::OK, Json(result)).into_response(),
        Ok(Err(CommandFailure::Audit(err))) => {
            tracing::error!("failed to write audit log: {err}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to write audit log",
            )
                .into_response()
        }
        Ok(Err(CommandFailure::Power(err))) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("power command failed: {err}"),
        )
            .into_response(),
        Err(join_err) => {
            // blockingタスクが落ちた場合は電源操作へ到達したか判別できない
            // (監査ログを見て判断する)。
            tracing::error!("power command task failed: {join_err}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "power command task failed",
            )
                .into_response()
        }
    }
}

/// `/sleep` の受理応答。`SetSuspendState` は復帰まで戻らないため200を先に返し、
/// `suspend` は別スレッドで `SLEEP_RESPONSE_GRACE` 後に実行する。
/// 200の意味は実行成功ではなく受理(実行開始)で、本文の `result` も
/// `"accepted"` にする。実行の成否は応答に含められず、監査ログの追記と
/// tracingにだけ残る。`dry_run` では実行スレッドを作らない。
/// 監査ログを残せないときは実行せず500を返す(fail-closed、他actionと同様)。
async fn sleep_accepted(state: &AppState, guard: Option<OwnedMutexGuard<()>>) -> Response {
    let dry_run = state.dry_run;
    let power = Arc::clone(&state.power);
    let audit =
        tokio::task::spawn_blocking(move || audit_log::append("sleep", dry_run, "accepted")).await;
    match audit {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::error!("failed to write audit log: {err}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to write audit log",
            )
                .into_response();
        }
        Err(join_err) => {
            tracing::error!("power command task failed: {join_err}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "power command task failed",
            )
                .into_response();
        }
    }

    let response = (StatusCode::OK, Json(accepted_sleep_result(dry_run))).into_response();
    if !dry_run {
        // tokioのblockingプールを復帰まで塞がないよう専用OSスレッドで実行する。
        std::thread::spawn(move || {
            let _guard = guard;
            std::thread::sleep(SLEEP_RESPONSE_GRACE);
            match power(PowerAction::Sleep, false) {
                Ok(_) => {
                    if let Err(err) = audit_log::append("sleep", false, "ok") {
                        tracing::error!("failed to write audit log result: {err}");
                    }
                }
                Err(err) => {
                    tracing::error!("sleep suspend failed after accepted response: {err}");
                    if let Err(log_err) = audit_log::append("sleep", false, "failed") {
                        tracing::error!("failed to write audit log result: {log_err}");
                    }
                }
            }
        });
    }
    response
}

fn verify_headers(
    auth: &RequestAuth,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), AuthError> {
    let timestamp = header_str(headers, "x-timestamp")?
        .parse::<i64>()
        .map_err(|_| AuthError::MissingHeader)?;
    let nonce = header_str(headers, "x-nonce")?;
    let signature = header_str(headers, "x-signature")?;

    verify_request(
        &auth.auth_key,
        &auth.nonces,
        method.as_str(),
        uri.path(),
        timestamp,
        nonce,
        body,
        signature,
        (auth.clock)(),
    )
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str, AuthError> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or(AuthError::MissingHeader)
}
