//! Networking for the light engine: one reqwest client shared by page loads
//! and sub-resources (CSS, images, fonts).

use std::sync::Arc;
use std::time::Duration;

use blitz_traits::net::{Body, Bytes, NetHandler, NetProvider, Request};
use reqwest::header::{ACCEPT, ACCEPT_LANGUAGE, CONTENT_TYPE, HeaderMap, HeaderValue};
use tokio::sync::Semaphore;

/// A current Firefox identity. Sites gate on it: with an old or unknown
/// user-agent many answer 403 or serve an "upgrade your browser" page.
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
const MAX_CONCURRENT: usize = 32;

/// A fetched top-level document, already converted to HTML text.
pub struct Page {
    pub url: String,
    pub html: String,
}

pub struct Net {
    /// Built on first use, on a network thread: loading root certificates must
    /// not delay the first frame.
    client: Arc<tokio::sync::OnceCell<reqwest::Client>>,
    rt: tokio::runtime::Handle,
    limit: Arc<Semaphore>,
    /// Called after every sub-resource completes so the UI repaints.
    wake: Arc<dyn Fn() + Send + Sync>,
}

fn accept_language() -> String {
    let lang = std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LC_MESSAGES"))
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_default();
    // "pt_BR.UTF-8" -> "pt-BR"
    let tag = lang.split('.').next().unwrap_or("").replace('_', "-");
    let valid = tag.len() >= 2 && tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !valid || tag.eq_ignore_ascii_case("c") || tag.eq_ignore_ascii_case("posix") {
        return "en-US,en;q=0.9".into();
    }
    let base = tag.split('-').next().unwrap_or("en");
    if base == "en" {
        format!("{tag},en;q=0.9")
    } else {
        format!("{tag},{base};q=0.9,en;q=0.8")
    }
}

/// rustls with the Mozilla root set compiled in, plus whatever the system trusts.
fn tls_config() -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    // ring rather than aws-lc: it cross-compiles to every Linux target with no
    // extra toolchain. (rustls marks it deprecated only for lacking post-quantum
    // key exchange.)
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    config
}

fn build_client() -> reqwest::Client {
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/png,image/svg+xml,*/*;q=0.8"),
        );
        if let Ok(v) = HeaderValue::from_str(&accept_language()) {
            headers.insert(ACCEPT_LANGUAGE, v);
        }
        reqwest::Client::builder()
            .tls_backend_preconfigured(tls_config())
            .user_agent(USER_AGENT)
            .default_headers(headers)
            .cookie_store(true)
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .build()
            .expect("failed to build HTTP client")
}

impl Net {
    pub fn new(rt: tokio::runtime::Handle, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let net = Self { client: Default::default(), rt, limit: Arc::new(Semaphore::new(MAX_CONCURRENT)), wake };
        // Warm the client up in the background so the first request finds it ready.
        let cell = net.client.clone();
        net.rt.spawn(async move {
            cell.get_or_init(|| async { build_client() }).await;
        });
        net
    }

    /// Fetch a top-level document. `done` runs on a network thread.
    pub fn load_page(&self, request: Request, done: impl FnOnce(Result<Page, String>) + Send + 'static) {
        let cell = self.client.clone();
        self.rt.spawn(async move {
            let client = cell.get_or_init(|| async { build_client() }).await.clone();
            done(load_page(client, request).await);
        });
    }
}

fn build(client: &reqwest::Client, request: Request) -> reqwest::RequestBuilder {
    let mut req = client.request(request.method, request.url).headers(request.headers);
    if let Some(ct) = request.content_type.as_deref() {
        req = req.header(CONTENT_TYPE, ct);
    }
    match request.body {
        Body::Bytes(bytes) => req.body(bytes),
        Body::Form(form) => req.form(&form),
        Body::Empty => req,
    }
}

fn local_bytes(url: &url::Url) -> Option<Result<Bytes, String>> {
    match url.scheme() {
        "data" => Some(
            data_url::DataUrl::process(url.as_str())
                .map_err(|e| format!("{e:?}"))
                .and_then(|d| d.decode_to_vec().map_err(|e| format!("{e:?}")))
                .map(|(bytes, _)| Bytes::from(bytes)),
        ),
        "file" => Some(
            url.to_file_path()
                .map_err(|()| "not a file path".to_string())
                .and_then(|p| std::fs::read(p).map_err(|e| e.to_string()))
                .map(Bytes::from),
        ),
        _ => None,
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A minimal page for errors and non-HTML content.
pub fn message_page(title: &str, detail: &str) -> String {
    format!(
        "<!doctype html><html><head><title>{t}</title><style>\
         body{{font:16px system-ui,sans-serif;margin:48px;color:#222;background:#fff}}\
         h1{{font-size:22px;margin:0 0 12px}}p{{color:#555;white-space:pre-wrap}}</style></head>\
         <body><h1>{t}</h1><p>{d}</p></body></html>",
        t = escape(title),
        d = escape(detail)
    )
}

async fn load_page(client: reqwest::Client, request: Request) -> Result<Page, String> {
    let url = request.url.clone();
    if let Some(local) = local_bytes(&url) {
        let bytes = local?;
        let name = url.path().to_ascii_lowercase();
        let is_image = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg"].iter().any(|e| name.ends_with(e));
        let html = if is_image {
            format!("<!doctype html><body style=\"margin:0\"><img src=\"{}\">", escape(url.as_str()))
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };
        return Ok(Page { url: url.to_string(), html });
    }

    let response = build(&client, request).send().await.map_err(describe)?;
    let status = response.status();
    let final_url = response.url().to_string();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = content_type.split(';').next().unwrap_or("").trim().to_string();

    let html = if mime.starts_with("image/") {
        format!(
            "<!doctype html><body style=\"margin:0;background:#222\"><img src=\"{}\" style=\"max-width:100%\">",
            escape(&final_url)
        )
    } else if mime.is_empty() || mime.contains("html") || mime.contains("xml") {
        // `text()` honours the charset from the Content-Type header.
        let body = response.text().await.map_err(describe)?;
        if body.trim().is_empty() && !status.is_success() {
            message_page(&format!("HTTP {}", status.as_u16()), &final_url)
        } else {
            body
        }
    } else if mime.starts_with("text/") || mime.contains("json") || mime.contains("javascript") {
        let body = response.text().await.map_err(describe)?;
        format!(
            "<!doctype html><body style=\"margin:16px\"><pre style=\"white-space:pre-wrap;word-break:break-word\">{}</pre>",
            escape(&body)
        )
    } else {
        message_page("Cannot display this content", &format!("{final_url}\nContent-Type: {mime}"))
    };
    Ok(Page { url: final_url, html })
}

fn describe(err: reqwest::Error) -> String {
    // Walk the source chain: the top-level message alone is usually just "error sending request".
    let mut text = err.to_string();
    let mut source = std::error::Error::source(&err);
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    text
}

impl NetProvider for Net {
    fn fetch(&self, _doc_id: usize, mut request: Request, handler: Box<dyn NetHandler>) {
        let cell = self.client.clone();
        let limit = self.limit.clone();
        let wake = self.wake.clone();
        self.rt.spawn(async move {
            let url = request.url.to_string();
            let signal = request.signal.take();
            let result: Result<(String, Bytes), String> = match local_bytes(&request.url) {
                Some(local) => local.map(|bytes| (url.clone(), bytes)),
                None => {
                    let client = cell.get_or_init(|| async { build_client() }).await.clone();
                    let _permit = limit.acquire().await;
                    async {
                        let response = build(&client, request).send().await.map_err(describe)?;
                        if !response.status().is_success() {
                            return Err(format!("HTTP {}", response.status().as_u16()));
                        }
                        let final_url = response.url().to_string();
                        let bytes = response.bytes().await.map_err(describe)?;
                        Ok((final_url, bytes))
                    }
                    .await
                }
            };
            if signal.is_some_and(|s| s.aborted()) {
                handler.error(url, "aborted".into());
            } else {
                match result {
                    Ok((final_url, bytes)) => handler.bytes(final_url, bytes),
                    Err(e) => handler.error(url, e),
                }
            }
            wake();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_html() {
        assert_eq!(escape("<a href=\"x\">&</a>"), "&lt;a href=&quot;x&quot;&gt;&amp;&lt;/a&gt;");
        assert!(message_page("Oops <b>", "why").contains("Oops &lt;b&gt;"));
    }
}
