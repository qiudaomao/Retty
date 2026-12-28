//! Lightweight host CPU and Memory utilization probes across local, SSH, `herdr-core`,
//! Windows, and direct Rex WebSocket transports.
//!
//! Designed for minimal overhead:
//! - Completely dormant when the user selects `HostMetricsStyle::Off` (`set_host_metrics_enabled(false)`).
//! - Linux hosts use `/proc/stat` tick deltas across polls (zero `sleep`, ~5ms over SSH, <0.5ms local).
//! - macOS hosts compute real Activity-Monitor-equivalent memory (`active + wired + compressor`)
//!   and live CPU load (`sysctl` + `vm_stat` + `ps`, ~30ms, zero `sleep`).

use crate::shells::RemoteOs;
use crate::state::host::Backend;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Normalized host CPU and memory telemetry shown in Retty's sidebar host header.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HostMetrics {
    /// Overall CPU utilization in `0..=100`.
    pub cpu_percent: u8,
    /// Overall memory utilization in `0..=100`.
    pub mem_percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_cores: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_used_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_avg_1m: Option<f32>,
    pub updated_at_ms: u64,
}

/// Previous Linux `/proc/stat` aggregate CPU tick snapshot for zero-sleep delta CPU calculation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTickSample {
    pub total: u64,
    pub idle: u64,
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Format a crisp detail line for hover tooltips / mobile tap toasts.
/// Example (zh): `"CPU 64% (12核) · MEM 72% (23.0 / 32.0 GB) · 负载 3.42"`
/// Example (en): `"CPU 64% (12c) · MEM 72% (23.0 / 32.0 GB) · Load 3.42"`
pub fn format_host_metrics_detail(m: &HostMetrics, is_zh: bool) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3);
    if let Some(cores) = m.cpu_cores.filter(|&c| c > 0) {
        if is_zh {
            parts.push(format!("CPU {}% ({cores}核)", m.cpu_percent));
        } else {
            parts.push(format!("CPU {}% ({cores}c)", m.cpu_percent));
        }
    } else {
        parts.push(format!("CPU {}%", m.cpu_percent));
    }

    if let (Some(used), Some(total)) = (m.mem_used_bytes, m.mem_total_bytes) {
        if total > 0 {
            let gb = 1024.0 * 1024.0 * 1024.0;
            let u_gb = (used as f64) / gb;
            let t_gb = (total as f64) / gb;
            parts.push(format!("MEM {}% ({u_gb:.1} / {t_gb:.1} GB)", m.mem_percent));
        } else {
            parts.push(format!("MEM {}%", m.mem_percent));
        }
    } else {
        parts.push(format!("MEM {}%", m.mem_percent));
    }

    if let Some(load) = m.load_avg_1m {
        if is_zh {
            parts.push(format!("负载 {load:.2}"));
        } else {
            parts.push(format!("Load {load:.2}"));
        }
    }

    parts.join(" · ")
}

/// Parse Linux `/proc/stat`, `/proc/meminfo`, and `/proc/loadavg` contents into `HostMetrics`.
pub fn parse_linux_proc_metrics(
    stat: &str,
    meminfo: &str,
    loadavg: &str,
    ncpu_hint: Option<u32>,
    prev_ticks: Option<CpuTickSample>,
) -> Option<(HostMetrics, Option<CpuTickSample>)> {
    let mut agg_sample: Option<CpuTickSample> = None;
    let mut core_lines: u32 = 0;

    for line in stat.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("cpu ") {
            let nums: Vec<u64> = rest
                .split_whitespace()
                .filter_map(|t| t.parse::<u64>().ok())
                .collect();
            if nums.len() >= 4 {
                let total: u64 = nums.iter().copied().sum();
                let idle = nums[3].saturating_add(nums.get(4).copied().unwrap_or(0));
                agg_sample = Some(CpuTickSample { total, idle });
            }
        } else if let Some(rest) = trimmed.strip_prefix("cpu") {
            if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                core_lines += 1;
            }
        }
    }

    let cpu_cores = if core_lines > 0 {
        Some(core_lines)
    } else {
        ncpu_hint.filter(|&c| c > 0)
    };

    let load_avg_1m = loadavg
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0);

    let cpu_percent = match (agg_sample, prev_ticks) {
        (Some(cur), Some(prev)) if cur.total > prev.total => {
            let d_total = cur.total.saturating_sub(prev.total);
            let d_idle = cur.idle.saturating_sub(prev.idle);
            let busy = d_total.saturating_sub(d_idle);
            (((busy as f64) / (d_total as f64)) * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8
        }
        _ => {
            if let (Some(load), Some(cores)) = (load_avg_1m, cpu_cores) {
                ((load / (cores.max(1) as f32)) * 100.0)
                    .round()
                    .clamp(0.0, 100.0) as u8
            } else {
                0
            }
        }
    };

    let mut mem_total_kb: Option<u64> = None;
    let mut mem_avail_kb: Option<u64> = None;
    let mut mem_free_kb: u64 = 0;
    let mut buffers_kb: u64 = 0;
    let mut cached_kb: u64 = 0;

    for line in meminfo.lines() {
        let trimmed = line.trim();
        let parse_kb = |prefix: &str| -> Option<u64> {
            trimmed
                .strip_prefix(prefix)?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        };
        if let Some(v) = parse_kb("MemTotal:") {
            mem_total_kb = Some(v);
        } else if let Some(v) = parse_kb("MemAvailable:") {
            mem_avail_kb = Some(v);
        } else if let Some(v) = parse_kb("MemFree:") {
            mem_free_kb = v;
        } else if let Some(v) = parse_kb("Buffers:") {
            buffers_kb = v;
        } else if let Some(v) = parse_kb("Cached:") {
            cached_kb = v;
        }
    }

    let total_kb = mem_total_kb.filter(|&v| v > 0)?;
    let avail_kb = mem_avail_kb
        .unwrap_or_else(|| mem_free_kb.saturating_add(buffers_kb).saturating_add(cached_kb))
        .min(total_kb);
    let used_kb = total_kb.saturating_sub(avail_kb);
    let mem_percent = (((used_kb as f64) / (total_kb as f64)) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8;

    Some((
        HostMetrics {
            cpu_percent,
            mem_percent,
            cpu_cores,
            mem_used_bytes: Some(used_kb.saturating_mul(1024)),
            mem_total_bytes: Some(total_kb.saturating_mul(1024)),
            load_avg_1m,
            updated_at_ms: now_epoch_ms(),
        },
        agg_sample,
    ))
}

/// Parse macOS `sysctl` + `vm_stat` + `ps -A -o %cpu=` outputs into `HostMetrics`.
/// Uses `(Pages active + Pages wired down + Pages occupied by compressor) * page_size`
/// so memory usage accurately matches macOS Activity Monitor (excluding reclaimable cache).
pub fn parse_macos_metrics(
    ncpu_raw: &str,
    memsize_raw: &str,
    loadavg_raw: &str,
    vm_stat_raw: &str,
    ps_cpu_raw: &str,
) -> Option<HostMetrics> {
    let ncpu = ncpu_raw.trim().parse::<u32>().ok().filter(|&n| n > 0)?;
    let mem_total = memsize_raw.trim().parse::<u64>().ok().filter(|&m| m > 0)?;

    let load_avg_1m = loadavg_raw
        .trim()
        .trim_matches(|c| c == '{' || c == '}' || c == ' ')
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0);

    let mut page_size: u64 = 16384;
    let mut active: u64 = 0;
    let mut wired: u64 = 0;
    let mut compressed: u64 = 0;
    let mut parsed_vm_pages = false;

    for line in vm_stat_raw.lines() {
        let trimmed = line.trim();
        if let Some(pos) = trimmed.find("page size of ") {
            let after = &trimmed[pos + "page size of ".len()..];
            if let Some(sz) = after
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&n| n >= 4096)
            {
                page_size = sz;
            }
            continue;
        }
        let parse_pages = |prefix: &str| -> Option<u64> {
            let rest = trimmed.strip_prefix(prefix)?;
            rest.trim().trim_end_matches('.').parse::<u64>().ok()
        };
        if let Some(v) = parse_pages("Pages active:") {
            active = v;
            parsed_vm_pages = true;
        } else if let Some(v) = parse_pages("Pages wired down:") {
            wired = v;
            parsed_vm_pages = true;
        } else if let Some(v) = parse_pages("Pages occupied by compressor:") {
            compressed = v;
            parsed_vm_pages = true;
        }
    }

    let mem_used = if parsed_vm_pages {
        active
            .saturating_add(wired)
            .saturating_add(compressed)
            .saturating_mul(page_size)
            .min(mem_total)
    } else {
        0
    };
    let mem_percent = (((mem_used as f64) / (mem_total as f64)) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8;

    let mut sum_cpu = 0.0_f64;
    let mut saw_ps = false;
    for line in ps_cpu_raw.lines() {
        let t = line.trim();
        if let Ok(v) = t.parse::<f64>() {
            if v.is_finite() && v >= 0.0 {
                sum_cpu += v;
                saw_ps = true;
            }
        }
    }

    let cpu_percent = if saw_ps {
        (sum_cpu / (ncpu as f64)).round().clamp(0.0, 100.0) as u8
    } else if let Some(load) = load_avg_1m {
        ((load / (ncpu as f32)) * 100.0).round().clamp(0.0, 100.0) as u8
    } else {
        0
    };

    Some(HostMetrics {
        cpu_percent,
        mem_percent,
        cpu_cores: Some(ncpu),
        mem_used_bytes: Some(mem_used),
        mem_total_bytes: Some(mem_total),
        load_avg_1m,
        updated_at_ms: now_epoch_ms(),
    })
}

/// Compact POSIX shell probe supporting both Linux (`/proc`) and macOS (`sysctl` / `vm_stat` / `ps`).
const UNIX_METRICS_SH: &str = r#"
if [ -r /proc/stat ] && [ -r /proc/meminfo ]; then
  echo "OS=linux"
  echo "NCPU=$(nproc 2>/dev/null || grep -c '^processor' /proc/cpuinfo 2>/dev/null || echo 0)"
  echo "---STAT---"
  head -n 65 /proc/stat 2>/dev/null
  echo "---MEM---"
  grep -E '^(MemTotal|MemAvailable|MemFree|Buffers|Cached):' /proc/meminfo 2>/dev/null
  echo "---LOAD---"
  cat /proc/loadavg 2>/dev/null
elif [ "$(uname -s 2>/dev/null)" = "Darwin" ]; then
  echo "OS=macos"
  echo "NCPU=$(sysctl -n hw.ncpu 2>/dev/null)"
  echo "MEM=$(sysctl -n hw.memsize 2>/dev/null)"
  echo "LOAD=$(sysctl -n vm.loadavg 2>/dev/null)"
  echo "---VM---"
  vm_stat 2>/dev/null
  echo "---PS---"
  ps -A -o %cpu= 2>/dev/null
fi
"#;

/// Parse combined stdout from `UNIX_METRICS_SH`.
pub fn parse_unix_shell_metrics_output(
    stdout: &str,
    prev_ticks: Option<CpuTickSample>,
) -> Option<(HostMetrics, Option<CpuTickSample>)> {
    let mut os = "";
    let mut ncpu = String::new();
    let mut mem = String::new();
    let mut load = String::new();
    let mut section = "";
    let mut stat_buf = String::new();
    let mut mem_buf = String::new();
    let mut load_buf = String::new();
    let mut vm_buf = String::new();
    let mut ps_buf = String::new();

    for line in stdout.lines() {
        let trimmed = line.trim();
        match trimmed {
            "---STAT---" | "---MEM---" | "---LOAD---" | "---VM---" | "---PS---" => {
                section = trimmed;
                continue;
            }
            _ => {}
        }
        if section.is_empty() {
            if let Some(v) = trimmed.strip_prefix("OS=") {
                os = v.trim();
            } else if let Some(v) = trimmed.strip_prefix("NCPU=") {
                ncpu = v.trim().to_string();
            } else if let Some(v) = trimmed.strip_prefix("MEM=") {
                mem = v.trim().to_string();
            } else if let Some(v) = trimmed.strip_prefix("LOAD=") {
                load = v.trim().to_string();
            }
        } else {
            match section {
                "---STAT---" => {
                    stat_buf.push_str(line);
                    stat_buf.push('\n');
                }
                "---MEM---" => {
                    mem_buf.push_str(line);
                    mem_buf.push('\n');
                }
                "---LOAD---" => {
                    load_buf.push_str(line);
                    load_buf.push('\n');
                }
                "---VM---" => {
                    vm_buf.push_str(line);
                    vm_buf.push('\n');
                }
                "---PS---" => {
                    ps_buf.push_str(line);
                    ps_buf.push('\n');
                }
                _ => {}
            }
        }
    }

    match os {
        "linux" => parse_linux_proc_metrics(
            &stat_buf,
            &mem_buf,
            &load_buf,
            ncpu.parse::<u32>().ok(),
            prev_ticks,
        ),
        "macos" => parse_macos_metrics(&ncpu, &mem, &load, &vm_buf, &ps_buf).map(|m| (m, None)),
        _ => None,
    }
}

const WINDOWS_METRICS_PS: &str = r#"
$os = Get-CimInstance Win32_OperatingSystem -ErrorAction SilentlyContinue
$cpu = (Get-CimInstance Win32_Processor -ErrorAction SilentlyContinue | Measure-Object -Property LoadPercentage -Average).Average
$cores = [Environment]::ProcessorCount
if ($os) {
  Write-Output ("CPU=" + [int][Math]::Round([double]$cpu))
  Write-Output ("CORES=" + $cores)
  Write-Output ("MEM_TOTAL_KB=" + [uint64]$os.TotalVisibleMemorySize)
  Write-Output ("MEM_FREE_KB=" + [uint64]$os.FreePhysicalMemory)
}
"#;

/// Parse output from `WINDOWS_METRICS_PS`.
pub fn parse_windows_metrics_output(stdout: &str) -> Option<HostMetrics> {
    let mut cpu: Option<u8> = None;
    let mut cores: Option<u32> = None;
    let mut total_kb: Option<u64> = None;
    let mut free_kb: Option<u64> = None;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(v) = trimmed.strip_prefix("CPU=") {
            cpu = v.trim().parse::<f64>().ok().map(|x| x.round().clamp(0.0, 100.0) as u8);
        } else if let Some(v) = trimmed.strip_prefix("CORES=") {
            cores = v.trim().parse::<u32>().ok().filter(|&n| n > 0);
        } else if let Some(v) = trimmed.strip_prefix("MEM_TOTAL_KB=") {
            total_kb = v.trim().parse::<u64>().ok().filter(|&n| n > 0);
        } else if let Some(v) = trimmed.strip_prefix("MEM_FREE_KB=") {
            free_kb = v.trim().parse::<u64>().ok();
        }
    }

    let total_kb = total_kb?;
    let free_kb = free_kb.unwrap_or(0).min(total_kb);
    let used_kb = total_kb.saturating_sub(free_kb);
    let mem_percent = (((used_kb as f64) / (total_kb as f64)) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8;

    Some(HostMetrics {
        cpu_percent: cpu.unwrap_or(0),
        mem_percent,
        cpu_cores: cores,
        mem_used_bytes: Some(used_kb.saturating_mul(1024)),
        mem_total_bytes: Some(total_kb.saturating_mul(1024)),
        load_avg_1m: None,
        updated_at_ms: now_epoch_ms(),
    })
}

#[cfg(target_os = "macos")]
fn probe_local_metrics_blocking(
    _prev_ticks: Option<CpuTickSample>,
) -> Option<(HostMetrics, Option<CpuTickSample>)> {
    let sysctl_out = std::process::Command::new("sysctl")
        .args(["-n", "hw.ncpu", "hw.memsize", "vm.loadavg"])
        .output()
        .ok()?;
    let sysctl_str = String::from_utf8_lossy(&sysctl_out.stdout);
    let mut lines = sysctl_str.lines();
    let ncpu = lines.next().unwrap_or("").trim();
    let memsize = lines.next().unwrap_or("").trim();
    let loadavg = lines.next().unwrap_or("").trim();

    let vm_out = std::process::Command::new("vm_stat").output().ok()?;
    let vm_str = String::from_utf8_lossy(&vm_out.stdout);

    let ps_out = std::process::Command::new("ps")
        .args(["-A", "-o", "%cpu="])
        .output()
        .ok()?;
    let ps_str = String::from_utf8_lossy(&ps_out.stdout);

    parse_macos_metrics(ncpu, memsize, loadavg, &vm_str, &ps_str).map(|m| (m, None))
}

#[cfg(target_os = "linux")]
fn probe_local_metrics_blocking(
    prev_ticks: Option<CpuTickSample>,
) -> Option<(HostMetrics, Option<CpuTickSample>)> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let loadavg = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
    parse_linux_proc_metrics(&stat, &meminfo, &loadavg, None, prev_ticks)
}

#[cfg(target_os = "windows")]
fn probe_local_metrics_blocking(
    _prev_ticks: Option<CpuTickSample>,
) -> Option<(HostMetrics, Option<CpuTickSample>)> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let encoded = Backend::encode_powershell_utf16le_base64(WINDOWS_METRICS_PS);
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    parse_windows_metrics_output(&text).map(|m| (m, None))
}

/// Probe CPU and memory utilization for `host_id` over whichever transport is active
/// (local OS API, direct Rex WebSocket `/proc`, remote Windows PowerShell, or remote POSIX shell).
pub async fn probe_host_metrics(
    backend: &Arc<Backend>,
    host_id: &str,
    prev_ticks: Option<CpuTickSample>,
) -> Option<(HostMetrics, Option<CpuTickSample>)> {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    if backend.is_local_host(host_id) {
        return tokio::task::spawn_blocking(move || probe_local_metrics_blocking(prev_ticks))
            .await
            .ok()
            .flatten();
    }

    // Direct WebSocket / Tailscale Rex host (no SSH): try reading Linux `/proc` via Rex FS.
    // Once we have a previous `/proc/stat` tick sample, skip `/proc/loadavg` to cut 1/3 of
    // per-poll WebSocket connections (CPU% is computed directly from the `/proc/stat` delta).
    if let Some((base_url, sid, bid, true)) = backend.rex_fs_anchor(host_id) {
        let (stat_r, mem_r, load_r) = if prev_ticks.is_some() {
            let (s, m) = tokio::join!(
                backend.rex_fs.download_file(
                    host_id,
                    &base_url,
                    &sid,
                    &bid,
                    "/proc/stat",
                    16 * 1024,
                    false,
                    None
                ),
                backend.rex_fs.download_file(
                    host_id,
                    &base_url,
                    &sid,
                    &bid,
                    "/proc/meminfo",
                    16 * 1024,
                    false,
                    None
                ),
            );
            (s, m, None)
        } else {
            let (s, m, l) = tokio::join!(
                backend.rex_fs.download_file(
                    host_id,
                    &base_url,
                    &sid,
                    &bid,
                    "/proc/stat",
                    16 * 1024,
                    false,
                    None
                ),
                backend.rex_fs.download_file(
                    host_id,
                    &base_url,
                    &sid,
                    &bid,
                    "/proc/meminfo",
                    16 * 1024,
                    false,
                    None
                ),
                backend.rex_fs.download_file(
                    host_id,
                    &base_url,
                    &sid,
                    &bid,
                    "/proc/loadavg",
                    4 * 1024,
                    false,
                    None
                ),
            );
            (s, m, Some(l))
        };
        if let (Ok((_, _, stat_b)), Ok((_, _, mem_b))) = (stat_r, mem_r) {
            let stat = String::from_utf8_lossy(&stat_b);
            let mem = String::from_utf8_lossy(&mem_b);
            let load = load_r
                .and_then(|r| r.ok())
                .map(|(_, _, b)| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            return parse_linux_proc_metrics(&stat, &mem, &load, None, prev_ticks);
        }
        return None;
    }

    if backend.host_remote_os(host_id) == RemoteOs::Windows {
        if let Ok((0, stdout)) = backend
            .exec_host_powershell(host_id, WINDOWS_METRICS_PS, 5, 16 * 1024)
            .await
        {
            let text = String::from_utf8_lossy(&stdout);
            return parse_windows_metrics_output(&text).map(|m| (m, None));
        }
        return None;
    }

    if let Ok((_, stdout)) = backend
        .exec_host_shell(host_id, UNIX_METRICS_SH, &[], 5, 64 * 1024)
        .await
    {
        let text = String::from_utf8_lossy(&stdout);
        return parse_unix_shell_metrics_output(&text, prev_ticks);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HostMetricsStyle;

    #[test]
    fn parses_linux_proc_metrics_with_delta_cpu_and_mem_available() {
        let stat1 = "cpu  1000 0 500 8500 0 0 0 0 0 0\ncpu0 500 0 250 4250 0 0 0 0 0 0\ncpu1 500 0 250 4250 0 0 0 0 0 0\n";
        let stat2 = "cpu  1600 0 700 8700 0 0 0 0 0 0\ncpu0 800 0 350 4350 0 0 0 0 0 0\ncpu1 800 0 350 4350 0 0 0 0 0 0\n";
        let mem = "MemTotal:       16384000 kB\nMemFree:         2000000 kB\nMemAvailable:    4096000 kB\n";
        let load = "1.20 0.90 0.70 1/200 1234\n";

        let (m1, ticks1) = parse_linux_proc_metrics(stat1, mem, load, None, None).unwrap();
        assert_eq!(m1.cpu_cores, Some(2));
        assert_eq!(m1.mem_percent, 75);
        assert_eq!(m1.cpu_percent, 60); // fallback 1.20 / 2 = 60%

        // Delta: total += 1000, idle += 200 -> busy = 800 -> 80%
        let (m2, _) = parse_linux_proc_metrics(stat2, mem, load, None, ticks1).unwrap();
        assert_eq!(m2.cpu_percent, 80);
        assert_eq!(m2.mem_percent, 75);
        assert_eq!(m2.load_avg_1m, Some(1.2));
    }

    #[test]
    fn parses_macos_sysctl_vm_stat_and_ps_cpu() {
        let vm = "\
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                               10000.
Pages active:                            500000.
Pages inactive:                          400000.
Pages wired down:                        200000.
Pages occupied by compressor:            300000.
";
        // used = 1_000_000 * 16384 = 16_384_000_000 bytes; total = 32_768_000_000 -> 50%
        let ps = " 120.0\n  40.0\n 240.0\n"; // sum = 400 / 8 cores = 50%
        let m = parse_macos_metrics(
            "8",
            "32768000000",
            "{ 2.45 2.10 1.80 }",
            vm,
            ps,
        )
        .unwrap();
        assert_eq!(m.cpu_cores, Some(8));
        assert_eq!(m.cpu_percent, 50);
        assert_eq!(m.mem_percent, 50);
        assert_eq!(m.load_avg_1m, Some(2.45));

        let detail = format_host_metrics_detail(&m, true);
        assert!(detail.contains("CPU 50% (8核)"));
        assert!(detail.contains("MEM 50%"));
        assert!(detail.contains("负载 2.45"));
    }

    #[test]
    fn parses_windows_metrics_output() {
        let out = "CPU=42\nCORES=16\nMEM_TOTAL_KB=33554432\nMEM_FREE_KB=8388608\n";
        let m = parse_windows_metrics_output(out).unwrap();
        assert_eq!(m.cpu_percent, 42);
        assert_eq!(m.mem_percent, 75);
        assert_eq!(m.cpu_cores, Some(16));
    }

    #[test]
    fn host_metrics_style_defaults_to_bars_and_parses_all_variants() {
        assert_eq!(HostMetricsStyle::from_str_lossy(""), HostMetricsStyle::Bars);
        assert_eq!(HostMetricsStyle::from_str_lossy("bars"), HostMetricsStyle::Bars);
        assert_eq!(HostMetricsStyle::from_str_lossy("ring"), HostMetricsStyle::Ring);
        assert_eq!(HostMetricsStyle::from_str_lossy("rings"), HostMetricsStyle::Ring);
        assert_eq!(HostMetricsStyle::from_str_lossy("off"), HostMetricsStyle::Off);
        assert_eq!(HostMetricsStyle::from_str_lossy("none"), HostMetricsStyle::Off);
        assert_eq!(HostMetricsStyle::Bars.as_str(), "bars");
        assert_eq!(HostMetricsStyle::Ring.as_str(), "ring");
        assert_eq!(HostMetricsStyle::Off.as_str(), "off");
    }
}
