use crate::rex::control::ControlClient;
use crate::rex::protocol::{TicketResult, TERMINAL_CREATOR};
use crate::rex::stream::{decode_reply, encode_hello, reject_reason_text, DataReply};
use crate::rex::transport::connect_ws;
use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
#[cfg(not(feature = "mobile-ssh"))]
use std::process::Stdio;
#[cfg(not(feature = "mobile-ssh"))]
use tokio::io::AsyncWriteExt;
#[cfg(not(feature = "mobile-ssh"))]
use tokio::process::Command;
use tokio::time::{timeout, Duration};
use tokio_tungstenite::tungstenite::Message;

pub const BYTES_SUBPROTOCOL: &str = "rex.data.bytes.v1";
pub const UPLOAD_REVISION: u32 = 11;
pub const FRAME_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct UploadFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// Upload one or more files to a Rex terminal block using Rex API revision 11
/// (`com.superlogical.terminal.upload_begin` + `rex.data.bytes.v1`).
/// Rex stores the files on the terminal's machine and automatically pastes their paths into the block.
pub async fn upload_to_rex_terminal<F>(
    base_url: &str,
    session_id: &str,
    block_id: &str,
    files: &[UploadFile],
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(usize, usize),
{
    anyhow::ensure!(!files.is_empty(), "no files to upload");

    let (client, _ev_rx, _closed_rx) =
        ControlClient::connect_with_revision(base_url, None, UPLOAD_REVISION)
            .await
            .context("connect Rex upload control channel (rev 11)")?;

    let result = async {
        client
            .call("session.attach", Some(json!({ "session_id": session_id })))
            .await
            .context("attach session for upload")?;

        let batch = (files.len() > 1).then(|| uuid::Uuid::new_v4().to_string());
        let method = format!("{TERMINAL_CREATOR}.upload_begin");

        for (index, file) in files.iter().enumerate() {
            let mut args = json!({
                "ref": format!("upload:{}", uuid::Uuid::new_v4()),
                "name": file.name,
                "size": file.bytes.len(),
            });
            if let Some(ref b) = batch {
                args["batch"] = json!(b);
                args["count"] = json!(files.len());
                args["index"] = json!(index);
            }
            let res: TicketResult = client
                .call_as(
                    &method,
                    Some(json!({
                        "session_id": session_id,
                        "block_id": block_id,
                        "args": args,
                    })),
                )
                .await
                .with_context(|| format!("upload_begin for {}", file.name))?;

            send_bytes_stream(base_url, &res.ticket, &file.bytes)
                .await
                .with_context(|| format!("upload stream for {}", file.name))?;
            on_progress(index + 1, files.len());
        }
        Ok(())
    }
    .await;

    client.close();
    result
}

async fn send_bytes_stream(base_url: &str, ticket: &str, bytes: &[u8]) -> Result<()> {
    let hello = encode_hello(ticket)?;
    let ws = connect_ws(base_url, "/api/data", BYTES_SUBPROTOCOL).await?;
    let (mut sink, mut stream) = ws.split();

    sink.send(Message::Binary(hello.into()))
        .await
        .context("send upload HELLO")?;

    // Wait for WELCOME
    timeout(Duration::from_secs(15), async {
        while let Some(item) = stream.next().await {
            match item? {
                Message::Binary(data) => match decode_reply(&data) {
                    Some(DataReply::Welcome { .. }) => return Ok(()),
                    Some(DataReply::Reject { reason }) => {
                        return Err(anyhow!("upload rejected: {}", reject_reason_text(reason)));
                    }
                    None => {}
                },
                Message::Ping(d) => {
                    let _ = sink.send(Message::Pong(d)).await;
                }
                Message::Close(frame) => {
                    let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                    return Err(anyhow!(
                        "upload closed before welcome{}",
                        if reason.is_empty() { String::new() } else { format!(": {reason}") }
                    ));
                }
                _ => {}
            }
        }
        Err(anyhow!("upload stream closed before welcome"))
    })
    .await
    .map_err(|_| anyhow!("timed out waiting for upload welcome"))??;

    // Stream file content in 64 KiB binary frames
    for chunk in bytes.chunks(FRAME_BYTES) {
        sink.send(Message::Binary(chunk.to_vec().into()))
            .await
            .context("send upload chunk")?;
    }

    // Empty binary frame marks EOF
    sink.send(Message::Binary(Vec::new().into()))
        .await
        .context("send upload EOF")?;

    // Wait for server clean Close(1000)
    timeout(Duration::from_secs(60), async {
        while let Some(item) = stream.next().await {
            match item? {
                Message::Close(frame) => {
                    let code = frame.as_ref().map(|f| u16::from(f.code)).unwrap_or(1000);
                    let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                    if code == 1000 {
                        let _ = sink.close().await;
                        return Ok(());
                    }
                    return Err(anyhow!(
                        "upload closed with code {code}{}",
                        if reason.is_empty() { String::new() } else { format!(": {reason}") }
                    ));
                }
                Message::Ping(d) => {
                    let _ = sink.send(Message::Pong(d)).await;
                }
                _ => {}
            }
        }
        Ok(())
    })
    .await
    .map_err(|_| anyhow!("timed out waiting for upload confirmation"))?
}

/// Fallback for remote `ssh://` Rex servers older than API revision 11:
/// upload files directly over SSH into `~/.cache/retty/uploads/` and return their remote paths.
#[cfg(feature = "mobile-ssh")]
pub async fn upload_via_ssh_fallback(
    ssh_authority_raw: &str,
    files: &[UploadFile],
) -> Result<Vec<String>> {
    let mut remote_paths = Vec::with_capacity(files.len());
    for file in files {
        let safe_name = sanitize_upload_filename(&file.name);
        let unique = format!(
            "{}-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8],
            safe_name
        );
        let remote_cmd = format!(
            "mkdir -p \"$HOME/.cache/retty/uploads\" && f=\"$HOME/.cache/retty/uploads/{unique}\" && cat > \"$f\" && printf '%s' \"$f\""
        );
        let (exit_code, stdout, stderr) = timeout(
            Duration::from_secs(60),
            crate::ssh_russh::exec_with_stdin(ssh_authority_raw, &remote_cmd, &file.bytes),
        )
        .await
        .map_err(|_| anyhow!("ssh upload timed out"))??;
        if exit_code.unwrap_or(0) != 0 {
            let err = String::from_utf8_lossy(&stderr).trim().to_string();
            return Err(anyhow!(
                "ssh upload failed: {}",
                if err.is_empty() { format!("exit {:?}", exit_code) } else { err }
            ));
        }
        let remote_path = String::from_utf8_lossy(&stdout).trim().to_string();
        anyhow::ensure!(!remote_path.is_empty(), "empty remote path returned from ssh upload");
        remote_paths.push(remote_path);
    }
    Ok(remote_paths)
}

/// Fallback for remote `ssh://` Rex servers older than API revision 11:
/// upload files directly over SSH into `~/.cache/retty/uploads/` and return their remote paths.
#[cfg(not(feature = "mobile-ssh"))]
pub async fn upload_via_ssh_fallback(
    ssh_authority_raw: &str,
    files: &[UploadFile],
) -> Result<Vec<String>> {
    let (ssh_authority, jump_host) = crate::config::split_ssh_authority_and_jump(ssh_authority_raw);
    let target = format!("ssh://{ssh_authority}");
    let norm_jump = match jump_host {
        Some(j) => crate::config::normalize_jump_host(j).map_err(|e| anyhow!(e))?,
        None => None,
    };

    let mut remote_paths = Vec::with_capacity(files.len());
    for file in files {
        let safe_name = sanitize_upload_filename(&file.name);
        let unique = format!(
            "{}-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8],
            safe_name
        );
        let remote_cmd = format!(
            "mkdir -p \"$HOME/.cache/retty/uploads\" && f=\"$HOME/.cache/retty/uploads/{unique}\" && cat > \"$f\" && printf '%s' \"$f\""
        );

        let mut cmd = Command::new("ssh");
        cmd.args(["-T", "-o", "ConnectTimeout=10"]);
        crate::ssh::configure_ssh_auth(&mut cmd, ssh_authority_raw);
        if let Some(ref j) = norm_jump {
            cmd.arg("-J").arg(j);
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.arg("--")
            .arg(&target)
            .arg(&remote_cmd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("spawn ssh upload to {target}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(&file.bytes).await?;
            stdin.shutdown().await?;
        }
        let output = timeout(Duration::from_secs(60), child.wait_with_output())
            .await
            .map_err(|_| anyhow!("ssh upload timed out"))??;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(anyhow!(
                "ssh upload failed: {}",
                if err.is_empty() { output.status.to_string() } else { err }
            ));
        }
        let remote_path = String::from_utf8_lossy(&output.stdout).trim().to_string();
        anyhow::ensure!(!remote_path.is_empty(), "empty remote path returned from ssh upload");
        remote_paths.push(remote_path);
    }
    Ok(remote_paths)
}

pub fn sanitize_upload_filename(name: &str) -> String {
    let base = std::path::Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let mut out: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out.starts_with('.') {
        out.insert_str(0, "file");
    }
    out
}
