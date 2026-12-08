//! Whim library crate: the app is a thin binary over these modules.

#[cfg(not(target_pointer_width = "64"))]
compile_error!("Whim requires a 64-bit target (u64 file offsets are cast to usize).");

pub mod app;
pub mod args;
pub mod assoc;
pub mod backend;
pub mod bench;
pub mod clipboard;
pub mod config;
pub mod copy;
pub mod dialogs;
pub mod doc;
pub mod encoding;
pub mod filesource;
pub mod fonts;
pub mod goto;
pub mod highlight;
pub mod icon;
pub mod ime;
pub mod instance;
pub mod journal;
pub mod lineindex;
pub mod markdown;
pub mod open;
pub mod piecetable;
pub mod replace;
pub mod reveal;
pub mod save;
pub mod scroll;
pub mod search;
pub mod selection;
pub mod source;
pub mod status;
#[cfg(feature = "syntax")]
pub mod syntax;
pub mod table;
pub mod text;
pub mod theme;
pub mod undo;
pub mod view;

#[cfg(test)]
pub mod testutil;
