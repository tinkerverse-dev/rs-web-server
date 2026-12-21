use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rs_web_server::http::{HttpLimits, Method, Request, Response};
use rs_web_server::router::Router;
use rs_web_server::server::{start_server, start_server_with_limits};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("{name}_{}_{nanos}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn read_http_response(reader: &mut BufReader<TcpStream>) -> (String, String, Vec<u8>) {
    let mut status_line = String::new();
    reader.read_line(&mut status_line).unwrap();

    let mut headers = String::new();
    let mut content_len: Option<usize> = None;
    let mut chunked = false;

    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(val) = lower.strip_prefix("content-length:") {
            content_len = val.trim().parse().ok();
        }
        if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            chunked = true;
        }
        headers.push_str(&line);
    }

    let body = if chunked {
        let mut out = Vec::new();
        loop {
            let mut sz_line = String::new();
            reader.read_line(&mut sz_line).unwrap();
            let sz = usize::from_str_radix(sz_line.trim(), 16).unwrap();
            if sz == 0 {
                let mut end = String::new();
                reader.read_line(&mut end).unwrap();
                break;
            }
            let mut buf = vec![0u8; sz];
            reader.read_exact(&mut buf).unwrap();
            out.extend_from_slice(&buf);
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf).unwrap();
        }
        out
    } else if let Some(len) = content_len {
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).unwrap();
        buf
    } else {
        Vec::new()
    };

    (status_line, headers, body)
}

#[test]
fn dynamic_routes_middleware_keep_alive_and_chunked() {
    let mut router = Router::new();
    router.use_middleware(|req, next| {
        let mut resp = next(req);
        resp.set_header("X-Served-By", "rs-web-server");
        resp
    });
    router.add_route(Method::Get, "/users/:id", |req: &Request| {
        let id = req.param("id").unwrap_or("unknown");
        Response::new(200, "OK", format!("user={id}").into_bytes())
    });
    router.add_route(Method::Post, "/echo-chunked", |req: &Request| {
        let mut resp = Response::new(200, "OK", req.body.clone());
        resp.chunked = true;
        resp
    });

    let srv = start_server("127.0.0.1:0", 4, router).unwrap();
    let addr = srv.local_addr();

    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());

    stream
        .write_all(b"GET /users/42 HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let (st1, hdr1, body1) = read_http_response(&mut reader);
    assert!(st1.starts_with("HTTP/1.1 200"));
    assert!(hdr1.contains("X-Served-By: rs-web-server"));
    assert_eq!(body1, b"user=42");

    let chunked_req = b"POST /echo-chunked HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
    stream.write_all(chunked_req).unwrap();
    let (st2, hdr2, body2) = read_http_response(&mut reader);
    assert!(st2.starts_with("HTTP/1.1 200"));
    assert!(hdr2
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked"));
    assert_eq!(body2, b"hello world");

    srv.stop();
}

#[test]
fn static_range_206_416_and_traversal_protection() {
    let dir = TempDirGuard::new("rs_web_static");
    fs::write(dir.0.join("payload.txt"), b"0123456789ABCDEF").unwrap();

    let mut router = Router::new();
    router.mount_static("/files", &dir.0);

    let srv = start_server("127.0.0.1:0", 2, router).unwrap();
    let addr = srv.local_addr();

    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());

    stream
        .write_all(
            b"GET /files/payload.txt HTTP/1.1\r\nHost: localhost\r\nRange: bytes=2-6\r\n\r\n",
        )
        .unwrap();
    let (st206, hdr206, body206) = read_http_response(&mut reader);
    assert!(st206.starts_with("HTTP/1.1 206 Partial Content"));
    assert!(hdr206.contains("Content-Range: bytes 2-6/16"));
    assert_eq!(body206, b"23456");

    stream
        .write_all(
            b"GET /files/payload.txt HTTP/1.1\r\nHost: localhost\r\nRange: bytes=99-120\r\n\r\n",
        )
        .unwrap();
    let (st416, hdr416, _) = read_http_response(&mut reader);
    assert!(st416.starts_with("HTTP/1.1 416 Range Not Satisfiable"));
    assert!(hdr416.contains("Content-Range: bytes */16"));

    stream
        .write_all(
            b"GET /files/payload.txt HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-1, 4-5\r\n\r\n",
        )
        .unwrap();
    let (st_multi, _, _) = read_http_response(&mut reader);
    assert!(st_multi.starts_with("HTTP/1.1 416"));

    stream
        .write_all(b"GET /files/%2e%2e/%2e%2e/etc/passwd HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let (st_enc, _, _) = read_http_response(&mut reader);
    assert!(st_enc.starts_with("HTTP/1.1 403"));

    stream
        .write_all(
            b"GET /files/../../etc/passwd HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
    let (st403, _, _) = read_http_response(&mut reader);
    assert!(st403.starts_with("HTTP/1.1 403"));

    // HEAD with Range on a static file must return 206 headers and zero body bytes.
    let mut head_stream = TcpStream::connect(addr).unwrap();
    head_stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    head_stream
        .write_all(
            b"HEAD /files/payload.txt HTTP/1.1\r\nHost: localhost\r\nRange: bytes=2-6\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
    let mut head_raw = Vec::new();
    head_stream.read_to_end(&mut head_raw).unwrap();
    let head_txt = String::from_utf8(head_raw).unwrap();
    assert!(head_txt.starts_with("HTTP/1.1 206 Partial Content"));
    assert!(head_txt.contains("Content-Range: bytes 2-6/16\r\n"));
    assert!(head_txt.contains("Content-Length: 5\r\n"));
    assert!(head_txt.ends_with("\r\n\r\n"));

    srv.stop();
}

#[test]
fn rejects_malformed_chunked_smuggling_and_oversized_requests() {
    let mut router = Router::new();
    router.add_route(Method::Post, "/upload", |req: &Request| {
        Response::new(200, "OK", req.body.clone())
    });

    let limits = HttpLimits {
        max_request_line_bytes: 256,
        max_header_count: 8,
        max_header_bytes: 512,
        max_body_bytes: 32,
    };
    let srv = start_server_with_limits("127.0.0.1:0", 2, router, limits).unwrap();
    let addr = srv.local_addr();

    let bad_requests: &[(&[u8], &str)] = &[
        (
            b"POST /upload HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\nZZ\r\n",
            "HTTP/1.1 400",
        ),
        (
            b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            "HTTP/1.1 400",
        ),
        (
            b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4\r\nContent-Length: 8\r\n\r\n",
            "HTTP/1.1 400",
        ),
        (
            b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: +4\r\n\r\ntest",
            "HTTP/1.1 400",
        ),
        (
            b"GET /\xff HTTP/1.1\r\nHost: localhost\r\n\r\n",
            "HTTP/1.1 400",
        ),
        (
            b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 64\r\n\r\n",
            "HTTP/1.1 413",
        ),
    ];

    for (raw, expected_prefix) in bad_requests {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        s.write_all(raw).unwrap();
        let mut reader = BufReader::new(s);
        let (status, _, _) = read_http_response(&mut reader);
        assert!(
            status.starts_with(expected_prefix),
            "expected {expected_prefix}, got {status:?}"
        );
    }

    // Abrupt partial request followed by drop must leave server healthy.
    {
        let mut partial = TcpStream::connect(addr).unwrap();
        partial
            .write_all(b"GET /upload HTTP/1.1\r\nHost: lo")
            .unwrap();
    }

    let mut healthy = TcpStream::connect(addr).unwrap();
    healthy
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    healthy
        .write_all(
            b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        )
        .unwrap();
    let mut reader = BufReader::new(healthy);
    let (st, _, body) = read_http_response(&mut reader);
    assert!(st.starts_with("HTTP/1.1 200"));
    assert_eq!(body, b"ok");

    srv.stop();
}

#[test]
fn concurrent_keep_alive_clients_share_worker_pool_cleanly() {
    let mut router = Router::new();
    router.add_route(Method::Get, "/echo/:tag", |req: &Request| {
        let tag = req.param("tag").unwrap_or("");
        Response::new(200, "OK", tag.as_bytes().to_vec())
    });

    let srv = start_server("127.0.0.1:0", 4, router).unwrap();
    let addr = srv.local_addr();

    let mut handles = Vec::new();
    for client_id in 0..8 {
        handles.push(thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());

            for seq in 0..4 {
                let conn = if seq == 3 { "close" } else { "keep-alive" };
                let tag = format!("c{client_id}_r{seq}");
                let req = format!(
                    "GET /echo/{tag} HTTP/1.1\r\nHost: localhost\r\nConnection: {conn}\r\n\r\n"
                );
                stream.write_all(req.as_bytes()).unwrap();
                let (st, _, body) = read_http_response(&mut reader);
                assert!(st.starts_with("HTTP/1.1 200"));
                assert_eq!(body, tag.as_bytes());
            }
        }));
    }

    for h in handles {
        h.join().unwrap();
    }
    srv.stop();
}
