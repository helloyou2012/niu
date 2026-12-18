//! ConPTY smoke test (runs on Windows CI only).
#![cfg(windows)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use niu_term::shell::ShellSpec;
use niu_term::{Config, Session, SessionEvent, SessionOptions, Theme};

#[test]
fn conpty_runs_cmd_and_renders_output() {
    let handler = Arc::new(Mutex::new(|_e: SessionEvent| {}));
    let h = handler.clone();
    let shell = ShellSpec { program: "cmd.exe".into(), args: vec!["/c".into(), "echo niu-conpty-ok".into()] };
    let opts = SessionOptions::from_config(&Config::default(), shell, 80, 24, 8, 16);
    let session = Session::spawn(opts, Theme::default(), Arc::new(move |e| (h.lock().unwrap())(e))).expect("spawn ConPTY");

    let theme = Theme::default();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let snap = session.snapshot(&theme);
        if (0..snap.rows).any(|r| snap.line_text(r).contains("niu-conpty-ok")) {
            return;
        }
        assert!(Instant::now() < deadline, "no output from ConPTY within 15s");
        std::thread::sleep(Duration::from_millis(50));
    }
}
