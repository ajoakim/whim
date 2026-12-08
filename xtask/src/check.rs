//! `check-default`: build and lint the configuration `cargo build` gets when nobody
//! passes `--features`.
//!
//! `syntax` is opt-in, so a helper only the highlighted code path reaches compiles to
//! dead code here and nowhere else. `cargo build` alone just warns about it and carries
//! on, and a developer whose loop runs `cargo clippy --features syntax` never compiles
//! this configuration at all. Both commands below use the default features, and the
//! clippy step denies warnings, so anything left unused by a feature gate fails here.
use std::process::{Command, ExitCode};

const HELP: &str = "cargo xtask check-default
  Builds and lints the workspace with the default features (no `syntax`) and fails on
  any warning. Exits 1 on the first failing command. Run it before pushing.";

/// `--workspace` minus this crate. `cargo run -p xtask` holds `xtask.exe` open, so a
/// build that wants to relink it dies with \"failed to remove file\" on Windows; CI's
/// clippy step is what lints xtask itself.
const SCOPE: [&str; 3] = ["--workspace", "--exclude", "xtask"];

/// Run in order. Neither command may name a feature set: this *is* the default build.
fn steps() -> [Vec<&'static str>; 2] {
    let build = ["build"]
        .into_iter()
        .chain(SCOPE)
        .chain(["--all-targets", "--locked"])
        .collect();
    let clippy = ["clippy"]
        .into_iter()
        .chain(SCOPE)
        .chain(["--all-targets", "--locked", "--", "-D", "warnings"])
        .collect();
    [build, clippy]
}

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
    for argv in steps() {
        println!("check-default: cargo {}", argv.join(" "));
        let status = Command::new(&cargo)
            .args(&argv)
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
    use super::steps;

    /// The point of the task is the configuration nobody names: if a step grew a
    /// feature flag it would stop covering the default build at all.
    #[test]
    fn steps_never_pick_a_feature_set() {
        for argv in steps() {
            assert!(
                !argv.contains(&"--features") && !argv.contains(&"--no-default-features"),
                "check-default must run the default features: {argv:?}"
            );
        }
    }

    /// Dropping the exclusion makes the task fail on Windows before it checks anything,
    /// because the running `xtask.exe` cannot be replaced.
    #[test]
    fn steps_skip_the_running_xtask_crate() {
        for argv in steps() {
            assert!(
                argv.windows(2).any(|pair| pair == ["--exclude", "xtask"]),
                "the workspace scope has to skip xtask: {argv:?}"
            );
        }
    }

    #[test]
    fn clippy_denies_warnings() {
        let clippy = steps()[1].clone();
        assert_eq!(clippy[0], "clippy");
        assert!(
            clippy.windows(2).any(|pair| pair == ["--", "-D"]),
            "without `-D warnings` a dead helper only warns: {clippy:?}"
        );
    }
}
