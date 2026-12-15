#![allow(dead_code)]
use base64::Engine;
use serde_json::Value;

const ESC: u8 = 0x1b;
const MAX_MESSAGE_BYTES: usize = 1 << 20;

/// Binary handshake messages on Rex's `/api/data` WebSocket (`rex.data.terminal.v1`).
pub enum DataReply {
    Welcome {
        token: [u8; 16],
        keep_ms: u64,
        nonce: u64,
    },
    Reject {
        reason: u8,
    },
}

pub fn encode_hello(ticket_b64: &str) -> anyhow::Result<Vec<u8>> {
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(ticket_b64)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(ticket_b64))?;
    anyhow::ensure!(raw.len() == 16, "ticket must be 16 bytes, got {}", raw.len());
    let mut out = Vec::with_capacity(17);
    out.push(0x01);
    out.extend_from_slice(&raw);
    Ok(out)
}

pub fn encode_resume(token: &[u8; 16], offset: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(25);
    out.push(0x02);
    out.extend_from_slice(token);
    out.extend_from_slice(&offset.to_le_bytes());
    out
}

pub fn decode_reply(data: &[u8]) -> Option<DataReply> {
    let first = *data.first()?;
    match first {
        0x81 if data.len() == 32 => {
            let mut token = [0u8; 16];
            token.copy_from_slice(&data[1..17]);
            let keep_ms = u32::from_le_bytes(data[20..24].try_into().ok()?) as u64;
            let nonce = u64::from_le_bytes(data[24..32].try_into().ok()?);
            Some(DataReply::Welcome { token, keep_ms, nonce })
        }
        0x82 if data.len() >= 2 => Some(DataReply::Reject { reason: data[1] }),
        _ => None,
    }
}

pub fn reject_reason_text(code: u8) -> &'static str {
    match code {
        1 => "bad ticket",
        2 => "stream already open",
        3 => "resume expired",
        4 => "bad offset",
        5 => "bad handshake",
        6 => "protocol version mismatch",
        _ => "rejected",
    }
}

pub enum StreamChunk<'a> {
    Snapshot(&'a [u8]),
    Output(&'a [u8]),
    Message(Value),
}

/// Splits a Rex terminal data stream into its initial `GHOSTSNP` snapshot, live VT output, and
/// APC control messages (`ESC _ rex1;<nonce>;<json> ESC \`).
pub struct TerminalStreamParser {
    marker: Vec<u8>,
    carry: Vec<u8>,
    scratch: Vec<u8>,
    pub past_snapshot: bool,
}

impl TerminalStreamParser {
    pub fn new(nonce: u64) -> Self {
        Self {
            marker: format!("\x1b_rex1;{nonce};").into_bytes(),
            carry: Vec::new(),
            scratch: Vec::new(),
            past_snapshot: false,
        }
    }

    pub fn push(&mut self, chunk: &[u8], mut emit: impl FnMut(StreamChunk<'_>)) {
        let mut scratch = std::mem::take(&mut self.scratch);
        let data: &[u8] = if !self.carry.is_empty() {
            scratch.clear();
            scratch.extend_from_slice(&self.carry);
            scratch.extend_from_slice(chunk);
            self.carry.clear();
            &scratch
        } else {
            chunk
        };

        let mut start = 0usize;
        let mut i = 0usize;
        while i < data.len() {
            let Some(rel_esc) = data[i..].iter().position(|&b| b == ESC) else {
                break;
            };
            let esc = i + rel_esc;
            match self.match_marker(data, esc) {
                MarkerMatch::Partial => {
                    self.emit_slice(&data[start..esc], &mut emit);
                    self.carry.extend_from_slice(&data[esc..]);
                    self.scratch = scratch;
                    return;
                }
                MarkerMatch::No => {
                    i = esc + 1;
                    continue;
                }
                MarkerMatch::Yes => {}
            }

            let body_start = esc + self.marker.len();
            let Some(end) = find_st(data, body_start) else {
                if data.len() - esc > MAX_MESSAGE_BYTES {
                    i = esc + 1;
                    continue;
                }
                self.emit_slice(&data[start..esc], &mut emit);
                self.carry.extend_from_slice(&data[esc..]);
                self.scratch = scratch;
                return;
            };

            self.emit_slice(&data[start..esc], &mut emit);
            self.past_snapshot = true;
            if let Ok(val) = serde_json::from_slice::<Value>(&data[body_start..end]) {
                if val.get("type").and_then(|v| v.as_str()).is_some() {
                    emit(StreamChunk::Message(val));
                }
            }
            i = end + 2;
            start = i;
        }
        self.emit_slice(&data[start..], &mut emit);
        self.scratch = scratch;
    }

    fn emit_slice(&self, slice: &[u8], emit: &mut impl FnMut(StreamChunk<'_>)) {
        if slice.is_empty() {
            return;
        }
        if self.past_snapshot {
            emit(StreamChunk::Output(slice));
        } else {
            emit(StreamChunk::Snapshot(slice));
        }
    }

    fn match_marker(&self, data: &[u8], at: usize) -> MarkerMatch {
        for (k, &b) in self.marker.iter().enumerate() {
            if at + k >= data.len() {
                return MarkerMatch::Partial;
            }
            if data[at + k] != b {
                return MarkerMatch::No;
            }
        }
        MarkerMatch::Yes
    }
}

enum MarkerMatch {
    Yes,
    No,
    Partial,
}

fn find_st(data: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 1 < data.len() {
        if data[i] == ESC && data[i + 1] == b'\\' {
            return Some(i);
        }
        i += 1;
    }
    None
}
