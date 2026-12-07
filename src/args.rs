//! Command-line parsing (lexopt, no clap).

use crate::bench::{BenchOptions, Workload};
use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Args {
    pub paths: Vec<PathBuf>,
    pub bench: bool,
    pub bench_exit_after: Option<u64>,
    pub bench_workload: Option<Workload>,
    pub bench_goto_line: Option<u64>,
    pub bench_query: Option<String>,
    pub bench_scroll_frames: Option<u32>,
    pub ppp: Option<f32>,
    pub help: bool,
    pub version: bool,
}

impl Args {
    /// Workload arguments handed to the app. Validation in [`parse_args`] makes
    /// these safe to use without re-checking in the UI.
    pub fn bench_options(&self) -> BenchOptions {
        BenchOptions {
            workload: self.bench_workload,
            goto_line: self.bench_goto_line.unwrap_or(1),
            query: self.bench_query.clone().unwrap_or_default(),
            scroll_frames: self.bench_scroll_frames.unwrap_or(120),
        }
    }
}

pub const USAGE: &str = "Usage: whim [PATH...] [--bench] [--bench-exit-after SECS] [--ppp FACTOR]\n       [--bench-workload open|goto|search|scroll] [--bench-goto-line N]\n       [--bench-query TEXT] [--bench-scroll-frames N]";

pub fn parse_args<I>(args: I) -> Result<Args, lexopt::Error>
where
    I: IntoIterator,
    I::Item: Into<OsString>,
{
    use lexopt::prelude::*;
    let mut out = Args::default();
    let mut parser = lexopt::Parser::from_args(args);
    while let Some(arg) = parser.next()? {
        match arg {
            Long("bench") => out.bench = true,
            Long("bench-exit-after") => out.bench_exit_after = Some(parser.value()?.parse()?),
            Long("bench-workload") => {
                let value = parser.value()?.string()?;
                out.bench_workload = Some(Workload::parse(&value).ok_or_else(|| {
                    lexopt::Error::Custom(
                        "--bench-workload must be one of open, goto, search, scroll".into(),
                    )
                })?);
            }
            Long("bench-goto-line") => out.bench_goto_line = Some(parser.value()?.parse()?),
            Long("bench-query") => out.bench_query = Some(parser.value()?.string()?),
            Long("bench-scroll-frames") => out.bench_scroll_frames = Some(parser.value()?.parse()?),
            Long("ppp") => {
                let v: f32 = parser.value()?.parse()?;
                if !(0.5..=4.0).contains(&v) {
                    return Err(lexopt::Error::Custom(
                        "--ppp must be within 0.5..=4.0".into(),
                    ));
                }
                out.ppp = Some(v);
            }
            Short('h') | Long("help") => out.help = true,
            Short('V') | Long("version") => out.version = true,
            Value(v) => out.paths.push(PathBuf::from(v)),
            _ => return Err(arg.unexpected()),
        }
    }
    if out.bench_workload.is_some() {
        if !out.bench {
            return Err(lexopt::Error::Custom(
                "--bench-workload requires --bench".into(),
            ));
        }
        if out.paths.is_empty() {
            return Err(lexopt::Error::Custom(
                "--bench-workload requires a PATH to open".into(),
            ));
        }
        match out.bench_workload {
            Some(Workload::Goto) if out.bench_goto_line.unwrap_or(0) == 0 => {
                return Err(lexopt::Error::Custom(
                    "--bench-workload=goto requires --bench-goto-line >= 1".into(),
                ));
            }
            Some(Workload::Search) if out.bench_query.as_deref().is_none_or(str::is_empty) => {
                return Err(lexopt::Error::Custom(
                    "--bench-workload=search requires a non-empty --bench-query".into(),
                ));
            }
            Some(Workload::Scroll) if out.bench_scroll_frames.unwrap_or(0) == 0 => {
                return Err(lexopt::Error::Custom(
                    "--bench-workload=scroll requires --bench-scroll-frames >= 1".into(),
                ));
            }
            _ => {}
        }
    } else if out.bench_goto_line.is_some()
        || out.bench_query.is_some()
        || out.bench_scroll_frames.is_some()
    {
        return Err(lexopt::Error::Custom(
            "--bench-goto-line/--bench-query/--bench-scroll-frames require --bench-workload".into(),
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_only() {
        let a = parse_args(["a.txt"]).unwrap();
        assert_eq!(a.paths, vec![PathBuf::from("a.txt")]);
        assert!(!a.bench);
    }

    #[test]
    fn bench_flags() {
        let a = parse_args(["--bench", "--bench-exit-after", "3", "big.bin"]).unwrap();
        assert!(a.bench);
        assert_eq!(a.bench_exit_after, Some(3));
        assert_eq!(a.paths, vec![PathBuf::from("big.bin")]);
    }

    #[test]
    fn ppp_valid_and_invalid() {
        assert_eq!(parse_args(["--ppp", "1.5"]).unwrap().ppp, Some(1.5));
        assert!(parse_args(["--ppp", "9"]).is_err());
    }

    #[test]
    fn unknown_flag_rejected() {
        assert!(parse_args(["--bogus"]).is_err());
    }

    #[test]
    fn multiple_paths_are_accepted() {
        let a = parse_args(["a", "b"]).unwrap();
        assert_eq!(a.paths, vec![PathBuf::from("a"), PathBuf::from("b")]);
    }

    #[test]
    fn help_version() {
        assert!(parse_args(["-h"]).unwrap().help);
        assert!(parse_args(["--version"]).unwrap().version);
    }

    #[test]
    fn bench_workload_arguments_parse_and_validate() {
        let a = parse_args([
            "--bench",
            "--bench-workload",
            "goto",
            "--bench-goto-line",
            "42",
            "big.txt",
        ])
        .unwrap();
        assert_eq!(a.bench_workload, Some(Workload::Goto));
        assert_eq!(a.bench_options().goto_line, 42);

        let search = parse_args([
            "--bench",
            "--bench-workload=search",
            "--bench-query",
            "needle",
            "log.txt",
        ])
        .unwrap();
        assert_eq!(search.bench_options().query, "needle");

        assert!(
            parse_args(["--bench-workload", "open", "x"]).is_err(),
            "workload requires --bench"
        );
        assert!(
            parse_args(["--bench", "--bench-workload", "goto", "x"]).is_err(),
            "goto requires a line"
        );
        assert!(
            parse_args(["--bench", "--bench-workload", "search", "x"]).is_err(),
            "search requires a query"
        );
        assert!(
            parse_args(["--bench", "--bench-workload", "scroll", "x"]).is_err(),
            "scroll requires a frame count"
        );
        assert!(
            parse_args(["--bench", "--bench-workload", "bogus", "x"]).is_err(),
            "unknown workload rejected"
        );
    }
}
