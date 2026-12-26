# rs-web-server

[![CI](https://github.com/tinkerverse-dev/rs-web-server/actions/workflows/ci.yml/badge.svg)](https://github.com/tinkerverse-dev/rs-web-server/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

A multi-threaded HTTP/1.1 server written in pure Rust (`std::net::TcpListener`, `std::sync::{mpsc, Arc, Mutex}`, zero external crates). It serves concurrent clients via a bounded worker `ThreadPool` with strict request framing limits, parameterized routing, composable middleware, persistent `Keep-Alive` sockets, `Transfer-Encoding: chunked` framing, and safe static file serving with HTTP byte-range (`206`/`416`) support.

## Architecture

```text
  TCP Client (HTTP/1.1 Keep-Alive / Chunked / Range)
         |
         v
  src/server.rs      Non-blocking accept loop + shutdown AtomicBool
         |
         v
  src/pool.rs        Bounded mpsc ThreadPool (graceful drain on Drop)
         |
         v
  src/http.rs        Bounded line/header/body parser (400/413/414/431),
         |           TE+CL smuggling rejection, Range & chunked codecs
         v
  src/router.rs      Middleware chain -> :param routes -> static handler
                     (percent-decode, canonical root jail, 206/416/403/405)
```

## Module Layout

- `src/http.rs`: Bounded HTTP/1.1 parser (`HttpLimits`, `HttpParseError`), `Request`/`Response` codecs, `HEAD` body suppression, chunked framing, and `Range` parsing
- `src/router.rs`: Parameterized route matching (`/users/:id`), ordered middleware chain, percent-decoding static file handler with canonical traversal/symlink protection
- `src/pool.rs`: Fixed-size worker thread pool backed by `std::sync::mpsc`
- `src/server.rs`: Cooperative accept loop, per-connection `Keep-Alive` loop, and HTTP error emission (`400`/`413`/`414`/`431`)
- `src/main.rs`: Standalone CLI entrypoint (`--addr`, `--root`)
- `tests/integration.rs`: Live loopback TCP tests (concurrent Keep-Alive, chunked, Range 206/416, encoded traversal, malformed/oversized frames, abrupt EOF)

## Usage

```sh
cargo run -- --addr 127.0.0.1:8080 --root ./public
```

Example byte-range request and response:

```http
GET /static/payload.txt HTTP/1.1
Host: localhost
Range: bytes=2-6

HTTP/1.1 206 Partial Content
Content-Type: text/plain; charset=utf-8
Accept-Ranges: bytes
Content-Range: bytes 2-6/16
Connection: keep-alive
Content-Length: 5

23456
```

## Verification

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --verbose
```

## Design Trade-offs

- **Thread-per-connection pool over epoll/kqueue**: Each accepted socket occupies a worker thread with a 2-second read timeout. This keeps the stdlib implementation portable across macOS and Linux without unsafe FFI, while bounding concurrency to the configured pool size.
- **Strict request framing**: Missing `Host` on `HTTP/1.1`, simultaneous `Transfer-Encoding` + `Content-Length`, malformed chunk terminators, and oversized lines/headers/bodies are rejected immediately with `400`/`413`/`414`/`431` and `Connection: close`.
- **Single-range static serving**: Single byte ranges (`bytes=a-b`, `bytes=a-`, `bytes=-n`) return `206 Partial Content`, while multi-range requests return `416 Range Not Satisfiable` instead of generating `multipart/byteranges` envelopes.
- **Scope limits**: TLS, HTTP/2, and `multipart/byteranges` are outside the scope of this minimal stdlib server.

## License

MIT License. See [LICENSE](LICENSE).
