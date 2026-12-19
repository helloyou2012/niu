//! niubash embedded in this executable.
//!
//! One binary, two modes. In GUI mode it is the terminal window. In shell mode it *is* niubash
//! (rubash engine + niubash REPL, vendored as the `niubash` crate) and runs inside a pane's PTY.
//! The shell stays a child process of the window — every terminal needs that so each pane can own
//! a PTY — but it is this same program, so there is nothing else to install or locate.

use std::ffi::OsString;
use std::process::ExitCode;

use niu_term::shell::ShellSpec;

/// Explicit shell-mode switch (used on platforms where the shell runs from the GUI binary itself).
pub const SHELL_FLAG: &str = "--niu-shell";

const GUI_FLAGS: &[&str] =
    &["--color-test", "--print-default-config", "--config-path", "-V", "--version", "-h", "--help"];

/// Lower-cased file stem of a program path; understands both `/` and `\\` regardless of platform
/// (a Windows path can reach us on any host, e.g. through a forwarding shim).
fn stem_lower(p: &str) -> String {
    let name = p.rsplit(['/', '\\']).next().unwrap_or(p);
    let stem = match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    };
    stem.to_ascii_lowercase()
}

/// Should this invocation run the shell instead of opening a window?
///
/// * invoked under a shell name (`niu`, `bash`, `sh`) — how the console twin and niubash's
///   `bash`/`sh` shims reach us;
/// * `--niu-shell` as the first argument;
/// * any argument that is not one of our own CLI flags (`-c cmd`, `script.sh`, …) — a shim that
///   forwards to `NIU_SHELL` must never pop up a window.
pub fn wants_shell_mode(args: &[OsString]) -> bool {
    let Some(argv0) = args.first() else { return false };
    if matches!(stem_lower(&argv0.to_string_lossy()).as_str(), "niu" | "bash" | "sh") {
        return true;
    }
    match args.get(1).map(|a| a.to_string_lossy().into_owned()) {
        None => false,
        Some(a) if a == SHELL_FLAG => true,
        Some(a) => !GUI_FLAGS.contains(&a.as_str()),
    }
}

/// Runs niubash with this process's arguments (minus `--niu-shell`) and returns its exit code.
pub fn run_shell(args: Vec<OsString>) -> ExitCode {
    let mut argv: Vec<OsString> = vec!["niu".into()];
    let mut rest = args.into_iter().skip(1).peekable();
    if rest.peek().is_some_and(|a| a.to_string_lossy() == SHELL_FLAG) {
        rest.next();
    }
    argv.extend(rest);
    niubash::niu_main_with_args(argv)
}

/// What to launch in a new pane: the program, plus extra environment for it.
pub struct EmbeddedShell {
    pub spec: ShellSpec,
    pub env: Vec<(String, String)>,
}

/// The built-in shell for this platform, or `None` if it cannot be set up (the caller then falls
/// back to an external `niu` / the system shell).
pub fn embedded_shell() -> Option<EmbeddedShell> {
    let exe = std::env::current_exe().ok()?;
    #[cfg(windows)]
    {
        // A GUI-subsystem process has no console, so it cannot run inside a ConPTY. Run the
        // console-subsystem twin of this very executable instead.
        let twin = console_twin::ensure(&exe)?;
        let mut env = Vec::new();
        // niubash looks for `winuxcmd\usr\bin` next to *its own* exe; point it at ours when the
        // twin could not be placed next to us.
        if twin.parent() != exe.parent() {
            if let Some(dir) = exe.parent().map(|d| d.join("winuxcmd").join("usr").join("bin")) {
                if dir.is_dir() {
                    env.push(("WINUXCMD_PATH".to_string(), dir.to_string_lossy().into_owned()));
                }
            }
        }
        Some(EmbeddedShell { spec: ShellSpec { program: twin.to_string_lossy().into_owned(), args: vec![] }, env })
    }
    #[cfg(not(windows))]
    {
        Some(EmbeddedShell {
            spec: ShellSpec { program: exe.to_string_lossy().into_owned(), args: vec![SHELL_FLAG.into()] },
            env: Vec::new(),
        })
    }
}

#[cfg(any(windows, test))]
/// Flips a PE image's Subsystem field between GUI (2) and console (3). Pure byte manipulation so it
/// is testable on every platform.
pub fn set_pe_subsystem(image: &mut [u8], subsystem: u16) -> Result<(), &'static str> {
    let rd32 = |b: &[u8], o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]));
    if image.get(0..2) != Some(b"MZ") {
        return Err("not a PE image (no MZ header)");
    }
    let pe = rd32(image, 0x3c).ok_or("truncated DOS header")? as usize;
    if image.get(pe..pe + 4) != Some(b"PE\0\0") {
        return Err("bad PE signature");
    }
    // PE signature (4) + COFF header (20) = optional header; Subsystem sits 68 bytes into it for
    // both PE32 and PE32+.
    let off = pe + 24 + 68;
    let slot = image.get_mut(off..off + 2).ok_or("truncated optional header")?;
    slot.copy_from_slice(&subsystem.to_le_bytes());
    Ok(())
}

#[cfg(any(windows, test))]
pub fn pe_subsystem(image: &[u8]) -> Option<u16> {
    let pe = u32::from_le_bytes(image.get(0x3c..0x40)?.try_into().ok()?) as usize;
    let off = pe + 24 + 68;
    Some(u16::from_le_bytes(image.get(off..off + 2)?.try_into().ok()?))
}

#[cfg(windows)]
mod console_twin {
    use std::path::{Path, PathBuf};

    use super::{pe_subsystem, set_pe_subsystem};

    const CONSOLE: u16 = 3;

    /// Returns the path of `niu.exe`: this executable with the console subsystem, created next to
    /// it (or under %LOCALAPPDATA% when that directory is not writable) and refreshed whenever
    /// the original changes.
    pub fn ensure(exe: &Path) -> Option<PathBuf> {
        let src = std::fs::read(exe).ok()?;
        if pe_subsystem(&src) == Some(CONSOLE) {
            return Some(exe.to_path_buf()); // already a console build (e.g. a debug build)
        }
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("niu.exe"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            candidates.push(PathBuf::from(local).join("niu-terminal").join("bin").join("niu.exe"));
        }
        let mut patched: Option<Vec<u8>> = None;
        for target in candidates {
            if let Ok(existing) = std::fs::read(&target) {
                // Up to date iff identical to what we would write.
                let want = patched.get_or_insert_with(|| {
                    let mut b = src.clone();
                    let _ = set_pe_subsystem(&mut b, CONSOLE);
                    b
                });
                if existing == *want {
                    return Some(target);
                }
            }
            let want = match patched.take() {
                Some(b) => b,
                None => {
                    let mut b = src.clone();
                    set_pe_subsystem(&mut b, CONSOLE).ok()?;
                    b
                }
            };
            if write_atomic(&target, &want).is_ok() {
                return Some(target);
            }
            patched = Some(want);
        }
        None
    }

    fn write_atomic(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = target.with_extension("exe.tmp");
        std::fs::write(&tmp, bytes)?;
        // A running twin cannot be replaced; keep the old one in that case.
        std::fs::rename(&tmp, target).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn mode_selection() {
        assert!(!wants_shell_mode(&os(&["niu-terminal"])));
        assert!(!wants_shell_mode(&os(&["niu-terminal.exe", "--version"])));
        assert!(!wants_shell_mode(&os(&["C:\\x\\niu-terminal.exe", "--config-path"])));
        assert!(wants_shell_mode(&os(&["niu-terminal", "--niu-shell"])));
        assert!(wants_shell_mode(&os(&["niu-terminal", "-c", "echo hi"])));
        assert!(wants_shell_mode(&os(&["niu-terminal", "script.sh"])));
        assert!(wants_shell_mode(&os(&["C:\\x\\niu.exe"])));
        assert!(wants_shell_mode(&os(&["/bin/BASH"])));
        assert!(wants_shell_mode(&os(&["sh.exe", "-l"])));
    }

    fn fake_pe(subsystem: u16) -> Vec<u8> {
        let mut b = vec![0u8; 0x200];
        b[0..2].copy_from_slice(b"MZ");
        b[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        let off = 0x80 + 24 + 68;
        b[off..off + 2].copy_from_slice(&subsystem.to_le_bytes());
        b
    }

    #[test]
    fn pe_subsystem_patch() {
        let mut img = fake_pe(2);
        assert_eq!(pe_subsystem(&img), Some(2));
        set_pe_subsystem(&mut img, 3).unwrap();
        assert_eq!(pe_subsystem(&img), Some(3));
        // nothing else changed
        let mut expect = fake_pe(2);
        let off = 0x80 + 24 + 68;
        expect[off] = 3;
        assert_eq!(img, expect);
        assert!(set_pe_subsystem(&mut [0u8; 8], 3).is_err());
        assert!(set_pe_subsystem(&mut vec![b'M', b'Z', 0, 0], 3).is_err());
    }
}
