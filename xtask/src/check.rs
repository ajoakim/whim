//! `check-default`: build and lint the configuration `cargo build` gets when nobody
//! passes `--features`.
//!
//! `syntax` is opt-in, so a helper only the highlighted code path reaches compiles to
//! dead code here and nowhere else. `cargo build` alone just warns about it and carries
//! on, and a developer whose loop runs `cargo clippy --features syntax` never compiles
//! this configuration at all. The clippy step is the gate; the build step proves the
//! default configuration still links, which clippy never does.
use std::process::{Command, ExitCode};

const HELP: &str = "cargo xtask check-default
  Builds the default features (no `syntax`), then lints them with warnings denied.
  Exits 1 on the first failing command. Run it before pushing.";

/// Run in order. Neither command names a feature set: this *is* the default build.
///
/// `--exclude xtask` because `cargo run -p xtask` holds `xtask.exe` open and a build
/// that relinks it fails on Windows with \"failed to remove file\". CI's clippy step,
/// which does not link, is what lints xtask itself.
const STEPS: [&[&str]; 2] = [
    &[
        "build",
        "--workspace",
        "--exclude",
        "xtask",
        "--all-targets",
        "--locked",
    ],
    &[
        "clippy",
        "--workspace",
        "--exclude",
        "xtask",
        "--all-targets",
        "--locked",
        "--",
        "-D",
        "warnings",
    ],
];

pub fn run(mut args: lexopt::Parser) -> ExitCode {
    use lexopt::prelude::*;
    let mut help = false;
    while let Some(arg) = args.next().transpose() {
        match arg {
            Ok(Long("help") | Short('h')) => help = true,
            Ok(other) => {
                eprintln!("error: {}\n{HELP}", other.unexpected());
                return ExitCode::from(2);
            }
            Err(e) => {
                eprintln!("error: {e}\n{HELP}");
                return ExitCode::from(2);
            }
        }
    }
    if help {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    for argv in STEPS {
        println!("check-default: cargo {}", argv.join(" "));
        let status = Command::new(&cargo)
            .args(argv)
            .current_dir(crate::workspace_root())
            .status();
        match status {
            Ok(status) if status.success() => {}
            Ok(status) => {
                eprintln!("check-default: `cargo {}` failed ({status})", argv[0]);
                return ExitCode::from(1);
            }
            Err(e) => {
                eprintln!("check-default: could not run cargo: {e}");
                return ExitCode::from(1);
            }
        }
    }
    println!("check-default: default features build and lint clean");
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::STEPS;

    /// The whole contract, in one place: the default configuration, a linker, and the
    /// deny flag that turns a dead helper into a failure instead of a warning.
    #[test]
    fn steps_build_and_lint_the_default_configuration() {
        let [build, clippy] = STEPS;
        assert_eq!(build[0], "build");
        assert_eq!(clippy[0], "clippy");
        for argv in STEPS {
            assert!(
                !argv.contains(&"--features") && !argv.contains(&"--no-default-features"),
                "check-default must run the default features: {argv:?}"
            );
            assert!(
                argv.windows(2).any(|pair| pair == ["--exclude", "xtask"]),
                "the workspace scope has to skip the running crate: {argv:?}"
            );
        }
        assert!(
            clippy.windows(2).any(|pair| pair == ["--", "-D"]),
            "without `-D warnings` a dead helper only warns: {clippy:?}"
        );
    }
}
