use std::{env, error::Error, time::Duration};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use reqwest::{Client, Url};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;

const TABLE: &str = "products";
const MAX_PRICE_CENTS: i64 = 1_000_000_000;
const MAX_NAME_LENGTH: usize = 200;

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Product {
    id: String,
    name: String,
    price_cents: i64,
}

#[derive(Debug)]
struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn invalid() -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, "Invalid product".into())
}

fn not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "Product not found".into())
}

fn unexpected(status: StatusCode) -> ApiError {
    ApiError(
        StatusCode::BAD_GATEWAY,
        format!("CefasDB returned HTTP {}", status.as_u16()),
    )
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validates a request body. Updates pass the path id; creates read it from the body.
fn parse_product(body: &[u8], id: Option<String>) -> Result<Product, ApiError> {
    let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(body) else {
        return Err(invalid());
    };
    let id = id.unwrap_or_else(|| {
        fields
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    });
    let name = fields
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // as_i64 is None for fractional and out-of-range numbers, so only JSON integers pass.
    match fields.get("priceCents").and_then(Value::as_i64) {
        Some(price_cents)
            if valid_id(&id)
                && !name.trim().is_empty()
                && name.chars().count() <= MAX_NAME_LENGTH
                && (0..=MAX_PRICE_CENTS).contains(&price_cents) =>
        {
            Ok(Product {
                id,
                name: name.to_owned(),
                price_cents,
            })
        }
        _ => Err(invalid()),
    }
}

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

    /// Returns the status and, for HTTP 200, the decoded body.
    async fn call(&self, path: &str, payload: Value) -> Result<(StatusCode, Value), ApiError> {
        let failed = |error: reqwest::Error| {
            eprintln!("CefasDB {path} failed: {}", error.without_url());
            ApiError(StatusCode::BAD_GATEWAY, "CefasDB request failed".into())
        };
        let response = self
            .client
            .post(self.url(path))
            .json(&payload)
            .send()
            .await
            .map_err(failed)?;
        let status = response.status();
        if status != StatusCode::OK {
            return Ok((status, Value::Null));
        }
        Ok((status, response.json().await.map_err(failed)?))
    }

    async fn initialize(&self) -> Result<(), Box<dyn Error>> {
        let (status, _) = self
            .call(
                "/v1/tables",
                json!({ "name": TABLE, "keySchema": { "pk": "id" } }),
            )
            .await
            .map_err(|error| error.1)?;
        match status {
            StatusCode::CREATED | StatusCode::CONFLICT => Ok(()),
            _ => Err(format!("CefasDB table creation failed (HTTP {status})").into()),
        }
    }

    /// Returns false when the write condition fails.
    async fn write(&self, product: &Product, condition: &str) -> Result<bool, ApiError> {
        let payload = json!({
            "table": TABLE,
            "condition": condition,
            "item": {
                "id": { "S": product.id },
                "name": { "S": product.name },
                "priceCents": { "N": product.price_cents.to_string() },
            },
        });
        match self.call("/v1/PutItem", payload).await? {
            (StatusCode::OK, _) => Ok(true),
            (StatusCode::PRECONDITION_FAILED, _) => Ok(false),
            (status, _) => Err(unexpected(status)),
        }
    }
}

fn key(id: &str) -> Value {
    json!({ "id": { "S": id } })
}

fn stored_product(id: String, item: &Value) -> Option<Product> {
    Some(Product {
        name: item.pointer("/name/S")?.as_str()?.to_owned(),
        price_cents: item.pointer("/priceCents/N")?.as_str()?.parse().ok()?,
        id,
    })
}

async fn create(State(db): State<CefasDb>, body: Bytes) -> Result<Response, ApiError> {
    let product = parse_product(&body, None)?;
    if !db.write(&product, "attribute_not_exists(id)").await? {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Product already exists".into(),
        ));
    }
    let location = format!("/products/{}", product.id);
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(product),
    )
        .into_response())
}

async fn read(
    State(db): State<CefasDb>,
    Path(id): Path<String>,
) -> Result<Json<Product>, ApiError> {
    if !valid_id(&id) {
        return Err(not_found());
    }
    let payload = json!({ "table": TABLE, "key": key(&id), "consistency": "strong" });
    let (status, body) = db.call("/v1/GetItem", payload).await?;
    match body.get("found").and_then(Value::as_bool) {
        Some(true) => stored_product(id, &body["item"])
            .map(Json)
            .ok_or_else(|| ApiError(StatusCode::BAD_GATEWAY, "Invalid stored product".into())),
        Some(false) => Err(not_found()),
        None => Err(unexpected(status)),
    }
}

async fn update(
    State(db): State<CefasDb>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<Product>, ApiError> {
    if !valid_id(&id) {
        return Err(not_found());
    }
    let product = parse_product(&body, Some(id))?;
    if !db.write(&product, "attribute_exists(id)").await? {
        return Err(not_found());
    }
    Ok(Json(product))
}

async fn delete(State(db): State<CefasDb>, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    if !valid_id(&id) {
        return Err(not_found());
    }
    let payload = json!({ "table": TABLE, "key": key(&id), "condition": "attribute_exists(id)" });
    match db.call("/v1/DeleteItem", payload).await? {
        (StatusCode::OK, _) => Ok(StatusCode::NO_CONTENT),
        (StatusCode::PRECONDITION_FAILED, _) => Err(not_found()),
        (status, _) => Err(unexpected(status)),
    }
}

async fn ready(State(db): State<CefasDb>) -> Result<StatusCode, ApiError> {
    let response = db
        .client
        .get(db.url("/readyz"))
        .timeout(Duration::from_secs(3))
        .send()
        .await;
    match response {
        Ok(response) if response.status() == StatusCode::OK => Ok(StatusCode::NO_CONTENT),
        _ => Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "CefasDB is not ready".into(),
        )),
    }
}

fn app(db: CefasDb) -> Router {
    Router::new()
        .route("/products", post(create))
        .route("/products/{id}", get(read).put(update).delete(delete))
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
    let host = setting("HOST", "127.0.0.1")?;
    let port: u16 = setting("PORT", "8086")?.parse()?;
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

    async fn app_with(db: Router) -> String {
        let db = serve(db).await;
        serve(app(CefasDb::new(&db).unwrap())).await
    }

    #[test]
    fn parses_valid_products_and_rejects_invalid_ones() {
        let product = parse_product(
            br#"{"id":"pen-01","name":"Blue pen","priceCents":299}"#,
            None,
        );
        assert_eq!(
            product.unwrap(),
            Product {
                id: "pen-01".into(),
                name: "Blue pen".into(),
                price_cents: 299
            }
        );
        let update = parse_product(
            br#"{"id":"x","name":"Pen","priceCents":0}"#,
            Some("pen".into()),
        );
        assert_eq!(update.unwrap().id, "pen");
        for body in [
            "",
            "null",
            "[]",
            "{}",
            r#"{"id":"pen 01","name":"Pen","priceCents":1}"#,
            r#"{"id":"pen","name":"  ","priceCents":1}"#,
            r#"{"id":"pen","name":"Pen","priceCents":"1"}"#,
            r#"{"id":"pen","name":"Pen","priceCents":1.5}"#,
            r#"{"id":"pen","name":"Pen","priceCents":-1}"#,
            r#"{"id":"pen","name":"Pen","priceCents":1000000001}"#,
        ] {
            assert!(parse_product(body.as_bytes(), None).is_err(), "{body}");
        }
    }

    #[tokio::test]
    async fn maps_failed_conditions_to_conflict_and_not_found() {
        let url = app_with(
            Router::new()
                .route(
                    "/v1/PutItem",
                    post(|| async { StatusCode::PRECONDITION_FAILED }),
                )
                .route(
                    "/v1/DeleteItem",
                    post(|| async { StatusCode::PRECONDITION_FAILED }),
                )
                .route(
                    "/v1/GetItem",
                    post(|| async { Json(json!({ "found": false })) }),
                ),
        )
        .await;
        let client = Client::new();
        let product = json!({ "id": "pen", "name": "Pen", "priceCents": 1 });
        let create = client
            .post(format!("{url}/products"))
            .json(&product)
            .send()
            .await
            .unwrap();
        let update = client
            .put(format!("{url}/products/pen"))
            .json(&product)
            .send()
            .await
            .unwrap();
        let delete = client
            .delete(format!("{url}/products/pen"))
            .send()
            .await
            .unwrap();
        let read = client
            .get(format!("{url}/products/pen"))
            .send()
            .await
            .unwrap();
        assert_eq!(create.status(), StatusCode::CONFLICT);
        assert_eq!(update.status(), StatusCode::NOT_FOUND);
        assert_eq!(delete.status(), StatusCode::NOT_FOUND);
        assert_eq!(read.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            read.json::<Value>().await.unwrap(),
            json!({ "error": "Product not found" })
        );
    }

    #[tokio::test]
    async fn reports_backend_errors_as_bad_gateway_and_not_ready() {
        let url = app_with(
            Router::new()
                .route("/readyz", get(|| async { StatusCode::SERVICE_UNAVAILABLE }))
                .route(
                    "/v1/PutItem",
                    post(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
                ),
        )
        .await;
        let client = Client::new();
        let write = client
            .post(format!("{url}/products"))
            .json(&json!({ "id": "pen", "name": "Pen", "priceCents": 1 }))
            .send()
            .await
            .unwrap();
        let ready = client.get(format!("{url}/readyz")).send().await.unwrap();
        assert_eq!(write.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(ready.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
