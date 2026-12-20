//! HTTPS transport over system `curl` (zero external crates, zero `unsafe`).

use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::http::{Post, Response, Url};
use super::https_cmd::{build_curl_config, parse_curl_headers, CurlRequest, Method, TempBody};

const READ_POLL: Duration = Duration::from_millis(200);

type BodyCallback<'a> = &'a mut dyn FnMut(&[u8]) -> bool;

pub fn get(url: &Url, headers: &[(String, String)], timeout_ms: u64) -> Result<Response, String> {
    run_curl(
        &CurlRequest {
            method: Method::Get,
            url: url.to_url_string(),
            content_type: None,
            headers,
            body: &[],
            timeout_ms,
        },
        None,
        &mut || false,
    )
}

pub fn post_until(req: &Post, should_stop: &mut dyn FnMut() -> bool) -> Result<Response, String> {
    run_curl(
        &CurlRequest {
            method: Method::Post,
            url: req.url.to_url_string(),
            content_type: Some(&req.content_type),
            headers: &req.headers,
            body: &req.body,
            timeout_ms: req.timeout_ms,
        },
        None,
        should_stop,
    )
}

pub fn post_stream_until(
    req: &Post,
    on_body: &mut dyn FnMut(&[u8]) -> bool,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<Response, String> {
    run_curl(
        &CurlRequest {
            method: Method::Post,
            url: req.url.to_url_string(),
            content_type: Some(&req.content_type),
            headers: &req.headers,
            body: &req.body,
            timeout_ms: req.timeout_ms,
        },
        Some(on_body),
        should_stop,
    )
}

fn spawn_stdout_reader(
    mut stdout: std::process::ChildStdout,
) -> (mpsc::Receiver<io::Result<Vec<u8>>>, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(Ok(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    let _ = tx.send(Err(err));
                    break;
                }
            }
        }
    });
    (rx, handle)
}

fn spawn_stderr_reader(mut stderr: std::process::ChildStderr) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stderr.read_to_end(&mut out);
        String::from_utf8_lossy(&out).trim().to_string()
    })
}

fn reap(
    mut child: Child,
    kill: bool,
    stdout_handle: JoinHandle<()>,
    stderr_handle: JoinHandle<String>,
) -> (Option<std::process::ExitStatus>, String) {
    if kill {
        let _ = child.kill();
    }
    let exit = child.wait().ok();
    let _ = stdout_handle.join();
    let stderr = stderr_handle.join().unwrap_or_default();
    (exit, stderr)
}

fn run_curl(
    req: &CurlRequest<'_>,
    mut on_body: Option<BodyCallback<'_>>,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<Response, String> {
    let streaming = on_body.is_some();
    let deadline = Instant::now() + Duration::from_millis(req.timeout_ms.max(1));
    if should_stop() {
        return Err(if streaming {
            "http recv: stopped before headers".to_string()
        } else {
            "http recv: stopped".to_string()
        });
    }
    let _temp_body = if req.method == Method::Post && !req.body.is_empty() {
        Some(TempBody::create(req.body)?)
    } else {
        None
    };
    let config = build_curl_config(req, _temp_body.as_ref().map(TempBody::path))?;
    let max_time = format!("{:.3}", req.timeout_ms.max(1) as f64 / 1000.0);
    let mut child = spawn_curl(&max_time)?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(config.as_bytes());
    }
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");
    let (rx, stdout_handle) = spawn_stdout_reader(stdout);
    let stderr_handle = spawn_stderr_reader(stderr);

    let mut raw_head = Vec::new();
    let mut status: Option<u16> = None;
    let mut body = Vec::new();
    let mut stopped = false;
    let mut callback_stopped = false;
    let mut timed_out = false;
    let mut io_err: Option<String> = None;

    loop {
        if should_stop() {
            stopped = true;
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            timed_out = true;
            break;
        }
        match rx.recv_timeout(remaining.min(READ_POLL)) {
            Ok(Ok(chunk)) => {
                if status.is_none() {
                    raw_head.extend_from_slice(&chunk);
                    match parse_curl_headers(&raw_head) {
                        Ok(Some((code, body_start))) => {
                            status = Some(code);
                            let rest = &raw_head[body_start..];
                            if !rest.is_empty() {
                                body.extend_from_slice(rest);
                                if on_body.as_deref_mut().is_some_and(|cb| !cb(rest)) {
                                    callback_stopped = true;
                                    break;
                                }
                            }
                            raw_head.clear();
                        }
                        Ok(None) => {}
                        Err(err) => {
                            io_err = Some(err);
                            break;
                        }
                    }
                } else {
                    body.extend_from_slice(&chunk);
                    if on_body.as_deref_mut().is_some_and(|cb| !cb(&chunk)) {
                        callback_stopped = true;
                        break;
                    }
                }
            }
            Ok(Err(err)) => {
                io_err = Some(format!("http recv: {err}"));
                break;
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    let kill_child = stopped || callback_stopped || timed_out || io_err.is_some();
    drop(rx);
    let (exit, stderr_text) = reap(child, kill_child, stdout_handle, stderr_handle);

    if let Some(err) = io_err {
        return Err(err);
    }
    if timed_out {
        return Err(format!("http recv: timed out after {} ms", req.timeout_ms));
    }
    if stopped || callback_stopped {
        if streaming {
            return match status {
                Some(code) => Ok(Response {
                    status: code,
                    body: String::from_utf8_lossy(&body).to_string(),
                }),
                None => Err("http recv: stopped before headers".to_string()),
            };
        }
        return Err("http recv: stopped".to_string());
    }
    if !exit.is_some_and(|s| s.success()) {
        let code = exit.and_then(|s| s.code());
        if code == Some(28) {
            return Err(format!("http recv: timed out after {} ms", req.timeout_ms));
        }
        let detail = if stderr_text.is_empty() {
            format!("curl exited with {code:?}")
        } else {
            stderr_text.replace(['\r', '\n'], " ")
        };
        return Err(format!("http curl: {detail}"));
    }
    let code = status.ok_or_else(|| "http recv: closed before headers".to_string())?;
    Ok(Response {
        status: code,
        body: String::from_utf8_lossy(&body).to_string(),
    })
}

fn spawn_curl(max_time: &str) -> Result<Child, String> {
    let mut cmd = Command::new("curl");
    cmd.args([
        "-sS",
        "-i",
        "-N",
        "--suppress-connect-headers",
        "--max-time",
        max_time,
        "-K",
        "-",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    #[cfg(test)]
    for var in [
        "http_proxy",
        "HTTP_PROXY",
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
        "ALL_PROXY",
    ] {
        cmd.env_remove(var);
    }
    cmd.spawn()
        .map_err(|err| format!("http https requires curl on PATH: {err}"))
}
