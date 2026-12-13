use axum::http::HeaderMap;

pub const TRACEPARENT: &str = "traceparent";
pub const TRACESTATE: &str = "tracestate";
const TRACEPARENT_BYTES: usize = 55;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Context {
    pub trace_id: [u8; 16],
    pub span_id: [u8; 8],
    pub parent_id: Option<[u8; 8]>,
    pub sampled: bool,
}

impl Context {
    pub fn from_headers(headers: &HeaderMap) -> Self {
        let mut values = headers.get_all(TRACEPARENT).iter();
        let inbound = match (values.next(), values.next()) {
            (Some(value), None) => parse_traceparent(value.as_bytes()),
            _ => None,
        };
        match inbound {
            Some((trace_id, parent_id, flags)) => Self {
                trace_id,
                span_id: random_id(),
                parent_id: Some(parent_id),
                sampled: flags & 1 == 1,
            },
            None => Self {
                trace_id: random_id(),
                span_id: random_id(),
                parent_id: None,
                sampled: true,
            },
        }
    }

    pub fn continued(&self) -> bool {
        self.parent_id.is_some()
    }

    pub fn trace_id_hex(&self) -> String {
        hex(&self.trace_id)
    }

    pub fn traceparent(&self) -> String {
        format!(
            "00-{}-{}-{}",
            hex(&self.trace_id),
            hex(&self.span_id),
            if self.sampled { "01" } else { "00" }
        )
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn random_id<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    while bytes == [0u8; N] {
        let _ = aws_lc_rs::rand::fill(&mut bytes);
    }
    bytes
}

fn lower_hex<const N: usize>(text: &[u8]) -> Option<[u8; N]> {
    if text.len() != N * 2 {
        return None;
    }
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let mut bytes = [0u8; N];
    for (index, pair) in text.chunks(2).enumerate() {
        bytes[index] = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(bytes)
}

fn parse_traceparent(value: &[u8]) -> Option<([u8; 16], [u8; 8], u8)> {
    let head = value.get(..TRACEPARENT_BYTES)?;
    let [version] = lower_hex::<1>(&head[0..2])?;
    let rest = &value[TRACEPARENT_BYTES..];
    let ends_well = match version {
        0xff => false,
        0x00 => rest.is_empty(),
        _ => rest.is_empty() || rest.starts_with(b"-"),
    };
    if !ends_well || head[2] != b'-' || head[35] != b'-' || head[52] != b'-' {
        return None;
    }
    let trace_id = lower_hex::<16>(&head[3..35]).filter(|id| *id != [0; 16])?;
    let parent_id = lower_hex::<8>(&head[36..52]).filter(|id| *id != [0; 8])?;
    let [flags] = lower_hex::<1>(&head[53..55])?;
    Some((trace_id, parent_id, flags))
}
