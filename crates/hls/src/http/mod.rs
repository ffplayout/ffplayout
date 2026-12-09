//! HTTP publication of complete HLS resources.

use std::{
    collections::HashSet,
    path::Path,
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use reqwest::{Client, ClientBuilder, Method, RequestBuilder, StatusCode, Url, redirect::Policy};
use tokio::runtime::{Builder, Runtime};

mod auth;

pub use auth::HlsHttpAuth;
use auth::UploadAuth;

pub fn parse_hls_http_directory(value: &str) -> Result<Url> {
    let invalid = "HLS HTTP target must be an HTTP(S) directory URL ending in /";
    let url = Url::parse(value.trim()).context(invalid)?;

    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path().ends_with('/')
            && !url.path().contains('%'),
        "{invalid}"
    );

    Ok(url)
}

/// Upload destination shared by all resources of an HLS output.
pub struct HttpTarget {
    directory: Url,
    client: Client,
    runtime: Option<Runtime>,
    interrupted: Box<dyn Fn() -> bool + Send + Sync>,
    auth: Option<UploadAuth>,
    _lease: UploadLease,
}

static ACTIVE_DIRECTORIES: LazyLock<Mutex<HashSet<Url>>> = LazyLock::new(Mutex::default);

struct UploadLease(Url);

impl UploadLease {
    fn acquire(directory: &Url) -> Result<Self> {
        let mut active = ACTIVE_DIRECTORIES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        ensure!(
            active.insert(directory.clone()),
            "HLS upload directory is already in use"
        );

        Ok(Self(directory.clone()))
    }
}

impl Drop for UploadLease {
    fn drop(&mut self) {
        ACTIVE_DIRECTORIES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

fn client_builder() -> ClientBuilder {
    Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
}

impl HttpTarget {
    /// Create a synchronous uploader for a blocking worker. The callback is
    /// checked before each PUT and while awaiting its response.
    pub fn new(
        path: &str,
        interrupted: impl Fn() -> bool + Send + Sync + 'static,
        auth: Option<&HlsHttpAuth>,
    ) -> Result<Self> {
        let url = Url::parse(path).context("invalid HLS HTTP URL")?;

        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none(),
            "invalid HLS HTTP target"
        );
        ensure!(
            auth.is_none() || url.scheme() == "https",
            "HLS HTTP authentication requires HTTPS"
        );

        let directory = parse_hls_http_directory(url.join(".")?.as_str())?;
        let auth = auth.map(HlsHttpAuth::resolve).transpose()?;
        let client = client_builder().build()?;
        let runtime = Builder::new_current_thread().enable_all().build()?;
        let lease = UploadLease::acquire(&directory)?;

        Ok(Self {
            directory,
            client,
            runtime: Some(runtime),
            interrupted: Box::new(interrupted),
            auth,
            _lease: lease,
        })
    }

    pub fn put(&self, path: &Path, contents: Bytes) -> Result<()> {
        self.check_interrupted()?;

        let (name, url) = self.resource_url(path)?;
        let content_type = match path.extension().and_then(|ext| ext.to_str()) {
            Some("m3u8") => "application/vnd.apple.mpegurl",
            Some("ts") => "video/mp2t",
            Some("mp4" | "m4s") => "video/mp4",
            Some("vtt") => "text/vtt",
            _ => anyhow::bail!("unsupported HLS upload file type"),
        };
        let request = self.request(Method::PUT, url, Some(content_type), &contents)?;

        self.run(async {
            let response = request
                .body(contents)
                .send()
                .await
                .map_err(reqwest::Error::without_url)?;

            ensure!(response.status().is_success(), "HTTP {}", response.status());

            Ok(())
        })
        .with_context(|| format!("PUT {name}"))
    }

    /// Return no resource when the origin lacks a readable object or it exceeds the limit.
    pub fn get(&self, path: &Path, limit: usize) -> Result<Option<Vec<u8>>> {
        self.check_interrupted()?;

        let (name, url) = self.resource_url(path)?;
        let request = self
            .request(Method::GET, url, None, &[])?
            .header(reqwest::header::CACHE_CONTROL, "no-cache");

        self.run(async {
            let mut response = request.send().await.map_err(reqwest::Error::without_url)?;
            match response.status() {
                StatusCode::OK => {}
                StatusCode::UNAUTHORIZED
                | StatusCode::FORBIDDEN
                | StatusCode::NOT_FOUND
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::GONE
                | StatusCode::NOT_IMPLEMENTED => {
                    return Ok(None);
                }
                status => anyhow::bail!("HTTP {status}"),
            }

            let oversized = || {
                log::warn!("Ignoring HLS resume resource {name}: exceeds {limit} bytes");
                Ok(None)
            };
            if response
                .content_length()
                .is_some_and(|length| length > limit as u64)
            {
                return oversized();
            }

            let mut contents = Vec::new();

            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(reqwest::Error::without_url)?
            {
                if chunk.len() > limit - contents.len() {
                    return oversized();
                }

                contents.extend_from_slice(&chunk);
            }

            Ok(Some(contents))
        })
        .with_context(|| format!("GET {name}"))
    }

    fn resource_url<'a>(&self, path: &'a Path) -> Result<(&'a str, Url)> {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("missing HLS resource filename")?;
        let mut url = self.directory.clone();

        url.path_segments_mut()
            .map_err(|()| anyhow::anyhow!("invalid HLS HTTP directory"))?
            .pop_if_empty()
            .push(name);

        Ok((name, url))
    }

    fn request(
        &self,
        method: Method,
        url: Url,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<RequestBuilder> {
        let mut request = self.client.request(method.clone(), url.clone());
        if let Some(content_type) = content_type {
            request = request.header(reqwest::header::CONTENT_TYPE, content_type);
        }

        if let Some(auth) = &self.auth {
            request = auth
                .apply(
                    request,
                    &method,
                    &url,
                    content_type,
                    body,
                    SystemTime::now(),
                )
                .context("authenticating HLS HTTP request")?;
        }

        Ok(request)
    }

    fn check_interrupted(&self) -> Result<()> {
        ensure!(!(self.interrupted)(), "HLS HTTP upload interrupted");

        Ok(())
    }

    fn run<T>(&self, operation: impl Future<Output = Result<T>>) -> Result<T> {
        let runtime = self
            .runtime
            .as_ref()
            .context("HLS HTTP runtime is unavailable")?;

        runtime.block_on(async {
            let cancelled = async {
                while !(self.interrupted)() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };

            tokio::select! {
                biased;
                () = cancelled => anyhow::bail!("HLS HTTP upload interrupted"),
                result = operation => {
                    self.check_interrupted()?;
                    result
                }
            }
        })
    }
}

impl Drop for HttpTarget {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            // A system DNS lookup can still be in a blocking task after cancellation.
            runtime.shutdown_background();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
    };

    use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};

    use super::*;

    #[test]
    fn authenticated_upload_requires_https_before_loading_credentials() {
        let auth = HlsHttpAuth::Bearer {
            token_env: "TEST_HLS_TOKEN".into(),
        };
        let result = HttpTarget::new(
            "http://origin.example/live/stream.m3u8",
            || false,
            Some(&auth),
        );

        assert!(matches!(result, Err(error) if error.to_string().contains("requires HTTPS")));
    }

    #[test]
    fn interrupted_upload_stops_before_opening_a_connection() {
        let target = HttpTarget::new("http://127.0.0.1:1/live/stream.m3u8", || true, None).unwrap();
        let result = target.put(Path::new("stream.m3u8"), Bytes::from_static(b"#EXTM3U"));

        assert!(
            matches!(result, Err(error) if format!("{error:#}").contains("upload interrupted"))
        );
    }

    #[test]
    fn oversized_chunked_resume_resource_is_skipped_but_503_is_retryable() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let path = format!("http://{}/live/stream.m3u8", listener.local_addr().unwrap());
        let target = HttpTarget::new(&path, || false, None).unwrap();
        let origin = thread::spawn(move || {
            for response in [
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n4\r\ntext\r\n1\r\n!\r\n0\r\n\r\n",
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ] {
                let (stream, _) = listener.accept().unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();

                loop {
                    line.clear();
                    if stream.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }

                stream.get_mut().write_all(response.as_bytes()).unwrap();
            }
        });
        let playlist = Path::new("stream.m3u8");

        assert_eq!(target.get(playlist, 4).unwrap(), None);
        assert!(format!("{:#}", target.get(playlist, 4).unwrap_err()).contains("HTTP 503"));
        origin.join().unwrap();
    }

    #[test]
    fn interrupt_cancels_a_put_before_the_origin_responds() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let path = format!("http://{}/live/stream.m3u8", listener.local_addr().unwrap());
        let interrupted = Arc::new(AtomicBool::new(false));
        let worker_interrupted = interrupted.clone();
        let (connected, accepted) = mpsc::channel();
        let (upload_done, result) = mpsc::channel();
        let origin = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = [0; 256];

            assert!(socket.read(&mut request).unwrap() > 0);
            connected.send(()).unwrap();
            // Hold the response indefinitely and observe the client disconnect.
            loop {
                match socket.read(&mut request) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => break,
                    Err(error) => panic!("PUT connection stayed open: {error}"),
                }
            }
        });
        let worker = thread::spawn(move || {
            let target = HttpTarget::new(
                &path,
                move || worker_interrupted.load(Ordering::Acquire),
                None,
            )
            .unwrap();
            let result = target.put(Path::new("stream.m3u8"), Bytes::from_static(b"#EXTM3U"));

            upload_done.send(result).unwrap();
        });

        accepted.recv_timeout(Duration::from_secs(3)).unwrap();
        interrupted.store(true, Ordering::Release);

        let result = result.recv_timeout(Duration::from_secs(2)).unwrap();

        assert!(
            matches!(result, Err(error) if format!("{error:#}").contains("upload interrupted"))
        );
        worker.join().unwrap();
        origin.join().unwrap();
    }

    #[test]
    fn another_writer_can_use_the_directory_only_after_release() {
        let first =
            HttpTarget::new("http://origin.example/claimed/first.m3u8", || false, None).unwrap();
        let open_same = || {
            HttpTarget::new(
                "http://ORIGIN.example:80/claimed/second.m3u8",
                || false,
                None,
            )
        };

        assert!(matches!(open_same(), Err(error) if error.to_string().contains("already in use")));
        assert!(HttpTarget::new("http://origin.example/other/first.m3u8", || false, None).is_ok());
        drop(first);

        assert!(open_same().is_ok());
    }

    #[test]
    fn authenticated_put_and_get_reach_the_https_origin() {
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let directory =
            Url::parse(&format!("https://{}/live/", listener.local_addr().unwrap())).unwrap();
        let trust = reqwest::Certificate::from_der(cert.der().as_ref()).unwrap();
        let tls = ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
        )
        .unwrap();
        let origin = thread::spawn(move || {
            let tls = Arc::new(tls);
            for (method, response) in [
                (
                    "PUT",
                    &b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"[..],
                ),
                (
                    "GET",
                    &b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\n#EXTM3U"[..],
                ),
            ] {
                let (socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let connection = ServerConnection::new(tls.clone()).unwrap();
                let mut reader = BufReader::new(StreamOwned::new(connection, socket));
                let mut line = String::new();

                reader.read_line(&mut line).unwrap();
                assert_eq!(
                    line.trim_end(),
                    format!("{method} /live/stream.m3u8 HTTP/1.1")
                );

                let mut authorized = false;

                loop {
                    line.clear();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    authorized |= line.trim_end() == "authorization: Basic dGVzdDpwYXNz";
                }
                assert!(authorized);

                if method == "PUT" {
                    let mut body = [0; 7];

                    reader.read_exact(&mut body).unwrap();
                    assert_eq!(&body, b"#EXTM3U");
                }

                reader.get_mut().write_all(response).unwrap();
            }
        });
        let target = HttpTarget {
            _lease: UploadLease::acquire(&directory).unwrap(),
            directory,
            client: client_builder().tls_certs_only([trust]).build().unwrap(),
            runtime: Some(Builder::new_current_thread().enable_all().build().unwrap()),
            interrupted: Box::new(|| false),
            auth: Some(UploadAuth::Basic {
                username: "test".into(),
                password: "pass".into(),
            }),
        };

        target
            .put(Path::new("stream.m3u8"), Bytes::from_static(b"#EXTM3U"))
            .unwrap();
        assert_eq!(
            target.get(Path::new("stream.m3u8"), 32).unwrap().as_deref(),
            Some(&b"#EXTM3U"[..])
        );
        origin.join().unwrap();
    }
}
