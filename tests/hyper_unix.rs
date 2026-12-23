#![cfg(all(unix, feature = "hyper"))]
use brz_http_server::hyper::{Config, PeerAddr, serve_unix};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};

#[tokio::test]
async fn unix_http_has_no_tcp_peer_and_shuts_down() {
    let path = std::env::temp_dir().join(format!("brz-http-{}.sock", std::process::id()));
    let listener = UnixListener::bind(&path).unwrap();
    let (stop, done) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve_unix(
        listener,
        |_| {
            hyper::service::service_fn(|req: hyper::Request<hyper::body::Incoming>| async move {
                assert!(req.extensions().get::<PeerAddr>().is_none());
                Ok::<_, std::convert::Infallible>(hyper::Response::new(http_body_util::Full::new(
                    bytes::Bytes::from_static(b"hello"),
                )))
            })
        },
        async { done.await.unwrap() },
        Config::default(),
    ));
    let mut stream = UnixStream::connect(&path).await.unwrap();
    std::fs::remove_file(path).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    assert!(response.ends_with("hello"));
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}
