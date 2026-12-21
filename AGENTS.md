# Agent Guidelines

## Architecture

- **Upstream**: `yopass-server` (jhaals/yopass, `server/`) as a git dependency pinned to a release tag in
  `Cargo.toml`. Never vendor or patch it; its internal API can change with any tag.
- `src/dynamo.rs`: upstream's `Database` trait on DynamoDB. Item layout matches the Go 17.0.0 Lambda (`id`,
  `secret`, `one_time`, `require_auth`, `ttl`, `revision`) plus `expiration` and `restriction`.
- `src/lambda.rs`: builds the upstream `App` the way upstream's `server::run_with_license` does, minus the
  listener and background work; adapts API Gateway requests (client IP, stage-free path, finishing tracked
  tasks before returning).
- `src/main.rs`: the `bootstrap` binary.

## Tests

- `tests/db_contract.rs` is upstream's generic database contract; keep it in step with the pinned tag.
- `tests/lambda.rs` sends API Gateway REST events through `lambda_http` and the router.
- Both need DynamoDB Local (`make dynamodb`). `make e2e` runs the built `bootstrap` in the Lambda emulator.

## Releases

Every push to `main` releases `v<yopass major.minor>.<patch>` (`scripts/next-version.sh`). Pull request
titles are Conventional Commits.
