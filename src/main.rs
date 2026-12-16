use std::{env, error::Error, time::Duration};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use reqwest::{Client, Url};
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Value, json, value::RawValue};
use tokio::net::TcpListener;

const TABLE: &str = "rust_webhooks";
const INVALID_RECEIPT: &str = "Expected nonblank id and type";

#[derive(Clone)]
struct CefasDb {
    client: Client,
    endpoint: Url,
}

impl CefasDb {
    fn new(endpoint: &str) -> Result<Self, Box<dyn Error>> {
        let mut endpoint = Url::parse(endpoint)?;
        if !matches!(endpoint.scheme(), "http" | "https") || !endpoint.has_host() {
            return Err("CEFAS_URL must be an absolute HTTP or HTTPS URL".into());
        }
        endpoint.set_query(None);
        endpoint.set_fragment(None);
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self { client, endpoint })
    }

    fn url(&self, path: &str) -> Url {
        let mut url = self.endpoint.clone();
        url.set_path(path);
        url
    }

    async fn post(&self, path: &str, payload: Value) -> Result<StatusCode, reqwest::Error> {
        let response = self
            .client
            .post(self.url(path))
            .json(&payload)
            .send()
            .await?;
        Ok(response.status())
    }

    async fn initialize(&self) -> Result<(), Box<dyn Error>> {
        let status = self
            .post(
                "/v1/tables",
                json!({ "name": TABLE, "keySchema": { "pk": "id" } }),
            )
            .await?;
        match status {
            StatusCode::CREATED | StatusCode::CONFLICT => Ok(()),
            _ => Err(format!("CefasDB table creation failed (HTTP {status})").into()),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    #[serde(default, deserialize_with = "deserialize_text")]
    id: String,
    #[serde(default, rename = "type", deserialize_with = "deserialize_text")]
    kind: String,
}

fn deserialize_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    // Match Jackson's conversion of JSON scalars to the webhook's string fields.
    let Some(raw) = Option::<Box<RawValue>>::deserialize(deserializer)? else {
        return Ok(String::new());
    };
    let text = raw.get();
    match text.as_bytes().first() {
        Some(b'"') => serde_json::from_str(text).map_err(de::Error::custom),
        Some(b'-' | b'0'..=b'9' | b't' | b'f') => Ok(text.to_owned()),
        _ => Err(de::Error::custom("Expected a string or scalar JSON value")),
    }
}

fn is_blank(text: &str) -> bool {
    // Java's String.isBlank uses Character.isWhitespace, not Unicode White_Space.
    text.chars().all(|ch| {
        ('\u{001c}'..='\u{001f}').contains(&ch)
            || (ch.is_whitespace()
                && !matches!(ch, '\u{0085}' | '\u{00a0}' | '\u{2007}' | '\u{202f}'))
    })
}

fn json_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

async fn receive(State(db): State<CefasDb>, headers: HeaderMap, body: Bytes) -> Response {
    let supported = match headers.get(header::CONTENT_TYPE) {
        Some(value) => value.to_str().is_ok_and(|value| {
            value.split(';').next().is_some_and(|media_type| {
                media_type.trim().eq_ignore_ascii_case("application/json")
            })
        }),
        None => body.is_empty(),
    };
    if !supported {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }

    let receipt = match serde_json::from_slice::<Option<Receipt>>(&body) {
        Ok(Some(receipt)) if !is_blank(&receipt.id) && !is_blank(&receipt.kind) => receipt,
        Ok(_) => return json_error(StatusCode::BAD_REQUEST, INVALID_RECEIPT),
        Err(_) if body.iter().all(u8::is_ascii_whitespace) => {
            return json_error(StatusCode::BAD_REQUEST, INVALID_RECEIPT);
        }
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let payload = json!({
        "table": TABLE,
        "item": {
            "id": { "S": receipt.id },
            "type": { "S": receipt.kind },
        },
        "condition": "attribute_not_exists(id)",
    });
    match db.post("/v1/PutItem", payload).await {
        Ok(StatusCode::OK) => (StatusCode::CREATED, Json(receipt)).into_response(),
        Ok(StatusCode::PRECONDITION_FAILED) => {
            json_error(StatusCode::CONFLICT, "Webhook already received")
        }
        Ok(status) => {
            eprintln!("CefasDB write returned HTTP {status}");
            StatusCode::BAD_GATEWAY.into_response()
        }
        Err(error) => {
            eprintln!("CefasDB write failed: {}", error.without_url());
            StatusCode::BAD_GATEWAY.into_response()
        }
    }
}

async fn ready(State(db): State<CefasDb>) -> StatusCode {
    match db
        .client
        .get(db.url("/readyz"))
        .timeout(Duration::from_secs(3))
        .send()
        .await
    {
        Ok(response) if response.status() == StatusCode::OK => StatusCode::NO_CONTENT,
        Ok(response) => {
            eprintln!("CefasDB is not ready (HTTP {})", response.status());
            StatusCode::SERVICE_UNAVAILABLE
        }
        Err(error) => {
            eprintln!("CefasDB health check failed: {}", error.without_url());
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

fn app(db: CefasDb) -> Router {
    Router::new()
        .route("/webhooks", post(receive))
        .route("/readyz", get(ready))
        .with_state(db)
}

fn setting(key: &str, default: &str) -> Result<String, env::VarError> {
    match env::var(key) {
        Ok(value) => Ok(value),
        Err(env::VarError::NotPresent) => Ok(default.to_owned()),
        Err(error) => Err(error),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let host = setting("APP_HOST", "127.0.0.1")?;
    let port: u16 = setting("APP_PORT", "8086")?.parse()?;
    let db = CefasDb::new(&setting("CEFAS_URL", "http://127.0.0.1:8080")?)?;
    db.initialize().await?;
    let listener = TcpListener::bind((host.as_str(), port)).await?;
    eprintln!("Listening on http://{}", listener.local_addr()?);
    axum::serve(listener, app(db)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn serve(router: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        url
    }

    #[tokio::test]
    async fn rejects_missing_null_and_blank_fields() {
        let db = serve(Router::new()).await;
        let url = serve(app(CefasDb::new(&db).unwrap())).await;
        for body in [
            "",
            "null",
            "{}",
            r#"{"id":null,"type":"test"}"#,
            r#"{"id":"  ","type":"test"}"#,
        ] {
            let response = Client::new()
                .post(format!("{url}/webhooks"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(
                response.json::<Value>().await.unwrap(),
                json!({ "error": INVALID_RECEIPT })
            );
        }
    }

    #[tokio::test]
    async fn reports_backend_errors_as_unavailable_not_duplicate() {
        let db = serve(
            Router::new()
                .route("/readyz", get(|| async { StatusCode::SERVICE_UNAVAILABLE }))
                .route(
                    "/v1/PutItem",
                    post(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
                ),
        )
        .await;
        let url = serve(app(CefasDb::new(&db).unwrap())).await;
        let client = Client::new();
        let write = client
            .post(format!("{url}/webhooks"))
            .json(&json!({ "id": "event", "type": "test" }))
            .send()
            .await
            .unwrap();
        let ready = client.get(format!("{url}/readyz")).send().await.unwrap();
        assert_eq!(write.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(ready.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
