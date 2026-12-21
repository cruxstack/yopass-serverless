//! DynamoDB backend for yopass-server. Item layout matches the Go 17.0.0
//! Lambda (id, secret, one_time, require_auth, ttl, revision), so its table and
//! outstanding links keep working. `expiration` (the original lifetime) and
//! `restriction` are added for the Rust contract.

use async_trait::async_trait;
use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::error::{DisplayErrorContext, ProvideErrorMetadata, SdkError};
use aws_sdk_dynamodb::types::AttributeValue;
use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use yopass_server::db::{Authorize, Database, DbError, Secret, UpdateFn};
use yopass_server::util::generate_id;

type Item = HashMap<String, AttributeValue>;

const UPDATE_RETRIES: usize = 5;
const CLAIM_MARKER_TTL: i32 = 60;
const LIVE: &str = "attribute_exists(id) AND #ttl > :now AND revision = :revision";

pub struct DynamoDb {
    client: Client,
    table: String,
}

impl DynamoDb {
    pub fn new(client: Client, table: impl Into<String>) -> Self {
        Self {
            client,
            table: table.into(),
        }
    }

    /// Honors AWS_ENDPOINT_URL_DYNAMODB, so DynamoDB Local works unchanged.
    pub async fn from_env(table: impl Into<String>) -> Self {
        let timeouts = aws_config::timeout::TimeoutConfig::builder()
            .operation_timeout(Duration::from_secs(2))
            .build();
        let config = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .timeout_config(timeouts)
            .load()
            .await;
        Self::new(Client::new(&config), table)
    }

    async fn get_item(&self, key: &str) -> Result<Option<Item>, DbError> {
        let out = self
            .client
            .get_item()
            .table_name(&self.table)
            .set_key(Some(key_of(key)))
            .consistent_read(true)
            .send()
            .await
            .map_err(backend)?;
        Ok(out.item)
    }

    /// Expired records are gone even while DynamoDB's asynchronous TTL keeps them.
    async fn read(&self, key: &str) -> Result<(Item, Secret), DbError> {
        let item = self.get_item(key).await?.ok_or(DbError::NotFound)?;
        let ttl = num(&item, "ttl").ok_or(DbError::NotFound)?;
        let message = match item.get("secret") {
            Some(AttributeValue::S(s)) => s.clone(),
            _ => return Err(DbError::NotFound),
        };
        let now = now_secs();
        if ttl <= now || ttl > now + i64::from(i32::MAX) {
            return Err(DbError::NotFound);
        }
        let expiration = num(&item, "expiration").unwrap_or(ttl - now) as i32;
        let secret = Secret {
            expiration,
            message,
            one_time: boolean(&item, "one_time"),
            require_auth: boolean(&item, "require_auth"),
            restriction: match item.get("restriction") {
                Some(AttributeValue::S(s)) => Some(s.clone()),
                _ => None,
            },
        };
        Ok((item, secret))
    }

    /// Replaces the record with a short-lived, secret-free marker. An SDK retry
    /// of an applied write fails its own condition; the marker's revision tells.
    async fn claim(&self, key: &str, condition: &str, values: Item) -> Result<(), DbError> {
        let mut marker = item_of(
            key,
            &Secret {
                expiration: CLAIM_MARKER_TTL,
                ..Secret::default()
            },
        );
        marker.remove("secret");
        marker.remove("expiration");
        let revision = marker["revision"].clone();
        let mut put = self
            .client
            .put_item()
            .table_name(&self.table)
            .set_item(Some(marker))
            .condition_expression(condition);
        if condition.contains("#ttl") {
            put = put.expression_attribute_names("#ttl", "ttl");
        }
        if !values.is_empty() {
            put = put.set_expression_attribute_values(Some(values));
        }
        if let Err(error) = put.send().await {
            let current = self.get_item(key).await?;
            if !current.is_some_and(|c| c.get("revision") == Some(&revision)) {
                return Err(if conditional_failed(&error) {
                    DbError::NotFound
                } else {
                    backend(error)
                });
            }
        }
        // Best effort: TTL removes a leftover marker. Never delete a replacement.
        let _ = self
            .client
            .delete_item()
            .table_name(&self.table)
            .set_key(Some(key_of(key)))
            .condition_expression("revision = :revision")
            .expression_attribute_values(":revision", revision)
            .send()
            .await;
        Ok(())
    }

    async fn claim_revision(&self, key: &str, item: &Item) -> Result<(), DbError> {
        let revision = item.get("revision").cloned().ok_or(DbError::NotFound)?;
        let values = HashMap::from([
            (":now".to_owned(), AttributeValue::N(now_secs().to_string())),
            (":revision".to_owned(), revision),
        ]);
        self.claim(key, LIVE, values).await
    }
}

#[async_trait]
impl Database for DynamoDb {
    async fn status(&self, key: &str) -> Result<Secret, DbError> {
        Ok(self.read(key).await?.1)
    }

    async fn get_authorized(&self, key: &str, authorize: &Authorize) -> Result<Secret, DbError> {
        let (item, secret) = self.read(key).await?;
        // A revisionless (legacy) snapshot cannot be claimed safely: fail closed.
        if secret.one_time && !has_revision(&item) {
            return Err(DbError::NotFound);
        }
        authorize(&secret).map_err(DbError::Aborted)?;
        if secret.one_time {
            self.claim_revision(key, &item).await?;
        }
        Ok(secret)
    }

    async fn delete_authorized(&self, key: &str, authorize: &Authorize) -> Result<(), DbError> {
        let (item, secret) = self.read(key).await?;
        if !has_revision(&item) {
            return Err(DbError::NotFound);
        }
        authorize(&secret).map_err(DbError::Aborted)?;
        self.claim_revision(key, &item).await
    }

    async fn put(&self, key: &str, secret: &Secret) -> Result<(), DbError> {
        require_lifetime(secret)?;
        self.client
            .put_item()
            .table_name(&self.table)
            .set_item(Some(item_of(key, secret)))
            .send()
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn create(&self, key: &str, secret: &Secret) -> Result<bool, DbError> {
        require_lifetime(secret)?;
        let item = item_of(key, secret);
        let revision = item["revision"].clone();
        let result = self
            .client
            .put_item()
            .table_name(&self.table)
            .set_item(Some(item))
            .condition_expression("attribute_not_exists(secret) OR #ttl <= :now")
            .expression_attribute_names("#ttl", "ttl")
            .expression_attribute_values(":now", AttributeValue::N(now_secs().to_string()))
            .send()
            .await;
        match result {
            Ok(_) => Ok(true),
            Err(error) => {
                let current = self.get_item(key).await?;
                if current.is_some_and(|c| c.get("revision") == Some(&revision)) {
                    Ok(true)
                } else if conditional_failed(&error) {
                    Ok(false)
                } else {
                    Err(backend(error))
                }
            }
        }
    }

    async fn delete(&self, key: &str) -> Result<bool, DbError> {
        match self
            .claim(key, "attribute_exists(secret)", HashMap::new())
            .await
        {
            Ok(()) => Ok(true),
            Err(DbError::NotFound) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Compare-and-swap on revision. Updates may shorten retention, never extend it.
    async fn update(&self, key: &str, update: &UpdateFn) -> Result<(), DbError> {
        for _ in 0..UPDATE_RETRIES {
            let (old, secret) = self.read(key).await?;
            if !has_revision(&old) {
                return Err(DbError::NotFound);
            }
            let updated = update(secret)?;
            require_lifetime(&updated)?;
            let mut item = item_of(key, &updated);
            if num(&item, "ttl") > num(&old, "ttl") {
                item.insert("ttl".into(), old["ttl"].clone());
            }
            let revision = item["revision"].clone();
            let result = self
                .client
                .put_item()
                .table_name(&self.table)
                .set_item(Some(item))
                .condition_expression(LIVE)
                .expression_attribute_names("#ttl", "ttl")
                .expression_attribute_values(":now", AttributeValue::N(now_secs().to_string()))
                .expression_attribute_values(":revision", old["revision"].clone())
                .send()
                .await;
            let Err(error) = result else { return Ok(()) };
            let current = self.get_item(key).await?;
            if current.is_some_and(|c| c.get("revision") == Some(&revision)) {
                return Ok(());
            }
            if !conditional_failed(&error) {
                return Err(backend(error));
            }
        }
        Err(DbError::Backend(format!(
            "DynamoDB update contention exceeded {UPDATE_RETRIES} attempts"
        )))
    }

    async fn health(&self) -> Result<(), DbError> {
        self.get_item("health-check").await.map(|_| ())
    }
}

fn require_lifetime(secret: &Secret) -> Result<(), DbError> {
    if secret.expiration <= 0 {
        return Err(DbError::Backend(
            "refusing to store a value without a positive lifetime".into(),
        ));
    }
    Ok(())
}

fn key_of(key: &str) -> Item {
    HashMap::from([("id".to_owned(), AttributeValue::S(key.to_owned()))])
}

/// A fresh revision on every write prevents ABA, including delete-and-recreate.
fn item_of(key: &str, secret: &Secret) -> Item {
    let mut item = HashMap::from([
        ("id".to_owned(), AttributeValue::S(key.to_owned())),
        (
            "secret".to_owned(),
            AttributeValue::S(secret.message.clone()),
        ),
        ("one_time".to_owned(), AttributeValue::Bool(secret.one_time)),
        (
            "require_auth".to_owned(),
            AttributeValue::Bool(secret.require_auth),
        ),
        (
            "ttl".to_owned(),
            AttributeValue::N(expiry(secret.expiration).to_string()),
        ),
        (
            "expiration".to_owned(),
            AttributeValue::N(secret.expiration.to_string()),
        ),
        ("revision".to_owned(), AttributeValue::S(generate_id())),
    ]);
    if let Some(restriction) = &secret.restriction {
        item.insert("restriction".into(), AttributeValue::S(restriction.clone()));
    }
    item
}

fn has_revision(item: &Item) -> bool {
    matches!(item.get("revision"), Some(AttributeValue::S(s)) if !s.is_empty())
}

fn num(item: &Item, name: &str) -> Option<i64> {
    match item.get(name) {
        Some(AttributeValue::N(n)) => n.parse().ok(),
        _ => None,
    }
}

fn boolean(item: &Item, name: &str) -> bool {
    matches!(item.get(name), Some(AttributeValue::Bool(true)))
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// Rounded up to whole seconds (DynamoDB TTL's unit), so nothing expires early.
fn expiry(lifetime: i32) -> i64 {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default();
    (now_ms + i64::from(lifetime) * 1000 + 999) / 1000
}

fn conditional_failed<E: ProvideErrorMetadata, R>(error: &SdkError<E, R>) -> bool {
    error.code() == Some("ConditionalCheckFailedException")
}

fn backend<E: std::error::Error + 'static, R: std::fmt::Debug + 'static>(
    error: SdkError<E, R>,
) -> DbError {
    DbError::Backend(DisplayErrorContext(error).to_string())
}
