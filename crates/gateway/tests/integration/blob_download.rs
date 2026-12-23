// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deliberately end a real HTTP body between two writes. A body that merely
//! times out before the first byte cannot exercise the resume path.

use crate::TestResult;
use gateway::{
    ClientConfig, GatewayError, OMachineClient,
    protocol::{BlobPreview, HEADER_BLOB_PREVIEW, HEADER_BLOB_PREVIEWS, HEADER_BLOB_SOURCE},
};
use proto::BlobId;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;

async fn fixture() -> Result<(TcpListener, OMachineClient), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut config = ClientConfig::new(format!("http://{}", listener.local_addr()?), "fixture");
    config.request_timeout = Duration::from_millis(500);
    Ok((listener, OMachineClient::new(config)?))
}

async fn request(listener: &TcpListener) -> std::io::Result<(String, TcpStream)> {
    let (socket, _) = listener.accept().await?;
    let mut input = BufReader::new(socket);
    let mut header = String::new();
    while !header.ends_with("\r\n\r\n") {
        if input.read_line(&mut header).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok((header.to_lowercase(), input.into_inner()))
}

#[tokio::test]
async fn progress_outlives_request_timeout_and_resume_never_replays_a_byte() -> TestResult {
    let (listener, client) = fixture().await?;
    let data = b"abcdefg";
    let id = BlobId::from_content(data);
    let (started, received) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (_, mut connection) = request(&listener).await?;
        connection
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\na")
            .await?;
        received.await.map_err(std::io::Error::other)?;
        for byte in b"bcd" {
            sleep(Duration::from_millis(190)).await;
            connection.write_all(&[*byte]).await?;
        }
        connection.shutdown().await?;
        let (headers, mut retry) = request(&listener).await?;
        assert!(headers.contains("range: bytes=4-6\r\n"));
        retry.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-6/7\r\nContent-Length: 3\r\n\r\nefg").await
    });
    let mut output = Vec::new();
    let mut first = Some(started);
    let meta = client
        .blobs()
        .download_to(&id, 7, |chunk| {
            assert_eq!(output.len(), chunk.offset);
            assert_eq!(chunk.total_bytes, 7);
            output.extend_from_slice(chunk.bytes);
            if let Some(signal) = first.take() {
                let _ = signal.send(());
            }
            Ok(())
        })
        .await?;
    assert_eq!(output, data);
    assert_eq!(meta.size_bytes, 7);
    server.await??;
    Ok(())
}

#[tokio::test]
async fn resume_rejects_replayed_or_shifted_ranges_before_delivery() -> TestResult {
    for suffix in [
        "200 OK\r\nContent-Length: 6\r\n\r\nabcdef",
        "206 Partial Content\r\nContent-Range: bytes 2-4/6\r\nContent-Length: 3\r\n\r\ndef",
        "206 Partial Content\r\nContent-Range: bytes 3-5/7\r\nContent-Length: 3\r\n\r\ndef",
    ] {
        let (listener, client) = fixture().await?;
        let server = tokio::spawn(async move {
            let (_, mut connection) = request(&listener).await?;
            connection
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nabc")
                .await?;
            connection.shutdown().await?;
            let (_, mut retry) = request(&listener).await?;
            retry
                .write_all(format!("HTTP/1.1 {suffix}").as_bytes())
                .await
        });
        let mut output = Vec::new();
        let result = client
            .blobs()
            .download_to(&BlobId::from_content(b"abcdef"), 6, |chunk| {
                output.extend_from_slice(chunk.bytes);
                Ok(())
            })
            .await;
        assert!(matches!(result, Err(GatewayError::Codec(_))));
        assert_eq!(output, b"abc");
        server.await??;
    }
    Ok(())
}

#[tokio::test]
async fn size_and_digest_checks_surround_delivery() -> TestResult {
    let (listener, client) = fixture().await?;
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (_, mut connection) = request(&listener).await?;
            connection
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nxyz")
                .await?;
        }
        Ok::<_, std::io::Error>(())
    });
    let id = BlobId::from_content(b"abc");
    let denied = client
        .blobs()
        .download_to(&id, 2, |_| panic!("budget exceeded"))
        .await;
    assert!(matches!(
        denied,
        Err(GatewayError::PayloadTooLarge { max_bytes: 2 })
    ));
    assert!(matches!(
        client.blobs().download(&id).await,
        Err(GatewayError::Codec(_))
    ));
    server.await??;
    Ok(())
}

// A reverse proxy can reframe a response. Every part arrives well inside
// the idle deadline, but the response as a whole outlives it.
#[tokio::test]
async fn progress_extends_ranges_previews_and_chunked_originals() -> TestResult {
    let (listener, client) = fixture().await?;
    let id = BlobId::from_content(b"abcd");
    let headers = [
        "206 Partial Content\r\nContent-Range: bytes 1-3/4\r\nContent-Length: 3".to_owned(),
        format!(
            "200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: 3\r\n{HEADER_BLOB_PREVIEWS}: v1\r\n{HEADER_BLOB_PREVIEW}: viewer\r\n{HEADER_BLOB_SOURCE}: {id}\r\nETag: \"{}\"",
            BlobId::from_content(b"bcd")
        ),
        "200 OK\r\nTransfer-Encoding: chunked".to_owned(),
    ];
    let server = tokio::spawn(async move {
        for response in headers {
            let (_, mut socket) = request(&listener).await?;
            let chunked = response.ends_with("chunked");
            socket
                .write_all(format!("HTTP/1.1 {response}\r\nConnection: close\r\n\r\n").as_bytes())
                .await?;
            if chunked {
                socket.write_all(b"1\r\na\r\n").await?;
            }
            for byte in b"bcd" {
                sleep(Duration::from_millis(190)).await;
                if chunked {
                    socket
                        .write_all(&[b'1', b'\r', b'\n', *byte, b'\r', b'\n'])
                        .await?;
                } else {
                    socket.write_all(&[*byte]).await?;
                }
            }
            if chunked {
                socket.write_all(b"0\r\n\r\n").await?;
            }
        }
        Ok::<_, std::io::Error>(())
    });
    let api = client.blobs();
    let (bytes, length) = api.download_range(&id, 1, 3).await?;
    assert_eq!(length, 4);
    assert_eq!(bytes, b"bcd"[..]);
    let preview = api
        .download_preview(&id, BlobPreview::Viewer)
        .await?
        .ok_or("missing preview")?;
    assert_eq!(preview.bytes, b"bcd"[..]);
    assert_eq!(api.download_bounded(&id, 4).await?.bytes, b"abcd"[..]);
    server.await??;
    Ok(())
}

#[tokio::test]
async fn a_stalled_body_resumes_without_waiting_for_the_socket_to_close() -> TestResult {
    let (listener, client) = fixture().await?;
    let server = tokio::spawn(async move {
        let (_, mut stalled) = request(&listener).await?;
        stalled
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nab")
            .await?;
        // Leave the socket open until the client has requested the missing bytes.
        let (headers, mut retry) = request(&listener).await?;
        assert!(headers.contains("range: bytes=2-3\r\n"));
        drop(stalled);
        retry.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 2-3/4\r\nContent-Length: 2\r\n\r\ncd").await
    });
    let id = BlobId::from_content(b"abcd");
    assert_eq!(client.blobs().download(&id).await?.bytes, b"abcd"[..]);
    server.await??;
    Ok(())
}
