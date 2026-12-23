//! The decoder sees a single stream: replay the saved prefix, then tee the
//! HTTP suffix into the same file. Both halves pass through the same digest.

use std::fs::File;
use std::future::Future;
use std::io::{self, Read, Seek, Write};
use std::path::Path;
use std::time::Duration;

use bytes::Bytes;
use reqwest::{header, Client, Response, StatusCode};
use sha2::{Digest, Sha256};
use tokio::runtime::Runtime;

use super::{invalid, open_part, spec::Source, Progress};

pub(super) struct Network {
    client: Client,
    runtime: Runtime,
}

impl Network {
    pub fn new() -> io::Result<Self> {
        crate::ai::gateway::install_tls();
        let client = Client::builder()
            .no_proxy()
            .https_only(true)
            .referer(false)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30))
            .user_agent(crate::http::user_agent())
            .build()
            .map_err(io::Error::other)?;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        Ok(Self { client, runtime })
    }

    #[cfg(test)]
    pub(super) fn loopback() -> Self {
        let mut network = Self::new().unwrap();
        network.client = Client::builder()
            .no_proxy()
            .pool_max_idle_per_host(0)
            .timeout(Duration::from_secs(15))
            .user_agent(crate::http::user_agent())
            .build()
            .unwrap();
        network
    }

    // The worker can cancel even during DNS, connect or a stalled body read.
    fn wait<T>(&self, request: impl Future<Output = reqwest::Result<T>>, progress: &Progress) -> io::Result<T> {
        self.runtime.block_on(async {
            tokio::pin!(request);
            loop {
                tokio::select! {
                    result = &mut request => return result.map_err(|e| {
                        let reason = if e.is_redirect() || e.is_builder() { "invalid request" } else { "network" };
                        io::Error::other(format!("{reason}: {}", e.without_url()))
                    }),
                    _ = tokio::time::sleep(Duration::from_millis(200)) => progress.poll()?,
                }
            }
        })
    }

    fn request(&self, source: &Source, have: &mut u64, progress: &Progress) -> io::Result<Body> {
        #[cfg(test)]
        if source.url.starts_with("file://") {
            let path = reqwest::Url::parse(source.url).unwrap().to_file_path().unwrap();
            let mut file = File::open(path)?;
            file.seek(io::SeekFrom::Start(*have))?;
            return Ok(Body::Fixture(file));
        }
        let mut current = reqwest::Url::parse(source.url)
            .map_err(|e| io::Error::other(format!("invalid request: {e}")))?;
        let mut hops = 0usize;
        loop {
            let mut ip_candidate = self.wait(
                async { Ok(crate::mirror_ip::candidate_ip_url_async(current.as_str(), None).await) },
                progress,
            )?;
            let response = loop {
                let (active_client, target_url) = if let Some(candidate) = &ip_candidate {
                    if let (Some(dual_client), Ok(ip_url)) = (
                        crate::mirror_ip::dual_san_client(&candidate.logical_host, crate::mirror_ip::ClientProfile::Transfer),
                        reqwest::Url::parse(&candidate.url),
                    ) {
                        (dual_client, ip_url)
                    } else {
                        ip_candidate = None;
                        (self.client.clone(), current.clone())
                    }
                } else {
                    (self.client.clone(), current.clone())
                };
                let mut request = active_client.get(target_url).header(header::ACCEPT_ENCODING, "identity");
                if *have != 0 {
                    request = request.header(header::RANGE, format!("bytes={have}-"));
                }
                let using_ip = ip_candidate.is_some();
                // send() constructs timeout timers, so build it inside the runtime.
                let result = self.wait(
                    async {
                        if using_ip {
                            match tokio::time::timeout(Duration::from_secs(15), request.send()).await {
                                Ok(res) => res.map(Some),
                                Err(_) => Ok(None),
                            }
                        } else {
                            request.send().await.map(Some)
                        }
                    },
                    progress,
                );
                match result {
                    Ok(None) => {
                        if let Some(candidate) = ip_candidate.take() {
                            crate::mirror_ip::record_fallback(&candidate.logical_host);
                        }
                        continue;
                    }
                    Ok(Some(resp)) if ip_candidate.is_some() && crate::mirror_ip::should_fallback_status(resp.status().as_u16()) => {
                        if let Some(candidate) = ip_candidate.take() {
                            crate::mirror_ip::record_fallback(&candidate.logical_host);
                        }
                        continue;
                    }
                    Ok(Some(resp)) => break resp,
                    Err(err) if ip_candidate.is_some() => {
                        if let Some(candidate) = ip_candidate.take() {
                            crate::mirror_ip::record_fallback(&candidate.logical_host);
                            continue;
                        }
                        return Err(err);
                    }
                    Err(err) => return Err(err),
                }
            };
            let status = response.status();
            if status.is_redirection() {
                let Some(location) = response.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()) else {
                    return Err(io::Error::other("invalid request: redirect missing location"));
                };
                if hops >= 4 {
                    return Err(io::Error::other("invalid request: too many redirects"));
                }
                let next = current
                    .join(location)
                    .map_err(|e| io::Error::other(format!("invalid request: {e}")))?;
                #[cfg(not(test))]
                if next.scheme() != "https" {
                    return Err(io::Error::other("invalid request: non-HTTPS redirect"));
                }
                if let Some(candidate) = ip_candidate.take() {
                    if next.origin() == current.origin() {
                        crate::mirror_ip::record_fallback(&candidate.logical_host);
                    }
                }
                current = next;
                hops += 1;
                continue;
            }
            match status {
                // A server ignoring Range sent the entire object. Discard
                // the stale prefix and use this response from byte zero.
                StatusCode::OK => *have = 0,
                StatusCode::PARTIAL_CONTENT if *have > 0 => {
                    let expected = format!("bytes {have}-{}/{}", source.size - 1, source.size);
                    if response.headers().get(header::CONTENT_RANGE).is_none_or(|r| r != expected.as_str()) {
                        *have = 0;
                        continue;
                    }
                }
                StatusCode::RANGE_NOT_SATISFIABLE if *have > 0 => {
                    *have = 0;
                    continue;
                }
                _ if status.is_server_error() || matches!(status.as_u16(), 408 | 425 | 429) => {
                    return Err(io::Error::other(format!("network: HTTP {status}")));
                }
                _ => return Err(io::Error::other(format!("download failed: HTTP {status}"))),
            }
            if response.content_length().is_some_and(|len| len != source.size - *have) {
                return Err(invalid("download size mismatch"));
            }
            return Ok(Body::Http(response, Bytes::new()));
        }
    }

    pub fn fetch(
        &self,
        source: &Source,
        path: &Path,
        progress: &Progress,
        mut consume: impl FnMut(&mut dyn Read) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut file = open_part(path)?;
        let mut have = file.metadata()?.len();
        if have > source.size {
            have = 0;
        }
        let base = progress.done.get();
        loop {
            progress.update(base + have)?;
            let body = if have == source.size && have > 0 { Body::Complete } else { self.request(source, &mut have, progress)? };
            file.set_len(have)?;
            file.rewind()?;
            let mut stream = Transfer {
                network: self,
                body,
                file: &mut file,
                progress,
                base,
                size: source.size,
                prefix: have,
                position: 0,
                synced: have,
                digest: Sha256::new(),
                failure: None,
            };
            let result = consume(&mut stream).and_then(|_| io::copy(&mut stream, &mut io::sink()));
            stream.file.sync_all()?;
            if let Some(error) = stream.failure {
                return Err(error);
            }
            let check =
                result.and_then(
                    |_| {
                        if matches_digest(stream.digest, source) {
                            Ok(())
                        } else {
                            Err(invalid("download sha256 mismatch"))
                        }
                    },
                );
            // A stale or torn prefix can cause a decoder error before the
            // final hash check. Retry once from scratch in either case.
            if let Err(error) = &check {
                if error.kind() == io::ErrorKind::InvalidData {
                    file.set_len(0)?;
                    if have != 0 {
                        have = 0;
                        continue;
                    }
                }
            }
            return check;
        }
    }
}

pub(super) fn matches_digest(digest: Sha256, source: &Source) -> bool {
    let hex: String = digest.finalize().iter().map(|b| format!("{b:02x}")).collect();
    hex.eq_ignore_ascii_case(source.sha256)
}

enum Body {
    Complete,
    Http(Response, Bytes),
    #[cfg(test)]
    Fixture(File),
}

struct Transfer<'a> {
    network: &'a Network,
    body: Body,
    file: &'a mut File,
    progress: &'a Progress<'a>,
    base: u64,
    size: u64,
    prefix: u64,
    position: u64,
    synced: u64,
    digest: Sha256,
    // Preserve the original error even if gzip or tar wraps it.
    failure: Option<io::Error>,
}

impl Transfer<'_> {
    fn next(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.position < self.prefix {
            let n = self.file.read(buf)?;
            if n == 0 {
                return Err(io::Error::other("unexpected end of staged file"));
            }
            return Ok(n);
        }
        let n = match &mut self.body {
            Body::Complete => 0,
            #[cfg(test)]
            Body::Fixture(file) => file.read(buf)?,
            Body::Http(response, chunk) => {
                while chunk.is_empty() {
                    let Some(bytes) = self.network.wait(response.chunk(), self.progress)? else { break };
                    *chunk = bytes;
                }
                let n = buf.len().min(chunk.len());
                buf[..n].copy_from_slice(&chunk.split_to(n));
                n
            }
        };
        let end = self.position + n as u64;
        if end > self.size {
            return Err(invalid("download exceeds declared size"));
        }
        if n == 0 && end < self.size {
            return Err(io::Error::other("network: incomplete download"));
        }
        self.file.write_all(&buf[..n])?;
        if end - self.synced >= 4 << 20 {
            self.file.sync_data()?;
            self.synced = end;
        }
        Ok(n)
    }
}

impl Read for Transfer<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let result = self.next(buf).and_then(|n| {
            self.digest.update(&buf[..n]);
            self.position += n as u64;
            self.progress.update(self.base + self.position.max(self.prefix))?;
            Ok(n)
        });
        result.map_err(|error| {
            let copy = io::Error::other(error.to_string());
            self.failure = Some(error);
            copy
        })
    }
}
