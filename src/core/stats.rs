// Shared statistics, formatting, and filename helpers.

pub fn median(values: &[f64]) -> Option<f64> {
    let mut xs: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if xs.is_empty() {
        return None;
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    let mid = xs.len() / 2;
    if xs.len() % 2 == 1 {
        Some(xs[mid])
    } else {
        Some((xs[mid - 1] + xs[mid]) / 2.0)
    }
}

pub fn mean(values: &[f64]) -> Option<f64> {
    let xs: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if xs.is_empty() {
        return None;
    }
    Some(xs.iter().sum::<f64>() / xs.len() as f64)
}

/// Sample standard deviation (Bessel-corrected, divisor N-1); avoids systematically
/// underestimating jitter on small probe sample sizes (e.g. 2-4 latency rounds).
pub fn sample_stdev(values: &[f64]) -> f64 {
    let xs: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if xs.len() < 2 {
        return 0.0;
    }
    let m = mean(&xs).unwrap_or(0.0);
    let var = xs.iter().map(|v| (v - m).powi(2)).sum::<f64>() / (xs.len() - 1) as f64;
    var.sqrt()
}

/// Population standard deviation (divisor N).
#[allow(dead_code)]
pub fn stdev(values: &[f64]) -> f64 {
    let xs: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if xs.len() < 2 {
        return 0.0;
    }
    let m = mean(&xs).unwrap_or(0.0);
    let var = xs.iter().map(|v| (v - m).powi(2)).sum::<f64>() / xs.len() as f64;
    var.sqrt()
}

/// Bytes -> binary MiB/s over a duration in ms, with non-finite / negative guards.
pub fn bytes_to_mbs(bytes: f64, ms: f64) -> f64 {
    if bytes.is_finite() && ms.is_finite() && bytes > 0.0 && ms > 0.0 {
        bytes / 1_048_576.0 / (ms / 1000.0)
    } else {
        0.0
    }
}

pub fn fmt_speed(bytes_per_sec: f64) -> String {
    if !bytes_per_sec.is_finite() || bytes_per_sec <= 0.0 {
        return "0 B/s".to_string();
    }
    const UNITS: [&str; 4] = ["B/s", "KiB/s", "MiB/s", "GiB/s"];
    let mut v = bytes_per_sec;
    let mut i = 0usize;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v >= 100.0 {
        format!("{:.0} {}", v, UNITS[i])
    } else if v >= 10.0 {
        format!("{:.1} {}", v, UNITS[i])
    } else {
        format!("{:.2} {}", v, UNITS[i])
    }
}

pub fn fmt_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut v = bytes as f64;
    let mut i = 0usize;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v >= 100.0 {
        format!("{:.0} {}", v, UNITS[i])
    } else if v >= 10.0 {
        format!("{:.1} {}", v, UNITS[i])
    } else {
        format!("{:.2} {}", v, UNITS[i])
    }
}

const WIN_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub fn sanitize_filename(name: &str) -> String {
    let mut sanitized: String = name
        .chars()
        .map(|c| {
            if matches!(
                c,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\u{0000}'..='\u{001f}'
            ) {
                '_'
            } else {
                c
            }
        })
        .collect();
    // Trim trailing spaces and dots which are invalid on Windows filesystems.
    while sanitized.ends_with('.') || sanitized.ends_with(' ') {
        sanitized.pop();
    }
    if sanitized.is_empty() {
        return "nodepilot".to_string();
    }
    // Guard against Windows reserved device names (e.g. CON, NUL.yaml).
    let stem = sanitized
        .split('.')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    if WIN_RESERVED.contains(&stem.as_str()) {
        sanitized.insert(0, '_');
    }
    sanitized.chars().take(180).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_median_and_stdevs() {
        assert_eq!(median(&[30.0, 10.0, 20.0]), Some(20.0));
        assert_eq!(median(&[10.0, 20.0, 30.0, 40.0]), Some(25.0));
        assert_eq!(median(&[]), None);
        assert!((stdev(&[10.0, 10.0, 10.0]) - 0.0).abs() < 1e-9);
        assert!((stdev(&[10.0, 20.0]) - 5.0).abs() < 1e-9);
        assert!((sample_stdev(&[10.0, 20.0]) - 50.0_f64.sqrt()).abs() < 1e-9);
    }

    #[test]
    fn test_bytes_to_mbs_guards() {
        assert_eq!(bytes_to_mbs(f64::NAN, 1000.0), 0.0);
        assert_eq!(bytes_to_mbs(f64::INFINITY, 1000.0), 0.0);
        assert_eq!(bytes_to_mbs(-100.0, 1000.0), 0.0);
        assert!((bytes_to_mbs(1_048_576.0, 1000.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn test_sanitize_filename() {
        assert_eq!(sanitize_filename("a/b:c*d?.yaml"), "a_b_c_d_.yaml");
        assert_eq!(sanitize_filename("CON.yaml"), "_CON.yaml");
        assert_eq!(sanitize_filename("nul"), "_nul");
        assert_eq!(sanitize_filename("test.yaml...  "), "test.yaml");
    }
}
