use std::io::{self, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::http::read_request;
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
                    pool.execute(move || handle_client(stream, &r, &flag));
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

fn handle_client(stream: TcpStream, router: &Router, shutdown: &AtomicBool) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);

    while !shutdown.load(Ordering::Relaxed) {
        match read_request(&mut reader) {
            Ok(Some(req)) => {
                let keep_alive = req.wants_keep_alive() && !shutdown.load(Ordering::Relaxed);
                let resp = router.dispatch(req);
                let raw = resp.to_bytes(keep_alive);
                if writer.write_all(&raw).is_err() || writer.flush().is_err() || !keep_alive {
                    break;
                }
            }
            _ => break,
        }
    }
}
