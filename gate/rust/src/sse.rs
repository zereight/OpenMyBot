/// One server-sent event: its name (`message` when the stream names none) and its data lines joined by newlines.
#[derive(Debug, PartialEq, Eq)]
pub struct SseEvent {
    pub event: String,
    pub data: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TooLarge;

/// The event a block of lines between two blank lines holds, when it has data.
pub fn parse_block(block: &str) -> Option<SseEvent> {
    let mut event = "message";
    let mut data: Vec<&str> = Vec::new();
    for line in block.split('\n') {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => event = value,
            "data" => data.push(value),
            _ => {}
        }
    }
    (!data.is_empty()).then(|| SseEvent {
        event: if event.is_empty() { "message" } else { event }.to_owned(),
        data: data.join("\n"),
    })
}

/// Which bytes count against the limit: every byte of one reply, or each event of a connection many replies share.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    WholeStream,
    EachEvent,
}

/// Cuts an event stream into events as its bytes arrive. Line ends are `\n`, `\r\n` or `\r`.
pub struct SseReader {
    bound: Bound,
    max_bytes: usize,
    undecoded: Vec<u8>,
    buffer: String,
    after_cr: bool,
    bytes: usize,
}

impl SseReader {
    pub fn new(bound: Bound, max_bytes: usize) -> Self {
        SseReader {
            bound,
            max_bytes,
            undecoded: Vec::new(),
            buffer: String::new(),
            after_cr: false,
            bytes: 0,
        }
    }

    fn decoded(&mut self, chunk: &[u8]) -> String {
        self.undecoded.extend_from_slice(chunk);
        let whole = match std::str::from_utf8(&self.undecoded) {
            Ok(_) => self.undecoded.len(),
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            Err(_) => self.undecoded.len(),
        };
        let text = String::from_utf8_lossy(&self.undecoded[..whole]).into_owned();
        self.undecoded.drain(..whole);
        text
    }

    /// The events these bytes complete, in order.
    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, TooLarge> {
        if self.bound == Bound::WholeStream {
            self.bytes += chunk.len();
            if self.bytes > self.max_bytes {
                return Err(TooLarge);
            }
        }
        let text = self.decoded(chunk);
        if !text.is_empty() {
            let text = if self.after_cr {
                text.strip_prefix('\n').unwrap_or(&text)
            } else {
                &text
            };
            self.after_cr = text.ends_with('\r');
            let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            if self.bound == Bound::EachEvent {
                self.bytes += normalized.len();
            }
            self.buffer.push_str(&normalized);
        }
        let mut events = Vec::new();
        while let Some(separator) = self.buffer.find("\n\n") {
            let block: String = self.buffer.drain(..separator + 2).collect();
            if self.bound == Bound::EachEvent {
                if block.len() > self.max_bytes {
                    return Err(TooLarge);
                }
                self.bytes -= block.len();
            }
            events.extend(parse_block(&block[..separator]));
        }
        if self.bound == Bound::EachEvent && self.bytes > self.max_bytes {
            return Err(TooLarge);
        }
        Ok(events)
    }

    /// The event left when the stream ends without a closing blank line.
    pub fn finish(mut self) -> Option<SseEvent> {
        let rest = String::from_utf8_lossy(&std::mem::take(&mut self.undecoded)).into_owned();
        parse_block(&(self.buffer + &rest))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(event: &str, data: &str) -> SseEvent {
        SseEvent {
            event: event.into(),
            data: data.into(),
        }
    }

    #[test]
    fn a_block_is_an_event_when_it_has_data() {
        assert_eq!(parse_block("data: {}"), Some(event("message", "{}")));
        assert_eq!(
            parse_block(": note\nevent: endpoint\nid: 7\ndata:/messages?x=1\ndata:  two"),
            Some(event("endpoint", "/messages?x=1\n two"))
        );
        assert_eq!(parse_block("event:\ndata"), Some(event("message", "")));
        assert_eq!(parse_block("event: ping"), None);
        assert_eq!(parse_block(""), None);
    }

    #[test]
    fn events_are_cut_wherever_the_bytes_split() {
        let stream = "event: a\r\ndata: 1\r\n\r\ndata: \u{d55c}\u{ae00}\rdata: 2\r\rdata: 3\n\n: keep\n\ndata: tail";
        for size in 1..stream.len() {
            let mut reader = SseReader::new(Bound::WholeStream, 1 << 20);
            let mut events = Vec::new();
            for chunk in stream.as_bytes().chunks(size) {
                events.extend(reader.feed(chunk).unwrap());
            }
            assert_eq!(
                events,
                [
                    event("a", "1"),
                    event("message", "\u{d55c}\u{ae00}\n2"),
                    event("message", "3")
                ],
                "chunks of {size}"
            );
            assert_eq!(
                reader.finish(),
                Some(event("message", "tail")),
                "chunks of {size}"
            );
        }
    }

    #[test]
    fn a_whole_stream_is_bounded_by_its_bytes_and_a_shared_one_by_each_event() {
        let mut whole = SseReader::new(Bound::WholeStream, 16);
        assert_eq!(whole.feed(b"data: 1\n\n").unwrap(), [event("message", "1")]);
        assert_eq!(whole.feed(b"data: 2\n\n"), Err(TooLarge));

        let mut shared = SseReader::new(Bound::EachEvent, 16);
        for _ in 0..50 {
            assert_eq!(
                shared.feed(b"data: 1\r\n\r\n").unwrap(),
                [event("message", "1")]
            );
        }
        assert_eq!(shared.feed(b"data: 0123456789"), Ok(Vec::new()));
        assert_eq!(shared.feed(b"0"), Err(TooLarge));
        let mut exact = SseReader::new(Bound::EachEvent, 16);
        assert_eq!(
            exact.feed(b"data: 01234567\n\n").unwrap(),
            [event("message", "01234567")]
        );
        let mut over = SseReader::new(Bound::EachEvent, 16);
        assert_eq!(over.feed(b"data: 012345678\n\n"), Err(TooLarge));
    }
}
