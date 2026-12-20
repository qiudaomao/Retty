#![allow(dead_code)]
use crate::rex::protocol::ProgramStatus;
use crate::state::host::BlockMeta;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// 9-byte little-endian frame header: `[channel: u32 LE][kind: u8][len: u32 LE]`.
pub const FRAME_HEADER_LEN: usize = 9;

pub const FRAME_DATA: u8 = 0;
pub const FRAME_CREDIT: u8 = 1;
pub const FRAME_CLOSE: u8 = 2;
pub const FRAME_RESIZE: u8 = 3;
pub const FRAME_FOCUS: u8 = 4;
pub const FRAME_FACTS: u8 = 5;
pub const FRAME_AUTOMATIC_INPUT: u8 = 6;

#[derive(Clone, Debug)]
pub struct Frame {
    pub channel: u32,
    pub kind: u8,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(FRAME_HEADER_LEN + self.payload.len());
        buf.extend_from_slice(&self.channel.to_le_bytes());
        buf.push(self.kind);
        buf.extend_from_slice(&(self.payload.len() as u32).to_le_bytes());
        buf.extend_from_slice(&self.payload);
        buf
    }

    pub fn decode_header(hdr: &[u8; FRAME_HEADER_LEN]) -> (u32, u8, usize) {
        let channel = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let kind = hdr[4];
        let len = u32::from_le_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]) as usize;
        (channel, kind, len)
    }

    pub fn data(channel: u32, payload: Vec<u8>) -> Self {
        Self {
            channel,
            kind: FRAME_DATA,
            payload,
        }
    }

    pub fn credit(channel: u32, bytes: u32) -> Self {
        Self {
            channel,
            kind: FRAME_CREDIT,
            payload: bytes.to_le_bytes().to_vec(),
        }
    }

    pub fn resize(channel: u32, cols: u16, rows: u16) -> Self {
        let mut p = Vec::with_capacity(4);
        p.extend_from_slice(&cols.to_le_bytes());
        p.extend_from_slice(&rows.to_le_bytes());
        Self {
            channel,
            kind: FRAME_RESIZE,
            payload: p,
        }
    }

    pub fn close(channel: u32) -> Self {
        Self {
            channel,
            kind: FRAME_CLOSE,
            payload: Vec::new(),
        }
    }

    pub fn facts(channel: u32, json_payload: Vec<u8>) -> Self {
        Self {
            channel,
            kind: FRAME_FACTS,
            payload: json_payload,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct HcCoreInfo {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct HcHelloResult {
    #[serde(default)]
    pub generation: u32,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub core: HcCoreInfo,
    #[serde(default)]
    pub framed: bool,
    #[serde(default)]
    pub features: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct HcForeground {
    #[serde(default)]
    pub pid: i32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct HcStatus {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub progress: Option<u8>,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub msg: Option<String>,
}

impl HcStatus {
    pub fn to_program_status(&self, id: Option<String>) -> ProgramStatus {
        ProgramStatus {
            id,
            state: self.state.clone(),
            kind: self.kind.clone(),
            progress: self.progress.map(i32::from),
            app: self.app.clone(),
            effective_app: self.app.clone(),
            title: self.title.clone(),
            msg: self.msg.clone(),
            updated_at: String::new(),
            owner: None,
        }
    }
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct HcTerminal {
    pub address: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub argv: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub cwd: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub state: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub cols: u16,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub rows: u16,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub title: String,
    #[serde(default)]
    pub foreground: Option<HcForeground>,
    #[serde(default)]
    pub status: Option<HcStatus>,
    #[serde(default)]
    pub status_ms: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub created_ms: u64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub records: HashMap<String, HcStatus>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub labels: HashMap<String, String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub turn: u64,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub reason: Option<String>,
}

impl HcTerminal {
    pub fn is_live(&self) -> bool {
        self.state == "live"
    }

    /// True if this terminal belongs to a federated remote peer machine proxied through the
    /// connected `herdr-core` daemon (addresses carry a `<machine>/` prefix, e.g. `gvpve/t1y`).
    /// Retty connects to each host independently, so each host entry only owns its local terminals.
    pub fn is_federated_remote(&self) -> bool {
        self.address.contains('/')
    }

    /// True if this terminal is live AND owned directly by the connected `herdr-core` host.
    pub fn is_local_live(&self) -> bool {
        self.is_live() && !self.is_federated_remote()
    }

    /// Last turn marked seen across Herdr clients via `labels["herdr.seen"]`, if set.
    pub fn herdr_seen_turn(&self) -> Option<u64> {
        self.labels
            .get("herdr.seen")
            .and_then(|s| s.trim().parse::<u64>().ok())
    }

    /// Live working directory: prefer the foreground process's `cwd` (updated on `cd`),
    /// falling back to the terminal's initial spawn `cwd`.
    pub fn effective_cwd(&self) -> Option<&str> {
        self.foreground
            .as_ref()
            .map(|fg| fg.cwd.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!self.cwd.trim().is_empty()).then_some(self.cwd.as_str()))
    }

    pub fn to_block_meta(&self, session_id: &str) -> BlockMeta {
        let seen_turn = self.herdr_seen_turn();
        let mut unseen = seen_turn.is_some_and(|seen| self.turn > seen);

        let mut statuses = Vec::new();
        if let Some(st) = &self.status {
            let mut ps = st.to_program_status(None);
            if let Some(seen) = seen_turn {
                if !matches!(ps.state.as_str(), "blocked" | "error" | "working") {
                    if self.turn > seen {
                        ps.state = "done".to_string();
                        unseen = true;
                    } else {
                        ps.state = "idle".to_string();
                        unseen = false;
                    }
                }
            }
            statuses.push(ps);
        }
        for (id, st) in &self.records {
            let mut ps = st.to_program_status(Some(id.clone()));
            if let Some(seen) = seen_turn {
                if !matches!(ps.state.as_str(), "blocked" | "error" | "working") {
                    if self.turn > seen {
                        ps.state = "done".to_string();
                        unseen = true;
                    } else {
                        ps.state = "idle".to_string();
                        unseen = false;
                    }
                }
            }
            statuses.push(ps);
        }

        let (process, argv0, script, pwd) = if let Some(fg) = &self.foreground {
            let proc_name = (!fg.name.trim().is_empty()).then(|| fg.name.clone());
            let a0 = fg.argv.first().cloned().or_else(|| self.argv.first().cloned());
            // When an interpreter runs a script (e.g. `["python3", ".../bin/hermes"]`), capture the script arg.
            // Avoid capturing shell flag values (e.g. `pwsh.exe -ExecutionPolicy Bypass`) as scripts.
            let is_interp = proc_name
                .as_deref()
                .or(a0.as_deref())
                .map(|raw| {
                    let b = raw
                        .trim()
                        .trim_matches(|c| c == '"' || c == '\'')
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or("")
                        .trim_start_matches('-')
                        .to_ascii_lowercase();
                    let b = b.strip_suffix(".exe").unwrap_or(&b);
                    b == "python"
                        || b.starts_with("python2")
                        || b.starts_with("python3")
                        || matches!(
                            b,
                            "pypy" | "pypy3" | "node" | "nodejs" | "bun" | "deno" | "ruby" | "perl" | "java" | "javaw" | "php" | "env"
                        )
                })
                .unwrap_or(false);
            let script_arg = if is_interp && fg.argv.len() >= 2 {
                fg.argv
                    .iter()
                    .skip(1)
                    .find(|a| !a.is_empty() && !a.starts_with('-'))
                    .cloned()
            } else {
                None
            };
            let dir = if !fg.cwd.trim().is_empty() {
                Some(fg.cwd.clone())
            } else if !self.cwd.trim().is_empty() {
                Some(self.cwd.clone())
            } else {
                None
            };
            (proc_name, a0, script_arg, dir)
        } else {
            let a0 = self.argv.first().cloned();
            let proc_name = a0
                .as_deref()
                .and_then(|s| s.trim_matches(|c| c == '"' || c == '\'').rsplit(['/', '\\']).next())
                .map(|s| s.trim_start_matches('-').to_string());
            let dir = (!self.cwd.trim().is_empty()).then(|| self.cwd.clone());
            (proc_name, a0, None, dir)
        };

        let title = if !self.title.trim().is_empty() {
            self.title.clone()
        } else if let Some(name) = self.name.as_deref().filter(|s| !s.trim().is_empty()) {
            name.to_string()
        } else {
            String::new()
        };

        BlockMeta {
            session_id: session_id.to_string(),
            title,
            pwd,
            process,
            invoked_path: None,
            argv0,
            script,
            statuses,
            exited: !self.is_live(),
            unseen,
            seen_done: HashMap::new(),
            last_activity_ms: self.status_ms.unwrap_or(self.created_ms),
            foreground_pid: None,
            ancestor_pids: Vec::new(),
            ancestor_names: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct HcSubscribeResult {
    #[serde(default)]
    pub channel: Option<u32>,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub terminals: Vec<HcTerminal>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct HcAttachResult {
    pub channel: u32,
    #[serde(default)]
    pub resize_notifications: bool,
    #[serde(default)]
    pub automatic_input: bool,
    pub terminal: HcTerminal,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct HcMachineView {
    pub name: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub via: bool,
    #[serde(default)]
    pub temporary: bool,
    #[serde(default)]
    pub session: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct HcMachineListResult {
    #[serde(default)]
    pub machines: Vec<HcMachineView>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct HcFileReadResult {
    #[serde(default)]
    pub text: String,
}

#[derive(Clone, Debug)]
pub enum HcEventMsg {
    Event {
        event_type: String,
        terminal: Option<String>,
        seq: u64,
        data: Value,
    },
    Missed {
        seq: u64,
        terminals: Vec<HcTerminal>,
    },
    Heartbeat,
}

#[derive(Clone, Debug)]
pub enum ChannelPacket {
    Data(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Close(Option<String>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_framed_header_and_maps_terminal_meta() {
        let f = Frame::resize(7, 120, 40);
        let raw = f.encode();
        assert_eq!(raw.len(), FRAME_HEADER_LEN + 4);
        let hdr: [u8; FRAME_HEADER_LEN] = raw[..FRAME_HEADER_LEN].try_into().unwrap();
        let (chan, kind, len) = Frame::decode_header(&hdr);
        assert_eq!(chan, 7);
        assert_eq!(kind, FRAME_RESIZE);
        assert_eq!(len, 4);
        assert_eq!(u16::from_le_bytes([raw[9], raw[10]]), 120);
        assert_eq!(u16::from_le_bytes([raw[11], raw[12]]), 40);

        let term = HcTerminal {
            address: "t3".into(),
            argv: vec!["/bin/zsh".into(), "-l".into()],
            cwd: "/Users/zfu/proj".into(),
            state: "live".into(),
            cols: 120,
            rows: 40,
            title: "Build Retty".into(),
            foreground: Some(HcForeground {
                pid: 42,
                name: "claude".into(),
                argv: vec!["claude".into()],
                cwd: "/Users/zfu/proj/Retty".into(),
            }),
            status: Some(HcStatus {
                state: "blocked".into(),
                kind: Some("permission".into()),
                progress: None,
                app: Some("claude".into()),
                title: Some("Approve bash".into()),
                msg: Some("Needs approval".into()),
            }),
            ..Default::default()
        };
        let meta = term.to_block_meta("s1");
        assert_eq!(meta.session_id, "s1");
        assert_eq!(meta.process.as_deref(), Some("claude"));
        assert_eq!(meta.pwd.as_deref(), Some("/Users/zfu/proj/Retty"));
        assert_eq!(meta.app(), Some("claude"));
        assert_eq!(meta.top_status().map(|s| s.state.as_str()), Some("blocked"));
        assert!(!meta.exited);
    }

    #[test]
    fn honors_herdr_seen_label_to_clear_done_to_idle_and_preserve_blocked() {
        let mut term = HcTerminal {
            address: "t7".into(),
            state: "live".into(),
            turn: 3,
            status: Some(HcStatus {
                state: "done".into(),
                app: Some("claude-code".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        term.labels.insert("herdr.seen".into(), "0".into());

        // turn (3) > herdr.seen (0) => done + unseen
        let m1 = term.to_block_meta("s1");
        assert_eq!(m1.top_status().map(|s| s.state.as_str()), Some("done"));
        assert!(m1.unseen);

        // Once herdr.seen catches up to turn (3) => cleared to idle (top_status is None, badge disappears!) + !unseen
        term.labels.insert("herdr.seen".into(), "3".into());
        let m2 = term.to_block_meta("s1");
        assert_eq!(m2.top_status(), None);
        assert_eq!(m2.primary_status().map(|s| s.state.as_str()), Some("idle"));
        assert!(!m2.unseen);

        // Next turn (4) while status reported idle => promoted back to done + unseen
        term.turn = 4;
        term.status.as_mut().unwrap().state = "idle".into();
        let m3 = term.to_block_meta("s1");
        assert_eq!(m3.top_status().map(|s| s.state.as_str()), Some("done"));
        assert!(m3.unseen);

        // Blocked/working are never suppressed by herdr.seen
        term.labels.insert("herdr.seen".into(), "4".into());
        term.status.as_mut().unwrap().state = "blocked".into();
        let m4 = term.to_block_meta("s1");
        assert_eq!(m4.top_status().map(|s| s.state.as_str()), Some("blocked"));
        assert!(!m4.unseen);
    }
}
