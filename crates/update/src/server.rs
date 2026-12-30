//! A web server for tests.
use crate::http::WinHttp;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Page {
    path: String,
    status: u16,
    /// Header lines; the length is added unless they mention it. "no length" leaves it out.
    /// "ranges": parts can be asked for. "cut after 4": the connection breaks after that many bytes.
    head: String,
    body: Vec<u8>,
}

/// A web server on this PC for one test. Every answer closes its connection.
pub struct Server {
    pub port: u16,
    pages: Arc<Mutex<Vec<Page>>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    pub fn start(pages: Vec<(&str, u16, String, Vec<u8>)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Self {
            port: listener.local_addr().unwrap().port(),
            pages: Arc::default(),
            requests: Arc::default(),
        };
        for (path, status, head, body) in pages {
            server.add(path, status, head, body);
        }
        let (pages, requests) = (server.pages.clone(), server.requests.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    if reader.read_line(&mut request).unwrap_or(0) == 0 {
                        break;
                    }
                }
                let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
                let range = request
                    .lines()
                    .find_map(|l| l.strip_prefix("Range: bytes="));
                let from = range.and_then(|r| r.strip_suffix('-')?.parse::<usize>().ok());
                requests.lock().unwrap().push(request);
                let pages = pages.lock().unwrap();
                let answer = match pages.iter().rev().find(|p| p.path == path) {
                    None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
                    Some(page) if page.head.contains("ranges") || page.head.contains("cut") => {
                        let from = from.filter(|_| page.head.contains("ranges"));
                        let rest = &page.body[from.unwrap_or(0)..];
                        let cut = page.head.split("cut after ").nth(1);
                        let cut = cut.map_or(rest.len(), |n| n.parse().unwrap());
                        let all = page.body.len();
                        let begin = match from {
                            Some(n) => {
                                format!("206 X\r\nContent-Range: bytes {n}-{}/{all}", all - 1)
                            }
                            None => "200 X".into(),
                        };
                        let head =
                            format!("HTTP/1.1 {begin}\r\nContent-Length: {}\r\n\r\n", rest.len());
                        [head.as_bytes(), &rest[..cut.min(rest.len())]].concat()
                    }
                    Some(page) => {
                        let length = if page.head.contains("Content-Length") {
                            page.head.clone()
                        } else if page.head == "no length" {
                            "Connection: close\r\n".into()
                        } else {
                            format!("{}Content-Length: {}\r\n", page.head, page.body.len())
                        };
                        let head = format!("HTTP/1.1 {} X\r\n{length}\r\n", page.status);
                        [head.as_bytes(), &page.body].concat()
                    }
                };
                // The client may have hung up already.
                let _ = stream.write_all(&answer);
                drop(pages);
                // Closing at once can cut off what is still on its way: end our side, then wait until the client has closed.
                let _ = stream.shutdown(Shutdown::Write);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
                let _ = std::io::copy(&mut reader, &mut std::io::sink());
            }
        });
        server
    }
    pub fn add(&self, path: &str, status: u16, head: String, body: Vec<u8>) {
        self.pages.lock().unwrap().push(Page {
            path: path.into(),
            status,
            head,
            body,
        });
    }
    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
    pub fn client(&self) -> WinHttp {
        WinHttp {
            local: Some(self.port),
        }
    }
    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}
