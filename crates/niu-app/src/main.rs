#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod actions;
mod convert;
mod embedded;
mod keymap;
mod terminal_element;
mod terminal_view;
mod workspace;

use std::process::ExitCode;

use gpui::App;
use gpui_platform::application;
use niu_term::Config;

use actions::*;

const HELP: &str = "niu-terminal — gpui terminal for niubash

USAGE:
  niu-terminal [OPTIONS]

OPTIONS:
  --color-test            print an ANSI color/attribute test pattern and exit
  --print-default-config  print the commented default config.toml and exit
  --config-path           print the config file location and exit
  -V, --version           print version
  -h, --help              print this help";

/// Handles CLI flags that do not need a window. Returns `true` if the process should exit.
fn handle_cli() -> bool {
    let Some(arg) = std::env::args().nth(1) else { return false };
    match arg.as_str() {
        "--color-test" => print!("{}", niu_term::colortest::render()),
        "--print-default-config" => print!("{}", niu_term::config::DEFAULT_CONFIG_TOML),
        "--config-path" => match Config::default_path() {
            Some(p) => println!("{}", p.display()),
            None => eprintln!("no config directory available"),
        },
        "-V" | "--version" => println!("niu-terminal {}", env!("CARGO_PKG_VERSION")),
        "-h" | "--help" => println!("{HELP}"),
        other => {
            eprintln!("unknown option `{other}`\n\n{HELP}");
            std::process::exit(2);
        }
    }
    true
}

fn main() -> ExitCode {
    // Same executable, two modes: shell (niubash) or window.
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if embedded::wants_shell_mode(&args) {
        return embedded::run_shell(args);
    }
    if handle_cli() {
        return ExitCode::SUCCESS;
    }
    let loaded = Config::load();
    if loaded.path.as_ref().is_some_and(|p| !p.exists()) {
        // First run: drop a commented template so the options are discoverable.
        let _ = Config::write_default_if_missing();
    }

    application().run(move |cx: &mut App| {
        let key_warnings = keymap::apply(cx, &loaded.config.keybindings);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_window_closed(|cx, _id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        workspace::open_window(cx, loaded, key_warnings, None);
        cx.activate(true);
    });
    ExitCode::SUCCESS
}
