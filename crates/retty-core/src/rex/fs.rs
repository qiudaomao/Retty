//! Native Rex WebSocket filesystem helpers (`com.superlogical.terminal.list_dir` +
//! `com.superlogical.terminal.download_begin` over `/api/control` + `/api/data` `rex.data.bytes.v1`).
//!
//! Enables Agent Chat session discovery, transcript reading, and image previews over
//! Tailscale / LAN `ws://`, `wss://`, `http://`, and `https://` Rex servers with **zero SSH**.

use crate::rex::control::ControlClient;
use crate::rex::protocol::TERMINAL_CREATOR;
use crate::rex::stream::{decode_reply, encode_hello, reject_reason_text, DataReply};
use crate::rex::transport::connect_ws;
use crate::rex::upload::BYTES_SUBPROTOCOL;
use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::time::{timeout, Duration};
use tokio_tungstenite::tungstenite::Message;

pub const REX_FS_API_REVISION: u32 = 13;

#[derive(Clone, Debug, Deserialize)]
pub struct RexFsEntry {
    pub name: String,
    #[serde(default)]
    pub file: bool,
    #[serde(default)]
    pub size: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RexListDirResponse {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub entries: Vec<RexFsEntry>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RexDownloadBeginResponse {
    pub ticket: String,
    #[serde(default)]
    pub size: Option<u64>,
}

struct CachedRexFsConn {
    base_url: String,
    client: ControlClient,
    attached_sessions: HashSet<String>,
}

/// Pool of reusable rev-13 Rex `/api/control` connections keyed by `host_id` so repeated
/// `list_dir` and `download_begin` calls over Tailscale WebSocket avoid reconnecting each poll.
#[derive(Default)]
pub struct RexFsPool {
    conns: Mutex<HashMap<String, Arc<Mutex<CachedRexFsConn>>>>,
}

impl RexFsPool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return a pooled, attached rev-13 `/api/control` client for `(host_id, base_url, session_id)`
    /// so repeated filesystem/git/metrics probes avoid opening a fresh WebSocket per call.
    pub async fn ensure_client(
        &self,
        host_id: &str,
        base_url: &str,
        session_id: &str,
    ) -> Result<ControlClient> {
        self.ensure_conn(host_id, base_url, session_id).await
    }

    async fn ensure_conn(
        &self,
        host_id: &str,
        base_url: &str,
        session_id: &str,
    ) -> Result<ControlClient> {
        let entry = {
            let mut map = self.conns.lock().await;
            if let Some(existing) = map.get(host_id).cloned() {
                let alive = {
                    let g = existing.lock().await;
                    g.base_url == base_url && g.client.is_alive()
                };
                if alive {
                    Some(existing)
                } else {
                    map.remove(host_id);
                    None
                }
            } else {
                None
            }
        };

        let entry = match entry {
            Some(e) => e,
            None => {
                let (client, _ev_rx, _closed_rx) = timeout(
                    Duration::from_secs(8),
                    ControlClient::connect_with_revision(base_url, None, REX_FS_API_REVISION),
                )
                .await
                .map_err(|_| anyhow!("connect Rex rev-13 control timed out"))??;
                let arc = Arc::new(Mutex::new(CachedRexFsConn {
                    base_url: base_url.to_string(),
                    client,
                    attached_sessions: HashSet::new(),
                }));
                self.conns
                    .lock()
                    .await
                    .insert(host_id.to_string(), arc.clone());
                arc
            }
        };

        let mut g = entry.lock().await;
        if !g.attached_sessions.contains(session_id) {
            timeout(
                Duration::from_secs(8),
                g.client
                    .call("session.attach", Some(json!({ "session_id": session_id }))),
            )
            .await
            .map_err(|_| anyhow!("session.attach timed out"))??;
            g.attached_sessions.insert(session_id.to_string());
        }
        Ok(g.client.clone())
    }

    pub async fn list_dir(
        &self,
        host_id: &str,
        base_url: &str,
        session_id: &str,
        block_id: &str,
        path: &str,
        files: bool,
        prefix: Option<&str>,
    ) -> Result<RexListDirResponse> {
        let client = self.ensure_conn(host_id, base_url, session_id).await?;
        let method = format!("{TERMINAL_CREATOR}.list_dir");
        let mut args = json!({
            "path": path,
            "files": files,
        });
        if let Some(p) = prefix {
            args["prefix"] = json!(p);
        }
        timeout(
            Duration::from_secs(8),
            client.call_as::<RexListDirResponse>(
                &method,
                Some(json!({
                    "session_id": session_id,
                    "block_id": block_id,
                    "args": args,
                })),
            ),
        )
        .await
        .map_err(|_| anyhow!("rex list_dir timed out"))?
    }

    /// Download up to `max_bytes` from `path` on the Rex host over `/api/data` (`rex.data.bytes.v1`).
    /// When `keep_tail` is true and the file exceeds `max_bytes`, retains the trailing `max_bytes`
    /// while returning the total streamed byte count as `total_bytes`.
    #[allow(clippy::too_many_arguments)]
    pub async fn download_file(
        &self,
        host_id: &str,
        base_url: &str,
        session_id: &str,
        block_id: &str,
        path: &str,
        max_bytes: usize,
        keep_tail: bool,
        skip_if_size_eq: Option<u64>,
    ) -> Result<(u64, bool, Vec<u8>)> {
        let client = self.ensure_conn(host_id, base_url, session_id).await?;
        let method = format!("{TERMINAL_CREATOR}.download_begin");
        let res: RexDownloadBeginResponse = timeout(
            Duration::from_secs(8),
            client.call_as(
                &method,
                Some(json!({
                    "session_id": session_id,
                    "block_id": block_id,
                    "args": {
                        "ref": format!("download:{}", uuid::Uuid::new_v4()),
                        "path": path,
                    },
                })),
            ),
        )
        .await
        .map_err(|_| anyhow!("rex download_begin timed out"))??;

        if let (Some(want_skip), Some(reported)) = (skip_if_size_eq, res.size) {
            if reported == want_skip {
                return Ok((reported, false, Vec::new()));
            }
        }

        let hello = encode_hello(&res.ticket)?;
        let ws = timeout(
            Duration::from_secs(8),
            connect_ws(base_url, "/api/data", BYTES_SUBPROTOCOL),
        )
        .await
        .map_err(|_| anyhow!("rex download ws connect timed out"))??;
        let (mut sink, mut stream) = ws.split();
        sink.send(Message::Binary(hello.into()))
            .await
            .context("send download HELLO")?;

        let expected_bytes = res.size.unwrap_or(0).max(max_bytes as u64);
        let stream_timeout = if max_bytes > 4 * 1024 * 1024 {
            Duration::from_secs(60)
        } else if max_bytes > 256 * 1024 && expected_bytes > 16 * 1024 * 1024 {
            Duration::from_secs(45)
        } else if max_bytes > 256 * 1024 && expected_bytes > 4 * 1024 * 1024 {
            Duration::from_secs(25)
        } else {
            Duration::from_secs(15)
        };
        let (total_bytes, truncated, buf) = timeout(stream_timeout, async {
            let mut welcomed = false;
            let mut total: u64 = 0;
            let mut truncated = false;
            let mut out: Vec<u8> = Vec::new();
            while let Some(item) = stream.next().await {
                match item? {
                    Message::Binary(data) => {
                        if !welcomed {
                            match decode_reply(&data) {
                                Some(DataReply::Welcome { .. }) => {
                                    welcomed = true;
                                    continue;
                                }
                                Some(DataReply::Reject { reason }) => {
                                    return Err(anyhow!(
                                        "download rejected: {}",
                                        reject_reason_text(reason)
                                    ));
                                }
                                None => continue,
                            }
                        }
                        if data.is_empty() {
                            break;
                        }
                        total += data.len() as u64;
                        if keep_tail {
                            out.extend_from_slice(&data);
                            if out.len() > max_bytes {
                                let excess = out.len() - max_bytes;
                                out.drain(..excess);
                                truncated = true;
                            }
                        } else {
                            let rem = max_bytes.saturating_sub(out.len());
                            if rem > 0 {
                                let take = rem.min(data.len());
                                out.extend_from_slice(&data[..take]);
                            }
                            if out.len() >= max_bytes {
                                truncated = true;
                                break;
                            }
                        }
                    }
                    Message::Ping(d) => {
                        let _ = sink.send(Message::Pong(d)).await;
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            let _ = sink.close().await;
            Ok::<(u64, bool, Vec<u8>), anyhow::Error>((total, truncated, out))
        })
        .await
        .map_err(|_| anyhow!("rex download stream timed out"))??;

        let final_size = res.size.unwrap_or(total_bytes).max(total_bytes);
        Ok((final_size, truncated, buf))
    }
}

/// Join a remote Rex directory path and child entry name cleanly for both POSIX and Windows paths.
pub fn join_rex_path(dir: &str, name: &str) -> String {
    let d = dir.trim();
    if d.is_empty() {
        return name.to_string();
    }
    let sep = if d.contains('\\') && !d.contains('/') {
        '\\'
    } else {
        '/'
    };
    if d.ends_with('/') || d.ends_with('\\') {
        format!("{d}{name}")
    } else {
        format!("{d}{sep}{name}")
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn live_local_rex_fs_list_dir_and_download() {
        let Some(sock) = crate::rex::transport::discover_local_rex_socket() else {
            eprintln!("skipping live_local_rex_fs_list_dir_and_download: no local rex socket");
            return;
        };
        let url = format!("unix://{}", sock.display());
        let (ctrl, _ev, _cl) = ControlClient::connect(&url, None)
            .await
            .expect("connect local rex control");
        let list: crate::rex::protocol::SessionList = ctrl
            .call_as("session.list", None)
            .await
            .expect("session.list");
        let Some(sess) = list.sessions.first() else {
            eprintln!("skipping live_local_rex_fs_list_dir_and_download: no rex sessions");
            return;
        };
        let attach: crate::rex::protocol::AttachResult = ctrl
            .call_as(
                "session.attach",
                Some(json!({ "session_id": sess.session_id })),
            )
            .await
            .expect("session.attach");
        let Some(block_id) = attach
            .view
            .windows
            .iter()
            .flat_map(|w| w.terminal_blocks())
            .next()
            .map(|b| b.block_id.clone())
        else {
            eprintln!("skipping live_local_rex_fs_list_dir_and_download: no terminal blocks");
            return;
        };

        let pool = RexFsPool::new();
        let listed = pool
            .list_dir("local", &url, &sess.session_id, &block_id, "~", true, None)
            .await;
        assert!(listed.is_ok(), "rex list_dir(~) failed: {:?}", listed.err());
        let resp = listed.unwrap();
        eprintln!(
            "rex list_dir(~) -> status={} path={} entries={}",
            resp.status,
            resp.path,
            resp.entries.len()
        );
        assert_eq!(resp.status, "ok");
        assert!(!resp.path.is_empty());
        assert!(!resp.entries.is_empty());

        // Also test downloading a regular file from ~ (preferring one with known small size or any file).
        let candidate = resp
            .entries
            .iter()
            .find(|e| e.file && e.size.is_some_and(|s| s > 0 && s < 256 * 1024))
            .or_else(|| resp.entries.iter().find(|e| e.file && !e.name.starts_with('.')));
        if let Some(file_entry) = candidate {
            let file_path = join_rex_path(&resp.path, &file_entry.name);
            let dl = pool
                .download_file(
                    "local",
                    &url,
                    &sess.session_id,
                    &block_id,
                    &file_path,
                    64 * 1024,
                    true,
                    None,
                )
                .await;
            assert!(
                dl.is_ok(),
                "rex download_file({}) failed: {:?}",
                file_path,
                dl.err()
            );
            let (total_size, truncated, bytes) = dl.unwrap();
            eprintln!(
                "rex download_file({}) -> total_size={} truncated={} len={}",
                file_path,
                total_size,
                truncated,
                bytes.len()
            );
            assert!(total_size >= bytes.len() as u64);

            // Second call with matching size should fast-path with empty bytes when Rex reported size.
            if total_size > 0 {
                let (size2, trunc2, bytes2) = pool
                    .download_file(
                        "local",
                        &url,
                        &sess.session_id,
                        &block_id,
                        &file_path,
                        64 * 1024,
                        true,
                        Some(total_size),
                    )
                    .await
                    .expect("second download_file");
                eprintln!(
                    "rex download_file skip_eq -> size2={} trunc2={} len2={}",
                    size2,
                    trunc2,
                    bytes2.len()
                );
                assert_eq!(size2, total_size);
                assert!(!trunc2);
            }
        }
    }
}
