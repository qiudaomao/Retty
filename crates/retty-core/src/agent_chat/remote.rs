//! Host-side discovery and incremental JSONL tailing across all Retty transports
//! (`local://`, `herdr-core` `machine.exec`, and `ssh://` via `russh` / OpenSSH).

use crate::agent_chat::model::{
    AgentConversationSnapshot, AgentKind, AgentSessionCandidate,
};
use crate::agent_chat::parser::parse_transcript;
use crate::state::host::Backend;
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const MAX_INITIAL_BYTES: usize = 1_500_000;
const MAX_CHUNK_BYTES: usize = 2_000_000;
const MAX_CACHED_BUFFER_BYTES: usize = 4_000_000;

/// In-memory incremental tail cache keyed by `(host_id, session_path)`.
#[derive(Default)]
pub struct TranscriptTailCache {
    entries: Mutex<HashMap<(String, String), CachedTranscript>>,
}

#[derive(Clone, Default)]
struct CachedTranscript {
    byte_offset: u64,
    buffer: String,
}

impl TranscriptTailCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear_for_host(&self, host_id: &str) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.retain(|(h, _), _| h != host_id);
        }
    }

    pub fn reset_path(&self, host_id: &str, session_path: &str) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.remove(&(host_id.to_string(), session_path.to_string()));
        }
    }
}

/// Discover Claude Code, Codex, and Antigravity (`agy`) transcript sessions on `host_id`,
/// disambiguating multiple concurrent sessions in the same directory using exact CWD,
/// pane title, and live terminal screen fingerprints.
///
/// Transport dispatch:
/// - **Local desktop (macOS / Windows / Linux):** Pure-Rust `std::fs` scan (zero shell or Python dependency).
/// - **Remote Windows (`RemoteOs::Windows`):** PowerShell `-EncodedCommand` over SSH / `herdr-core`.
/// - **Remote POSIX (Linux / macOS):** `sh` + `python3`/`python` over SSH / `herdr-core`.
pub async fn discover_host_sessions(
    backend: &Arc<Backend>,
    host_id: &str,
    cwd: Option<&str>,
    agent_hint: AgentKind,
    pane_title: Option<&str>,
    screen_fingerprints: &[String],
) -> Result<Vec<AgentSessionCandidate>> {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    if backend.is_local_host(host_id) {
        let cwd_owned = cwd.map(String::from);
        let title_owned = pane_title.map(String::from);
        let fps = screen_fingerprints.to_vec();
        return tokio::task::spawn_blocking(move || {
            let Some(home) = dirs::home_dir() else {
                return Ok(Vec::new());
            };
            Ok(discover_local_sessions_in_home(
                &home,
                cwd_owned.as_deref(),
                agent_hint,
                title_owned.as_deref(),
                &fps,
            ))
        })
        .await
        .map_err(|e| anyhow!("Local session discovery task failed: {e}"))?;
    }

    let is_windows_remote = backend.host_remote_os(host_id) == crate::shells::RemoteOs::Windows
        || cwd.is_some_and(looks_like_windows_path);
    if is_windows_remote {
        return discover_remote_windows_sessions(
            backend,
            host_id,
            cwd,
            agent_hint,
            pane_title,
            screen_fingerprints,
        )
        .await;
    }

    let cwd_arg = cwd.unwrap_or("");
    let hint_arg = match agent_hint {
        AgentKind::Unknown => "",
        other => other.as_str(),
    };
    let title_arg = pane_title.unwrap_or("");
    let fp_json = serde_json::to_string(screen_fingerprints).unwrap_or_else(|_| "[]".to_string());
    let (code, stdout) = backend
        .exec_host_shell(
            host_id,
            DISCOVER_SESSIONS_SH,
            &[cwd_arg, hint_arg, title_arg, &fp_json],
            12,
            512 * 1024,
        )
        .await?;
    if code != 0 && stdout.is_empty() {
        return Err(anyhow!("Session discovery failed on host (exit {code})"));
    }
    let text = String::from_utf8_lossy(&stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let list: Vec<AgentSessionCandidate> =
        serde_json::from_str(trimmed).with_context(|| {
            let preview: String = trimmed.chars().take(200).collect();
            format!("Failed to parse discovered sessions JSON: {preview}")
        })?;
    Ok(list)
}

#[derive(Deserialize)]
struct TailResponse {
    file_bytes: u64,
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    data_b64: String,
}

/// Incrementally tail `session_path` on `host_id` and parse into a normalized conversation snapshot.
pub async fn fetch_transcript_snapshot(
    backend: &Arc<Backend>,
    cache: &TranscriptTailCache,
    host_id: &str,
    session_id: &str,
    session_path: &str,
    agent: AgentKind,
    fallback_title: &str,
    is_working: bool,
    force_reload: bool,
) -> Result<AgentConversationSnapshot> {
    let key = (host_id.to_string(), session_path.to_string());
    let prev_offset = if force_reload {
        cache.reset_path(host_id, session_path);
        0
    } else {
        cache
            .entries
            .lock()
            .ok()
            .and_then(|g| g.get(&key).map(|c| c.byte_offset))
            .unwrap_or(0)
    };

    let (file_bytes, reset, chunk_text) = {
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        let local_result = if backend.is_local_host(host_id) {
            let path_owned = session_path.to_string();
            Some(
                tokio::task::spawn_blocking(move || {
                    tail_local_file(&path_owned, prev_offset, MAX_INITIAL_BYTES, MAX_CHUNK_BYTES)
                })
                .await
                .map_err(|e| anyhow!("Local transcript tail task failed: {e}"))??,
            )
        } else {
            None
        };
        #[cfg(any(target_os = "ios", target_os = "android"))]
        let local_result: Option<(u64, bool, String)> = None;

        if let Some(res) = local_result {
            res
        } else if backend.host_remote_os(host_id) == crate::shells::RemoteOs::Windows
            || looks_like_windows_path(session_path)
        {
            tail_remote_windows_file(
                backend,
                host_id,
                session_path,
                prev_offset,
                MAX_INITIAL_BYTES,
                MAX_CHUNK_BYTES,
            )
            .await?
        } else {
            let offset_str = prev_offset.to_string();
            let max_init_str = MAX_INITIAL_BYTES.to_string();
            let max_chunk_str = MAX_CHUNK_BYTES.to_string();

            let (code, stdout) = backend
                .exec_host_shell(
                    host_id,
                    TAIL_TRANSCRIPT_SH,
                    &[session_path, &offset_str, &max_init_str, &max_chunk_str],
                    12,
                    MAX_CHUNK_BYTES * 2,
                )
                .await?;
            if code != 0 {
                return Err(anyhow!(
                    "Transcript read failed (exit {code}) for {session_path}"
                ));
            }

            let resp: TailResponse = serde_json::from_slice(&stdout)
                .context("Failed to decode transcript tail response")?;

            let chunk = if resp.data_b64.is_empty() {
                String::new()
            } else {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(resp.data_b64.trim())
                    .context("Failed to decode base64 transcript chunk")?;
                String::from_utf8_lossy(&bytes).into_owned()
            };
            (resp.file_bytes, resp.reset, chunk)
        }
    };

    let full_text = {
        let mut guard = cache
            .entries
            .lock()
            .map_err(|_| anyhow!("Transcript cache lock poisoned"))?;
        let entry = guard.entry(key).or_default();
        if reset || prev_offset == 0 {
            entry.buffer = chunk_text;
        } else if !chunk_text.is_empty() {
            if !entry.buffer.is_empty() && !entry.buffer.ends_with('\n') {
                entry.buffer.push('\n');
            }
            entry.buffer.push_str(&chunk_text);
            // Keep memory bounded on ultra-long sessions by trimming oldest lines cleanly
            if entry.buffer.len() > MAX_CACHED_BUFFER_BYTES {
                let trim_at = entry.buffer.len() - MAX_CACHED_BUFFER_BYTES;
                if let Some(nl) = entry.buffer[trim_at..].find('\n') {
                    entry.buffer.drain(..trim_at + nl + 1);
                }
            }
        }
        entry.byte_offset = file_bytes;
        entry.buffer.clone()
    };

    Ok(parse_transcript(
        agent,
        session_id,
        session_path,
        fallback_title,
        &full_text,
        file_bytes,
        is_working,
    ))
}

/// Downscale raw image bytes to a crisp JPEG thumbnail for fast mobile carousel rendering.
pub fn encode_thumbnail_jpeg(raw_bytes: &[u8], max_dim: u32) -> Result<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(raw_bytes).context("Unsupported image format")?;
    let max_d = max_dim.clamp(64, 1024);
    let thumb = if img.width() > max_d || img.height() > max_d {
        img.thumbnail(max_d, max_d)
    } else {
        img
    };
    let (w, h) = (thumb.width(), thumb.height());
    let rgb = thumb.to_rgb8();
    let mut out = std::io::Cursor::new(Vec::new());
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 78);
    enc.encode_image(&rgb)
        .context("Failed to encode JPEG thumbnail")?;
    Ok((out.into_inner(), w, h))
}

/// POSIX shell wrapper invoking python3 to discover Claude Code, Codex, and Antigravity (`agy`) sessions.
/// Args: `$1 = cwd`, `$2 = agent_hint` (`claude` | `codex` | `agy` | `""`), `$3 = pane_title`, `$4 = screen_fingerprints_json`.
const DISCOVER_SESSIONS_SH: &str = r##"
PY="$(command -v python3 || command -v python)"
[ -n "$PY" ] || exit 127
"$PY" - "$1" "$2" "$3" "$4" <<'PYEOF'
import glob, json, os, sqlite3, sys
from urllib.parse import unquote

cwd_in = (sys.argv[1] or "").strip() if len(sys.argv) > 1 else ""
hint = (sys.argv[2] or "").strip().lower() if len(sys.argv) > 2 else ""
pane_title_in = (sys.argv[3] or "").strip() if len(sys.argv) > 3 else ""
fp_raw = (sys.argv[4] or "[]").strip() if len(sys.argv) > 4 else "[]"
try:
    fingerprints = [
        " ".join(str(x).split()).lower()
        for x in json.loads(fp_raw)
        if isinstance(x, str) and len(x.strip()) >= 6
    ][:12]
except Exception:
    fingerprints = []

home = os.path.expanduser("~")

def norm_path(p):
    if not p:
        return ""
    p = p.strip()
    if p.startswith("file://"):
        p = unquote(p[7:])
        if p.startswith("localhost/"):
            p = "/" + p[10:]
    if p.startswith("~/"):
        p = os.path.join(home, p[2:])
    return os.path.normpath(p).rstrip("/")

target_cwd = norm_path(cwd_in)

def cwd_match_rank(cand_cwd):
    c = norm_path(cand_cwd)
    if not target_cwd or not c:
        return 0
    if c == target_cwd:
        return 2  # exact match
    if target_cwd.startswith(c + "/") or c.startswith(target_cwd + "/"):
        return 1  # ancestor / child match
    return 0

def norm_title(s):
    if not s:
        return ""
    s = s.lstrip("✳✻✽✢•·▸▶❯> ")
    return " ".join(s.split()).lower()

target_title = norm_title(pane_title_in)

def clean_title(s, limit=64):
    if not s:
        return ""
    if "<USER_REQUEST>" in s:
        s = s.split("<USER_REQUEST>", 1)[1]
        if "</USER_REQUEST>" in s:
            s = s.split("</USER_REQUEST>", 1)[0]
    for line in s.splitlines():
        t = line.strip()
        if t and not t.startswith("<"):
            return (t[:limit-1] + "…") if len(t) > limit else t
    return ""

def extract_tail_plain_text(path, max_bytes=65536):
    """Read the tail of a JSONL transcript and decode JSON strings to plain normalized text
    so CJK characters, escaped quotes, and newlines match live terminal screen fingerprints."""
    try:
        sz = os.path.getsize(path)
        with open(path, "rb") as fh:
            if sz > max_bytes:
                fh.seek(sz - max_bytes)
                raw = fh.read(max_bytes)
                nl = raw.find(b"\n")
                if nl != -1:
                    raw = raw[nl + 1:]
            else:
                raw = fh.read()
        text = raw.decode("utf-8", errors="replace")
        chunks = []
        for line in text.splitlines():
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                obj = json.loads(line)
            except Exception:
                continue
            # Collect human-visible strings recursively (depth-limited)
            stack = [(obj, 0)]
            while stack:
                cur, depth = stack.pop()
                if depth > 4:
                    continue
                if isinstance(cur, str):
                    if 4 <= len(cur) <= 12000:
                        chunks.append(cur)
                elif isinstance(cur, dict):
                    for k, v in cur.items():
                        if k in ("encrypted_content", "signature", "raw_summary"):
                            continue
                        stack.append((v, depth + 1))
                elif isinstance(cur, list):
                    for item in cur[:30]:
                        stack.append((item, depth + 1))
        return " ".join(" ".join(chunks).split()).lower()
    except Exception:
        return ""

results = []
seen_paths = set()

# 1. Claude Code (~/.claude/projects/*/*.jsonl)
if not hint or hint == "claude":
    cfiles = glob.glob(os.path.join(home, ".claude", "projects", "*", "*.jsonl"))
    cfiles.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
    for f in cfiles[:40]:
        try:
            st = os.stat(f)
            if st.st_size == 0:
                continue
            title = ""
            fcwd = ""
            with open(f, "r", encoding="utf-8", errors="replace") as fh:
                for i, line in enumerate(fh):
                    if i > 60:
                        break
                    line = line.strip()
                    if not line.startswith("{"):
                        continue
                    try:
                        o = json.loads(line)
                    except Exception:
                        continue
                    if not fcwd and isinstance(o.get("cwd"), str) and o["cwd"]:
                        fcwd = o["cwd"]
                    t = o.get("type")
                    if t == "ai-title" and isinstance(o.get("aiTitle"), str) and o["aiTitle"].strip():
                        title = o["aiTitle"].strip()
                    elif t == "user" and not title and not o.get("isMeta") and not o.get("isSidechain"):
                        msg = o.get("message") or {}
                        c = msg.get("content")
                        if isinstance(c, str):
                            title = clean_title(c)
                        elif isinstance(c, list):
                            for b in c:
                                if isinstance(b, dict) and b.get("type") == "text":
                                    title = clean_title(b.get("text", ""))
                                    if title:
                                        break
            rank = cwd_match_rank(fcwd)
            if rank == 0 and target_cwd:
                enc = target_cwd.replace("/", "-").replace("_", "-").replace(".", "-")
                parent = os.path.basename(os.path.dirname(f))
                if parent == enc or parent == target_cwd.replace("/", "-"):
                    rank = 2
            sid = os.path.splitext(os.path.basename(f))[0]
            seen_paths.add(f)
            results.append({
                "id": sid,
                "agent": "claude",
                "path": f,
                "title": title or "Claude Code",
                "cwd": fcwd or None,
                "modified_ms": int(st.st_mtime * 1000),
                "file_bytes": st.st_size,
                "cwd_match": rank > 0,
                "_cwd_rank": rank,
            })
        except Exception:
            continue

# 2. Codex (~/.codex/sessions/*/*/*/*.jsonl)
if not hint or hint == "codex":
    xfiles = glob.glob(os.path.join(home, ".codex", "sessions", "*", "*", "*", "*.jsonl"))
    xfiles.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
    for f in xfiles[:35]:
        try:
            st = os.stat(f)
            if st.st_size == 0:
                continue
            title = ""
            fcwd = ""
            sid = os.path.splitext(os.path.basename(f))[0]
            with open(f, "r", encoding="utf-8", errors="replace") as fh:
                for i, line in enumerate(fh):
                    if i > 80:
                        break
                    line = line.strip()
                    if not line.startswith("{"):
                        continue
                    try:
                        o = json.loads(line)
                    except Exception:
                        continue
                    t = o.get("type")
                    p = o.get("payload") if isinstance(o.get("payload"), dict) else {}
                    if t == "session_meta":
                        if not fcwd and isinstance(p.get("cwd"), str):
                            fcwd = p["cwd"]
                        if isinstance(p.get("id"), str) and p["id"]:
                            sid = p["id"]
                    elif t == "event_msg" and p.get("type") == "user_message" and not title:
                        title = clean_title(p.get("message") or p.get("text") or "")
                    elif t == "response_item" and p.get("type") == "message" and p.get("role") == "user" and not title:
                        c = p.get("content")
                        if isinstance(c, list):
                            for b in c:
                                if isinstance(b, dict) and b.get("type") in ("input_text", "text"):
                                    cand = clean_title(b.get("text", ""))
                                    if cand and not cand.startswith("# AGENTS.md"):
                                        title = cand
                                        break
                    elif t == "message" and o.get("role") == "user" and not title:
                        c = o.get("content")
                        if isinstance(c, list):
                            for b in c:
                                if isinstance(b, dict) and isinstance(b.get("text"), str):
                                    cand = clean_title(b["text"])
                                    if cand:
                                        title = cand
                                        break
            rank = cwd_match_rank(fcwd)
            seen_paths.add(f)
            results.append({
                "id": sid,
                "agent": "codex",
                "path": f,
                "title": title or "Codex",
                "cwd": fcwd or None,
                "modified_ms": int(st.st_mtime * 1000),
                "file_bytes": st.st_size,
                "cwd_match": rank > 0,
                "_cwd_rank": rank,
            })
        except Exception:
            continue

# 3. Antigravity CLI (agy)
if not hint or hint == "agy":
    agy_roots = [
        os.path.join(home, ".gemini", "antigravity-cli"),
        os.path.join(home, ".gemini", "antigravity"),
    ]
    meta_by_id = {}
    for root in agy_roots:
        db = os.path.join(root, "conversation_summaries.db")
        if not os.path.isfile(db):
            continue
        try:
            con = sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=2.0)
            cur = con.cursor()
            rows = cur.execute(
                "SELECT conversation_id, title, workspace_uris, parent_conversation_id "
                "FROM conversation_summaries ORDER BY last_modified_time DESC LIMIT 80"
            ).fetchall()
            con.close()
            for cid, t, uris_raw, parent in rows:
                if parent:
                    continue
                ws_list = []
                if isinstance(uris_raw, str) and uris_raw.strip().startswith("["):
                    try:
                        ws_list = json.loads(uris_raw)
                    except Exception:
                        pass
                meta_by_id[cid] = (t or "", ws_list)
        except Exception:
            pass

    afiles = []
    for root in agy_roots:
        afiles.extend(glob.glob(os.path.join(root, "brain", "*", ".system_generated", "logs", "transcript.jsonl")))
    afiles.sort(key=lambda p: os.path.getmtime(p) if os.path.exists(p) else 0, reverse=True)
    for f in afiles[:40]:
        if f in seen_paths:
            continue
        try:
            st = os.stat(f)
            if st.st_size == 0:
                continue
            brain_dir = os.path.dirname(os.path.dirname(os.path.dirname(f)))
            cid = os.path.basename(brain_dir)
            title, ws_list = meta_by_id.get(cid, ("", []))
            fcwd = ""
            best_rank = 0
            for u in ws_list:
                nu = norm_path(u)
                if not fcwd and nu:
                    fcwd = nu
                r = cwd_match_rank(nu)
                if r > best_rank:
                    best_rank = r
                    fcwd = nu
            if not title:
                with open(f, "r", encoding="utf-8", errors="replace") as fh:
                    for i, line in enumerate(fh):
                        if i > 20:
                            break
                        try:
                            o = json.loads(line)
                        except Exception:
                            continue
                        if o.get("type") == "USER_INPUT":
                            title = clean_title(o.get("content", ""))
                            if title:
                                break
            seen_paths.add(f)
            results.append({
                "id": cid,
                "agent": "agy",
                "path": f,
                "title": title or "Antigravity",
                "cwd": fcwd or None,
                "modified_ms": int(st.st_mtime * 1000),
                "file_bytes": st.st_size,
                "cwd_match": best_rank > 0,
                "_cwd_rank": best_rank,
            })
        except Exception:
            continue

# Pre-sort by (agent match, cwd_rank, mtime) so we inspect the most plausible 18 candidates
# against the pane's live terminal screen fingerprints + title.
results.sort(
    key=lambda r: (
        1 if (hint and r["agent"] == hint) else 0,
        r["_cwd_rank"],
        r["modified_ms"],
    ),
    reverse=True,
)

for idx, r in enumerate(results):
    score = 0
    if hint and r["agent"] == hint:
        score += 120
    if r["_cwd_rank"] == 2:
        score += 90
    elif r["_cwd_rank"] == 1:
        score += 30

    cand_title = norm_title(r["title"])
    if target_title and len(target_title) >= 4 and cand_title and len(cand_title) >= 4:
        if target_title == cand_title:
            score += 350
        elif target_title in cand_title or cand_title in target_title:
            score += 220

    # Score live terminal screen fingerprint overlap on top 18 plausible candidates
    if fingerprints and idx < 18:
        tail_text = extract_tail_plain_text(r["path"])
        if tail_text:
            hits = 0
            for fp in fingerprints:
                if fp in tail_text:
                    hits += 1
            if hits > 0:
                score += hits * 200
    r["_score"] = score

results.sort(key=lambda r: (r["_score"], r["modified_ms"]), reverse=True)

clean_out = []
for r in results[:15]:
    r.pop("_cwd_rank", None)
    r.pop("_score", None)
    clean_out.append(r)

print(json.dumps(clean_out, ensure_ascii=False))
PYEOF
"##;

/// Incremental line-aligned JSONL reader using Python 3.
/// Args: `$1 = path`, `$2 = byte_offset`, `$3 = max_initial_bytes`, `$4 = max_chunk_bytes`.
const TAIL_TRANSCRIPT_SH: &str = r##"
PY="$(command -v python3 || command -v python)"
[ -n "$PY" ] || exit 127
"$PY" - "$1" "$2" "$3" "$4" <<'PYEOF'
import base64, json, os, sys

path = os.path.expanduser(sys.argv[1])
offset = int(sys.argv[2])
max_init = int(sys.argv[3])
max_chunk = int(sys.argv[4])

if not os.path.isfile(path):
    sys.exit(2)

size = os.path.getsize(path)
reset = False
if offset > size:
    offset = 0
    reset = True

if offset == 0 and size > max_init:
    offset = size - max_init
    reset = True
    align_next_nl = True
else:
    align_next_nl = False

if offset >= size:
    print(json.dumps({"file_bytes": size, "reset": reset, "data_b64": ""}))
    sys.exit(0)

to_read = min(size - offset, max_chunk)
with open(path, "rb") as fh:
    fh.seek(offset)
    data = fh.read(to_read)

if align_next_nl:
    nl = data.find(b"\n")
    if nl != -1:
        offset += nl + 1
        data = data[nl + 1:]

# Avoid returning a torn trailing line while the agent is mid-flush
last_nl = data.rfind(b"\n")
if last_nl != -1:
    usable = data[:last_nl + 1]
    new_offset = offset + last_nl + 1
else:
    # Single line without trailing newline: only accept if it parses as complete JSON
    try:
        json.loads(data.decode("utf-8"))
        usable = data
        new_offset = offset + len(data)
    except Exception:
        usable = b""
        new_offset = offset

print(json.dumps({
    "file_bytes": new_offset,
    "reset": reset,
    "data_b64": base64.b64encode(usable).decode("ascii"),
}))
PYEOF
"##;

// ============================================================================
// Pure-Rust Cross-Platform Local Discovery & Tailing (Windows / Linux / macOS)
// ============================================================================

fn looks_like_windows_path(p: &str) -> bool {
    let b = p.trim().as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || p.trim().starts_with(r"\\")
}

fn normalize_path_for_compare(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    // Strip Windows extended-length prefix \\?\ -> //?/
    if let Some(rest) = s.strip_prefix("//?/") {
        s = rest.to_string();
    }
    while s.len() > 1 && s.ends_with('/') {
        // Keep drive root "c:/" intact
        if s.len() == 3 && s.as_bytes()[1] == b':' {
            break;
        }
        s.pop();
    }
    if cfg!(windows) || looks_like_windows_path(raw) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn cwd_match_rank(cand_cwd: Option<&str>, target_cwd: &str) -> i32 {
    if target_cwd.is_empty() {
        return 0;
    }
    let Some(c_raw) = cand_cwd.filter(|s| !s.trim().is_empty()) else {
        return 0;
    };
    let c = normalize_path_for_compare(c_raw);
    let t = normalize_path_for_compare(target_cwd);
    if c == t {
        2
    } else if c.starts_with(&format!("{t}/")) || t.starts_with(&format!("{c}/")) {
        1
    } else {
        0
    }
}

fn mtime_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_head_lines(path: &std::path::Path, max_bytes: usize) -> Vec<String> {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut buf = vec![0u8; max_bytes];
    let n = f.read(&mut buf).unwrap_or(0);
    buf.truncate(n);
    String::from_utf8_lossy(&buf)
        .lines()
        .map(String::from)
        .collect()
}

fn read_tail_decoded_text(path: &std::path::Path, max_bytes: usize) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return String::new();
    };
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = size.saturating_sub(max_bytes as u64);
    let _ = f.seek(SeekFrom::Start(start));
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    let raw = String::from_utf8_lossy(&buf);
    let mut pieces = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if !t.starts_with('{') {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(t) {
            collect_json_strings(&v, &mut pieces, 0);
        }
    }
    pieces.join("\n").to_ascii_lowercase()
}

fn collect_json_strings(v: &serde_json::Value, out: &mut Vec<String>, depth: usize) {
    if depth > 6 || out.len() > 2000 {
        return;
    }
    match v {
        serde_json::Value::String(s) => {
            if s.len() >= 4 {
                out.push(s.clone());
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                collect_json_strings(item, out, depth + 1);
            }
        }
        serde_json::Value::Object(map) => {
            for val in map.values() {
                collect_json_strings(val, out, depth + 1);
            }
        }
        _ => {}
    }
}

fn first_line_clean(s: &str, max_chars: usize) -> String {
    let line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .trim();
    line.chars().take(max_chars).collect()
}

/// Pure-Rust local session discovery across Windows, Linux, and macOS (zero shell / Python dependency).
pub(crate) fn discover_local_sessions_in_home(
    home: &std::path::Path,
    cwd: Option<&str>,
    agent_hint: AgentKind,
    pane_title: Option<&str>,
    screen_fingerprints: &[String],
) -> Vec<AgentSessionCandidate> {
    let target_cwd = cwd.unwrap_or("").trim();
    let title_low = pane_title.unwrap_or("").trim().to_ascii_lowercase();
    let fps_low: Vec<String> = screen_fingerprints
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.chars().count() >= 6)
        .take(12)
        .collect();

    struct Scored {
        cand: AgentSessionCandidate,
        cwd_rank: i32,
        score: i64,
    }
    let mut found: Vec<Scored> = Vec::new();

    // 1. Claude Code: <home>/.claude/projects/*/*.jsonl
    let claude_root = home.join(".claude").join("projects");
    if let Ok(proj_dirs) = std::fs::read_dir(&claude_root) {
        let mut files: Vec<(u64, u64, std::path::PathBuf)> = Vec::new();
        for dir in proj_dirs.flatten() {
            if let Ok(entries) = std::fs::read_dir(dir.path()) {
                for ent in entries.flatten() {
                    let p = ent.path();
                    if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                        if let Ok(meta) = ent.metadata() {
                            if meta.is_file() && meta.len() > 0 {
                                files.push((mtime_ms(&meta), meta.len(), p));
                            }
                        }
                    }
                }
            }
        }
        files.sort_by(|a, b| b.0.cmp(&a.0));
        for (mod_ms, bytes, p) in files.into_iter().take(40) {
            let mut cand_cwd: Option<String> = None;
            let mut title = String::new();
            for line in read_head_lines(&p, 65_536) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                    continue;
                };
                if cand_cwd.is_none() {
                    if let Some(c) = v.get("cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        cand_cwd = Some(c.to_string());
                    }
                }
                if v.get("type").and_then(|x| x.as_str()) == Some("ai-title") {
                    if let Some(t) = v.get("aiTitle").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()) {
                        title = first_line_clean(t, 64);
                    }
                } else if title.is_empty() && v.get("type").and_then(|x| x.as_str()) == Some("user") {
                    if let Some(s) = v.pointer("/message/content").and_then(|x| x.as_str()) {
                        let clean = first_line_clean(s, 64);
                        if !clean.is_empty() && !clean.starts_with('<') {
                            title = clean;
                        }
                    }
                }
            }
            let id = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("claude")
                .to_string();
            let cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
            found.push(Scored {
                cand: AgentSessionCandidate {
                    id,
                    agent: AgentKind::Claude,
                    path: p.to_string_lossy().into_owned(),
                    title: if title.is_empty() { "Claude Code".into() } else { title },
                    cwd: cand_cwd,
                    modified_ms: mod_ms,
                    file_bytes: bytes,
                    cwd_match: cwd_rank > 0,
                },
                cwd_rank,
                score: 0,
            });
        }
    }

    // 2. Codex: <home>/.codex/sessions/*/*/*/*.jsonl (recursive walk up to depth 4)
    let codex_root = home.join(".codex").join("sessions");
    if codex_root.is_dir() {
        let mut files: Vec<(u64, u64, std::path::PathBuf)> = Vec::new();
        let mut stack = vec![(codex_root, 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 4 {
                continue;
            }
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for ent in entries.flatten() {
                    let p = ent.path();
                    if let Ok(meta) = ent.metadata() {
                        if meta.is_dir() {
                            stack.push((p, depth + 1));
                        } else if meta.is_file()
                            && meta.len() > 0
                            && p.extension().and_then(|e| e.to_str()) == Some("jsonl")
                        {
                            files.push((mtime_ms(&meta), meta.len(), p));
                        }
                    }
                }
            }
        }
        files.sort_by(|a, b| b.0.cmp(&a.0));
        for (mod_ms, bytes, p) in files.into_iter().take(40) {
            let mut cand_cwd: Option<String> = None;
            let mut title = String::new();
            let mut sid = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("codex")
                .to_string();
            for line in read_head_lines(&p, 65_536) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                    continue;
                };
                let rtype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
                if rtype == "session_meta" {
                    if let Some(c) = v.pointer("/payload/cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        cand_cwd = Some(c.to_string());
                    }
                    if let Some(id) = v.pointer("/payload/id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        sid = id.to_string();
                    }
                } else if rtype == "turn_context" && cand_cwd.is_none() {
                    if let Some(c) = v.pointer("/payload/cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                        cand_cwd = Some(c.to_string());
                    }
                } else if rtype == "event_msg"
                    && title.is_empty()
                    && v.pointer("/payload/type").and_then(|x| x.as_str()) == Some("user_message")
                {
                    if let Some(m) = v
                        .pointer("/payload/message")
                        .or_else(|| v.pointer("/payload/text"))
                        .and_then(|x| x.as_str())
                    {
                        title = first_line_clean(m, 64);
                    }
                }
            }
            let cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
            found.push(Scored {
                cand: AgentSessionCandidate {
                    id: sid,
                    agent: AgentKind::Codex,
                    path: p.to_string_lossy().into_owned(),
                    title: if title.is_empty() { "Codex".into() } else { title },
                    cwd: cand_cwd,
                    modified_ms: mod_ms,
                    file_bytes: bytes,
                    cwd_match: cwd_rank > 0,
                },
                cwd_rank,
                score: 0,
            });
        }
    }

    // 3. Antigravity CLI (`agy`): <home>/.gemini/antigravity-cli/brain/*/.system_generated/logs/transcript.jsonl
    let agy_root = home.join(".gemini").join("antigravity-cli").join("brain");
    if let Ok(conv_dirs) = std::fs::read_dir(&agy_root) {
        let mut files: Vec<(u64, u64, String, std::path::PathBuf)> = Vec::new();
        for ent in conv_dirs.flatten() {
            let conv_id = ent.file_name().to_string_lossy().into_owned();
            let p = ent
                .path()
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            if let Ok(meta) = std::fs::metadata(&p) {
                if meta.is_file() && meta.len() > 0 {
                    files.push((mtime_ms(&meta), meta.len(), conv_id, p));
                }
            }
        }
        files.sort_by(|a, b| b.0.cmp(&a.0));
        for (mod_ms, bytes, conv_id, p) in files.into_iter().take(40) {
            let mut title = String::new();
            let mut cand_cwd: Option<String> = None;
            for line in read_head_lines(&p, 65_536) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                    continue;
                };
                if title.is_empty() && v.get("type").and_then(|x| x.as_str()) == Some("USER_INPUT") {
                    if let Some(raw) = v.get("content").and_then(|x| x.as_str()) {
                        let body = if let Some(start) = raw.find("<USER_REQUEST>") {
                            let after = &raw[start + "<USER_REQUEST>".len()..];
                            after.split("</USER_REQUEST>").next().unwrap_or(after)
                        } else {
                            raw
                        };
                        title = first_line_clean(body, 64);
                    }
                }
                if cand_cwd.is_none() {
                    if let Some(raw) = v.get("content").and_then(|x| x.as_str()) {
                        for marker in ["Command Working Directory:", "Active Workspaces:"] {
                            if let Some(pos) = raw.find(marker) {
                                let after = &raw[pos + marker.len()..];
                                for l in after.lines().take(3) {
                                    let t = l.trim().trim_start_matches('-').trim();
                                    if t.starts_with('/') || looks_like_windows_path(t) {
                                        cand_cwd = Some(t.to_string());
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let cwd_rank = cwd_match_rank(cand_cwd.as_deref(), target_cwd);
            found.push(Scored {
                cand: AgentSessionCandidate {
                    id: conv_id,
                    agent: AgentKind::Agy,
                    path: p.to_string_lossy().into_owned(),
                    title: if title.is_empty() {
                        "Antigravity".into()
                    } else {
                        title
                    },
                    cwd: cand_cwd,
                    modified_ms: mod_ms,
                    file_bytes: bytes,
                    cwd_match: cwd_rank > 0,
                },
                cwd_rank,
                score: 0,
            });
        }
    }

    // Score & rank (agent hint + CWD + pane title + live VT screen fingerprints)
    for item in &mut found {
        let mut score = 0i64;
        if agent_hint != AgentKind::Unknown && item.cand.agent == agent_hint {
            score += 400;
        }
        score += match item.cwd_rank {
            2 => 260,
            1 => 110,
            _ => 0,
        };
        if !title_low.is_empty() {
            let ct = item.cand.title.to_ascii_lowercase();
            if ct.len() >= 4 && (title_low.contains(&ct) || ct.contains(&title_low)) {
                score += 180;
            }
        }
        item.score = score;
    }

    // Only read JSONL tails for top candidates when fingerprints are available
    if !fps_low.is_empty() {
        found.sort_by(|a, b| (b.score, b.cand.modified_ms).cmp(&(a.score, a.cand.modified_ms)));
        for item in found.iter_mut().take(12) {
            let tail = read_tail_decoded_text(std::path::Path::new(&item.cand.path), 160 * 1024);
            if !tail.is_empty() {
                let hits = fps_low.iter().filter(|fp| tail.contains(fp.as_str())).count() as i64;
                item.score += hits * 200;
            }
        }
    }

    found.sort_by(|a, b| (b.score, b.cand.modified_ms).cmp(&(a.score, a.cand.modified_ms)));
    found.into_iter().take(15).map(|s| s.cand).collect()
}

/// Pure-Rust line-aligned incremental JSONL file reader for local Windows / Linux / macOS hosts.
pub(crate) fn tail_local_file(
    path: &str,
    mut offset: u64,
    max_init: usize,
    max_chunk: usize,
) -> Result<(u64, bool, String)> {
    use std::io::{Read, Seek, SeekFrom};
    let expanded = if let Some(rest) = path.strip_prefix("~/") {
        dirs::home_dir()
            .map(|h| h.join(rest))
            .unwrap_or_else(|| std::path::PathBuf::from(path))
    } else {
        std::path::PathBuf::from(path)
    };
    let mut file =
        std::fs::File::open(&expanded).with_context(|| format!("Failed to open {}", expanded.display()))?;
    let size = file.metadata()?.len();

    let mut reset = false;
    if offset > size {
        offset = 0;
        reset = true;
    }

    let align_next_nl = if offset == 0 && size > max_init as u64 {
        offset = size - max_init as u64;
        reset = true;
        true
    } else {
        false
    };

    if offset >= size {
        return Ok((size, reset, String::new()));
    }

    let to_read = ((size - offset) as usize).min(max_chunk);
    file.seek(SeekFrom::Start(offset))?;
    let mut data = vec![0u8; to_read];
    let n = file.read(&mut data)?;
    data.truncate(n);

    let mut slice: &[u8] = &data;
    if align_next_nl {
        if let Some(nl) = slice.iter().position(|&b| b == b'\n') {
            offset += (nl + 1) as u64;
            slice = &slice[nl + 1..];
        }
    }

    // Avoid returning a torn trailing line while the agent is mid-flush
    let (usable, new_offset) = if let Some(last_nl) = slice.iter().rposition(|&b| b == b'\n') {
        (&slice[..=last_nl], offset + (last_nl + 1) as u64)
    } else if serde_json::from_slice::<serde_json::Value>(slice).is_ok() {
        (slice, offset + slice.len() as u64)
    } else {
        (&[][..], offset)
    };

    Ok((
        new_offset,
        reset,
        String::from_utf8_lossy(usable).into_owned(),
    ))
}

// ============================================================================
// Remote Windows PowerShell Discovery & Tailing (SSH / herdr-core -> Windows)
// ============================================================================

fn ps_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

async fn discover_remote_windows_sessions(
    backend: &Arc<Backend>,
    host_id: &str,
    cwd: Option<&str>,
    agent_hint: AgentKind,
    pane_title: Option<&str>,
    screen_fingerprints: &[String],
) -> Result<Vec<AgentSessionCandidate>> {
    let cwd_ps = ps_single_quote(cwd.unwrap_or(""));
    let hint_ps = ps_single_quote(match agent_hint {
        AgentKind::Unknown => "",
        other => other.as_str(),
    });
    let title_ps = ps_single_quote(pane_title.unwrap_or(""));
    let fp_json = serde_json::to_string(screen_fingerprints).unwrap_or_else(|_| "[]".to_string());
    let fp_ps = ps_single_quote(&fp_json);

    let script = format!(
        r#"$OutputEncoding = [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'SilentlyContinue'
$targetCwd = ({cwd_ps}).Trim().Replace('\','/').TrimEnd('/').ToLowerInvariant()
$hint = ({hint_ps}).Trim().ToLowerInvariant()
$paneTitle = ({title_ps}).Trim().ToLowerInvariant()
$fps = @()
try {{ $fps = @(ConvertFrom-Json {fp_ps} | ForEach-Object {{ $_.ToString().Trim().ToLowerInvariant() }} | Where-Object {{ $_.Length -ge 6 }} | Select-Object -First 10) }} catch {{}}
$homeDir = $env:USERPROFILE
$epoch = [DateTime]::new(1970,1,1,0,0,0,[DateTimeKind]::Utc)
$items = New-Object System.Collections.Generic.List[object]

function NormPath([string]$p) {{
  if ([string]::IsNullOrWhiteSpace($p)) {{ return '' }}
  return $p.Trim().Replace('\','/').TrimEnd('/').ToLowerInvariant()
}}
function CwdRank([string]$c) {{
  if (-not $targetCwd -or -not $c) {{ return 0 }}
  $nc = NormPath $c
  if ($nc -eq $targetCwd) {{ return 2 }}
  if ($nc.StartsWith($targetCwd + '/') -or $targetCwd.StartsWith($nc + '/')) {{ return 1 }}
  return 0
}}

# 1. Claude Code
$claudeRoot = Join-Path $homeDir '.claude\projects'
if (Test-Path $claudeRoot) {{
  Get-ChildItem -Path $claudeRoot -Filter '*.jsonl' -Recurse -File | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 30 | ForEach-Object {{
    $cwdVal = $null; $titleVal = ''
    foreach ($l in (Get-Content -LiteralPath $_.FullName -TotalCount 40 -Encoding UTF8)) {{
      if (-not $l.TrimStart().StartsWith('{{')) {{ continue }}
      try {{ $o = ConvertFrom-Json $l }} catch {{ continue }}
      if (-not $cwdVal -and $o.cwd) {{ $cwdVal = [string]$o.cwd }}
      if ($o.type -eq 'ai-title' -and $o.aiTitle) {{ $titleVal = ([string]$o.aiTitle).Trim() }}
      elseif (-not $titleVal -and $o.type -eq 'user' -and $o.message.content -is [string]) {{
        $c = ($o.message.content -split "`n" | Where-Object {{ $_.Trim() }} | Select-Object -First 1)
        if ($c -and -not $c.TrimStart().StartsWith('<')) {{ $titleVal = $c.Trim() }}
      }}
    }}
    if ($titleVal.Length -gt 64) {{ $titleVal = $titleVal.Substring(0,64) }}
    $cr = CwdRank $cwdVal
    $items.Add([pscustomobject]@{{
      id = $_.BaseName; agent = 'claude'; path = $_.FullName;
      title = if ($titleVal) {{ $titleVal }} else {{ 'Claude Code' }};
      cwd = $cwdVal; modified_ms = [int64](($_.LastWriteTimeUtc - $epoch).TotalMilliseconds);
      file_bytes = [int64]$_.Length; cwd_match = ($cr -gt 0); _cwd_rank = $cr
    }})
  }}
}}

# 2. Codex
$codexRoot = Join-Path $homeDir '.codex\sessions'
if (Test-Path $codexRoot) {{
  Get-ChildItem -Path $codexRoot -Filter '*.jsonl' -Recurse -File | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 30 | ForEach-Object {{
    $cwdVal = $null; $titleVal = ''; $sid = $_.BaseName
    foreach ($l in (Get-Content -LiteralPath $_.FullName -TotalCount 40 -Encoding UTF8)) {{
      if (-not $l.TrimStart().StartsWith('{{')) {{ continue }}
      try {{ $o = ConvertFrom-Json $l }} catch {{ continue }}
      if ($o.type -eq 'session_meta') {{
        if ($o.payload.cwd) {{ $cwdVal = [string]$o.payload.cwd }}
        if ($o.payload.id) {{ $sid = [string]$o.payload.id }}
      }} elseif ($o.type -eq 'turn_context' -and -not $cwdVal -and $o.payload.cwd) {{
        $cwdVal = [string]$o.payload.cwd
      }} elseif ($o.type -eq 'event_msg' -and -not $titleVal -and $o.payload.type -eq 'user_message') {{
        $m = if ($o.payload.message) {{ [string]$o.payload.message }} else {{ [string]$o.payload.text }}
        if ($m) {{ $titleVal = ($m -split "`n" | Where-Object {{ $_.Trim() }} | Select-Object -First 1).Trim() }}
      }}
    }}
    if ($titleVal.Length -gt 64) {{ $titleVal = $titleVal.Substring(0,64) }}
    $cr = CwdRank $cwdVal
    $items.Add([pscustomobject]@{{
      id = $sid; agent = 'codex'; path = $_.FullName;
      title = if ($titleVal) {{ $titleVal }} else {{ 'Codex' }};
      cwd = $cwdVal; modified_ms = [int64](($_.LastWriteTimeUtc - $epoch).TotalMilliseconds);
      file_bytes = [int64]$_.Length; cwd_match = ($cr -gt 0); _cwd_rank = $cr
    }})
  }}
}}

# 3. Antigravity (agy)
$agyRoot = Join-Path $homeDir '.gemini\antigravity-cli\brain'
if (Test-Path $agyRoot) {{
  Get-ChildItem -Path $agyRoot -Directory | ForEach-Object {{
    $tp = Join-Path $_.FullName '.system_generated\logs\transcript.jsonl'
    if (Test-Path $tp) {{
      $fi = Get-Item -LiteralPath $tp
      $titleVal = ''; $cwdVal = $null
      foreach ($l in (Get-Content -LiteralPath $tp -TotalCount 12 -Encoding UTF8)) {{
        if (-not $l.TrimStart().StartsWith('{{')) {{ continue }}
        try {{ $o = ConvertFrom-Json $l }} catch {{ continue }}
        if (-not $titleVal -and $o.type -eq 'USER_INPUT' -and $o.content) {{
          $raw = [string]$o.content
          if ($raw -match '(?s)<USER_REQUEST>(.*?)</USER_REQUEST>') {{ $raw = $Matches[1] }}
          $titleVal = ($raw -split "`n" | Where-Object {{ $_.Trim() }} | Select-Object -First 1).Trim()
        }}
        if (-not $cwdVal -and $o.content -and ([string]$o.content) -match 'Command Working Directory:\s*([^\r\n]+)') {{
          $cwdVal = $Matches[1].Trim()
        }}
      }}
      if ($titleVal.Length -gt 64) {{ $titleVal = $titleVal.Substring(0,64) }}
      $cr = CwdRank $cwdVal
      $items.Add([pscustomobject]@{{
        id = $_.Name; agent = 'agy'; path = $fi.FullName;
        title = if ($titleVal) {{ $titleVal }} else {{ 'Antigravity' }};
        cwd = $cwdVal; modified_ms = [int64](($fi.LastWriteTimeUtc - $epoch).TotalMilliseconds);
        file_bytes = [int64]$fi.Length; cwd_match = ($cr -gt 0); _cwd_rank = $cr
      }})
    }}
  }}
}}

$scored = foreach ($it in $items) {{
  $s = 0
  if ($hint -and $it.agent -eq $hint) {{ $s += 400 }}
  if ($it._cwd_rank -eq 2) {{ $s += 260 }} elseif ($it._cwd_rank -eq 1) {{ $s += 110 }}
  if ($paneTitle -and $it.title) {{
    $tl = $it.title.ToLowerInvariant()
    if ($tl.Length -ge 4 -and ($paneTitle.Contains($tl) -or $tl.Contains($paneTitle))) {{ $s += 180 }}
  }}
  if ($fps.Count -gt 0) {{
    $tail = (Get-Content -LiteralPath $it.path -Tail 80 -Encoding UTF8) -join "`n"
    if ($tail) {{
      $tl2 = $tail.ToLowerInvariant()
      foreach ($fp in $fps) {{ if ($tl2.Contains($fp)) {{ $s += 200 }} }}
    }}
  }}
  [pscustomobject]@{{ score = $s; item = $it }}
}}

$out = @($scored | Sort-Object @{{Expression={{$_.score}};Descending=$true}}, @{{Expression={{$_.item.modified_ms}};Descending=$true}} | Select-Object -First 15 | ForEach-Object {{
  [pscustomobject]@{{
    id = $_.item.id; agent = $_.item.agent; path = $_.item.path; title = $_.item.title;
    cwd = $_.item.cwd; modified_ms = $_.item.modified_ms; file_bytes = $_.item.file_bytes; cwd_match = $_.item.cwd_match
  }}
}})
if ($out.Count -eq 0) {{ '[]' }} else {{ ConvertTo-Json -InputObject $out -Depth 4 -Compress }}
"#
    );

    let (code, stdout) = backend
        .exec_host_powershell(host_id, &script, 14, 512 * 1024)
        .await?;
    if code != 0 && stdout.is_empty() {
        return Err(anyhow!(
            "Remote Windows session discovery failed (exit {code})"
        ));
    }
    let text = String::from_utf8_lossy(&stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let list: Vec<AgentSessionCandidate> =
        serde_json::from_str(trimmed).with_context(|| {
            let preview: String = trimmed.chars().take(200).collect();
            format!("Failed to parse Windows discovered sessions JSON: {preview}")
        })?;
    Ok(list)
}

async fn tail_remote_windows_file(
    backend: &Arc<Backend>,
    host_id: &str,
    session_path: &str,
    offset: u64,
    max_init: usize,
    max_chunk: usize,
) -> Result<(u64, bool, String)> {
    let path_ps = ps_single_quote(session_path);
    let script = format!(
        r#"$OutputEncoding = [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'Stop'
$path = {path_ps}
[int64]$offset = {offset}
[int64]$maxInit = {max_init}
[int64]$maxChunk = {max_chunk}
if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {{ exit 2 }}
$fi = Get-Item -LiteralPath $path
[int64]$size = $fi.Length
$reset = $false
if ($offset -gt $size) {{ $offset = 0; $reset = $true }}
$alignNl = $false
if ($offset -eq 0 -and $size -gt $maxInit) {{ $offset = $size - $maxInit; $reset = $true; $alignNl = $true }}
if ($offset -ge $size) {{
  ConvertTo-Json @{{ file_bytes = $size; reset = $reset; data_b64 = '' }} -Compress
  exit 0
}}
[int]$toRead = [int][Math]::Min($size - $offset, $maxChunk)
$buf = New-Object byte[] $toRead
$fs = [System.IO.File]::Open($path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
try {{
  $null = $fs.Seek($offset, [System.IO.SeekOrigin]::Begin)
  $n = $fs.Read($buf, 0, $toRead)
}} finally {{ $fs.Dispose() }}
if ($n -lt $toRead) {{
  $trimmed = New-Object byte[] $n
  [Array]::Copy($buf, 0, $trimmed, 0, $n)
  $buf = $trimmed
}}
$startIdx = 0
if ($alignNl) {{
  $nl = [Array]::IndexOf($buf, [byte]10)
  if ($nl -ge 0) {{ $startIdx = $nl + 1; $offset += $nl + 1 }}
}}
$lastNl = [Array]::LastIndexOf($buf, [byte]10)
$usableLen = 0
if ($lastNl -ge $startIdx) {{
  $usableLen = $lastNl - $startIdx + 1
  $newOffset = $offset + $usableLen
}} else {{
  $newOffset = $offset
}}
$b64 = if ($usableLen -gt 0) {{ [Convert]::ToBase64String($buf, $startIdx, $usableLen) }} else {{ '' }}
ConvertTo-Json @{{ file_bytes = $newOffset; reset = $reset; data_b64 = $b64 }} -Compress
"#
    );

    let (code, stdout) = backend
        .exec_host_powershell(host_id, &script, 14, max_chunk * 2)
        .await?;
    if code != 0 {
        return Err(anyhow!(
            "Remote Windows transcript read failed (exit {code}) for {session_path}"
        ));
    }
    let resp: TailResponse = serde_json::from_slice(&stdout)
        .context("Failed to decode Windows transcript tail response")?;
    let chunk = if resp.data_b64.is_empty() {
        String::new()
    } else {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(resp.data_b64.trim())
            .context("Failed to decode base64 Windows transcript chunk")?;
        String::from_utf8_lossy(&bytes).into_owned()
    };
    Ok((resp.file_bytes, resp.reset, chunk))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_rust_local_discovery_and_incremental_tail_work_cross_platform() {
        let base = std::env::temp_dir().join(format!(
            "retty-agent-chat-local-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let claude_dir = base.join(".claude").join("projects").join("demo");
        let agy_dir = base
            .join(".gemini")
            .join("antigravity-cli")
            .join("brain")
            .join("conv-1")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::create_dir_all(&agy_dir).unwrap();

        let claude_file = claude_dir.join("s1.jsonl");
        std::fs::write(
            &claude_file,
            "{\"type\":\"user\",\"cwd\":\"C:\\\\Users\\\\dev\\\\repo\",\"message\":{\"content\":\"Hello Windows\"}}\n",
        )
        .unwrap();
        let agy_file = agy_dir.join("transcript.jsonl");
        std::fs::write(
            &agy_file,
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Build Linux support</USER_REQUEST>\\nCommand Working Directory: /home/dev/repo\"}\n",
        )
        .unwrap();

        // Windows CWD match (case-insensitive & slash-normalized)
        let win_list = discover_local_sessions_in_home(
            &base,
            Some("c:/users/dev/repo"),
            AgentKind::Claude,
            None,
            &[],
        );
        assert_eq!(win_list.first().map(|c| c.agent), Some(AgentKind::Claude));
        assert!(win_list[0].cwd_match);

        // Linux CWD + agy hint
        let lin_list = discover_local_sessions_in_home(
            &base,
            Some("/home/dev/repo"),
            AgentKind::Agy,
            None,
            &[],
        );
        assert_eq!(lin_list.first().map(|c| c.agent), Some(AgentKind::Agy));
        assert!(lin_list[0].cwd_match);

        // Incremental tail: initial + append + truncation reset
        let (off1, reset1, chunk1) =
            tail_local_file(claude_file.to_str().unwrap(), 0, 1024, 1024).unwrap();
        assert!(!reset1);
        assert!(chunk1.contains("Hello Windows"));
        assert!(off1 > 0);

        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&claude_file).unwrap();
        writeln!(f, "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Done\"}}]}}}}").unwrap();
        let (off2, reset2, chunk2) =
            tail_local_file(claude_file.to_str().unwrap(), off1, 1024, 1024).unwrap();
        assert!(!reset2);
        assert!(chunk2.contains("Done"));
        assert!(off2 > off1);

        let _ = std::fs::remove_dir_all(&base);
    }
}
