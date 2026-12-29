//! Client -> origin direction, for when requests cannot be forwarded byte for byte.

use tokio::io::{self, AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::tcp_proxy::pass_through_chunked;

/// Upper limit for a request line plus headers.
const MAX_REQUEST_HEAD_SIZE: u64 = 64 * 1024;

/// How to treat client requests before they reach the origin.
#[derive(Clone, Default)]
pub struct RequestPolicy {
    /// Replace the `Host` header with this value.
    pub host_header: Option<String>,
    /// Refuse requests for paths that do not start with this prefix.
    pub allow_path: Option<String>,
}

impl RequestPolicy {
    pub fn is_pass_through(&self) -> bool {
        self.host_header.is_none() && self.allow_path.is_none()
    }

    fn allows(&self, target: &str) -> bool {
        let Some(prefix) = &self.allow_path else {
            return true;
        };
        let path = target.split(['?', '#']).next().unwrap_or("");
        let lower = path.to_ascii_lowercase();

        // Anything the origin could resolve to a different path is refused outright
        path.starts_with(prefix.as_str())
            && !path.contains("/.")
            && !path.contains('\\')
            && !["%2e", "%2f", "%5c"].iter().any(|code| lower.contains(code))
    }
}

#[derive(Debug, PartialEq)]
enum Body {
    Length(u64),
    Chunked,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// Forward every request of a client connection, applying `policy` to each.
/// Returns once the client has finished sending.
pub async fn forward_requests<R, W>(
    mut client: R,
    origin: &mut W,
    policy: &RequestPolicy,
) -> io::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    while let Some(head) = read_head(&mut client).await? {
        let (head, body) = prepare_head(&head, policy)?;

        origin.write_all(&head).await?;
        origin.flush().await?;

        match body {
            Body::Length(0) => continue,
            Body::Length(length) => {
                let copied = io::copy(&mut (&mut client).take(length), origin).await?;
                if copied < length {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
            Body::Chunked => pass_through_chunked(&mut client, origin).await?,
        }
        origin.flush().await?;
    }

    Ok(())
}

/// Read a request line and its headers, including the empty line. `None` if the client is done.
async fn read_head<R: AsyncBufRead + Unpin>(client: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut head = Vec::new();
    let mut limited = client.take(MAX_REQUEST_HEAD_SIZE);

    loop {
        let line_start = head.len();
        if limited.read_until(b'\n', &mut head).await? == 0 {
            return match (line_start, limited.limit()) {
                (0, _) => Ok(None),
                (_, 0) => Err(invalid("Request headers too large")),
                _ => Err(io::ErrorKind::UnexpectedEof.into()),
            };
        }

        if matches!(&head[line_start..], b"\r\n" | b"\n") {
            if line_start == 0 {
                // Empty lines before a request are allowed and carry no meaning
                head.clear();
                continue;
            }
            return Ok(Some(head));
        }
    }
}

fn prepare_head(head: &[u8], policy: &RequestPolicy) -> io::Result<(Vec<u8>, Body)> {
    let mut lines = head.split_inclusive(|&b| b == b'\n');

    let request_line = lines.next().unwrap_or_default();
    let target = std::str::from_utf8(request_line)
        .ok()
        .and_then(|line| line.split_ascii_whitespace().nth(1))
        .ok_or_else(|| invalid("Malformed request line"))?;
    if !policy.allows(target) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("path is outside allow_path: {}", target.escape_debug()),
        ));
    }

    let mut result = request_line.to_vec();
    if let Some(host) = &policy.host_header {
        result.extend_from_slice(format!("Host: {host}\r\n").as_bytes());
    }

    let mut length: Option<u64> = None;
    let mut chunked = false;

    for line in lines {
        if matches!(line, b"\r\n" | b"\n") {
            result.extend_from_slice(line);
            break;
        }

        // Folded headers and spaces before the colon are obsolete, and servers disagree on them
        let name_end = line
            .iter()
            .position(|&b| b == b':')
            .filter(|&end| end > 0 && !line[..end].iter().any(u8::is_ascii_whitespace))
            .ok_or_else(|| invalid("Malformed header"))?;
        let value = || String::from_utf8_lossy(&line[name_end + 1..]);

        match line[..name_end].to_ascii_lowercase().as_slice() {
            b"host" if policy.host_header.is_some() => continue,
            // Response bodies are rewritten as plain text, so they must not arrive compressed
            b"accept-encoding" => continue,
            b"content-length" => {
                let parsed = value()
                    .trim()
                    .parse()
                    .map_err(|_| invalid("Invalid Content-Length"))?;
                if length.replace(parsed).is_some_and(|previous| previous != parsed) {
                    return Err(invalid("Conflicting Content-Length headers"));
                }
            }
            b"transfer-encoding" => {
                if !value().trim().eq_ignore_ascii_case("chunked") {
                    return Err(invalid("Unsupported Transfer-Encoding"));
                }
                chunked = true;
            }
            _ => {}
        }
        result.extend_from_slice(line);
    }

    let body = match (chunked, length) {
        (true, Some(_)) => return Err(invalid("Both Content-Length and Transfer-Encoding")),
        (true, None) => Body::Chunked,
        (false, length) => Body::Length(length.unwrap_or(0)),
    };

    Ok((result, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> RequestPolicy {
        RequestPolicy {
            host_header: Some("media.example".into()),
            allow_path: Some("/apps/media/".into()),
        }
    }

    async fn forward(input: &[u8], policy: &RequestPolicy) -> (String, io::Result<()>) {
        let mut output = Vec::new();
        let result = forward_requests(input, &mut output, policy).await;
        (String::from_utf8(output).unwrap(), result)
    }

    #[tokio::test]
    async fn every_request_of_a_connection_gets_the_origin_host() {
        let input = b"POST /apps/media/control HTTP/1.1\r\nHost: 192.0.2.50:8096\r\nContent-Length: 5\r\n\r\nhelloGET /apps/media/a?x=/../b HTTP/1.1\r\nhost: 192.0.2.50:8096\r\nAccept-Encoding: gzip\r\nRange: bytes=0-\r\n\r\n";
        let (output, result) = forward(input, &policy()).await;
        result.unwrap();
        assert_eq!(
            output,
            "POST /apps/media/control HTTP/1.1\r\nHost: media.example\r\nContent-Length: 5\r\n\r\nhelloGET /apps/media/a?x=/../b HTTP/1.1\r\nHost: media.example\r\nRange: bytes=0-\r\n\r\n"
        );
    }

    #[tokio::test]
    async fn chunked_request_bodies_are_forwarded() {
        let input = b"POST /apps/media/c HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\nGET /apps/media/d HTTP/1.1\r\n\r\n";
        let (output, result) = forward(input, &policy()).await;
        result.unwrap();
        assert!(output.contains("5\r\nhello\r\n0\r\n\r\nGET /apps/media/d HTTP/1.1\r\nHost: media.example\r\n\r\n"));
    }

    #[tokio::test]
    async fn paths_outside_the_prefix_never_reach_the_origin() {
        for target in [
            "/",
            "/apps/other/",
            "/apps/media",
            "/apps/media/../other/",
            "/apps/media/%2e%2e/other/",
            "/apps/media/..%2Fother/",
            "/apps/media/..\\other/",
            "http://media.example/apps/media/",
        ] {
            let request = format!("GET {target} HTTP/1.1\r\n\r\n");
            let (output, result) = forward(request.as_bytes(), &policy()).await;
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied, "{target}");
            assert_eq!(output, "", "{target}");
        }
    }

    #[tokio::test]
    async fn ambiguous_body_lengths_are_refused() {
        for headers in [
            "Content-Length: 5\r\nTransfer-Encoding: chunked\r\n",
            "Content-Length: 5\r\nContent-Length: 6\r\n",
            "Content-Length: +x\r\n",
            "Transfer-Encoding: gzip, chunked\r\n",
            "Content-Length : 5\r\n",
            "X-Folded: a\r\n Content-Length: 5\r\n",
            "no colon\r\n",
        ] {
            let request = format!("POST /apps/media/ HTTP/1.1\r\n{headers}\r\nhello");
            let (output, result) = forward(request.as_bytes(), &policy()).await;
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData, "{headers}");
            assert_eq!(output, "", "{headers}");
        }
    }

    #[tokio::test]
    async fn oversized_and_truncated_heads_are_refused() {
        let oversized = vec![b'a'; MAX_REQUEST_HEAD_SIZE as usize + 1];
        assert!(forward(&oversized, &policy()).await.1.is_err());
        assert!(forward(b"GET /apps/media/ HTTP/1.1\r\nHo", &policy()).await.1.is_err());
        assert!(forward(b"", &policy()).await.1.is_ok());
    }
}
