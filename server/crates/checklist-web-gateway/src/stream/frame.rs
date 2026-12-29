use axum::body::Bytes;
use reqwest::Response;

use crate::browser_protocol::cursor_valid;

const MAX_FRAME: usize = 8 * 1024;

pub(super) enum FrameOutcome {
    Frame(Bytes),
    Eof,
    Invalid,
}

pub(super) struct Frames {
    upstream: Response,
    chunk: Bytes,
    frame: Vec<u8>,
    line_start: usize,
}

impl Frames {
    pub(super) fn new(upstream: Response) -> Self {
        Self {
            upstream,
            chunk: Bytes::new(),
            frame: Vec::new(),
            line_start: 0,
        }
    }

    pub(super) fn needs_chunk(&self) -> bool {
        self.chunk.is_empty()
    }

    pub(super) fn at_boundary(&self) -> bool {
        self.frame.is_empty()
    }

    pub(super) async fn read_chunk(&mut self) -> Result<bool, ()> {
        loop {
            match self.upstream.chunk().await {
                Ok(Some(chunk)) if chunk.is_empty() => continue,
                Ok(Some(chunk)) => return self.store_chunk(chunk),
                Ok(None) => return Ok(false),
                Err(_) => return Err(()),
            }
        }
    }

    fn store_chunk(&mut self, chunk: Bytes) -> Result<bool, ()> {
        self.chunk = chunk;
        Ok(true)
    }

    pub(super) async fn next(&mut self) -> FrameOutcome {
        if let Some(done) = self.ensure_start().await {
            return done;
        }
        if !self.read_frame_lines().await {
            return FrameOutcome::Invalid;
        }
        let frame = std::mem::take(&mut self.frame);
        self.line_start = 0;
        if valid_frame(&frame) {
            FrameOutcome::Frame(Bytes::from(frame))
        } else {
            FrameOutcome::Invalid
        }
    }

    async fn ensure_start(&mut self) -> Option<FrameOutcome> {
        if !self.needs_chunk() {
            return None;
        }
        match self.read_chunk().await {
            Ok(true) => None,
            Ok(false) if self.frame.is_empty() => Some(FrameOutcome::Eof),
            Ok(false) | Err(()) => Some(FrameOutcome::Invalid),
        }
    }

    async fn read_frame_lines(&mut self) -> bool {
        loop {
            match self.line() {
                None => return false,
                Some(true) => return true,
                Some(false) if !self.needs_chunk() => continue,
                Some(false) if !matches!(self.read_chunk().await, Ok(true)) => return false,
                Some(false) => continue,
            }
        }
    }

    fn line(&mut self) -> Option<bool> {
        let end = self
            .chunk
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(self.chunk.len(), |i| i + 1);
        if end > MAX_FRAME - self.frame.len() {
            return None;
        }
        self.frame.extend_from_slice(&self.chunk.split_to(end));
        Some(end != 0 && self.frame.last() == Some(&b'\n') && self.finish_line())
    }

    fn finish_line(&mut self) -> bool {
        let line = &self.frame[self.line_start..];
        self.line_start = self.frame.len();
        matches!(line, b"\n" | b"\r\n")
    }
}

fn valid_frame(frame: &[u8]) -> bool {
    if !frame.ends_with(b"\n\n") && !frame.ends_with(b"\n\r\n") {
        return false;
    }
    let Ok(text) = std::str::from_utf8(frame) else {
        return false;
    };
    if text
        .bytes()
        .any(|byte| byte.is_ascii_control() && !matches!(byte, b'\n' | b'\r'))
    {
        return false;
    }
    if matches!(text, ": heartbeat\n\n" | ": heartbeat\r\n\r\n") {
        return true;
    }
    parse_event(text)
}

fn parse_event(text: &str) -> bool {
    let mut event = None;
    let mut id = None;
    let mut data = None;
    for line in text.lines().take_while(|line| !line.is_empty()) {
        let Some((key, value)) = line.split_once(':') else {
            return false;
        };
        let value = value.strip_prefix(' ').unwrap_or(value);
        let slot = match key {
            "event" => &mut event,
            "id" => &mut id,
            "data" => &mut data,
            _ => return false,
        };
        if slot.replace(value).is_some() || value.contains('\r') {
            return false;
        }
    }
    event_fields_valid(event, id, data)
}

fn event_fields_valid(event: Option<&str>, id: Option<&str>, data: Option<&str>) -> bool {
    match (event, data) {
        (Some("change"), Some(data)) => {
            id.is_some_and(cursor_valid)
                && crate::wire::decode::<crate::browser_protocol::dto::Change>(data.as_bytes())
                    .is_ok_and(|change| change.valid())
        }
        (Some("ready"), Some(data)) => id.is_some_and(cursor_valid) && data == "{}",
        (Some("reset"), Some(data)) => {
            id.is_none()
                && matches!(
                    data,
                    r#"{"reason":"scope_or_window_changed"}"# | r#"{"reason":"CURSOR_RESET"}"#
                )
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admits_only_complete_browser_event_shapes() {
        let accepted: &[&[u8]] = &[
            b": heartbeat\n\n",
            b"event: ready\r\nid: sealed_1\r\ndata: {}\r\n\r\n",
            b"event: change\nid: sealed_2\ndata: {\"project_id\":\"p\",\"projection\":\"projects\"}\n\n",
            b"event: change\nid: sealed_3\ndata: {\"project_id\":\"p\",\"projection\":\"history\"}\n\n",
            b"event: change\nid: sealed_4\ndata: {\"project_id\":\"\",\"projection\":\"integration\"}\n\n",
            b"event: reset\ndata: {\"reason\":\"scope_or_window_changed\"}\n\n",
            b"event: reset\ndata: {\"reason\":\"CURSOR_RESET\"}\n\n",
        ];
        assert!(accepted.iter().all(|frame| valid_frame(frame)));
        let rejected: &[&[u8]] = &[
            b"event: change\nid: c\ndata: {}\n",
            b"event: ready\nid: c\ndata: {\"seq\":42}\n\n",
            b"event: reset\ndata: {\"project_id\":\"outside\"}\n\n",
            b"event: change\nid: c\ndata: {\"project_id\":\"p\",\"projection\":\"tickets\",\"seq\":42}\n\n",
            b"event: checkpoint\nid: c\ndata: {}\n\n",
            b"event: ready\nid: a b\ndata: {}\n\n",
            b"event: change\nid: c\nid: d\ndata: {}\n\n",
            b"event: change\nid: c\ndata: {\"a\":\n\n",
            b"event: change\nid: c\ndata: \xff\n\n",
        ];
        assert!(rejected.iter().all(|frame| !valid_frame(frame)));
    }
}
