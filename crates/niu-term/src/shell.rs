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
    /// The shell compiled into the host executable (niubash embedded in niu-terminal).
    Embedded,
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
    resolve_shell_with_embedded(cfg, None)
}

/// Like [`resolve_shell`], but prefers the host's built-in shell (`embedded`) over any external
/// `niu` when neither `shell.program` nor `NIU_SHELL` names something else.
/// `embedded.args` are placed before `shell.args`.
pub fn resolve_shell_with_embedded(cfg: &ShellConfig, embedded: Option<ShellSpec>) -> ResolvedShell {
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
        // niubash exports NIU_SHELL=<its own exe>; for the embedded shell that is the host
        // binary itself, which must not be launched without its shell-mode arguments.
        let is_embedded = embedded.as_ref().is_some_and(|e| same_path(&e.program, &p));
        if !is_embedded {
            return mk(p, ShellSource::EnvVar);
        }
    }
    if let Some(e) = embedded {
        let mut all = e.args;
        all.extend(args.iter().cloned());
        return ResolvedShell { spec: ShellSpec { program: e.program, args: all }, source: ShellSource::Embedded };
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

fn same_path(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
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

    #[test]
    fn embedded_shell_is_preferred_and_args_are_ordered() {
        std::env::remove_var("NIU_SHELL");
        let cfg = ShellConfig { args: vec!["-l".into()], ..ShellConfig::default() };
        let embedded = ShellSpec { program: "/opt/niu-terminal".into(), args: vec!["--niu-shell".into()] };
        let r = resolve_shell_with_embedded(&cfg, Some(embedded));
        assert_eq!(r.source, ShellSource::Embedded);
        assert_eq!(r.spec.program, "/opt/niu-terminal");
        assert_eq!(r.spec.args, vec!["--niu-shell".to_string(), "-l".to_string()]);
    }

    #[test]
    fn config_program_beats_embedded() {
        let cfg = ShellConfig { program: Some("/bin/custom/sh".into()), ..ShellConfig::default() };
        let embedded = ShellSpec { program: "/opt/niu-terminal".into(), args: vec![] };
        let r = resolve_shell_with_embedded(&cfg, Some(embedded));
        assert_eq!(r.source, ShellSource::Config);
    }
}
