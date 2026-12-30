// Locate a usable mihomo/clash-meta core binary on the host.
// On Windows, inspects currently running Clash/Mihomo processes via ToolHelp API
// first (so custom install paths on D:\, E:\, etc. are discovered immediately),
// then scans standard & user-profile directories and PATH.
use crate::platform::{apply_no_window, normalize_path_for_core};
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
        format!("mihomo-alpha{EXE}"),
        format!("clash{EXE}"),
        format!("mihomo-windows-amd64{EXE}"),
        format!("mihomo-windows-amd64-v3{EXE}"),
        format!("mihomo-windows-amd64-compatible{EXE}"),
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

#[derive(Debug, Clone, Serialize)]
pub struct FindCoreResult {
    pub path: Option<String>,
    pub version: Option<String>,
    pub tried: Vec<TriedCandidate>,
}

#[derive(Debug, Clone)]
struct ScanRoot {
    dir: PathBuf,
    max_depth: usize,
}

fn path_dedup_key(p: &Path) -> String {
    #[cfg(windows)]
    {
        p.to_string_lossy().to_lowercase()
    }
    #[cfg(not(windows))]
    {
        p.to_string_lossy().into_owned()
    }
}

/// On Windows, query running processes via ToolHelp32 + QueryFullProcessImageNameW
/// to locate an active `verge-mihomo.exe` / `mihomo.exe` binary (or the install folder
/// of a running `clash-verge.exe` / `clash-party.exe` / `mihomo-party.exe` / `flclash.exe`)
/// regardless of which drive or custom folder the user installed it to.
#[cfg(windows)]
fn discover_from_running_windows_processes() -> (Vec<PathBuf>, Vec<ScanRoot>) {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let mut direct_bins = Vec::new();
    let mut scan_dirs = Vec::new();

    let core_exes: &[&str] = &[
        "mihomo.exe",
        "verge-mihomo.exe",
        "verge-mihomo-alpha.exe",
        "clash-meta.exe",
        "mihomo-alpha.exe",
        "clash.exe",
    ];
    let client_exes: &[&str] = &[
        "clash-verge.exe",
        "clash verge.exe",
        "clash-party.exe",
        "mihomo-party.exe",
        "flclash.exe",
        "clash-nyanpasu.exe",
        "clash-verge-service.exe",
    ];

    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return (direct_bins, scan_dirs);
        }

        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe_name = OsString::from_wide(&entry.szExeFile[..len])
                    .to_string_lossy()
                    .to_ascii_lowercase();

                let is_core = core_exes.contains(&exe_name.as_str());
                let is_client = client_exes.contains(&exe_name.as_str());

                if is_core || is_client {
                    let proc_handle =
                        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID);
                    if !proc_handle.is_null() {
                        let mut buf = vec![0u16; 1024];
                        let mut size = buf.len() as u32;
                        let ok =
                            QueryFullProcessImageNameW(proc_handle, 0, buf.as_mut_ptr(), &mut size);
                        CloseHandle(proc_handle);
                        if ok != 0 && size > 0 {
                            let full_path =
                                PathBuf::from(OsString::from_wide(&buf[..size as usize]));
                            if is_core && full_path.is_file() {
                                direct_bins.push(full_path.clone());
                            }
                            if let Some(parent) = full_path.parent() {
                                scan_dirs.push(ScanRoot {
                                    dir: parent.to_path_buf(),
                                    max_depth: 2,
                                });
                            }
                        }
                    }
                }

                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }

    (direct_bins, scan_dirs)
}

#[cfg(not(windows))]
fn discover_from_running_windows_processes() -> (Vec<PathBuf>, Vec<ScanRoot>) {
    (Vec::new(), Vec::new())
}

fn candidate_dirs(extra_roots: Vec<ScanRoot>) -> Vec<ScanRoot> {
    let mut dirs = extra_roots;
    let push = |list: &mut Vec<ScanRoot>, dir: PathBuf, max_depth: usize| {
        list.push(ScanRoot { dir, max_depth });
    };

    if let Ok(d) = std::env::var("NODEPILOT_CORE_DIR") {
        if !d.trim().is_empty() {
            push(&mut dirs, PathBuf::from(d), 2);
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            push(&mut dirs, parent.to_path_buf(), 1);
            push(&mut dirs, parent.join("bin"), 2);
            push(&mut dirs, parent.join("core"), 2);
            if let Some(grand) = parent.parent() {
                push(&mut dirs, grand.to_path_buf(), 1);
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        push(&mut dirs, cwd.clone(), 1);
        push(&mut dirs, cwd.join("bin"), 2);
        push(&mut dirs, cwd.join("core"), 2);
        if let Some(parent) = cwd.parent() {
            push(&mut dirs, parent.to_path_buf(), 1);
        }
    }

    #[cfg(windows)]
    {
        let home = std::env::var("USERPROFILE").unwrap_or_default();
        let local_app_data =
            std::env::var("LOCALAPPDATA").unwrap_or_else(|_| format!(r"{}\AppData\Local", home));
        let app_data =
            std::env::var("APPDATA").unwrap_or_else(|_| format!(r"{}\AppData\Roaming", home));
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
        let pf86 = std::env::var("ProgramFiles(x86)")
            .unwrap_or_else(|_| r"C:\Program Files (x86)".to_string());

        let client_folders = [
            "Clash Verge",
            "Clash Verge Rev",
            "clash-verge",
            "clash-verge-rev",
            "Clash Party",
            "Mihomo Party",
            "FlClash",
            "Clash Nyanpasu",
        ];

        for base in [&pf, &pf86] {
            for folder in client_folders {
                push(&mut dirs, PathBuf::from(base).join(folder), 2);
            }
        }
        let programs = PathBuf::from(&local_app_data).join("Programs");
        for folder in client_folders {
            push(&mut dirs, programs.join(folder), 2);
        }
        // Broad shallow scan of %LOCALAPPDATA%\Programs and %APPDATA% for non-standard folder names
        push(&mut dirs, programs, 2);
        push(
            &mut dirs,
            PathBuf::from(&app_data).join("io.github.clash-verge-rev.clash-verge-rev"),
            2,
        );
        push(&mut dirs, PathBuf::from(&app_data).join("mihomo-party"), 2);
        push(&mut dirs, PathBuf::from(&app_data).join("clash-party"), 2);
        push(&mut dirs, PathBuf::from(&app_data), 2);

        if !home.is_empty() {
            push(
                &mut dirs,
                PathBuf::from(&home)
                    .join("scoop")
                    .join("apps")
                    .join("mihomo"),
                2,
            );
            push(
                &mut dirs,
                PathBuf::from(&home).join("scoop").join("shims"),
                0,
            );
        }

        // Common custom install paths on Windows drives (only scanned if directory exists)
        for drive in ["C:", "D:", "E:"] {
            for rel in [
                r"Clash Verge",
                r"Clash Verge Rev",
                r"User_Tools\Clash Verge",
                r"Tools\Clash Verge",
                r"Software\Clash Verge",
                r"Program Files\Clash Verge",
                r"mihomo",
            ] {
                let p = PathBuf::from(format!(r"{}\{}", drive, rel));
                if p.is_dir() {
                    push(&mut dirs, p, 2);
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").unwrap_or_default();
        push(&mut dirs, PathBuf::from("/opt/homebrew/bin"), 0);
        push(&mut dirs, PathBuf::from("/usr/local/bin"), 0);
        push(&mut dirs, PathBuf::from("/usr/bin"), 0);
        push(
            &mut dirs,
            PathBuf::from("/Applications/Clash Verge.app/Contents/MacOS"),
            1,
        );
        push(
            &mut dirs,
            PathBuf::from("/Applications/Clash Party.app/Contents/Resources/sidecar"),
            1,
        );
        push(
            &mut dirs,
            PathBuf::from("/Applications/Mihomo Party.app/Contents/Resources/sidecar"),
            1,
        );
        push(
            &mut dirs,
            PathBuf::from("/Applications/FlClash.app/Contents/MacOS"),
            1,
        );
        push(
            &mut dirs,
            PathBuf::from("/Applications/Clash Nyanpasu.app/Contents/MacOS"),
            1,
        );
        if !home.is_empty() {
            push(
                &mut dirs,
                PathBuf::from(&home).join(".local").join("bin"),
                0,
            );
            push(
                &mut dirs,
                PathBuf::from(&home)
                    .join("Library")
                    .join("Application Support")
                    .join("io.github.clash-verge-rev.clash-verge-rev"),
                2,
            );
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let home = std::env::var("HOME").unwrap_or_default();
        push(&mut dirs, PathBuf::from("/usr/local/bin"), 0);
        push(&mut dirs, PathBuf::from("/usr/bin"), 0);
        push(&mut dirs, PathBuf::from("/opt/clash-verge"), 2);
        push(&mut dirs, PathBuf::from("/opt/clash-party"), 2);
        push(&mut dirs, PathBuf::from("/opt/mihomo-party"), 2);
        if !home.is_empty() {
            push(
                &mut dirs,
                PathBuf::from(&home).join(".local").join("bin"),
                0,
            );
            push(
                &mut dirs,
                PathBuf::from(&home)
                    .join(".local")
                    .join("share")
                    .join("io.github.clash-verge-rev.clash-verge-rev"),
                2,
            );
            push(
                &mut dirs,
                PathBuf::from(&home).join(".config").join("clash-verge"),
                2,
            );
            push(
                &mut dirs,
                PathBuf::from(&home).join(".config").join("mihomo-party"),
                2,
            );
            push(
                &mut dirs,
                PathBuf::from(&home).join(".config").join("clash-party"),
                2,
            );
        }
    }

    let mut dedup = Vec::new();
    let mut seen = HashSet::new();
    for root in dirs {
        let key = path_dedup_key(&root.dir);
        if seen.insert(key) {
            dedup.push(root);
        }
    }
    dedup
}

fn scan_dir(
    dir: &Path,
    depth: usize,
    names_lower: &HashSet<String>,
    out: &mut Vec<PathBuf>,
    seen: &mut HashSet<String>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() || ft.is_symlink() {
            if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                if names_lower.contains(&name.to_lowercase()) && path.is_file() {
                    out.push(path);
                }
            }
        } else if ft.is_dir() && depth > 0 {
            let key = path_dedup_key(&path);
            if seen.insert(key) {
                subdirs.push(path);
            }
        }
    }
    for sub in subdirs {
        scan_dir(&sub, depth - 1, names_lower, out, seen);
    }
}

fn is_valid_core_version(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("mihomo") || lower.contains("clash") || lower.contains("meta")
}

async fn run_version(bin_path: &Path) -> Option<String> {
    let mut cmd = Command::new(bin_path);
    cmd.arg("-v").kill_on_drop(true);
    apply_no_window(&mut cmd);

    let output = tokio::time::timeout(Duration::from_secs(8), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .trim()
    .to_string();
    if text.is_empty() || !is_valid_core_version(&text) {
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
            .unwrap_or(99)
    };

    let mut ordered: Vec<PathBuf> = Vec::new();
    let mut seen = HashSet::new();
    let mut tried = Vec::new();
    let from_env = std::env::var("NODEPILOT_CORE").ok();
    for preferred in [explicit, from_env.as_deref()].into_iter().flatten() {
        let path = Path::new(preferred.trim());
        if !path.is_file() || !seen.insert(path_dedup_key(path)) {
            continue;
        }
        let version = run_version(path).await;
        let path = normalize_path_for_core(path);
        tried.push(TriedCandidate {
            path: path.clone(),
            version: version.clone(),
        });
        if version.is_some() {
            return FindCoreResult {
                path: Some(path),
                version,
                tried,
            };
        }
    }

    // Priority: currently running Clash / Mihomo processes on Windows
    let (running_bins, running_dirs) = discover_from_running_windows_processes();
    ordered.extend(running_bins);

    for root in candidate_dirs(running_dirs) {
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        scan_dir(
            &root.dir,
            root.max_depth,
            &names_lower,
            &mut found,
            &mut seen,
        );
        found.sort_by_key(|p| rank(p));
        ordered.extend(found);
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in &names {
                ordered.push(dir.join(name));
            }
        }
    }

    for candidate in ordered {
        let key = path_dedup_key(&candidate);
        if !seen.insert(key) {
            continue;
        }
        if !candidate.is_file() {
            continue;
        }
        let version = run_version(&candidate).await;
        let path_str = normalize_path_for_core(&candidate);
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
        path: normalize_path_for_core(p),
        version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_validation() {
        assert!(is_valid_core_version("Mihomo Meta v1.19.0 linux amd64"));
        assert!(is_valid_core_version("Clash Meta v1.18.0"));
        assert!(!is_valid_core_version("GNU bash, version 5.2"));
        assert!(!is_valid_core_version(""));
    }
}
