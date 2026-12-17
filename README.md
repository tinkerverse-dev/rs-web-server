# rs-web-server

A multi-threaded HTTP/1.1 server written in pure Rust (`std::net::TcpListener`, `std::sync::{mpsc, Arc, Mutex}`). It manages concurrent connections using a bounded worker thread pool and implements routing, middleware chains, `Keep-Alive` connection reuse, `Transfer-Encoding: chunked` framing, and `206 Partial Content` / `416 Range Not Satisfiable` byte-range static serving.

## Features

- Fixed-size `ThreadPool` with graceful shutdown on drop
- Parameterized route matching (`/users/:id`) and composable middleware chain
- Persistent `HTTP/1.1` `Keep-Alive` request loop per socket
- Request and response `Transfer-Encoding: chunked` encoding and decoding
- Static file serving with canonical path-traversal protection and HTTP byte `Range` support (`206` and `416`)

## Project Structure

- `src/pool.rs`: Worker thread pool backed by `mpsc` channel
- `src/http.rs`: HTTP/1.1 parser, chunked decoder/encoder, and Range header parser
- `src/router.rs`: Dynamic path router, middleware pipeline, and static file handler
- `src/server.rs`: Non-blocking accept loop with cooperative shutdown signal
- `src/main.rs`: Standalone CLI binary (`--addr`, `--root`)
- `tests/integration.rs`: Live TCP loopback tests covering Keep-Alive, chunked framing, Range 206/416, and traversal blocking

## Running and Testing

```sh
cargo run -- --addr 127.0.0.1:8080 --root .
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --verbose
```

## License

MIT
