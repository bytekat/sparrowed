//! Parsers for `/proc` files (pure functions, testable on any host).

use sparrowed_proto::control::Stats;

/// Fill memory/swap fields from `/proc/meminfo` text.
pub fn parse_meminfo(text: &str, s: &mut Stats) {
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let (Some(key), Some(val)) = (it.next(), it.next()) else {
            continue;
        };
        let Ok(v) = val.parse::<u64>() else { continue };
        match key {
            "MemTotal:" => s.mem_total_kib = v,
            "MemAvailable:" => s.mem_available_kib = v,
            "SwapTotal:" => s.swap_total_kib = v,
            "SwapFree:" => s.swap_free_kib = v,
            _ => {}
        }
    }
}

/// First field of `/proc/loadavg`.
pub fn parse_loadavg(text: &str) -> f64 {
    text.split_whitespace()
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0)
}

/// Busy and total CPU ticks from the aggregate `cpu` line of `/proc/stat`:
/// `cpu user nice system idle iowait irq softirq steal guest guest_nice`.
/// Idle time is idle + iowait; `guest`/`guest_nice` are already counted in
/// user/nice, so they are left out. Missing trailing fields count as zero.
pub fn parse_proc_stat_cpu(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    let f: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(|v| v.parse().unwrap_or(0))
        .collect();
    if f.len() < 4 {
        return None;
    }
    let at = |i: usize| f.get(i).copied().unwrap_or(0);
    let idle = at(3) + at(4);
    let busy = at(0) + at(1) + at(2) + at(5) + at(6) + at(7);
    Some((busy, busy + idle))
}

/// `/proc/uptime` seconds as milliseconds.
pub fn parse_uptime_ms(text: &str) -> u64 {
    text.split_whitespace()
        .next()
        .and_then(|v| v.parse::<f64>().ok())
        .map(|s| (s * 1000.0) as u64)
        .unwrap_or(0)
}

/// Bytes trimmed from busybox/util-linux `fstrim -v` output, e.g.
/// `/mnt/data: 1.2 GiB (1288490188 bytes) trimmed`.
pub fn parse_fstrim(out: &str) -> u64 {
    out.split('(')
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .or_else(|| {
            // busybox: "/mnt/data: 1288490188 bytes trimmed"
            out.split(':')
                .nth(1)
                .and_then(|s| s.split_whitespace().next())
                .and_then(|n| n.parse().ok())
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meminfo() {
        let mut s = Stats::default();
        parse_meminfo(
            "MemTotal:        3049764 kB\nMemFree:  100 kB\nMemAvailable:    2800000 kB\nSwapTotal: 762436 kB\nSwapFree: 762436 kB\n",
            &mut s,
        );
        assert_eq!(s.mem_total_kib, 3_049_764);
        assert_eq!(s.mem_available_kib, 2_800_000);
        assert_eq!(s.swap_total_kib, 762_436);
    }

    #[test]
    fn misc() {
        assert_eq!(parse_loadavg("0.52 0.40 0.30 1/123 456"), 0.52);
        assert_eq!(parse_uptime_ms("12.34 40.00"), 12_340);
        assert_eq!(
            parse_fstrim("/mnt/data: 1.2 GiB (1288490188 bytes) trimmed"),
            1_288_490_188
        );
        assert_eq!(parse_fstrim("/mnt/data: 4096 bytes trimmed"), 4096);
        assert_eq!(parse_fstrim("garbage"), 0);
    }
    #[test]
    fn proc_stat_cpu() {
        let text = "cpu  100 5 50 800 20 3 2 0 7 0\ncpu0 50 2 25 400 10 1 1 0 0 0\nintr 1 2 3\n";
        assert_eq!(parse_proc_stat_cpu(text), Some((160, 980)));
        assert_eq!(parse_proc_stat_cpu("cpu  1 2 3 4\n"), Some((6, 10)));
        assert_eq!(parse_proc_stat_cpu("intr 1\n"), None);
        assert_eq!(parse_proc_stat_cpu("cpu  1 2\n"), None);
    }
}
