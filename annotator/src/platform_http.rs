//! No shared headers, redirects, automatic retries or response bodies in errors.
use anyhow::{Result, anyhow, ensure};
use reqwest::{
    Url,
    blocking::{Body, Client},
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde_json::Value;
use std::{io::Read, time::Duration};
use zeroize::Zeroizing;

pub type Key = Zeroizing<String>;
#[derive(Debug)]
pub struct NotFound;
impl std::fmt::Display for NotFound {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str("Platform HTTP 404")
    }
}
impl std::error::Error for NotFound {}

pub trait Transport {
    fn api(&self, path: &str, body: Option<Value>) -> Result<Value>;
    fn wait_for_ingest(&self, attempt: u32) -> bool;
    fn put(
        &self,
        url: &str,
        headers: HeaderMap,
        body: Box<dyn Read + Send>,
        size: u64,
    ) -> Result<Option<String>>;
}

pub struct Http {
    platform: Client,
    storage: Client,
    pub key: Key,
}

fn client() -> Result<Client> {
    Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|_| anyhow!("HTTPS unavailable"))
}

impl Http {
    pub fn new(key: Key) -> Result<Self> {
        ensure!(
            !key.is_empty() && key.len() <= 2048 && key.bytes().all(|b| b.is_ascii_graphic()),
            "Invalid key"
        );
        Ok(Self {
            platform: client()?,
            storage: client()?,
            key,
        })
    }
}

pub fn storage_headers(url: &str, headers: &Value) -> Result<HeaderMap> {
    let url = Url::parse(url).map_err(|_| anyhow!("Invalid storage URL"))?;
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url.fragment().is_none()
            && url.domain().is_some_and(|s| s.ends_with(".amazonaws.com")
                || s.ends_with(".r2.cloudflarestorage.com")
                || s == "storage.googleapis.com"
                || s.ends_with(".storage.googleapis.com")
                || s.ends_with(".blob.core.windows.net")),
        "Unrecognized signed storage destination"
    );
    let mut result = HeaderMap::new();
    for (name, value) in headers
        .as_object()
        .ok_or_else(|| anyhow!("Invalid storage headers"))?
    {
        let lower = name.to_ascii_lowercase();
        ensure!(
            matches!(
                lower.as_str(),
                "content-type" | "if-none-match" | "content-md5"
            ) || lower.starts_with("x-amz-")
                || lower.starts_with("x-goog-")
                || lower.starts_with("x-ms-"),
            "Unexpected storage header"
        );
        let name =
            HeaderName::from_bytes(name.as_bytes()).map_err(|_| anyhow!("Invalid header name"))?;
        let value = value
            .as_str()
            .and_then(|s| HeaderValue::from_str(s).ok())
            .ok_or_else(|| anyhow!("Invalid header value"))?;
        ensure!(
            result.insert(name, value).is_none(),
            "Duplicate storage header"
        );
    }
    Ok(result)
}

impl Transport for Http {
    fn wait_for_ingest(&self, attempt: u32) -> bool {
        if attempt >= 120 {
            return false;
        }
        std::thread::sleep(Duration::from_secs(match attempt {
            0..=4 => 5,
            _ => 15,
        }));
        true
    }

    fn api(&self, path: &str, body: Option<Value>) -> Result<Value> {
        let url = format!("https://api.ultralytics.com/v1/{path}");
        let req = match body {
            Some(v) => self.platform.post(url).json(&v),
            None => self.platform.get(url),
        };
        let res = req
            .bearer_auth(self.key.as_str())
            .timeout(Duration::from_secs(60))
            .send()
            .map_err(|_| anyhow!("Platform request failed or timed out"))?;
        if res.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(NotFound.into());
        }
        ensure!(
            res.status().is_success(),
            "Platform HTTP {}",
            res.status().as_u16()
        );
        serde_json::from_reader(res.take(8 * 1024 * 1024))
            .map_err(|_| anyhow!("Invalid Platform response"))
    }
    fn put(
        &self,
        url: &str,
        headers: HeaderMap,
        body: Box<dyn Read + Send>,
        size: u64,
    ) -> Result<Option<String>> {
        let res = self
            .storage
            .put(url)
            .headers(headers)
            .timeout(Duration::from_secs(7200))
            .body(Body::sized(body, size))
            .send()
            .map_err(|_| anyhow!("Storage transfer failed"))?;
        ensure!(
            res.status().is_success(),
            "Storage HTTP {}",
            res.status().as_u16()
        );
        Ok(res
            .headers()
            .get("etag")
            .and_then(|s| s.to_str().ok())
            .map(str::to_owned))
    }
}

#[cfg(windows)]
pub fn credential(save: Option<&Key>) -> Result<Key> {
    use windows_sys::Win32::Security::Credentials::*;
    let mut target: Vec<u16> = "ReplayLab/Ultralytics/v1\0".encode_utf16().collect();
    if let Some(key) = save {
        let record = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            CredentialBlobSize: key.len().try_into()?,
            CredentialBlob: key.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // The UTF-16 target and key outlive the synchronous Win32 call.
        ensure!(
            unsafe { CredWriteW(&record, 0) } != 0,
            "Windows Credential Manager could not save the key"
        );
        return Ok(Key::default());
    }
    let mut record = std::ptr::null_mut();
    ensure!(
        unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut record) } != 0,
        "Enter a key to connect first"
    );
    // Copy only the length reported by CredReadW, then release the OS allocation.
    let key = unsafe {
        let c = &*record;
        let key = if c.CredentialBlob.is_null() || c.CredentialBlobSize > 2048 {
            None
        } else {
            std::str::from_utf8(std::slice::from_raw_parts(
                c.CredentialBlob,
                c.CredentialBlobSize as usize,
            ))
            .ok()
            .map(|s| Key::new(s.to_owned()))
        };
        CredFree(record.cast());
        key
    };
    key.ok_or_else(|| anyhow!("Invalid saved credential"))
}
#[cfg(not(windows))]
pub fn credential(_: Option<&Key>) -> Result<Key> {
    anyhow::bail!("Secure Platform connection requires Windows Credential Manager")
}
