#!/usr/bin/env bash
# Runs dist/bootstrap in the Lambda emulator against DynamoDB Local, then drives
# it with API Gateway REST events (scripts/e2e.py).
set -euo pipefail

cd "$(dirname "$0")/.."
arch=${1:-$(uname -m)}
platform=linux/$([[ "$arch" == x86_64 ]] && echo amd64 || echo arm64)
net=yopass-serverless-e2e

cleanup() {
  docker rm -f "$net-rie" "$net-ddb" >/dev/null 2>&1 || true
  docker network rm "$net" >/dev/null 2>&1 || true
}
trap cleanup EXIT
cleanup

docker network create "$net" >/dev/null
docker run -d --rm --name "$net-ddb" --network "$net" -p 8000:8000 \
  amazon/dynamodb-local:latest -jar DynamoDBLocal.jar -inMemory -sharedDb >/dev/null
docker run -d --rm --name "$net-rie" --network "$net" --platform "$platform" -p 9000:8080 \
  -v "$PWD/dist/bootstrap:/var/runtime/bootstrap:ro" \
  -e TABLE_NAME=yopass \
  -e AWS_ENDPOINT_URL_DYNAMODB="http://$net-ddb:8000" \
  -e AWS_ACCESS_KEY_ID=local -e AWS_SECRET_ACCESS_KEY=local -e AWS_REGION=us-east-1 \
  -e MAX_FILE_SIZE=256KB -e CORS_ALLOW_ORIGIN=https://yopass.example.com \
  public.ecr.aws/lambda/provided:al2023 bootstrap >/dev/null
for _ in $(seq 60); do
  curl -s -o /dev/null http://localhost:8000 && curl -s -o /dev/null http://localhost:9000 && break
  sleep 1
done

status=0
python3 -I scripts/e2e.py || status=$?
docker logs "$net-rie" 2>&1 | grep -E 'INIT REPORT' | head -1 || true
exit "$status"
