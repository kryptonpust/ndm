//! A small Server-Sent-Events parser (the subset the daemon sends).

/// One complete SSE message.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct SseMessage {
    pub id: Option<String>,
    pub event: Option<String>,
    pub data: String,
}

/// Incremental parser: feed bytes as they arrive, get complete messages.
#[derive(Default)]
pub(crate) struct SseParser {
    buf: Vec<u8>,
}

impl SseParser {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<SseMessage> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some((end, skip)) = find_blank_line(&self.buf) {
            let block: Vec<u8> = self.buf.drain(..end + skip).take(end).collect();
            if let Some(m) = parse_block(&String::from_utf8_lossy(&block)) {
                out.push(m);
            }
        }
        out
    }
}

/// Position of the first blank line (`\n\n`, `\r\n\r\n` or `\r\r`) and its length.
fn find_blank_line(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < buf.len() {
        if buf[i..].starts_with(b"\r\n\r\n") {
            return Some((i, 4));
        }
        if buf[i..].starts_with(b"\n\n") || buf[i..].starts_with(b"\r\r") {
            return Some((i, 2));
        }
        i += 1;
    }
    None
}

fn parse_block(block: &str) -> Option<SseMessage> {
    let mut m = SseMessage::default();
    let mut any = false;
    for line in block.lines() {
        if line.is_empty() || line.starts_with(':') {
            continue; // comment / keep-alive
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "id" => m.id = Some(value.to_owned()),
            "event" => m.event = Some(value.to_owned()),
            "data" => {
                if any {
                    m.data.push('\n');
                }
                m.data.push_str(value);
                any = true;
            }
            _ => {}
        }
    }
    (any || m.event.is_some()).then_some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_split_chunks_comments_and_multiline_data() {
        let mut p = SseParser::default();
        assert!(p.push(b": keep-alive\n\nid: e:1\nevent: job_ch").is_empty());
        let got = p.push(b"anged\ndata: {\"a\":1}\ndata: more\n\nevent: hello\ndata: {}\r\n\r\n");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].id.as_deref(), Some("e:1"));
        assert_eq!(got[0].event.as_deref(), Some("job_changed"));
        assert_eq!(got[0].data, "{\"a\":1}\nmore");
        assert_eq!(got[1].event.as_deref(), Some("hello"));
    }
}
