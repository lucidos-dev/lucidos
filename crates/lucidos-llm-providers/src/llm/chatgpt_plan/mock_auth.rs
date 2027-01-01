#![cfg_attr(not(test), allow(dead_code))]

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use axum::extract::Form;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Json;

use super::auth_server::AuthServer;
use super::id_token::test_support::test_jwks;
use crate::llm::mock_hold::{aborted_reply, held, Hold, HoldSlot};

#[derive(Clone)]
enum TokenReply {
    Json(StatusCode, serde_json::Value),
    Aborted,
}

type Replies = Arc<Mutex<VecDeque<TokenReply>>>;

type Forms = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

pub struct MockAuth {
    pub auth: AuthServer,
    forms: Forms,
    token_replies: Replies,
    token_hold: HoldSlot,
}

impl MockAuth {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let forms: Forms = Arc::default();
        let token_replies: Replies = Arc::default();
        let token_hold: HoldSlot = Arc::default();
        // INVARIANT: Like OpenAI: a refresh token it rotated out is spent, and presenting
        // it again is `refresh_token_reused`. A grant that keeps it leaves it live.
        let spent: Arc<Mutex<HashSet<String>>> = Arc::default();

        let discovery = {
            let origin = origin.clone();
            move || async move {
                Json(serde_json::json!({
                    "issuer": origin,
                    "jwks_uri": format!("{origin}/.well-known/jwks.json"),
                    "id_token_signing_alg_values_supported": ["RS256"],
                }))
            }
        };
        let token = {
            let (forms, replies, hold) = (forms.clone(), token_replies.clone(), token_hold.clone());
            move |Form(form): Form<HashMap<String, String>>| async move {
                forms.lock().unwrap().push(("token".into(), form.clone()));
                let presented = (form.get("grant_type").map(String::as_str)
                    == Some("refresh_token"))
                .then(|| form.get("refresh_token").cloned().unwrap_or_default());
                let reply = if presented
                    .as_ref()
                    .is_some_and(|token| spent.lock().unwrap().contains(token))
                {
                    TokenReply::Json(
                        StatusCode::BAD_REQUEST,
                        serde_json::json!({"error": "refresh_token_reused"}),
                    )
                } else {
                    let reply = replies
                        .lock()
                        .unwrap()
                        .pop_front()
                        .unwrap_or(TokenReply::Json(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            serde_json::json!({"error": "unscripted"}),
                        ));
                    if let (Some(presented), TokenReply::Json(status, body)) = (&presented, &reply)
                    {
                        let rotated = body["refresh_token"]
                            .as_str()
                            .is_some_and(|issued| !issued.is_empty() && issued != presented);
                        if status.is_success() && rotated {
                            spent.lock().unwrap().insert(presented.clone());
                        }
                    }
                    reply
                };
                if let Some(hold) = held(&hold) {
                    hold.hold().await;
                }
                match reply {
                    TokenReply::Json(status, body) => (status, Json(body)).into_response(),
                    TokenReply::Aborted => aborted_reply(),
                }
            }
        };
        let revoke = {
            let forms = forms.clone();
            move |Form(form): Form<HashMap<String, String>>| async move {
                forms.lock().unwrap().push(("revoke".into(), form));
                StatusCode::OK
            }
        };
        let app = axum::Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route(
                "/.well-known/jwks.json",
                get(|| async { Json(test_jwks()) }),
            )
            .route("/api/accounts/oauth/token", post(token))
            .route("/api/accounts/oauth/revoke", post(revoke));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        Self {
            auth: AuthServer::parse(&origin).unwrap(),
            forms,
            token_replies,
            token_hold,
        }
    }

    pub fn reply_to_token(&self, status: StatusCode, body: serde_json::Value) {
        self.token_replies
            .lock()
            .unwrap()
            .push_back(TokenReply::Json(status, body));
    }

    /// The next token request is acted on, then its reply is cut mid-body.
    pub(crate) fn abort_token_reply(&self) {
        self.token_replies
            .lock()
            .unwrap()
            .push_back(TokenReply::Aborted);
    }

    /// Holds every token request after acting on it, until released.
    pub(crate) fn hold_token_replies(&self) -> Hold {
        let hold = Hold::new();
        *self.token_hold.lock().unwrap() = Some(hold.clone());
        hold
    }

    pub(crate) fn token_forms(&self) -> Vec<HashMap<String, String>> {
        self.forms_to("token")
    }

    pub(crate) fn revoke_forms(&self) -> Vec<HashMap<String, String>> {
        self.forms_to("revoke")
    }

    fn forms_to(&self, endpoint: &str) -> Vec<HashMap<String, String>> {
        self.forms
            .lock()
            .unwrap()
            .iter()
            .filter(|(to, _)| to == endpoint)
            .map(|(_, form)| form.clone())
            .collect()
    }
}
