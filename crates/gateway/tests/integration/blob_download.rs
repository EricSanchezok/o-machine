// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deliberately end a real HTTP body between two writes. A body that merely
//! times out before the first byte cannot exercise the resume path.

use crate::TestResult;
use gateway::{
    ClientConfig, GatewayError, OMachineClient,
    protocol::{
        BlobPreview, HEADER_BLOB_PREVIEW_SIZE, HEADER_BLOB_PREVIEW_VERSION, HEADER_BLOB_SOURCE,
    },
};
use proto::BlobId;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;

async fn fixture() -> Result<(TcpListener, OMachineClient), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut config = ClientConfig::new(format!("http://{}", listener.local_addr()?), "fixture");
    config.request_timeout = Duration::from_millis(1200);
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
    let data = b"abcdefgh";
    let id = BlobId::from_content(data);
    let (started, received) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (_, mut connection) = request(&listener).await?;
        connection
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\na")
            .await?;
        received.await.map_err(std::io::Error::other)?;
        for byte in b"bcde" {
            sleep(Duration::from_millis(350)).await;
            connection.write_all(&[*byte]).await?;
        }
        connection.shutdown().await?;
        let (headers, mut retry) = request(&listener).await?;
        assert!(headers.contains("range: bytes=5-7\r\n"));
        retry.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 5-7/8\r\nContent-Length: 3\r\n\r\nfgh").await
    });
    let mut output = Vec::new();
    let mut first = Some(started);
    let meta = client
        .blobs()
        .download_to(&id, 8, |chunk| {
            assert_eq!(output.len(), chunk.offset);
            assert_eq!(chunk.total_bytes, 8);
            output.extend_from_slice(chunk.bytes);
            if let Some(signal) = first.take() {
                let _ = signal.send(());
            }
            Ok(())
        })
        .await?;
    assert_eq!(output, data);
    assert_eq!(meta.size_bytes, 8);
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
    let id = BlobId::from_content(b"abcde");
    let headers = [
        "206 Partial Content\r\nContent-Range: bytes 1-4/5\r\nContent-Length: 4".to_owned(),
        format!(
            "200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: 4\r\n{HEADER_BLOB_PREVIEW_VERSION}: v1\r\n{HEADER_BLOB_PREVIEW_SIZE}: viewer\r\n{HEADER_BLOB_SOURCE}: {id}\r\nETag: \"{}\"",
            BlobId::from_content(b"bcde")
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
            for byte in b"bcde" {
                sleep(Duration::from_millis(350)).await;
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
    let (bytes, length) = api.download_range(&id, 1, 4).await?;
    assert_eq!(length, 5);
    assert_eq!(bytes, b"bcde"[..]);
    let preview = api
        .download_preview(&id, BlobPreview::Viewer)
        .await?
        .ok_or("missing preview")?;
    assert_eq!(preview.bytes, b"bcde"[..]);
    assert_eq!(api.download_bounded(&id, 5).await?.bytes, b"abcde"[..]);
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

#[tokio::test]
async fn losing_the_body_before_the_first_byte_restarts_the_read() -> TestResult {
    let (listener, client) = fixture().await?;
    let server = tokio::spawn(async move {
        for content in ["", "abc"] {
            let (request, mut connection) = request(&listener).await?;
            assert!(!request.contains("range:"));
            connection
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n{content}"
                    )
                    .as_bytes(),
                )
                .await?;
            connection.shutdown().await?;
        }
        Ok::<_, std::io::Error>(())
    });
    let id = BlobId::from_content(b"abc");
    assert_eq!(client.blobs().download(&id).await?.bytes, b"abc"[..]);
    server.await??;
    Ok(())
}

#[tokio::test]
async fn non_digest_identifiers_are_rejected_before_any_network_read() -> TestResult {
    let client = OMachineClient::new(ClientConfig::new("http://127.0.0.1:1", "fixture"))?;
    let id = BlobId::new("file-reference")?;
    let api = client.blobs();
    assert!(matches!(
        api.head(&id).await,
        Err(GatewayError::InvalidArgument(_))
    ));
    assert!(matches!(
        api.download(&id).await,
        Err(GatewayError::InvalidArgument(_))
    ));
    assert!(matches!(
        api.download_range(&id, 0, 0).await,
        Err(GatewayError::InvalidArgument(_))
    ));
    assert!(matches!(
        api.download_preview(&id, BlobPreview::Viewer).await,
        Err(GatewayError::InvalidArgument(_))
    ));
    Ok(())
}

#[tokio::test]
async fn a_broken_body_prefers_a_different_healthy_endpoint() -> TestResult {
    let primary = TcpListener::bind("127.0.0.1:0").await?;
    let backup = TcpListener::bind("127.0.0.1:0").await?;
    let client = OMachineClient::new(ClientConfig::with_endpoints(
        vec![
            format!("http://{}", primary.local_addr()?),
            format!("http://{}", backup.local_addr()?),
        ],
        "fixture",
    ))?;
    let server = tokio::spawn(async move {
        let (_, mut connection) = request(&primary).await?;
        connection
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n")
            .await?;
        connection.shutdown().await?;
        let (probe, mut health) = request(&backup).await?;
        assert!(probe.starts_with("get /healthz "));
        health.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"status\":\"ok\"}").await?;
        let (retry, mut content) = request(&backup).await?;
        assert!(retry.starts_with("get /v1/blobs/"));
        content
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc")
            .await
    });
    let id = BlobId::from_content(b"abc");
    let result =
        tokio::time::timeout(Duration::from_secs(10), client.blobs().download(&id)).await??;
    assert_eq!(result.bytes, b"abc"[..]);
    server.await??;
    Ok(())
}

#[tokio::test]
async fn a_reframed_body_is_validated_before_delivery_and_restarts_without_a_prefix() -> TestResult
{
    let (listener, client) = fixture().await?;
    let server = tokio::spawn(async move {
        for chunks in [
            "2\r\nxy\r\n",
            "3\r\nabc\r\n0\r\n\r\n",
            "3\r\nbad\r\n0\r\n\r\n",
        ] {
            let (header, mut connection) = request(&listener).await?;
            assert!(!header.contains("range:"));
            connection.write_all(format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{chunks}").as_bytes()).await?;
            connection.shutdown().await?;
        }
        Ok::<_, std::io::Error>(())
    });
    let id = BlobId::from_content(b"abc");
    let mut delivered = Vec::new();
    let info = client
        .blobs()
        .download_to(&id, 3, |chunk| {
            assert_eq!(chunk.total_bytes, 3);
            delivered.extend_from_slice(chunk.bytes);
            Ok(())
        })
        .await?;
    assert_eq!(info.size_bytes, 3);
    assert_eq!(delivered, b"abc");
    let rejected = client
        .blobs()
        .download_to(&id, 3, |_| panic!("unverified body"))
        .await;
    assert!(matches!(rejected, Err(GatewayError::Codec(_))));
    server.await??;
    Ok(())
}

#[tokio::test]
async fn async_writer_applies_backpressure_and_preserves_suffix_recovery() -> TestResult {
    use tokio::io::AsyncReadExt as _;
    let (listener, client) = fixture().await?;
    let id = BlobId::from_content(b"abcdef");
    let server = tokio::spawn(async move {
        let (_, mut first) = request(&listener).await?;
        first
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabc")
            .await?;
        first.shutdown().await?;
        let (headers, mut retry) = request(&listener).await?;
        assert!(headers.contains("range: bytes=3-5\r\n"));
        retry.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nContent-Length: 3\r\n\r\ndef").await
    });
    let (mut writer, mut reader) = tokio::io::duplex(1);
    let mut output = [0; 6];
    let blobs = client.blobs();
    let (meta, _) = tokio::try_join!(
        async { blobs.download_to_writer(&id, 6, &mut writer).await },
        async {
            reader
                .read_exact(&mut output)
                .await
                .map_err(GatewayError::Io)
        },
    )?;
    assert_eq!(meta.size_bytes, 6);
    assert_eq!(&output, b"abcdef");
    server.await??;
    Ok(())
}

#[tokio::test]
async fn a_closed_writer_aborts_without_reissuing_the_request() -> TestResult {
    let (listener, client) = fixture().await?;
    let server = tokio::spawn(async move {
        let (_, mut response) = request(&listener).await?;
        response
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc")
            .await
    });
    let (mut writer, reader) = tokio::io::duplex(1);
    drop(reader);
    assert!(matches!(
        client
            .blobs()
            .download_to_writer(&BlobId::from_content(b"abc"), 3, &mut writer)
            .await,
        Err(GatewayError::Io(_))
    ));
    server.await??;
    Ok(())
}
