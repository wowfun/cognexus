use clap::{CommandFactory, Parser, Subcommand};
use cnx_core::graph_budget::GraphBudgetLimits;
use cnx_core::obsidian::{
    ObsidianBridgeState, ObsidianRunnerOptions, exec_obsidian_cli, exec_obsidian_cli_unbound,
    is_global_obsidian_command, open_note_in_obsidian,
};
use cnx_core::path_bridge::display_clean_path;
use cnx_core::profile::{
    AutolinkConfig, InitVaultOptions, ProfileError, ResolvedVaultProfile, VaultListItem,
    VaultVisibility, clear_active_vault, init_vault, list_available_vaults, list_obsidian_vaults,
    read_active_vault, set_active_vault,
};
use cnx_core::query::{
    ConcordanceHitSpan, GetOutcome, get_term, preview_autolinks, query_display_graph,
    query_file_info, query_files, query_orphans, query_relations, query_unresolved_with_total,
    query_vault_stats, read_file_note, run_doctor, search_vault_with_filters,
};
use cnx_core::store::{SnapshotMeta, cache_storage_bytes};
use cnx_core::sync::{SyncOptions, sync_vault};
use cnx_core::write_tx::{
    AppendInput, CaptureInput, NewNoteInput, WriteError, WriteGateFlags, append_capture,
    append_to_note, apply_autolinks, create_note,
};
use serde::Serialize;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

const MAX_CLI_LIMIT: usize = 500;
const MAX_DISPLAY_GRAPH_NODES: usize = 50_000;
const MAX_DISPLAY_GRAPH_EDGES: usize = 200_000;
const MAX_DISPLAY_GRAPH_BYTES: usize = 32 * 1024 * 1024;
const MIN_OB_TIMEOUT_MS: u64 = 100;
const MAX_OB_TIMEOUT_MS: u64 = 300_000;

const KNOWN_SUBCOMMANDS: &[&str] = &[
    "get",
    "read",
    "file",
    "files",
    "search",
    "links",
    "rel",
    "backlinks",
    "link",
    "autolink",
    "new",
    "create",
    "append",
    "cap",
    "open",
    "ob",
    "unresolved",
    "orphans",
    "doctor",
    "sync",
    "init",
    "active",
    "vault",
    "vaults",
    "config",
    "help",
];

fn clamp_cli_limit(limit: usize) -> usize {
    limit.clamp(1, MAX_CLI_LIMIT)
}

fn format_truncation_hint(noun: &str, hidden: usize, total: usize, shown: usize) -> String {
    if shown >= MAX_CLI_LIMIT {
        format!(
            "  ... (+{hidden} more {noun}; narrow the query or use --json, max --limit is {MAX_CLI_LIMIT})"
        )
    } else if total <= MAX_CLI_LIMIT {
        format!("  ... (+{hidden} more {noun}; pass --limit {total} to view all)")
    } else {
        format!("  ... (+{hidden} more {noun}; pass --limit {MAX_CLI_LIMIT} or narrow the query)")
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "cnx",
    version,
    about = "CogNexus — local-first Obsidian-compatible note, concept, concordance, and autolink CLI"
)]
struct Cli {
    /// Target vault directory or Obsidian vault name (also accepts `vault=<name|path>`)
    #[arg(long, global = true)]
    vault: Option<PathBuf>,

    /// Emit structured versioned JSON output (also accepts `format=json`; add --pretty to format)
    #[arg(long, global = true)]
    json: bool,

    /// Pretty-print JSON output when --json is enabled
    #[arg(long, global = true)]
    pretty: bool,

    /// Force incremental vault sync before executing read query
    #[arg(long, global = true, conflicts_with = "no_sync")]
    sync: bool,

    /// Skip automatic sync before diagnostics or read queries
    #[arg(long, global = true)]
    no_sync: bool,

    /// Show internal snapshot generation metadata or verbose vault/link details
    #[arg(long, short = 'v', global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Look up a note/concept card (summary, neighborhood, mentions) or fallback corpus concordance
    Get {
        #[arg(num_args = 0.., value_name = "TARGET")]
        terms: Vec<String>,
        /// Target file name resolved like an Obsidian wikilink (`file=<name>`)
        #[arg(long)]
        file: Option<String>,
        /// Exact vault-relative file path (`path=<rel_path>`)
        #[arg(short = 'p', long)]
        path: Option<String>,
        /// Include raw Markdown body in output
        #[arg(long)]
        full: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Read raw Markdown contents of a vault file (Obsidian CLI aligned: `cnx read file=<name>|path=<p>`)
    Read {
        /// File name, alias, or vault-relative path
        target: Option<String>,
        /// Target file name resolved like an Obsidian wikilink (`file=<name>`)
        #[arg(long)]
        file: Option<String>,
        /// Exact vault-relative file path (`path=<rel_path>`)
        #[arg(short = 'p', long)]
        path: Option<String>,
    },
    /// Show metadata and link counts for a single file (Obsidian CLI aligned: `cnx file file=<name>|path=<p>`)
    File {
        /// File name, alias, or vault-relative path
        target: Option<String>,
        /// Target file name resolved like an Obsidian wikilink (`file=<name>`)
        #[arg(long)]
        file: Option<String>,
        /// Exact vault-relative file path (`path=<rel_path>`)
        #[arg(short = 'p', long)]
        path: Option<String>,
    },
    /// List indexed Markdown files in the active vault (Obsidian CLI aligned: `cnx files [folder=<dir>] [total]`)
    Files {
        /// Restrict listing to files under a relative folder (`folder=<dir>`)
        #[arg(long)]
        folder: Option<String>,
        /// Print only the total file count (`total`)
        #[arg(long)]
        total: bool,
    },
    /// Search notes and passages with title/alias ranking and literal + BM25 concordance
    Search {
        /// Search query (also accepts `query=<text>`)
        query: Option<String>,
        /// Search query (`query=<text>`)
        #[arg(long = "query", value_name = "TEXT", allow_hyphen_values = true)]
        query_opt: Option<String>,
        /// Filter to notes under a relative folder path (`path=<dir>`)
        #[arg(short = 'p', long)]
        path: Option<String>,
        /// Filter to notes belonging to a category note
        #[arg(short = 'C', long)]
        category: Option<String>,
        /// Search corpus segments only (omit title/alias header matches)
        #[arg(long)]
        segments: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Export outgoing/incoming links (`RelationReportV1`) or pruned `DisplayGraphPayload`
    #[command(visible_alias = "rel")]
    Links {
        /// Target file name or path (optional when --display-graph exports the global vault graph)
        term: Option<String>,
        /// Target file name (`file=<name>`)
        #[arg(long)]
        file: Option<String>,
        /// Exact vault-relative file path (`path=<rel_path>`)
        #[arg(short = 'p', long)]
        path: Option<String>,
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=2))]
        depth: u8,
        /// Print only the outgoing link count (`total`)
        #[arg(long)]
        total: bool,
        /// Project resolved vault graph (centered on target or vault-wide when omitted) under display graph budgets
        #[arg(long)]
        display_graph: bool,
        #[arg(long, default_value_t = 120)]
        max_nodes: usize,
        #[arg(long, default_value_t = 360)]
        max_edges: usize,
        #[arg(long, default_value_t = 65536)]
        max_bytes: usize,
    },
    /// List incoming backlinks to a file (Obsidian CLI aligned: `cnx backlinks file=<name> [counts] [total]`)
    Backlinks {
        /// Target file name, alias, or vault-relative path
        target: Option<String>,
        /// Target file name (`file=<name>`)
        #[arg(long)]
        file: Option<String>,
        /// Exact vault-relative file path (`path=<rel_path>`)
        #[arg(short = 'p', long)]
        path: Option<String>,
        /// Print only the count of linking files (`total`)
        #[arg(long)]
        total: bool,
        /// Include per-file backlink counts (`counts`)
        #[arg(long)]
        counts: bool,
    },
    /// Preview or apply idempotent autolink patch proposals
    #[command(visible_alias = "autolink")]
    Link {
        /// Target file path (optional for preview; required unless --all when applying)
        path: Option<String>,
        /// Target file path (`path=<rel_path>` / `file=<name>`)
        #[arg(short = 'p', long = "path", value_name = "PATH")]
        path_opt: Option<String>,
        /// Apply autolink patches atomically in-place with CAS and round-trip checks
        #[arg(long)]
        apply: bool,
        /// Explicitly confirm vault-wide autolink apply across all notes in write_roots
        #[arg(long, requires = "apply")]
        all: bool,
        /// Require exact pre-write blake3 digest on target note before applying
        #[arg(long, requires = "apply")]
        expect_blake3: Option<String>,
        /// Confirm intentional write into a public vault
        #[arg(long, requires = "apply")]
        allow_public_write: bool,
    },
    /// Create a new Markdown note (ordinary or concept) inside write_roots (alias: `create`)
    #[command(visible_alias = "create")]
    New {
        /// Note title or relative path (also accepts `name=<title>` or `path=<rel_path>`)
        title_or_path: Option<String>,
        /// Note title (`name=<title>`)
        #[arg(short = 'N', long)]
        name: Option<String>,
        /// Exact vault-relative path (`path=<rel_path>`)
        #[arg(short = 'p', long)]
        path: Option<String>,
        #[arg(short = 'A', long = "alias", allow_hyphen_values = true)]
        aliases: Vec<String>,
        #[arg(short = 'D', long, allow_hyphen_values = true)]
        description: Option<String>,
        #[arg(short = 'C', long = "category", allow_hyphen_values = true)]
        categories: Vec<String>,
        /// Initial Markdown content (`--body` or `content=<text>`)
        #[arg(long, allow_hyphen_values = true)]
        body: Option<String>,
        /// Disable escape sequence decoding (`\n`, `\t`, `\\`, etc.) in content
        #[arg(long)]
        raw: bool,
        /// Replace an existing note atomically (`overwrite`)
        #[arg(long)]
        overwrite: bool,
        /// Open the newly created note in Obsidian (`open`)
        #[arg(long)]
        open: bool,
        /// Confirm intentional write into a public vault
        #[arg(long)]
        allow_public_write: bool,
    },
    /// Append verbatim Markdown content to a note inside write_roots (Obsidian CLI aligned: `cnx append file=<n> content=<c>`)
    Append {
        /// Verbatim text to append (also accepts `content=<text>`)
        text: Option<String>,
        /// Verbatim text to append (`content=<text>`)
        #[arg(long, allow_hyphen_values = true)]
        content: Option<String>,
        /// Target note name resolved across the index (`file=<name>`)
        #[arg(long)]
        file: Option<String>,
        /// Exact vault-relative file path (`path=<rel_path>`)
        #[arg(short = 'p', long)]
        path: Option<String>,
        /// Append without adding a leading or trailing newline (`inline`)
        #[arg(long)]
        inline: bool,
        /// Disable escape sequence decoding (`\n`, `\t`, `\\`, etc.) in content
        #[arg(long)]
        raw: bool,
        /// Confirm intentional write into a public vault
        #[arg(long)]
        allow_public_write: bool,
        /// Permit cross-OS append when write_owner is explicitly configured to another OS
        #[arg(long)]
        allow_foreign_fs_write: bool,
    },
    /// Append an excerpt or flash note on a new line into today's daily note (from .obsidian/daily-notes.json or Daily/<YYYY>/<YYYY-MM-DD>.md)
    Cap {
        /// Capture text (also accepts `content=<text>`)
        text: Option<String>,
        /// Capture text (`content=<text>`)
        #[arg(long, allow_hyphen_values = true)]
        content: Option<String>,
        /// Override target note relative path (defaults to today's daily note; also accepts `--path` / `-p`)
        #[arg(short = 'p', long, visible_alias = "path")]
        file: Option<String>,
        /// Disable escape sequence decoding (`\n`, `\t`, `\\`, etc.) in capture text
        #[arg(long)]
        raw: bool,
        /// Confirm intentional write into a public vault
        #[arg(long)]
        allow_public_write: bool,
        /// Permit cross-OS append when write_owner is explicitly configured to another OS
        #[arg(long)]
        allow_foreign_fs_write: bool,
    },
    /// Open a resolved note in Obsidian (falls back safely to vault-bound obsidian:// URI)
    Open {
        /// Target file name, alias, or path (also accepts `file=<name>` or `path=<p>`)
        term: Option<String>,
        /// Target file name (`file=<name>`)
        #[arg(long)]
        file: Option<String>,
        /// Exact vault-relative file path (`path=<rel_path>`)
        #[arg(short = 'p', long)]
        path: Option<String>,
        /// Disable obsidian://open?path=... fallback when Obsidian.com CLI is absent or disabled
        #[arg(long)]
        no_uri_fallback: bool,
        /// Compute and return the fallback URI without spawning an OS URL handler
        #[arg(long)]
        dry_run_uri: bool,
    },
    /// Execute an Obsidian.com CLI command without replay on timeout (works with or without a local vault)
    Ob {
        #[arg(long, default_value_t = 4_000)]
        timeout_ms: u64,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        args: Vec<String>,
    },
    /// List confirmed Missing unresolved links ordered by inbound reference count
    Unresolved {
        #[arg(long, default_value_t = 30)]
        limit: usize,
        /// Print only the total unresolved target count (`total`)
        #[arg(long)]
        total: bool,
        /// Print compact `<target>\t<count>` TSV rows (`counts`)
        #[arg(long)]
        counts: bool,
    },
    /// List indexed files with zero incoming links (Obsidian CLI aligned: `cnx orphans [total]`)
    Orphans {
        /// Print only the total orphan file count (`total`)
        #[arg(long)]
        total: bool,
    },
    /// Run structural, link, frontmatter, and publish-scope consistency diagnostics
    Doctor,
    /// Synchronize or rebuild the per-OS local SQLite WAL snapshot index
    Sync {
        #[arg(long)]
        rebuild: bool,
        #[arg(long)]
        verify_hash: bool,
    },
    /// Initialize the current folder (or target directory) as a CogNexus vault
    Init {
        /// Directory to initialize (defaults to current working directory)
        path: Option<PathBuf>,
        /// Target directory to initialize (`--path` / `-p` / `path=<dir>`)
        #[arg(
            short = 'p',
            long = "path",
            value_name = "PATH",
            conflicts_with = "path"
        )]
        path_opt: Option<PathBuf>,
        /// Vault visibility (`private` by default, or `public` when `.github/jekyll-obsidian.yml` exists)
        #[arg(long, value_parser = ["private", "public"])]
        visibility: Option<String>,
        /// Index root subdirectory relative to the vault (repeatable; defaults to `.` or publish `website.source`)
        #[arg(long = "index-root")]
        index_roots: Vec<String>,
        /// Write root subdirectory relative to the vault (repeatable; defaults to index roots)
        #[arg(long = "write-root")]
        write_roots: Vec<String>,
        /// Overwrite an existing `.agents/config/cognexus/config.toml`
        #[arg(long)]
        force: bool,
        /// Also switch the active default vault to this initialized vault (`cnx active`)
        #[arg(long)]
        active: bool,
    },
    /// Show, switch, or clear the default active vault used outside any vault workspace
    Active {
        /// Target vault path or registered Obsidian vault name to set as active default
        #[arg(value_name = "VAULT")]
        target: Option<String>,
        /// Clear the stored active default vault
        #[arg(long, visible_alias = "unset")]
        clear: bool,
    },
    /// Show active vault summary (Obsidian CLI aligned: `cnx vault [info=name|path|files|size|vault_id|visibility|cache]`)
    Vault {
        /// Return a single vault property (`info=name|path|files|size|vault_id|visibility|cache`)
        #[arg(long)]
        info: Option<String>,
    },
    /// List registered Obsidian and configured CogNexus vaults (Obsidian CLI aligned: `cnx vaults [verbose] [total]`)
    Vaults {
        /// Print only the total vault count (`total`)
        #[arg(long)]
        total: bool,
    },
    /// Inspect full resolved CogNexus vault profile, vault_id, scopes, autolink settings, and cache size
    Config,
}

#[derive(Serialize)]
struct JsonEnvelope<T: Serialize> {
    schema_version: u32,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    meta: Option<SnapshotMeta>,
    data: T,
}

#[derive(Serialize)]
struct JsonErrorEnvelope {
    schema_version: u32,
    ok: bool,
    error_code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    vault_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    visibility: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    required_flag: Option<String>,
    message: String,
}

enum CliFailure {
    BrokenPipe,
    AppError {
        code: String,
        message: String,
        vault_id: Option<String>,
        visibility: Option<String>,
        required_flag: Option<String>,
    },
}

impl CliFailure {
    fn app(code: &str, message: impl Into<String>) -> Self {
        Self::AppError {
            code: code.to_string(),
            message: message.into(),
            vault_id: None,
            visibility: None,
            required_flag: None,
        }
    }

    fn from_write_err(err: WriteError) -> Self {
        let code = err.error_code().to_string();
        let msg = err.to_string();
        match err {
            WriteError::PublicVaultWriteRefused { vault_id, .. } => Self::AppError {
                code,
                message: msg,
                vault_id: Some(vault_id),
                visibility: Some("public".to_string()),
                required_flag: Some("--allow-public-write".to_string()),
            },
            _ => Self::app(&code, msg),
        }
    }
}

struct OutputBuf {
    writer: BufWriter<io::Stdout>,
    use_color: bool,
}

impl OutputBuf {
    fn new() -> Self {
        let stdout = io::stdout();
        let no_color = std::env::var_os("NO_COLOR").is_some();
        let dumb_term = std::env::var("TERM")
            .ok()
            .is_some_and(|t| t.eq_ignore_ascii_case("dumb"));
        let use_color = stdout.is_terminal() && !no_color && !dumb_term;
        Self {
            writer: BufWriter::new(stdout),
            use_color,
        }
    }

    fn line(&mut self, s: &str) -> Result<(), CliFailure> {
        let clean = sanitize_terminal_text(s);
        writeln!(self.writer, "{clean}").map_err(map_stdout_err)
    }

    fn line_pre_sanitized(&mut self, s: &str) -> Result<(), CliFailure> {
        writeln!(self.writer, "{s}").map_err(map_stdout_err)
    }

    fn flush(&mut self) -> Result<(), CliFailure> {
        self.writer.flush().map_err(map_stdout_err)
    }
}

/// Strips ANSI CSI/OSC escape sequences and replaces non-printable C0/C1 control characters
/// (preserving `\n` and `\t`) so untrusted note content cannot inject terminal control codes.
fn sanitize_terminal_text(input: &str) -> Cow<'_, str> {
    if !input
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                // CSI: ESC [ ... final byte 0x40..=0x7E
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: ESC ] ... BEL or ST (ESC \)
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if ch == '\r' {
            if chars.peek() != Some(&'\n') {
                out.push('\n');
            }
            continue;
        }
        if ch.is_control() && !matches!(ch, '\n' | '\t') {
            out.push(' ');
            continue;
        }
        out.push(ch);
    }
    Cow::Owned(out)
}

/// Zero-allocation static subcommand + alias table verified against `Cli::command()` by unit test,
/// avoiding eager construction of the full `clap::Command` specification on every CLI invocation.
fn known_subcommand_names() -> &'static [&'static str] {
    KNOWN_SUBCOMMANDS
}

/// Pre-clap argv normalizer:
/// 1. Accepts Obsidian CLI leading/trailing `vault=<name|path>` and `format=json` anywhere before `--`.
/// 2. Rewrites Obsidian CLI `key=value` parameters and bare modifier flags (`total`, `counts`,
///    `verbose`, `overwrite`, `open`, `inline`) for equivalent `cnx` commands into clap flags.
/// 3. Rewrites shorthand `cnx [--global-flags...] <target...> [--get-flags...]` into
///    `cnx [--global-flags...] get <target...> [--get-flags...]`.
/// 4. Hoists unescaped `--json` / `--pretty` flags appearing before `--` in `cnx ob ... --json`
///    into global flags so `Obsidian.com` does not receive `cnx`-specific formatting flags.
fn normalize_argv(raw_args: Vec<String>) -> (Vec<String>, bool) {
    if raw_args.len() <= 1 {
        return (raw_args, false);
    }

    let mut global_prefix: Vec<String> = Vec::with_capacity(raw_args.len());
    global_prefix.push(raw_args[0].clone());

    let mut i = 1usize;
    let mut first_pos: Option<usize> = None;

    while i < raw_args.len() {
        let tok = raw_args[i].as_str();
        match tok {
            "--json" | "--pretty" | "--sync" | "--no-sync" | "--verbose" | "-v" => {
                global_prefix.push(raw_args[i].clone());
                i += 1;
            }
            "--vault" => {
                global_prefix.push(raw_args[i].clone());
                if i + 1 < raw_args.len() {
                    global_prefix.push(raw_args[i + 1].clone());
                }
                i += 2;
            }
            s if s.starts_with("--vault=") => {
                global_prefix.push(raw_args[i].clone());
                i += 1;
            }
            s if s.starts_with("vault=") => {
                global_prefix.push("--vault".to_string());
                global_prefix.push(s["vault=".len()..].to_string());
                i += 1;
            }
            "format=json" => {
                global_prefix.push("--json".to_string());
                i += 1;
            }
            "--help" | "-h" | "--version" | "-V" => {
                return (raw_args, false);
            }
            "--" => {
                first_pos = Some(i);
                break;
            }
            s if s.starts_with('-') => {
                // Leave unknown leading flag untouched so clap reports `ErrorKind::UnknownArgument`.
                return (raw_args, false);
            }
            _ => {
                first_pos = Some(i);
                break;
            }
        }
    }

    let Some(pos) = first_pos else {
        return (global_prefix, false);
    };

    let first_tok = raw_args[pos].as_str();
    if first_tok == "ob" {
        let mut out = global_prefix;
        let mut hoisted = Vec::new();
        let mut body = Vec::new();
        body.push(raw_args[pos].clone());
        let mut after_double_dash = false;

        for arg in raw_args.into_iter().skip(pos + 1) {
            if !after_double_dash {
                if arg == "--" {
                    after_double_dash = true;
                    body.push(arg);
                    continue;
                }
                if arg == "--json" || arg == "--pretty" {
                    hoisted.push(arg);
                    continue;
                }
            }
            body.push(arg);
        }
        out.extend(hoisted);
        out.extend(body);
        return (out, false);
    }

    if known_subcommand_names().contains(&first_tok) {
        let mut out = global_prefix;
        out.push(raw_args[pos].clone());
        normalize_subcommand_tail(first_tok, &raw_args[pos + 1..], &mut out);
        return (out, false);
    }

    let mut rewritten = global_prefix;
    rewritten.push("get".to_string());
    let mut after_double_dash = false;
    for arg in &raw_args[pos..] {
        if !after_double_dash {
            if arg == "--" {
                after_double_dash = true;
                rewritten.push(arg.clone());
                continue;
            }
            if arg == "format=json" {
                rewritten.push("--json".to_string());
                continue;
            }
            if let Some(v) = arg.strip_prefix("vault=") {
                rewritten.push("--vault".to_string());
                rewritten.push(v.to_string());
                continue;
            }
        }
        rewritten.push(arg.clone());
    }
    (rewritten, true)
}

/// Decodes common CLI escape sequences (`\n`, `\r`, `\t`, `\\`, `\"`, `\'`, `\uXXXX`, `\u{...}`),
/// leaving unrecognized `\x` sequences intact so literal paths or regexes are not corrupted.
fn unescape_cli_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('\'') => out.push('\''),
            Some('u') => {
                if chars.peek() == Some(&'{') {
                    let mut clone = chars.clone();
                    clone.next();
                    let mut hex = String::new();
                    let mut closed = false;
                    for c in clone.by_ref() {
                        if c == '}' {
                            closed = true;
                            break;
                        }
                        if hex.len() < 6 && c.is_ascii_hexdigit() {
                            hex.push(c);
                        } else {
                            break;
                        }
                    }
                    if closed
                        && !hex.is_empty()
                        && let Ok(cp) = u32::from_str_radix(&hex, 16)
                        && let Some(decoded) = char::from_u32(cp)
                    {
                        out.push(decoded);
                        chars = clone;
                        continue;
                    }
                    out.push_str("\\u");
                } else {
                    let mut clone = chars.clone();
                    let hex: String = clone.by_ref().take(4).collect();
                    if hex.len() == 4
                        && hex.bytes().all(|b| b.is_ascii_hexdigit())
                        && let Ok(cp) = u32::from_str_radix(&hex, 16)
                        && let Some(decoded) = char::from_u32(cp)
                    {
                        out.push(decoded);
                        chars = clone;
                    } else {
                        out.push_str("\\u");
                    }
                }
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn normalize_subcommand_tail(cmd: &str, tail: &[String], out: &mut Vec<String>) {
    let mut after_double_dash = false;
    let mut seen_target = false;
    let mut seen_content = false;
    let mut i = 0usize;

    while i < tail.len() {
        let tok = tail[i].as_str();
        if after_double_dash {
            out.push(tail[i].clone());
            i += 1;
            continue;
        }
        if tok == "--" {
            after_double_dash = true;
            out.push(tail[i].clone());
            i += 1;
            continue;
        }

        // Preserve values belonging to standard `--flag <value>` / `-f <value>` pairs without reinterpreting them.
        if matches!(
            tok,
            "--vault"
                | "--file"
                | "--path"
                | "-p"
                | "--folder"
                | "--query"
                | "--category"
                | "-C"
                | "--limit"
                | "--depth"
                | "--max-nodes"
                | "--max-edges"
                | "--max-bytes"
                | "--expect-blake3"
                | "--name"
                | "-N"
                | "--alias"
                | "-A"
                | "--description"
                | "-D"
                | "--body"
                | "--content"
                | "--info"
                | "--timeout-ms"
                | "--visibility"
                | "--index-root"
                | "--write-root"
        ) {
            if matches!(tok, "--file" | "--path" | "-p" | "--name" | "-N") {
                seen_target = true;
            }
            if matches!(tok, "--content" | "--body") {
                seen_content = true;
            }
            out.push(tail[i].clone());
            if i + 1 < tail.len() {
                out.push(tail[i + 1].clone());
            }
            i += 2;
            continue;
        }

        if tok == "format=json" {
            out.push("--json".to_string());
            i += 1;
            continue;
        }
        if let Some(v) = tok.strip_prefix("vault=") {
            out.push("--vault".to_string());
            out.push(v.to_string());
            i += 1;
            continue;
        }

        let handled = match cmd {
            "vault" => {
                if let Some(v) = tok.strip_prefix("info=") {
                    out.push("--info".to_string());
                    out.push(v.to_string());
                    true
                } else {
                    false
                }
            }
            "vaults" => match tok {
                "total" => {
                    out.push("--total".to_string());
                    true
                }
                "verbose" => {
                    out.push("--verbose".to_string());
                    true
                }
                _ => false,
            },
            "files" => {
                if let Some(v) = tok.strip_prefix("folder=") {
                    out.push("--folder".to_string());
                    out.push(v.to_string());
                    true
                } else if tok == "total" {
                    out.push("--total".to_string());
                    true
                } else {
                    false
                }
            }
            "file" | "read" | "open" => {
                if let Some(v) = tok.strip_prefix("file=") {
                    seen_target = true;
                    out.push("--file".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("path=") {
                    seen_target = true;
                    out.push("--path".to_string());
                    out.push(v.to_string());
                    true
                } else {
                    false
                }
            }
            "get" => {
                if let Some(v) = tok.strip_prefix("file=") {
                    seen_target = true;
                    out.push("--file".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("path=") {
                    seen_target = true;
                    out.push("--path".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("limit=") {
                    out.push("--limit".to_string());
                    out.push(v.to_string());
                    true
                } else {
                    false
                }
            }
            "search" => {
                if let Some(v) = tok.strip_prefix("query=") {
                    seen_target = true;
                    out.push("--query".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("path=") {
                    out.push("--path".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("category=") {
                    out.push("--category".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("limit=") {
                    out.push("--limit".to_string());
                    out.push(v.to_string());
                    true
                } else {
                    false
                }
            }
            "links" | "rel" => {
                if let Some(v) = tok.strip_prefix("file=") {
                    seen_target = true;
                    out.push("--file".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("path=") {
                    seen_target = true;
                    out.push("--path".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("depth=") {
                    out.push("--depth".to_string());
                    out.push(v.to_string());
                    true
                } else if tok == "total" && seen_target {
                    out.push("--total".to_string());
                    true
                } else {
                    false
                }
            }
            "backlinks" => {
                if let Some(v) = tok.strip_prefix("file=") {
                    seen_target = true;
                    out.push("--file".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("path=") {
                    seen_target = true;
                    out.push("--path".to_string());
                    out.push(v.to_string());
                    true
                } else if tok == "total" && seen_target {
                    out.push("--total".to_string());
                    true
                } else if tok == "counts" && seen_target {
                    out.push("--counts".to_string());
                    true
                } else {
                    false
                }
            }
            "link" | "autolink" => {
                if let Some(v) = tok
                    .strip_prefix("path=")
                    .or_else(|| tok.strip_prefix("file="))
                {
                    seen_target = true;
                    out.push("--path".to_string());
                    out.push(v.to_string());
                    true
                } else {
                    false
                }
            }
            "new" | "create" => {
                if let Some(v) = tok.strip_prefix("name=") {
                    seen_target = true;
                    out.push("--name".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("path=") {
                    seen_target = true;
                    out.push("--path".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("content=") {
                    out.push("--body".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("description=") {
                    out.push("--description".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("alias=") {
                    out.push("--alias".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("category=") {
                    out.push("--category".to_string());
                    out.push(v.to_string());
                    true
                } else if tok == "overwrite" && seen_target {
                    out.push("--overwrite".to_string());
                    true
                } else if tok == "open" && seen_target {
                    out.push("--open".to_string());
                    true
                } else {
                    false
                }
            }
            "append" => {
                if let Some(v) = tok.strip_prefix("file=") {
                    seen_target = true;
                    out.push("--file".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("path=") {
                    seen_target = true;
                    out.push("--path".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("content=") {
                    seen_content = true;
                    out.push("--content".to_string());
                    out.push(v.to_string());
                    true
                } else if tok == "inline" && seen_target && seen_content {
                    out.push("--inline".to_string());
                    true
                } else {
                    false
                }
            }
            "cap" => {
                if let Some(v) = tok.strip_prefix("content=") {
                    out.push("--content".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok
                    .strip_prefix("file=")
                    .or_else(|| tok.strip_prefix("path="))
                {
                    out.push("--file".to_string());
                    out.push(v.to_string());
                    true
                } else {
                    false
                }
            }
            "unresolved" => match tok {
                "total" => {
                    out.push("--total".to_string());
                    true
                }
                "counts" => {
                    out.push("--counts".to_string());
                    true
                }
                "verbose" => {
                    out.push("--verbose".to_string());
                    true
                }
                _ => {
                    if let Some(v) = tok.strip_prefix("limit=") {
                        out.push("--limit".to_string());
                        out.push(v.to_string());
                        true
                    } else {
                        false
                    }
                }
            },
            "orphans" if tok == "total" => {
                out.push("--total".to_string());
                true
            }
            "active" if tok == "clear" && !seen_target => {
                out.push("--clear".to_string());
                true
            }
            "init" => {
                if let Some(v) = tok.strip_prefix("path=") {
                    seen_target = true;
                    out.push("--path".to_string());
                    out.push(v.to_string());
                    true
                } else if let Some(v) = tok.strip_prefix("visibility=") {
                    out.push("--visibility".to_string());
                    out.push(v.to_string());
                    true
                } else {
                    false
                }
            }
            _ => false,
        };

        if !handled {
            if !tok.starts_with('-') {
                if seen_target {
                    seen_content = true;
                } else {
                    seen_target = true;
                }
            } else if tok.starts_with("--file=")
                || tok.starts_with("--path=")
                || tok.starts_with("--name=")
                || (tok.starts_with("-p") && tok.len() > 2)
                || (tok.starts_with("-N") && tok.len() > 2)
            {
                seen_target = true;
            } else if tok.starts_with("--content=") || tok.starts_with("--body=") {
                seen_content = true;
            }
            out.push(tail[i].clone());
        }
        i += 1;
    }
}

fn clean_clap_error_message(err: &clap::Error) -> String {
    let rendered = err.render().to_string();
    let parts: Vec<&str> = rendered
        .lines()
        .take_while(|line| {
            let t = line.trim();
            !t.starts_with("Usage:") && !t.starts_with("For more information")
        })
        .map(|line| line.trim_start_matches("error: ").trim())
        .filter(|line| !line.is_empty())
        .collect();
    if parts.is_empty() {
        "invalid CLI arguments".to_string()
    } else {
        parts.join(" ")
    }
}

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().collect();
    let raw_json_requested = raw_args
        .iter()
        .take_while(|a| a.as_str() != "--")
        .any(|a| a == "--json" || a == "format=json");
    let raw_pretty_requested = raw_args
        .iter()
        .take_while(|a| a.as_str() != "--")
        .any(|a| a == "--pretty");
    let (norm_args, from_shorthand) = normalize_argv(raw_args);

    let cli = match Cli::try_parse_from(&norm_args) {
        Ok(parsed) => parsed,
        Err(err) => {
            use clap::error::ErrorKind;
            if matches!(
                err.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) {
                let _ = err.print();
                return ExitCode::SUCCESS;
            }
            if raw_json_requested {
                let code = if err.kind() == ErrorKind::UnknownArgument {
                    "unknown_flag"
                } else {
                    "invalid_argument"
                };
                let payload = JsonErrorEnvelope {
                    schema_version: 1,
                    ok: false,
                    error_code: code.to_string(),
                    vault_id: None,
                    visibility: None,
                    required_flag: None,
                    message: clean_clap_error_message(&err),
                };
                let serialized = if raw_pretty_requested {
                    serde_json::to_string_pretty(&payload)
                } else {
                    serde_json::to_string(&payload)
                }
                .unwrap_or_default();
                let _ = writeln!(io::stdout(), "{serialized}");
                return ExitCode::from(1);
            }
            let _ = err.print();
            return ExitCode::from(1);
        }
    };

    let json_mode = cli.json;
    let pretty_mode = cli.pretty;
    let mut out = OutputBuf::new();

    match run(cli, from_shorthand, &mut out) {
        Ok(code) => {
            if let Err(CliFailure::BrokenPipe) = out.flush() {
                return ExitCode::SUCCESS;
            }
            code
        }
        Err(CliFailure::BrokenPipe) => ExitCode::SUCCESS,
        Err(CliFailure::AppError {
            code,
            message,
            vault_id,
            visibility,
            required_flag,
        }) => {
            let _ = out.flush();
            let exit_code = if code == "ambiguous_concept" {
                ExitCode::from(2)
            } else {
                ExitCode::from(1)
            };
            if json_mode {
                let payload = JsonErrorEnvelope {
                    schema_version: 1,
                    ok: false,
                    error_code: code,
                    vault_id,
                    visibility,
                    required_flag,
                    message,
                };
                let serialized = if pretty_mode {
                    serde_json::to_string_pretty(&payload)
                } else {
                    serde_json::to_string(&payload)
                }
                .unwrap_or_else(|_| {
                    "{\"schema_version\":1,\"ok\":false,\"error_code\":\"json_error\",\"message\":\"serialization failed\"}".to_string()
                });
                let _ = writeln!(io::stdout(), "{serialized}");
            } else {
                let _ = writeln!(io::stderr(), "error [{code}]: {message}");
            }
            exit_code
        }
    }
}

fn run(cli: Cli, from_shorthand: bool, out: &mut OutputBuf) -> Result<ExitCode, CliFailure> {
    let Some(command) = cli.command else {
        let mut cmd = Cli::command();
        cmd.print_help().map_err(map_stdout_err)?;
        out.line("")?;
        return Ok(ExitCode::SUCCESS);
    };

    let cwd = std::env::current_dir().map_err(|e| CliFailure::app("io_error", e.to_string()))?;

    // Vault initialization, active-vault switching, vault listing, and Obsidian passthrough do not require a local vault.
    match command {
        Commands::Init {
            path,
            path_opt,
            visibility,
            index_roots,
            write_roots,
            force,
            active,
        } => run_init(
            &cwd,
            path.or(path_opt),
            visibility.as_deref(),
            index_roots,
            write_roots,
            force,
            active,
            cli.no_sync,
            out,
            cli.json,
            cli.pretty,
        ),
        Commands::Active { target, clear } => run_active(
            cli.vault.as_deref(),
            &cwd,
            target,
            clear,
            out,
            cli.json,
            cli.pretty,
        ),
        Commands::Vaults { total } => run_vaults(
            cli.vault.as_deref(),
            &cwd,
            total,
            cli.verbose,
            out,
            cli.json,
            cli.pretty,
        ),
        Commands::Ob { timeout_ms, args } => run_ob(
            cli.vault.as_deref(),
            &cwd,
            timeout_ms,
            args,
            out,
            cli.json,
            cli.pretty,
        ),
        other => {
            let (profile, cap_rerouted_from_public) = if matches!(other, Commands::Cap { .. }) {
                ResolvedVaultProfile::discover_for_capture_with_reroute(cli.vault.as_deref(), &cwd)
                    .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?
            } else {
                (
                    ResolvedVaultProfile::discover(cli.vault.as_deref(), &cwd)
                        .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?,
                    false,
                )
            };

            let effective_read_sync = cli.sync;

            cnx_core::query::with_no_sync_override(cli.no_sync, || {
                run_with_profile(
                    other,
                    &profile,
                    cli.json,
                    cli.pretty,
                    cli.verbose,
                    cli.no_sync,
                    from_shorthand,
                    effective_read_sync,
                    cap_rerouted_from_public,
                    out,
                )
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_with_profile(
    command: Commands,
    profile: &ResolvedVaultProfile,
    json_mode: bool,
    pretty_mode: bool,
    verbose_mode: bool,
    no_sync_mode: bool,
    from_shorthand: bool,
    effective_read_sync: bool,
    cap_rerouted_from_public: bool,
    out: &mut OutputBuf,
) -> Result<ExitCode, CliFailure> {
    struct CliFlags {
        json: bool,
        pretty: bool,
        verbose: bool,
        no_sync: bool,
    }
    let cli = CliFlags {
        json: json_mode,
        pretty: pretty_mode,
        verbose: verbose_mode,
        no_sync: no_sync_mode,
    };
    match command {
        Commands::Init { .. }
        | Commands::Active { .. }
        | Commands::Vaults { .. }
        | Commands::Ob { .. } => unreachable!(),
        Commands::Vault { info } => run_vault(
            profile,
            info.as_deref(),
            effective_read_sync,
            out,
            cli.json,
            cli.pretty,
        ),
        Commands::Config => run_config(profile, out, cli.json, cli.pretty),
        Commands::Sync {
            rebuild,
            verify_hash,
        } => {
            let sync_out = sync_vault(
                profile,
                SyncOptions {
                    rebuild,
                    verify_hash,
                },
            )
            .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;

            if cli.json {
                #[derive(Serialize)]
                struct SyncSummaryView<'a> {
                    added_notes: usize,
                    updated_notes: usize,
                    removed_notes: usize,
                    unchanged_notes: usize,
                    #[serde(skip_serializing_if = "is_zero_usize")]
                    panicked_notes: usize,
                    reindexed_lexicon: bool,
                    scope_warnings: &'a [String],
                    elapsed_ms: u64,
                }
                let view = SyncSummaryView {
                    added_notes: sync_out.added_notes,
                    updated_notes: sync_out.updated_notes,
                    removed_notes: sync_out.removed_notes,
                    unchanged_notes: sync_out.unchanged_notes,
                    panicked_notes: sync_out.panicked_notes,
                    reindexed_lexicon: sync_out.reindexed_lexicon,
                    scope_warnings: &sync_out.scope_warnings,
                    elapsed_ms: sync_out.elapsed_ms,
                };
                print_json(out, Some(sync_out.meta), &view, cli.pretty)?;
            } else {
                let total =
                    sync_out.added_notes + sync_out.updated_notes + sync_out.unchanged_notes;
                out.line(&format!(
                    "Synced {} notes ({} added, {} updated, {} removed, {} unchanged) in {} ms",
                    total,
                    sync_out.added_notes,
                    sync_out.updated_notes,
                    sync_out.removed_notes,
                    sync_out.unchanged_notes,
                    sync_out.elapsed_ms
                ))?;
                if cli.verbose {
                    print_verbose_snapshot(out, &sync_out.meta)?;
                }
                for w in &sync_out.scope_warnings {
                    let _ = writeln!(io::stderr(), "warning: {w}");
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Get {
            terms,
            file,
            path,
            full,
            limit,
        } => {
            let positional = (!terms.is_empty()).then(|| terms.join(" "));
            let target = resolve_required_target("get", positional, file, path)?;
            run_get(
                profile,
                out,
                &target,
                full,
                clamp_cli_limit(limit),
                effective_read_sync,
                cli.json,
                cli.pretty,
                cli.verbose,
                from_shorthand,
            )
        }
        Commands::Read { target, file, path } => {
            let resolved = resolve_required_target("read", target, file, path)?;
            let (meta, note_opt) = read_file_note(profile, &resolved, effective_read_sync)
                .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
            let Some(note) = note_opt else {
                return Err(CliFailure::app(
                    "concept_not_found",
                    format!("no note matched '{resolved}'"),
                ));
            };
            if cli.json {
                print_json(out, Some(meta), &note, cli.pretty)?;
            } else {
                out.writer
                    .write_all(note.content.as_bytes())
                    .map_err(map_stdout_err)?;
                if !note.content.ends_with('\n') {
                    out.writer.write_all(b"\n").map_err(map_stdout_err)?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::File { target, file, path } => {
            let resolved = resolve_required_target("file", target, file, path)?;
            let (meta, info_opt) = query_file_info(profile, &resolved, effective_read_sync)
                .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
            let Some(info) = info_opt else {
                return Err(CliFailure::app(
                    "concept_not_found",
                    format!("no note matched '{resolved}'"),
                ));
            };
            if cli.json {
                print_json(out, Some(meta), &info, cli.pretty)?;
            } else {
                out.line(&format!("path\t{}", info.path))?;
                out.line(&format!("name\t{}", info.name))?;
                out.line(&format!("title\t{}", info.title))?;
                out.line(&format!("size\t{}", info.size))?;
                if info.mtime_ns > 0 {
                    out.line(&format!(
                        "modified\t{}",
                        format_utc_iso8601((info.mtime_ns / 1_000_000) as u64)
                    ))?;
                }
                out.line(&format!("links\t{}", info.outgoing_count))?;
                out.line(&format!("backlinks\t{}", info.backlink_count))?;
                if !info.aliases.is_empty() {
                    out.line(&format!("aliases\t{}", info.aliases.join(", ")))?;
                }
                if !info.categories.is_empty() {
                    out.line(&format!("categories\t{}", info.categories.join(", ")))?;
                }
                if let Some(ref desc) = info.description {
                    out.line(&format!("description\t{desc}"))?;
                }
                if cli.verbose {
                    print_verbose_snapshot(out, &meta)?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Files { folder, total } => {
            let (meta, files) = query_files(profile, folder.as_deref(), effective_read_sync)
                .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
            if cli.json {
                #[derive(Serialize)]
                struct FilesView<'a> {
                    total: usize,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    folder: Option<&'a str>,
                    files: &'a [String],
                }
                let view = FilesView {
                    total: files.len(),
                    folder: folder.as_deref(),
                    files: &files,
                };
                print_json(out, Some(meta), &view, cli.pretty)?;
            } else if total {
                out.line(&files.len().to_string())?;
            } else {
                for f in &files {
                    out.line(f)?;
                }
                if cli.verbose {
                    print_verbose_snapshot(out, &meta)?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Search {
            query,
            query_opt,
            path,
            category,
            segments,
            limit,
        } => {
            let effective_query = match (query, query_opt) {
                (Some(_), Some(_)) => {
                    return Err(CliFailure::app(
                        "invalid_argument",
                        "pass either positional <query> or `query=<text>`, not both",
                    ));
                }
                (Some(q), None) | (None, Some(q)) => q,
                (None, None) => {
                    return Err(CliFailure::app(
                        "invalid_argument",
                        "`cnx search` requires a query (pass `<query>` or `query=<text>`)",
                    ));
                }
            };
            let clamped_limit = clamp_cli_limit(limit);
            let (meta, report) = search_vault_with_filters(
                profile,
                &effective_query,
                category.as_deref(),
                path.as_deref(),
                segments,
                clamped_limit,
                effective_read_sync,
                false,
            )
            .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;

            if cli.json {
                print_json(out, Some(meta), &report, cli.pretty)?;
            } else {
                if !report.concept_hits.is_empty() {
                    out.line(&format!(
                        "Notes ({} of {}):",
                        report.concept_hits.len(),
                        report.total_concept_hits
                    ))?;
                    for h in &report.concept_hits {
                        let alias_note = if h.aliases.is_empty() {
                            String::new()
                        } else {
                            format!(" (aliases: {})", h.aliases.join(", "))
                        };
                        let tier_human = human_match_tier(&h.match_tier);
                        out.line(&format!(
                            "  - {} ({}) — {}, {} backlinks{}",
                            h.title, h.id, tier_human, h.inbound_degree, alias_note
                        ))?;
                        if !h.definition_summary.is_empty() {
                            out.line(&format!(
                                "    {}",
                                truncate_display_width(&h.definition_summary, 110)
                            ))?;
                        }
                    }
                    if report.total_concept_hits > report.concept_hits.len() {
                        let hidden = report.total_concept_hits - report.concept_hits.len();
                        out.line(&format_truncation_hint(
                            "notes",
                            hidden,
                            report.total_concept_hits,
                            report.concept_hits.len(),
                        ))?;
                    }
                }
                out.line(&format!(
                    "Passages ({} occurrences across {} segments):",
                    report.concordance.occurrence_count, report.concordance.segment_count
                ))?;
                for p in &report.concordance.passages {
                    let breadcrumb = if p.heading_path.is_empty() {
                        String::new()
                    } else {
                        format!(" > {}", p.heading_path.join(" > "))
                    };
                    out.line(&format!(
                        "  - {} ({}){}:L{}-L{}",
                        p.source_title, p.source_id, breadcrumb, p.start_line, p.end_line
                    ))?;
                    let preview =
                        format_passage_preview(&p.plain_text, &p.hits, 120, out.use_color);
                    out.line_pre_sanitized(&format!("    {preview}"))?;
                }
                if report.concordance.segment_count > report.concordance.passages.len() {
                    let hidden =
                        report.concordance.segment_count - report.concordance.passages.len();
                    out.line(&format_truncation_hint(
                        "segments",
                        hidden,
                        report.concordance.segment_count,
                        report.concordance.passages.len(),
                    ))?;
                }
                if cli.verbose {
                    print_verbose_snapshot(out, &meta)?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Links {
            term,
            file,
            path,
            depth,
            total,
            display_graph,
            max_nodes,
            max_edges,
            max_bytes,
        } => {
            let resolved_target = resolve_optional_target("links", term, file, path)?;
            if display_graph {
                let limits = GraphBudgetLimits {
                    max_nodes: max_nodes.min(MAX_DISPLAY_GRAPH_NODES),
                    max_edges: max_edges.min(MAX_DISPLAY_GRAPH_EDGES),
                    max_bytes: max_bytes.min(MAX_DISPLAY_GRAPH_BYTES),
                };
                let (meta, payload_opt) = query_display_graph(
                    profile,
                    resolved_target.as_deref(),
                    limits,
                    effective_read_sync,
                )
                .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
                let Some(payload) = payload_opt else {
                    return Err(CliFailure::app(
                        "concept_not_found",
                        format!(
                            "no note matched '{}'",
                            resolved_target.as_deref().unwrap_or_default()
                        ),
                    ));
                };
                if cli.json {
                    print_json(out, Some(meta), &payload, cli.pretty)?;
                } else {
                    out.line(&format!(
                        "Display Graph [status={}, focus={}] — {} of {} nodes, {} of {} edges",
                        payload.status,
                        payload.current_id.as_deref().unwrap_or("global"),
                        payload.nodes.len(),
                        payload.total_nodes,
                        payload.edges.len(),
                        payload.total_edges
                    ))?;
                    for n in payload.nodes.iter().take(15) {
                        out.line(&format!("  * {} ({}) [degree={}]", n.title, n.id, n.degree))?;
                    }
                    if payload.nodes.len() > 15 || !payload.edges.is_empty() {
                        out.line(
                            "  (pass --json for the full DisplayGraphPayload nodes and edges)",
                        )?;
                    }
                    if cli.verbose {
                        print_verbose_snapshot(out, &meta)?;
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }

            let Some(ref focus_term) = resolved_target else {
                return Err(CliFailure::app(
                    "invalid_argument",
                    "`cnx links <file>` requires a target note (or `file=<name>` / `path=<p>`) unless `--display-graph` is set",
                ));
            };

            let (meta, report_opt) =
                query_relations(profile, focus_term, depth, effective_read_sync)
                    .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
            let Some(report) = report_opt else {
                return Err(CliFailure::app(
                    "concept_not_found",
                    format!("no note matched '{focus_term}'"),
                ));
            };
            if cli.json {
                print_json(out, Some(meta), &report, cli.pretty)?;
            } else if total {
                out.line(&report.outgoing.len().to_string())?;
            } else {
                out.line(&format!(
                    "{} ({}) — depth {} ({} neighbors)",
                    report.focus_title,
                    report.focus_id,
                    report.depth,
                    report.neighbor_ids.len()
                ))?;
                out.line(&format!("Outgoing ({}):", report.outgoing.len()))?;
                for e in &report.outgoing {
                    out.line(&format!(
                        "  -> [{} | {}] {} (L{})",
                        e.origin,
                        e.resolution_kind,
                        e.resolved_id.as_deref().unwrap_or(&e.raw_target),
                        e.line
                    ))?;
                }
                out.line(&format!("Incoming ({}):", report.incoming.len()))?;
                for e in &report.incoming {
                    out.line(&format!(
                        "  <- [{}] {} (L{})",
                        e.origin, e.source_id, e.line
                    ))?;
                }
                if cli.verbose {
                    print_verbose_snapshot(out, &meta)?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Backlinks {
            target,
            file,
            path,
            total,
            counts,
        } => {
            let focus = resolve_required_target("backlinks", target, file, path)?;
            let (meta, report_opt) = query_relations(profile, &focus, 1, effective_read_sync)
                .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
            let Some(report) = report_opt else {
                return Err(CliFailure::app(
                    "concept_not_found",
                    format!("no note matched '{focus}'"),
                ));
            };
            let mut by_source: BTreeMap<String, usize> = BTreeMap::new();
            for edge in &report.incoming {
                *by_source.entry(edge.source_id.clone()).or_insert(0) += 1;
            }
            if cli.json {
                #[derive(Serialize)]
                struct BacklinkFileCount<'a> {
                    path: &'a str,
                    count: usize,
                }
                #[derive(Serialize)]
                struct BacklinksView<'a> {
                    focus_id: &'a str,
                    focus_title: &'a str,
                    total_files: usize,
                    total_links: usize,
                    files: Vec<BacklinkFileCount<'a>>,
                }
                let files: Vec<BacklinkFileCount<'_>> = by_source
                    .iter()
                    .map(|(p, c)| BacklinkFileCount {
                        path: p.as_str(),
                        count: *c,
                    })
                    .collect();
                let view = BacklinksView {
                    focus_id: &report.focus_id,
                    focus_title: &report.focus_title,
                    total_files: files.len(),
                    total_links: report.incoming.len(),
                    files,
                };
                print_json(out, Some(meta), &view, cli.pretty)?;
            } else if total {
                out.line(&by_source.len().to_string())?;
            } else if counts {
                for (src, cnt) in &by_source {
                    out.line(&format!("{src}\t{cnt}"))?;
                }
            } else {
                for src in by_source.keys() {
                    out.line(src)?;
                }
                if cli.verbose {
                    print_verbose_snapshot(out, &meta)?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Link {
            path,
            path_opt,
            apply,
            all,
            expect_blake3,
            allow_public_write,
        } => {
            let effective_path = resolve_optional_target("link", path, None, path_opt)?;
            if apply {
                if effective_path.is_none() && !all {
                    return Err(CliFailure::app(
                        "missing_target_scope",
                        "refusing vault-wide `cnx link --apply` without an explicit <path> or `--all`",
                    ));
                }
                let gates = WriteGateFlags::new(allow_public_write, false);
                let applied = apply_autolinks(
                    profile,
                    effective_path.as_deref(),
                    expect_blake3.as_deref(),
                    &gates,
                )
                .map_err(CliFailure::from_write_err)?;

                if cli.json {
                    print_json(out, applied.meta.clone(), &applied, cli.pretty)?;
                } else {
                    out.line(&format!(
                        "Applied {} autolink replacements across {} files",
                        applied.total_replacements, applied.files_modified
                    ))?;
                    for f in &applied.applied_files {
                        out.line(&format!(
                            "  - {} ({} replacements)",
                            f.rel_path, f.replacements_applied
                        ))?;
                    }
                    if let Some(ref w) = applied.index_warning {
                        let _ = writeln!(io::stderr(), "warning: {w}");
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }

            let (meta, proposals) =
                preview_autolinks(profile, effective_path.as_deref(), effective_read_sync)
                    .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
            if cli.json {
                print_json(out, Some(meta), &proposals, cli.pretty)?;
            } else {
                out.line(&format!("Autolink proposals ({}):", proposals.len()))?;
                for p in &proposals {
                    out.line(&format!(
                        "  - {}:L{}: '{}' -> {} (target: {})",
                        p.source_rel_path, p.line, p.expected_slice, p.replacement, p.target_id
                    ))?;
                }
                if cli.verbose {
                    print_verbose_snapshot(out, &meta)?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::New {
            title_or_path,
            name,
            path,
            aliases,
            description,
            categories,
            body,
            raw,
            overwrite,
            open,
            allow_public_write,
        } => {
            let target = resolve_required_target("new", title_or_path, name, path)?;
            let decoded_body = body.map(|b| if raw { b } else { unescape_cli_text(&b) });
            let outcome = create_note(
                profile,
                &NewNoteInput {
                    title_or_path: target,
                    aliases,
                    description,
                    categories,
                    body: decoded_body,
                    gates: WriteGateFlags::new(allow_public_write, false),
                },
                overwrite,
            )
            .map_err(CliFailure::from_write_err)?;

            if open {
                let open_opts = ObsidianRunnerOptions::default();
                match open_note_in_obsidian(profile, &outcome.rel_path, &open_opts) {
                    Ok(open_out) => {
                        let ok_open = matches!(
                            open_out.state,
                            ObsidianBridgeState::Succeeded | ObsidianBridgeState::Starting
                        ) || open_out.used_uri_fallback;
                        if !ok_open && !cli.json {
                            let detail = if !open_out.stderr.trim().is_empty() {
                                open_out.stderr.trim().to_string()
                            } else {
                                format!("state={:?}", open_out.state)
                            };
                            let _ = writeln!(
                                io::stderr(),
                                "warning: created {}, but failed to open in Obsidian ({detail})",
                                outcome.rel_path
                            );
                        }
                    }
                    Err(err) if !cli.json => {
                        let _ = writeln!(
                            io::stderr(),
                            "warning: created {}, but failed to open in Obsidian ({err})",
                            outcome.rel_path
                        );
                    }
                    Err(_) => {}
                }
            }

            if cli.json {
                print_json(out, outcome.meta.clone(), &outcome, cli.pretty)?;
            } else {
                out.line(&format!(
                    "Created {} (vault: {})",
                    outcome.rel_path,
                    profile.display_vault_root()
                ))?;
                if let Some(ref w) = outcome.index_warning {
                    let _ = writeln!(io::stderr(), "warning: {w}");
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Append {
            text,
            content,
            file,
            path,
            inline,
            raw,
            allow_public_write,
            allow_foreign_fs_write,
        } => {
            let raw_body = match (text, content) {
                (Some(_), Some(_)) => {
                    return Err(CliFailure::app(
                        "invalid_argument",
                        "pass either positional <content> or `content=<text>`, not both",
                    ));
                }
                (Some(t), None) | (None, Some(t)) => t,
                (None, None) => {
                    return Err(CliFailure::app(
                        "invalid_argument",
                        "`cnx append` requires content (pass `content=<text>` or positional `<text>`)",
                    ));
                }
            };
            let body = if raw {
                raw_body
            } else {
                unescape_cli_text(&raw_body)
            };
            let (target, resolve_by_name) = match (file, path) {
                (Some(_), Some(_)) => {
                    return Err(CliFailure::app(
                        "invalid_argument",
                        "pass either `file=<name>` or `path=<rel_path>`, not both",
                    ));
                }
                (Some(f), None) => (f, true),
                (None, Some(p)) => (p, false),
                (None, None) => {
                    return Err(CliFailure::app(
                        "invalid_argument",
                        "`cnx append` requires a target note (`file=<name>` or `path=<rel_path>`)",
                    ));
                }
            };
            let outcome = append_to_note(
                profile,
                &AppendInput {
                    target,
                    resolve_by_name,
                    content: body,
                    inline,
                    gates: WriteGateFlags::new(allow_public_write, allow_foreign_fs_write),
                },
            )
            .map_err(CliFailure::from_write_err)?;

            if cli.json {
                print_json(out, None, &outcome, cli.pretty)?;
            } else {
                out.line(&format!(
                    "Appended {} bytes to {} (vault: {})",
                    outcome.bytes_appended,
                    outcome.rel_path,
                    profile.display_vault_root()
                ))?;
                if let Some(ref w) = outcome.index_warning {
                    let _ = writeln!(io::stderr(), "warning: {w}");
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Cap {
            text,
            content,
            file,
            raw,
            allow_public_write,
            allow_foreign_fs_write,
        } => {
            let raw_body = match (text, content) {
                (Some(_), Some(_)) => {
                    return Err(CliFailure::app(
                        "invalid_argument",
                        "pass either positional <text> or `content=<text>`, not both",
                    ));
                }
                (Some(t), None) | (None, Some(t)) => t,
                (None, None) => {
                    return Err(CliFailure::app(
                        "invalid_argument",
                        "`cnx cap` requires capture text (pass `<text>` or `content=<text>`)",
                    ));
                }
            };
            let body = if raw {
                raw_body
            } else {
                unescape_cli_text(&raw_body)
            };
            let outcome = append_capture(
                profile,
                &CaptureInput {
                    text: body,
                    target_file: file,
                    gates: WriteGateFlags::new(allow_public_write, allow_foreign_fs_write),
                },
            )
            .map_err(CliFailure::from_write_err)?;

            if cli.json {
                print_json(out, None, &outcome, cli.pretty)?;
            } else {
                if cap_rerouted_from_public {
                    let _ = writeln!(
                        io::stderr(),
                        "note: public repository vault detected; routed capture to active private vault '{}' ({})",
                        sanitize_terminal_text(&profile.vault_name()),
                        sanitize_terminal_text(&profile.display_vault_root())
                    );
                }
                out.line(&format!(
                    "Captured into {} (vault: {}):",
                    outcome.rel_path,
                    profile.display_vault_root()
                ))?;
                for line in outcome.appended_line.lines() {
                    out.line(&format!("  {line}"))?;
                }
                if let Some(ref w) = outcome.index_warning {
                    let _ = writeln!(io::stderr(), "warning: {w}");
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Open {
            term,
            file,
            path,
            no_uri_fallback,
            dry_run_uri,
        } => {
            let target = resolve_required_target("open", term, file, path)?;
            let opts = ObsidianRunnerOptions {
                allow_uri_fallback: !no_uri_fallback,
                launch_uri_with_os: !dry_run_uri,
                dry_run_uri,
                ..ObsidianRunnerOptions::default()
            };
            let outcome = open_note_in_obsidian(profile, &target, &opts)
                .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;

            let ok_state = matches!(
                outcome.state,
                ObsidianBridgeState::Succeeded | ObsidianBridgeState::Starting
            ) || outcome.used_uri_fallback;

            if cli.json {
                print_json(out, outcome.snapshot_meta.clone(), &outcome, cli.pretty)?;
            } else if outcome.used_uri_fallback {
                out.line(&format!(
                    "Opened {} via URI fallback: {}",
                    outcome.target_rel_path.as_deref().unwrap_or(&target),
                    outcome.uri.as_deref().unwrap_or("")
                ))?;
            } else {
                out.line(&format!(
                    "Obsidian open [state={:?}] {}",
                    outcome.state,
                    outcome.target_rel_path.as_deref().unwrap_or(&target)
                ))?;
                if !outcome.stderr.trim().is_empty() && !ok_state {
                    let _ = writeln!(io::stderr(), "{}", outcome.stderr.trim());
                }
            }
            Ok(if ok_state {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }
        Commands::Unresolved {
            limit,
            total,
            counts,
        } => {
            let clamped_limit = clamp_cli_limit(limit);
            let (meta, (list, total_distinct)) =
                query_unresolved_with_total(profile, clamped_limit, effective_read_sync)
                    .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
            if cli.json {
                #[derive(Serialize)]
                struct UnresolvedView<'a> {
                    total_distinct: usize,
                    items: &'a [cnx_core::query::UnresolvedTermEntry],
                }
                let view = UnresolvedView {
                    total_distinct,
                    items: &list,
                };
                print_json(out, Some(meta), &view, cli.pretty)?;
            } else if total {
                out.line(&total_distinct.to_string())?;
            } else if counts {
                for item in &list {
                    out.line(&format!("{}\t{}", item.target, item.reference_count))?;
                }
            } else {
                out.line(&format!(
                    "Unresolved Missing Links ({} of {}):",
                    list.len(),
                    total_distinct
                ))?;
                for item in &list {
                    let hidden_citing = item
                        .citing_note_count
                        .saturating_sub(item.citing_notes.len());
                    let citing_suffix = if hidden_citing > 0 {
                        format!(", +{} more", hidden_citing)
                    } else {
                        String::new()
                    };
                    out.line(&format!(
                        "  - [[{}]] ({} refs across {} notes: {}{})",
                        item.target,
                        item.reference_count,
                        item.citing_note_count,
                        item.citing_notes.join(", "),
                        citing_suffix
                    ))?;
                }
                if total_distinct > list.len() {
                    let hidden = total_distinct - list.len();
                    out.line(&format_truncation_hint(
                        "unresolved links",
                        hidden,
                        total_distinct,
                        list.len(),
                    ))?;
                }
                if cli.verbose {
                    print_verbose_snapshot(out, &meta)?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Orphans { total } => {
            let (meta, files) = query_orphans(profile, effective_read_sync)
                .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
            if cli.json {
                #[derive(Serialize)]
                struct OrphansView<'a> {
                    total: usize,
                    files: &'a [String],
                }
                let view = OrphansView {
                    total: files.len(),
                    files: &files,
                };
                print_json(out, Some(meta), &view, cli.pretty)?;
            } else if total {
                out.line(&files.len().to_string())?;
            } else {
                for f in &files {
                    out.line(f)?;
                }
                if cli.verbose {
                    print_verbose_snapshot(out, &meta)?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Doctor => {
            // `doctor` always performs an incremental sync first unless `--no-sync` was requested.
            let doctor_sync = !cli.no_sync;
            let (meta, report) = run_doctor(profile, doctor_sync)
                .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
            let exit = if report.healthy {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            };
            if cli.json {
                print_json(out, Some(meta), &report, cli.pretty)?;
            } else {
                out.line(&format!(
                    "Vault health: {} ({} errors, {} warnings, {} info)",
                    if report.healthy {
                        "HEALTHY"
                    } else {
                        "ISSUES_FOUND"
                    },
                    report.error_count,
                    report.warning_count,
                    report.info_count
                ))?;
                for p in &report.profile_issues {
                    out.line(&format!("  [{}] {}: {}", p.severity, p.code, p.message))?;
                }
                for col in &report.path_collisions {
                    out.line(&format!("  [error] path_collision: {}", col.join(" <-> ")))?;
                }
                for sh in &report.shadow_collisions {
                    out.line(&format!(
                        "  [warning] shadow_collision '{}': {}",
                        sh.folded_term,
                        sh.candidate_notes.join(", ")
                    ))?;
                }
                for amb in &report.ambiguous_lexicon_terms {
                    out.line(&format!(
                        "  [warning] ambiguous_term '{}': {}",
                        amb.folded_term,
                        amb.candidate_notes.join(", ")
                    ))?;
                }
                for l in &report.ambiguous_links {
                    out.line(&format!(
                        "  [error] {}:L{} [[{}]] — {}",
                        l.source_id, l.line, l.raw_target, l.detail
                    ))?;
                }
                for b in &report.broken_fragments {
                    out.line(&format!(
                        "  [error] {}:L{} [[{}]] — {}",
                        b.source_id, b.line, b.raw_target, b.detail
                    ))?;
                }
                for a in &report.bare_alias_links {
                    out.line(&format!(
                        "  [warning] {}:L{} [[{}]] — {}",
                        a.source_id, a.line, a.raw_target, a.detail
                    ))?;
                }
                for fm in &report.frontmatter_issues {
                    out.line(&format!(
                        "  [{}] {} ({}): {}",
                        fm.severity, fm.note_id, fm.code, fm.message
                    ))?;
                }
                if !report.orphan_concepts.is_empty() {
                    out.line(&format!(
                        "  [info] orphan_concepts ({}): {}",
                        report.orphan_concepts.len(),
                        report.orphan_concepts.join(", ")
                    ))?;
                }
                if cli.verbose {
                    print_verbose_snapshot(out, &meta)?;
                }
            }
            Ok(exit)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_get(
    profile: &ResolvedVaultProfile,
    out: &mut OutputBuf,
    term: &str,
    full: bool,
    limit: usize,
    force_sync: bool,
    json_mode: bool,
    pretty_mode: bool,
    verbose: bool,
    from_external_shorthand: bool,
) -> Result<ExitCode, CliFailure> {
    // Avoid triggering an expensive cold full-vault sync on an obvious subcommand typo when the
    // index has not been initialized yet and no direct file with that name exists in the vault.
    if from_external_shorthand
        && !cnx_core::store::db_file_path(profile).is_file()
        && let Some(first_word) = term.split_whitespace().next()
        && let Some(suggested) = suggest_builtin_subcommand(first_word)
    {
        let maybe_direct_note = profile.vault_root.join(format!("{term}.md")).is_file()
            || profile
                .index_roots
                .iter()
                .filter(|r| !r.is_empty())
                .any(|r| {
                    profile
                        .vault_root
                        .join(r)
                        .join(format!("{term}.md"))
                        .is_file()
                });
        if !maybe_direct_note {
            return Err(CliFailure::app(
                "unknown_subcommand",
                format!(
                    "no concept matched '{term}'; did you mean `cnx {suggested}`? (use `cnx get \"{term}\"` to force corpus lookup)"
                ),
            ));
        }
    }

    let (meta, outcome) = get_term(profile, term, full, force_sync, limit)
        .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;

    if from_external_shorthand
        && let GetOutcome::ConcordanceFallback { ref concordance } = outcome
        && concordance.occurrence_count == 0
        && let Some(first_word) = term.split_whitespace().next()
        && let Some(suggested) = suggest_builtin_subcommand(first_word)
    {
        return Err(CliFailure::app(
            "unknown_subcommand",
            format!(
                "no concept matched '{term}'; did you mean `cnx {suggested}`? (use `cnx get \"{term}\"` to force corpus lookup)"
            ),
        ));
    }

    let exit_code = match &outcome {
        GetOutcome::Ambiguous { .. } => ExitCode::from(2),
        GetOutcome::Concept { .. } | GetOutcome::ConcordanceFallback { .. } => ExitCode::SUCCESS,
    };

    if json_mode {
        print_json(out, Some(meta), &outcome, pretty_mode)?;
        return Ok(exit_code);
    }

    match outcome {
        GetOutcome::Concept { card } => {
            out.line(&format!("{} ({})", card.title, card.id))?;
            if !card.aliases.is_empty() {
                out.line(&format!("Aliases: {}", card.aliases.join(", ")))?;
            }
            if !card.categories.is_empty() {
                let cats: Vec<String> = card
                    .categories
                    .iter()
                    .map(|c| {
                        if c.resolution_kind == "plain" {
                            match c.resolved_id.as_deref() {
                                Some(rid) => format!("{} -> {} (plain)", c.raw_target, rid),
                                None => format!("{} (plain)", c.raw_target),
                            }
                        } else {
                            format!("[[{}]] ({})", c.raw_target, c.resolution_kind)
                        }
                    })
                    .collect();
                out.line(&format!("Categories: {}", cats.join(", ")))?;
            }
            if !card.definition_summary.is_empty() {
                out.line("\nDefinition:")?;
                for line in card.definition_summary.lines() {
                    out.line(&format!("  {line}"))?;
                }
            }
            if !card.category_members.is_empty() {
                let hidden_members = card
                    .category_member_count
                    .saturating_sub(card.category_members.len());
                let suffix = if hidden_members > 0 {
                    format!(", +{} more", hidden_members)
                } else {
                    String::new()
                };
                out.line(&format!(
                    "\nCategory Members ({}): {}{}",
                    card.category_member_count,
                    card.category_members.join(", "),
                    suffix
                ))?;
            }
            if !card.outgoing_links.is_empty() {
                let outs: Vec<String> = card
                    .outgoing_links
                    .iter()
                    .map(|o| format!("[[{}]]", o.raw_target))
                    .collect();
                out.line(&format!(
                    "\nOutgoing Links ({}): {}",
                    outs.len(),
                    outs.join(", ")
                ))?;
            }
            let prose_total = card.mention_counts.prose_total();
            out.line(&format!(
                "\nContextual Mentions (explicit_body={}, implicit={}):",
                card.mention_counts.explicit_body, card.mention_counts.implicit_mention
            ))?;
            for m in &card.mentions {
                out.line(&format!(
                    "  - [{}] {}:L{} — {}",
                    m.origin,
                    m.source_id,
                    m.line,
                    truncate_display_width(&m.snippet, 110)
                ))?;
            }
            if prose_total > card.mentions.len() {
                let hidden = prose_total - card.mentions.len();
                out.line(&format_truncation_hint(
                    "mentions",
                    hidden,
                    prose_total,
                    card.mentions.len(),
                ))?;
            }
            if let Some(body) = &card.raw_body {
                out.line(&format!("\n--- Raw Markdown ---\n{body}"))?;
            }
        }
        GetOutcome::Ambiguous { query, candidates } => {
            out.line(&format!("Ambiguous term '{query}' matches multiple notes:"))?;
            for c in candidates {
                out.line(&format!("  - {c}"))?;
            }
        }
        GetOutcome::ConcordanceFallback { concordance } => {
            out.line(&format!(
                "No note found for '{}' (unresolved inbound links: {}).",
                concordance.query, concordance.unresolved_reference_count
            ))?;
            out.line(&format!(
                "Corpus Concordance ({} occurrences across {} segments):",
                concordance.occurrence_count, concordance.segment_count
            ))?;
            for p in &concordance.passages {
                let preview = format_passage_preview(&p.plain_text, &p.hits, 120, out.use_color);
                out.line_pre_sanitized(&format!(
                    "  - {} ({}):L{}-L{} — {preview}",
                    sanitize_terminal_text(&p.source_title),
                    sanitize_terminal_text(&p.source_id),
                    p.start_line,
                    p.end_line,
                ))?;
            }
            if concordance.segment_count > concordance.passages.len() {
                let hidden = concordance.segment_count - concordance.passages.len();
                out.line(&format_truncation_hint(
                    "segments",
                    hidden,
                    concordance.segment_count,
                    concordance.passages.len(),
                ))?;
            }
        }
    }
    if verbose {
        print_verbose_snapshot(out, &meta)?;
    }
    Ok(exit_code)
}

fn resolve_optional_target(
    cmd: &str,
    positional: Option<String>,
    file: Option<String>,
    path: Option<String>,
) -> Result<Option<String>, CliFailure> {
    let mut chosen: Option<String> = None;
    for candidate in [positional, file, path].into_iter().flatten() {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            continue;
        }
        if chosen.is_some() {
            return Err(CliFailure::app(
                "invalid_argument",
                format!(
                    "`cnx {cmd}` accepts only one target (positional, `file=<name>`, or `path=<rel_path>`)"
                ),
            ));
        }
        chosen = Some(trimmed.to_string());
    }
    Ok(chosen)
}

fn resolve_required_target(
    cmd: &str,
    positional: Option<String>,
    file: Option<String>,
    path: Option<String>,
) -> Result<String, CliFailure> {
    resolve_optional_target(cmd, positional, file, path)?.ok_or_else(|| {
        CliFailure::app(
            "invalid_argument",
            format!("`cnx {cmd}` requires a target note (pass `<name>`, `file=<name>`, or `path=<rel_path>`)"),
        )
    })
}

fn run_vault(
    profile: &ResolvedVaultProfile,
    info_field: Option<&str>,
    force_sync: bool,
    out: &mut OutputBuf,
    json_mode: bool,
    pretty_mode: bool,
) -> Result<ExitCode, CliFailure> {
    let name = profile.vault_name();
    let path = profile.display_vault_root();
    let vis_str = match profile.visibility {
        VaultVisibility::Private => "private",
        VaultVisibility::Public => "public",
    };

    if let Some(field) = info_field {
        let key = field.to_ascii_lowercase();
        let (meta_opt, value_str): (Option<SnapshotMeta>, String) = match key.as_str() {
            "name" => (None, name),
            "path" => (None, path),
            "vault_id" | "id" => (None, profile.vault_id.clone()),
            "visibility" => (None, vis_str.to_string()),
            "cache" => (None, profile.display_cache_dir()),
            "files" | "notes" => {
                let (m, stats) = query_vault_stats(profile, force_sync)
                    .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
                (Some(m), stats.indexed_notes.to_string())
            }
            "size" => {
                let (m, stats) = query_vault_stats(profile, force_sync)
                    .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
                (Some(m), stats.indexed_bytes.to_string())
            }
            other => {
                return Err(CliFailure::app(
                    "invalid_argument",
                    format!(
                        "unsupported `info={other}` field (expected one of: name, path, files, size, vault_id, visibility, cache)"
                    ),
                ));
            }
        };
        if json_mode {
            #[derive(Serialize)]
            struct VaultFieldView<'a> {
                field: &'a str,
                value: &'a str,
            }
            print_json(
                out,
                meta_opt,
                &VaultFieldView {
                    field: &key,
                    value: &value_str,
                },
                pretty_mode,
            )?;
        } else {
            out.line(&value_str)?;
        }
        return Ok(ExitCode::SUCCESS);
    }

    let (meta, stats) = query_vault_stats(profile, force_sync)
        .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
    let cache_bytes = cache_storage_bytes(profile);

    if json_mode {
        #[derive(Serialize)]
        struct VaultInfoView<'a> {
            name: &'a str,
            path: &'a str,
            files: usize,
            size: u64,
            vault_id: &'a str,
            visibility: &'a str,
            index_roots: &'a [String],
            write_roots: &'a [String],
            cache_dir: String,
            cache_bytes: u64,
        }
        let view = VaultInfoView {
            name: &name,
            path: &path,
            files: stats.indexed_notes,
            size: stats.indexed_bytes,
            vault_id: &profile.vault_id,
            visibility: vis_str,
            index_roots: &profile.index_roots,
            write_roots: &profile.write_roots,
            cache_dir: profile.display_cache_dir(),
            cache_bytes,
        };
        print_json(out, Some(meta), &view, pretty_mode)?;
    } else {
        let roots_label = profile
            .index_roots
            .iter()
            .map(|r| if r.is_empty() { "." } else { r.as_str() })
            .collect::<Vec<_>>()
            .join(", ");
        out.line(&format!("name\t{name}"))?;
        out.line(&format!("path\t{path}"))?;
        out.line(&format!("files\t{}", stats.indexed_notes))?;
        out.line(&format!("size\t{}", stats.indexed_bytes))?;
        out.line(&format!("vault_id\t{}", profile.vault_id))?;
        out.line(&format!("visibility\t{vis_str}"))?;
        out.line(&format!("index_roots\t{roots_label}"))?;
        out.line(&format!("cache_bytes\t{cache_bytes}"))?;
    }
    Ok(ExitCode::SUCCESS)
}

#[allow(clippy::too_many_arguments)]
fn run_vaults(
    explicit_vault: Option<&Path>,
    cwd: &Path,
    total_only: bool,
    verbose: bool,
    out: &mut OutputBuf,
    json_mode: bool,
    pretty_mode: bool,
) -> Result<ExitCode, CliFailure> {
    let active = ResolvedVaultProfile::discover(explicit_vault, cwd).ok();
    let items = list_available_vaults(active.as_ref());

    if json_mode {
        #[derive(Serialize)]
        struct VaultsEnvelope<'a> {
            total: usize,
            vaults: &'a [VaultListItem],
        }
        let payload = VaultsEnvelope {
            total: items.len(),
            vaults: &items,
        };
        print_json(out, None, &payload, pretty_mode)?;
    } else if total_only {
        out.line(&items.len().to_string())?;
    } else {
        for item in &items {
            if verbose {
                out.line(&format!("{}\t{}", item.name, item.path))?;
            } else {
                out.line(&item.name)?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[allow(clippy::too_many_arguments)]
fn run_init(
    cwd: &Path,
    path: Option<PathBuf>,
    visibility: Option<&str>,
    index_roots: Vec<String>,
    write_roots: Vec<String>,
    force: bool,
    make_active: bool,
    no_sync: bool,
    out: &mut OutputBuf,
    json_mode: bool,
    pretty_mode: bool,
) -> Result<ExitCode, CliFailure> {
    let target_dir = match path {
        Some(p) if p.is_absolute() => p,
        Some(p) => cwd.join(p),
        None => cwd.to_path_buf(),
    };
    let parsed_visibility = match visibility {
        Some("private") => Some(VaultVisibility::Private),
        Some("public") => Some(VaultVisibility::Public),
        Some(other) => {
            return Err(CliFailure::app(
                "invalid_argument",
                format!("unsupported visibility '{other}' (expected 'private' or 'public')"),
            ));
        }
        None => None,
    };

    let (profile, outcome) = init_vault(
        &target_dir,
        &InitVaultOptions {
            visibility: parsed_visibility,
            index_roots,
            write_roots,
            force,
        },
    )
    .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;

    if make_active {
        set_active_vault(&profile.display_vault_root(), cwd)
            .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
    }

    let (sync_meta, indexed_notes) = if no_sync {
        (None, None)
    } else {
        let sync_out = sync_vault(&profile, SyncOptions::default())
            .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
        let total = sync_out.added_notes + sync_out.updated_notes + sync_out.unchanged_notes;
        (Some(sync_out.meta), Some(total))
    };

    if json_mode {
        #[derive(Serialize)]
        struct InitResponse<'a> {
            vault_root: &'a str,
            vault_name: &'a str,
            vault_id: &'a str,
            config_path: &'a str,
            visibility: VaultVisibility,
            index_roots: &'a [String],
            write_roots: &'a [String],
            overwritten: bool,
            active_set: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            indexed_notes: Option<usize>,
        }
        let payload = InitResponse {
            vault_root: &outcome.vault_root,
            vault_name: &outcome.vault_name,
            vault_id: &outcome.vault_id,
            config_path: &outcome.config_path,
            visibility: outcome.visibility,
            index_roots: &outcome.index_roots,
            write_roots: &outcome.write_roots,
            overwritten: outcome.overwritten,
            active_set: make_active,
            indexed_notes,
        };
        print_json(out, sync_meta, &payload, pretty_mode)?;
    } else {
        let vis_label = match outcome.visibility {
            VaultVisibility::Private => "private",
            VaultVisibility::Public => "public",
        };
        let sync_suffix = match indexed_notes {
            Some(n) => format!("; indexed {n} notes"),
            None => String::new(),
        };
        let active_suffix = if make_active {
            "; set as active vault"
        } else {
            ""
        };
        out.line(&format!(
            "Initialized {} vault '{}' at {} ({}{sync_suffix}{active_suffix})",
            vis_label, outcome.vault_name, outcome.vault_root, outcome.config_path
        ))?;
    }
    Ok(ExitCode::SUCCESS)
}

fn run_active(
    explicit_vault: Option<&Path>,
    cwd: &Path,
    vault_arg: Option<String>,
    clear: bool,
    out: &mut OutputBuf,
    json_mode: bool,
    pretty_mode: bool,
) -> Result<ExitCode, CliFailure> {
    #[derive(Serialize)]
    struct ActiveVaultInfo {
        name: String,
        path: String,
        vault_id: String,
        visibility: VaultVisibility,
    }

    let target_spec = match (vault_arg, explicit_vault) {
        (Some(_), Some(_)) => {
            return Err(CliFailure::app(
                "invalid_argument",
                "pass either positional <vault> or `--vault`, not both",
            ));
        }
        (Some(v), None) => Some(v),
        (None, Some(p)) => Some(p.to_string_lossy().into_owned()),
        (None, None) => None,
    };

    if clear && target_spec.is_some() {
        return Err(CliFailure::app(
            "invalid_argument",
            "pass either a target vault or `--clear`, not both",
        ));
    }

    if clear {
        let cleared =
            clear_active_vault().map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
        if json_mode {
            #[derive(Serialize)]
            struct ClearView {
                active_vault: Option<ActiveVaultInfo>,
                cleared: bool,
            }
            print_json(
                out,
                None,
                &ClearView {
                    active_vault: None,
                    cleared,
                },
                pretty_mode,
            )?;
        } else if cleared {
            out.line("Cleared active default vault.")?;
        } else {
            out.line("No active default vault was set.")?;
        }
        return Ok(ExitCode::SUCCESS);
    }

    if let Some(spec) = target_spec {
        let profile = set_active_vault(&spec, cwd)
            .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
        let info = ActiveVaultInfo {
            name: profile.vault_name(),
            path: profile.display_vault_root(),
            vault_id: profile.vault_id.clone(),
            visibility: profile.visibility,
        };
        if json_mode {
            #[derive(Serialize)]
            struct ActiveSetView {
                active_vault: ActiveVaultInfo,
            }
            print_json(
                out,
                None,
                &ActiveSetView { active_vault: info },
                pretty_mode,
            )?;
        } else {
            out.line(&format!(
                "Active vault set to {} ({})",
                info.name, info.path
            ))?;
        }
        return Ok(ExitCode::SUCCESS);
    }

    let configured_path =
        read_active_vault().map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
    let mut stale_active_path: Option<String> = None;
    let configured_info = match configured_path {
        Some(ref p) => match ResolvedVaultProfile::from_vault_root(p) {
            Ok(prof) => Some(ActiveVaultInfo {
                name: prof.vault_name(),
                path: prof.display_vault_root(),
                vault_id: prof.vault_id.clone(),
                visibility: prof.visibility,
            }),
            Err(_) => {
                stale_active_path = Some(display_clean_path(p));
                None
            }
        },
        None => None,
    };
    let fallback_info = if configured_info.is_none() {
        list_obsidian_vaults()
            .into_iter()
            .find(|v| v.exists)
            .and_then(|v| ResolvedVaultProfile::from_vault_root(&v.host_path).ok())
            .map(|prof| ActiveVaultInfo {
                name: prof.vault_name(),
                path: prof.display_vault_root(),
                vault_id: prof.vault_id.clone(),
                visibility: prof.visibility,
            })
    } else {
        None
    };

    if json_mode {
        #[derive(Serialize)]
        struct ActiveShowView {
            active_vault: Option<ActiveVaultInfo>,
            #[serde(skip_serializing_if = "Option::is_none")]
            stale_active_path: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            obsidian_fallback: Option<ActiveVaultInfo>,
        }
        print_json(
            out,
            None,
            &ActiveShowView {
                active_vault: configured_info,
                stale_active_path,
                obsidian_fallback: fallback_info,
            },
            pretty_mode,
        )?;
    } else if let Some(info) = configured_info {
        let vis_label = match info.visibility {
            VaultVisibility::Private => "private",
            VaultVisibility::Public => "public",
        };
        out.line(&format!("name\t{}", info.name))?;
        out.line(&format!("path\t{}", info.path))?;
        out.line(&format!("vault_id\t{}", info.vault_id))?;
        out.line(&format!("visibility\t{vis_label}"))?;
    } else if let Some(stale) = stale_active_path {
        out.line(&format!(
            "Configured active vault path no longer exists: {stale} (run `cnx active <path|name>` or `cnx active --clear`)."
        ))?;
    } else if let Some(fb) = fallback_info {
        out.line(&format!(
            "No active vault pinned via `cnx active` (falling back to Obsidian vault '{}' at {}).",
            fb.name, fb.path
        ))?;
    } else {
        out.line("No active default vault set (run `cnx active <path|name>` to choose one).")?;
    }
    Ok(ExitCode::SUCCESS)
}

#[allow(clippy::too_many_arguments)]
fn run_ob(
    explicit_vault: Option<&Path>,
    cwd: &Path,
    timeout_ms: u64,
    args: Vec<String>,
    out: &mut OutputBuf,
    json_mode: bool,
    pretty_mode: bool,
) -> Result<ExitCode, CliFailure> {
    let clamped_timeout_ms = timeout_ms.clamp(MIN_OB_TIMEOUT_MS, MAX_OB_TIMEOUT_MS);
    let opts = ObsidianRunnerOptions {
        timeout: Duration::from_millis(clamped_timeout_ms),
        allow_uri_fallback: false,
        launch_uri_with_os: false,
        ..ObsidianRunnerOptions::default()
    };

    let env_vault_set = std::env::var("CNX_VAULT")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    let user_passed_explicit_vault = explicit_vault.is_some() || env_vault_set;
    let args_specify_vault = args.iter().any(|a| a.starts_with("vault="));

    let outcome = if user_passed_explicit_vault {
        let profile = ResolvedVaultProfile::discover(explicit_vault, cwd)
            .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?;
        exec_obsidian_cli(&profile, &args, &opts)
            .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?
    } else if is_global_obsidian_command(&args) || args_specify_vault {
        exec_obsidian_cli_unbound(cwd, &args, &opts)
            .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?
    } else {
        match ResolvedVaultProfile::discover(None, cwd) {
            Ok(profile) => exec_obsidian_cli(&profile, &args, &opts)
                .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?,
            Err(ProfileError::VaultNotConfigured) => {
                exec_obsidian_cli_unbound(cwd, &args, &opts)
                    .map_err(|e| CliFailure::app(e.error_code(), e.to_string()))?
            }
            Err(err) => return Err(CliFailure::app(err.error_code(), err.to_string())),
        }
    };

    let ok_state = matches!(
        outcome.state,
        ObsidianBridgeState::Succeeded | ObsidianBridgeState::Starting
    );

    if json_mode {
        print_json(out, None, &outcome, pretty_mode)?;
    } else {
        if !outcome.stdout.is_empty() {
            out.line(outcome.stdout.trim_end_matches('\n'))?;
        }
        if !outcome.stderr.trim().is_empty() {
            let _ = writeln!(io::stderr(), "{}", outcome.stderr.trim());
        }
    }
    Ok(if ok_state {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn run_config(
    profile: &ResolvedVaultProfile,
    out: &mut OutputBuf,
    json_mode: bool,
    pretty_mode: bool,
) -> Result<ExitCode, CliFailure> {
    #[derive(Serialize)]
    struct ConfigView<'a> {
        vault_root: String,
        manifest_path: Option<&'a str>,
        canonical_key: &'a str,
        vault_id: &'a str,
        host_os: &'a str,
        write_owner: VaultOwnerOsView,
        visibility: VaultVisibility,
        index_roots: &'a [String],
        write_roots: &'a [String],
        corpus_only_patterns: &'a [String],
        exclude_patterns: &'a [String],
        autolink: &'a AutolinkConfig,
        cache_dir: String,
        cache_bytes: u64,
    }

    #[derive(Serialize)]
    struct VaultOwnerOsView {
        owner: Option<cnx_core::path_bridge::VaultOwnerOs>,
        writable_on_this_host: bool,
    }

    let view = ConfigView {
        vault_root: profile.display_vault_root(),
        manifest_path: profile.manifest_rel_path.as_deref(),
        canonical_key: &profile.canonical_key,
        vault_id: &profile.vault_id,
        host_os: profile.host_os.as_str(),
        write_owner: VaultOwnerOsView {
            owner: profile.write_owner,
            writable_on_this_host: profile.can_write_on_current_host(),
        },
        visibility: profile.visibility,
        index_roots: &profile.index_roots,
        write_roots: &profile.write_roots,
        corpus_only_patterns: &profile.corpus_only_patterns,
        exclude_patterns: &profile.exclude_patterns,
        autolink: &profile.autolink,
        cache_dir: profile.display_cache_dir(),
        cache_bytes: cache_storage_bytes(profile),
    };

    if json_mode {
        print_json(out, None, &view, pretty_mode)?;
    } else {
        let format_roots = |roots: &[String]| -> String {
            if roots.is_empty() {
                "(none)".to_string()
            } else {
                roots
                    .iter()
                    .map(|r| if r.is_empty() { "." } else { r.as_str() })
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        };
        let format_list = |items: &[String]| -> String {
            if items.is_empty() {
                "(none)".to_string()
            } else {
                items.join(", ")
            }
        };
        let vis_str = match view.visibility {
            VaultVisibility::Private => "private",
            VaultVisibility::Public => "public",
        };
        let owner_label = match view.write_owner.owner {
            Some(o) => o.as_str(),
            None => "any",
        };
        out.line(&format!("Vault Root:   {}", view.vault_root))?;
        out.line(&format!(
            "Manifest:     {}",
            view.manifest_path.unwrap_or("(defaults)")
        ))?;
        out.line(&format!("Canonical:    {}", view.canonical_key))?;
        out.line(&format!("Vault ID:     {}", view.vault_id))?;
        out.line(&format!("Host OS:      {}", view.host_os))?;
        out.line(&format!(
            "Write Owner:  {} (writable_here={})",
            owner_label, view.write_owner.writable_on_this_host
        ))?;
        out.line(&format!("Visibility:   {vis_str}"))?;
        out.line(&format!("Index Roots:  {}", format_roots(view.index_roots)))?;
        out.line(&format!("Write Roots:  {}", format_roots(view.write_roots)))?;
        out.line(&format!(
            "Corpus Only:  {}",
            format_list(view.corpus_only_patterns)
        ))?;
        out.line(&format!(
            "Exclude:      {}",
            format_list(view.exclude_patterns)
        ))?;
        out.line(&format!(
            "Autolink:     enabled={}, min_cjk={}, min_ascii={}, ignore=[{}]",
            view.autolink.enabled,
            view.autolink.min_cjk_chars,
            view.autolink.min_ascii_chars,
            view.autolink.ignore_terms.join(", ")
        ))?;
        out.line(&format!(
            "Cache Dir:    {} ({} bytes)",
            view.cache_dir, view.cache_bytes
        ))?;
    }
    Ok(ExitCode::SUCCESS)
}

fn print_json<T: Serialize>(
    out: &mut OutputBuf,
    meta: Option<SnapshotMeta>,
    data: &T,
    pretty: bool,
) -> Result<(), CliFailure> {
    let env = JsonEnvelope {
        schema_version: 1,
        ok: true,
        meta,
        data,
    };
    if pretty {
        serde_json::to_writer_pretty(&mut out.writer, &env)
    } else {
        serde_json::to_writer(&mut out.writer, &env)
    }
    .map_err(|e| {
        if e.is_io() && e.io_error_kind() == Some(io::ErrorKind::BrokenPipe) {
            CliFailure::BrokenPipe
        } else {
            CliFailure::app("json_error", e.to_string())
        }
    })?;
    out.writer.write_all(b"\n").map_err(map_stdout_err)
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

fn format_utc_iso8601(epoch_ms: u64) -> String {
    let total_secs = (epoch_ms / 1000) as i64;
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn print_verbose_snapshot(out: &mut OutputBuf, meta: &SnapshotMeta) -> Result<(), CliFailure> {
    out.line(&format!(
        "[snapshot: os={} vault={} gen={} committed={}]",
        meta.host_os,
        meta.vault_id,
        meta.index_generation,
        format_utc_iso8601(meta.committed_at_ms)
    ))
}

fn human_match_tier(tier: &str) -> &'static str {
    match tier {
        "exact_term" => "exact match",
        "prefix_term" => "prefix match",
        "substring_term" => "substring match",
        "definition" => "definition match",
        _ => "match",
    }
}

fn char_display_width(ch: char) -> usize {
    let cp = ch as u32;
    if cp < 0x20
        || (0x7F..0xA0).contains(&cp)
        || matches!(
            cp,
            0x0300..=0x036F
                | 0x1AB0..=0x1AFF
                | 0x1DC0..=0x1DFF
                | 0x200B..=0x200F
                | 0x20D0..=0x20FF
                | 0xFE00..=0xFE0F
                | 0xFE20..=0xFE2F
        )
    {
        0
    } else if matches!(
        cp,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    ) {
        2
    } else {
        1
    }
}

fn truncate_display_width(s: &str, max_cols: usize) -> String {
    let mut cols = 0usize;
    let mut out = String::new();
    for ch in s.chars() {
        let w = char_display_width(ch);
        if cols + w > max_cols {
            out.push('…');
            return out;
        }
        cols += w;
        out.push(ch);
    }
    out
}

fn format_passage_preview(
    plain: &str,
    hits: &[ConcordanceHitSpan],
    max_cols: usize,
    use_color: bool,
) -> String {
    if hits.is_empty() {
        return sanitize_terminal_text(&truncate_display_width(plain, max_cols)).into_owned();
    }

    let first = &hits[0];
    let total_cols: usize = plain.chars().map(char_display_width).sum();
    let (win_start, win_end, prefix_ellipsis, suffix_ellipsis) = if total_cols <= max_cols {
        (0usize, plain.len(), false, false)
    } else {
        let pre_budget = max_cols / 3;
        let mut s_byte = first.plain_start.min(plain.len());
        let mut used_pre = 0usize;
        for (idx, ch) in plain[..s_byte].char_indices().rev() {
            let w = char_display_width(ch);
            if used_pre + w > pre_budget {
                break;
            }
            used_pre += w;
            s_byte = idx;
        }
        let mut e_byte = s_byte;
        let mut used_total = 0usize;
        for (rel_idx, ch) in plain[s_byte..].char_indices() {
            let w = char_display_width(ch);
            if used_total + w > max_cols {
                break;
            }
            used_total += w;
            e_byte = s_byte + rel_idx + ch.len_utf8();
        }
        (s_byte, e_byte, s_byte > 0, e_byte < plain.len())
    };

    let mut rendered = String::new();
    if prefix_ellipsis {
        rendered.push('…');
    }
    let mut cursor = win_start;
    for h in hits {
        if h.plain_end <= win_start || h.plain_start >= win_end {
            continue;
        }
        let hs = h.plain_start.max(win_start);
        let he = h.plain_end.min(win_end);
        if hs < cursor || !plain.is_char_boundary(hs) || !plain.is_char_boundary(he) {
            continue;
        }
        rendered.push_str(&sanitize_terminal_text(&plain[cursor..hs]));
        let safe_hit = sanitize_terminal_text(&plain[hs..he]);
        if use_color {
            rendered.push_str("\x1b[1;36m");
            rendered.push_str(&safe_hit);
            rendered.push_str("\x1b[0m");
        } else {
            rendered.push_str(&safe_hit);
        }
        cursor = he;
    }
    if cursor < win_end {
        rendered.push_str(&sanitize_terminal_text(&plain[cursor..win_end]));
    }
    if suffix_ellipsis {
        rendered.push('…');
    }
    rendered
}

fn map_stdout_err(err: io::Error) -> CliFailure {
    if err.kind() == io::ErrorKind::BrokenPipe {
        CliFailure::BrokenPipe
    } else {
        CliFailure::app("io_error", err.to_string())
    }
}

fn suggest_builtin_subcommand(token: &str) -> Option<&'static str> {
    if token.len() < 3 || !token.is_ascii() {
        return None;
    }
    let lower = token.to_ascii_lowercase();
    let max_dist = if lower.len() >= 5 { 2 } else { 1 };
    let mut best: Option<(&'static str, usize)> = None;
    for &cmd in known_subcommand_names() {
        if cmd == "help" || lower == cmd {
            continue;
        }
        let d = ascii_levenshtein(lower.as_bytes(), cmd.as_bytes());
        if d <= max_dist && best.is_none_or(|(_, best_d)| d < best_d) {
            best = Some((cmd, d));
        }
    }
    best.map(|(cmd, _)| cmd)
}

fn ascii_levenshtein(a: &[u8], b: &[u8]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn known_subcommands_matches_clap_definition() {
        let cmd = Cli::command();
        cmd.clone().debug_assert();
        let mut expected: BTreeSet<String> = BTreeSet::new();
        for sub in cmd.get_subcommands() {
            expected.insert(sub.get_name().to_string());
            for alias in sub.get_all_aliases() {
                expected.insert(alias.to_string());
            }
        }
        expected.insert("help".to_string());

        let actual: BTreeSet<String> = KNOWN_SUBCOMMANDS.iter().map(|s| (*s).to_string()).collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn terminal_sanitizer_borrows_clean_text_and_preserves_line_breaks() {
        assert!(matches!(
            super::sanitize_terminal_text("plain\t文本\n"),
            std::borrow::Cow::Borrowed(_)
        ));
        assert_eq!(
            super::sanitize_terminal_text("a\rb\r\n\x1b[32mc\x1b[0m"),
            "a\nb\nc"
        );
    }

    #[test]
    fn normalize_argv_supports_obsidian_cli_syntax_without_breaking_shorthand() {
        let to_vec = |xs: &[&str]| xs.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();

        let (args, short) = normalize_argv(to_vec(&[
            "cnx",
            "vault=cognexus",
            "search",
            "query=Auto Link",
            "path=docs",
            "limit=5",
            "format=json",
        ]));
        assert!(!short);
        assert_eq!(
            args,
            to_vec(&[
                "cnx",
                "--vault",
                "cognexus",
                "search",
                "--query",
                "Auto Link",
                "--path",
                "docs",
                "--limit",
                "5",
                "--json"
            ])
        );

        let (args, short) = normalize_argv(to_vec(&[
            "cnx",
            "create",
            "name=Meeting Notes",
            r"content=# Agenda\n- Item 1",
            "overwrite",
        ]));
        assert!(!short);
        assert_eq!(
            args,
            to_vec(&[
                "cnx",
                "create",
                "--name",
                "Meeting Notes",
                "--body",
                r"# Agenda\n- Item 1",
                "--overwrite"
            ])
        );
        assert_eq!(
            unescape_cli_text(
                r#"Line 1\n\tIndented\r\n\"quoted\" \'s\' \\path \u2192 \u{1F4A1} \d"#
            ),
            "Line 1\n\tIndented\r\n\"quoted\" 's' \\path \u{2192} \u{1F4A1} \\d"
        );

        // Bare title `open` must NOT be misinterpreted as `--open` flag.
        let (args, _) = normalize_argv(to_vec(&["cnx", "new", "open"]));
        assert_eq!(args, to_vec(&["cnx", "new", "open"]));

        // Shorthand lookup with leading `vault=` still routes to `get`.
        let (args, short) = normalize_argv(to_vec(&[
            "cnx",
            "vault=cognexus",
            "Auto Link",
            "format=json",
        ]));
        assert!(short);
        assert_eq!(
            args,
            to_vec(&["cnx", "--vault", "cognexus", "get", "Auto Link", "--json"])
        );

        // `cnx ob` leaves `vault=` untouched after `ob` while still hoisting `--json`.
        let (args, short) =
            normalize_argv(to_vec(&["cnx", "ob", "vault=cognexus", "vault", "--json"]));
        assert!(!short);
        assert_eq!(
            args,
            to_vec(&["cnx", "--json", "ob", "vault=cognexus", "vault"])
        );

        // Unified short aliases preserve bare modifier keywords as values and mark target seen.
        let (args, short) = normalize_argv(to_vec(&[
            "cnx",
            "create",
            "-N",
            "open",
            "-A",
            "total",
            "-D",
            "counts",
            "-C",
            "inline",
            "overwrite",
        ]));
        assert!(!short);
        assert_eq!(
            args,
            to_vec(&[
                "cnx",
                "create",
                "-N",
                "open",
                "-A",
                "total",
                "-D",
                "counts",
                "-C",
                "inline",
                "--overwrite",
            ])
        );

        let (args, _) = normalize_argv(to_vec(&["cnx", "backlinks", "-pAlpha.md", "counts"]));
        assert_eq!(
            args,
            to_vec(&["cnx", "backlinks", "-pAlpha.md", "--counts"])
        );
    }

    #[test]
    fn unified_short_aliases_match_across_all_subcommands() {
        let cmd = Cli::command();
        cmd.clone().debug_assert();

        let expected_shorts = [
            ("name", 'N'),
            ("alias", 'A'),
            ("path", 'p'),
            ("description", 'D'),
            ("category", 'C'),
        ];

        for sub in cmd.get_subcommands() {
            for arg in sub.get_arguments() {
                let mut long_names: Vec<&str> = Vec::new();
                if let Some(long) = arg.get_long() {
                    long_names.push(long);
                }
                if let Some(aliases) = arg.get_all_aliases() {
                    long_names.extend(aliases);
                }
                for (long_name, short_ch) in expected_shorts {
                    if long_names.contains(&long_name) {
                        assert_eq!(
                            arg.get_short(),
                            Some(short_ch),
                            "subcommand `{}` option `--{long_name}` must expose `-{short_ch}`",
                            sub.get_name()
                        );
                    }
                }
            }
        }
    }
}
