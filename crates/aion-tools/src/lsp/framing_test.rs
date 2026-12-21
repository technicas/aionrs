use tokio::io::BufReader;

use super::*;

#[tokio::test]
async fn frame_roundtrip_preserves_unicode_and_byte_length() {
    let message = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "window/showMessage",
        "params": { "type": 3, "message": "你好 world" }
    });
    let mut buffer: Vec<u8> = Vec::new();
    write_frame(&mut buffer, &message).await.unwrap();

    let text = String::from_utf8(buffer.clone()).unwrap();
    let header = text.split("\r\n\r\n").next().unwrap();
    let declared: usize = header.strip_prefix("Content-Length: ").unwrap().parse().unwrap();
    let body_start = text.find("\r\n\r\n").unwrap() + 4;
    assert_eq!(
        declared,
        buffer.len() - body_start,
        "Content-Length must count UTF-8 body bytes"
    );

    let mut reader = BufReader::new(buffer.as_slice());
    let decoded = read_frame(&mut reader).await.unwrap().unwrap();
    assert_eq!(decoded, message);
    assert!(read_frame(&mut reader).await.unwrap().is_none(), "EOF after one frame");
}

#[tokio::test]
async fn read_frame_accepts_extra_headers_and_case_insensitive_names() {
    let body = r#"{"jsonrpc":"2.0","id":7,"result":null}"#;
    let raw = format!(
        "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\ncontent-length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    let mut reader = BufReader::new(raw.as_bytes());
    let decoded = read_frame(&mut reader).await.unwrap().unwrap();
    assert_eq!(decoded["id"], 7);
}

#[tokio::test]
async fn read_frame_rejects_missing_header_and_oversized_body() {
    let raw = "X-Other: 1\r\n\r\n{}";
    let mut reader = BufReader::new(raw.as_bytes());
    let err = read_frame(&mut reader).await.unwrap_err();
    assert!(err.to_string().contains("Content-Length"), "{err}");

    let raw = format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE_BYTES + 1);
    let mut reader = BufReader::new(raw.as_bytes());
    let err = read_frame(&mut reader).await.unwrap_err();
    assert!(err.to_string().contains("too large"), "{err}");
}

#[tokio::test]
async fn read_frame_skips_blank_line_between_headers_and_body() {
    let body = r#"{"jsonrpc":"2.0","method":"ping"}"#;
    let raw = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
    let mut reader = BufReader::new(raw.as_bytes());
    let decoded = read_frame(&mut reader).await.unwrap().unwrap();
    assert_eq!(decoded["method"], "ping");
}

#[test]
fn path_uri_roundtrip_handles_spaces_and_unicode() {
    let raw = if cfg!(windows) {
        r"C:\work dir\项目\a.ts"
    } else {
        "/work dir/项目/a.ts"
    };
    let uri = path_to_uri(Path::new(raw));
    assert!(uri.starts_with("file:///"), "{uri}");
    assert!(!uri.contains(' '), "spaces must be percent-encoded: {uri}");
    assert!(
        uri.contains("%E9%A1%B9%E7%9B%AE"),
        "unicode must be percent-encoded: {uri}"
    );
    let back = uri_to_path(&uri).unwrap();
    assert_eq!(back, PathBuf::from(raw));
}

#[test]
fn uri_to_path_rejects_non_file_uri() {
    assert!(uri_to_path("https://example.com/a.ts").is_none());
    assert!(uri_to_path("untitled:Untitled-1").is_none());
}
