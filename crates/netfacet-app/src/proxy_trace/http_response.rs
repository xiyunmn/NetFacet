use jiff::Timestamp;

use super::{MAX_BODY_BYTES, MAX_HEADER_BYTES, TraceStatus, TraceUnavailable, check_http_status};

const BUFFER_BYTES: usize = 8192;
const MAX_CHUNK_LINE_BYTES: usize = 4096;
const INVALID: TraceStatus = TraceStatus::Unavailable(TraceUnavailable::InvalidResponse);
const TOO_LARGE: TraceStatus = TraceStatus::Unavailable(TraceUnavailable::ResponseTooLarge);

pub(super) fn read(
    read: impl FnMut(&mut [u8]) -> Result<usize, TraceStatus>,
) -> Result<(Vec<u8>, i64), TraceStatus> {
    let mut reader = Reader {
        read,
        buffer: [0; BUFFER_BYTES],
        start: 0,
        end: 0,
    };
    let mut line = Vec::new();
    let mut header_budget = MAX_HEADER_BYTES;
    reader.line(&mut line, &mut header_budget)?;
    let status = status_code(&line)?;
    let mut length = None;
    let mut chunked = false;
    loop {
        reader.line(&mut line, &mut header_budget)?;
        if line.is_empty() {
            break;
        }
        let (name, value) = header(&line)?;
        if name.eq_ignore_ascii_case(b"content-length") {
            if length.is_some() || value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
                return Err(INVALID);
            }
            length = Some(parse_size(value, 10, usize::MAX).ok_or(TOO_LARGE)?);
        } else if name.eq_ignore_ascii_case(b"transfer-encoding") {
            if chunked || !value.eq_ignore_ascii_case(b"chunked") {
                return Err(INVALID);
            }
            chunked = true;
        }
    }
    let snapshot_at_ms = Timestamp::now().as_millisecond();
    check_http_status(status)?;
    let body = match (length, chunked) {
        (Some(_), true) => return Err(INVALID),
        (Some(len), false) => {
            if len > MAX_BODY_BYTES {
                return Err(TOO_LARGE);
            }
            let mut body = Vec::with_capacity(len);
            reader.append_exact(&mut body, len)?;
            body
        }
        (None, true) => reader.chunked(&mut line, &mut header_budget)?,
        (None, false) => reader.close_delimited()?,
    };
    Ok((body, snapshot_at_ms))
}

struct Reader<F> {
    read: F,
    buffer: [u8; BUFFER_BYTES],
    start: usize,
    end: usize,
}

impl<F: FnMut(&mut [u8]) -> Result<usize, TraceStatus>> Reader<F> {
    fn available(&mut self) -> Result<&[u8], TraceStatus> {
        if self.start == self.end {
            self.start = 0;
            self.end = (self.read)(&mut self.buffer)?;
        }
        self.buffer.get(self.start..self.end).ok_or(INVALID)
    }

    // `budget` includes CRLF and covers either all headers and trailers or one chunk line.
    fn line(&mut self, line: &mut Vec<u8>, budget: &mut usize) -> Result<(), TraceStatus> {
        line.clear();
        loop {
            let available = self.available()?;
            if available.is_empty() {
                return Err(INVALID);
            }
            let newline = available.iter().position(|&byte| byte == b'\n');
            let count = newline.map_or(available.len(), |index| index + 1);
            *budget = budget.checked_sub(count).ok_or(TOO_LARGE)?;
            line.extend_from_slice(&available[..count]);
            self.start += count;
            if newline.is_some() {
                if !line.ends_with(b"\r\n") {
                    return Err(INVALID);
                }
                line.truncate(line.len() - 2);
                return Ok(());
            }
        }
    }

    fn append_exact(&mut self, body: &mut Vec<u8>, mut count: usize) -> Result<(), TraceStatus> {
        while count > 0 {
            let available = self.available()?;
            let take = available.len().min(count);
            if take == 0 {
                return Err(INVALID);
            }
            body.extend_from_slice(&available[..take]);
            self.start += take;
            count -= take;
        }
        Ok(())
    }

    fn close_delimited(&mut self) -> Result<Vec<u8>, TraceStatus> {
        let mut body = Vec::with_capacity(BUFFER_BYTES);
        loop {
            let available = self.available()?;
            if available.is_empty() {
                return Ok(body);
            }
            if available.len() > MAX_BODY_BYTES - body.len() {
                return Err(TOO_LARGE);
            }
            body.extend_from_slice(available);
            self.start = self.end;
        }
    }

    fn chunked(
        &mut self,
        line: &mut Vec<u8>,
        header_budget: &mut usize,
    ) -> Result<Vec<u8>, TraceStatus> {
        let mut body = Vec::with_capacity(BUFFER_BYTES);
        loop {
            let mut chunk_line_budget = MAX_CHUNK_LINE_BYTES;
            self.line(line, &mut chunk_line_budget)?;
            let size = chunk_size(line)?;
            if size == 0 {
                break;
            }
            if size > MAX_BODY_BYTES - body.len() {
                return Err(TOO_LARGE);
            }
            self.append_exact(&mut body, size)?;
            let mut terminator_budget = 2;
            self.line(line, &mut terminator_budget)?;
            if !line.is_empty() {
                return Err(INVALID);
            }
        }
        loop {
            self.line(line, header_budget)?;
            if line.is_empty() {
                return Ok(body);
            }
            let (name, _) = header(line)?;
            if name.eq_ignore_ascii_case(b"content-length")
                || name.eq_ignore_ascii_case(b"transfer-encoding")
            {
                return Err(INVALID);
            }
        }
    }
}

fn status_code(line: &[u8]) -> Result<u16, TraceStatus> {
    let mut pieces = line.splitn(3, |&byte| byte == b' ');
    if !matches!(pieces.next(), Some(b"HTTP/1.1" | b"HTTP/1.0")) {
        return Err(INVALID);
    }
    let code = pieces
        .next()
        .filter(|code| code.len() == 3 && code.iter().all(u8::is_ascii_digit))
        .ok_or(INVALID)?;
    if pieces
        .next()
        .is_some_and(|reason| !valid_header_value(reason))
    {
        return Err(INVALID);
    }
    Ok(parse_size(code, 10, 999).ok_or(INVALID)? as u16)
}

fn header(line: &[u8]) -> Result<(&[u8], &[u8]), TraceStatus> {
    let colon = line.iter().position(|&byte| byte == b':').ok_or(INVALID)?;
    let name = &line[..colon];
    let value = &line[colon + 1..];
    if name.is_empty()
        || !name
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(byte))
        || !valid_header_value(value)
    {
        return Err(INVALID);
    }
    Ok((name, trim_http_whitespace(value)))
}

fn trim_http_whitespace(value: &[u8]) -> &[u8] {
    let strip = |&byte: &u8| !matches!(byte, b' ' | b'\t');
    let Some(start) = value.iter().position(strip) else {
        return &[];
    };
    let end = value
        .iter()
        .rposition(strip)
        .expect("found a non-whitespace byte")
        + 1;
    &value[start..end]
}

fn valid_header_value(value: &[u8]) -> bool {
    value
        .iter()
        .all(|&byte| byte == b'\t' || byte >= b' ' && byte != 0x7f)
}

fn chunk_size(line: &[u8]) -> Result<usize, TraceStatus> {
    if !valid_header_value(line) {
        return Err(INVALID);
    }
    let size = line
        .split(|&byte| byte == b';')
        .next()
        .expect("split always yields a first slice");
    let size = trim_http_whitespace(size);
    if size.is_empty() || !size.iter().all(u8::is_ascii_hexdigit) {
        return Err(INVALID);
    }
    parse_size(size, 16, MAX_BODY_BYTES).ok_or(TOO_LARGE)
}

fn parse_size(text: &[u8], radix: u32, max: usize) -> Option<usize> {
    text.iter().try_fold(0usize, |size, &byte| {
        let size = size
            .checked_mul(radix as usize)?
            .checked_add(char::from(byte).to_digit(radix)? as usize)?;
        (size <= max).then_some(size)
    })
}
