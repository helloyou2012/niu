//! End-to-end tests against a real PTY. On Windows the same `Session` code path runs on ConPTY;
//! these tests use `/bin/sh` so they run on Linux/macOS CI.
#![cfg(unix)]

use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use niu_term::session::SearchStatus;
use niu_term::shell::ShellSpec;
use niu_term::{Config, GridPos, Key, Mods, SelectionKind, Session, SessionEvent, SessionOptions, Theme};

fn spawn(script: &str) -> (Arc<Session>, Receiver<SessionEvent>) {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let handler = Arc::new(move |e: SessionEvent| {
        let _ = tx.lock().unwrap().send(e);
    });
    let shell = ShellSpec { program: "/bin/sh".into(), args: vec!["-c".into(), script.into()] };
    let mut opts = SessionOptions::from_config(&Config::default(), shell, 80, 24, 8, 16);
    opts.working_directory = Some(std::env::temp_dir());
    let s = Session::spawn(opts, Theme::default(), handler).expect("spawn");
    (s, rx)
}

fn wait_until(s: &Session, what: &str, pred: impl Fn(&niu_term::Snapshot) -> bool) -> niu_term::Snapshot {
    let theme = Theme::default();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let snap = s.snapshot(&theme);
        if pred(&snap) {
            return snap;
        }
        if Instant::now() > deadline {
            let dump: Vec<String> = (0..snap.rows).map(|r| snap.line_text(r)).filter(|l| !l.is_empty()).collect();
            panic!("timed out waiting for {what}; screen was: {dump:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn screen_has(snap: &niu_term::Snapshot, needle: &str) -> bool {
    (0..snap.rows).any(|r| snap.line_text(r).contains(needle))
}

#[test]
fn shows_program_output_and_coalesces_wakeups() {
    let (s, rx) = spawn("printf 'hello\\r\\nworld\\r\\n'; sleep 2");
    let snap = wait_until(&s, "hello/world", |sn| sn.line_text(0) == "hello" && sn.line_text(1) == "world");
    assert_eq!(snap.cols, 80);
    assert!(rx.try_recv().is_ok(), "at least one Wakeup must have been delivered");
}

#[test]
fn keyboard_input_round_trips_through_the_tty() {
    let (s, _rx) = spawn("cat");
    s.send_text("abc");
    wait_until(&s, "echoed abc", |sn| sn.line_text(0) == "abc");
    assert!(s.send_key(Key::Named(niu_term::NamedKey::Enter), Mods::NONE));
    // cat echoes the line back: tty echo on row 0, cat's output on row 1
    wait_until(&s, "cat output", |sn| sn.line_text(0) == "abc" && sn.line_text(1) == "abc");
}

#[test]
fn resize_reaches_the_child() {
    let (s, _rx) = spawn("sleep 0.5; stty size; sleep 2");
    s.resize(100, 30, 9, 18);
    wait_until(&s, "stty size 30 100", |sn| screen_has(sn, "30 100"));
    assert_eq!(s.size(), (100, 30));
}

#[test]
fn child_exit_code_is_reported() {
    let (_s, rx) = spawn("exit 3");
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(SessionEvent::ChildExit(code)) => {
                assert_eq!(code, 3);
                return;
            }
            Ok(_) => {}
            Err(_) if Instant::now() > deadline => panic!("no ChildExit event"),
            Err(_) => {}
        }
    }
}

#[test]
fn title_osc_is_forwarded() {
    let (_s, rx) = spawn("printf '\\033]0;my title\\007'; sleep 2");
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(SessionEvent::Title(t)) => {
                assert_eq!(t, "my title");
                return;
            }
            Ok(_) => {}
            Err(_) if Instant::now() > deadline => panic!("no Title event"),
            Err(_) => {}
        }
    }
}

#[test]
fn selection_copies_text() {
    let (s, _rx) = spawn("printf 'select this text\\r\\n'; sleep 2");
    wait_until(&s, "text", |sn| sn.line_text(0) == "select this text");
    s.selection_start(SelectionKind::Simple, GridPos { col: 7, row: 0 }, false);
    s.selection_update(GridPos { col: 10, row: 0 }, true);
    assert_eq!(s.selection_text().as_deref(), Some("this"));
    s.selection_start(SelectionKind::Line, GridPos { col: 3, row: 0 }, false);
    assert!(s.selection_text().unwrap().starts_with("select this text"));
    s.selection_clear();
    assert!(!s.has_selection());
}

#[test]
fn double_click_selects_a_word() {
    let (s, _rx) = spawn("printf 'alpha beta gamma\\r\\n'; sleep 2");
    wait_until(&s, "text", |sn| sn.line_text(0) == "alpha beta gamma");
    s.selection_start(SelectionKind::Word, GridPos { col: 8, row: 0 }, false);
    assert_eq!(s.selection_text().as_deref(), Some("beta"));
}

#[test]
fn search_finds_navigates_and_highlights() {
    let (s, _rx) = spawn("printf 'foo bar\\r\\nbaz FOO\\r\\nqux foo\\r\\n'; sleep 2");
    wait_until(&s, "3 lines", |sn| sn.line_text(2) == "qux foo");

    let st = s.search_set("foo", false, false);
    assert_eq!(st.total, 3, "{st:?}");
    assert_eq!(st.current, Some(0));
    let st = s.search_set("foo", true, false);
    assert_eq!(st.total, 2);

    assert_eq!(s.search_step(true).current, Some(1));
    assert_eq!(s.search_step(true).current, Some(0), "wraps around");
    assert_eq!(s.search_step(false).current, Some(1), "backwards wraps");

    let theme = Theme::default();
    let snap = s.snapshot(&theme);
    assert!(
        snap.lines[0].bgs.iter().any(|b| b.color == theme.current_match_bg || b.color == theme.match_bg),
        "matches are highlighted: {:?}",
        snap.lines[0].bgs
    );

    let bad = s.search_set("(", false, true);
    assert!(bad.error.is_some());
    assert_eq!(s.search_set("", false, false), SearchStatus::default());
    assert!(!s.search_active());
}

#[test]
fn urls_are_detected_on_screen() {
    let (s, _rx) = spawn("printf 'docs at https://example.com/x, ok\\r\\n'; sleep 2");
    wait_until(&s, "text", |sn| sn.line_text(0).contains("https://example.com/x"));
    assert_eq!(s.url_at(GridPos { col: 12, row: 0 }).as_deref(), Some("https://example.com/x"));
    assert_eq!(s.url_at(GridPos { col: 1, row: 0 }), None);
}

#[test]
fn osc8_hyperlinks_are_returned() {
    let (s, _rx) = spawn("printf '\\033]8;;https://rust-lang.org\\033\\\\click\\033]8;;\\033\\\\ me\\r\\n'; sleep 2");
    wait_until(&s, "text", |sn| sn.line_text(0) == "click me");
    assert_eq!(s.url_at(GridPos { col: 2, row: 0 }).as_deref(), Some("https://rust-lang.org"));
    assert_eq!(s.url_at(GridPos { col: 6, row: 0 }), None);
}

#[test]
fn scrollback_and_wheel_scroll_history() {
    let (s, _rx) = spawn("i=0; while [ $i -lt 60 ]; do echo line$i; i=$((i+1)); done; sleep 3");
    wait_until(&s, "last line", |sn| screen_has(sn, "line59"));
    let theme = Theme::default();
    assert!(s.snapshot(&theme).history_size > 30);
    s.wheel(5, GridPos { col: 0, row: 0 }, Mods::NONE);
    let snap = s.snapshot(&theme);
    assert_eq!(snap.display_offset, 5);
    s.scroll_to_top();
    assert_eq!(s.snapshot(&theme).line_text(0), "line0");
    s.scroll_to_bottom();
    assert_eq!(s.snapshot(&theme).display_offset, 0);
}

#[test]
fn bracketed_paste_is_wrapped_when_enabled() {
    // The program enables bracketed paste, then cat -v makes control bytes visible.
    let (s, _rx) = spawn("printf '\\033[?2004h'; stty -echo; exec cat -v");
    wait_until(&s, "bracketed mode", |_| s.mode().contains(niu_term::TermMode::BRACKETED_PASTE));
    s.paste("hi");
    s.send_key(Key::Named(niu_term::NamedKey::Enter), Mods::NONE);
    wait_until(&s, "wrapped paste", |sn| screen_has(sn, "^[[200~hi^[[201~"));
    assert!(!s.paste_needs_confirmation("a\nb"), "bracketed paste is safe");
}

#[test]
fn dropping_the_session_terminates_the_child() {
    let (s, _rx) = spawn("sleep 30");
    std::thread::sleep(Duration::from_millis(200));
    let t = Instant::now();
    drop(s);
    assert!(t.elapsed() < Duration::from_secs(5), "drop must not hang");
}

#[test]
fn sixel_from_a_real_program_becomes_image_tiles() {
    let (s, _rx) = spawn("printf 'x\\033Pq#1;2;100;0;0#1!24~-#1!24~\\033\\\\y\\r\\n'; sleep 3");
    let snap = wait_until(&s, "image tiles", |sn| !sn.tiles.is_empty());
    // 24x12 px with 8x16 cells -> 3 columns x 1 row, placed after the 'x'
    assert_eq!(snap.tiles.len(), 3, "{:?}", snap.tiles);
    assert_eq!((snap.tiles[0].row, snap.tiles[0].col), (0, 1));
    let placement = s.image(snap.tiles[0].id).expect("placement stored");
    assert_eq!((placement.data.width, placement.data.height), (24, 12));
    assert_eq!(&placement.data.rgba[..4], &[255, 0, 0, 255]);
    assert_eq!(snap.line_text(0), "x");
    assert!(screen_has(&snap, "y"), "text continues below the image");
}

#[test]
fn kitty_graphics_query_gets_a_reply_through_the_pty() {
    let (s, _rx) = spawn("stty raw -echo; printf '\\033_Ga=q,i=31,f=24,s=1,v=1;AAAA\\033\\\\'; head -c 12 | cat -v; sleep 2");
    wait_until(&s, "kitty reply echoed by the program", |sn| screen_has(sn, "^[_Gi=31;OK^[\\"));
}

#[test]
fn osc7_cwd_event_is_delivered() {
    let (_s, rx) = spawn("printf '\\033]7;file://host/tmp/niu%%20dir\\007'; sleep 2");
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(SessionEvent::Cwd(p)) => {
                assert_eq!(p, "/tmp/niu dir");
                return;
            }
            Ok(_) => {}
            Err(_) if Instant::now() > deadline => panic!("no Cwd event"),
            Err(_) => {}
        }
    }
}

#[test]
fn session_cwd_follows_the_process_on_linux() {
    let (s, _rx) = spawn("cd /usr && sleep 3");
    std::thread::sleep(Duration::from_millis(500));
    #[cfg(target_os = "linux")]
    assert_eq!(s.cwd().as_deref(), Some("/usr"));
    #[cfg(not(target_os = "linux"))]
    let _ = s;
}

#[test]
fn image_bitmaps_are_freed_once_their_cells_are_gone() {
    let (s, _rx) = spawn("printf 'a\\033Pq#1;2;100;0;0#1!16~\\033\\\\\\r\\n'; sleep 1; printf '\\033[H\\033[2J\\033[3J'; sleep 3");
    wait_until(&s, "image tiles", |sn| !sn.tiles.is_empty());
    let id = s.snapshot(&Theme::default()).tiles[0].id;
    assert!(s.image(id).is_some());
    assert_eq!(s.gc_images(), 0, "still on screen: kept");
    wait_until(&s, "screen cleared", |sn| sn.tiles.is_empty());
    assert_eq!(s.gc_images(), 1, "no placeholder cells left anywhere");
    assert!(s.image(id).is_none());
}

#[test]
fn osc133_prompts_are_marked_and_navigable() {
    // three "prompts" separated by 40 lines of output each, so earlier ones scroll into history
    let script = "for n in 1 2 3; do printf '\\033]133;A\\007PROMPT-%s$ cmd\\r\\n' $n; i=0; while [ $i -lt 40 ]; do echo out$n-$i; i=$((i+1)); done; done; sleep 4";
    let (s, _rx) = spawn(script);
    wait_until(&s, "all output", |sn| screen_has(sn, "out3-39"));
    let marks = s.prompt_lines();
    assert_eq!(marks.len(), 3, "{marks:?}");
    assert!(marks.windows(2).all(|w| w[0] < w[1]) && marks[0] < 0, "earlier prompts live in scrollback: {marks:?}");

    let theme = Theme::default();
    assert_eq!(s.snapshot(&theme).display_offset, 0);
    assert!(s.jump_prompt(true), "previous prompt exists");
    let snap = s.snapshot(&theme);
    assert!(snap.display_offset > 0);
    assert!(snap.line_text(0).starts_with("PROMPT-3") || snap.line_text(0).starts_with("PROMPT-2"), "{:?}", snap.line_text(0));
    let first_stop = snap.line_text(0);
    assert!(s.jump_prompt(true));
    assert_ne!(s.snapshot(&theme).line_text(0), first_stop, "moves to an earlier prompt");
    assert!(s.jump_prompt(false), "and back down");
    // walking forward long enough reaches the bottom
    for _ in 0..5 {
        s.jump_prompt(false);
    }
    assert_eq!(s.snapshot(&theme).display_offset, 0);
}
