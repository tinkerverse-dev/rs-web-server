use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::http::{parse_range_header, Method, RangeSpec, Request, Response};

pub type HandlerFn = Arc<dyn Fn(&Request) -> Response + Send + Sync>;
pub type NextFn<'a> = &'a dyn Fn(&Request) -> Response;
pub type MiddlewareFn = Arc<dyn Fn(&Request, NextFn<'_>) -> Response + Send + Sync>;

struct Route {
    method: Method,
    segments: Vec<String>,
    handler: HandlerFn,
}

#[derive(Default)]
pub struct Router {
    routes: Vec<Route>,
    middlewares: Vec<MiddlewareFn>,
    static_mount: Option<(String, PathBuf)>,
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn use_middleware<F>(&mut self, mw: F)
    where
        F: Fn(&Request, NextFn<'_>) -> Response + Send + Sync + 'static,
    {
        self.middlewares.push(Arc::new(mw));
    }

    pub fn add_route<F>(&mut self, method: Method, pattern: &str, handler: F)
    where
        F: Fn(&Request) -> Response + Send + Sync + 'static,
    {
        let segments = pattern
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        self.routes.push(Route {
            method,
            segments,
            handler: Arc::new(handler),
        });
    }

    pub fn mount_static(&mut self, prefix: &str, root: impl Into<PathBuf>) {
        self.static_mount = Some((prefix.trim_end_matches('/').to_string(), root.into()));
    }

    pub fn dispatch(&self, mut req: Request) -> Response {
        let chain = |r: &Request| -> Response { self.route_core(r) };
        let mut idx = 0;

        // Apply middlewares in registration order.
        fn run_layer(
            mws: &[MiddlewareFn],
            i: usize,
            req: &Request,
            terminal: &dyn Fn(&Request) -> Response,
        ) -> Response {
            if let Some(mw) = mws.get(i) {
                let next = |next_req: &Request| run_layer(mws, i + 1, next_req, terminal);
                mw(req, &next)
            } else {
                terminal(req)
            }
        }

        // Populate path params if a route matches before running middleware.
        if let Some((_, params)) = self.find_route(&req) {
            req.params = params;
        }
        let _ = idx;
        idx += 0;
        run_layer(&self.middlewares, idx, &req, &chain)
    }

    fn find_route(&self, req: &Request) -> Option<(&Route, HashMap<String, String>)> {
        let req_segs: Vec<&str> = req
            .path
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();

        for route in &self.routes {
            if route.method != req.method || route.segments.len() != req_segs.len() {
                continue;
            }
            let mut params = HashMap::new();
            let mut matched = true;
            for (pat, actual) in route.segments.iter().zip(req_segs.iter()) {
                if let Some(name) = pat.strip_prefix(':') {
                    params.insert(name.to_string(), (*actual).to_string());
                } else if pat != actual {
                    matched = false;
                    break;
                }
            }
            if matched {
                return Some((route, params));
            }
        }
        None
    }

    fn route_core(&self, req: &Request) -> Response {
        if let Some((route, _)) = self.find_route(req) {
            return (route.handler)(req);
        }
        if let Some((prefix, root)) = &self.static_mount {
            let rel_opt = if prefix.is_empty() {
                Some(req.path.as_str())
            } else {
                req.path.strip_prefix(prefix.as_str())
            };
            if let Some(rel) = rel_opt {
                return serve_static(root, rel, req.header("range"));
            }
        }
        Response::new(404, "Not Found", b"not found".to_vec())
    }
}

/// Serves a static file under `root` safely, blocking traversal outside `root` and handling Range requests.
pub fn serve_static(root: &Path, req_subpath: &str, range_header: Option<&str>) -> Response {
    if req_subpath.contains('\0') {
        return Response::new(403, "Forbidden", b"forbidden".to_vec());
    }
    let clean_rel = req_subpath.trim_start_matches('/');
    for comp in Path::new(clean_rel).components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Response::new(403, "Forbidden", b"path traversal denied".to_vec());
        }
    }

    let Ok(canon_root) = fs::canonicalize(root) else {
        return Response::new(404, "Not Found", b"root not found".to_vec());
    };
    let candidate = if clean_rel.is_empty() {
        canon_root.join("index.html")
    } else {
        canon_root.join(clean_rel)
    };
    let Ok(canon_target) = fs::canonicalize(&candidate) else {
        return Response::new(404, "Not Found", b"file not found".to_vec());
    };
    if !canon_target.starts_with(&canon_root) || !canon_target.is_file() {
        return Response::new(403, "Forbidden", b"forbidden".to_vec());
    }

    let Ok(bytes) = fs::read(&canon_target) else {
        return Response::new(500, "Internal Server Error", b"read failure".to_vec());
    };
    let total = bytes.len();
    let ctype = guess_content_type(&canon_target);

    if let Some(hdr) = range_header {
        match parse_range_header(hdr, total) {
            Some(RangeSpec::Slice(start, end)) => {
                let mut resp = Response::new(206, "Partial Content", bytes[start..=end].to_vec());
                resp.set_header("Content-Type", ctype);
                resp.set_header("Accept-Ranges", "bytes");
                resp.set_header("Content-Range", &format!("bytes {start}-{end}/{total}"));
                return resp;
            }
            Some(RangeSpec::Unsatisfiable) => {
                let mut resp = Response::new(416, "Range Not Satisfiable", Vec::new());
                resp.set_header("Content-Range", &format!("bytes */{total}"));
                return resp;
            }
            None => {}
        }
    }

    let mut resp = Response::new(200, "OK", bytes);
    resp.set_header("Content-Type", ctype);
    resp.set_header("Accept-Ranges", "bytes");
    resp
}

fn guess_content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "application/javascript; charset=utf-8",
        Some("json") => "application/json",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
