//! Reading from the web through Windows itself (WinHTTP): its TLS, its certificates, its proxy settings. No cookies, no sign-in,
//! nothing that identifies the user or the version of the program.
use fx_core::cancel::CancelToken;
use std::ffi::c_void;
use std::fmt;
use std::io;
use std::time::{Duration, Instant};
use windows::Win32::Networking::WinHttp::*;
use windows::core::{HSTRING, PCWSTR, w};

/// Redirects of GitHub's downloads lead to one of these.
const ASSET_HOSTS: [&str; 2] = [
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
const START_HOSTS: [&str; 2] = ["github.com", "velinpoznakov.github.io"];
const MAX_REDIRECTS: usize = 3;
/// For one step such as connecting or waiting for the next bytes.
const PATIENCE_MS: i32 = 30_000;
/// A server that sends just enough to stay alive must not keep us busy for ever.
const LIMIT_SMALL: Duration = Duration::from_secs(60);
const LIMIT_LARGE: Duration = Duration::from_secs(30 * 60);

#[derive(Debug)]
pub enum Error {
    /// No connection, or it broke; with the code of Windows.
    Connection(i32),
    Status(u32),
    /// The address, or one the server wanted to send us to, is not one we use.
    Address,
    TooLarge,
    TooSlow,
    Cancelled,
    /// Whoever wanted the data could not take it.
    Sink(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connection(code) => write!(f, "no connection to GitHub ({code:#x})"),
            Self::Status(code) => write!(f, "GitHub answered with code {code}"),
            Self::Address => f.write_str("GitHub pointed to an unexpected address"),
            Self::TooLarge => f.write_str("the file is larger than announced"),
            Self::TooSlow => f.write_str("the connection is too slow"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Sink(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<windows::core::Error> for Error {
    fn from(e: windows::core::Error) -> Self {
        Self::Connection(e.code().0)
    }
}

pub type Sink<'a> = &'a mut dyn FnMut(&[u8]) -> io::Result<()>;

pub trait Fetch: Send + Sync {
    /// Pass the content to `sink`, but never more than `max` bytes. Returns the length.
    fn get(&self, url: &str, max: u64, sink: Sink, cancel: &CancelToken) -> Result<u64, Error> {
        self.get_rest(url, 0, max, sink, cancel)
    }

    /// The same for what follows the first `have` bytes, which count for `max` and the length.
    fn get_rest(
        &self,
        url: &str,
        have: u64,
        max: u64,
        sink: Sink,
        cancel: &CancelToken,
    ) -> Result<u64, Error>;
}

#[derive(Default)]
pub struct WinHttp {
    /// Port of a server on this PC that may be asked without encryption. Does not exist in released programs.
    #[cfg(any(test, feature = "rehearsal"))]
    pub local: Option<u16>,
}

/// Parts of an address that has passed all checks.
#[derive(Debug, PartialEq, Eq)]
struct Target<'a> {
    host: &'static str,
    port: u16,
    path: &'a str,
    secure: bool,
}

impl WinHttp {
    /// The host is taken from our own list and never from the address, so that nothing can be read in two ways.
    fn target<'a>(&self, url: &'a str, hosts: &[&'static str]) -> Result<Target<'a>, Error> {
        if url.len() > 8192 || !url.bytes().all(|b| (0x21..0x7f).contains(&b) && b != b'\\') {
            return Err(Error::Address);
        }
        #[cfg(any(test, feature = "rehearsal"))]
        if let Some(port) = self.local
            && let Some(rest) = url.strip_prefix(&format!("http://127.0.0.1:{port}"))
            && rest.starts_with('/')
        {
            return Ok(Target {
                host: "127.0.0.1",
                port,
                path: rest,
                secure: false,
            });
        }
        let rest = url.strip_prefix("https://").ok_or(Error::Address)?;
        let (name, path) = rest.split_at(rest.find('/').ok_or(Error::Address)?);
        let host = hosts
            .iter()
            .find(|h| h.eq_ignore_ascii_case(name))
            .ok_or(Error::Address)?;
        Ok(Target {
            host,
            port: 443,
            path: path.split('#').next().unwrap_or(path),
            secure: true,
        })
    }
}

/// WinHTTP's handle, closed when dropped.
struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> Result<Self, Error> {
        if raw.is_null() {
            Err(windows::core::Error::from_thread().into())
        } else {
            Ok(Self(raw))
        }
    }

    fn set(&self, option: u32, value: u32) -> Result<(), Error> {
        // SAFETY: the handle is alive and all options used here take a DWORD.
        Ok(unsafe { WinHttpSetOption(Some(self.0), option, Some(&value.to_ne_bytes())) }?)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: closed exactly once. Children are dropped before their parents.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Fields are dropped in this order.
struct Answer {
    request: Handle,
    _connection: Handle,
}

impl Answer {
    fn of(session: &Handle, target: &Target, have: u64) -> Result<Self, Error> {
        // SAFETY: all strings live until the calls have returned; the parents outlive the children.
        unsafe {
            let connection = Handle::new(WinHttpConnect(
                session.0,
                &HSTRING::from(target.host),
                target.port,
                0,
            ))?;
            let flags = if target.secure {
                WINHTTP_FLAG_SECURE
            } else {
                Default::default()
            };
            let request = Handle::new(WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                &HSTRING::from(target.path),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            ))?;
            // Redirects are followed by `get`, which checks where they lead.
            request.set(
                WINHTTP_OPTION_DISABLE_FEATURE,
                WINHTTP_DISABLE_COOKIES
                    | WINHTTP_DISABLE_REDIRECTS
                    | WINHTTP_DISABLE_AUTHENTICATION
                    | WINHTTP_DISABLE_KEEP_ALIVE,
            )?;
            let range: Vec<u16> = format!("Range: bytes={have}-").encode_utf16().collect();
            let headers = (have > 0).then_some(&range[..]);
            WinHttpSendRequest(request.0, headers, None, 0, 0, 0)?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;
            Ok(Self {
                request,
                _connection: connection,
            })
        }
    }

    fn status(&self) -> Result<u32, Error> {
        let mut value = 0u32;
        let mut size = size_of::<u32>() as u32;
        // SAFETY: with FLAG_NUMBER a DWORD is written; its size is passed.
        unsafe {
            WinHttpQueryHeaders(
                self.request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&raw mut value).cast()),
                &mut size,
                std::ptr::null_mut(),
            )?;
        }
        Ok(value)
    }

    fn header(&self, which: u32) -> Option<String> {
        let mut buffer = [0u16; 4096];
        let mut size = size_of_val(&buffer) as u32;
        // SAFETY: the buffer is passed with its size in bytes; on success `size` is the length without the NUL.
        unsafe {
            WinHttpQueryHeaders(
                self.request.0,
                which,
                PCWSTR::null(),
                Some(buffer.as_mut_ptr().cast()),
                &mut size,
                std::ptr::null_mut(),
            )
        }
        .ok()?;
        String::from_utf16(buffer.get(..size as usize / 2)?).ok()
    }

    fn read(&self, buffer: &mut [u8]) -> Result<usize, Error> {
        let mut got = 0u32;
        // SAFETY: the buffer is passed with its length.
        unsafe {
            WinHttpReadData(
                self.request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut got,
            )?;
        }
        Ok((got as usize).min(buffer.len()))
    }
}

impl Fetch for WinHttp {
    fn get_rest(
        &self,
        url: &str,
        have: u64,
        max: u64,
        sink: Sink,
        cancel: &CancelToken,
    ) -> Result<u64, Error> {
        let start = Instant::now();
        let limit = if max <= crate::manifest::MAX_ENVELOPE {
            LIMIT_SMALL
        } else {
            LIMIT_LARGE
        };
        let go_on = || match (cancel.is_cancelled(), start.elapsed() > limit) {
            (true, _) => Err(Error::Cancelled),
            (_, true) => Err(Error::TooSlow),
            _ => Ok(()),
        };
        // SAFETY: static strings; null means no proxy of our own.
        let session = Handle::new(unsafe {
            WinHttpOpen(
                w!("FasterFileExplorer"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        })?;
        session.set(
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
        )?;
        // SAFETY: the session is alive.
        unsafe {
            WinHttpSetTimeouts(
                session.0,
                PATIENCE_MS,
                PATIENCE_MS,
                PATIENCE_MS,
                PATIENCE_MS,
            )?;
        }
        let mut address = url.to_owned();
        let mut hosts = &START_HOSTS[..];
        for _ in 0..=MAX_REDIRECTS {
            go_on()?;
            let target = self.target(&address, hosts)?;
            // Only downloads are kept elsewhere; the update information is not.
            let may_redirect = target.host != "velinpoznakov.github.io";
            let answer = Answer::of(&session, &target, have)?;
            // Where the answer begins. A server may always send everything.
            let mut total = match answer.status()? {
                200 => 0,
                206 if have > 0 => {
                    let range = answer.header(WINHTTP_QUERY_CONTENT_RANGE);
                    let begin = format!("bytes {have}-");
                    if !range.is_some_and(|r| r.starts_with(&begin)) {
                        return Err(Error::Status(206));
                    }
                    have
                }
                301 | 302 | 303 | 307 | 308 if may_redirect => {
                    let next = answer.header(WINHTTP_QUERY_LOCATION);
                    address = next.ok_or(Error::Address)?;
                    hosts = &ASSET_HOSTS;
                    continue;
                }
                code => return Err(Error::Status(code)),
            };
            let announced = answer
                .header(WINHTTP_QUERY_CONTENT_LENGTH)
                .and_then(|n| n.trim().parse::<u64>().ok())
                .map(|n| n.saturating_add(total));
            if announced.is_some_and(|n| n > max) {
                return Err(Error::TooLarge);
            }
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                go_on()?;
                let n = answer.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                total += n as u64;
                if total > max {
                    return Err(Error::TooLarge);
                }
                let new = total.saturating_sub(have).min(n as u64) as usize;
                if new > 0 {
                    sink(&buffer[n - new..n]).map_err(Error::Sink)?;
                }
            }
            // WinHTTP reports a connection that ends early as a success.
            if announced.is_some_and(|n| n != total) {
                return Err(Error::Connection(0));
            }
            return Ok(total);
        }
        Err(Error::Address)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Server;

    fn get(server: &Server, path: &str, max: u64) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        let mut sink = |bytes: &[u8]| {
            out.extend_from_slice(bytes);
            Ok(())
        };
        let n = server
            .client()
            .get(&server.url(path), max, &mut sink, &CancelToken::new())?;
        assert_eq!(n, out.len() as u64);
        Ok(out)
    }

    #[test]
    fn downloads_and_says_nothing_about_the_user() {
        let body: Vec<u8> = (0..300_000u32).map(|i| i as u8).collect();
        let server = Server::start(vec![(
            "/a",
            200,
            "Set-Cookie: id=1\r\n".into(),
            body.clone(),
        )]);
        assert_eq!(get(&server, "/a", 300_000).unwrap(), body);
        assert_eq!(get(&server, "/a", 300_000).unwrap(), body);
        for request in server.requests() {
            let mut lines: Vec<&str> = request.trim_end().split("\r\n").collect();
            assert_eq!(lines.remove(0), "GET /a HTTP/1.1");
            lines.sort_unstable();
            let host = format!("Host: 127.0.0.1:{}", server.port);
            assert_eq!(
                lines,
                ["Connection: Close", &host, "User-Agent: FasterFileExplorer"]
            );
        }
    }

    #[test]
    fn never_more_than_allowed() {
        let server = Server::start(vec![
            ("/a", 200, String::new(), vec![1; 100_000]),
            // Without a length the size shows only while reading.
            ("/b", 200, "no length".into(), vec![1; 100_000]),
        ]);
        assert!(matches!(get(&server, "/a", 99_999), Err(Error::TooLarge)));
        assert!(matches!(get(&server, "/b", 99_999), Err(Error::TooLarge)));
        assert_eq!(get(&server, "/b", 100_000).unwrap().len(), 100_000);
    }

    #[test]
    fn the_rest_of_a_file() {
        let head = "Content-Range: bytes 3-9/10\r\n";
        let server = Server::start(vec![
            ("/a", 200, "ranges".into(), (0..10).collect()),
            ("/all", 200, String::new(), (0..10).collect()),
            ("/wrong", 206, head.into(), (3..10).collect()),
            ("/none", 206, String::new(), (4..10).collect()),
        ]);
        let rest = |path, have, max| {
            let mut out = Vec::new();
            let mut sink = |bytes: &[u8]| {
                out.extend_from_slice(bytes);
                Ok(())
            };
            let url = server.url(path);
            let n = server
                .client()
                .get_rest(&url, have, max, &mut sink, &CancelToken::new());
            n.map(|n| (n, out))
        };
        for path in ["/a", "/all"] {
            assert_eq!(rest(path, 4, 10).unwrap(), (10, (4..10).collect()));
            assert!(matches!(rest(path, 4, 9), Err(Error::TooLarge)));
        }
        // A part that was not asked for.
        for (path, have) in [("/wrong", 4), ("/none", 4), ("/wrong", 0)] {
            assert!(matches!(rest(path, have, 10), Err(Error::Status(206))));
        }
        assert_eq!(rest("/wrong", 3, 10).unwrap(), (10, (3..10).collect()));
    }

    #[test]
    fn errors() {
        let server = Server::start(vec![(
            "/short",
            200,
            "Content-Length: 50\r\n".into(),
            vec![1; 10],
        )]);
        assert!(matches!(get(&server, "/none", 10), Err(Error::Status(404))));
        assert!(matches!(
            get(&server, "/short", 100),
            Err(Error::Connection(_))
        ));
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert!(matches!(
            server
                .client()
                .get(&server.url("/short"), 100, &mut |_| Ok(()), &cancelled),
            Err(Error::Cancelled)
        ));
        let full = server.client().get(
            &server.url("/short"),
            100,
            &mut |_| Err(io::ErrorKind::StorageFull.into()),
            &CancelToken::new(),
        );
        assert!(matches!(full, Err(Error::Sink(_))));
        // Nobody listens there.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let client = WinHttp { local: Some(port) };
        let url = format!("http://127.0.0.1:{port}/");
        assert!(matches!(
            client.get(&url, 1, &mut |_| Ok(()), &CancelToken::new()),
            Err(Error::Connection(_))
        ));
    }

    #[test]
    fn follows_only_expected_redirects() {
        let server = Server::start(vec![("/end", 200, String::new(), b"done".to_vec())]);
        let to = |location: String| {
            let first = Server::start(vec![(
                "/start",
                302,
                format!("Location: {location}\r\n"),
                Vec::new(),
            )]);
            // The client may talk to `server` only when the port is the same, which stands for the list of hosts here.
            get(&first, "/start", 10)
        };
        for elsewhere in [
            server.url("/end"),
            "https://evil.example/end".into(),
            "http://objects.githubusercontent.com/end".into(),
            "https://objects.githubusercontent.com.evil.example/end".into(),
            "https://objects.githubusercontent.com@evil.example/end".into(),
            "//evil.example/end".into(),
            "/end".into(),
            "file:///C:/Windows/win.ini".into(),
        ] {
            assert!(
                matches!(to(elsewhere.clone()), Err(Error::Address)),
                "{elsewhere}"
            );
        }
        let round = Server::start(vec![]);
        round.add(
            "/start",
            302,
            format!("Location: {}\r\n", round.url("/end")),
            vec![],
        );
        round.add("/end", 200, String::new(), b"done".to_vec());
        assert_eq!(get(&round, "/start", 10).unwrap(), b"done");
        round.add(
            "/loop",
            302,
            format!("Location: {}\r\n", round.url("/loop")),
            vec![],
        );
        assert!(matches!(get(&round, "/loop", 10), Err(Error::Address)));
    }

    /// Real encryption, certificates and redirects, but no download: the length alone ends it.
    #[test]
    #[ignore = "needs the internet"]
    fn github() {
        let get =
            |url: &str| WinHttp::default().get(url, 1000, &mut |_| Ok(()), &CancelToken::new());
        let program = "https://github.com/VelinPoznakov/FasterFileExplorer/releases/download/v0.1.0-beta/FasterFileExplorer.exe";
        let got = get(program);
        assert!(matches!(got, Err(Error::TooLarge)), "{got:?}");
        let site = get("https://velinpoznakov.github.io/FasterFileExplorer/none.json");
        assert!(matches!(site, Err(Error::Status(404))), "{site:?}");
    }

    #[test]
    fn addresses() {
        let client = WinHttp::default();
        let ok = client
            .target("https://GitHub.com/a/b?c=d#e", &START_HOSTS)
            .unwrap();
        assert_eq!(
            (ok.host, ok.port, ok.path, ok.secure),
            ("github.com", 443, "/a/b?c=d", true)
        );
        for bad in [
            "http://github.com/a",
            "https://github.com",
            "https://github.com:443/a",
            "https://github.com:8443/a",
            "https://user@github.com/a",
            "https://github.com\\@evil.example/a",
            "https://evil.example/https://github.com/a",
            "https://github.com/a b",
            "https://github.com/a\r\nX: y",
            "https://objects.githubusercontent.com/a",
            "http://127.0.0.1:80/a",
            "",
        ] {
            assert!(client.target(bad, &START_HOSTS).is_err(), "{bad}");
        }
    }
}
