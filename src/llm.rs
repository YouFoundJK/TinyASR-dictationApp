//! Zero-dependency, on-demand HTTP/1.1 client for local OpenAI-compatible LLM endpoints.
//!
//! Uses strictly bounded response buffers (512 KiB max) and short connect timeouts so a
//! stopped or misbehaving server can never hang or bloat `tinyasr-dictate`.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::json::{JsonParser, JsonVal, json_escape};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const MODELS_TIMEOUT: Duration = Duration::from_millis(1200);
const CHAT_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_RESPONSE_BYTES: usize = 512 * 1024;

pub struct LlmRequest<'a> {
    pub endpoint: &'a str,
    pub model: &'a str,
    pub system_prompt: &'a str,
    pub user_prompt: &'a str,
    pub max_tokens: u32,
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedUrl {
    host: String,
    port: u16,
    path: String,
    host_header: String,
}

fn parse_http_url(url: &str) -> Result<ParsedUrl, String> {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| format!("LLM endpoint must use http:// (got \"{trimmed}\")"))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/v1/chat/completions"),
    };
    if authority.is_empty() {
        return Err("LLM endpoint host is empty".to_string());
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open
            .find(']')
            .ok_or_else(|| "Invalid IPv6 LLM endpoint".to_string())?;
        let h = &after_open[..close];
        let p = if let Some(ps) = after_open[close + 1..].strip_prefix(':') {
            ps.parse::<u16>()
                .map_err(|_| format!("Invalid port in LLM endpoint \"{trimmed}\""))?
        } else {
            80
        };
        (h.to_string(), p)
    } else if let Some((h, ps)) = authority.rsplit_once(':') {
        let p = ps
            .parse::<u16>()
            .map_err(|_| format!("Invalid port in LLM endpoint \"{trimmed}\""))?;
        (h.to_string(), p)
    } else {
        (authority.to_string(), 80)
    };
    if host.is_empty() {
        return Err("LLM endpoint host is empty".to_string());
    }
    Ok(ParsedUrl {
        host,
        port,
        path: path.to_string(),
        host_header: authority.to_string(),
    })
}

fn connect_http(url: &ParsedUrl, io_timeout: Duration) -> Result<TcpStream, String> {
    let addr = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(|e| format!("Failed to resolve {}:{} ({e})", url.host, url.port))?
        .next()
        .ok_or_else(|| format!("No address resolved for {}:{}", url.host, url.port))?;
    let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| {
        format!(
            "Cannot connect to LLM server at {}:{} (is it running? {e})",
            url.host, url.port
        )
    })?;
    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(io_timeout));
    Ok(stream)
}

fn read_http_response(stream: &mut TcpStream) -> Result<(u16, String), String> {
    let mut raw = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len() + n > MAX_RESPONSE_BYTES {
                    return Err("LLM HTTP response exceeded 512 KiB safety cap".to_string());
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("Failed reading LLM HTTP response: {e}")),
        }
    }

    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "Malformed HTTP response from LLM server".to_string())?;
    let header_str = String::from_utf8_lossy(&raw[..split]);
    let body_bytes = &raw[split + 4..];

    let mut lines = header_str.lines();
    let status_line = lines.next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("Malformed HTTP status line: \"{status_line}\""))?;

    let is_chunked = lines.any(|l| {
        if let Some((k, v)) = l.split_once(':') {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        } else {
            false
        }
    });

    let body = if is_chunked {
        decode_chunked(body_bytes)?
    } else {
        body_bytes.to_vec()
    };
    Ok((status_code, String::from_utf8_lossy(&body).into_owned()))
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(data.len());
    loop {
        let Some(crlf) = data.windows(2).position(|w| w == b"\r\n") else {
            return Err("Truncated chunked HTTP response".to_string());
        };
        let size_line = std::str::from_utf8(&data[..crlf])
            .map_err(|_| "Invalid chunk size encoding".to_string())?;
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex, 16)
            .map_err(|_| format!("Invalid HTTP chunk size \"{hex}\""))?;
        data = &data[crlf + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            return Err("Truncated HTTP chunk body".to_string());
        }
        if out.len() + size > MAX_RESPONSE_BYTES {
            return Err("Chunked LLM response exceeded 512 KiB safety cap".to_string());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if !data.starts_with(b"\r\n") {
            return Err("Malformed HTTP chunk terminator".to_string());
        }
        data = &data[2..];
    }
    Ok(out)
}

fn discover_first_model(url: &ParsedUrl) -> Option<String> {
    let models_path = if let Some(pos) = url.path.find("/v1/") {
        format!("{}/v1/models", &url.path[..pos])
    } else {
        "/v1/models".to_string()
    };
    let mut stream = connect_http(url, MODELS_TIMEOUT).ok()?;
    let req = format!(
        "GET {models_path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        url.host_header
    );
    stream.write_all(req.as_bytes()).ok()?;
    let (status, body) = read_http_response(&mut stream).ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let root = JsonParser::parse(&body)?;
    root.get("data")?
        .as_arr()?
        .first()?
        .get("id")?
        .as_str()
        .map(String::from)
}

fn extract_completion_text(body: &str) -> Result<String, String> {
    let root = JsonParser::parse(body)
        .ok_or_else(|| "LLM server returned invalid JSON".to_string())?;
    if let Some(choice) = root
        .get("choices")
        .and_then(JsonVal::as_arr)
        .and_then(|arr| arr.first())
    {
        if let Some(content) = choice
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(JsonVal::as_str)
        {
            return Ok(content.trim().to_string());
        }
        if let Some(text) = choice.get("text").and_then(JsonVal::as_str) {
            return Ok(text.trim().to_string());
        }
    }
    if let Some(text) = root
        .get("content")
        .or_else(|| root.get("response"))
        .and_then(JsonVal::as_str)
    {
        return Ok(text.trim().to_string());
    }
    Err("LLM response JSON contained no assistant content".to_string())
}

pub fn query_chat_completion(req: &LlmRequest<'_>) -> Result<String, String> {
    let url = parse_http_url(req.endpoint)?;
    let model_owned;
    let model = if req.model.trim().is_empty() {
        model_owned = discover_first_model(&url).unwrap_or_else(|| "default".to_string());
        model_owned.as_str()
    } else {
        req.model.trim()
    };

    let body = format!(
        "{{\"model\":\"{}\",\"messages\":[{{\"role\":\"system\",\"content\":\"{}\"}},{{\"role\":\"user\",\"content\":\"{}\"}}],\"temperature\":0.2,\"max_tokens\":{},\"stream\":false}}",
        json_escape(model),
        json_escape(req.system_prompt),
        json_escape(req.user_prompt),
        req.max_tokens.clamp(16, 1024),
    );

    let mut stream = connect_http(&url, CHAT_TIMEOUT)?;
    let http_req = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        url.path,
        url.host_header,
        body.len(),
        body
    );
    stream
        .write_all(http_req.as_bytes())
        .map_err(|e| format!("Failed sending request to LLM server: {e}"))?;

    let (status, resp_body) = read_http_response(&mut stream)?;
    if !(200..300).contains(&status) {
        let snippet: String = resp_body.chars().take(180).collect();
        return Err(format!("LLM HTTP {status}: {snippet}"));
    }

    extract_completion_text(&resp_body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn spawn_mock_server(responses: Vec<(&'static str, String)>) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let endpoint = format!("http://127.0.0.1:{}/v1/chat/completions", addr.port());
        let handle = thread::spawn(move || {
            for (_tag, resp) in responses {
                if let Ok((mut sock, _)) = listener.accept() {
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf);
                    let _ = sock.write_all(resp.as_bytes());
                }
            }
        });
        (endpoint, handle)
    }

    #[test]
    fn queries_content_length_and_discovers_model() {
        let models_body = r#"{"data":[{"id":"fast-mini"}]}"#;
        let models_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{models_body}",
            models_body.len()
        );
        let chat_body = r#"{"choices":[{"message":{"content":"Use ffmpeg -i in.mp4 -an out.mp4"}}]}"#;
        let chat_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{chat_body}",
            chat_body.len()
        );
        let (endpoint, handle) = spawn_mock_server(vec![("models", models_resp), ("chat", chat_resp)]);
        let answer = query_chat_completion(&LlmRequest {
            endpoint: &endpoint,
            model: "",
            system_prompt: "Be concise.",
            user_prompt: "strip audio",
            max_tokens: 120,
        })
        .unwrap();
        assert_eq!(answer, "Use ffmpeg -i in.mp4 -an out.mp4");
        handle.join().unwrap();
    }

    #[test]
    fn decodes_chunked_response() {
        let payload = r#"{"choices":[{"message":{"content":"Chunked reply"}}]}"#;
        let chunked = format!("{:x}\r\n{payload}\r\n0\r\n\r\n", payload.len());
        let resp = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{chunked}"
        );
        let (endpoint, handle) = spawn_mock_server(vec![("chat", resp)]);
        let answer = query_chat_completion(&LlmRequest {
            endpoint: &endpoint,
            model: "test-model",
            system_prompt: "Be brief.",
            user_prompt: "hi",
            max_tokens: 64,
        })
        .unwrap();
        assert_eq!(answer, "Chunked reply");
        handle.join().unwrap();
    }

    #[test]
    fn connection_refused_returns_clean_error() {
        // Bind and immediately drop to get a likely-closed ephemeral port.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let err = query_chat_completion(&LlmRequest {
            endpoint: &format!("http://127.0.0.1:{port}/v1/chat/completions"),
            model: "x",
            system_prompt: "s",
            user_prompt: "u",
            max_tokens: 32,
        })
        .unwrap_err();
        assert!(err.contains("Cannot connect to LLM server"), "got: {err}");
    }
}
