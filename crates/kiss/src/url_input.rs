//! Turn what the user typed into a URL: a full URL, a host, a file, or a search.

use url::Url;

const SEARCH: &str = "https://html.duckduckgo.com/html/";

fn is_local_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').split([']', ':']).next().unwrap_or("");
    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.parse::<std::net::Ipv4Addr>().is_ok()
}

pub fn resolve(input: &str) -> Result<Url, String> {
    let text = input.trim();
    if text.is_empty() {
        return Err("empty address".into());
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("://") || lower.starts_with("data:") || lower.starts_with("file:") {
        return Url::parse(text).map_err(|e| format!("{text}: {e}"));
    }

    // A path to a local file.
    if text.starts_with('/') || text.starts_with("./") || text.starts_with("../") || text.starts_with("~/") {
        let path = match text.strip_prefix("~/") {
            Some(rest) => std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
            None => std::path::PathBuf::from(text),
        };
        if let Ok(abs) = std::fs::canonicalize(&path) {
            return Url::from_file_path(abs).map_err(|()| format!("{text}: not a file path"));
        }
    }

    let authority = text.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    let has_port = host.rsplit_once(':').is_some_and(|(_, p)| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    let looks_like_host =
        !text.contains(char::is_whitespace) && (host.contains('.') || has_port || is_local_host(host)) && !host.is_empty();

    if looks_like_host {
        let scheme = if is_local_host(host) { "http" } else { "https" };
        return Url::parse(&format!("{scheme}://{text}")).map_err(|e| format!("{text}: {e}"));
    }

    Url::parse_with_params(SEARCH, [("q", text)]).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::resolve;

    fn r(s: &str) -> String {
        resolve(s).unwrap().to_string()
    }

    #[test]
    fn full_urls_pass_through() {
        assert_eq!(r("https://example.com/a?b=1"), "https://example.com/a?b=1");
        assert_eq!(r("http://localhost:3000/"), "http://localhost:3000/");
    }

    #[test]
    fn bare_hosts_get_https() {
        assert_eq!(r("example.com"), "https://example.com/");
        assert_eq!(r("docs.rs/tokio"), "https://docs.rs/tokio");
    }

    #[test]
    fn local_hosts_get_http() {
        assert_eq!(r("localhost:3000"), "http://localhost:3000/");
        assert_eq!(r("localhost"), "http://localhost/");
        assert_eq!(r("127.0.0.1:8080/x"), "http://127.0.0.1:8080/x");
        assert_eq!(r("192.168.0.10"), "http://192.168.0.10/");
        assert_eq!(r("myserver:8080"), "https://myserver:8080/");
    }

    #[test]
    fn everything_else_is_a_search() {
        assert_eq!(r("rust terminal browser"), "https://html.duckduckgo.com/html/?q=rust+terminal+browser");
        assert_eq!(r("carbonyl"), "https://html.duckduckgo.com/html/?q=carbonyl");
        assert_eq!(r("what is a.b"), "https://html.duckduckgo.com/html/?q=what+is+a.b");
    }

    #[test]
    fn empty_is_an_error() {
        assert!(resolve("   ").is_err());
    }
}
