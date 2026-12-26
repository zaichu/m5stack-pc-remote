use crate::{
    ALEXA_DELIVERY_TTL_SECS, ALEXA_PATH, DO_BINDING, DO_NAME, MAX_ALEXA_BODY_BYTES, PUSH_PATH,
    WsUpgrade, alexa_cert_url_ok, alexa_request_time, alexa_response_json, decide_push_reply,
    decide_ws_upgrade, decode_alexa_signature, deliver_alexa_once, is_bearer_authorized,
    is_skill_allowed, is_ws_auth_valid, leaf_cert_rsa_public_key, parse_alexa_request,
    parse_leaf_pem, parse_put_body, parse_ws_query, plan_alexa, push_message,
    verify_alexa_signature, ws_authenticated, ws_auto_response,
};
use alexa_command::{AlexaCommand, PUT_PATH, WS_PATH};
use std::future::{Future, ready};
use worker::wasm_bindgen::JsValue;
use worker::{
    Context, DurableObject, Env, Fetch, Method, Request, RequestInit, Response, Result, State, Url,
    WebSocketPair, durable_object, event,
};

const SKILL_SECRET_BINDING: &str = "ALEXA_WORKER_SECRET";
const BRIDGE_SECRET_BINDING: &str = "BRIDGE_SHARED_SECRET";
const SKILL_ID_BINDING: &str = "ALEXA_SKILL_ID";
const ALEXA_DELIVERIES: &str = "alexa:deliveries";

#[durable_object]
pub struct PushHub {
    state: State,
    env: Env,
}

impl DurableObject for PushHub {
    fn new(state: State, env: Env) -> Self {
        let (request, response) = ws_auto_response();
        if let Ok(pair) = worker::worker_sys::WebSocketRequestResponsePair::new(request, response) {
            state.set_websocket_auto_response(&pair);
        }
        Self { state, env }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        let path = req.path();
        match (req.method(), path.as_str()) {
            (Method::Get, WS_PATH) => self.handle_ws(&req).await,
            (Method::Post, PUSH_PATH) => self.handle_push(&mut req).await,
            _ => Response::error("not found", 404),
        }
    }

    async fn alarm(&self) -> Result<Response> {
        let storage = self.state.storage();
        // 古いアラームの再試行で、新しい配送の記録を消さない。
        if storage.get_alarm().await?.is_none() {
            storage.delete(ALEXA_DELIVERIES).await?;
        }
        Response::empty()
    }

    fn websocket_message(
        &self,
        _ws: worker::WebSocket,
        _message: worker::WebSocketIncomingMessage,
    ) -> impl Future<Output = Result<()>> {
        ready(Ok(()))
    }

    fn websocket_close(
        &self,
        _ws: worker::WebSocket,
        _code: usize,
        _reason: String,
        _was_clean: bool,
    ) -> impl Future<Output = Result<()>> {
        ready(Ok(()))
    }

    fn websocket_error(
        &self,
        _ws: worker::WebSocket,
        _error: worker::Error,
    ) -> impl Future<Output = Result<()>> {
        ready(Ok(()))
    }
}

impl PushHub {
    async fn handle_ws(&self, req: &Request) -> Result<Response> {
        let upgrade = req
            .headers()
            .get("upgrade")?
            .map(|value| value.to_ascii_lowercase());
        if upgrade.as_deref() != Some("websocket") {
            return Response::error("bad request", 400);
        }
        let query = req.url()?.query().unwrap_or_default().to_string();
        let Some((timestamp, nonce, signature)) = parse_ws_query(&query) else {
            return Response::error("unauthorized", 401);
        };
        let secret = self.env.secret(BRIDGE_SECRET_BINDING)?.to_string();
        let signature_ok =
            is_ws_auth_valid(secret.as_bytes(), timestamp, &nonce, &signature, now_unix());
        let nonce_unused = if signature_ok {
            let key = format!("nonce:{nonce}");
            let seen: Option<i64> = self.state.storage().get(&key).await?;
            if seen.is_some() {
                false
            } else {
                self.state.storage().put(&key, now_unix()).await?;
                true
            }
        } else {
            false
        };
        match decide_ws_upgrade(
            ws_authenticated(signature_ok, nonce_unused),
            !self.state.get_websockets().is_empty(),
        ) {
            WsUpgrade::Reject => return Response::error("unauthorized", 401),
            WsUpgrade::AcceptFresh => {}
            WsUpgrade::AcceptReplace => {
                for ws in self.state.get_websockets() {
                    let _ = ws.close(Some(1000u16), Some("replaced"));
                }
            }
        }
        let pair = WebSocketPair::new()?;
        self.state.accept_web_socket(&pair.server);
        Response::from_websocket(pair.client)
    }

    async fn handle_push(&self, req: &mut Request) -> Result<Response> {
        let body = req.text().await?;
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) else {
            return Response::error("bad request", 400);
        };
        let command = value
            .get("command")
            .and_then(|entry| entry.as_str())
            .and_then(AlexaCommand::parse);
        let created_at = value.get("created_at").and_then(serde_json::Value::as_i64);
        let (Some(command), Some(created_at)) = (command, created_at) else {
            return Response::error("bad request", 400);
        };
        let sockets = self.state.get_websockets();
        let send = || {
            let Some(message) = push_message(command, created_at, now_unix()) else {
                return 0;
            };
            sockets
                .iter()
                .filter(|ws| ws.send_with_str(&message).is_ok())
                .count()
        };
        let (delivered, count) =
            if let Some(id) = value.get("request_id").and_then(serde_json::Value::as_str) {
                let storage = self.state.storage();
                let mut recent = storage.get(ALEXA_DELIVERIES).await?.unwrap_or_default();
                deliver_alexa_once(
                    &mut recent,
                    id,
                    now_unix(),
                    !sockets.is_empty(),
                    async |ids| {
                        if ids.contains_key(id) {
                            storage.set_alarm(ALEXA_DELIVERY_TTL_SECS * 1000).await?;
                        }
                        storage.put(ALEXA_DELIVERIES, ids).await
                    },
                    send,
                )
                .await?
            } else {
                let count = send();
                (count > 0, count)
            };
        Response::from_json(&serde_json::json!({ "delivered": delivered, "count": count }))
    }
}

#[derive(serde::Deserialize)]
struct PushResult {
    delivered: bool,
}

async fn forward_to_push(
    env: &Env,
    command: AlexaCommand,
    created_at: i64,
    request_id: Option<&str>,
) -> Result<bool> {
    let stub = env
        .durable_object(DO_BINDING)?
        .id_from_name(DO_NAME)?
        .get_stub()?;
    let body = serde_json::json!({
        "command": command, "created_at": created_at, "request_id": request_id,
    })
    .to_string();
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_body(Some(JsValue::from_str(&body)));
    let req = Request::new_with_init("https://do/push", &init)?;
    let mut res = stub.fetch_with_request(req).await?;
    if res.status_code() != 200 {
        return Ok(false);
    }
    match res.json::<PushResult>().await {
        Ok(result) => Ok(result.delivered),
        Err(_) => Ok(false),
    }
}

fn now_unix() -> i64 {
    (worker::Date::now().as_millis() / 1000).cast_signed()
}

#[event(fetch)]
pub async fn fetch(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    let path = req.path();
    match (req.method(), path.as_str()) {
        (Method::Post, PUT_PATH) => handle_put(req, &env).await,
        (Method::Post, ALEXA_PATH) => handle_alexa(req, &env).await,
        (Method::Get, WS_PATH) => {
            env.durable_object(DO_BINDING)?
                .id_from_name(DO_NAME)?
                .get_stub()?
                .fetch_with_request(req)
                .await
        }
        _ => Response::error("not found", 404),
    }
}

async fn handle_put(mut req: Request, env: &Env) -> Result<Response> {
    let secret = env.secret(SKILL_SECRET_BINDING)?.to_string();
    let authorized = req
        .headers()
        .get("authorization")
        .ok()
        .flatten()
        .is_some_and(|value| is_bearer_authorized(&value, &secret));
    if !authorized {
        return Response::error("unauthorized", 401);
    }
    let body = req.text().await?;
    let Ok(command) = parse_put_body(body.as_bytes()) else {
        return Response::error("bad request", 400);
    };
    let now = now_unix();
    let _ = forward_to_push(env, command, now, None).await;
    Response::from_json(&serde_json::json!({ "ok": true }))
}

async fn handle_alexa(mut req: Request, env: &Env) -> Result<Response> {
    let headers = req.headers();
    let signature = headers
        .get("signature-256")?
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let cert_url = headers
        .get("signaturecertchainurl")?
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let (Some(signature), Some(cert_url)) = (signature, cert_url) else {
        return Response::error("bad request", 400);
    };
    if !alexa_cert_url_ok(&cert_url) {
        return Response::error("bad request", 400);
    }
    let body = req.text().await?;
    if body.len() > MAX_ALEXA_BODY_BYTES {
        return Response::error("bad request", 400);
    }
    let Ok(view) = parse_alexa_request(body.as_bytes()) else {
        return Response::error("bad request", 400);
    };
    let now = now_unix();
    let Some(created_at) = alexa_request_time(&view.timestamp, now) else {
        return Response::error("bad request", 400);
    };
    let skill_id = env.secret(SKILL_ID_BINDING)?.to_string();
    if !is_skill_allowed(view.application_id.as_deref(), &skill_id) {
        return Response::error("bad request", 400);
    }
    let Some(signature) = decode_alexa_signature(&signature) else {
        return Response::error("bad request", 400);
    };
    let Some(leaf_der) = fetch_leaf_cert(&cert_url).await? else {
        return Response::error("bad request", 400);
    };
    let Some(public_key) = leaf_cert_rsa_public_key(&leaf_der, now) else {
        return Response::error("bad request", 400);
    };
    if !verify_alexa_signature(&public_key, body.as_bytes(), &signature) {
        return Response::error("bad request", 400);
    }
    let (planned, speech) = plan_alexa(
        &view.request_type,
        view.intent_name.as_deref(),
        view.session_pending.as_deref(),
    );
    let delivered = match planned {
        None => false,
        Some(_) if !alexa_command::command_is_fresh(created_at, now_unix()) => {
            return Response::error("bad request", 400);
        }
        Some(command) => forward_to_push(env, command, created_at, Some(&view.request_id))
            .await
            .unwrap_or(false),
    };
    let speech = decide_push_reply(planned, delivered, speech);
    let json: serde_json::Value =
        serde_json::from_str(&alexa_response_json(&speech)).unwrap_or_default();
    Response::from_json(&json)
}

async fn fetch_leaf_cert(cert_url: &str) -> Result<Option<Vec<u8>>> {
    let Ok(parsed) = Url::parse(cert_url) else {
        return Ok(None);
    };
    let text = Fetch::Url(parsed).send().await?.text().await?;
    Ok(parse_leaf_pem(&text))
}
