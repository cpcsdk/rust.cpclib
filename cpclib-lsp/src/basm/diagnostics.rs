//! Diagnostics for assembly files: parse/assembly errors mapped to LSP
//! diagnostics (recursive walk of the `AssemblerError` tree).

use std::sync::Arc;

use cpclib_asm::assembler::Env;
use cpclib_asm::parser::obtained::LocatedListing;
use cpclib_asm::preamble::ListingElement;
use cpclib_project::entry;
use tower_lsp::lsp_types::*;

use super::AssemblyAnalyzer;
use crate::common::document::Document;

/// Safety cap on the number of recovery re-parses `analyze` will attempt: a
/// pathological file with an error on (almost) every line would otherwise
/// trigger one re-parse per line, each parsing an ever-shrinking suffix of
/// the file - bounding it keeps worst-case cost roughly linear instead of
/// quadratic, and keeps the diagnostics list from growing unbounded.
const MAX_RECOVERY_ATTEMPTS: usize = 200;

impl AssemblyAnalyzer {
    /// Analyze the document and return diagnostics - the expensive real
    /// assemble (see `analyze_for_activity`'s own doc comment) always runs,
    /// as it always has. Every existing caller (tests, and any deliberate,
    /// explicitly-requested analysis) wants exactly that; only the
    /// automatic, on-every-open/every-edit path
    /// (`server::backend::spawn_deferred_analysis`) has a reason to skip it
    /// sometimes, so that path calls `analyze_for_activity` directly instead.
    // Only exercised by this module's own tests: the automatic path
    // (`spawn_deferred_analysis`) calls `analyze_for_activity` directly so
    // it can skip the expensive assemble on an inactive tab, and nothing
    // else needs the unconditional-`is_active` semantics `analyze` gives -
    // kept as the documented, test-covered "just analyze it" entry point.
    #[allow(dead_code)]
    pub fn analyze(&self, document: &Document) -> Vec<Diagnostic> {
        self.analyze_for_activity(document, true)
    }

    /// As [`Self::analyze`], but skips the expensive real assemble when
    /// `is_active` is false (unless the user explicitly asked for peephole
    /// analysis on this exact document, which always runs regardless -
    /// asking by hand should never be silently ignored just because the tab
    /// isn't focused right now).
    ///
    /// Exists because `analyze` used to run the same full multi-pass
    /// assemble (`dry_run_env` - tens of seconds on a real demo per its own
    /// doc comment) for *every* opened `.asm` file unconditionally, active
    /// or not. A workspace restore opening dozens of background tabs meant
    /// dozens of full assembles nobody asked for or was looking at - not a
    /// scheduling bug (that class of bug is what `spawn_blocking` already
    /// fixed elsewhere), just real, wasted CPU work for files the user isn't
    /// even viewing. `is_active` is `server::backend::CpcLspBackend::should_fully_assemble`'s
    /// answer - `true` whenever the client hasn't told us what's active yet
    /// (an older/different client, or before the first `cpclib.setActiveDocument`
    /// call), so nothing regresses for a client that never adopts it.
    ///
    /// basm's parser stops at the first syntax error, like most recursive-
    /// descent parsers - a single `parse_document` call only ever surfaces
    /// that first error. To report more of them at once, on failure this
    /// resumes parsing from the line right after the last error reported,
    /// against the rest of the file, and repeats until either the remainder
    /// parses cleanly, no error location can be determined (nothing to
    /// safely resume from), or the recovery cap is hit.
    pub fn analyze_for_activity(&self, document: &Document, is_active: bool) -> Vec<Diagnostic> {
        let disabled_parser_categories =
            super::parse::disabled_parser_warning_categories(&self.config().warnings);
        let full_text = document.text();
        let total_lines = full_text.lines().count();
        // Byte offset of the start of each line, indexed by 0-based line
        // number, precomputed once so `remaining` below can be a zero-copy
        // slice instead of `full_text.lines().skip(n).collect::<Vec<_>>().join("\n")`
        // rebuilt on every one of up to `MAX_RECOVERY_ATTEMPTS` retries -
        // for a file with errors scattered throughout it, that used to be
        // O(n²) in the worst case (each retry re-copying the whole
        // remaining tail). `line_starts.len()` is always >= `total_lines`
        // (an extra trailing entry for a final `\n` is harmless, never
        // indexed), so `line_starts[start_line]` is safe for every
        // `start_line < total_lines`.
        let mut line_starts: Vec<usize> = vec![0];
        line_starts.extend(full_text.match_indices('\n').map(|(i, _)| i + 1));

        let mut diagnostics = Vec::new();
        let mut start_line = 0usize;
        let mut attempts = 0usize;

        while start_line < total_lines && attempts < MAX_RECOVERY_ATTEMPTS {
            attempts += 1;

            let remaining = &full_text[line_starts[start_line]..];
            if remaining.trim().is_empty() {
                break;
            }

            // The very first attempt (the common case: the whole file, and
            // usually the only iteration this loop ever needs) is the exact
            // same parse `self.parse_document` already caches per document
            // version - go through it instead of a raw, uncached
            // `parse_source` call, so a clean-parsing file isn't fully
            // parsed twice per edit (once here, once more a few lines below
            // to build `listing`/`env` for the assembler-warnings pass).
            // Every retry after this first one parses a genuinely different
            // substring (the tail after the previous error), which
            // `parse_document` has no cached form of, so only start_line==0
            // can benefit - `Arc::from` below is just a pointer rewrap
            // (cheap, no `LocatedListing` clone), unifying both branches'
            // error type since `parse_document`'s own cache already stores
            // an `Arc`.
            let listing_with_errors: Arc<LocatedListing> = if start_line == 0 {
                match self.parse_document(document) {
                    Ok(_) => break, // the rest of the file parses cleanly
                    Err(e) => e
                }
            }
            else {
                match Self::parse_source(remaining, Some(&document.uri), disabled_parser_categories)
                {
                    Ok(_) => break,
                    Err(e) => Arc::from(e)
                }
            };
            let error = listing_with_errors.cpclib_error_unchecked();

            let mut chunk = Vec::new();
            collect_asm_diagnostics(error, None, document, &mut chunk);
            if chunk.is_empty() {
                // See `asm_diag`'s own comment on `NO_LOCATION_RANGE`: a
                // squiggle pinned to the start of the file reads as "the
                // error is on line 1" when this error carries no location
                // at all - saying so directly in the message removes the
                // ambiguity.
                chunk.push(Diagnostic {
                    range: NO_LOCATION_RANGE,
                    severity: Some(DiagnosticSeverity::ERROR),
                    source: Some("basm".to_string()),
                    message: format!(
                        "(exact location unknown) {}",
                        strip_ansi(&format!("{error}"))
                    ),
                    ..Default::default()
                });
            }

            // `collect_asm_diagnostics`/`asm_diag` fall back to
            // `NO_LOCATION_RANGE` themselves whenever a given error carries
            // no span (e.g. a top-level `FunctionError` with no parent
            // span). Only diagnostics with a *real* location can tell us
            // where it's safe to resume parsing; a sentinel's line 0 must
            // not pull the resume point backwards, and if nothing in this
            // chunk has a real location there is nothing to safely resume
            // from at all - stop after recording it, rather than risk an
            // infinite loop or re-reporting the same error forever.
            let max_located_line = chunk
                .iter()
                .filter(|d| d.range != NO_LOCATION_RANGE)
                .map(|d| d.range.end.line)
                .max();

            for mut d in chunk {
                d.range.start.line += start_line as u32;
                d.range.end.line += start_line as u32;
                diagnostics.push(d);
            }

            let Some(max_located_line) = max_located_line
            else {
                break;
            };
            start_line += max_located_line as usize + 1;
        }

        // The document parsed cleanly (the loop above only reaches here once
        // `parse_source` succeeds, or the file is empty) - only then is it
        // worth actually assembling to surface the assembler's own warnings
        // (e.g. `ld hl, de`, a "fake instruction" basm accepts but which
        // isn't real Z80). A document with syntax errors can't assemble
        // meaningfully, so skip the extra dry-run pass for it. `dry_run_env_cached`
        // (a real assemble, needed here for actual assembler warnings -
        // unlike most hover value-substitution, which only needs
        // `local_symbols_env_cached`'s lightweight local `EQU`/`SET`
        // resolution) is cached per document version, so this only pays
        // the real cost once per edit even though `analyze` and hover can
        // both request it for the same version.
        //
        // Uses `self.parse_document(document)` (the cached listing), not a
        // fresh `Self::parse_source` call the way the recovery loop above
        // does: `Env::address_trace` (`cpclib-asm`) keys recorded addresses
        // by the exact parse that produced them, not by source text alone,
        // so an address-aware constraint (`reachableByJr`, i.e. `jp2jr`)
        // silently resolves to nothing if the `Env` handed to
        // `collect_peephole_warnings` was cached against a *different*
        // parse than the `listing` passed alongside it - which a fresh
        // re-parse here would be whenever some other request (e.g. the
        // quickfix, or hover) already populated the env cache first via
        // `self.parse_document`. Reusing the same cached listing everywhere
        // guarantees they're always the same parse.
        //
        // `is_active || self.peephole_wanted(...)`: skip this whole block for
        // a background tab nobody's looking at, unless the user explicitly
        // asked for peephole analysis on this exact document by hand - that
        // request must never be silently dropped just because the tab isn't
        // focused right now.
        if (is_active || self.peephole_wanted(&document.uri))
            && diagnostics.is_empty()
            && let Ok(listing) = self.parse_document(document)
        {
            // The real project's `Env` when this document resolves to one
            // (see `diagnostics_env`'s own doc comment) - falls back to
            // today's standalone assemble otherwise. Every diagnostic this
            // block produces from `env` itself is symbolic/text-based, not
            // an address-shaped question, so completeness isn't checked the
            // way an address-aware caller of `dry_run_env_cached_checked`
            // would - but a real assembling *error* (not just an incomplete
            // address trace) is still worth surfacing: a document that
            // parses cleanly but fails to actually assemble (e.g. an
            // unknown symbol) used to report zero diagnostics here, because
            // nothing downstream of `env.warnings()` ever saw the discarded
            // error. Reuses `collect_asm_diagnostics`, the same walker real
            // parse errors go through, so this gets identical formatting/
            // location handling for free.
            let (mut env, real_error) = self.diagnostics_env(document, &listing);
            if let Some(error) = &real_error {
                collect_asm_diagnostics(error, None, document, &mut diagnostics);
            }
            collect_assembler_warnings(&env, document, &mut diagnostics);
            collect_firmware_literal_warnings(document, &mut diagnostics);
            enrich_fake_instruction_diagnostics(document, &mut diagnostics);
            Self::enrich_overflow_diagnostics(&listing, &mut env, &mut diagnostics);
            if self.config().warnings.unused_bindings {
                collect_unused_binding_warnings(&listing, document, &mut diagnostics);
            }
            if self.config().warnings.smc_label_without_equ {
                collect_smc_label_warnings(&listing, document, &mut diagnostics);
            }
            // Grey out the branches that will never assemble. The semantic
            // token pass marks them too, but only with the `deprecated`
            // modifier, which most themes render as strikethrough or ignore
            // outright - `Unnecessary` is what actually fades code in an
            // editor, and it is a plain LSP diagnostic tag rather than a
            // client-specific extension. Free here: `env` is the dry run this
            // block already paid for.
            if self.config().inactive_code
                && super::token::flatten_listing(listing.iter()).any(|t| t.is_if())
            {
                collect_inactive_region_hints(&listing, &mut env, document, &mut diagnostics);
            }
            // Either the warning class is on, or the user asked for this
            // document by hand (`cpclib.analyzePeephole`). The default is off
            // because answering costs a full project assemble.
            if self.peephole_wanted(&document.uri) {
                let (peephole_addresses, own_env) =
                    super::peephole::address_source(self, document, &listing);
                let before = diagnostics.len();
                super::peephole::collect_peephole_warnings(
                    &listing,
                    self.config().peephole_goal.into(),
                    peephole_addresses.as_addresses(own_env.as_ref()),
                    &document.uri,
                    &mut diagnostics
                );
                // A request narrowed to a selection reports only what falls
                // inside it - but note the analysis above ran over the whole
                // document regardless, because a match's safety depends on
                // the code around it.
                if let Some(scope) = self.peephole_scope(&document.uri) {
                    let mut kept = diagnostics.split_off(before);
                    kept.retain(|d| super::peephole::overlaps(&d.range, &scope));
                    diagnostics.extend(kept);
                }
            }
        }

        diagnostics
    }

    /// The `Env` diagnostics should read symbols/warnings from for
    /// `document` - the real project's `Env` when one resolves, falling
    /// back to a standalone assemble exactly as before otherwise (unsaved
    /// buffer, no resolvable project, or the project itself fails to
    /// assemble). Same shape as `peephole::resolve_peephole_addresses` -
    /// fails toward today's behavior, matching every other `Entry`
    /// consumer's own "best-effort, fails toward Unknown" philosophy.
    ///
    /// A document that only makes sense as part of a real program (relying
    /// on constants/macros its real includer defines) used to be diagnosed
    /// standalone regardless, reporting phantom "undefined symbol" errors
    /// for code that assembles fine for real - this is what fixes that.
    ///
    /// The second element is the real assembling error, when the `Env`
    /// returned came from a real assemble that didn't finish (the "own"
    /// standalone-assemble fallback only - the project route currently has
    /// no way to hand back *which* file among its whole include graph
    /// actually failed, so it reports `None` here rather than guess; a
    /// project-level assemble failure still surfaces some other way, this
    /// just doesn't duplicate it). This is what lets `analyze_for_activity`
    /// show a real ERROR diagnostic for a document that parses cleanly but
    /// fails to actually assemble (e.g. an unknown symbol) - previously
    /// silent, since only `env.warnings()` (never a fatal error) was ever
    /// read from the `Env` this returns.
    fn diagnostics_env(
        &self,
        document: &Document,
        listing: &LocatedListing
    ) -> (Env, Option<Arc<cpclib_asm::AssemblerError>>) {
        let own = || {
            let (env, _complete, error) =
                self.dry_run_env_cached_checked_with_error(document, listing);
            (env, error)
        };

        let Ok(document_path) = document.uri.to_file_path()
        else {
            return own();
        };
        // Recorded project byte offsets describe the file *on disk* - an
        // unsaved edit has already shifted them, so the project route can't
        // be trusted until the buffer is saved again.
        let buffer = document.text();
        let matches_disk = fs_err::read_to_string(&document_path).is_ok_and(|disk| disk == buffer);
        if !matches_disk {
            return own();
        }

        let Some(root) = entry::root_of(&document_path)
        else {
            return own();
        };
        let (fingerprint, graph) = self.project_graph_cached(&root);
        let config = self.config();
        let configured_entry = (!config.entry.is_empty()).then(|| config.entry.as_str());
        match entry::entry_in_graph(&document_path, configured_entry, &root, &graph) {
            entry::Entry::Project(entry_path) => {
                match self.project_env_cached(&entry_path, fingerprint, &config) {
                    Some(project_env) => ((*project_env).clone(), None),
                    None => own()
                }
            },
            entry::Entry::Standalone | entry::Entry::Unknown => own()
        }
    }
}

/// A label sitting where `equ $-1` was meant.
///
/// See [`super::lint_smc_label`] for what does and does not qualify. Reported
/// as a warning rather than an error because the file does assemble - the
/// damage only shows up when something patches through the label at run time.
fn collect_smc_label_warnings(
    listing: &cpclib_asm::parser::obtained::LocatedListing,
    document: &Document,
    out: &mut Vec<Diagnostic>
) {
    for found in super::lint_smc_label::find_suspicious_smc_labels(listing) {
        let line_text = document.line(found.line as usize).unwrap_or_default();
        let Some(col) = line_text.find(&found.name)
        else {
            continue;
        };
        let start = crate::common::document::byte_offset_to_utf16_col(&line_text, col) as u32;
        let end = start + found.name.chars().count() as u32;
        out.push(Diagnostic {
            range: Range {
                start: Position {
                    line: found.line,
                    character: start
                },
                end: Position {
                    line: found.line,
                    character: end
                }
            },
            severity: Some(DiagnosticSeverity::WARNING),
            source: Some("basm".to_string()),
            message: format!(
                "'{}' {}. Did you mean '{} {}'?",
                found.name,
                found.explanation(),
                found.name,
                found.suggestion()
            ),
            ..Default::default()
        });
    }
}

/// Report each statically-dead `IF`/`ELSEIF`/`ELSE` branch as one faded
/// region.
///
/// One diagnostic per *contiguous run* of lines rather than per line: a
/// twenty-line disabled block is one thing the reader is being told, and
/// twenty entries in the Problems panel for it would be noise. Severity is
/// `HINT` for the same reason - the code is not wrong, it is simply not the
/// branch being built.
fn collect_inactive_region_hints(
    listing: &cpclib_asm::preamble::LocatedListing,
    env: &mut cpclib_asm::assembler::Env,
    document: &Document,
    out: &mut Vec<Diagnostic>
) {
    let inactive = super::semantic_tokens_ast::inactive_if_branch_lines(listing, env);
    if inactive.is_empty() {
        return;
    }

    let mut lines: Vec<u32> = inactive.into_iter().collect();
    lines.sort_unstable();

    let line_end = |line: u32| -> u32 {
        document
            .line(line as usize)
            .map(|l| l.trim_end_matches(['\r', '\n']).chars().count() as u32)
            .unwrap_or(0)
    };

    let mut start = lines[0];
    let mut previous = lines[0];
    for &line in lines.iter().skip(1).chain(std::iter::once(&u32::MAX)) {
        if line == previous + 1 {
            previous = line;
            continue;
        }
        out.push(Diagnostic {
            range: Range {
                start: Position {
                    line: start,
                    character: 0
                },
                end: Position {
                    line: previous,
                    character: line_end(previous)
                }
            },
            severity: Some(DiagnosticSeverity::HINT),
            source: Some("basm".to_string()),
            message: "Inactive code: this branch is not the one that assembles".to_string(),
            tags: Some(vec![DiagnosticTag::UNNECESSARY]),
            ..Default::default()
        });
        start = line;
        previous = line;
    }
}

/// Walk `env.warnings()` (populated by a real assembling pass, e.g. via
/// `dry_run_env`) into `Diagnostic`s. Distinct from `collect_asm_diagnostics`
/// (which walks a *parse* error tree): warnings only exist after actually
/// assembling, never from parsing alone.
///
/// Forces every diagnostic produced here to `WARNING` severity, regardless
/// of which `AssemblerError` variant a given warning currently wears.
/// `collect_asm_diagnostics` has an explicit `RelocatedWarning`/
/// `AlreadyRenderedWarningWithLocation` arm that already gets this right,
/// but `Env::render_warnings()` flattens anything else (e.g. the
/// pre-existing `OverrideMemory`, or a `checked_byte`/`checked_word`
/// overflow warning once `render_warnings()` has run) into a plain
/// `AssemblingError{msg}` - a shape `collect_asm_diagnostics`'s catch-all
/// arm has no way to distinguish from a real error, so it defaults to
/// `ERROR`. Since everything walked here came from `env.warnings()`, never
/// the error tree, it's unconditionally a warning by construction -
/// overriding after the fact is more robust than trying to enumerate every
/// possible flattened shape in `collect_asm_diagnostics` itself (which is
/// also used for real parse *errors* via a different caller, where `ERROR`
/// is correct for most variants there).
pub(super) fn collect_assembler_warnings(
    env: &cpclib_asm::assembler::Env,
    document: &Document,
    out: &mut Vec<Diagnostic>
) {
    let start = out.len();
    for warning in env.warnings() {
        collect_asm_diagnostics(warning, None, document, out);
    }
    for diag in &mut out[start..] {
        diag.severity = Some(DiagnosticSeverity::WARNING);
    }
}

/// Whether this line's instruction transfers control - the only place a
/// firmware address is a *routine* rather than a number.
pub(super) fn targets_a_routine(code: &str) -> bool {
    // The mnemonic is the first word after any label, and a label is either
    // flush left or ends in `:`. Testing every word covers `.loop call 0xBB5A`
    // and `label: jp 0xBB18` without needing to know which word is the label.
    code.split(|c: char| c.is_whitespace() || c == ':' || c == ',')
        .any(|word| {
            matches!(
                word.to_ascii_uppercase().as_str(),
                "CALL" | "JP" | "JR" | "RST"
            )
        })
}

/// One warning per raw firmware address written as a number.
///
/// `call 0xBB5A` works, and says nothing about what it calls; `call TXT_OUTPUT`
/// says everything. The quickfix that swaps them - and adds the
/// `include once` the symbol needs - already exists, but a code action is only
/// found by someone who already suspects there is one. A diagnostic is how the
/// editor *offers* it: the number is underlined wherever it appears in the
/// file, and the lightbulb sits on it.
///
/// Scanned over the raw text rather than the parsed listing on purpose: the
/// value may be anywhere an expression is - an operand, a `defw`, an `equ` -
/// and the answer is the same everywhere. `lookup_by_value` is the same table
/// hover uses, so what is underlined is exactly what hovering explains.
pub(super) fn collect_firmware_literal_warnings(document: &Document, out: &mut Vec<Diagnostic>) {
    for (line_index, line) in document.text().lines().enumerate() {
        // A comment is prose about the code, not the code.
        let code = match line.find([';']) {
            Some(at) => &line[..at],
            None => line
        };

        // Only where the number is being *used as a routine*. `CALL &BB5A` is
        // a firmware call written the hard way; `defb 0xBB5A` is data that
        // happens to collide with one, and offering to rewrite it as
        // `TXT_OUTPUT` would be wrong. A jump can enter a routine too - `JP` to
        // a firmware entry is the tail-call idiom - so those count, and nothing
        // else does.
        if !targets_a_routine(code) {
            continue;
        }

        let mut at = 0usize;
        while at < code.len() {
            let Some((text, value, start)) = super::hover::extract_number_at_position(code, at)
            else {
                at += 1;
                continue;
            };
            // Past this literal whatever happens, so a literal that names
            // nothing cannot make this loop crawl through it byte by byte.
            at = start + text.len().max(1);

            let Some(firmware) = crate::common::firmware_docs::lookup_by_value(value)
            else {
                continue;
            };

            let start_col = crate::common::document::byte_offset_to_utf16_col(line, start) as u32;
            let end_col =
                crate::common::document::byte_offset_to_utf16_col(line, start + text.len()) as u32;

            out.push(Diagnostic {
                range: Range {
                    start: Position {
                        line: line_index as u32,
                        character: start_col
                    },
                    end: Position {
                        line: line_index as u32,
                        character: end_col
                    }
                },
                severity: Some(DiagnosticSeverity::WARNING),
                source: Some("cpclib".to_string()),
                message: {
                    // The doc can be a paragraph; a diagnostic wants a line.
                    let summary = firmware
                        .doc
                        .lines()
                        .map(str::trim)
                        .find(|line| !line.is_empty())
                        .unwrap_or_default();
                    let summary = if summary.is_empty() {
                        String::new()
                    }
                    else {
                        format!(" - {summary}")
                    };
                    format!(
                        "{text} is the firmware routine {}{summary}. Replace it with \
                         the symbol and `include once \"{}\"`.",
                        firmware.symbol, firmware.source_file
                    )
                },
                ..Default::default()
            });
        }
    }
}

/// Walk `cpclib_asm::unused_bindings::find_unused_bindings` into
/// `Diagnostic`s - one `WARNING` per declared-but-never-referenced FUNCTION
/// parameter. The detection itself lives in `cpclib-asm` (see that crate's
/// own module doc comment) so any other consumer can reuse it without
/// recoding it; this is purely the "turn a structured finding into an LSP
/// diagnostic" glue, matching `collect_assembler_warnings`'s own role for
/// real assembler warnings.
///
/// Only `FunctionParameter` is reported here, even though
/// `find_unused_bindings` also detects unused MACRO parameters and REPEAT/
/// ITERATE/FOR loop counters. Those other four kinds have a *real-time*
/// equivalent check wired into `cpclib-asm`'s own assembler
/// (`Env::warn_if_counter_unused`, and `visit_macro_definition`'s own
/// `unused_macro_parameter_indices` call) that fires during the real
/// `dry_run_env_cached` assemble a few lines above and already reaches this
/// same `diagnostics` vector via `collect_assembler_warnings`'s
/// `env.warnings()` walk - reporting them again here would duplicate every
/// one of those warnings. FUNCTION parameters are the one kind with no
/// real-time equivalent (`leave_function` never clears `used_symbols`, see
/// the module doc comment on `unused_bindings` for why), so the static
/// method is still the only source of truth for that kind specifically.
fn collect_unused_binding_warnings(
    listing: &cpclib_asm::parser::obtained::LocatedListing,
    document: &Document,
    out: &mut Vec<Diagnostic>
) {
    use cpclib_asm::unused_bindings::UnusedBindingKind;

    for binding in cpclib_asm::unused_bindings::find_unused_bindings(listing.iter()) {
        if binding.kind != UnusedBindingKind::FunctionParameter {
            continue;
        }
        let line = binding.line.saturating_sub(1) as u32;
        let col = binding.column.saturating_sub(1);
        let line_text = document.line(line as usize).unwrap_or_default();
        let start_char = crate::common::document::byte_offset_to_utf16_col(&line_text, col) as u32;
        let end_char =
            crate::common::document::byte_offset_to_utf16_col(&line_text, col + binding.len.max(1))
                as u32;
        let construct = match binding.kind {
            UnusedBindingKind::MacroParameter => "macro",
            UnusedBindingKind::FunctionParameter => "function",
            UnusedBindingKind::RepeatCounter => "REPEAT loop",
            UnusedBindingKind::IterateCounter => "ITERATE loop",
            UnusedBindingKind::ForCounter => "FOR loop"
        };
        out.push(Diagnostic {
            range: Range {
                start: Position {
                    line,
                    character: start_char
                },
                end: Position {
                    line,
                    character: end_char
                }
            },
            severity: Some(DiagnosticSeverity::WARNING),
            source: Some("basm".to_string()),
            message: format!(
                "'{}' is never used in this {construct}'s body",
                binding.name
            ),
            ..Default::default()
        });
    }
}

/// A "fake instruction" warning's range is exactly the offending
/// instruction's own source span (see `AlreadyRenderedWarningWithLocation`
/// in `cpclib-asm`, which captures `line`/`column`/`len` straight from the
/// token's `Z80Span`) - so re-extracting that same text from the live
/// document, re-assembling it in isolation, and disassembling the result
/// shows exactly what real opcode(s) it expands to, without hardcoding any
/// per-fake-instruction knowledge. Fake instructions are always plain
/// register-to-register forms (`ld hl, de`, `sub de, bc`, ...), so the
/// extracted text never depends on a symbol table and is always safe to
/// assemble on its own.
///
/// Deliberately kept to this one short line (unlike the numbered
/// bytes/flags breakdown `hover.rs`'s `format_fake_instruction_hover`
/// shows) - the Problems panel / warning-squiggle tooltip only ever
/// displays `Diagnostic.message` as plain text, never the rich hover
/// response, so this is the only place a VSCode user browsing warnings
/// (rather than hovering the instruction itself) ever sees which real
/// instructions a fake one stands for.
fn enrich_fake_instruction_diagnostics(document: &Document, diagnostics: &mut [Diagnostic]) {
    for diag in diagnostics.iter_mut() {
        if diag.severity != Some(DiagnosticSeverity::WARNING)
            || !diag
                .message
                .contains(cpclib_asm::parser::instructions::FAKE_INSTRUCTION_WARNING)
        {
            continue;
        }
        let Some(line) = document.line(diag.range.start.line as usize)
        else {
            continue;
        };
        // `diag.range`'s `character` fields are UTF-16 code units (LSP
        // convention - see `collect_asm_diagnostics`'s
        // `AlreadyRenderedWarningWithLocation` arm, which produces them)
        // - convert back to byte offsets to slice `line`.
        let start = document.byte_column(diag.range.start);
        let end = document.byte_column(diag.range.end);
        let Some(snippet) = line.get(start..end)
        else {
            continue;
        };
        if let Some(disassembled) = super::disassemble::disassemble_snippet(snippet) {
            diag.message = format!("{} (assembles as: {disassembled})", diag.message);
        }
    }
}

/// Sentinel range used whenever an error carries no source-location
/// information at all - see `analyze`'s recovery loop and `asm_diag`.
const NO_LOCATION_RANGE: Range = Range {
    start: Position {
        line: 0,
        character: 0
    },
    end: Position {
        line: 0,
        character: 100
    }
};

// ─── Per-error diagnostics ─────────────────────────────────────────────────────

/// Whether `filename` (`AlreadyRenderedWarningWithLocation`'s own captured
/// `Z80Span::filename()`) names `document` itself, as opposed to some other
/// file reached through it - most commonly an `INCLUDE`d file that defines
/// a MACRO/FUNCTION/REPEAT whose unused-parameter/counter warning is
/// checked once at that construct's own *definition* site, regardless of
/// which file(s) later include it. `line`/`column` are only meaningful
/// against `document`'s own text when the two paths actually name the same
/// file - without this check, an included file's own warning was shown in
/// every file that happened to include it, at whatever line/column its own
/// line number landed on in the includer's unrelated text.
///
/// Canonicalized when possible (handles a relative include path against an
/// absolute document path, symlinks, `.`/`..` components); falls back to a
/// plain path comparison when either side doesn't exist on disk (an
/// unsaved document, or a filename the parser only had a context-name
/// fallback for) since `canonicalize` needs a real file to stat.
fn warning_belongs_to_document(filename: &str, document: &Document) -> bool {
    let Ok(document_path) = document.uri.to_file_path()
    else {
        // A non-`file://` document (untitled, etc.) has nothing to compare
        // against - keep showing it there rather than silently dropping
        // every such warning, matching this diagnostic's behavior before
        // this check existed.
        return true;
    };
    let warning_path = std::path::Path::new(filename);
    match (
        std::fs::canonicalize(&document_path),
        std::fs::canonicalize(warning_path)
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => document_path == warning_path
    }
}

/// Recursively walk an `AssemblerError` tree, emitting one `Diagnostic` per leaf
/// error with the closest known source location. `document` is only needed
/// by the `AlreadyRenderedWarningWithLocation` arm (it carries a raw
/// `line`/`column`/`len`, not a `Z80Span`, so converting its byte-based
/// column to UTF-16 needs the actual line text) - threaded through every
/// recursive call the same way `parent_span` already is.
pub(super) fn collect_asm_diagnostics(
    error: &cpclib_asm::AssemblerError,
    parent_span: Option<&cpclib_asm::parser::Z80Span>,
    document: &Document,
    out: &mut Vec<Diagnostic>
) {
    use cpclib_asm::AssemblerError;
    match error {
        AssemblerError::MultipleErrors { errors } => {
            for e in errors {
                collect_asm_diagnostics(e, parent_span, document, out);
            }
        },
        AssemblerError::RelocatedError { span, error: inner } => {
            collect_asm_diagnostics(inner, Some(span), document, out);
        },
        AssemblerError::RelocatedWarning { warning, span } => {
            // Same reasoning as the `AlreadyRenderedWarningWithLocation` arm
            // below: `dry_run_env` follows real `INCLUDE`s at any depth, so
            // without this check a warning from an included file would show
            // up in every file that happens to include it.
            if !warning_belongs_to_document(span.filename(), document) {
                return;
            }
            out.push(asm_diag(
                Some(span),
                format!("{warning}"),
                DiagnosticSeverity::WARNING
            ));
        },
        AssemblerError::RelocatedInfo { info, span } => {
            out.push(asm_diag(
                Some(span),
                format!("{info}"),
                DiagnosticSeverity::INFORMATION
            ));
        },
        AssemblerError::WithChainNotes { error: inner, .. } => {
            // The trailing "how we got here" notes have no span of their
            // own (that's the whole point - see `WithChainNotes`'s doc
            // comment) and `inner` renders/positions exactly as it would
            // without this wrapping, so just recurse into it.
            collect_asm_diagnostics(inner, parent_span, document, out);
        },
        AssemblerError::IfIssue { span, error: inner } => {
            collect_asm_diagnostics(inner, Some(span), document, out);
        },
        AssemblerError::ForIssue { span, error: inner } => {
            collect_asm_diagnostics(inner, span.as_ref(), document, out);
        },
        AssemblerError::RepeatIssue {
            span, error: inner, ..
        } => {
            collect_asm_diagnostics(inner, span.as_ref(), document, out);
        },
        AssemblerError::WhileIssue { span, error: inner } => {
            collect_asm_diagnostics(inner, span.as_ref(), document, out);
        },
        AssemblerError::MacroError {
            name,
            location,
            root
        } => {
            let prefix = if let Some(loc) = location {
                format!("Macro {} (defined at {}): ", name, loc)
            }
            else {
                format!("Macro {}: ", name)
            };
            let mut sub = Vec::new();
            collect_asm_diagnostics(root, parent_span, document, &mut sub);
            for mut d in sub {
                d.message = format!("{}{}", prefix, d.message);
                out.push(d);
            }
        },
        AssemblerError::CrunchedSectionError { error: inner } => {
            collect_asm_diagnostics(inner, parent_span, document, out);
        },
        AssemblerError::FunctionError(name, inner) => {
            let msg = format!("Function {name}: {inner}");
            out.push(asm_diag(parent_span, msg, DiagnosticSeverity::ERROR));
        },
        AssemblerError::SyntaxError { error: parse_err } => {
            let message = strip_ansi(&format!("{error}"));
            // primary_span_and_end gives exact source byte offsets — no tab expansion issues.
            if let Some((span, end_off)) = parse_err.primary_span_and_end() {
                let (line_1, col_1) = span.relative_line_and_column();
                let line = line_1.saturating_sub(1) as u32;
                let col = col_1.saturating_sub(1);
                let len = end_off.saturating_sub(span.offset_from_start());
                // Byte offsets above -> UTF-16 code units, per the LSP spec
                // (same conversion as `asm_diag`, using the same
                // `complete_line()`-derived line text `col`/`len` were
                // computed against).
                let line_text = span.complete_line();
                let start_char =
                    crate::common::document::byte_offset_to_utf16_col(line_text, col) as u32;
                let end_char =
                    crate::common::document::byte_offset_to_utf16_col(line_text, col + len.max(1))
                        as u32;
                out.push(Diagnostic {
                    range: Range {
                        start: Position {
                            line,
                            character: start_char
                        },
                        end: Position {
                            line,
                            character: end_char
                        }
                    },
                    severity: Some(DiagnosticSeverity::ERROR),
                    source: Some("basm".to_string()),
                    message,
                    ..Default::default()
                });
                return;
            }
            let owned_span = parse_err.primary_z80span();
            let span_ref = owned_span.as_ref().or(parent_span);
            out.push(asm_diag(span_ref, message, DiagnosticSeverity::ERROR));
        },
        AssemblerError::AlreadyRenderedError(s) => {
            out.push(asm_diag(
                parent_span,
                strip_ansi(s),
                DiagnosticSeverity::ERROR
            ));
        },
        // Warnings collected from a real assembling pass (`env.warnings()`,
        // see `collect_assembler_warnings`) always arrive as this variant -
        // it carries its own location (captured eagerly at construction
        // time in cpclib-asm, since holding onto the originating `Z80Span`
        // itself is not always safe - see its doc comment) rather than a
        // `Z80Span`, so build the `Range` directly instead of going through
        // `asm_diag`. Always `WARNING`: nothing pushes this variant into
        // `env.warnings()` except an actual warning.
        AssemblerError::AlreadyRenderedWarningWithLocation {
            msg,
            line,
            column,
            len,
            filename
        } => {
            // This warning's `line`/`column` are only meaningful against
            // `document`'s own text when it actually names `document` -
            // most commonly an unused MACRO/FUNCTION parameter or REPEAT/
            // FOR counter, checked once at the construct's own *definition*
            // site regardless of which file(s) later `INCLUDE` it. Without
            // this check, an included file's own warning was shown in
            // every file that included it, at whatever line/column its
            // *own* line number happened to land on in the includer's
            // unrelated text - a real, reported bug, not a hypothetical.
            if !warning_belongs_to_document(filename, document) {
                return;
            }
            let line = line.saturating_sub(1);
            let col = column.saturating_sub(1);
            // `column`/`len` are byte-based (see this variant's own field
            // docs in cpclib-asm) - convert to UTF-16 code units, per the
            // LSP spec, via the document's own line text.
            // `enrich_fake_instruction_diagnostics` converts back on read.
            let line_text = document.line(line as usize).unwrap_or_default();
            let start_char =
                crate::common::document::byte_offset_to_utf16_col(&line_text, col as usize) as u32;
            let end_char = crate::common::document::byte_offset_to_utf16_col(
                &line_text,
                (col + (*len).max(1)) as usize
            ) as u32;
            out.push(Diagnostic {
                range: Range {
                    start: Position {
                        line,
                        character: start_char
                    },
                    end: Position {
                        line,
                        character: end_char
                    }
                },
                severity: Some(DiagnosticSeverity::WARNING),
                source: Some("basm".to_string()),
                message: strip_ansi(msg),
                ..Default::default()
            });
        },
        other => {
            out.push(asm_diag(
                parent_span,
                strip_ansi(&format!("{other}")),
                DiagnosticSeverity::ERROR
            ));
        }
    }
}

pub(super) fn asm_diag(
    span: Option<&cpclib_asm::parser::Z80Span>,
    message: String,
    severity: DiagnosticSeverity
) -> Diagnostic {
    // A location-less error (e.g. a top-level `FunctionError` with no
    // parent span) still has to land *somewhere* to be reported at all -
    // `NO_LOCATION_RANGE`, the very start of the file - but a squiggle there
    // reads as "the error is on line 1" when it might be anywhere in a
    // multi-thousand-line file with the real problem buried in an include.
    // Saying so in the message itself is cheap and removes the ambiguity;
    // relocating the squiggle elsewhere would only move the same confusion,
    // not remove it.
    let message = if span.is_none() {
        format!("(exact location unknown) {message}")
    }
    else {
        message
    };
    let range = if let Some(s) = span {
        let (line_1, col_1) = s.relative_line_and_column();
        let line = line_1.saturating_sub(1) as u32;
        let col = col_1.saturating_sub(1);
        let span_text: &str = s.as_ref();
        // Highlight to end of the current instruction (next `:` separator) or end of line.
        let first_line = span_text.lines().next().unwrap_or(span_text);
        let len = first_line.find(':').unwrap_or(first_line.len()).max(1);
        // `col`/`len` above are byte offsets/lengths (from `relative_line_and_column`,
        // byte-based like the rest of `line-col`) - convert to UTF-16 code
        // units, per the LSP spec, via the same line text they were computed
        // against.
        let line_text = s.complete_line();
        let start_char = crate::common::document::byte_offset_to_utf16_col(line_text, col) as u32;
        let end_char =
            crate::common::document::byte_offset_to_utf16_col(line_text, col + len) as u32;
        Range {
            start: Position {
                line,
                character: start_char
            },
            end: Position {
                line,
                character: end_char
            }
        }
    }
    else {
        NO_LOCATION_RANGE
    };
    Diagnostic {
        range,
        severity: Some(severity),
        source: Some("basm".to_string()),
        message,
        ..Default::default()
    }
}

pub(super) fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next(); // consume '['
                    // CSI: consume until final byte in 0x40..=0x7E ('@'..='~')
                    for c2 in chars.by_ref() {
                        if ('@'..='~').contains(&c2) {
                            break;
                        }
                    }
                },
                Some(c2) if ('\x40'..='\x5F').contains(&c2) => {
                    chars.next(); // 2-char Fe sequence
                },
                _ => {}
            }
        }
        else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use cpclib_tokens::ListingElement;

    use super::*;
    use crate::basm::AssemblyAnalyzer;

    fn diagnostics_for(text: &str) -> Vec<Diagnostic> {
        let uri = crate::test_support::file_uri("t.asm");
        let document = Document::new(uri, text.to_string(), 1);
        AssemblyAnalyzer::new().analyze(&document)
    }

    /// The peephole pass is off by default (a full project assemble is not a
    /// keystroke-time cost), so a test about it has to ask for it.
    fn diagnostics_with_peephole(text: &str) -> Vec<Diagnostic> {
        let mut config = crate::common::config::AsmConfig::default();
        config.warnings.peephole_optimizer = true;
        diagnostics_for_with_config(text, config)
    }

    fn diagnostics_for_with_config(
        text: &str,
        config: crate::common::config::AsmConfig
    ) -> Vec<Diagnostic> {
        let uri = crate::test_support::file_uri("t.asm");
        let document = Document::new(uri, text.to_string(), 1);
        let analyzer = AssemblyAnalyzer::new();
        analyzer.set_config(config);
        analyzer.analyze(&document)
    }

    #[test]
    fn valid_file_yields_no_diagnostics() {
        let text = "org 0x4000\n ld a, 1\n ret\n";
        assert!(diagnostics_for(text).is_empty());
    }

    /// Regression test: a clean-parsing file used to be fully parsed twice
    /// per `analyze_for_activity` call - once via a raw, uncached
    /// `parse_source` call in the recovery loop's first iteration, then
    /// again via `self.parse_document` a few lines below to build the
    /// `listing`/`env` the assembler-warnings pass needs, which missed the
    /// cache because the first call never populated it (a different
    /// underlying function). Fires on essentially every keystroke, for
    /// every open file - the hottest single finding of the whole review
    /// this test came out of. Uses a real, non-trivial file so the parse
    /// isn't trivially free either way.
    #[test]
    fn analyze_for_activity_parses_a_clean_file_exactly_once() {
        use crate::basm::parse::PARSE_SOURCE_CALLS;

        let text = "org 0x8000\n\
                     start\n\
                     \tld hl, message\n\
                     \tld b, 13\n\
                     .loop\n\
                     \tld a, (hl)\n\
                     \tinc hl\n\
                     \tdjnz .loop\n\
                     \tret\n\
                     message\n\
                     \tdefm \"Hello, world!\"\n";
        let uri = crate::test_support::file_uri("exactly_once.asm");
        let document = Document::new(uri, text.to_string(), 1);
        let analyzer = AssemblyAnalyzer::new();

        PARSE_SOURCE_CALLS.with(|c| c.set(0));
        let diags = analyzer.analyze_for_activity(&document, true);
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(
            PARSE_SOURCE_CALLS.with(|c| c.get()),
            1,
            "a clean-parsing file must only be parsed once per analyze_for_activity call"
        );
    }

    /// Regression test: a document that parses cleanly but fails a *real*
    /// assemble (as opposed to a syntax error, already caught by the
    /// recovery loop above) used to report zero diagnostics for it - the
    /// `Box<AssemblerError>` `dry_run_env` produced on failure was discarded
    /// entirely, and `collect_assembler_warnings` only ever reads
    /// `env.warnings()`, which is empty for a hard failure. Found via
    /// `cpclib-mcp`'s `assemble_check` tool reporting `ld a,zzz` as clean
    /// while the real `basm` CLI correctly rejects it with "Unknown symbol:
    /// zzz".
    #[test]
    fn a_real_assembling_failure_with_no_syntax_error_is_reported_as_an_error() {
        let text = "org 0x8000\n ld a,zzz\n";
        let diags = diagnostics_for(text);
        assert!(
            diags
                .iter()
                .any(|d| d.severity == Some(DiagnosticSeverity::ERROR)),
            "expected at least one ERROR diagnostic for an unknown symbol: {diags:?}"
        );
    }

    /// Regression test for `asm_diag` treating `relative_line_and_column`'s
    /// byte-based column as a raw UTF-16 `Position.character` (an LSP-spec
    /// violation for any line with non-ASCII content before the span). Uses
    /// a real `Z80Span` from a cleanly-parsed source rather than a synthetic
    /// one, since `Z80Span` isn't hand-constructible outside `cpclib-asm`.
    /// "xcaféxx: " (10 chars, all in the Basic Multilingual Plane) precedes
    /// `nop` - `é` is 2 UTF-8 bytes but 1 UTF-16 unit, so the byte column
    /// (11, 0-based) and the correct UTF-16 column (10) differ by exactly 1.
    #[test]
    fn asm_diag_range_is_utf16_aware_with_a_multibyte_char_before_the_span() {
        use cpclib_asm::MayHaveSpan;
        let text = "org 0x4000\n xcaf\u{e9}xx: nop\n ret\n";
        let listing = AssemblyAnalyzer::parse_source(text, None, Default::default())
            .expect("should parse cleanly");
        let tokens: Vec<_> = super::super::token::flatten_listing(listing.iter()).collect();
        let nop_span = tokens
            .iter()
            .find(|t| t.span().as_ref() as &str == "nop")
            .expect("expected a nop token")
            .span();
        let diag = asm_diag(
            Some(nop_span),
            "test".to_string(),
            DiagnosticSeverity::ERROR
        );
        assert_eq!(diag.range.start.line, 1);
        assert_eq!(diag.range.start.character, 10, "{diag:?}");
        assert_eq!(diag.range.end.character, 13, "{diag:?}");
    }

    /// Regression test for `AlreadyRenderedWarningWithLocation`'s `column`
    /// (also byte-based, per its own field docs in cpclib-asm) being used
    /// directly as `Position.character` - constructs the `AssemblerError`
    /// directly (its fields are public) rather than trying to trigger this
    /// exact variant through a real assembling pass, since it's only ever
    /// produced deep inside `cpclib-asm`'s warning-rendering pipeline. Same
    /// "xcaféxx: " prefix and byte/UTF-16 divergence as the `asm_diag` test
    /// above.
    #[test]
    fn already_rendered_warning_with_location_column_is_utf16_aware() {
        let uri = crate::test_support::file_uri("t.asm");
        let text = "org 0x4000\n xcaf\u{e9}xx: nop\n ret\n";
        let document = Document::new(uri, text.to_string(), 1);
        let error = cpclib_asm::AssemblerError::AlreadyRenderedWarningWithLocation {
            msg: "test warning".to_string(),
            line: 2,
            column: 12,
            len: 3,
            // the document's own path, as basm names it on this system
            filename: crate::test_support::abs("t.asm").display().to_string()
        };
        let mut out = Vec::new();
        collect_asm_diagnostics(&error, None, &document, &mut out);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].severity, Some(DiagnosticSeverity::WARNING));
        assert_eq!(out[0].range.start.line, 1);
        assert_eq!(out[0].range.start.character, 10, "{out:?}");
        assert_eq!(out[0].range.end.character, 13, "{out:?}");
    }

    /// Regression test for the `RelocatedWarning` arm of `collect_asm_diagnostics`
    /// missing the same `warning_belongs_to_document` guard
    /// `AlreadyRenderedWarningWithLocation` already has - a real, currently-
    /// live bug: `dry_run_env` follows real `INCLUDE`s, and an *incomplete*
    /// assemble (a real error partway through the file) can hand back a
    /// partial `Env` whose warnings from *before* the failure point were
    /// never run through `render_warnings()` (which is what normally
    /// converts `RelocatedWarning` into the already-filtered
    /// `AlreadyRenderedWarningWithLocation` shape) - so a still-raw
    /// `RelocatedWarning` pointing into a different file could leak through
    /// unfiltered. `Z80Span` isn't hand-constructible outside `cpclib-asm`
    /// (see `asm_diag_range_is_utf16_aware_with_a_multibyte_char_before_the_span`
    /// above), so this gets a real one from parsing unrelated text under a
    /// different filename, the same approach that test uses.
    #[test]
    fn relocated_warning_from_a_different_file_is_not_shown_in_this_documents_diagnostics() {
        use cpclib_asm::MayHaveSpan;
        let other_uri = crate::test_support::file_uri("other.asm");
        let other_listing =
            AssemblyAnalyzer::parse_source("nop\n", Some(&other_uri), Default::default())
                .expect("should parse cleanly");
        let other_tokens: Vec<_> =
            super::super::token::flatten_listing(other_listing.iter()).collect();
        let foreign_span = other_tokens
            .iter()
            .find(|t| t.span().as_ref() as &str == "nop")
            .expect("expected a nop token")
            .span()
            .clone();

        let document = Document::new(
            crate::test_support::file_uri("t.asm"),
            "org 0x4000\n ret\n".to_string(),
            1
        );
        let warning = cpclib_asm::AssemblerError::RelocatedWarning {
            warning: Box::new(cpclib_asm::AssemblerError::AssemblingError {
                msg: "test warning".to_string()
            }),
            span: foreign_span
        };
        let mut out = Vec::new();
        collect_asm_diagnostics(&warning, None, &document, &mut out);
        assert!(
            out.is_empty(),
            "a RelocatedWarning from a different file must not be shown: {out:?}"
        );
    }

    /// Sibling of the test above: the same warning shape, but with a span
    /// that genuinely belongs to the document - must still be shown, proving
    /// the new guard filters by file identity, not by variant.
    #[test]
    fn relocated_warning_from_this_file_is_still_shown() {
        use cpclib_asm::MayHaveSpan;
        let uri = crate::test_support::file_uri("t.asm");
        let text = "org 0x4000\n nop\n ret\n";
        let listing = AssemblyAnalyzer::parse_source(text, Some(&uri), Default::default())
            .expect("should parse cleanly");
        let tokens: Vec<_> = super::super::token::flatten_listing(listing.iter()).collect();
        let own_span = tokens
            .iter()
            .find(|t| t.span().as_ref() as &str == "nop")
            .expect("expected a nop token")
            .span()
            .clone();

        let document = Document::new(uri, text.to_string(), 1);
        let warning = cpclib_asm::AssemblerError::RelocatedWarning {
            warning: Box::new(cpclib_asm::AssemblerError::AssemblingError {
                msg: "test warning".to_string()
            }),
            span: own_span
        };
        let mut out = Vec::new();
        collect_asm_diagnostics(&warning, None, &document, &mut out);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].severity, Some(DiagnosticSeverity::WARNING));
    }

    /// Regression test for `enrich_fake_instruction_diagnostics`'s read-back:
    /// once its input `Diagnostic.range` is UTF-16 (as produced by
    /// `AlreadyRenderedWarningWithLocation` above), slicing the source line
    /// with the raw `character` values as byte offsets would grab the wrong
    /// (or a panicking, non-char-boundary) substring on a line with
    /// multi-byte content before the warning - must convert back to bytes
    /// via `Document::byte_column` first.
    #[test]
    fn enrich_fake_instruction_diagnostics_reads_the_correct_byte_slice_via_utf16_range() {
        let uri = crate::test_support::file_uri("t.asm");
        let text = "org 0x4000\n xcaf\u{e9}xx: ld hl, de\n ret\n";
        let document = Document::new(uri, text.to_string(), 1);
        // UTF-16 range of "ld hl, de" on line 1: "xcaféxx: " is 10 chars
        // (all BMP), so it spans UTF-16 columns 10..19.
        let mut diags = vec![Diagnostic {
            range: Range {
                start: Position {
                    line: 1,
                    character: 10
                },
                end: Position {
                    line: 1,
                    character: 19
                }
            },
            severity: Some(DiagnosticSeverity::WARNING),
            message: format!(
                "{} something",
                cpclib_asm::parser::instructions::FAKE_INSTRUCTION_WARNING
            ),
            ..Default::default()
        }];
        enrich_fake_instruction_diagnostics(&document, &mut diags);
        assert!(
            diags[0].message.contains("assembles as"),
            "{:?}",
            diags[0].message
        );
        assert!(
            diags[0].message.contains("LD L, E") && diags[0].message.contains("LD H, D"),
            "{:?}",
            diags[0].message
        );
    }

    #[test]
    fn override_memory_warning_is_reported_as_a_warning_not_an_error() {
        // Regression test: `Env::render_warnings()` flattens anything that
        // isn't already `AssemblingError`/`AlreadyRenderedWarningWithLocation`
        // into a plain `AssemblingError{msg}` - a shape
        // `collect_asm_diagnostics`'s catch-all arm can't distinguish from a
        // real error, so before this fix `OverrideMemory` (a real,
        // pre-existing warning kind, never previously exercised through
        // this path since the LSP didn't call `env.warnings()` at all until
        // recently) rendered as `ERROR`.
        let text = "org 0x4000\n db 1,2,3,4,5\n org 0x4002\n db 9,9\n";
        let diags = diagnostics_for(text);
        let override_diag = diags
            .iter()
            .find(|d| d.message.to_lowercase().contains("override"))
            .unwrap_or_else(|| panic!("expected an override-memory diagnostic: {diags:?}"));
        assert_eq!(override_diag.severity, Some(DiagnosticSeverity::WARNING));
    }

    #[test]
    fn single_syntax_error_is_reported_on_its_own_line() {
        let text = "org 0x4000\n@#$ garbage @#$\n ld a, 1\n ret\n";
        let diags = diagnostics_for(text);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].range.start.line, 1);
        assert_eq!(diags[0].severity, Some(DiagnosticSeverity::ERROR));
    }

    #[test]
    fn several_syntax_errors_across_the_file_are_all_reported() {
        // Regression test for the "only the first error is ever shown"
        // report: basm's parser stops at the first syntax error like most
        // recursive-descent parsers, so this exercises `analyze`'s recovery
        // loop, which re-parses the remainder of the file after each error.
        let text = "org 0x4000\n@#$ garbage1 @#$\n ld a, 1\n@#$ garbage2 @#$\n ld b, 2\n ret\n";
        let diags = diagnostics_for(text);
        assert_eq!(diags.len(), 2, "{diags:?}");

        let lines: Vec<u32> = diags.iter().map(|d| d.range.start.line).collect();
        assert_eq!(lines, vec![1, 3], "{diags:?}");
        for d in &diags {
            assert_eq!(d.severity, Some(DiagnosticSeverity::ERROR));
        }
    }

    /// Regression test for the `analyze` recovery loop's byte-offset
    /// rewrite (`line_starts`, replacing a `lines().skip().collect().join()`
    /// rebuild every retry): three scattered errors, several lines apart,
    /// with a multi-byte comment on an intervening line - the byte slice
    /// must still land exactly on each `start_line`'s own text, and never
    /// panic on a non-UTF-8 boundary (line starts are always right after a
    /// single-byte `\n`, so this is safe regardless of what's on the line).
    #[test]
    fn three_scattered_errors_with_multibyte_content_are_all_reported_correctly() {
        let text = "org 0x4000\n\
                     @#$ garbage1 @#$\n\
                     ld a, 1\n\
                     ; caf\u{e9} commentaire\n\
                     @#$ garbage2 @#$\n\
                     ld b, 2\n\
                     @#$ garbage3 @#$\n\
                     ret\n";
        let diags = diagnostics_for(text);
        assert_eq!(diags.len(), 3, "{diags:?}");
        let lines: Vec<u32> = diags.iter().map(|d| d.range.start.line).collect();
        assert_eq!(lines, vec![1, 4, 6], "{diags:?}");
    }

    #[test]
    fn diagnostic_message_shows_the_real_document_path_not_no_file() {
        // Regression test: the LSP never threaded the document's own URI
        // into the parser's `current_filename`, so every basm error message
        // showed the placeholder "no file"/"no file specified" instead of
        // the real path.
        let text = "org 0x4000\n@#$ garbage @#$\n ld a, 1\n ret\n";
        let diags = diagnostics_for(text);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert!(diags[0].message.contains("t.asm"), "{:?}", diags[0].message);
        assert!(
            !diags[0].message.to_lowercase().contains("no file"),
            "{:?}",
            diags[0].message
        );
    }

    #[test]
    fn recovery_gives_up_gracefully_when_the_last_error_has_no_usable_location() {
        // Not a behavioral requirement so much as a safety guard: a
        // location-less trailing error must not spin the recovery loop or
        // panic - it should just be recorded once and stop.
        let text = "org 0x4000\n@#$ garbage @#$\n ret\n";
        let diags = diagnostics_for(text);
        assert!(!diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn fake_ld_instruction_is_reported_as_a_warning() {
        // `ld hl, de` is accepted by basm (assembled using several real
        // opcodes) but isn't a genuine Z80 instruction - the assembler
        // already flags it as a warning; this exercises the LSP actually
        // surfacing it, which required a real assembling pass (`analyze`
        // used to only ever parse, never assemble).
        let text = "org 0x4000\n ld hl, de\n ret\n";
        let diags = diagnostics_for(text);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].severity, Some(DiagnosticSeverity::WARNING));
        assert!(
            diags[0].message.contains("fake instruction"),
            "{:?}",
            diags[0].message
        );
        assert_eq!(diags[0].range.start.line, 1);
        // The Problems panel / warning-squiggle tooltip only ever shows
        // this plain message text, never the rich hover response - so the
        // replacement instructions must still be visible here too, even
        // though `hover.rs` shows a much richer numbered breakdown for the
        // same fake instruction when hovering it directly.
        assert!(
            diags[0].message.contains("LD L, E") && diags[0].message.contains("LD H, D"),
            "{:?}",
            diags[0].message
        );
    }

    #[test]
    fn a_valid_instruction_is_not_reported_as_a_fake_one() {
        let text = "org 0x4000\n ld a, e\n ret\n";
        assert!(diagnostics_for(text).is_empty());
    }

    /// The redundant explicit `A,` accumulator prefix (`CP A,r`, and
    /// likewise for `ADD`/`ADC`/`SBC`/`SUB`/`AND`/`OR`/`XOR`) is real, valid
    /// Z80 syntax - unlike a fake instruction, it needs no special
    /// `enrich_*_diagnostics` pass at all: it already surfaces automatically
    /// through `collect_assembler_warnings`'s generic walk over
    /// `env.warnings()`, exactly like any other real assembler warning.
    #[test]
    fn redundant_accumulator_prefix_is_reported_as_a_warning_not_an_error() {
        let text = "org 0x4000\n cp a, c\n ret\n";
        let diags = diagnostics_for(text);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].severity, Some(DiagnosticSeverity::WARNING));
        assert!(
            diags[0].message.contains("not mandatory"),
            "{:?}",
            diags[0].message
        );
        assert_eq!(diags[0].range.start.line, 1);
    }

    #[test]
    fn the_bare_implicit_accumulator_form_is_not_reported() {
        let text = "org 0x4000\n cp c\n ret\n";
        assert!(diagnostics_for(text).is_empty());
    }

    /// Regression test for the parser-level fix (see
    /// `cpclib_asm::parser::instructions::wrap_optional_accumulator_warning`):
    /// disabling `redundant_accumulator_prefix` must suppress *only* that
    /// diagnostic, while a `fake_instructions` warning elsewhere in the same
    /// file still fires normally.
    #[test]
    fn disabling_redundant_accumulator_prefix_suppresses_only_that_diagnostic() {
        let text = "org 0x4000\n add de, bc\n cp a, c\n ret\n";
        let mut config = crate::common::config::AsmConfig::default();
        config.warnings.redundant_accumulator_prefix = false;
        let diags = diagnostics_for_with_config(text, config);
        assert!(
            diags.iter().any(|d| d.message.contains("fake instruction")),
            "{diags:?}"
        );
        assert!(
            !diags.iter().any(|d| d.message.contains("not mandatory")),
            "{diags:?}"
        );
    }

    /// Same fix, `fake_instructions` disabled instead - and the underlying
    /// token itself must no longer be `is_warning()` (proves the fix landed
    /// in the parser, not just a post-hoc diagnostic filter).
    #[test]
    fn disabling_fake_instructions_suppresses_only_that_diagnostic_and_unwraps_the_token() {
        let text = "org 0x4000\n add de, bc\n cp a, c\n ret\n";
        let mut config = crate::common::config::AsmConfig::default();
        config.warnings.fake_instructions = false;
        let diags = diagnostics_for_with_config(text, config.clone());
        assert!(
            !diags.iter().any(|d| d.message.contains("fake instruction")),
            "{diags:?}"
        );
        assert!(
            diags.iter().any(|d| d.message.contains("not mandatory")),
            "{diags:?}"
        );

        let uri = crate::test_support::file_uri("t.asm");
        let document = Document::new(uri, text.to_string(), 1);
        let analyzer = AssemblyAnalyzer::new();
        analyzer.set_config(config);
        let listing = analyzer.parse_document(&document).ok().unwrap();
        let fake_token = super::super::token::flatten_listing(listing.iter())
            .find(|t| t.mnemonic() == Some(&cpclib_tokens::Mnemonic::Add))
            .expect("expected the add de,bc token");
        assert!(!fake_token.is_warning(), "{fake_token:?}");
    }

    /// Reproduces a real bug a user hit: `peephole_quickfix_action` (and any
    /// other `self.parse_document`-based feature - hover, definitions, ...)
    /// always populates the `dry_run_env_cached` cache using the *cached*
    /// listing. If `analyze()` computed its diagnostics against a
    /// *different* parse of the same text (as it used to, via a fresh
    /// `Self::parse_source` call), `Env::address_trace`'s span-identity
    /// keying (`cpclib-asm`) would silently miss every lookup for that
    /// mismatched parse, and `jp2jr` would vanish from the diagnostics list
    /// even though it's genuinely reachable - while the quickfix, always
    /// self-consistent with its own cached listing, kept working. Exactly
    /// the asymmetry (bulb but no squiggly) the user actually observed.
    #[test]
    fn analyze_finds_an_address_aware_match_even_when_something_else_primed_the_env_cache_first() {
        let text = "start:\n    jp target\ntarget:\n    ret\n";
        let uri = crate::test_support::file_uri("t.asm");
        let document = Document::new(uri, text.to_string(), 1);
        let analyzer = AssemblyAnalyzer::new();
        // This test is about the diagnostic, so the pass has to be on.
        let mut config = crate::common::config::AsmConfig::default();
        config.warnings.peephole_optimizer = true;
        analyzer.set_config(config);

        // Simulate a quickfix request (or hover, or anything else built on
        // `self.parse_document`) running before diagnostics ever do.
        let cursor = Range {
            start: Position {
                line: 0,
                character: 0
            },
            end: Position {
                line: 0,
                character: 0
            }
        };
        let _ = analyzer.peephole_quickfix_action(&document, cursor);

        let diags = analyzer.analyze(&document);
        assert!(
            diags.iter().any(|d| d.message.contains("jr target")),
            "{diags:?}"
        );
    }

    #[test]
    fn disabling_unused_bindings_suppresses_that_diagnostic() {
        let text = "FUNCTION f, a, b\n    IF {a} > 0\n        RETURN 1\n    ENDIF\n    RETURN 0\nENDFUNCTION\nval equ f(1, 2)\n";
        let enabled = diagnostics_for(text);
        assert!(
            enabled.iter().any(|d| d.message.contains("is never used")),
            "{enabled:?}"
        );

        let mut config = crate::common::config::AsmConfig::default();
        config.warnings.unused_bindings = false;
        let disabled = diagnostics_for_with_config(text, config);
        assert!(
            !disabled.iter().any(|d| d.message.contains("is never used")),
            "{disabled:?}"
        );
    }

    /// `unnecessary-ld-to-itself` (a real, built-in `cpclib-asmoptim` rule)
    /// firing through the real `analyze()` pipeline - proves the whole
    /// chain (dry-run assemble, address recording, `flatten_listing`,
    /// `find_matches_with_resolver`) is wired correctly, not just that the
    /// engine works in isolation (already covered by `cpclib-asmoptim`'s own
    /// tests).
    #[test]
    fn a_peephole_optimisation_is_reported_as_a_warning() {
        let text = "org 0x4000\n ld b, b\n ret\n";
        let diags = diagnostics_with_peephole(text);
        let peephole: Vec<_> = diags
            .iter()
            .filter(|d| d.source.as_deref() == Some("basm-peephole"))
            .collect();
        assert_eq!(peephole.len(), 1, "{diags:?}");
        assert!(peephole[0].message.contains("ld b,b"), "{peephole:?}");
        assert_eq!(peephole[0].severity, Some(DiagnosticSeverity::WARNING));
        // "ld b, b" is on line 1 (0-based), starting right after the leading
        // space.
        assert_eq!(peephole[0].range.start.line, 1);
    }

    #[test]
    fn already_optimal_source_reports_no_peephole_warning() {
        let text = "org 0x4000\n xor a\n ld (hl), a\n ret\n";
        let diags = diagnostics_for(text);
        assert!(
            !diags
                .iter()
                .any(|d| d.source.as_deref() == Some("basm-peephole")),
            "{diags:?}"
        );
    }

    #[test]
    fn peephole_optimizer_is_off_unless_asked_for() {
        let text = "org 0x4000\n ld b, b\n ret\n";
        // The default: nothing, because deciding this needs a whole-project
        // assemble and the user did not ask for one.
        let by_default = diagnostics_for(text);
        assert!(
            !by_default
                .iter()
                .any(|d| d.source.as_deref() == Some("basm-peephole")),
            "the peephole pass must not run unasked: {by_default:?}"
        );

        let enabled = diagnostics_with_peephole(text);
        assert!(
            enabled
                .iter()
                .any(|d| d.source.as_deref() == Some("basm-peephole")),
            "{enabled:?}"
        );
    }

    /// The other way in: leave the warning class off, and ask for this one
    /// document by hand the way `cpclib.analyzePeephole` does.
    #[test]
    fn an_explicit_request_reports_peephole_matches_with_the_class_still_off() {
        let uri = crate::test_support::file_uri("t.asm");
        let document = Document::new(uri.clone(), "org 0x4000\n ld b, b\n ret\n".into(), 1);
        let analyzer = AssemblyAnalyzer::new();

        let peephole = |diags: Vec<Diagnostic>| {
            diags
                .into_iter()
                .filter(|d| d.source.as_deref() == Some("basm-peephole"))
                .count()
        };

        assert_eq!(peephole(analyzer.analyze(&document)), 0);

        analyzer.request_peephole(&uri, None);
        assert_eq!(
            peephole(analyzer.analyze(&document)),
            1,
            "asking for this document must be enough, with the class off"
        );

        // Only this document: the request is per-URI, not global.
        let other_uri = crate::test_support::file_uri("other.asm");
        let other = Document::new(other_uri, "org 0x4000\n ld b, b\n ret\n".into(), 1);
        assert_eq!(peephole(analyzer.analyze(&other)), 0);

        analyzer.clear_peephole_request(Some(&uri));
        assert_eq!(peephole(analyzer.analyze(&document)), 0);
    }

    /// A request narrowed to a selection reports only what falls inside it.
    /// The analysis itself still covers the whole document - a match is only
    /// safe because of the code around it - so this is a filter on the
    /// output, which is what the test checks: the same document reports more
    /// when the scope is widened, not something different.
    #[test]
    fn a_scoped_request_reports_only_matches_inside_the_selection() {
        let uri = crate::test_support::file_uri("t.asm");
        let text = "org 0x4000\n ld b, b\n nop\n ld c, c\n ret\n";
        let document = Document::new(uri.clone(), text.into(), 1);
        let analyzer = AssemblyAnalyzer::new();

        let peephole_lines = |diags: Vec<Diagnostic>| {
            let mut lines: Vec<u32> = diags
                .into_iter()
                .filter(|d| d.source.as_deref() == Some("basm-peephole"))
                .map(|d| d.range.start.line)
                .collect();
            lines.sort();
            lines
        };

        analyzer.request_peephole(&uri, None);
        assert_eq!(peephole_lines(analyzer.analyze(&document)), vec![1, 3]);

        // Just the `ld b, b` line.
        analyzer.request_peephole(
            &uri,
            Some(Range {
                start: Position {
                    line: 1,
                    character: 0
                },
                end: Position {
                    line: 1,
                    character: 8
                }
            })
        );
        assert_eq!(peephole_lines(analyzer.analyze(&document)), vec![1]);
    }

    #[test]
    fn immediate_overflow_into_an_8bit_register_is_a_warning() {
        let text = "org 0x4000\n ld b, 300\n ret\n";
        let diags = diagnostics_for(text);
        let overflow: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == Some(DiagnosticSeverity::WARNING))
            .collect();
        assert_eq!(overflow.len(), 1, "{diags:?}");
        assert!(
            overflow[0].message.contains("does not fit"),
            "{:?}",
            overflow[0].message
        );
        assert_eq!(overflow[0].range.start.line, 1);
        // Enriched with the real, truncated value it actually assembles to
        // (300 & 0xFF == 44 == 0x2c) - derived by re-assembling `ld b, 300`
        // with 300 substituted by its resolved value and disassembling the
        // result, not by hardcoding the truncation arithmetic here.
        assert!(
            overflow[0].message.contains("assembles as")
                && overflow[0].message.contains("LD B")
                && overflow[0].message.contains("0x2c"),
            "{:?}",
            overflow[0].message
        );
        // The offending value itself is shown in decimal, matching how the
        // source actually wrote it ("300", not "0x12c").
        assert!(
            overflow[0].message.contains("value 300"),
            "{:?}",
            overflow[0].message
        );
    }

    #[test]
    fn overflow_value_is_shown_in_the_same_base_the_source_used() {
        let text = "org 0x4000\n ld b, 0x12C\n ret\n";
        let diags = diagnostics_for(text);
        let overflow: Vec<_> = diags
            .iter()
            .filter(|d| d.message.contains("does not fit"))
            .collect();
        assert_eq!(overflow.len(), 1, "{diags:?}");
        assert!(
            overflow[0].message.contains("value 0x12c"),
            "{:?}",
            overflow[0].message
        );
    }

    #[test]
    fn overflow_value_defaults_to_hex_when_the_source_is_a_symbol() {
        // Per the original request: a bare literal keeps the source's own
        // base, but a symbol/expression has no single "original base" of
        // its own to preserve - default to hex.
        let text = "org 0x4000\nval equ 300\n ld b, val\n ret\n";
        let diags = diagnostics_for(text);
        let overflow: Vec<_> = diags
            .iter()
            .filter(|d| d.message.contains("does not fit"))
            .collect();
        assert_eq!(overflow.len(), 1, "{diags:?}");
        assert!(
            overflow[0].message.contains("value 0x12c"),
            "{:?}",
            overflow[0].message
        );
    }

    #[test]
    fn a_value_that_fits_an_8bit_register_is_not_reported() {
        let text = "org 0x4000\n ld b, 200\n ret\n";
        assert!(diagnostics_for(text).is_empty());
    }

    #[test]
    fn overflow_through_a_variable_is_also_reported() {
        // Per the original request: overflow detection must work "for
        // indirection with variables", not just literal immediates -
        // resolving `val` against the fully-assembled `Env`'s symbol table
        // covers this the same way it covers a literal.
        let text = "org 0x4000\nval equ 300\n ld b, val\n ret\n";
        let diags = diagnostics_for(text);
        let overflow: Vec<_> = diags
            .iter()
            .filter(|d| d.message.contains("does not fit"))
            .collect();
        assert_eq!(overflow.len(), 1, "{diags:?}");
    }

    #[test]
    fn a_16bit_immediate_load_is_not_flagged_as_an_8bit_overflow() {
        let text = "org 0x4000\n ld bc, 40000\n ret\n";
        assert!(diagnostics_for(text).is_empty());
    }

    #[test]
    fn defb_item_overflow_is_reported() {
        let text = "org 0x4000\n db 1, 2, 300\n ret\n";
        let diags = diagnostics_for(text);
        assert_eq!(
            diags
                .iter()
                .filter(|d| d.message.contains("does not fit"))
                .count(),
            1,
            "{diags:?}"
        );
    }

    #[test]
    fn unused_macro_parameter_is_a_warning() {
        let text = "MACRO foo, a, b, c\n    ld a, {a}\n    ld b, {b}\nENDM\nfoo(1, 2, 3)\n";
        let diags = diagnostics_for(text);
        let found: Vec<_> = diags
            .iter()
            .filter(|d| d.message.contains("is never used"))
            .collect();
        assert_eq!(found.len(), 1, "{diags:?}");
        assert_eq!(found[0].severity, Some(DiagnosticSeverity::WARNING));
        assert!(found[0].message.contains('c'), "{}", found[0].message);
    }

    /// The bug report this whole `filename` field/check exists to fix: a
    /// MACRO's unused-parameter warning is checked once, at the macro's own
    /// *definition* site - here, in a separate, `include`d file - not at
    /// wherever it happens to be called from. Before `warning_belongs_to_
    /// document`, this warning showed up in *every* file that included
    /// `macros.asm`, at whatever line/column `macros.asm`'s own MACRO
    /// happened to sit on, misapplied to the includer's unrelated text.
    #[test]
    fn an_included_macros_own_warning_does_not_leak_into_the_file_that_includes_it() {
        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("macros.asm"),
            "MACRO foo, a, b, c\n    ld a, {a}\n    ld b, {b}\nENDM\n"
        )
        .unwrap();

        let main_uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
        let main_text = "    include \"macros.asm\"\n    foo(1, 2, 3)\n    ret\n";
        let main_document = Document::new(main_uri, main_text.to_string(), 1);
        let main_diags = AssemblyAnalyzer::new().analyze(&main_document);
        assert!(
            main_diags
                .iter()
                .all(|d| !d.message.contains("is never used")),
            "the includer must not show the included macro's own warning: {main_diags:?}"
        );

        let macros_uri = Url::from_file_path(tmp.path().join("macros.asm")).unwrap();
        let macros_text = std::fs::read_to_string(tmp.path().join("macros.asm")).unwrap();
        let macros_document = Document::new(macros_uri, macros_text, 1);
        let macros_diags = AssemblyAnalyzer::new().analyze(&macros_document);
        let found: Vec<_> = macros_diags
            .iter()
            .filter(|d| d.message.contains("is never used"))
            .collect();
        assert_eq!(
            found.len(),
            1,
            "the included file must show its own warning when analyzed directly: {macros_diags:?}"
        );
        assert!(found[0].message.contains('c'), "{}", found[0].message);
        // The macro definition is on line 0 (0-indexed) of macros.asm - not
        // wherever line 0 happens to land in main.asm.
        assert_eq!(found[0].range.start.line, 0, "{found:?}");
    }

    /// The scenario `diagnostics_env` exists to fix, made observable via an
    /// overflow diagnostic rather than an undefined-symbol one: this basm's
    /// dry-run assemble resolves a genuinely undefined symbol permissively
    /// (no diagnostic at all - confirmed directly while writing this test),
    /// so "no error" can't discriminate "resolved via the real project" from
    /// "silently defaulted". A value only large enough to overflow when
    /// resolved to its *real* number can: `MUSIC_CFG` is 300 in the real
    /// project (via `sna.asm`) but undefined (so treated as 0, no overflow)
    /// in any standalone fallback - so an overflow diagnostic on
    /// `demo_code.asm` alone is only possible when the project route was
    /// actually used. After-only assertion (confirmed acceptable with the
    /// user): the bug this replaces can't be reproduced without
    /// `diagnostics_env`'s own plumbing already in place to resolve the
    /// project in the first place.
    #[test]
    fn a_fragment_only_ever_included_by_a_real_program_is_diagnosed_against_the_real_build() {
        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("sna.asm"),
            "MUSIC_CFG equ 300\n run demo_start\n include \"demo_code.asm\"\n"
        )
        .unwrap();
        let code_text = "demo_start\n org 0x4000\n ld b, MUSIC_CFG\n ret\n";
        std::fs::write(tmp.path().join("demo_code.asm"), code_text).unwrap();

        let uri = Url::from_file_path(tmp.path().join("demo_code.asm")).unwrap();
        let document = Document::new(uri, code_text.to_string(), 1);
        let diags = AssemblyAnalyzer::new().analyze(&document);
        assert!(
            diags.iter().any(|d| d.message.contains("does not fit")),
            "demo_code.asm must be diagnosed with MUSIC_CFG resolved to its \
             real value (300) from the project it belongs to, not undefined: {diags:?}"
        );
    }

    /// A file reachable from two sibling programs has no single entry
    /// (`Entry::Unknown`) - diagnostics must fall back to a standalone
    /// assemble, exactly as before this item, rather than guessing either
    /// program's `Env`. Same overflow-based discriminator as the test above:
    /// only `one.asm` defines `MUSIC_CFG` (as an overflow-triggering 300) -
    /// if diagnostics wrongly used `one.asm`'s project `Env`, the overflow
    /// would show; falling back to a standalone assemble of `shared.asm`
    /// alone (where `MUSIC_CFG` is undefined, so treated as 0) must not.
    #[test]
    fn entry_unknown_falls_back_to_standalone_diagnostics_unchanged() {
        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("one.asm"),
            "MUSIC_CFG equ 300\n run start\n include \"shared.asm\"\n"
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("two.asm"),
            "run start\n include \"shared.asm\"\n"
        )
        .unwrap();
        let shared_text = "start\n org 0x4000\n ld b, MUSIC_CFG\n ret\n";
        std::fs::write(tmp.path().join("shared.asm"), shared_text).unwrap();

        let uri = Url::from_file_path(tmp.path().join("shared.asm")).unwrap();
        let document = Document::new(uri, shared_text.to_string(), 1);
        let diags = AssemblyAnalyzer::new().analyze(&document);
        assert!(
            !diags.iter().any(|d| d.message.contains("does not fit")),
            "an ambiguous entry must fall back to shared.asm's own standalone \
             assemble, where MUSIC_CFG is undefined rather than one.asm's 300: {diags:?}"
        );
    }

    /// `Entry::Project` resolves, but the entry file itself fails to
    /// assemble (an unresolvable `INCLUDE`) - diagnostics for the otherwise-
    /// clean fragment must still fall back to its own standalone assemble
    /// rather than silently reporting nothing (or, worse, using a partial/
    /// stale project `Env`). Same overflow-based discriminator.
    #[test]
    fn project_assemble_failure_falls_back_to_standalone_diagnostics() {
        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("sna.asm"),
            "MUSIC_CFG equ 300\n run demo_start\n include \"demo_code.asm\"\n \
             include \"does_not_exist.asm\"\n"
        )
        .unwrap();
        let code_text = "demo_start\n org 0x4000\n ld b, MUSIC_CFG\n ret\n";
        std::fs::write(tmp.path().join("demo_code.asm"), code_text).unwrap();

        let uri = Url::from_file_path(tmp.path().join("demo_code.asm")).unwrap();
        let document = Document::new(uri, code_text.to_string(), 1);
        let diags = AssemblyAnalyzer::new().analyze(&document);
        assert!(
            !diags.iter().any(|d| d.message.contains("does not fit")),
            "a project whose entry fails to assemble must fall back to the \
             fragment's own standalone assemble, where MUSIC_CFG is undefined \
             rather than the real project's 300: {diags:?}"
        );
    }

    /// An unsaved edit means the project's recorded byte offsets no longer
    /// describe this buffer - must fall back to standalone rather than
    /// trusting stale project data. Same overflow-based discriminator.
    #[test]
    fn unsaved_buffer_edit_falls_back_to_standalone_diagnostics() {
        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("sna.asm"),
            "MUSIC_CFG equ 300\n run demo_start\n include \"demo_code.asm\"\n"
        )
        .unwrap();
        let code_text = "demo_start\n org 0x4000\n ld b, MUSIC_CFG\n ret\n";
        std::fs::write(tmp.path().join("demo_code.asm"), code_text).unwrap();

        let uri = Url::from_file_path(tmp.path().join("demo_code.asm")).unwrap();
        // The buffer carries an unsaved edit (an extra blank line) that
        // never made it to disk.
        let unsaved_text = format!("{code_text}\n");
        let document = Document::new(uri, unsaved_text, 1);
        let diags = AssemblyAnalyzer::new().analyze(&document);
        assert!(
            !diags.iter().any(|d| d.message.contains("does not fit")),
            "an unsaved buffer must fall back to standalone diagnostics, where \
             MUSIC_CFG is undefined rather than the real project's 300: {diags:?}"
        );
    }

    /// Confirms `enrich_overflow_diagnostics`/`collect_inactive_region_hints`
    /// stay correctly positioned when `env` comes from the project route,
    /// not just from a standalone assemble - both walk `listing` (this
    /// document's own parsed tree) rather than `env`'s contents, so nothing
    /// about where `env` came from should change their output.
    #[test]
    fn overflow_and_inactive_region_diagnostics_still_work_via_the_project_env() {
        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("sna.asm"),
            "run demo_start\n include \"demo_code.asm\"\n"
        )
        .unwrap();
        let code_text = "demo_start\n org 0x4000\n val equ 300\n ld b, val\n if false\n \
                          print \"dead\"\n endif\n ret\n";
        std::fs::write(tmp.path().join("demo_code.asm"), code_text).unwrap();

        let uri = Url::from_file_path(tmp.path().join("demo_code.asm")).unwrap();
        let document = Document::new(uri, code_text.to_string(), 1);
        let diags = AssemblyAnalyzer::new().analyze(&document);
        assert!(
            diags.iter().any(|d| d.message.contains("does not fit")),
            "expected an overflow diagnostic: {diags:?}"
        );
        assert!(
            diags.iter().any(|d| {
                d.tags
                    .as_ref()
                    .is_some_and(|t| t.contains(&DiagnosticTag::UNNECESSARY))
            }),
            "expected the dead `if false` branch to be faded: {diags:?}"
        );
    }

    #[test]
    fn unused_function_parameter_is_a_warning() {
        let text = "FUNCTION f, a, b\n    IF {a} > 0\n        RETURN 1\n    ENDIF\n    RETURN 0\nENDFUNCTION\nval equ f(1, 2)\n";
        let diags = diagnostics_for(text);
        let found: Vec<_> = diags
            .iter()
            .filter(|d| d.message.contains("is never used"))
            .collect();
        assert_eq!(found.len(), 1, "{diags:?}");
        assert!(found[0].message.contains('b'), "{}", found[0].message);
    }

    #[test]
    fn unused_repeat_counter_is_a_warning() {
        let text = "org 0x4000\nREPEAT 3, i\n    nop\nENDR\n";
        let diags = diagnostics_for(text);
        let found: Vec<_> = diags
            .iter()
            .filter(|d| d.message.contains("is never used"))
            .collect();
        assert_eq!(found.len(), 1, "{diags:?}");
        assert!(found[0].message.contains('i'), "{}", found[0].message);
    }

    #[test]
    fn no_false_positive_when_every_macro_function_and_loop_binding_is_used() {
        let text = "MACRO foo, a\n    ld a, {a}\nENDM\nfoo(1)\nREPEAT 3, i\n    db {i}\nENDR\n";
        let diags = diagnostics_for(text);
        assert!(
            !diags.iter().any(|d| d.message.contains("is never used")),
            "{diags:?}"
        );
    }
}
/// Every firmware address written as a number is flagged, wherever it is -
/// a code action is only found by someone who already suspects there is
/// one, so the editor has to offer it.
#[test]
fn every_firmware_literal_in_the_file_is_warned_about() {
    let diagnostics = AssemblyAnalyzer::new().analyze(&Document::new(
        crate::test_support::file_uri("t.asm"),
        "\torg 0x4000\n\
             \tcall 0xBB5A\n\
             \tld a, 1\n\
             \tcall 0xBB06\n"
            .to_string(),
        1
    ));
    let firmware: Vec<&Diagnostic> = diagnostics
        .iter()
        .filter(|d| d.message.contains("firmware routine"))
        .collect();

    assert_eq!(
        firmware.len(),
        2,
        "both, not just the one under the caret: {diagnostics:?}"
    );
    assert!(
        firmware
            .iter()
            .all(|d| d.severity == Some(DiagnosticSeverity::WARNING))
    );

    // Each underlines its own literal, on its own line.
    let lines: Vec<u32> = firmware.iter().map(|d| d.range.start.line).collect();
    assert_eq!(lines, vec![1, 3]);
    assert!(
        firmware[0].message.contains("TXT_OUTPUT"),
        "{:?}",
        firmware[0].message
    );
    assert!(
        firmware[0].message.contains("include once"),
        "and says how to fix it: {:?}",
        firmware[0].message
    );
    // The range covers the literal, not the whole line.
    assert!(firmware[0].range.end.character > firmware[0].range.start.character);
    assert!(
        firmware[0].range.start.character >= 6,
        "{:?}",
        firmware[0].range
    );
}

/// An ordinary number is not a firmware address, and a comment is prose.
#[test]
fn the_firmware_warning_ignores_ordinary_numbers_and_comments() {
    let diagnostics = AssemblyAnalyzer::new().analyze(&Document::new(
        crate::test_support::file_uri("t.asm"),
        "\torg 0x4000\n\tld a, 0x12\n\t; see 0xBB5A for text output\n".to_string(),
        1
    ));
    assert!(
        !diagnostics
            .iter()
            .any(|d| d.message.contains("firmware routine")),
        "{diagnostics:?}"
    );
}

#[cfg(test)]
mod firmware_literal_warning_tests {
    use super::*;

    fn doc(text: &str) -> Document {
        Document::new(
            crate::test_support::file_uri("main.asm"),
            text.to_string(),
            1
        )
    }

    fn warnings(text: &str) -> Vec<Diagnostic> {
        let mut out = Vec::new();
        collect_firmware_literal_warnings(&doc(text), &mut out);
        out
    }

    /// Every firmware address in the file is flagged, not just the one under
    /// the caret. A code action is only found by someone who already suspects
    /// there is one; a diagnostic is how the editor offers it.
    #[test]
    fn every_firmware_literal_in_the_file_is_flagged() {
        let found = warnings(
            "\torg 0x4000\n\
             \tcall 0xBB5A\n\
             \tld a, 1\n\
             \tcall 0xBB06\n"
        );
        let lines: Vec<u32> = found.iter().map(|d| d.range.start.line).collect();
        assert_eq!(lines, vec![1, 3], "{found:?}");
        assert!(
            found
                .iter()
                .all(|d| d.severity == Some(DiagnosticSeverity::WARNING)),
            "clearly visible: {found:?}"
        );
    }

    /// The warning underlines the number itself, so the lightbulb and the
    /// quickfix land on it.
    #[test]
    fn the_warning_covers_the_literal_and_names_the_fix() {
        let found = warnings("\tcall 0xBB5A\n");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].range.start.character, 6, "{found:?}");
        assert_eq!(found[0].range.end.character, 12, "{found:?}");
        assert!(
            found[0].message.contains("TXT_OUTPUT"),
            "{}",
            found[0].message
        );
        assert!(
            found[0].message.contains("include once"),
            "{}",
            found[0].message
        );
    }

    /// A firmware address is only a *routine* where control is transferred to
    /// it. In a `defb` it is data that happens to collide with one, and
    /// offering to rewrite it as `TXT_OUTPUT` would be wrong.
    #[test]
    fn only_control_transfers_are_flagged() {
        assert_eq!(warnings("\tcall 0xBB5A\n").len(), 1);
        assert_eq!(warnings("\tjp 0xBB5A\n").len(), 1);
        assert_eq!(warnings("\tjr 0xBB5A\n").len(), 1);
        assert_eq!(
            warnings("\tcall nz, 0xBB5A\n").len(),
            1,
            "a condition is still a call"
        );
        assert_eq!(
            warnings(".loop\tcall 0xBB5A\n").len(),
            1,
            "a label is not in the way"
        );

        // Data is data.
        assert!(warnings("\tdefb 0xBB5A\n").is_empty());
        assert!(warnings("\tdb 0xBB5A\n").is_empty());
        assert!(warnings("\tdefw 0xBB5A, 0xBB06\n").is_empty());
        assert!(warnings("\tld hl, 0xBB5A\n").is_empty());
        assert!(warnings("value equ 0xBB5A\n").is_empty());
    }

    /// A number that is not a firmware address is left alone, and so is a
    /// firmware address that is only mentioned in a comment.
    #[test]
    fn the_firmware_warning_ignores_ordinary_numbers_and_comments() {
        assert!(warnings("\tld a, 0x12\n").is_empty());
        assert!(warnings("\tld hl, 0x4000\n").is_empty());
        assert!(
            warnings("\tnop ; 0xBB5A prints a character\n").is_empty(),
            "a comment is prose about the code, not the code"
        );
    }

    /// Already using the symbol? Nothing to say.
    #[test]
    fn the_symbol_itself_is_not_flagged() {
        assert!(warnings("\tcall TXT_OUTPUT\n").is_empty());
    }
}

#[cfg(test)]
mod inactive_region_hint_tests {
    //! Disabled branches have to *look* disabled.
    //!
    //! The semantic-token pass already marks them, but only with the
    //! `deprecated` modifier - which themes are free to render as
    //! strikethrough, or not at all. `Unnecessary` is the tag editors
    //! actually fade text for.

    use super::*;
    use crate::basm::AssemblyAnalyzer;

    fn doc(text: &str) -> Document {
        Document::new(crate::test_support::file_uri("t.asm"), text.to_string(), 1)
    }

    fn faded_lines(text: &str) -> Vec<(u32, u32)> {
        AssemblyAnalyzer::new()
            .analyze(&doc(text))
            .into_iter()
            .filter(|d| {
                d.tags
                    .as_ref()
                    .is_some_and(|t| t.contains(&DiagnosticTag::UNNECESSARY))
            })
            .map(|d| (d.range.start.line, d.range.end.line))
            .collect()
    }

    /// The report that started this: `if false` with a `print` in each branch.
    #[test]
    fn the_false_branch_is_faded_and_the_taken_one_is_not() {
        let faded = faded_lines("if false\n\tprint \"true\"\nelse\n\tprint \"false\"\nendif\n");
        assert_eq!(faded, vec![(1, 1)], "only the `if false` body fades");
    }

    /// And the other way round.
    #[test]
    fn the_else_branch_fades_when_the_condition_holds() {
        let faded = faded_lines("if true\n\tprint \"true\"\nelse\n\tprint \"false\"\nendif\n");
        assert_eq!(faded, vec![(3, 3)]);
    }

    /// A block is one region, not one diagnostic per line - the reader is
    /// being told a single thing.
    #[test]
    fn a_run_of_disabled_lines_is_reported_once() {
        let faded = faded_lines("if 0\n\tld a, 1\n\tld b, 2\n\tld c, 3\nendif\n");
        assert_eq!(faded, vec![(1, 3)]);
    }

    /// A block directive fades whole, not just its opening line.
    ///
    /// An `ENUM ... ENDENUM` is one token whose span runs from `enum` to
    /// `endenum`, so keeping only the line it *starts* on left the members and
    /// the closing keyword looking live inside a branch that is not assembled
    /// at all. Reported from real code: "the whole content is supposed to be
    /// disabled. At the moment, you only disable the first lines".
    #[test]
    fn a_multi_line_directive_fades_all_of_its_lines() {
        let faded = faded_lines(
            "    if false\n\
             \t; seems to not work ATM\n\
             enum ANIMATION_STATE\n\
             \tPLAYING\n\
             \tFINISHED\n\
             endenum\n\
             \telse\n\
             ANIMATION_STATE_PLAYING equ 0\n\
             \tendif\n"
        );
        // Lines 1..5 are the dead branch: the comment, and the enum from its
        // keyword through `endenum`.
        assert_eq!(faded, vec![(1, 5)], "{faded:?}");
    }

    /// Nothing to fade when the condition cannot be decided.
    #[test]
    fn an_undecidable_condition_fades_nothing() {
        let faded = faded_lines("if truly_undefined_symbol\n\tld a, 1\nelse\n\tld a, 2\nendif\n");
        assert!(faded.is_empty(), "{faded:?}");
    }

    /// A file without any `IF` must not pay for this at all, and must not
    /// grow a diagnostic.
    #[test]
    fn ordinary_code_is_untouched() {
        assert!(faded_lines("\tld a, 1\n\tld b, 2\n").is_empty());
    }

    /// The switch has to reach the code, not just exist in the schema.
    #[test]
    fn turning_inactive_code_off_stops_the_fading() {
        let text = "if false\n\tprint \"true\"\nelse\n\tprint \"false\"\nendif\n";
        assert!(!faded_lines(text).is_empty(), "on by default");

        let config = crate::common::config::AsmConfig {
            inactive_code: false,
            ..Default::default()
        };
        let analyzer = AssemblyAnalyzer::new();
        analyzer.set_config(config);
        let faded: Vec<_> = analyzer
            .analyze(&doc(text))
            .into_iter()
            .filter(|d| {
                d.tags
                    .as_ref()
                    .is_some_and(|t| t.contains(&DiagnosticTag::UNNECESSARY))
            })
            .collect();
        assert!(faded.is_empty(), "{faded:?}");
    }
}

#[cfg(test)]
mod analyze_for_activity_tests {
    use super::*;

    fn doc(text: &str) -> Document {
        Document::new(crate::test_support::file_uri("t.asm"), text.to_string(), 1)
    }

    /// Regression coverage for the active-document gate
    /// (`server::backend::CpcLspBackend::should_fully_assemble`'s reason for
    /// existing): a background tab - not the document the editor's active
    /// tab shows - must not pay for (or report) the expensive real assemble,
    /// while the active one still gets real assembler warnings exactly as
    /// `analyze` always has. `ld hl, de` is the same fake-instruction example
    /// this file's own `dry_run_env` doc comment cites.
    #[test]
    fn a_non_active_document_skips_the_expensive_assembler_warnings() {
        let text = "org 0x4000\n ld hl, de\n ret\n";
        let analyzer = AssemblyAnalyzer::new();

        let active = analyzer.analyze_for_activity(&doc(text), true);
        assert!(
            active
                .iter()
                .any(|d| d.severity == Some(DiagnosticSeverity::WARNING)),
            "the active document must still get real assembler warnings: {active:?}"
        );

        let inactive = analyzer.analyze_for_activity(&doc(text), false);
        assert!(
            inactive.is_empty(),
            "a background tab must not pay for (or report) the expensive assemble: {inactive:?}"
        );
    }

    /// The one override: an explicit peephole request (`request_peephole`,
    /// what `cpclib.analyzePeephole`/`cpclib.findPeepholeInFile` drive) must
    /// still get the full treatment even for a document that isn't active -
    /// asking by hand must never be silently ignored just because the tab
    /// isn't focused right now.
    #[test]
    fn an_explicit_peephole_request_overrides_the_inactive_skip() {
        let text = "org 0x4000\n ld hl, de\n ret\n";
        let uri = crate::test_support::file_uri("t.asm");
        let document = Document::new(uri.clone(), text.to_string(), 1);
        let analyzer = AssemblyAnalyzer::new();
        analyzer.request_peephole(&uri, None);

        let inactive = analyzer.analyze_for_activity(&document, false);
        assert!(
            inactive
                .iter()
                .any(|d| d.severity == Some(DiagnosticSeverity::WARNING)),
            "an explicit peephole request must not be silently dropped just \
             because the tab isn't focused: {inactive:?}"
        );
    }

    /// `analyze` itself (every other caller: tests, deliberate re-analysis)
    /// must be unaffected by this gate - it always means "yes, fully assemble
    /// it", matching its behaviour before `analyze_for_activity` existed.
    #[test]
    fn analyze_itself_always_gets_the_full_treatment() {
        let text = "org 0x4000\n ld hl, de\n ret\n";
        let analyzer = AssemblyAnalyzer::new();
        let diags = analyzer.analyze(&doc(text));
        assert!(
            diags
                .iter()
                .any(|d| d.severity == Some(DiagnosticSeverity::WARNING)),
            "{diags:?}"
        );
    }
}
