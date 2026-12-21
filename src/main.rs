use lambda_http::{Error, Request, service_fn};
use std::sync::Arc;
use yopass_server::app;
use yopass_server::config::Config;
use yopass_serverless::lambda;

#[tokio::main]
async fn main() -> Result<(), Error> {
    let config = Config::parse_env_and_args();
    let filter = yopass_server::util::log_filter(&config.log_level).ok_or("invalid log level")?;
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .without_time()
        .init();

    let app = Arc::new(lambda::app_from_env(&config).await?);
    let router = app::router(app.clone());
    lambda_http::run(service_fn(move |request: Request| {
        let (router, app) = (router.clone(), app.clone());
        async move { lambda::handle(router, &app, request).await }
    }))
    .await
}
