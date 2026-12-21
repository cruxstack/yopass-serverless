# yopass-serverless

The [Yopass](https://github.com/jhaals/yopass) server on AWS Lambda, with DynamoDB for storage. Upstream's
Rust server runs unmodified; this repo adds the DynamoDB backend and the Lambda entrypoint upstream doesn't
ship. [terraform-aws-yopass](https://github.com/cruxstack/terraform-aws-yopass) deploys it.

## Versions

`v<yopass major>.<yopass minor>.<patch>`: `v17.1.3` runs yopass 17.1.x, and the patch counts this repo's
releases on that line. A daily workflow opens an issue when yopass releases.

Each release attaches `yopass-serverless_lambda_x86_64.zip` and `yopass-serverless_lambda_arm64.zip` for the
`provided.al2023` runtime (handler `bootstrap`).

## Configuration

The server takes upstream's [environment variables](https://github.com/jhaals/yopass/blob/main/docs/server-options.md),
plus `TABLE_NAME`.

| Resource          | Requirement                                                                          |
| ----------------- | ------------------------------------------------------------------------------------ |
| DynamoDB table    | Hash key `id` (string), TTL on `ttl`; the function needs `GetItem`, `PutItem`, `DeleteItem` |
| API Gateway       | REST API with a `{proxy+}` Lambda proxy route and `application/octet-stream` as a binary media type |
| Files (default)   | Stored in the table, base64-encoded: keep `MAX_FILE_SIZE` at or under about 280KB     |
| Files, `FILE_STORE=s3` | Bucket access for the function, and a lifecycle rule to expire objects          |

Webhooks, email and the disk file store are refused at startup: they need background work that a frozen
Lambda environment can't do.

## Migrating from the Go Lambda

Yopass 17.0.0 was the last release with the Go server and its Lambda. This function reads the table it
wrote, so links already sent keep working. `CORS_ALLOWED_ORIGINS` becomes upstream's `CORS_ALLOW_ORIGIN`,
which takes one origin.

## Development

```sh
make dynamodb   # DynamoDB Local on :8000, for the tests
make check      # lint and test
make build-lambda-docker ARCH=arm64 && make e2e ARCH=arm64
```
