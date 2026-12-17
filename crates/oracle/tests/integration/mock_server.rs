// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lightweight in-process HTTP/1.1 + chunked SSE mock server with request capture, mid-stream
//! `Notify` gates for deterministic `CancelToken` preemption, and forced drop simulation.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use proto::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

#[derive(Debug, Clone)]
pub(crate) struct RecordedRequest {
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl RecordedRequest {
    pub(crate) fn json_body(&self) -> Result<Value, serde_json::Error> {
        serde_json::from_str(&self.body)
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

#[derive(Clone)]
pub(crate) enum StreamPiece {
    Bytes(Vec<u8>),
    Wait {
        started: Option<Arc<Notify>>,
        release: Arc<Notify>,
    },
    DropConnection,
}

#[derive(Clone)]
pub(crate) struct MockResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub pieces: Vec<StreamPiece>,
    pub chunked: bool,
    pub after_write: Option<Arc<Notify>>,
}

impl MockResponse {
    pub(crate) fn sse(events: &[&str]) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            pieces: events
                .iter()
                .map(|chunk| StreamPiece::Bytes(chunk.as_bytes().to_vec()))
                .collect(),
            chunked: true,
            after_write: None,
        }
    }

    pub(crate) fn sse_pieces(pieces: Vec<StreamPiece>) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            pieces,
            chunked: true,
            after_write: None,
        }
    }

    pub(crate) fn json(status: u16, body: &str, headers: Vec<(String, String)>) -> Self {
        let mut all_headers = vec![("content-type".to_owned(), "application/json".to_owned())];
        all_headers.extend(headers);
        Self {
            status,
            headers: all_headers,
            pieces: vec![StreamPiece::Bytes(body.as_bytes().to_vec())],
            chunked: false,
            after_write: None,
        }
    }

    pub(crate) fn empty(status: u16, headers: Vec<(String, String)>) -> Self {
        Self {
            status,
            headers,
            pieces: Vec::new(),
            chunked: false,
            after_write: None,
        }
    }

    pub(crate) fn with_after_write(mut self, notify: Arc<Notify>) -> Self {
        self.after_write = Some(notify);
        self
    }
}

pub(crate) struct MockServer {
    base_url: String,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl MockServer {
    pub(crate) async fn start(responses: Vec<MockResponse>) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let base_url = format!("http://{addr}");
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let queue = Arc::new(Mutex::new(VecDeque::from(responses)));

        let rec_clone = Arc::clone(&recorded);
        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let rec = Arc::clone(&rec_clone);
                let q = Arc::clone(&queue);
                tokio::spawn(async move {
                    let _ = serve_connection(stream, rec, q).await;
                });
            }
        });

        Ok(Self {
            base_url,
            recorded,
            handle,
        })
    }

    pub(crate) fn url(&self) -> &str {
        &self.base_url
    }

    pub(crate) fn recorded(&self) -> Vec<RecordedRequest> {
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn serve_connection(
    mut stream: TcpStream,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    responses: Arc<Mutex<VecDeque<MockResponse>>>,
) -> std::io::Result<()> {
    let req = read_http_request(&mut stream).await?;
    recorded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(req);

    let resp = responses
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pop_front()
        .unwrap_or_else(|| MockResponse::json(500, r#"{"error":"no scripted response"}"#, vec![]));

    write_http_response(&mut stream, resp).await
}

async fn read_http_request(stream: &mut TcpStream) -> std::io::Result<RecordedRequest> {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "eof before headers",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };

    let head = String::from_utf8_lossy(&buf[..header_end - 4]);
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut first_parts = first.split_whitespace();
    let _method = first_parts.next();
    let path = first_parts.next().unwrap_or("").to_owned();

    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_len);

    Ok(RecordedRequest {
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

async fn write_http_response(stream: &mut TcpStream, resp: MockResponse) -> std::io::Result<()> {
    let reason = match resp.status {
        200 => "OK",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    };

    let mut head = format!("HTTP/1.1 {} {reason}\r\nconnection: close\r\n", resp.status);
    for (k, v) in &resp.headers {
        let _ = write!(head, "{k}: {v}\r\n");
    }

    if resp.chunked {
        head.push_str("transfer-encoding: chunked\r\n\r\n");
        stream.write_all(head.as_bytes()).await?;
        stream.flush().await?;

        for piece in resp.pieces {
            match piece {
                StreamPiece::Bytes(bytes) => {
                    if !bytes.is_empty() {
                        let frame = format!("{:x}\r\n", bytes.len());
                        stream.write_all(frame.as_bytes()).await?;
                        stream.write_all(&bytes).await?;
                        stream.write_all(b"\r\n").await?;
                        stream.flush().await?;
                    }
                }
                StreamPiece::Wait { started, release } => {
                    if let Some(notify) = started {
                        notify.notify_one();
                    }
                    release.notified().await;
                }
                StreamPiece::DropConnection => return Ok(()),
            }
        }
        stream.write_all(b"0\r\n\r\n").await?;
        stream.flush().await?;
        if let Some(after_write) = resp.after_write {
            after_write.notify_one();
        }
        Ok(())
    } else {
        let mut body = Vec::new();
        for piece in resp.pieces {
            if let StreamPiece::Bytes(bytes) = piece {
                body.extend_from_slice(&bytes);
            }
        }
        let _ = write!(head, "content-length: {}\r\n\r\n", body.len());
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(&body).await?;
        stream.flush().await?;
        if let Some(after_write) = resp.after_write {
            after_write.notify_one();
        }
        Ok(())
    }
}

pub(crate) fn sample_png_bytes(width: u32, height: u32) -> Vec<u8> {
    use image::codecs::png::PngEncoder;
    use image::{ImageEncoder as _, Rgba, RgbaImage};

    let img = RgbaImage::from_fn(width, height, |x, y| {
        Rgba([
            u8::try_from((x * 17) % 256).unwrap_or(0),
            u8::try_from((y * 29) % 256).unwrap_or(0),
            120,
            255,
        ])
    });
    let mut out = Vec::new();
    let _ = PngEncoder::new(&mut out).write_image(
        img.as_raw(),
        width,
        height,
        image::ExtendedColorType::Rgba8,
    );
    out
}

pub(crate) fn sample_pdf_bytes(page_count: usize) -> Vec<u8> {
    use lopdf::{Dictionary, Document, Object, Stream};

    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut kids = Vec::with_capacity(page_count);
    for _ in 0..page_count {
        let content_id = doc.add_object(Stream::new(Dictionary::new(), b"BT ET".to_vec()));
        let mut page = Dictionary::new();
        page.set("Type", "Page");
        page.set("Parent", pages_id);
        page.set("Contents", content_id);
        kids.push(Object::Reference(doc.add_object(page)));
    }
    let mut pages = Dictionary::new();
    pages.set("Type", "Pages");
    pages.set("Kids", kids);
    pages.set("Count", i64::try_from(page_count).unwrap_or(0));
    doc.objects.insert(pages_id, Object::Dictionary(pages));

    let mut catalog = Dictionary::new();
    catalog.set("Type", "Catalog");
    catalog.set("Pages", pages_id);
    let catalog_id = doc.add_object(catalog);
    doc.trailer.set("Root", catalog_id);

    let mut out = Vec::new();
    let _ = doc.save_to(&mut out);
    out
}
