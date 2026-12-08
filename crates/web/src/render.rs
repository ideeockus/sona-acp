//! Pages that are empty without JavaScript, rendered by Lightpanda (D114).
//!
//! The browser runs in a short container per page. Every request it makes, the page's
//! scripts and resources included, goes through our proxy, which resolves the name
//! itself, admits only public addresses and only the credential of that one render. The
//! browser's own `--block-private-networks` is no layer under it: behind a proxy the
//! browser resolves nothing, so the flag would judge only the proxy's address and refuse
//! it. On Linux the agents' network keeps the container off the host as a second layer.
//! The credential goes as Basic proxy auth in the proxy's URL: Lightpanda sends that
//! with every CONNECT, while a bearer token it does not.

use crate::guard::is_public;
use control_plane_common::{Error, Result};
use rand::RngCore;
use std::collections::HashSet;
use std::net::SocketAddr;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream, lookup_host};
use tokio::process::Command;

/// The browser gives up on the page first; the container is killed after.
const PAGE_MS: u64 = 20_000;
const CONTAINER_TIMEOUT: Duration = Duration::from_secs(30);
/// How long one proxied connection may last.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_HEAD: usize = 16 * 1024;
const MAX_HTML: usize = 5 * 1024 * 1024;

/// Where the browser runs and how it reaches our proxy.
pub struct RenderConfig {
    /// Lightpanda's image, pinned by digest.
    pub image: String,
    /// The Docker network agents join; the browser joins it too (D88).
    pub network: Option<String>,
    /// Where the proxy listens: on the API's address; port 0 lets the OS pick one.
    pub listen: SocketAddr,
    /// The host as the container sees it, e.g. `host.docker.internal`.
    pub reach_host: String,
}

pub struct Renderer {
    image: String,
    network: Option<String>,
    reach: String,
    /// The `Proxy-Authorization` value of each render in progress.
    tokens: Arc<Mutex<HashSet<String>>>,
}

impl Renderer {
    /// Starts the proxy; it runs for the control plane's lifetime.
    pub async fn start(config: RenderConfig) -> Result<Self> {
        let failed =
            |e: std::io::Error| Error::Internal(format!("render proxy on {}: {e}", config.listen));
        let listener = TcpListener::bind(config.listen).await.map_err(failed)?;
        let port = listener.local_addr().map_err(failed)?.port();
        let tokens = Arc::new(Mutex::new(HashSet::new()));
        tokio::spawn(accept(listener, tokens.clone()));
        Ok(Self {
            image: config.image,
            network: config.network,
            reach: format!("{}:{port}", config.reach_host),
            tokens,
        })
    }

    /// The page's DOM as HTML after its scripts ran.
    pub async fn render(&self, url: &str) -> std::result::Result<String, String> {
        let token = token();
        let credential = format!("Basic {}", base64(format!("render:{token}").as_bytes()));
        self.tokens().insert(credential.clone());
        let rendered = self.run(url, &token).await;
        self.tokens().remove(&credential);
        rendered
    }

    async fn run(&self, url: &str, token: &str) -> std::result::Result<String, String> {
        let name = format!("sona-render-{}", &token[..12]);
        let mut args: Vec<String> = [
            "run",
            "--rm",
            "--name",
            &name,
            "--read-only",
            "--tmpfs",
            "/tmp",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--memory",
            "512m",
            "--memory-swap",
            "512m",
            "--cpus",
            "0.5",
            "--pids-limit",
            "128",
        ]
        .map(str::to_owned)
        .to_vec();
        if let Some(network) = &self.network {
            args.extend(["--network".to_owned(), network.clone()]);
        }
        args.push(self.image.clone());
        args.extend(
            [
                "lightpanda",
                "fetch",
                // Single use, gone with the render, so its place in arguments is fine.
                "--http-proxy",
                &format!("http://render:{token}@{}", self.reach),
                // Data pages load after `load`: wait until the network rests.
                "--wait-until",
                "networkidle",
                "--dump",
                "html",
                "--dump-max-bytes",
                &MAX_HTML.to_string(),
                "--terminate-ms",
                &PAGE_MS.to_string(),
                url,
            ]
            .map(str::to_owned),
        );
        let child = Command::new("docker")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output();
        match tokio::time::timeout(CONTAINER_TIMEOUT, child).await {
            Ok(Ok(output)) if output.status.success() => {
                Ok(String::from_utf8_lossy(&output.stdout).into_owned())
            }
            Ok(Ok(output)) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let last = stderr
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("");
                Err(format!("the browser could not render {url}: {last}"))
            }
            Ok(Err(e)) => Err(format!("cannot run docker: {e}")),
            Err(_) => {
                // Dropping the CLI leaves the container: kill it by name.
                let _ = Command::new("docker").args(["kill", &name]).output().await;
                Err(format!("{url} took too long to render"))
            }
        }
    }

    fn tokens(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.tokens.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Standard base64 with padding, for the one header that needs it.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A secret per render: whoever lacks it cannot use the proxy at all.
fn token() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

async fn accept(listener: TcpListener, tokens: Arc<Mutex<HashSet<String>>>) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            // Out of descriptors, most likely: wait for some to free up rather than spin.
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let tokens = tokens.clone();
        tokio::spawn(async move {
            let _ = tokio::time::timeout(CONNECTION_TIMEOUT, proxy(stream, tokens)).await;
        });
    }
}

/// One proxied connection: CONNECT for https, an absolute-form request for http.
async fn proxy(mut client: TcpStream, tokens: Arc<Mutex<HashSet<String>>>) -> std::io::Result<()> {
    let (head, rest) = read_head(&mut client).await?;
    let request = match Request::parse(&head) {
        Ok(request) => request,
        Err(status) => return refuse(&mut client, status).await,
    };
    let known = request.token.as_ref().is_some_and(|t| {
        tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(t)
    });
    if !known {
        return refuse(&mut client, "407 Proxy Authentication Required").await;
    }
    let Some(address) = public_address(&request.host, request.port).await else {
        return refuse(&mut client, "403 Forbidden").await;
    };
    let mut upstream = TcpStream::connect(address).await?;
    if request.connect {
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await?;
    } else {
        upstream.write_all(request.forward.as_bytes()).await?;
    }
    upstream.write_all(&rest).await?;
    copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}

/// The request head, and whatever bytes came after it.
async fn read_head(client: &mut TcpStream) -> std::io::Result<(String, Vec<u8>)> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = client.read(&mut chunk).await?;
        if read == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buffer.split_off(end + 4);
            return Ok((String::from_utf8_lossy(&buffer).into_owned(), rest));
        }
        if buffer.len() > MAX_HEAD {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
    }
}

async fn refuse(client: &mut TcpStream, status: &str) -> std::io::Result<()> {
    client
        .write_all(
            format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
}

/// The first public address of the host; none when it resolves only inside.
async fn public_address(host: &str, port: u16) -> Option<SocketAddr> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    lookup_host((host, port))
        .await
        .ok()?
        .find(|address| is_public(address.ip()))
}

/// What the proxy needs of a request head.
#[derive(Debug, PartialEq)]
struct Request {
    connect: bool,
    host: String,
    port: u16,
    token: Option<String>,
    /// For http: the head to send upstream, in origin form, without proxy headers.
    forward: String,
}

impl Request {
    fn parse(head: &str) -> std::result::Result<Self, &'static str> {
        const BAD: &str = "400 Bad Request";
        let mut lines = head.split("\r\n");
        let first = lines.next().ok_or(BAD)?;
        let mut parts = first.split_whitespace();
        let (method, target, version) = (
            parts.next().ok_or(BAD)?,
            parts.next().ok_or(BAD)?,
            parts.next().ok_or(BAD)?,
        );
        let headers: Vec<&str> = lines.filter(|l| !l.is_empty()).collect();
        let token = headers.iter().find_map(|h| {
            let (name, value) = h.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("proxy-authorization")
                .then(|| value.trim().to_owned())
        });

        if method.eq_ignore_ascii_case("CONNECT") {
            let (host, port) = split_host(target, 443).ok_or(BAD)?;
            return Ok(Self {
                connect: true,
                host,
                port,
                token,
                forward: String::new(),
            });
        }
        // Only plain http comes as an absolute URL; https always tunnels.
        let rest = target.strip_prefix("http://").ok_or(BAD)?;
        let (authority, path) = match rest.find('/') {
            Some(at) => (&rest[..at], &rest[at..]),
            None => (rest, "/"),
        };
        let (host, port) = split_host(authority, 80).ok_or(BAD)?;
        let mut forward = format!("{method} {path} {version}\r\n");
        for header in &headers {
            let name = header.split(':').next().unwrap_or("").trim();
            let dropped = ["proxy-authorization", "proxy-connection", "connection"];
            if !dropped.iter().any(|d| name.eq_ignore_ascii_case(d)) {
                forward.push_str(header);
                forward.push_str("\r\n");
            }
        }
        // One request per connection: the next may be for another host.
        forward.push_str("Connection: close\r\n\r\n");
        Ok(Self {
            connect: false,
            host,
            port,
            token,
            forward,
        })
    }
}

/// `host:port`, `[v6]:port` or a bare host with the default port.
fn split_host(authority: &str, default: u16) -> Option<(String, u16)> {
    if let Some(v6) = authority.strip_prefix('[') {
        let (host, rest) = v6.split_once(']')?;
        let port = match rest.strip_prefix(':') {
            Some(port) => port.parse().ok()?,
            None => default,
        };
        return Some((host.to_owned(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => Some((host.to_owned(), port.parse().ok()?)),
        None => Some((authority.to_owned(), default)),
    }
    .filter(|(host, _)| !host.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connect_names_its_host_and_carries_the_token() {
        let head = "CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\nProxy-Authorization: Basic abc\r\n\r\n";
        let request = Request::parse(head).unwrap();
        assert!(request.connect);
        assert_eq!(
            (
                request.host.as_str(),
                request.port,
                request.token.as_deref()
            ),
            ("example.com", 443, Some("Basic abc"))
        );
    }

    #[test]
    fn plain_http_goes_upstream_in_origin_form_without_proxy_headers() {
        let head = "GET http://example.com:8080/a?b=1 HTTP/1.1\r\nHost: example.com:8080\r\nProxy-Authorization: Basic abc\r\nProxy-Connection: keep-alive\r\nAccept: */*\r\n\r\n";
        let request = Request::parse(head).unwrap();
        assert_eq!((request.host.as_str(), request.port), ("example.com", 8080));
        assert_eq!(
            request.forward,
            "GET /a?b=1 HTTP/1.1\r\nHost: example.com:8080\r\nAccept: */*\r\nConnection: close\r\n\r\n"
        );
        assert!(!request.forward.contains("abc"));
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b"render:tok123"), "cmVuZGVyOnRvazEyMw==");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
    }

    #[test]
    fn odd_requests_are_refused() {
        for head in [
            "",
            "GET /relative HTTP/1.1\r\n\r\n",
            "CONNECT :443 HTTP/1.1\r\n\r\n",
            "GET https://x/ HTTP/1.1\r\n\r\n",
        ] {
            assert!(Request::parse(head).is_err(), "{head:?}");
        }
        assert_eq!(
            split_host("[::1]:8443", 443),
            Some(("::1".to_owned(), 8443))
        );
    }

    #[tokio::test]
    async fn the_proxy_admits_only_a_known_token_and_public_addresses() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let tokens = Arc::new(Mutex::new(HashSet::from(["Basic good".to_owned()])));
        tokio::spawn(accept(listener, tokens));
        let ask = |head: &'static str| async move {
            let mut stream = TcpStream::connect(address).await.unwrap();
            stream.write_all(head.as_bytes()).await.unwrap();
            let mut reply = vec![0u8; 64];
            let read = stream.read(&mut reply).await.unwrap();
            String::from_utf8_lossy(&reply[..read]).into_owned()
        };
        let unknown =
            ask("CONNECT example.com:443 HTTP/1.1\r\nProxy-Authorization: Basic bad\r\n\r\n").await;
        assert!(unknown.starts_with("HTTP/1.1 407"), "{unknown}");
        let inside =
            ask("CONNECT 127.0.0.1:7700 HTTP/1.1\r\nProxy-Authorization: Basic good\r\n\r\n").await;
        assert!(inside.starts_with("HTTP/1.1 403"), "{inside}");
        let named =
            ask("GET http://localhost:9000/ HTTP/1.1\r\nProxy-Authorization: Basic good\r\n\r\n")
                .await;
        assert!(named.starts_with("HTTP/1.1 403"), "{named}");
    }
}
