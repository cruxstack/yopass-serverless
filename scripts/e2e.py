"""Drives dist/bootstrap in the Lambda emulator with API Gateway REST events.

Run through scripts/e2e.sh. Needs gpg."""

import base64
import json
import os
import subprocess
import sys
import time
import urllib.request

RIE = "http://localhost:9000/2015-03-31/functions/function/invocations"
DDB = "http://localhost:8000"
ORIGIN = "https://yopass.example.com"
PASS = "poc-passphrase"
results = []


def check(name, ok, detail=""):
    results.append((name, ok))
    print(f"{'PASS' if ok else 'FAIL'}  {name}  {detail}")


def ddb(target, payload):
    req = urllib.request.Request(
        DDB,
        data=json.dumps(payload).encode(),
        headers={
            "Content-Type": "application/x-amz-json-1.0",
            "X-Amz-Target": f"DynamoDB_20120810.{target}",
            "Authorization": "AWS4-HMAC-SHA256 Credential=local/20261221/us-east-1/dynamodb/aws4_request, SignedHeaders=host, Signature=x",
        },
    )
    try:
        with urllib.request.urlopen(req) as r:
            return json.loads(r.read() or b"{}")
    except urllib.error.HTTPError as e:
        return json.loads(e.read() or b"{}")


def invoke(method, path, headers=None, body=b"", binary=False):
    headers = {"Origin": ORIGIN, **(headers or {})}
    event = {
        "resource": "/{proxy+}",
        "path": path,
        "httpMethod": method,
        "headers": headers,
        "multiValueHeaders": {k: [v] for k, v in headers.items()},
        "queryStringParameters": None,
        "multiValueQueryStringParameters": None,
        "pathParameters": {"proxy": path.lstrip("/")},
        "stageVariables": None,
        "requestContext": {
            "resourcePath": "/{proxy+}",
            "httpMethod": method,
            "path": f"/live{path}",
            "stage": "live",
            "requestId": f"poc-{time.time_ns()}",
            "accountId": "123456789012",
            "apiId": "pocapi",
            "identity": {"sourceIp": "203.0.113.7", "userAgent": "poc"},
            "protocol": "HTTP/1.1",
            "requestTimeEpoch": int(time.time() * 1000),
        },
        "body": base64.b64encode(body).decode() if binary else (body.decode() if body else None),
        "isBase64Encoded": binary,
    }
    t = time.monotonic()
    req = urllib.request.Request(RIE, data=json.dumps(event).encode())
    with urllib.request.urlopen(req) as r:
        out = json.loads(r.read())
    ms = (time.monotonic() - t) * 1000
    raw = out.get("body") or ""
    data = base64.b64decode(raw) if out.get("isBase64Encoded") else raw.encode()
    hdrs = {k.lower(): v for k, v in (out.get("headers") or {}).items()}
    hdrs.update({k.lower(): v[-1] for k, v in (out.get("multiValueHeaders") or {}).items() if v})
    return out.get("statusCode"), hdrs, data, out.get("isBase64Encoded"), ms


def gpg(args, data):
    return subprocess.run(
        ["gpg", "--batch", "--yes", "--quiet", "--pinentry-mode", "loopback", "--passphrase", PASS, *args],
        input=data, capture_output=True, check=True,
    ).stdout


def main():
    ddb("CreateTable", {"TableName": "yopass", "BillingMode": "PAY_PER_REQUEST",
                        "AttributeDefinitions": [{"AttributeName": "id", "AttributeType": "S"}],
                        "KeySchema": [{"AttributeName": "id", "KeyType": "HASH"}]})
    status, hdrs, data, _, ms = invoke("GET", "/config")
    cfg = json.loads(data)
    check("GET /config", status == 200 and cfg.get("MAX_FILE_SIZE") == "256KB",
          f"status={status} MAX_FILE_SIZE={cfg.get('MAX_FILE_SIZE')} acao={hdrs.get('access-control-allow-origin')} {ms:.0f}ms")

    status, hdrs, _, _, _ = invoke("OPTIONS", "/create/file", {
        "Access-Control-Request-Method": "POST",
        "Access-Control-Request-Headers": "content-type,x-yopass-expiration,x-yopass-onetime"})
    check("OPTIONS /create/file preflight", status in (200, 204) and "access-control-allow-headers" in hdrs,
          f"status={status} allow-headers={hdrs.get('access-control-allow-headers')}")

    armored = gpg(["--symmetric", "--armor"], b"hello from the rust lambda").decode()
    status, _, data, _, ms = invoke("POST", "/create/secret", {"Content-Type": "application/json"},
                                    json.dumps({"message": armored, "expiration": 3600, "one_time": True}).encode())
    sid = json.loads(data).get("message") if status == 200 else None
    check("POST /create/secret", bool(sid), f"status={status} id={sid} {ms:.0f}ms")
    status, _, data, _, _ = invoke("GET", f"/secret/{sid}")
    got = json.loads(data).get("message") if status == 200 else None
    check("GET /secret/{id} first read", got == armored and gpg(["--decrypt"], got.encode()) == b"hello from the rust lambda",
          f"status={status}")
    status, _, _, _, _ = invoke("GET", f"/secret/{sid}")
    check("GET /secret/{id} second read is 404 (one-time)", status == 404, f"status={status}")

    plain = os.urandom(250 * 1024)
    enc = gpg(["--symmetric", "--compress-algo", "none"], plain)
    status, _, data, _, ms = invoke("POST", "/create/file", {
        "Content-Type": "application/octet-stream", "X-Yopass-Expiration": "3600", "X-Yopass-OneTime": "true",
        "Content-Length": str(len(enc))}, enc, binary=True)
    fid = json.loads(data).get("message") if status == 200 else None
    check("POST /create/file 250KB", bool(fid), f"status={status} encrypted={len(enc)}B first_byte=0x{enc[0]:02x} id={fid} {ms:.0f}ms body={data[:80]!r}")
    status, _, data, _, _ = invoke("GET", f"/file/{fid}/status")
    check("GET /file/{id}/status", status == 200, f"status={status} {data[:60]!r}")
    status, hdrs, data, b64, ms = invoke("GET", f"/file/{fid}", {"Accept": "application/octet-stream"})
    check("GET /file/{id} bytes match and decrypt", status == 200 and data == enc and gpg(["--decrypt"], data) == plain,
          f"status={status} isBase64Encoded={b64} len={len(data)} ctype={hdrs.get('content-type')} {ms:.0f}ms")
    status, _, _, _, _ = invoke("GET", f"/file/{fid}", {"Accept": "application/octet-stream"})
    check("GET /file/{id} second read is 404", status == 404, f"status={status}")
    items = ddb("Scan", {"TableName": "yopass", "ProjectionExpression": "id"}).get("Items", [])
    left = [i["id"]["S"] for i in items if fid in i["id"]["S"]]
    check("one-time file blob deleted before invocation returned", not left, f"leftover={left}")

    big = gpg(["--symmetric", "--compress-algo", "none"], os.urandom(300 * 1024))
    status, _, data, _, _ = invoke("POST", "/create/file", {
        "Content-Type": "application/octet-stream", "X-Yopass-Expiration": "3600", "X-Yopass-OneTime": "true",
        "Content-Length": str(len(big))}, big, binary=True)
    check("POST /create/file 300KB rejected by MAX_FILE_SIZE", status == 413, f"status={status} {data[:60]!r}")

    legacy_id = "Go17LegacyItem" + str(time.time_ns())[-8:]
    legacy = gpg(["--symmetric", "--armor"], b"written by the go lambda").decode()
    ddb("PutItem", {"TableName": "yopass", "Item": {
        "id": {"S": legacy_id}, "secret": {"S": legacy}, "one_time": {"BOOL": True},
        "require_auth": {"BOOL": False}, "ttl": {"N": str(int(time.time()) + 3600)},
        "revision": {"S": "GoRevision0000000000000"}}})
    status, _, data, _, _ = invoke("GET", f"/secret/{legacy_id}")
    got = json.loads(data).get("message") if status == 200 else None
    check("Go 17.0.0-layout item readable (outstanding links survive)", got == legacy, f"status={status}")
    status, _, _, _, _ = invoke("GET", f"/secret/{legacy_id}")
    check("Go-layout one-time item consumed", status == 404, f"status={status}")

    failed = [n for n, ok in results if not ok]
    print(f"\n{len(results) - len(failed)}/{len(results)} passed")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
