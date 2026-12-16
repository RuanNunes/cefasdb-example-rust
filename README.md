# CefasDB + Rust: webhook deduplication

A Rust/Axum port of the [Quarkus example](https://github.com/RuanNunes/cefasdb-example-quarkus). It records the first delivery of each webhook ID in [CefasDB](https://github.com/CefasDB/cefasdb-core). An atomic `attribute_not_exists(id)` condition avoids a read-before-write race. The API returns HTTP 201 for the first request, HTTP 409 for duplicates, HTTP 400 for invalid receipts, and HTTP 502 when the database write fails.

## Run with Docker Compose

With Docker and Compose running, from this project directory:

```sh
docker compose up -d --build --wait
curl -fsS http://127.0.0.1:8086/readyz
```

The application waits for CefasDB to pass `/readyz`, then creates the `rust_webhooks` table if needed. The application's `/readyz` returns HTTP 204 when the database is ready and HTTP 503 otherwise. The app is published on `127.0.0.1:8086`; set `APP_PORT` to change the host port. `docker compose down` stops the stack and preserves the named volume; `docker compose down -v` also deletes the data.

The database image uses the checksum-verified CefasDB v0.9.4 release binary (Linux amd64/arm64), persistent storage, and a durable single-node profile based on the upstream Compose example. The database is only available on the Compose network.

## Try the API

```sh
curl -i -H 'Content-Type: application/json' -d '{"id":"evt-01","type":"payment.received"}' http://127.0.0.1:8086/webhooks
curl -i -H 'Content-Type: application/json' -d '{"id":"evt-01","type":"payment.received"}' http://127.0.0.1:8086/webhooks
```

The first delivery of `evt-01` returns HTTP 201 and echoes the receipt. Later deliveries return HTTP 409 with `{"error":"Webhook already received"}`. Change the ID to test another event. This demo only records receipts: it has no signature verification or delivery processing and should not be exposed publicly.

## Run without Docker

Requires Rust 1.88 or newer. Download the `cefas-server` binary for your platform from the [CefasDB v0.9.4 release](https://github.com/CefasDB/cefasdb-core/releases/tag/v0.9.4) and start it in a separate terminal (Linux x86-64 shown):

```sh
chmod +x cefas-server-linux-amd64
./cefas-server-linux-amd64 -data ./demo-data -http 127.0.0.1:8080
```

```sh
cargo run --locked
```

Override the database URL with `CEFAS_URL` (default `http://127.0.0.1:8080`), or the listen address with `APP_HOST` and `APP_PORT` (default `127.0.0.1:8086`). Run `cargo test --locked` to check request validation and database error handling.

## Load test with k6

Each iteration sends a unique webhook, checks the HTTP 201 receipt, and replays the same webhook to verify the expected HTTP 409. k6 does not classify that expected 409 as a failure. The test leaves synthetic `k6-` receipts in the database. Use a disposable Compose project if you want to keep your existing demo data untouched.

```sh
docker compose up -d --build --wait
docker compose run --rm k6
```

The defaults are 5 virtual users for 30 seconds, with a 200 ms pause per iteration. At least one iteration must finish, all functional checks must pass, the HTTP failure rate must be below 1%, and HTTP p95 latency must be below 500 ms. The runner exits nonzero if any threshold fails. These are local demo thresholds, not a database benchmark or production SLA.

```sh
docker compose run --rm -e LOAD_VUS=20 -e LOAD_DURATION=1m -e LOAD_P95_MS=750 k6
```
