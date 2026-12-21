//! API Gateway REST events through lambda_http, the adapter and the upstream
//! router, against DynamoDB Local.

mod common;

use aws_sdk_dynamodb::types::AttributeValue;
use axum::body::Bytes;
use axum::http::HeaderMap;
use base64::prelude::*;
use clap::Parser;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use yopass_server::app::{self, App};
use yopass_server::config::Config;
use yopass_server::license::License;
use yopass_server::util::generate_id;
use yopass_serverless::lambda;

const ORIGIN: &str = "https://yopass.example.com";
const PGP_MESSAGE: &str = "-----BEGIN PGP MESSAGE-----\nVersion: OpenPGP.js v4.10.8\nComment: https://openpgpjs.org\n\nwy4ECQMIRthQ3aO85NvgAfASIX3dTwsFVt0gshPu7n1tN05e8rpqxOk6PYNm\nxtt90k4BqHuTCLNlFRJjuiuE8zdIc+j5zTN5zihxUReVqokeqULLOx2FBMHZ\nsbfqaG/iDbp+qDOc98IagMyPrEqKDxnhVVOraXy5dD9RDsntLso=\n=0vwU\n-----END PGP MESSAGE-----";

struct Api {
    router: axum::Router,
    app: Arc<App>,
}

fn config(extra: &[&str]) -> Config {
    let mut args = vec![
        "bootstrap",
        "--max-file-size",
        "256KB",
        "--cors-allow-origin",
        ORIGIN,
    ];
    args.extend_from_slice(extra);
    Config::try_parse_from(args).unwrap()
}

async fn api() -> Api {
    let built = lambda::build(&config(&[]), License::default(), common::dynamo()).await;
    let app = Arc::new(built.unwrap());
    Api {
        router: app::router(app.clone()),
        app,
    }
}

struct Reply {
    status: u16,
    headers: HeaderMap,
    body: Bytes,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

impl Api {
    async fn call(&self, method: &str, path: &str, headers: Value, body: Option<&[u8]>) -> Reply {
        let mut headers = headers.as_object().cloned().unwrap_or_default();
        headers.insert("Origin".into(), ORIGIN.into());
        let binary = headers
            .get("Content-Type")
            .is_some_and(|v| v == "application/octet-stream");
        let multi: serde_json::Map<String, Value> = headers
            .iter()
            .map(|(k, v)| (k.clone(), json!([v])))
            .collect();
        let event = json!({
            "resource": "/{proxy+}",
            "path": path,
            "httpMethod": method,
            "headers": headers,
            "multiValueHeaders": multi,
            "pathParameters": {"proxy": path.trim_start_matches('/')},
            "requestContext": {
                "resourcePath": "/{proxy+}",
                "httpMethod": method,
                "path": format!("/live{path}"),
                "stage": "live",
                "requestId": generate_id(),
                "accountId": "123456789012",
                "apiId": "test",
                "identity": {"sourceIp": "203.0.113.7"},
            },
            "body": body.map(|b| if binary {
                BASE64_STANDARD.encode(b)
            } else {
                String::from_utf8(b.to_vec()).unwrap()
            }),
            "isBase64Encoded": binary,
        });
        let request = lambda_http::request::from_str(&event.to_string()).unwrap();
        let response = lambda::handle(self.router.clone(), &self.app, request)
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        Reply {
            status: parts.status.as_u16(),
            headers: parts.headers,
            body: body.collect().await.unwrap().to_bytes(),
        }
    }

    async fn create_file(&self, content: &[u8]) -> Reply {
        let headers = json!({
            "Content-Type": "application/octet-stream",
            "Content-Length": content.len().to_string(),
            "X-Yopass-Expiration": "3600",
            "X-Yopass-OneTime": "true",
        });
        self.call("POST", "/create/file", headers, Some(content))
            .await
    }
}

#[tokio::test]
async fn config_reports_limits_and_cors() {
    let api = api().await;
    let reply = api.call("GET", "/config", json!({}), None).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json()["MAX_FILE_SIZE"], "256KB");
    assert_eq!(reply.headers["access-control-allow-origin"], ORIGIN);
}

#[tokio::test]
async fn one_time_secrets_are_delivered_once() {
    let api = api().await;
    let body = json!({"message": PGP_MESSAGE, "expiration": 3600, "one_time": true});
    let created = api
        .call(
            "POST",
            "/create/secret",
            json!({"Content-Type": "application/json"}),
            Some(body.to_string().as_bytes()),
        )
        .await;
    assert_eq!(created.status, 200);
    let id = created.json()["message"].as_str().unwrap().to_owned();
    let first = api
        .call("GET", &format!("/secret/{id}"), json!({}), None)
        .await;
    assert_eq!(first.status, 200);
    assert_eq!(first.json()["message"], PGP_MESSAGE);
    let second = api
        .call("GET", &format!("/secret/{id}"), json!({}), None)
        .await;
    assert_eq!(second.status, 404);
}

#[tokio::test]
async fn files_round_trip_and_their_data_is_gone_on_return() {
    let api = api().await;
    let content = encrypted_looking(250 * 1024);
    let created = api.create_file(&content).await;
    assert_eq!(created.status, 200, "{:?}", created.body);
    let id = created.json()["message"].as_str().unwrap().to_owned();
    let path = format!("/file/{id}");
    let accept = json!({"Accept": "application/octet-stream"});
    let download = api.call("GET", &path, accept.clone(), None).await;
    assert_eq!(download.status, 200);
    assert_eq!(download.body, content);
    assert_eq!(api.call("GET", &path, accept, None).await.status, 404);

    let items = common::client()
        .scan()
        .table_name(common::TABLE)
        .send()
        .await
        .unwrap()
        .items
        .unwrap_or_default();
    let left = items
        .iter()
        .filter_map(|item| item.get("id")?.as_s().ok())
        .filter(|key| key.contains(&id) && !is_claim_marker(&items, key))
        .count();
    assert_eq!(left, 0, "file data outlived the invocation");
}

#[tokio::test]
async fn oversized_files_are_refused() {
    let api = api().await;
    let reply = api.create_file(&encrypted_looking(300 * 1024)).await;
    assert_eq!(reply.status, 413);
}

/// Items the Go 17.0.0 Lambda wrote have no `expiration` attribute.
#[tokio::test]
async fn go_lambda_items_stay_readable() {
    let api = api().await;
    let id = generate_id();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    common::client()
        .put_item()
        .table_name(common::TABLE)
        .item("id", AttributeValue::S(id.clone()))
        .item("secret", AttributeValue::S(PGP_MESSAGE.into()))
        .item("one_time", AttributeValue::Bool(true))
        .item("require_auth", AttributeValue::Bool(false))
        .item("ttl", AttributeValue::N((now + 3600).to_string()))
        .item("revision", AttributeValue::S(generate_id()))
        .send()
        .await
        .unwrap();
    let first = api
        .call("GET", &format!("/secret/{id}"), json!({}), None)
        .await;
    assert_eq!(first.status, 200);
    assert_eq!(first.json()["message"], PGP_MESSAGE);
    let second = api
        .call("GET", &format!("/secret/{id}"), json!({}), None)
        .await;
    assert_eq!(second.status, 404);
}

#[tokio::test]
async fn unsupported_features_fail_at_startup() {
    for extra in [
        &["--webhook-url", "https://hooks.example.com"][..],
        &[
            "--smtp-host",
            "smtp.example.com",
            "--smtp-from",
            "a@example.com",
        ][..],
        &["--file-store", "disk"][..],
    ] {
        let built = lambda::build(&config(extra), License::default(), common::dynamo()).await;
        assert!(built.is_err(), "{extra:?} was accepted");
    }
}

/// A claimed key leaves a secret-free marker for up to a minute.
fn is_claim_marker(items: &[std::collections::HashMap<String, AttributeValue>], key: &str) -> bool {
    items.iter().any(|item| {
        item.get("id")
            .and_then(|v| v.as_s().ok())
            .map(String::as_str)
            == Some(key)
            && !item.contains_key("secret")
    })
}

/// Starts like an OpenPGP SKESK packet, which is all the server checks.
fn encrypted_looking(size: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut out = vec![0xc3];
    out.extend((1..size).map(|_| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as u8
    }));
    out
}
