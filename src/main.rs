use std::env;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use rs_web_server::http::{Method, Request, Response};
use rs_web_server::router::Router;
use rs_web_server::server::start_server;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut addr = "127.0.0.1:8080".to_string();
    let mut static_root = PathBuf::from(".");

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--addr" if i + 1 < args.len() => {
                i += 1;
                addr = args[i].clone();
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                static_root = PathBuf::from(&args[i]);
            }
            _ => {}
        }
        i += 1;
    }

    let mut router = Router::new();
    router.add_route(Method::Get, "/health", |_req: &Request| {
        Response::new(200, "OK", b"ok\n".to_vec())
    });
    router.mount_static("/static", static_root);

    let handle = start_server(&addr, 4, router).expect("failed to bind HTTP server");
    println!("Listening on http://{}", handle.local_addr());

    let running = AtomicBool::new(true);
    while running.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_secs(1));
    }
    handle.stop();
}
