//! Builds the upstream app for Lambda and adapts API Gateway requests to it.

use crate::dynamo::DynamoDb;
use axum::http::Uri;
use http_body_util::BodyExt;
use lambda_http::request::RequestContext;
use lambda_http::{Error, Request, RequestExt};
use std::net::IpAddr;
use std::sync::Arc;
use tower::ServiceExt;
use yopass_server::app::App;
use yopass_server::audit::AuditLogger;
use yopass_server::auth::{CookieCodec, Oidc, OidcConfig};
use yopass_server::config::Config;
use yopass_server::db::Database;
use yopass_server::files::FileStore;
use yopass_server::files::database::DatabaseFileStore;
use yopass_server::files::s3::S3FileStore;
use yopass_server::handlers::ConnInfo;
use yopass_server::license::License;

/// The table comes from `TABLE_NAME`; everything else from upstream's flags and
/// environment variables.
pub async fn app_from_env(config: &Config) -> Result<App, String> {
    let table = std::env::var("TABLE_NAME").map_err(|_| "TABLE_NAME is required")?;
    let db = Arc::new(DynamoDb::from_env(table).await);
    build(config, License::verify(&config.license_key), db).await
}

/// Mirrors upstream's `server::run_with_license`, minus the listener and the
/// background work a frozen Lambda environment cannot do.
pub async fn build(
    config: &Config,
    license: License,
    db: Arc<dyn Database>,
) -> Result<App, String> {
    if !config.webhook_url.is_empty() || !config.smtp_host.is_empty() {
        // Both deliver from background queues, which stall between invocations.
        return Err("webhooks and email are not supported on Lambda".into());
    }
    config.validate(&license)?;
    let mut settings = config.settings(&license)?;
    settings.asset_path = String::new(); // API only; the website is served separately

    let files: Option<Arc<dyn FileStore>> = match config.file_store.as_str() {
        _ if settings.disable_upload => None,
        "" => Some(Arc::new(DatabaseFileStore::new(db.clone()))),
        // Expire objects with an S3 lifecycle rule; the periodic sweep cannot run here.
        "s3" => Some(Arc::new(
            S3FileStore::new(
                &config.file_store_s3_bucket,
                &config.file_store_s3_prefix,
                &config.file_store_s3_endpoint,
                &config.file_store_s3_region,
            )
            .await,
        )),
        other => return Err(format!("unsupported file store on Lambda: {other:?}")),
    };

    let license_provided = license.currently_valid() || license.expired();
    let mut app = App::new(settings, db, files);
    app.license = license.clone();
    if !config.license_key.is_empty() || license.expires_at.is_some() {
        app.metrics.track_license(license);
    }
    if config.audit_log {
        let path = (!config.audit_log_file.is_empty()).then_some(config.audit_log_file.as_str());
        let logger = AuditLogger::open(path)
            .map_err(|e| format!("failed to initialize audit logger: {e}"))?;
        app.audit_logger = Some(Arc::new(logger));
    }
    if license_provided && !config.oidc_issuer.is_empty() {
        app.oidc = Some(
            Oidc::discover(&OidcConfig {
                issuer: config.oidc_issuer.clone(),
                client_id: config.oidc_client_id.clone(),
                client_secret: config.oidc_client_secret.clone(),
                redirect_url: config.oidc_redirect_url.clone(),
                session_key: config.oidc_session_key.clone(),
                http_client: None,
                endpoint_check: None,
                post_logout_redirect_url: config.post_logout_redirect_url(),
            })
            .await?,
        );
        app.sessions = Some(CookieCodec::derive(
            &config.oidc_session_key,
            "yopass-session",
        ));
        if !config.oidc_session_key.is_empty() {
            app.recipients = Some(CookieCodec::derive(
                &config.oidc_session_key,
                "yopass-recipient",
            ));
        }
    }
    Ok(app)
}

/// Runs one API Gateway request through the router.
pub async fn handle(
    router: axum::Router,
    app: &App,
    mut request: Request,
) -> Result<axum::response::Response, Error> {
    let source_ip = match request.request_context_ref() {
        Some(RequestContext::ApiGatewayV1(ctx)) => ctx.identity.source_ip.clone(),
        Some(RequestContext::ApiGatewayV2(ctx)) => ctx.http.source_ip.clone(),
        _ => None,
    };
    if let Some(peer) = source_ip.and_then(|ip| ip.parse::<IpAddr>().ok()) {
        // API Gateway serves only HTTPS and puts the client in sourceIp.
        request
            .extensions_mut()
            .insert(ConnInfo { peer, tls: true });
    }
    // lambda_http prefixes REST API paths with the stage; route on the path as sent.
    let raw = request.raw_http_path().to_owned();
    if !raw.is_empty() && request.uri().path() != raw {
        let query = request
            .uri()
            .query()
            .map(|q| format!("?{q}"))
            .unwrap_or_default();
        let mut parts = request.uri().clone().into_parts();
        parts.path_and_query = Some(format!("{raw}{query}").parse()?);
        *request.uri_mut() = Uri::from_parts(parts)?;
    }
    let response = router.oneshot(request).await?;

    // Buffered so that one-time file deletion, spawned when the body is
    // dropped, and other tracked work finish before Lambda freezes the
    // environment. lambda_http::run handles one invocation at a time.
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await?.to_bytes();
    app.tasks.close();
    app.tasks.wait().await;
    app.tasks.reopen();
    Ok(axum::response::Response::from_parts(
        parts,
        axum::body::Body::from(bytes),
    ))
}
