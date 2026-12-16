# CefasDB + Rust: product CRUD

A simple product catalog REST API backed by [CefasDB](https://github.com/CefasDB/cefasdb-core). A Rust REST API using Axum and `reqwest`. The code is in [`src/main.rs`](src/main.rs).

This repository is one of a set of [CefasDB examples](https://github.com/RuanNunes?tab=repositories&q=cefasdb-example) that implement the same API, so you can compare stacks side by side. Run them all and get one load-test report with [cefasdb-loadtests](https://github.com/RuanNunes/cefasdb-loadtests).

## API

| Method and path | Body | Success | Errors |
| --- | --- | --- | --- |
| `POST /products` | `{"id","name","priceCents"}` | 201 with the product | 400 invalid, 409 id already exists |
| `GET /products/{id}` | | 200 with the product | 404 |
| `PUT /products/{id}` | `{"name","priceCents"}` | 200 with the product | 400 invalid, 404 |
| `DELETE /products/{id}` | | 204 | 404 |
| `GET /readyz` | | 204 when CefasDB is ready | 503 |

- `id` is 1 to 64 characters from `A-Z a-z 0-9 . _ -`.
- `name` is a nonblank string of at most 200 characters.
- `priceCents` is a JSON integer from 0 to 1,000,000,000. Prices are stored as integer cents to avoid floating-point rounding.
- Errors return a JSON body such as `{"error":"Product not found"}`. CefasDB failures return HTTP 502.

Each product is one item in the `products` table, keyed by `id`. How the API maps to CefasDB:

- Create uses `PutItem` with `attribute_not_exists(id)`, so a duplicate id fails atomically instead of overwriting.
- Update uses `PutItem` with `attribute_exists(id)`, so it never creates a product by accident.
- Delete uses `DeleteItem` with `attribute_exists(id)` to report a missing product.
- Read uses `GetItem` with strong consistency, so it sees the latest write.

There is no list endpoint. CefasDB rejects queries that would scan a whole table, and listing a catalog well needs a design choice such as a category partition key or a secondary index. That is beyond this example.

## Run with Docker Compose

With Docker and Compose running, from this project directory:

``sh
docker compose up -d --build --wait
``

Compose starts the app after CefasDB passes `/readyz`, and waits until the app's own `/readyz` passes. The API listens on `http://127.0.0.1:8086`; set `APP_PORT` to change the host port. Stop with `docker compose down`; data remains in the named volume. `docker compose down -v` also deletes that data.

``sh
curl -i -H 'Content-Type: application/json' -d '{"id":"pen-01","name":"Blue pen","priceCents":299}' http://127.0.0.1:8086/products
curl -i http://127.0.0.1:8086/products/pen-01
curl -i -X PUT -H 'Content-Type: application/json' -d '{"name":"Blue pen","priceCents":349}' http://127.0.0.1:8086/products/pen-01
curl -i -X DELETE http://127.0.0.1:8086/products/pen-01
curl -i http://127.0.0.1:8086/products/pen-01
``

Expected: 201, 200 with the product, 200 with the new price, 204, and 404. Creating `pen-01` twice returns 409. This is a local demo without authentication; do not expose it publicly.

The database image uses the checksum-verified CefasDB v0.9.4 release binary (Linux amd64/arm64), persistent storage, and a durable single-node profile inspired by CefasDB's `deploy/docker-compose.yml`. The database is only available on the Compose network.

## Run without Docker

Requires Rust 1.88+. Download the `cefas-server` binary for your platform from the [CefasDB v0.9.4 release](https://github.com/CefasDB/cefasdb-core/releases/tag/v0.9.4) and start it in a separate terminal (Linux x86-64 shown):

``sh
chmod +x cefas-server-linux-amd64
./cefas-server-linux-amd64 -data ./demo-data -http 127.0.0.1:8080
``

``sh
cargo run --release
``

The app creates the `products` table on startup and listens on `http://127.0.0.1:8086`. Set `CEFAS_URL` to override the database URL and `HOST`/`PORT` to change the listen address.

## Tests

Unit tests cover validation and error mapping against an in-process mock of CefasDB: ``cargo test``.

## Load test with k6

Each iteration runs the whole lifecycle of a new product: create, duplicate create (409), read, update, read again, delete, and read the deleted product (404). Every response is checked, and each iteration deletes what it created.

``sh
docker compose up -d --build --wait
docker compose run --rm k6
``

The defaults are 5 virtual users for 30 seconds, with a 200 ms pause per iteration. At least one iteration must finish, all functional checks must pass, the HTTP failure rate must be below 1%, and HTTP p95 latency must be below 500 ms. The expected 409 and 404 responses don't count as failures. These are local demo thresholds, not a CefasDB benchmark or a production SLA. The runner exits nonzero if any threshold fails.

To change the load and latency target:

``sh
docker compose run --rm -e LOAD_VUS=20 -e LOAD_DURATION=1m -e LOAD_P95_MS=750 k6
``

The same scenario runs in every example. Without Docker, run `k6 run loadtest/scenario.js` with the app on its default port, or set `BASE_URL`.

## License

[MIT](LICENSE)