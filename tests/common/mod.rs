#![allow(dead_code)]

use aws_sdk_dynamodb::config::{BehaviorVersion, Credentials, Region};
use aws_sdk_dynamodb::types::{
    AttributeDefinition, BillingMode, KeySchemaElement, KeyType, ScalarAttributeType,
};
use std::sync::{Arc, Once};
use yopass_server::db::memory::MemoryDb;
use yopass_server::db::{Database, Secret};
use yopass_serverless::dynamo::DynamoDb;

pub const TABLE: &str = "yopass-test";

/// DynamoDB Local at DYNAMODB_ENDPOINT (default http://localhost:8000).
pub fn client() -> aws_sdk_dynamodb::Client {
    let endpoint =
        std::env::var("DYNAMODB_ENDPOINT").unwrap_or_else(|_| "http://localhost:8000".into());
    let config = aws_sdk_dynamodb::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new("us-east-1"))
        .endpoint_url(endpoint)
        .credentials_provider(Credentials::new("local", "local", None, None, "test"))
        .build();
    aws_sdk_dynamodb::Client::from_conf(config)
}

pub fn dynamo() -> Arc<DynamoDb> {
    static ONCE: Once = Once::new();
    // Tests run on several runtimes; create the table once from a thread of its own.
    ONCE.call_once(|| {
        std::thread::spawn(|| {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let _ = client()
                    .create_table()
                    .table_name(TABLE)
                    .billing_mode(BillingMode::PayPerRequest)
                    .attribute_definitions(
                        AttributeDefinition::builder()
                            .attribute_name("id")
                            .attribute_type(ScalarAttributeType::S)
                            .build()
                            .unwrap(),
                    )
                    .key_schema(
                        KeySchemaElement::builder()
                            .attribute_name("id")
                            .key_type(KeyType::Hash)
                            .build()
                            .unwrap(),
                    )
                    .send()
                    .await;
            })
        })
        .join()
        .unwrap();
    });
    Arc::new(DynamoDb::new(client(), TABLE))
}

pub fn backends() -> Vec<(&'static str, Arc<dyn Database>)> {
    vec![
        ("memory", Arc::new(MemoryDb::new())),
        ("dynamodb", dynamo()),
    ]
}

pub fn secret(message: &str, one_time: bool) -> Secret {
    Secret {
        message: message.into(),
        expiration: 60,
        one_time,
        require_auth: false,
        ..Secret::default()
    }
}

pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(future))
}
