//! A cancelled `next()` must not lose the frame it was reading.
//!
//! Found by `an_acknowledged_writes_cursor_is_where_the_input_landed` on
//! hosted Windows CI (run 48951975089): the client answered
//! `Frame(TooLarge { declared: 706677264 })`. Those four "length" bytes,
//! `2a 1f 0a 10`, are the start of an `ExecFrame { output: OutputChunk {
//! session_id: <16 chars>, .. } }` body. The broker writes a frame's length
//! and its body as two writes, and a Windows named pipe can hand the reader
//! the four length bytes on their own. A caller that waits for the next
//! event under a timeout, as the test and the tools' `shell.output` do,
//! then drops `next()` after it has consumed the length and before the body
//! has arrived. The length is gone, and the next call reads the body as a
//! length.
//!
//! This peer is a real socket (Unix domain socket or named pipe) that
//! writes the length, waits, then writes the body: the same byte timing,
//! made certain.

use std::time::Duration;

use modbit_protocol::framing::{read_message, write_message};
use modbit_protocol::local::Endpoint;
use modbit_protocol::v1::exec_frame::Body;
use modbit_protocol::v1::{ExecFrame, HelloAck, OutputChunk};
use modbit_terminal::{Event, ExecClient};
use prost::Message;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

fn output(cursor: u64, data: &[u8]) -> ExecFrame {
    ExecFrame {
        body: Some(Body::Output(OutputChunk {
            session_id: "0123456789abcdef".into(),
            cursor,
            stream: "pty".into(),
            data: data.to_vec(),
        })),
    }
}

/// The broker's side: answer the hello, then send one frame whose length
/// and body arrive half a second apart, then a whole one.
async fn peer<S: AsyncRead + AsyncWrite + Unpin>(mut s: S) {
    let _hello = read_message::<_, ExecFrame>(&mut s).await.unwrap().unwrap();
    write_message(
        &mut s,
        &ExecFrame {
            body: Some(Body::HelloAck(HelloAck {
                compatible: true,
                ..HelloAck::default()
            })),
        },
    )
    .await
    .unwrap();
    let body = output(0, b"first").encode_to_vec();
    s.write_all(&u32::try_from(body.len()).unwrap().to_be_bytes())
        .await
        .unwrap();
    s.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    s.write_all(&body).await.unwrap();
    s.flush().await.unwrap();
    write_message(&mut s, &output(5, b"second")).await.unwrap();
    // Hold the connection open until the client has read both.
    tokio::time::sleep(Duration::from_secs(5)).await;
}

#[cfg(unix)]
async fn listen() -> (Endpoint, tokio::task::JoinHandle<()>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let nonce = format!("t{}", std::process::id());
    let endpoint = Endpoint::for_dir(dir.path(), &nonce).unwrap();
    let _ = std::fs::remove_file(endpoint.path());
    let listener = tokio::net::UnixListener::bind(endpoint.path()).unwrap();
    let task = tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        peer(s).await;
    });
    (endpoint, task, dir)
}

#[cfg(windows)]
async fn listen() -> (Endpoint, tokio::task::JoinHandle<()>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let nonce = format!("t{}", std::process::id());
    let endpoint = Endpoint::for_dir(dir.path(), &nonce).unwrap();
    let server = tokio::net::windows::named_pipe::ServerOptions::new()
        .first_pipe_instance(true)
        .create(&endpoint.0)
        .unwrap();
    let task = tokio::spawn(async move {
        server.connect().await.unwrap();
        peer(server).await;
    });
    (endpoint, task, dir)
}

#[tokio::test]
async fn a_next_cancelled_between_a_frames_length_and_its_body_loses_nothing() {
    let (endpoint, peer, _dir) = listen().await;
    let mut c = ExecClient::connect(&endpoint, b"secret").await.unwrap();

    // The length arrives, the body does not: the wait gives up.
    let gave_up = tokio::time::timeout(Duration::from_millis(150), c.next()).await;
    assert!(
        gave_up.is_err(),
        "expected the wait to time out, got {gave_up:?}"
    );

    // The next wait returns that very frame, then the one after it.
    for (cursor, data) in [(0u64, &b"first"[..]), (5, &b"second"[..])] {
        match tokio::time::timeout(Duration::from_secs(5), c.next()).await {
            Ok(Ok(Some(Event::Output(o)))) => {
                assert_eq!((o.cursor, o.data.as_slice()), (cursor, data));
            }
            other => panic!("expected the output at cursor {cursor}, got {other:?}"),
        }
    }
    peer.abort();
}
