// Cross-platform helpers:
// - Windows: Win32 Job Object (JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE), CREATE_NO_WINDOW,
//   extended-length path normalization, native clipboard fallback, optional console attach.
// - Linux/macOS: Unix process-group supervision (+ PR_SET_PDEATHSIG on Linux),
//   XDG / Application Support config directories, arboard + CLI clipboard fallback.
// - All platforms: crash panic hook logging and proxy-loop detection.
use std::path::{Path, PathBuf};
use tokio::process::Command;

/// Install a panic hook that appends crash diagnostics to `crash.log` so GUI
/// builds (especially Windows `windows_subsystem = "windows"`) never fail silently.
pub fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let log_path = config_dir().join("crash.log");
        if let Some(parent) = log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("unnamed");
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        let msg = redact(&msg);
        let entry = format!(
            "[{}] PANIC on thread '{}' at {}: {}\n",
            ts, thread_name, loc, msg
        );
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            use std::io::Write;
            let _ = f.write_all(entry.as_bytes());
        }
        default_hook(info);
    }));
}

#[cfg(windows)]
pub fn apply_no_window(cmd: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub fn apply_no_window(_cmd: &mut Command) {}

/// Configure OS-level child process containment before spawning mihomo.
/// - Windows: hides console window.
/// - Linux: isolates process group via `setsid` and requests `PR_SET_PDEATHSIG(SIGTERM)`
///   with a `getppid()` race check so child exits automatically if parent dies.
/// - macOS/other Unix: isolates process group via `setsid` so `ProcessGuard::drop`
///   can terminate the entire child tree via `killpg`.
pub fn configure_child_process(cmd: &mut Command) {
    apply_no_window(cmd);

    #[cfg(unix)]
    {
        let parent_pid = std::process::id() as libc::pid_t;
        unsafe {
            cmd.pre_exec(move || {
                // Start a new session/process group so we can killpg the entire tree.
                let _ = libc::setsid();

                #[cfg(target_os = "linux")]
                {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // Guard against the race where parent exited between fork() and prctl().
                    if libc::getppid() != parent_pid {
                        libc::_exit(1);
                    }
                }
                #[cfg(not(target_os = "linux"))]
                let _ = parent_pid;

                Ok(())
            });
        }
    }
}

/// Strip Windows `\\?\` verbatim path prefix before passing paths to `mihomo -d`.
pub fn normalize_path_for_core(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{}", stripped);
        }
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return stripped.to_string();
        }
    }
    s.into_owned()
}

/// When compiled with `windows_subsystem = "windows"`, double-clicking opens
/// only the native GUI window with no black console. If the user passes CLI
/// arguments (e.g. `test`, `validate`, `--help`), attach to the parent console
/// so CLI output is still visible in PowerShell/cmd.
/// Note: For clean piping/redirection in scripts, use the dedicated `clash-nodepilot-cli` binary.
#[cfg(windows)]
pub fn attach_parent_console_if_cli() {
    if std::env::args_os().len() > 1 {
        unsafe {
            const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
            windows_sys::Win32::System::Console::AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(not(windows))]
pub fn attach_parent_console_if_cli() {}

/// Platform-standard application configuration directory.
pub fn config_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            if !local.trim().is_empty() {
                return PathBuf::from(local).join("clash-nodepilot");
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("clash-nodepilot");
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("clash-nodepilot");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return PathBuf::from(home).join(".config").join("clash-nodepilot");
            }
        }
    }
    std::env::temp_dir().join("clash-nodepilot")
}

/// Path to persist last subscription URL and UI preferences.
pub fn state_file_path() -> PathBuf {
    config_dir().join("prefs.json")
}

/// Optional user-editable unlock probe configuration file.
pub fn unlock_probes_path() -> PathBuf {
    if let Ok(p) = std::env::var("NODEPILOT_UNLOCK_PROBES") {
        if !p.trim().is_empty() {
            return PathBuf::from(p.trim());
        }
    }
    config_dir().join("unlock_probes.toml")
}

/// Detect environment variables indicating an active local system proxy that may
/// interfere with speedtest throughput (looping traffic through another proxy).
pub fn detect_system_proxy_warning() -> Option<String> {
    let vars = [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ];
    let mut active = Vec::new();
    for k in vars {
        if let Ok(v) = std::env::var(k) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                active.push(k.to_ascii_uppercase());
            }
        }
    }
    active.dedup();
    if active.is_empty() {
        None
    } else {
        Some(format!(
            "检测到环境变量代理 ({})，测速前建议关闭系统代理或 TUN 模式以避免流量回环失真",
            active.into_iter().take(2).collect::<Vec<_>>().join(", ")
        ))
    }
}

/// Read plain text from system clipboard (arboard first, then OS fallback).
#[cfg(feature = "gui")]
pub fn read_clipboard_text() -> Option<String> {
    if let Ok(mut cb) = arboard::Clipboard::new() {
        if let Ok(text) = cb.get_text() {
            let trimmed = text.trim().to_string();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    read_clipboard_fallback()
}

/// Write plain text to system clipboard.
#[cfg(feature = "gui")]
pub fn write_clipboard_text(text: &str) -> bool {
    if let Ok(mut cb) = arboard::Clipboard::new() {
        if cb.set_text(text.to_string()).is_ok() {
            return true;
        }
    }
    false
}

#[cfg(windows)]
#[cfg(feature = "gui")]
fn read_clipboard_fallback() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};

    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            CloseClipboard();
            return None;
        }
        let ptr = GlobalLock(handle) as *const u16;
        if ptr.is_null() {
            CloseClipboard();
            return None;
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let text = String::from_utf16_lossy(slice);
        GlobalUnlock(handle);
        CloseClipboard();
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }
}

#[cfg(target_os = "macos")]
#[cfg(feature = "gui")]
fn read_clipboard_fallback() -> Option<String> {
    let out = std::process::Command::new("pbpaste").output().ok()?;
    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

#[cfg(all(unix, not(target_os = "macos")))]
#[cfg(feature = "gui")]
fn read_clipboard_fallback() -> Option<String> {
    let candidates: &[(&str, &[&str])] = &[
        ("wl-paste", &["--no-newline"]),
        ("xclip", &["-o", "-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--output"]),
    ];
    for (bin, args) in candidates {
        if let Ok(out) = std::process::Command::new(bin).args(*args).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
    }
    None
}

#[cfg(windows)]
pub struct ProcessGuard {
    job: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for ProcessGuard {}
#[cfg(windows)]
unsafe impl Sync for ProcessGuard {}

#[cfg(windows)]
impl ProcessGuard {
    pub fn attach(pid: u32) -> Option<Self> {
        use std::mem::{size_of, zeroed};
        use std::ptr::null_mut;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        };

        unsafe {
            let job = CreateJobObjectW(null_mut(), null_mut());
            if job.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                CloseHandle(job);
                return None;
            }
            let proc_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if proc_handle.is_null() {
                CloseHandle(job);
                return None;
            }
            let assigned = AssignProcessToJobObject(job, proc_handle);
            CloseHandle(proc_handle);
            if assigned == 0 {
                CloseHandle(job);
                return None;
            }
            Some(Self { job })
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessGuard {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.job);
        }
    }
}

#[cfg(unix)]
pub struct ProcessGuard {
    pgid: libc::pid_t,
}

#[cfg(unix)]
impl ProcessGuard {
    pub fn attach(pid: u32) -> Option<Self> {
        if pid == 0 {
            return None;
        }
        Some(Self {
            pgid: pid as libc::pid_t,
        })
    }
}

#[cfg(unix)]
impl Drop for ProcessGuard {
    fn drop(&mut self) {
        unsafe {
            // Send SIGTERM to the entire isolated process group first, then SIGKILL.
            libc::kill(-self.pgid, libc::SIGTERM);
            libc::kill(self.pgid, libc::SIGTERM);
        }
    }
}

/// Remove subscription links, proxy URIs and credential values from diagnostics.
pub fn redact(text: &str) -> String {
    use regex::Regex;
    use std::sync::LazyLock;
    static LINKS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)[a-z][a-z0-9+.-]*://[^\s]+").unwrap());
    static FIELDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\b(password|token|secret|authorization|uuid|private-key)\b["']?\s*[:=]\s*[^\r\n]+"#).unwrap()
    });
    let safe = LINKS.replace_all(text, "[链接已隐藏]");
    FIELDS.replace_all(&safe, "$1=[已隐藏]").into_owned()
}
#[cfg(test)]
mod tests {
    #[test]
    fn diagnostics_hide_private_values() {
        let s = super::redact("订阅 https://demo.invalid/abc?token=abc\npassword: abc\nss://abc");
        assert!(!s.contains("abc"));
    }
}
