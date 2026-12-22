// SPDX-FileCopyrightText: 2026 Ruststrap Contributors
//
// SPDX-License-Identifier: MPL-2.0

use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use crate::logger;
use md5::{Digest, Md5};

pub const USER_AGENT: &str = concat!("Tophat/", env!("CARGO_PKG_VERSION"));

/// The host and port of an HTTP proxy, from `host:port`.
pub fn parse_proxy(text: &str) -> Option<(String, u16)> {
    let text = text.trim();
    let text = text.strip_prefix("http://").unwrap_or(text);
    let (host, port) = text.trim_end_matches('/').rsplit_once(':')?;
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "-._[]:".contains(c);
    let port = port.parse().ok().filter(|port| *port != 0)?;
    (!host.is_empty() && host.chars().all(is_plain)).then(|| (host.to_string(), port))
}

/// The proxy from config.yaml. Read once, so a change needs a restart.
pub fn proxy() -> Option<&'static (String, u16)> {
    static PROXY: std::sync::OnceLock<Option<(String, u16)>> = std::sync::OnceLock::new();
    let read = || {
        let value = crate::yamlcfg::get(&crate::config::load_text(), "network.proxy")?;
        let proxy = parse_proxy(&value);
        if proxy.is_none() && !value.is_empty() {
            logger::warn("network.proxy is not host:port; connecting without a proxy");
        }
        proxy
    };
    PROXY.get_or_init(read).as_ref()
}

fn agent_builder() -> ureq::AgentBuilder {
    let builder = ureq::AgentBuilder::new().user_agent(USER_AGENT);
    let address = proxy().map(|(host, port)| format!("http://{host}:{port}"));
    match address.map(ureq::Proxy::new) {
        Some(Ok(proxy)) => builder.proxy(proxy),
        _ => builder,
    }
}

pub struct Http {
    agent: ureq::Agent,
}

impl Default for Http {
    fn default() -> Self {
        Self::new()
    }
}

impl Http {
    /// The one process-wide agent: reusing it keeps a single connection pool
    /// (each pool holds idle sockets plus their TLS session buffers) instead
    /// of one per job.
    pub fn shared() -> &'static Http {
        static SHARED: std::sync::OnceLock<Http> = std::sync::OnceLock::new();
        SHARED.get_or_init(Http::new)
    }

    pub fn new() -> Http {
        Http {
            agent: agent_builder()
                .timeout_connect(Duration::from_secs(15))
                .build(),
        }
    }

    pub fn get_string(&self, url: &str) -> Result<String, String> {
        let resp = self.agent.get(url).call().map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        resp.into_reader()
            .read_to_end(&mut buf)
            .map_err(|e| e.to_string())?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    /// GETs a text, giving up after `timeout`.
    pub fn get_string_within(&self, url: &str, timeout: Duration) -> Result<String, String> {
        let response = self.agent.get(url).timeout(timeout).call();
        let mut text = String::new();
        response
            .map_err(|e| e.to_string())?
            .into_reader()
            .take(16 * 1024 * 1024)
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        Ok(text)
    }

    /// POSTs JSON as a signed-in user. The error is the HTTP status and the
    /// token Roblox wants with the next try, if any.
    #[cfg(target_os = "linux")]
    pub fn post_with_cookie(
        &self,
        url: &str,
        body: &str,
        cookie: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<String, (Option<u16>, Option<String>)> {
        let agent = agent_builder().timeout(timeout).redirects(0).build();
        let mut request = agent
            .post(url)
            .set("Content-Type", "application/json")
            .set("Cookie", cookie);
        if let Some(token) = token {
            request = request.set("X-CSRF-Token", token);
        }
        let response = request.send_string(body).map_err(|error| match error {
            ureq::Error::Status(status, response) => (
                Some(status),
                response.header("X-CSRF-Token").map(str::to_string),
            ),
            ureq::Error::Transport(_) => (None, None),
        })?;
        let status = response.status();
        let mut text = String::new();
        response
            .into_reader()
            .take(1024 * 1024)
            .read_to_string(&mut text)
            .map_err(|_| (None, None))?;
        if status != 200 {
            return Err((Some(status), None));
        }
        Ok(text)
    }

    /// GETs a text as a signed-in user. The error is the HTTP status, if any:
    /// the full one could quote the cookie. Redirects are not followed, because
    /// the cookie must not reach another site.
    #[cfg(target_os = "linux")]
    pub fn get_with_cookie(
        &self,
        url: &str,
        cookie: &str,
        timeout: Duration,
    ) -> Result<String, Option<u16>> {
        let agent = agent_builder().timeout(timeout).redirects(0).build();
        let response = agent
            .get(url)
            .set("Accept", "application/json")
            .set("Cookie", cookie)
            .call()
            .map_err(|e| Self::status_of(&e))?;
        let status = response.status();
        let mut text = String::new();
        response
            .into_reader()
            .take(1024 * 1024)
            .read_to_string(&mut text)
            .map_err(|_| None)?;
        (status == 200).then_some(text).ok_or(Some(status))
    }

    /// POSTs a JSON text and returns the cookies the server sets.
    #[cfg(target_os = "linux")]
    pub fn post_for_cookies(
        &self,
        url: &str,
        body: &str,
        timeout: Duration,
    ) -> Result<Vec<String>, String> {
        let response = self
            .agent
            .post(url)
            .timeout(timeout)
            .set("Accept", "application/json")
            .set("Content-Type", "application/json")
            .send_string(body)
            .map_err(|e| {
                Self::status_of(&e).map_or("no connection".into(), |s| format!("HTTP {s}"))
            })?;
        let cookies = response.all("set-cookie");
        Ok(cookies.into_iter().map(str::to_string).collect())
    }

    /// GETs a JSON object. HTTP errors and JSON parse errors are kept apart:
    /// the error carries the HTTP status (None for network/parse failures) so
    /// callers can react to private/missing channels.
    pub fn get_json_checked<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
    ) -> Result<T, (Option<u16>, String)> {
        let resp = self
            .agent
            .get(url)
            .call()
            .map_err(|e| (Self::status_of(&e), e.to_string()))?;
        let mut buf = Vec::new();
        resp.into_reader()
            .read_to_end(&mut buf)
            .map_err(|e| (None, e.to_string()))?;
        let body = String::from_utf8_lossy(&buf).into_owned();
        serde_json::from_str(&body).map_err(|e| (None, format!("invalid JSON from {url}: {e}")))
    }

    fn status_of(err: &ureq::Error) -> Option<u16> {
        match err {
            ureq::Error::Status(code, _) => Some(*code),
            _ => None,
        }
    }

    /// Streams the URL to `dest`, verifying the MD5 `expected` in flight if given.
    /// Retries up to three times on any failure.
    pub fn download(&self, url: &str, dest: &Path, expected: Option<&str>) -> Result<(), String> {
        let mut last_err = String::new();
        for attempt in 1..=3 {
            match self.try_download(url, dest, expected) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_err = e;
                    logger::warn(&format!(
                        "Download attempt {attempt}/3 failed for {url}: {last_err}"
                    ));
                    std::thread::sleep(Duration::from_secs(attempt as u64));
                }
            }
        }
        Err(last_err)
    }

    fn try_download(&self, url: &str, dest: &Path, expected: Option<&str>) -> Result<(), String> {
        let response = self.agent.get(url).call().map_err(|e| format!("{e}"))?;

        let mut reader = response.into_reader();
        let mut hasher = Md5::new();
        let mut file =
            std::fs::File::create(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
        let mut buf = [0u8; 128 * 1024];
        let mut total = 0usize;
        loop {
            let n = reader.read(&mut buf).map_err(|e| format!("{e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            total += n;
        }
        file.flush().ok();
        let digest = to_hex(&hasher.finalize());

        if let Some(expected) = expected {
            if !digest.eq_ignore_ascii_case(expected) {
                let _ = std::fs::remove_file(dest);
                return Err(format!(
                    "checksum mismatch for {url} (expected {expected}, got {digest})"
                ));
            }
        }
        logger::info(&format!("Downloaded {url} ({total} bytes, md5 {digest})"));
        Ok(())
    }

    /// GETs a byte string with extra headers, refusing bodies over `max_bytes`.
    /// Used by the APKPure metadata fetch (src/provider.rs).
    pub fn get_bytes(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        max_bytes: usize,
    ) -> Result<Vec<u8>, String> {
        let mut request = self.agent.get(url);
        for (name, value) in headers {
            request = request.set(name, value);
        }
        let response = request.call().map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        response
            .into_reader()
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut buf)
            .map_err(|e| e.to_string())?;
        if buf.len() > max_bytes {
            return Err(format!("response from {url} exceeds {max_bytes} bytes"));
        }
        Ok(buf)
    }

    /// Streams the URL to `dest` with a hard byte cap, removing the partial
    /// file when the cap is exceeded. Large archives get a single attempt:
    /// the provider tries the next candidate URL instead of retrying.
    pub fn download_capped(&self, url: &str, dest: &Path, max_bytes: u64) -> Result<(), String> {
        let response = self.agent.get(url).call().map_err(|e| e.to_string())?;
        let length = response
            .header("Content-Length")
            .and_then(|length| length.parse().ok())
            .unwrap_or(0);
        let mut reader = response.into_reader();
        let mut file =
            std::fs::File::create(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
        let mut buf = [0u8; 128 * 1024];
        let mut total = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > max_bytes {
                drop(file);
                let _ = std::fs::remove_file(dest);
                return Err(format!("download from {url} exceeds {max_bytes} bytes"));
            }
            file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            crate::progress::set_counted("Downloading", total, length);
        }
        file.flush().ok();
        logger::info(&format!("Downloaded {url} ({total} bytes)"));
        Ok(())
    }

    pub fn head_ok(&self, url: &str) -> Result<(), String> {
        let _ = self.agent.head(url).call().map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// The "FastHash" used by Roblox package manifests and the stock bootstrapper: uppercase MD5.
pub fn fast_hash_file(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Md5::new();
    let mut buf = [0u8; 128 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(to_hex(&hasher.finalize()))
}

pub fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{:02X}", b));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_is_a_host_and_a_port() {
        let proxy = |host: &str, port| Some((host.to_string(), port));
        assert_eq!(parse_proxy("127.0.0.1:8080"), proxy("127.0.0.1", 8080));
        assert_eq!(
            parse_proxy(" http://a.example:3128/ "),
            proxy("a.example", 3128)
        );
        for wrong in [
            "",
            "host",
            "host:0",
            ":80",
            "user:pw@host:80",
            "socks5://h:1",
        ] {
            assert_eq!(parse_proxy(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn hex_is_uppercase() {
        assert_eq!(to_hex(&[0xAB, 0x01]), "AB01");
    }

    #[test]
    fn md5_reference_vector() {
        let mut hasher = Md5::new();
        hasher.update(b"abc");
        assert_eq!(
            to_hex(&hasher.finalize()),
            "900150983CD24FB0D6963F7D28E17F72"
        );
    }
}
