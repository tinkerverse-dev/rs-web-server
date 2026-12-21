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

        if let Some((_, params)) = self.find_route(&req) {
            req.params = params;
        }
        run_layer(&self.middlewares, 0, &req, &chain)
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
                req.path
                    .strip_prefix(prefix.as_str())
                    .filter(|rest| rest.is_empty() || rest.starts_with('/'))
            };
            if let Some(rel) = rel_opt {
                if !matches!(req.method, Method::Get | Method::Head) {
                    let mut resp =
                        Response::new(405, "Method Not Allowed", b"method not allowed".to_vec());
                    resp.set_header("Allow", "GET, HEAD");
                    return resp;
                }
                return serve_static(root, rel, req.header("range"));
            }
        }
        Response::new(404, "Not Found", b"not found".to_vec())
    }
}

fn percent_decode(input: &str) -> Result<String, ()> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(());
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| ())?;
            let val = u8::from_str_radix(hex, 16).map_err(|_| ())?;
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

/// Serves a static file under `root` safely, blocking raw and percent-encoded traversal outside `root` and handling Range requests.
pub fn serve_static(root: &Path, req_subpath: &str, range_header: Option<&str>) -> Response {
    let Ok(decoded) = percent_decode(req_subpath) else {
        return Response::new(403, "Forbidden", b"invalid path encoding".to_vec());
    };
    if decoded.contains('\0') || decoded.contains('\\') {
        return Response::new(403, "Forbidden", b"forbidden".to_vec());
    }
    let clean_rel = decoded.trim_start_matches('/');
    for comp in Path::new(clean_rel).components() {
        if matches!(
            comp,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        ) {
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

#[cfg(test)]
mod tests {
    use super::{serve_static, Router};
    use crate::http::{Method, Request, Response};
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!("{name}_{}_{nanos}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_req(method: Method, path: &str) -> Request {
        Request {
            method,
            path: path.to_string(),
            query: String::new(),
            version: "HTTP/1.1".to_string(),
            headers: HashMap::new(),
            params: HashMap::new(),
            body: Vec::new(),
        }
    }

    #[test]
    fn middleware_order_and_short_circuit_and_params() {
        let mut router = Router::new();
        router.use_middleware(|req, next| {
            if req.path == "/blocked" {
                return Response::new(401, "Unauthorized", b"denied".to_vec());
            }
            let mut r = next(req);
            r.set_header("X-Order", "outer");
            r
        });
        router.add_route(Method::Get, "/orgs/:org/repos/:repo", |req| {
            let body = format!(
                "{}/{}",
                req.param("org").unwrap_or(""),
                req.param("repo").unwrap_or("")
            );
            Response::new(200, "OK", body.into_bytes())
        });

        let ok = router.dispatch(make_req(Method::Get, "/orgs/acme/repos/core"));
        assert_eq!(ok.status, 200);
        assert_eq!(ok.body, b"acme/core");

        let denied = router.dispatch(make_req(Method::Get, "/blocked"));
        assert_eq!(denied.status, 401);

        let wrong_method = router.dispatch(make_req(Method::Post, "/orgs/acme/repos/core"));
        assert_eq!(wrong_method.status, 404);
    }

    #[test]
    fn static_mount_enforces_prefix_boundary_and_method_allowlist() {
        let dir = TempDir::new("router_prefix");
        fs::write(dir.0.join("ok.txt"), b"hello").unwrap();
        let mut router = Router::new();
        router.mount_static("/files", &dir.0);

        let hit = router.dispatch(make_req(Method::Get, "/files/ok.txt"));
        assert_eq!(hit.status, 200);

        let boundary_miss = router.dispatch(make_req(Method::Get, "/files_other/ok.txt"));
        assert_eq!(boundary_miss.status, 404);

        let post_denied = router.dispatch(make_req(Method::Post, "/files/ok.txt"));
        assert_eq!(post_denied.status, 405);
    }

    #[test]
    fn serve_static_blocks_encoded_traversal_and_handles_spaces_and_ranges() {
        let dir = TempDir::new("router_static");
        fs::write(dir.0.join("hello world.txt"), b"abcdefghij").unwrap();

        for bad in [
            "/../etc/passwd",
            "/%2e%2e/etc/passwd",
            "/sub/%2e%2e/%2e%2e/etc/passwd",
            "/..%2fetc/passwd",
            "/sub%5c..%5cetc",
            "/hello%00.txt",
            "/bad%ZZencoding",
        ] {
            let resp = serve_static(&dir.0, bad, None);
            assert_eq!(resp.status, 403, "expected 403 for {bad}");
        }

        let decoded = serve_static(&dir.0, "/hello%20world.txt", Some("bytes=-3"));
        assert_eq!(decoded.status, 206);
        assert_eq!(decoded.body, b"hij");

        let invalid_range = serve_static(&dir.0, "/hello%20world.txt", Some("bytes=bad"));
        assert_eq!(invalid_range.status, 200);
        assert_eq!(invalid_range.body, b"abcdefghij");
    }

    #[cfg(unix)]
    #[test]
    fn serve_static_blocks_symlink_escaping_root() {
        use std::os::unix::fs::symlink;

        let outside = TempDir::new("router_outside");
        let secret = outside.0.join("secret.txt");
        fs::write(&secret, b"top-secret").unwrap();

        let root = TempDir::new("router_root");
        symlink(&secret, root.0.join("leak.txt")).unwrap();

        let resp = serve_static(&root.0, "/leak.txt", None);
        assert_eq!(resp.status, 403);
    }
}
