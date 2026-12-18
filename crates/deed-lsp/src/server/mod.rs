//! The server: what to do about each message, and nothing about how it
//! arrived.
//!
//! [`Server::handle`] takes one message and hands back the messages to send in
//! reply, which is what makes the whole protocol testable without a pipe, a
//! thread or an editor. The loop that owns the streams is in
//! [`crate::serve`] and is deliberately dull.
//!
//! A document is checked together with every other `.deed` file in the folders
//! the editor said it has open, with the text of anything open coming from the
//! editor's buffer rather than from disk, and with the modules that ship inside
//! the compiler after those. See [`crate::workspace`] for why the set is that
//! one and not another. An editor that names no folder gets the single file
//! behaviour, which is honest for a server that has been handed one file and
//! nothing else.

use std::collections::BTreeMap;
use std::path::PathBuf;

use deed_ast::{Block, Expr, FieldInit, FnDecl, HandlerDecl, Item, MatchArm, Stmt, TestDecl};
use deed_diagnostics::{Applicability, Diagnostic, FileId, Severity, SourceMap, Span};
use deed_driver::{Checked, ObligationReport};
use deed_resolve::{DefId, DefKind, ExportKind};
use deed_typeck::ty::{FnRow, Ty};

use crate::json::Json;
use crate::position::{Lines, Position};
use crate::uri;
use crate::workspace::{Workspace, canonical};

/// JSON-RPC error codes this server can produce.
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_REQUEST: i64 = -32600;

/// The `SymbolKind` numbers an outline uses.
///
/// Spelled out rather than borrowed, for the same reason the JSON reader is
/// written here: the protocol is a handful of constants and a dependency for
/// them would be a larger thing to audit than the code it replaced.
mod kind {
    pub const CLASS: i64 = 5;
    pub const METHOD: i64 = 6;
    pub const FIELD: i64 = 8;
    pub const ENUM: i64 = 10;
    pub const INTERFACE: i64 = 11;
    pub const FUNCTION: i64 = 12;
    pub const ENUM_MEMBER: i64 = 22;
    pub const STRUCT: i64 = 23;
    pub const OPERATOR: i64 = 25;
}

/// What the loop should do after a message.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Next {
    Continue,
    /// `exit` arrived. The process is expected to stop.
    Stop,
}

/// One open document, and the line index that goes with its text.
struct Document {
    text: String,
    lines: Lines,
}

impl Document {
    fn new(text: String) -> Self {
        let lines = Lines::of(&text);
        Self { text, lines }
    }
}

/// One file of the workspace, checked, and the URI it is known by.
struct Entry {
    /// `None` for a module that ships inside the compiler. It is checked so
    /// that a `use` naming it resolves, and there is no file behind it: no
    /// place to open, no place to edit, and nowhere to put a squiggle. Every
    /// answer that hands the editor a location has to say what it does with
    /// one of these, which is why this is an `Option` rather than a made up
    /// URI that fails when somebody clicks it.
    uri: Option<String>,
    checked: Checked,
}

/// Every place one name is written in one file.
///
/// Kept as spans rather than as answers, because references wants locations
/// and rename wants edits and the walk that finds them is the same walk.
struct Found {
    uri: String,
    file: deed_diagnostics::FileId,
    spans: Vec<Span>,
}

#[derive(Default)]
pub struct Server {
    /// Keyed by URI, ordered so that anything iterating them is reproducible.
    documents: BTreeMap<String, Document>,
    /// The folders the editor said it has open, empty until `initialize`.
    workspace: Workspace,
    initialized: bool,
    shutting_down: bool,
}

mod completion;
mod editing;
mod hover;
mod lifecycle;
mod names;
mod navigation;
mod paint;
mod symbols;
mod util;

#[cfg(test)]
mod tests;
