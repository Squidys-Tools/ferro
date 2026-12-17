//! Loopback HTTP server used by auth tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Request {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub(crate) fn form(&self) -> HashMap<String, String> {
        reqwest::Url::parse(&format!("http://loopback/?{}", self.body))
            .ok()
            .map(|url| url.query_pairs().into_owned().collect())
            .unwrap_or_default()
    }

    pub(crate) fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or_default()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Response {
    pub(crate) fn json(status: u16, body: &str) -> Self {
        Self { status, headers: vec![("content-type".into(), "application/json".into())], body: body.to_string() }
    }

    pub(crate) fn text(status: u16, body: &str) -> Self {
        Self { status, headers: vec![("content-type".into(), "text/plain".into())], body: body.to_string() }
    }
}

pub(crate) struct MockServer {
    base: String,
    requests: Arc<Mutex<Vec<Request>>>,
    task: tokio::task::JoinHandle<()>,
}

impl MockServer {
    pub(crate) async fn start(handler: impl Fn(&Request) -> Response + Send + Sync + 'static) -> Self {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.expect("bind mock server");
        let base = format!("http://{}", listener.local_addr().expect("mock server addr"));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handler = Arc::new(handler);
        let task_requests = requests.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else { continue };
                let handler = handler.clone();
                let requests = task_requests.clone();
                tokio::spawn(async move {
                    let Some(request) = read_request(&mut socket).await else { return };
                    requests.lock().expect("requests").push(request.clone());
                    let response = handler(&request);
                    let mut text = format!("HTTP/1.1 {} {}\r\n", response.status, reason(response.status));
                    let mut has_length = false;
                    for (name, value) in &response.headers {
                        has_length |= name.eq_ignore_ascii_case("content-length");
                        text.push_str(&format!("{name}: {value}\r\n"));
                    }
                    if !has_length {
                        text.push_str(&format!("content-length: {}\r\n", response.body.len()));
                    }
                    text.push_str("connection: close\r\n\r\n");
                    text.push_str(&response.body);
                    let _ = socket.write_all(text.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Self { base, requests, task }
    }

    pub(crate) fn base(&self) -> &str {
        &self.base
    }

    pub(crate) fn requests(&self) -> Vec<Request> {
        self.requests.lock().expect("requests").clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 2048];
    loop {
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(header_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
            let mut lines = head.split("\r\n");
            let first = lines.next()?;
            let mut parts = first.split_whitespace();
            let method = parts.next()?.to_string();
            let path = parts.next()?.to_string();
            let headers = lines
                .filter_map(|line| line.split_once(':'))
                .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
                .collect::<Vec<_>>();
            let length = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.parse::<usize>().ok())
                .unwrap_or(0);
            let total = header_end + 4 + length;
            if buf.len() >= total {
                let body = String::from_utf8_lossy(&buf[header_end + 4..total]).to_string();
                return Some(Request { method, path, headers, body });
            }
        }
        if buf.len() > 1024 * 1024 {
            return None;
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Cross-platform process and file-locking test helpers

/// Kills a spawned process and everything it started. Windows uses `taskkill /T` for the tree; POSIX sends the
/// kill to the child's process group (the launcher spawns games with `process_group(0)`, and demo games fork
/// grandchildren) and then the pid itself in case the process never became a group leader.
pub(crate) fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).status();
    }
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
            libc::kill(pid as i32, libc::SIGKILL);
        }
    }
}

pub(crate) fn kill_launched(child: &mut std::process::Child) {
    kill_process_tree(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// Simulates a file the test has "in use" so an atomic rename over it — or a rename of it — must fail, in the
/// way each platform can actually express that. On Windows the hold is a `share_mode(1)` open (no delete
/// sharing), exactly what a running game or launcher does. POSIX has no share modes and an open file can always
/// be renamed over, so on macOS the hold is the user-immutable file flag (`chflags uchg`, settable and clearable
/// by the owner): renaming, deleting or writing the file all fail with `EPERM` while it is set, which is the
/// same set of operations the Windows hold blocks. Dropping the guard clears the flag.
///
/// This tests the same production property — a failed restore or swap leaves the backup in place and reports the
/// file — through a different obstruction, because the obstruction itself is platform-shaped.
pub(crate) struct HeldFile {
    #[cfg(unix)]
    target: std::path::PathBuf,
    #[cfg(windows)]
    _file: std::fs::File,
}

impl HeldFile {
    #[cfg(windows)]
    pub(crate) fn hold(path: &std::path::Path) -> Self {
        use std::os::windows::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new().read(true).share_mode(1).open(path).expect("hold test file");
        Self { _file: file }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn hold(path: &std::path::Path) -> Self {
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("test paths have no NUL");
        let result = unsafe { libc::chflags(c_path.as_ptr(), libc::UF_IMMUTABLE) };
        assert_eq!(result, 0, "setting the user-immutable flag on {}", path.display());
        Self { target: path.to_path_buf() }
    }

    /// Best-effort fallback for unixes without `chflags`: permissions 0 block writes but not renames, so this
    /// only supports tests that exercise in-place writes.
    #[cfg(all(unix, not(target_os = "macos")))]
    pub(crate) fn hold(path: &std::path::Path) -> Self {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0)).expect("chmod the held file");
        Self { target: path.to_path_buf() }
    }
}

#[cfg(unix)]
impl Drop for HeldFile {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::ffi::OsStrExt;
            let c_path = std::ffi::CString::new(self.target.as_os_str().as_bytes()).expect("test paths have no NUL");
            unsafe { libc::chflags(c_path.as_ptr(), 0) };
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.target, std::fs::Permissions::from_mode(0o644));
        }
    }
}
