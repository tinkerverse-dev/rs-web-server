use std::io::{self, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::http::{read_request_strict, HttpLimits, Method};
use crate::pool::ThreadPool;
use crate::router::Router;

pub struct ServerHandle {
    addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<thread::JoinHandle<()>>,
}

impl ServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stop(mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(h) = self.accept_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(h) = self.accept_thread.take() {
            let _ = h.join();
        }
    }
}

pub fn start_server(addr: &str, workers: usize, router: Router) -> io::Result<ServerHandle> {
    start_server_with_limits(addr, workers, router, HttpLimits::default())
}

pub fn start_server_with_limits(
    addr: &str,
    workers: usize,
    router: Router,
    limits: HttpLimits,
) -> io::Result<ServerHandle> {
    let listener = TcpListener::bind(addr)?;
    listener.set_nonblocking(true)?;
    let local_addr = listener.local_addr()?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_loop = Arc::clone(&shutdown);
    let router = Arc::new(router);

    let accept_thread = thread::spawn(move || {
        let pool = ThreadPool::new(workers);
        while !shutdown_loop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let r = Arc::clone(&router);
                    let flag = Arc::clone(&shutdown_loop);
                    pool.execute(move || handle_client(stream, &r, &flag, limits));
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    Ok(ServerHandle {
        addr: local_addr,
        shutdown,
        accept_thread: Some(accept_thread),
    })
}

fn handle_client(stream: TcpStream, router: &Router, shutdown: &AtomicBool, limits: HttpLimits) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);

    while !shutdown.load(Ordering::Relaxed) {
        match read_request_strict(&mut reader, &limits) {
            Ok(Some(req)) => {
                let keep_alive = req.wants_keep_alive() && !shutdown.load(Ordering::Relaxed);
                let is_head = req.method == Method::Head;
                let resp = router.dispatch(req);
                let raw = resp.to_bytes_for_method(keep_alive, is_head);
                if writer.write_all(&raw).is_err() || writer.flush().is_err() || !keep_alive {
                    break;
                }
            }
            Ok(None) => break,
            Err(err) => {
                if let Some(resp) = err.to_response() {
                    let _ = writer.write_all(&resp.to_bytes(false));
                    let _ = writer.flush();
                }
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::start_server_with_limits;
    use crate::http::{HttpLimits, Method, Response};
    use crate::router::Router;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    fn send_and_read(addr: std::net::SocketAddr, payload: &[u8]) -> String {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        s.write_all(payload).unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn sends_400_413_431_and_handles_head_and_abrupt_eof() {
        let mut router = Router::new();
        router.add_route(Method::Head, "/ping", |_| {
            Response::new(200, "OK", b"pong".to_vec())
        });
        router.add_route(Method::Get, "/ping", |_| {
            Response::new(200, "OK", b"pong".to_vec())
        });

        let limits = HttpLimits {
            max_request_line_bytes: 128,
            max_header_count: 4,
            max_header_bytes: 128,
            max_body_bytes: 16,
        };
        let srv = start_server_with_limits("127.0.0.1:0", 2, router, limits).unwrap();
        let addr = srv.local_addr();

        // Abrupt EOF right after connecting must not stall workers.
        {
            let _drop_immediately = TcpStream::connect(addr).unwrap();
        }

        let bad = send_and_read(addr, b"BROKEN\r\n\r\n");
        assert!(bad.starts_with("HTTP/1.1 400 Bad Request"));

        let big_hdr = format!(
            "GET /ping HTTP/1.1\r\nHost: localhost\r\nX-Pad: {}\r\n\r\n",
            "a".repeat(200)
        );
        let resp_431 = send_and_read(addr, big_hdr.as_bytes());
        assert!(resp_431.starts_with("HTTP/1.1 431"));

        let big_body = b"POST /ping HTTP/1.1\r\nHost: localhost\r\nContent-Length: 32\r\n\r\n";
        let resp_413 = send_and_read(addr, big_body);
        assert!(resp_413.starts_with("HTTP/1.1 413"));

        let head = send_and_read(
            addr,
            b"HEAD /ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        assert!(head.starts_with("HTTP/1.1 200 OK"));
        assert!(head.contains("Content-Length: 4\r\n"));
        assert!(head.ends_with("\r\n\r\n"));

        srv.stop();
    }
}
