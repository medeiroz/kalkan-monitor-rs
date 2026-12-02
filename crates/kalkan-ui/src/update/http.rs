//! A small HTTPS client over the synchronous WinHTTP API. Used only by the
//! short-lived `--update` process, never by the tray.

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts, INTERNET_DEFAULT_HTTPS_PORT,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_CONTENT_LENGTH,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_STATUS_CODE,
};

/// The body is read in blocks of this size.
const BLOCK: usize = 64 * 1024;

/// Time limits, in milliseconds.
const RESOLVE_MS: i32 = 10_000;
const CONNECT_MS: i32 = 10_000;
const SEND_MS: i32 = 30_000;
const RECEIVE_MS: i32 = 30_000;

fn user_agent() -> String {
    format!("kalkan-monitor/{}", option_env!("APP_VERSION").unwrap_or("dev"))
}

/// Splits `https://host/path?query` into host and path with query. Only plain
/// https URLs with a path: no other scheme, no port, no user.
fn split_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_at(rest.find('/')?);
    if host.is_empty() || host.contains([':', '@', '?', '#']) {
        return None;
    }
    Some((host, path))
}

/// An open HINTERNET, closed on drop.
struct Handle(*mut c_void);

impl Handle {
    /// Takes a handle a WinHTTP call just returned; null means that call failed.
    fn new(raw: *mut c_void) -> Result<Handle> {
        if raw.is_null() {
            Err(windows::core::Error::from_thread().into())
        } else {
            Ok(Handle(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is valid and closed once, here.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// A request whose response headers have arrived with status 200. Fields drop in
/// declaration order: the request first, then the connection, then the session.
struct Response {
    request: Handle,
    _connect: Handle,
    _session: Handle,
    /// Content-Length, or 0 when the server did not send one.
    length: u64,
}

impl Response {
    fn open(url: &str, accept_json: bool) -> Result<Response> {
        let Some((host, path)) = split_url(url) else {
            bail!("not a plain https URL");
        };
        let agent = HSTRING::from(user_agent());
        let host = HSTRING::from(host);
        let path = HSTRING::from(path);

        // SAFETY: `agent` outlives the call; no proxy name or bypass list (the
        // automatic proxy is used); synchronous (no WINHTTP_FLAG_ASYNC).
        let session = Handle::new(unsafe {
            WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0)
        })?;
        // SAFETY: the session is open; the limits are inherited by its children.
        unsafe { WinHttpSetTimeouts(session.0, RESOLVE_MS, CONNECT_MS, SEND_MS, RECEIVE_MS) }?;
        // SAFETY: the session is open and `host` outlives the call.
        let connect =
            Handle::new(unsafe { WinHttpConnect(session.0, PCWSTR(host.as_ptr()), INTERNET_DEFAULT_HTTPS_PORT, 0) })?;
        // SAFETY: the connection is open and `path` outlives the call; default
        // HTTP version, no referrer, no accept types (null list). Redirects keep
        // WinHTTP's default policy, which refuses https to http.
        let request = Handle::new(unsafe {
            WinHttpOpenRequest(
                connect.0,
                w!("GET"),
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        })?;

        let accept: Vec<u16> = "Accept: application/vnd.github+json".encode_utf16().collect();
        let headers = accept_json.then_some(accept.as_slice());
        // SAFETY: the request is open and `headers` (its length is passed, so no
        // terminator is needed) outlives the call; no body.
        unsafe { WinHttpSendRequest(request.0, headers, None, 0, 0, 0) }?;
        // SAFETY: the request was sent; the reserved argument must be null.
        unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) }?;

        let mut status = 0u32;
        let mut size = size_of::<u32>() as u32;
        // SAFETY: the response has arrived; `status` and `size` outlive the call
        // and `size` is the byte size of `status`; no header name, no index.
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut u32 as *mut c_void),
                &mut size,
                std::ptr::null_mut(),
            )
        }?;
        if status != 200 {
            bail!("HTTP {status}");
        }

        let mut length = 0u64;
        let mut size = size_of::<u64>() as u32;
        // SAFETY: as above, with the 8 bytes of `length`. A missing or unreadable
        // Content-Length leaves the length unknown (0).
        if unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
                PCWSTR::null(),
                Some(&mut length as *mut u64 as *mut c_void),
                &mut size,
                std::ptr::null_mut(),
            )
        }
        .is_err()
        {
            length = 0;
        }

        Ok(Response { request, _connect: connect, _session: session, length })
    }

    /// Reads the next part of the body into `block`; 0 means the body ended.
    fn read(&mut self, block: &mut [u8]) -> Result<usize> {
        let mut read = 0u32;
        // SAFETY: the request is open; `block` and `read` outlive the call and at
        // most `block.len()` bytes are written.
        unsafe { WinHttpReadData(self.request.0, block.as_mut_ptr() as *mut c_void, block.len() as u32, &mut read) }?;
        Ok(read as usize)
    }
}

/// Fetches `url` (with `Accept: application/vnd.github+json`) and returns the
/// body, failing if it would exceed `max_bytes`.
pub fn get(url: &str, max_bytes: usize) -> Result<Vec<u8>> {
    let fetching = || format!("fetching {url}");
    let mut response = Response::open(url, true).with_context(fetching)?;
    if response.length > max_bytes as u64 {
        return Err(anyhow!("response too large")).with_context(fetching);
    }
    let mut body = Vec::new();
    let mut block = vec![0u8; BLOCK];
    loop {
        let n = response.read(&mut block).with_context(fetching)?;
        if n == 0 {
            return Ok(body);
        }
        if body.len() + n > max_bytes {
            return Err(anyhow!("response too large")).with_context(fetching);
        }
        body.extend_from_slice(&block[..n]);
    }
}

/// Streams `url` into `dest`, calling `progress(done, total)` (total is 0 when
/// unknown). On any failure after `dest` was created, the partial file is deleted.
pub fn download(url: &str, dest: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<()> {
    let mut response = Response::open(url, false).with_context(|| format!("fetching {url}"))?;
    let mut file = File::create(dest).with_context(|| format!("writing {}", dest.display()))?;
    let result = copy(url, &mut response, &mut file, dest, progress);
    if result.is_err() {
        // Close it first: Windows does not delete a file that is still open.
        drop(file);
        let _ = fs::remove_file(dest);
    }
    result
}

fn copy(
    url: &str,
    response: &mut Response,
    file: &mut File,
    dest: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<()> {
    let fetching = || format!("fetching {url}");
    let writing = || format!("writing {}", dest.display());
    let total = response.length;
    let mut done = 0u64;
    let mut block = vec![0u8; BLOCK];
    progress(done, total);
    loop {
        let n = response.read(&mut block).with_context(fetching)?;
        if n == 0 {
            break;
        }
        file.write_all(&block[..n]).with_context(writing)?;
        done += n as u64;
        progress(done, total);
    }
    if total != 0 && done != total {
        return Err(anyhow!("download incomplete")).with_context(fetching);
    }
    file.sync_all().with_context(writing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::release::{parse_release, RELEASE_API};

    #[test]
    fn only_plain_https_urls_are_split() {
        assert_eq!(split_url("https://api.github.com/repos/x"), Some(("api.github.com", "/repos/x")));
        assert_eq!(split_url("http://api.github.com/repos/x"), None);
        assert_eq!(split_url("ftp://api.github.com/repos/x"), None);
        assert_eq!(split_url("https://host:8080/repos/x"), None);
        assert_eq!(split_url("https://u@host/repos/x"), None);
        assert_eq!(split_url("https://host"), None);
        assert_eq!(split_url("api.github.com"), None);
    }

    #[test]
    #[ignore = "needs network"]
    fn the_real_release_api_answers() {
        let body = get(RELEASE_API, 1 << 20).unwrap();
        assert!(matches!(parse_release(&body), Ok(Some(_))));
    }
}
