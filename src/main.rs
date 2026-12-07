// GUI subsystem in every profile: a console-subsystem debug build flashes a console
// window before the GUI appears when the exe is launched from Explorer. Debug builds
// that are started from a terminal attach to that terminal instead (see
// `attach_dev_console`), so `cargo run` and `println!` diagnostics still work.
#![windows_subsystem = "windows"]

use whim::args::{USAGE, parse_args};
use whim::backend::BACKEND;
use whim::bench::StartupClock;
use whim::icon::window_icon;

/// Release builds use the GUI subsystem, so `--help`/`--version`/usage errors would print
/// nowhere. Attach to the parent console (if any) and point unset std handles at it.
#[cfg(windows)]
fn attach_parent_console() {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
        SetStdHandle,
    };
    // SAFETY: plain Win32 console calls; handles passed to SetStdHandle are owned raw
    // handles that are intentionally leaked for the life of the process.
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return;
        }
        for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let h = GetStdHandle(which);
            // Keep redirections (pipes/files) that the parent already set up.
            if !h.is_null() && h != INVALID_HANDLE_VALUE {
                continue;
            }
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
                SetStdHandle(which, f.into_raw_handle() as _);
            }
        }
    }
}

#[cfg(not(windows))]
fn attach_parent_console() {}

/// Debug builds keep their terminal diagnostics without owning a console: when one is
/// launched from cmd/PowerShell (or `cargo run`), reattach to that console at startup so
/// `println!`/`eprintln!` and panics still land in the terminal. A double-clicked build
/// has no parent console, so nothing is shown. Release builds stay detached: attaching
/// there would make closing the terminal kill the running editor.
#[cfg(all(windows, debug_assertions))]
fn attach_dev_console() {
    attach_parent_console();
}

#[cfg(not(all(windows, debug_assertions)))]
fn attach_dev_console() {}

fn main() -> eframe::Result {
    attach_dev_console();
    #[cfg(feature = "syntax")]
    if std::env::var_os("WHIM_SYNTAX_PROBE").is_some()
        && let Err(error) = whim::syntax::size_probe()
    {
        eprintln!("syntax probe failed: {error}");
        std::process::exit(1);
    }
    let t0 = std::time::Instant::now();
    let args = match parse_args(std::env::args_os().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            attach_parent_console();
            eprintln!("{e}\n{USAGE}");
            std::process::exit(2);
        }
    };
    if args.help {
        attach_parent_console();
        println!("{USAGE}");
        return Ok(());
    }
    if args.version {
        attach_parent_console();
        println!("whim {} ({BACKEND})", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if let Some(secs) = args.bench_exit_after {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(secs));
            std::process::exit(0);
        });
    }
    let bench_options = args.bench_options();
    let initial_paths = args.paths;
    // A second launch forwards into the running instance. Bench runs bypass this
    // so CI can start many processes at once; help/version already returned.
    let incoming = if args.bench || args.bench_exit_after.is_some() {
        None
    } else {
        match whim::instance::acquire(&initial_paths) {
            Ok(whim::instance::Startup::Forwarded) => return Ok(()),
            Ok(whim::instance::Startup::Primary(rx)) => Some(rx),
            Err(error) => {
                attach_parent_console();
                eprintln!("whim: single-instance forwarding unavailable: {error}");
                None
            }
        }
    };
    let options = eframe::NativeOptions {
        renderer: whim::backend::renderer(),
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Whim")
            .with_app_id("whim")
            .with_icon(window_icon())
            .with_inner_size([1024.0, 720.0])
            .with_min_inner_size([480.0, 320.0]),
        // eframe's stub provider permanently caches "no glyph"; CJK needs the real one (D-07).
        system_font_fallback: false,
        ..Default::default()
    };
    let bench = args.bench;
    let ppp = args.ppp;
    eframe::run_native(
        "whim",
        options,
        Box::new(move |cc| {
            Ok(Box::new(whim::app::WhimApp::new(
                cc,
                initial_paths,
                incoming,
                StartupClock::new(t0, bench),
                bench,
                ppp,
                bench_options,
            )))
        }),
    )
}
