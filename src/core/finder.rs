// Locate a usable mihomo/clash-meta core binary on the host.
use crate::platform::apply_no_window;
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

#[cfg(windows)]
const EXE: &str = ".exe";
#[cfg(not(windows))]
const EXE: &str = "";

fn candidate_names() -> Vec<String> {
    vec![
        format!("mihomo{EXE}"),
        format!("verge-mihomo{EXE}"),
        format!("verge-mihomo-alpha{EXE}"),
        format!("clash-meta{EXE}"),
        format!("clash{EXE}"),
        format!("mihomo-windows-amd64{EXE}"),
    ]
}

#[derive(Debug, Clone, Serialize)]
pub struct CoreInfo {
    pub path: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TriedCandidate {
    pub path: String,
    pub version: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FindCoreResult {
    pub path: Option<String>,
    pub version: Option<String>,
    pub tried: Vec<TriedCandidate>,
}

fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Ok(d) = std::env::var("NODEPILOT_CORE_DIR") {
        if !d.trim().is_empty() {
            dirs.push(PathBuf::from(d));
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.to_path_buf());
            dirs.push(parent.join("bin"));
            dirs.push(parent.join("core"));
            if let Some(grand) = parent.parent() {
                dirs.push(grand.to_path_buf());
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.clone());
        dirs.push(cwd.join("bin"));
        dirs.push(cwd.join("core"));
        if let Some(parent) = cwd.parent() {
            dirs.push(parent.to_path_buf());
        }
    }

    #[cfg(windows)]
    {
        let home = std::env::var("USERPROFILE").unwrap_or_default();
        let local_app_data = std::env::var("LOCALAPPDATA")
            .unwrap_or_else(|_| format!(r"{}\AppData\Local", home));
        let app_data =
            std::env::var("APPDATA").unwrap_or_else(|_| format!(r"{}\AppData\Roaming", home));
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
        let pf86 = std::env::var("ProgramFiles(x86)")
            .unwrap_or_else(|_| r"C:\Program Files (x86)".to_string());

        dirs.push(PathBuf::from(&local_app_data).join("Programs"));
        dirs.push(PathBuf::from(&app_data));
        dirs.push(PathBuf::from(&pf).join("Clash Verge"));
        dirs.push(PathBuf::from(&pf86).join("Clash Verge"));
        dirs.push(PathBuf::from(&local_app_data).join("Programs").join("Clash Verge"));
        dirs.push(PathBuf::from(&local_app_data).join("Programs").join("clash-verge"));
        if !home.is_empty() {
            dirs.push(PathBuf::from(&home).join("scoop").join("apps"));
        }
        dirs.push(PathBuf::from(r"D:\User_Tools\Clash Verge"));
        dirs.push(PathBuf::from(r"C:\User_Tools\Clash Verge"));
    }

    #[cfg(not(windows))]
    {
        let home = std::env::var("HOME").unwrap_or_default();
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        if !home.is_empty() {
            dirs.push(PathBuf::from(&home).join(".local").join("bin"));
            dirs.push(PathBuf::from(&home).join(".config").join("clash-verge"));
        }
    }

    let mut dedup = Vec::new();
    let mut seen = HashSet::new();
    for d in dirs {
        let key = d.to_string_lossy().to_lowercase();
        if seen.insert(key) {
            dedup.push(d);
        }
    }
    dedup
}

fn scan_dir(
    dir: &Path,
    depth: usize,
    names_lower: &HashSet<String>,
    out: &mut Vec<PathBuf>,
    seen: &mut HashSet<PathBuf>,
) {
    if out.len() > 40 {
        return;
    }
    let Ok(real) = std::fs::canonicalize(dir) else {
        return;
    };
    if !seen.insert(real) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                if names_lower.contains(&name.to_lowercase()) {
                    out.push(path);
                }
            }
        } else if ft.is_dir() && depth > 0 {
            if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                if matches!(name, "node_modules" | ".git" | "target") {
                    continue;
                }
            }
            subdirs.push(path);
        }
    }
    if depth > 0 {
        for sub in subdirs {
            scan_dir(&sub, depth - 1, names_lower, out, seen);
        }
    }
}

async fn run_version(bin_path: &Path) -> Option<String> {
    let mut cmd = Command::new(bin_path);
    cmd.arg("-v");
    apply_no_window(&mut cmd);

    let output = tokio::time::timeout(Duration::from_secs(8), cmd.output())
        .await
        .ok()?
        .ok()?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .trim()
    .to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

pub async fn find_core(explicit: Option<&str>) -> FindCoreResult {
    let names = candidate_names();
    let names_lower: HashSet<String> = names.iter().map(|s| s.to_lowercase()).collect();
    let rank = |p: &Path| -> usize {
        let base = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        names
            .iter()
            .position(|n| n.to_lowercase() == base)
            .unwrap_or(names.len())
    };

    let mut ordered: Vec<PathBuf> = Vec::new();
    if let Some(p) = explicit {
        if !p.trim().is_empty() {
            ordered.push(PathBuf::from(p.trim()));
        }
    }
    if let Ok(env_core) = std::env::var("NODEPILOT_CORE") {
        if !env_core.trim().is_empty() {
            ordered.push(PathBuf::from(env_core.trim()));
        }
    }

    for dir in candidate_dirs() {
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        scan_dir(&dir, 3, &names_lower, &mut found, &mut seen);
        found.sort_by_key(|p| rank(p));
        ordered.extend(found);
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in &names {
                ordered.push(dir.join(name));
            }
        }
    }

    let mut seen = HashSet::new();
    let mut tried = Vec::new();
    for candidate in ordered {
        let key = candidate.to_string_lossy().to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        if !candidate.is_file() {
            continue;
        }
        let version = run_version(&candidate).await;
        let path_str = candidate.to_string_lossy().to_string();
        tried.push(TriedCandidate {
            path: path_str.clone(),
            version: version.clone(),
        });
        if let Some(ver) = version {
            return FindCoreResult {
                path: Some(path_str),
                version: Some(ver),
                tried,
            };
        }
    }

    FindCoreResult {
        path: None,
        version: None,
        tried,
    }
}

pub async fn verify_core(bin_path: &str) -> Option<CoreInfo> {
    let p = Path::new(bin_path);
    if !p.is_file() {
        return None;
    }
    let version = run_version(p).await?;
    Some(CoreInfo {
        path: bin_path.to_string(),
        version,
    })
}
