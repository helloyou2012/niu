//! Locating the shell to run (niubash's `niu.exe` by preference).

use std::path::{Path, PathBuf};

use crate::config::ShellConfig;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellSpec {
    pub program: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellSource {
    Config,
    EnvVar,
    BesideExecutable,
    Path,
    /// niu was not found; a system shell is used instead (UI should show a notice).
    SystemFallback,
}

#[derive(Debug, Clone)]
pub struct ResolvedShell {
    pub spec: ShellSpec,
    pub source: ShellSource,
}

#[cfg(windows)]
const NIU_NAMES: &[&str] = &["niu.exe"];
#[cfg(not(windows))]
const NIU_NAMES: &[&str] = &["niu"];

pub fn resolve_shell(cfg: &ShellConfig) -> ResolvedShell {
    let args = cfg.args.clone();
    let mk = |program: String, source| ResolvedShell { spec: ShellSpec { program, args: args.clone() }, source };

    if let Some(p) = cfg.program.as_deref().filter(|p| !p.trim().is_empty()) {
        let resolved = if has_separator(p) {
            p.to_string()
        } else {
            find_in_path(p, &path_dirs(), &pathext()).map(path_str).unwrap_or_else(|| p.to_string())
        };
        return mk(resolved, ShellSource::Config);
    }
    if let Some(p) = std::env::var("NIU_SHELL").ok().filter(|p| !p.trim().is_empty()) {
        return mk(p, ShellSource::EnvVar);
    }
    if let Some(exe) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        for dir in [exe.clone(), exe.join("niubash"), exe.join("bin")] {
            for name in NIU_NAMES {
                let cand = dir.join(name);
                if cand.is_file() {
                    return mk(path_str(cand), ShellSource::BesideExecutable);
                }
            }
        }
    }
    for name in NIU_NAMES {
        if let Some(p) = find_in_path(name, &path_dirs(), &pathext()) {
            return mk(path_str(p), ShellSource::Path);
        }
    }
    mk(system_shell(), ShellSource::SystemFallback)
}

fn system_shell() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into())
    }
}

fn has_separator(p: &str) -> bool {
    p.contains('/') || p.contains('\\')
}

fn path_str(p: PathBuf) -> String {
    p.to_string_lossy().into_owned()
}

fn path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH").map(|v| std::env::split_paths(&v).collect()).unwrap_or_default()
}

fn pathext() -> Vec<String> {
    #[cfg(windows)]
    {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
            .collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Searches `dirs` for `name`, trying each `pathext` suffix when `name` has no extension.
pub fn find_in_path(name: &str, dirs: &[PathBuf], pathext: &[String]) -> Option<PathBuf> {
    let has_ext = Path::new(name).extension().is_some();
    for dir in dirs {
        let direct = dir.join(name);
        if direct.is_file() && (has_ext || pathext.is_empty()) {
            return Some(direct);
        }
        if !has_ext {
            for ext in pathext {
                let cand = dir.join(format!("{name}{ext}"));
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_in_path_with_and_without_pathext() {
        let dir = std::env::temp_dir().join(format!("niu-shell-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("niu.exe"), b"").unwrap();
        std::fs::write(dir.join("plain"), b"").unwrap();

        let dirs = vec![PathBuf::from("/definitely/not/here"), dir.clone()];
        assert_eq!(find_in_path("niu", &dirs, &[".exe".into()]), Some(dir.join("niu.exe")));
        assert_eq!(find_in_path("niu.exe", &dirs, &[]), Some(dir.join("niu.exe")));
        assert_eq!(find_in_path("plain", &dirs, &[]), Some(dir.join("plain")));
        assert_eq!(find_in_path("missing", &dirs, &[".exe".into()]), None);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn explicit_config_wins() {
        let cfg = ShellConfig { program: Some("C:\\x\\niu.exe".into()), args: vec!["--login".into()], ..Default::default() };
        let r = resolve_shell(&cfg);
        assert_eq!(r.source, ShellSource::Config);
        assert_eq!(r.spec.program, "C:\\x\\niu.exe");
        assert_eq!(r.spec.args, vec!["--login"]);
    }
}
