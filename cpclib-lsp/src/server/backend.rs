use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use dashmap::DashMap;
use rayon::prelude::*;
use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;
use tower_lsp::{Client, LanguageServer};

use crate::basm::AssemblyAnalyzer;
use crate::bndbuild::BuildFileAnalyzer;
use crate::bndbuild::call_hierarchy::CallHierarchyCandidate;
use crate::common::call_hierarchy::CallHierarchyData;
use crate::common::document::{Document, DocumentType};
use crate::csl::CslAnalyzer;
use crate::locomotive::BasicAnalyzer;

/// How long `did_change` waits for edits to stop arriving before actually
/// re-analyzing and publishing diagnostics - matches the VS Code
/// extension's own existing client-side debounce for color-swatch refresh
/// (`cpclib-vscode/src/extension.ts`, 300ms), the established precedent for
/// "the right timescale for this app."
const DID_CHANGE_DEBOUNCE: Duration = Duration::from_millis(250);

pub struct CpcLspBackend {
    client: Client,
    documents: Arc<DashMap<Url, Document>>,
    asm_analyzer: Arc<AssemblyAnalyzer>,
    build_analyzer: Arc<BuildFileAnalyzer>,
    basic_analyzer: Arc<BasicAnalyzer>,
    csl_analyzer: Arc<CslAnalyzer>,
    /// The latest version `did_change` has requested analysis for, per URI -
    /// lets a debounced re-analysis task scheduled by an *older* edit detect
    /// "a newer edit has since arrived, I'm stale" and no-op instead of
    /// publishing outdated diagnostics over newer ones.
    pending_versions: Arc<DashMap<Url, i32>>,
    /// Workspace folder(s) reported at `initialize`, used to bound the eager
    /// cross-file goto-definition fallback (`find_definition_via_workspace_scan`).
    /// Empty when the client sent neither `workspaceFolders` nor `rootUri`
    /// (e.g. single-file mode) - the fallback then derives a root from the
    /// document itself, see `basm::definition::project_root_for`.
    workspace_roots: RwLock<Vec<PathBuf>>,
    /// A bndbuild rule failure's diagnostic for a *referenced source file*
    /// (see `bndbuild::command::RuleRunOutcome::build_error`), keyed by that
    /// file's own URI. Deliberately *not* version-gated like `parse_cache`/
    /// `symbols_cache` - it must specifically survive `did_change`/`did_save`
    /// of its own target URI (a build error persists until the next build,
    /// unlike a live parse error, which clears on re-edit); `compute_diagnostics`
    /// merges an entry in here into every analyze/publish cycle for that URI
    /// until `execute_command`'s `"cpclib.runRule"` handler clears it (on the
    /// next successful run) or overwrites it (on the next failing one).
    build_error_diagnostics: Arc<DashMap<Url, Vec<Diagnostic>>>,
    /// `.asm` files known (from having been opened/analyzed at least once
    /// this session) to declare at least one `#!bndbuild`-embedded rule,
    /// each mapped to its target names - backs `cpclib.getEmbeddedBndbuildFiles`
    /// (`Ctrl+Shift+B` discovery for embedded rules, alongside real `.bnd`
    /// files). Updated incrementally in `analyze_document`/`did_change`
    /// (reusing `parse_document`'s own per-version cache, so this costs
    /// nothing beyond what diagnostics already pay) rather than computed by
    /// scanning the whole workspace on each `cpclib.getEmbeddedBndbuildFiles`
    /// call - a full-workspace scan (opening and parsing every `.asm` file)
    /// would make every `Ctrl+Shift+B` press noticeably slow on a real
    /// project. The real, accepted tradeoff: a `.asm` file with an embedded
    /// rule that has never been opened in this session is invisible here
    /// until it is. An entry is removed if a later edit removes the file's
    /// last embedded block, but never on `did_close` - closing a tab
    /// shouldn't make its rules undiscoverable again.
    embedded_bndbuild_index: Arc<DashMap<Url, Vec<String>>>,
    /// The document VS Code's active editor currently shows, set by
    /// `cpclib.setActiveDocument` (the extension calls this from its own
    /// `onDidChangeActiveTextEditor` listener - see `should_fully_assemble`'s
    /// own doc comment for why this exists). `None` until the first such
    /// call, or when nothing is focused.
    active_document: RwLock<Option<Url>>,
    /// The most recently, fully computed `semanticTokens/full` response data
    /// for each URI - reused (skipping a real recomputation) when a newer
    /// edit has already superseded the version being requested by the time
    /// `semantic_tokens_full` is about to do the work, since that fresher
    /// version will get its own answer very soon regardless of what's
    /// returned for this now-moot one. See `semantic_tokens_full`'s own doc
    /// comment for the measured cost this avoids repeating under fast
    /// typing. Evicted on `did_close`, same as `parse_cache`/`symbols_cache`
    /// - unlike `embedded_bndbuild_index`, this is a pure perf cache for a
    /// *currently open* document, not workspace knowledge that should
    /// outlive the tab.
    last_semantic_tokens: Arc<DashMap<Url, Arc<Vec<SemanticToken>>>>,
    /// Same idea as `last_semantic_tokens`, for `document_symbol` (the
    /// outline/breadcrumbs/Sticky Scroll request) - see that field's own
    /// doc comment and `document_symbol`'s for why a stale parse can't be
    /// tolerated here either (a `DocumentSymbol` carries an exact `Range`)
    /// and why supersede-detection is used instead. Evicted on `did_close`
    /// for the same reason `last_semantic_tokens` is.
    last_document_symbols: Arc<DashMap<Url, Arc<Vec<DocumentSymbol>>>>,
    /// Same idea as `last_semantic_tokens`/`last_document_symbols`, for
    /// `code_lens` - see `code_lens`'s own doc comment. A `CodeLens`' range
    /// is also an exact position (same reasoning as `DocumentSymbol`), and
    /// `reference_count_code_lenses` (`basm::references_lens`) forces a
    /// real reparse of the current document on every version bump via
    /// `ensure_label_facts`'s own exact-version keying, so this carries the
    /// identical per-keystroke cost the other two were fixed for. Evicted
    /// on `did_close`.
    last_code_lens: Arc<DashMap<Url, Arc<Vec<CodeLens>>>>
}

impl CpcLspBackend {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            documents: Arc::new(DashMap::new()),
            asm_analyzer: Arc::new(AssemblyAnalyzer::new()),
            build_analyzer: Arc::new(BuildFileAnalyzer::new()),
            basic_analyzer: Arc::new(BasicAnalyzer::new()),
            csl_analyzer: Arc::new(CslAnalyzer::new()),
            pending_versions: Arc::new(DashMap::new()),
            workspace_roots: RwLock::new(Vec::new()),
            build_error_diagnostics: Arc::new(DashMap::new()),
            embedded_bndbuild_index: Arc::new(DashMap::new()),
            active_document: RwLock::new(None),
            last_semantic_tokens: Arc::new(DashMap::new()),
            last_document_symbols: Arc::new(DashMap::new()),
            last_code_lens: Arc::new(DashMap::new())
        }
    }

    /// Whether `uri` should get the expensive, full multi-pass assemble
    /// (`AssemblyAnalyzer::analyze_for_activity`'s `is_active` parameter) as
    /// part of its automatic diagnostics, or just the cheap parse-level
    /// checks.
    ///
    /// Reported live: a workspace restore reopens every previously-open tab
    /// (VS Code sends a `didOpen` for each, within milliseconds of the
    /// others), and the automatic diagnostics path used to run a real, full
    /// assemble - tens of seconds on a real demo - for *every one of them*,
    /// including background tabs nobody asked about opening a completely
    /// different file for. Only the document the user's editor actually
    /// shows gets that treatment now; everything else still gets real parse-
    /// error diagnostics, just not the expensive cross-file assembler-
    /// warning pass.
    ///
    /// Defaults to "yes, assemble it" whenever activity is unknown - either
    /// the client hasn't sent `cpclib.setActiveDocument` yet (an older or
    /// different client), or nothing is currently marked active - so nothing
    /// regresses for a client that never adopts this.
    fn should_fully_assemble(&self, uri: &Url) -> bool {
        match self.active_document.read() {
            Ok(guard) => {
                match guard.as_ref() {
                    None => true,
                    Some(active) => active == uri
                }
            },
            Err(_) => true
        }
    }

    async fn publish_diagnostics(&self, uri: Url, diagnostics: Vec<Diagnostic>) {
        self.client
            .publish_diagnostics(uri, diagnostics, None)
            .await;
    }

    async fn analyze_document(&self, document: &Document) {
        // Always the full treatment: every caller of this method is a
        // deliberate, explicit re-analysis (a build finishing, a rename) -
        // not the automatic did_open/did_change path, which is
        // `spawn_deferred_analysis`'s own, separate call into
        // `compute_diagnostics` below.
        let diagnostics = compute_diagnostics(
            &self.asm_analyzer,
            &self.build_analyzer,
            &self.basic_analyzer,
            &self.csl_analyzer,
            document,
            &self.workspace_roots(),
            &self.build_error_diagnostics,
            true
        );
        update_embedded_bndbuild_index(
            &self.asm_analyzer,
            &self.build_analyzer,
            document,
            &self.embedded_bndbuild_index
        );
        self.publish_diagnostics(document.uri.clone(), diagnostics)
            .await;
    }

    /// Analyse `uri`@`version` in the background, after `delay` (zero for
    /// `did_open`/`did_save`, `DID_CHANGE_DEBOUNCE` for `did_change`'s own
    /// burst-of-keystrokes coalescing) - never on the caller's own task.
    ///
    /// `analyze_document` can mean a real, full, multi-pass assemble of the
    /// document's whole include tree (`dry_run_env`, when the document looks
    /// like a project's own entry point) - tens of seconds on a real demo,
    /// the same cost `cached_for_debug`'s own doc comment describes for the
    /// DAP side. Awaiting that inline on `did_open`/`did_save`'s own request-
    /// handling task used to block the LSP entirely for the whole duration:
    /// opening a project's main file (which restoring previous tabs, or just
    /// opening the folder, routinely does first) made every other feature
    /// look frozen until it finished.
    ///
    /// `pending_versions` is the one piece of shared state every caller must
    /// set to `version` *before* calling this (`did_change` already did;
    /// `did_open`/`did_save` do it right before spawning) - it is what lets
    /// a second edit arriving mid-analysis make this run a no-op instead of
    /// publishing stale diagnostics after the newer one's own analysis.
    fn spawn_deferred_analysis(&self, uri: Url, version: i32, delay: Duration) {
        let client = self.client.clone();
        let documents = Arc::clone(&self.documents);
        let pending_versions = Arc::clone(&self.pending_versions);
        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let build_analyzer = Arc::clone(&self.build_analyzer);
        let basic_analyzer = Arc::clone(&self.basic_analyzer);
        let csl_analyzer = Arc::clone(&self.csl_analyzer);
        let workspace_roots = self.workspace_roots();
        let build_error_diagnostics = Arc::clone(&self.build_error_diagnostics);
        let embedded_bndbuild_index = Arc::clone(&self.embedded_bndbuild_index);
        // Read once, up front - `did_open`/`did_save` pass a zero delay, so
        // this is already as fresh as it can be for them; only `did_change`'s
        // own debounce could make this up to `DID_CHANGE_DEBOUNCE` stale,
        // which just means the next edit or focus change re-evaluates it,
        // not a correctness problem.
        let is_active = self.should_fully_assemble(&uri);

        tokio::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }

            // A newer edit/open/save arrived while this waited - that one's
            // own (already-scheduled) task will publish instead. Cheap
            // DashMap lookups, so these stay on this async task rather than
            // the blocking pool below - a superseded task should bail out
            // without ever touching it.
            if pending_versions.get(&uri).map(|v| *v) != Some(version) {
                return;
            }
            let Some(document) = documents.get(&uri).map(|d| d.value().clone())
            else {
                return; // closed in the meantime
            };
            // Guards a close-then-reopen race: same URI, but the version
            // sequence restarted.
            if document.version != version {
                return;
            }

            // `compute_diagnostics` can mean a real, full, multi-pass
            // assemble (`dry_run_env`) - tens of seconds on a real demo,
            // per this function's own doc comment above. Run on tokio's
            // blocking-thread pool, not this async task: a plain
            // `tokio::spawn` for this used to run that assemble as
            // synchronous, non-yielding code directly on one of the async
            // runtime's own fixed worker threads, which cannot preempt it -
            // a burst of `did_open`s (VS Code restoring a workspace's
            // previously-open tabs) starved the whole runtime for as long
            // as each one took, freezing every other in-flight request
            // (hover, completion, even a cheap CodeLens) behind it. Moving
            // this off the async pool is the same fix `candidate_asm_paths`
            // above already applies to its own, cheaper, directory walk -
            // see its doc comment for the general reasoning.
            let blocking_start = std::time::Instant::now();
            let diagnostics = match tokio::task::spawn_blocking(move || {
                let diagnostics = compute_diagnostics(
                    &asm_analyzer,
                    &build_analyzer,
                    &basic_analyzer,
                    &csl_analyzer,
                    &document,
                    &workspace_roots,
                    &build_error_diagnostics,
                    is_active
                );
                let index_start = std::time::Instant::now();
                update_embedded_bndbuild_index(
                    &asm_analyzer,
                    &build_analyzer,
                    &document,
                    &embedded_bndbuild_index
                );
                tracing::debug!(
                    "update_embedded_bndbuild_index for {} took {:?}",
                    document.uri,
                    index_start.elapsed()
                );
                // Keeps the label/reference index (`basm::label_index`) live
                // as labels are inserted/removed, real time - the same
                // "recompute here, on the debounced edit, instead of on the
                // next query" shape `update_embedded_bndbuild_index` just
                // above already established. Assembly-only: the index has
                // no notion of BASIC/bndbuild/CSL symbols.
                if document.doc_type == DocumentType::Assembly {
                    let label_index_start = std::time::Instant::now();
                    asm_analyzer.ensure_label_facts(&document);
                    tracing::debug!(
                        "ensure_label_facts for {} took {:?}",
                        document.uri,
                        label_index_start.elapsed()
                    );
                }
                diagnostics
            })
            .await
            {
                Ok(diagnostics) => diagnostics,
                // The blocking closure panicked - already logged by
                // tokio's default panic hook; nothing to publish.
                Err(_join_error) => return
            };
            // The end-to-end cost of one deferred-analysis task, including
            // `spawn_blocking`'s own scheduling delay - not just the work
            // inside it. If this is slow while every line logged *inside*
            // the closure above is individually fast, the gap is in getting
            // scheduled onto the blocking pool at all (real contention for
            // that pool, or something upstream of it), not in the work
            // itself.
            tracing::debug!(
                "spawn_deferred_analysis for {} took {:?}",
                uri,
                blocking_start.elapsed()
            );
            client.publish_diagnostics(uri, diagnostics, None).await;
        });
    }

    /// Symbol defined in any `.asm` file under the workspace root(s) (or, if
    /// the client reported none, the nearest project-root ancestor of
    /// `from_uri`), even when never opened by the editor. `.git`/`target`/
    /// etc. are pruned from the walk.
    ///
    /// The directory walk itself runs on a blocking-pool thread (see
    /// `candidate_asm_paths`), but candidate files are then searched in
    /// parallel via rayon's `find_map_any`, since parsing+scanning each file
    /// is the actually expensive part on a large workspace. This changes
    /// "first match wins" from strict directory-walk order to "first match
    /// found across parallel workers" - an acceptable difference, since a
    /// symbol should only have one real definition.
    ///
    /// The `par_iter` call itself also runs inside `spawn_blocking`, not
    /// just the walk that produces `paths` - `rayon`'s `par_iter` blocks its
    /// *caller* until every parallel task finishes, so leaving it directly
    /// in this `async fn` would still stall the calling tokio worker thread
    /// for the whole scan, defeating half of `candidate_asm_paths`'s own
    /// `spawn_blocking` migration. Mirrors
    /// `remove_unused_parameter_across_workspace`'s own
    /// spawn_blocking-wrapped rayon scan.
    async fn find_definition_via_workspace_scan(
        &self,
        from_uri: &Url,
        word_upper: &str
    ) -> Option<Location> {
        let paths = self.candidate_asm_paths(from_uri).await;
        // Files known to belong to the same program as `from_uri` (via the
        // include graph) are searched first - both for speed and for
        // correctness: without this split, `find_map_any` over the full
        // unordered list returns whichever parallel task finishes first,
        // which can be a same-named symbol in an unrelated sibling program
        // sharing the same workspace. `Entry::Unknown` degrades to
        // `(empty, paths)` - today's single full scan, unchanged.
        let (same_program, other) = self.asm_analyzer.same_program_split(from_uri, paths);
        let documents = Arc::clone(&self.documents);
        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let word_upper = word_upper.to_string();

        tokio::task::spawn_blocking(move || {
            same_program
                .par_iter()
                .find_map_any(|path| {
                    find_definition_at_path_with(&documents, &asm_analyzer, path, &word_upper)
                })
                .or_else(|| {
                    other.par_iter().find_map_any(|path| {
                        find_definition_at_path_with(&documents, &asm_analyzer, path, &word_upper)
                    })
                })
        })
        .await
        .unwrap_or(None)
    }

    /// The definition of one of `names` (the first that has one) among the
    /// names a symbol only has in the whole program: made by a macro, or in a
    /// file included from a module. The files of the program of `from_uri`
    /// first, then all those of the workspace.
    async fn find_definition_in_program(
        &self,
        from_uri: &Url,
        names: Vec<String>
    ) -> Option<Location> {
        let paths = self.candidate_asm_paths(from_uri).await;
        let documents = Arc::clone(&self.documents);
        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let from_uri = from_uri.clone();

        tokio::task::spawn_blocking(move || {
            let (same_program, other) = asm_analyzer.same_program_split(&from_uri, paths);
            let load = |paths: Vec<PathBuf>| -> Vec<Document> {
                paths
                    .par_iter()
                    .filter_map(|path| {
                        load_document_from(&documents, &Url::from_file_path(path).ok()?)
                    })
                    .collect()
            };
            let case_sensitive = asm_analyzer.config().case_sensitive;
            let find = |files: &[Document]| {
                let found = asm_analyzer.program_definitions(files);
                names.iter().find_map(|name| {
                    found
                        .iter()
                        .find(|(_, definition)| {
                            definition.name == *name
                                || !case_sensitive && definition.name.eq_ignore_ascii_case(name)
                        })
                        .map(|(uri, definition)| {
                            Location {
                                uri: uri.clone(),
                                range: definition.range
                            }
                        })
                })
            };

            let mut files: Vec<Document> = load_document_from(&documents, &from_uri)
                .into_iter()
                .collect();
            files.extend(load(same_program));
            find(&files).or_else(|| {
                if other.is_empty() {
                    return None;
                }
                files.extend(load(other));
                find(&files)
            })
        })
        .await
        .unwrap_or(None)
    }

    /// The configured workspace root(s), or an empty `Vec` if the client
    /// reported none. Uses `.unwrap_or_else(|e| e.into_inner())` rather than
    /// `.unwrap()` so a panic while any thread holds this lock can't poison
    /// it for the rest of the server's lifetime - `RwLock` poisoning never
    /// clears on its own, and every goto-definition/rename/call-hierarchy
    /// workspace fallback reads this lock.
    fn workspace_roots(&self) -> Vec<PathBuf> {
        self.workspace_roots
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Every `.asm` file under the workspace root(s) (or, if the client
    /// reported none, the nearest project-root ancestor of `from_uri`),
    /// excluding `from_uri` itself and pruning `.git`/`target`/etc. - the
    /// candidate-file list shared by both `find_definition_via_workspace_scan`
    /// and `rename_label_across_workspace`.
    ///
    /// The walk itself runs on a blocking-pool thread via `spawn_blocking`,
    /// mirroring how `execute_command`'s `cpclib.runRule` already offloads
    /// its own heavy synchronous work - a large workspace's directory walk
    /// (filesystem metadata for every entry under every root) can take long
    /// enough to noticeably stall the async runtime's worker threads, which
    /// `tower-lsp` shares across every concurrent request (hover,
    /// completion, ...), not just this one.
    async fn candidate_asm_paths(&self, from_uri: &Url) -> Vec<PathBuf> {
        let from_path = from_uri.to_file_path().ok();
        let mut paths = self.asm_paths(std::slice::from_ref(from_uri)).await;
        paths.retain(|path| from_path.as_ref() != Some(path));
        paths
    }

    /// Every `.asm` file under the workspace root(s) or, if the client reported
    /// none, under the project roots of `uris`.
    async fn asm_paths(&self, uris: &[Url]) -> Vec<PathBuf> {
        let configured = self.workspace_roots();
        let roots: Vec<PathBuf> = if configured.is_empty() {
            let mut roots: Vec<PathBuf> = uris
                .iter()
                .filter_map(crate::basm::definition::project_root_for)
                .collect();
            roots.sort();
            roots.dedup();
            roots
        }
        else {
            configured
        };

        tokio::task::spawn_blocking(move || {
            let mut paths = Vec::new();
            // `files_under_all` rather than a walk per root: workspace roots
            // nest, and a file reached through two of them must not be
            // searched twice.
            for entry in crate::common::walk::files_under_all(&roots) {
                let path = entry.path();
                let is_asm = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("asm"));
                if !is_asm {
                    continue;
                }
                paths.push(path.to_path_buf());
            }
            paths
        })
        .await
        .unwrap_or_default()
    }

    /// Look up `uri` among open documents; fall back to reading it from disk
    /// (as a synthetic document versioned by the file's own mtime - see
    /// `disk_file_version`) if it isn't open. `None` only when the URI isn't
    /// a file path or the file can't be read. The "open doc, else disk"
    /// shape this replaces was independently duplicated 9 times across this
    /// file's cross-file features (goto-definition/rename workspace
    /// fallbacks, call-hierarchy include-graph traversal, and several
    /// `executeCommand` handlers).
    fn load_document(&self, uri: &Url) -> Option<Document> {
        load_document_from(&self.documents, uri)
    }

    /// Workspace-wide rename of a `Global` basm label: unlike
    /// `find_definition_via_workspace_scan` (stops at the first match),
    /// this collects edits from *every* matching file — `.asm` files this
    /// document itself `include`s, plus every `.asm` file under
    /// `workspace_roots` (open or on disk). Inserts into `changes`,
    /// skipping any URI already present (the current document's own edits,
    /// added by the caller before this runs).
    async fn rename_label_across_workspace(
        &self,
        from_uri: &Url,
        document_text: &str,
        target: &crate::basm::definition::RenameTarget,
        new_name: &str,
        changes: &mut std::collections::HashMap<Url, Vec<TextEdit>>
    ) {
        for filename in crate::basm::definition::extract_include_filenames(document_text) {
            if let Some(path) = crate::basm::definition::resolve_include_path(&filename, from_uri) {
                self.rename_label_at_path(&path, target, new_name, changes);
            }
        }

        // The workspace-wide part (unlike the small include list above) is
        // where parallelizing actually matters: compute every candidate
        // file's edits independently via rayon (no shared mutable state
        // during the parallel phase), then merge sequentially, preserving
        // today's "skip a URI already present" semantics via `or_insert`.
        //
        // The `par_iter` call runs inside `spawn_blocking`, not just the
        // walk that produces `paths` - same reasoning as
        // `find_definition_via_workspace_scan`'s own doc comment: `rayon`'s
        // `par_iter` blocks its caller until every parallel task finishes,
        // so this would otherwise stall the calling tokio worker thread for
        // the whole scan.
        let paths = self.candidate_asm_paths(from_uri).await;
        let documents = Arc::clone(&self.documents);
        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let target_owned = target.clone();
        let new_name_owned = new_name.to_string();
        let results: Vec<(Url, Vec<TextEdit>)> = tokio::task::spawn_blocking(move || {
            paths
                .par_iter()
                .filter_map(|path| {
                    rename_edits_at_path_with(
                        &documents,
                        &asm_analyzer,
                        path,
                        &target_owned,
                        &new_name_owned
                    )
                })
                .collect()
        })
        .await
        .unwrap_or_default();
        for (uri, edits) in results {
            changes.entry(uri).or_insert(edits);
        }
    }

    /// Workspace-wide `textDocument/references`: unlike the old
    /// open-documents-only scan, this mirrors
    /// `rename_label_across_workspace`'s three-source discovery exactly -
    /// the current document (added by the caller), its own direct
    /// `INCLUDE`s, and every other `.asm` file under `workspace_roots`
    /// (open or on disk) - so a reference living in a file the editor was
    /// never told to open is no longer invisible.
    async fn find_references_across_workspace(
        &self,
        from_uri: &Url,
        document_text: &str,
        word: &str
    ) -> Vec<Location> {
        let mut refs = Vec::new();

        for filename in crate::basm::definition::extract_include_filenames(document_text) {
            if let Some(path) = crate::basm::definition::resolve_include_path(&filename, from_uri) {
                refs.extend(references_at_path_with(
                    &self.documents,
                    &self.asm_analyzer,
                    &path,
                    word
                ));
            }
        }

        // Same rayon-inside-spawn_blocking shape as
        // `rename_label_across_workspace`'s own workspace-wide phase, and
        // for the same reason: `par_iter` blocks its caller until every
        // parallel task finishes, so this must not run directly on a tokio
        // worker thread. Each file's own cost here is now "ensure its index
        // entry is fresh" (an O(1) cache hit once warm) rather than a fresh
        // parse-and-scan every time - see `basm::label_index`'s own module
        // doc comment.
        let paths = self.candidate_asm_paths(from_uri).await;
        let documents = Arc::clone(&self.documents);
        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let word_owned = word.to_string();
        let results: Vec<Location> = tokio::task::spawn_blocking(move || {
            paths
                .par_iter()
                .flat_map(|path| {
                    references_at_path_with(&documents, &asm_analyzer, path, &word_owned)
                })
                .collect()
        })
        .await
        .unwrap_or_default();
        refs.extend(results);
        refs
    }

    /// The expensive, fully-accurate counterpart to
    /// `AssemblyAnalyzer::reference_count_code_lenses` (which is
    /// workspace-wide too now, but only *complete* among files the session
    /// has already touched - see that function's own doc comment): every
    /// label (global or local, the latter qualified against its owning
    /// global - see `basm::token::qualify_local_at_line`) defined anywhere in the
    /// workspace reachable from `from_uri`, whose only occurrence in that
    /// same set is its own definition, guaranteed complete regardless of
    /// what's been touched before this call. Backs the on-demand
    /// `cpclib.findUnreferencedLabels` command - never called from
    /// `code_lens` or any other editor-paced path.
    ///
    /// Same three-source discovery as `find_references_across_workspace`
    /// (current document, its own `INCLUDE`s, every other `.asm` file under
    /// `workspace_roots`), but this collects real `Document`s up front
    /// (rather than one `references_at_path_with` call per label) since
    /// every file's full text is needed for every label's count, not just
    /// one.
    async fn find_unreferenced_labels_in_workspace(
        &self,
        from_uri: &Url
    ) -> Vec<(String, Location)> {
        let Some(document) = self.load_document(from_uri)
        else {
            return Vec::new();
        };

        let mut all_docs: Vec<Document> = vec![document.clone()];
        for filename in crate::basm::definition::extract_include_filenames(&document.text()) {
            if let Some(path) = crate::basm::definition::resolve_include_path(&filename, from_uri)
                && let Ok(uri) = Url::from_file_path(&path)
                && let Some(doc) = self.load_document(&uri)
            {
                all_docs.push(doc);
            }
        }

        // Same rayon-inside-spawn_blocking shape as
        // `find_references_across_workspace`'s own workspace-wide phase.
        let paths = self.candidate_asm_paths(from_uri).await;
        let documents = Arc::clone(&self.documents);
        let loaded: Vec<Document> = tokio::task::spawn_blocking(move || {
            paths
                .par_iter()
                .filter_map(|path| {
                    let uri = Url::from_file_path(path).ok()?;
                    load_document_from(&documents, &uri)
                })
                .collect()
        })
        .await
        .unwrap_or_default();
        all_docs.extend(loaded);

        // Ensure every candidate's facts are fresh *once*, up front, and
        // keep the resulting `Arc<FileLabelFacts>` - the loop below reads
        // straight from these for both a file's own definitions and every
        // other file's occurrence counts, instead of re-deriving
        // definitions via a second parse-and-walk (as a separate
        // `all_label_definitions` call used to) or re-fetching facts once
        // per `(label, file)` pair through the cache again.
        let facts: Vec<Arc<crate::basm::label_index::FileLabelFacts>> = all_docs
            .iter()
            .map(|doc| self.asm_analyzer.ensure_label_facts(doc))
            .collect();

        let mut unreferenced = Vec::new();
        for (doc, doc_facts) in all_docs.iter().zip(&facts) {
            for (key, (name, def_range)) in &doc_facts.definitions {
                let total: usize = facts
                    .iter()
                    .map(|other| other.occurrences.get(key).map(Vec::len).unwrap_or(0))
                    .sum();
                if total <= 1 {
                    unreferenced.push((
                        name.clone(),
                        Location {
                            uri: doc.uri.clone(),
                            range: *def_range
                        }
                    ));
                }
            }
        }
        unreferenced
    }

    /// Shared by `rename_label_across_workspace`'s two sources of candidate
    /// files: compute `target`'s rename edits for the file at `path` (the
    /// already-open in-memory version if there is one, else read from
    /// disk), inserting into `changes` if non-empty and not already present.
    fn rename_label_at_path(
        &self,
        path: &std::path::Path,
        target: &crate::basm::definition::RenameTarget,
        new_name: &str,
        changes: &mut std::collections::HashMap<Url, Vec<TextEdit>>
    ) {
        if let Some((uri, edits)) = self.rename_edits_at_path(path, target, new_name) {
            changes.entry(uri).or_insert(edits);
        }
    }

    /// Compute `target`'s rename edits for the file at `path` (the
    /// already-open in-memory version if there is one, else read from
    /// disk), or `None` if the path doesn't resolve to a URI, can't be read,
    /// or yields no edits. Stateless (no shared `changes` map) so it's safe
    /// to call from parallel workers.
    fn rename_edits_at_path(
        &self,
        path: &std::path::Path,
        target: &crate::basm::definition::RenameTarget,
        new_name: &str
    ) -> Option<(Url, Vec<TextEdit>)> {
        rename_edits_at_path_with(&self.documents, &self.asm_analyzer, path, target, new_name)
    }

    /// Workspace-wide, all-or-nothing removal of an unused MACRO/FUNCTION
    /// parameter: every call site (the current document itself, its own
    /// direct `INCLUDE`s, and every other `.asm` file under the workspace
    /// root - mirrors `rename_label_across_workspace`'s own three-source
    /// discovery shape) plus the definition's own header, rewritten as one
    /// atomic multi-file edit - or, if even one call site anywhere couldn't
    /// be confidently found and safely rewritten (or the name turned out to
    /// be ambiguous), nothing at all, with every blocker reported so the
    /// user knows exactly what to check manually. Unlike rename (where a
    /// missed occurrence is merely a stale name), a missed call site here
    /// would break that call's own arity - see `basm::remove_parameter`'s
    /// own module doc comment for why this can never be a partial edit.
    ///
    /// Unlike `rename_label_across_workspace`, every candidate file is
    /// *parsed*, not just text-scanned - real work, wrapped in
    /// `spawn_blocking` (off the async runtime's own worker threads) with
    /// the same rayon-parallel-then-sequential-merge shape.
    async fn remove_unused_parameter_across_workspace(
        &self,
        from_uri: &Url,
        from_document: &Document,
        target: &crate::basm::remove_parameter::RemoveParameterTarget
    ) -> RemoveParameterOutcome {
        let mut changes: std::collections::HashMap<Url, Vec<TextEdit>> =
            std::collections::HashMap::new();
        let mut blockers: Vec<crate::basm::remove_parameter::RemovalBlocker> = Vec::new();
        let mut total_matching_definitions = 0usize;
        let mut seen: std::collections::HashSet<Url> = std::collections::HashSet::new();

        {
            let mut record = |uri: Url, scan: crate::basm::remove_parameter::FileScan| {
                total_matching_definitions += scan.matching_definitions.len();
                if !scan.edits.is_empty() {
                    changes.insert(uri.clone(), scan.edits);
                }
                for mut blocker in scan.blockers {
                    blocker.uri.get_or_insert_with(|| uri.clone());
                    blockers.push(blocker);
                }
            };

            seen.insert(from_uri.clone());
            let from_scan = self
                .asm_analyzer
                .scan_document_for_parameter_removal(from_document, target);
            record(from_uri.clone(), from_scan);

            for filename in
                crate::basm::definition::extract_include_filenames(&from_document.text())
            {
                if let Some(path) =
                    crate::basm::definition::resolve_include_path(&filename, from_uri)
                    && let Ok(uri) = Url::from_file_path(&path)
                    && seen.insert(uri.clone())
                    && let Some(doc) = self.load_document(&uri)
                {
                    let scan = self
                        .asm_analyzer
                        .scan_document_for_parameter_removal(&doc, target);
                    record(uri, scan);
                }
            }
        }

        let paths = self.candidate_asm_paths(from_uri).await;
        let candidate_docs: Vec<(Url, Document)> = paths
            .into_iter()
            .filter_map(|path| {
                let uri = Url::from_file_path(&path).ok()?;
                if seen.contains(&uri) {
                    return None;
                }
                let doc = self.load_document(&uri)?;
                Some((uri, doc))
            })
            .collect();

        let analyzer = self.asm_analyzer.clone();
        let target_owned = target.clone();
        let results: Vec<(Url, crate::basm::remove_parameter::FileScan)> =
            tokio::task::spawn_blocking(move || {
                candidate_docs
                    .into_par_iter()
                    .map(|(uri, doc)| {
                        let scan =
                            analyzer.scan_document_for_parameter_removal(&doc, &target_owned);
                        (uri, scan)
                    })
                    .collect()
            })
            .await
            .unwrap_or_default();

        for (uri, scan) in results {
            total_matching_definitions += scan.matching_definitions.len();
            if !scan.edits.is_empty() {
                changes.insert(uri.clone(), scan.edits);
            }
            for mut blocker in scan.blockers {
                blocker.uri.get_or_insert_with(|| uri.clone());
                blockers.push(blocker);
            }
        }

        if total_matching_definitions > 1 {
            blockers.push(crate::basm::remove_parameter::RemovalBlocker {
                uri: None,
                line: None,
                reason: format!(
                    "'{}' is ambiguous - more than one MACRO/FUNCTION/STRUCT definition with \
                     this name was found across the workspace, so it isn't safe to guess which \
                     one every call site refers to",
                    target.owner_name
                )
            });
        }

        if !blockers.is_empty() {
            return RemoveParameterOutcome::Blocked(blockers);
        }

        match non_empty_workspace_edit(changes) {
            Some(edit) => RemoveParameterOutcome::Ready(edit),
            None => {
                RemoveParameterOutcome::Blocked(vec![
                    crate::basm::remove_parameter::RemovalBlocker {
                        uri: None,
                        line: None,
                        reason: format!(
                            "no call sites or definition were found for '{}' - nothing to remove",
                            target.owner_name
                        )
                    },
                ])
            },
        }
    }

    /// Workspace-wide rename of a bndbuild Jinja variable: every file that
    /// transitively `{% include %}`s the document containing the `{% set %}`
    /// definition being renamed — e.g. renaming `CPCIP` in `common.build`
    /// must also reach every `build.bnd` that (directly or indirectly)
    /// `{% include %}`s it.
    fn rename_jinja_variable_across_workspace(
        &self,
        from_uri: &Url,
        document_text: &str,
        position: Position,
        new_name: &str,
        changes: &mut std::collections::HashMap<Url, Vec<TextEdit>>
    ) {
        let Some(line) = document_text.lines().nth(position.line as usize)
        else {
            return;
        };
        let col =
            crate::common::document::utf16_col_to_byte_offset(line, position.character as usize);
        let Some((word, ..)) = crate::bndbuild::definition::jinja_word_at(line, col)
        else {
            return;
        };
        // Only a *definition* site's own file is a graph root — renaming
        // from a mere usage site only ever needs the current document
        // (already handled by the caller), since other files can only be
        // reached transitively from the file that actually defines it.
        if !crate::bndbuild::jinja::collect_jinja_variables(&Document::new(
            from_uri.clone(),
            document_text.to_string(),
            0
        ))
        .iter()
        .any(|(name, ..)| *name == word)
        {
            return;
        }
        let Some(from_path) = from_uri.to_file_path().ok()
        else {
            return;
        };

        let roots: Vec<PathBuf> = self.workspace_roots();
        let graph = self.build_analyzer.build_include_graph_cached(&roots);
        let includers =
            crate::bndbuild::definition::files_transitively_including(&graph, &from_path);

        for (target_uri, doc) in self.load_related_documents(includers) {
            if changes.contains_key(&target_uri) {
                continue;
            }
            let edits: Vec<TextEdit> = self
                .build_analyzer
                .find_word_references(&doc, &word)
                .into_iter()
                .map(|loc| {
                    TextEdit {
                        range: loc.range,
                        new_text: new_name.to_string()
                    }
                })
                .collect();
            if !edits.is_empty() {
                changes.insert(target_uri, edits);
            }
        }
    }

    /// `current` plus every bndbuild file that transitively `{% include %}`s
    /// the document at `item_uri` — the set of documents whose own scan
    /// could contain an incoming call to something defined there. Mirrors
    /// `rename_jinja_variable_across_workspace`'s load-each-file-and-scan
    /// shape exactly.
    fn bndbuild_incoming_candidate_docs(
        &self,
        current: &Document,
        item_uri: &Url
    ) -> Vec<Document> {
        let mut docs = vec![current.clone()];
        let Some(path) = item_uri.to_file_path().ok()
        else {
            return docs;
        };
        let roots: Vec<PathBuf> = self.workspace_roots();
        let graph = self.build_analyzer.build_include_graph_cached(&roots);
        let includers = crate::bndbuild::definition::files_transitively_including(&graph, &path);
        docs.extend(
            self.load_related_documents(includers)
                .into_iter()
                .map(|(_, doc)| doc)
        );
        docs
    }

    /// Resolve `name` to a `CallHierarchyItem` via `resolve`, trying
    /// `current` first, then every bndbuild file transitively
    /// `{% include %}`d by the document at `item_uri` (where a
    /// shared/common definition typically lives, e.g. macros in a
    /// project's `common.build`).
    fn resolve_bndbuild_item(
        &self,
        current: &Document,
        item_uri: &Url,
        name: &str,
        resolve: impl Fn(&Document, &str) -> Option<CallHierarchyItem>
    ) -> Option<CallHierarchyItem> {
        if let Some(item) = resolve(current, name) {
            return Some(item);
        }
        let path = item_uri.to_file_path().ok()?;
        let roots: Vec<PathBuf> = self.workspace_roots();
        let graph = self.build_analyzer.build_include_graph_cached(&roots);
        let included = crate::bndbuild::definition::files_transitively_included_by(&graph, &path);
        for (_, doc) in self.load_related_documents(included) {
            if let Some(item) = resolve(&doc, name) {
                return Some(item);
            }
        }
        None
    }

    /// `paths`, each turned into a `Url` and loaded via `load_document` -
    /// silently skipping anything that isn't a valid file `Url` or that
    /// fails to load. The shared tail of the "workspace roots →
    /// transitively-related paths → `Url` → `load_document`" pipeline
    /// `rename_jinja_variable_across_workspace`,
    /// `bndbuild_incoming_candidate_docs` and `resolve_bndbuild_item` each
    /// repeated after diverging on how `paths` was found
    /// (`files_transitively_including` vs `files_transitively_included_by`)
    /// and on what they do with the result.
    fn load_related_documents(
        &self,
        paths: impl IntoIterator<Item = PathBuf>
    ) -> Vec<(Url, Document)> {
        paths
            .into_iter()
            .filter_map(|path| {
                let uri = Url::from_file_path(&path).ok()?;
                let doc = self.load_document(&uri)?;
                Some((uri, doc))
            })
            .collect()
    }

    /// Resolves a `CallHierarchyItem.uri` back to its document for
    /// `incoming_calls`/`outgoing_calls`. The item may name a document that
    /// isn't open in the editor (e.g. a shared bndbuild file pulled in only
    /// via `resolve_bndbuild_item`'s include-graph walk), so this falls
    /// back to reading it from disk - same "open doc, else read from disk"
    /// shape as `bndbuild_incoming_candidate_docs`.
    fn document_for_call_hierarchy_item(
        &self,
        uri: &Url,
        _data: &CallHierarchyData
    ) -> Option<(DocumentType, Document)> {
        let document = self.load_document(uri)?;
        Some((document.doc_type, document))
    }

    /// Fallback for `prepare_call_hierarchy` when the cursor names a
    /// target/dependency or macro call site that isn't defined in this
    /// document itself - e.g. a macro call whose `{% macro %}` definition
    /// lives only in an `{% include %}`d file. Extracts what the cursor is
    /// pointing at via `call_hierarchy_candidate_at`, then retries
    /// resolution across the include graph the same way outgoing-call
    /// resolution already does.
    fn bndbuild_cross_file_prepare(
        &self,
        document: &Document,
        uri: &Url,
        position: Position
    ) -> Option<CallHierarchyItem> {
        match self
            .build_analyzer
            .call_hierarchy_candidate_at(document, position)?
        {
            CallHierarchyCandidate::Target(name) => {
                self.resolve_bndbuild_item(document, uri, &name, |doc, n| {
                    self.build_analyzer.call_hierarchy_item_for_target(doc, n)
                })
            },
            CallHierarchyCandidate::Macro(name) => {
                self.resolve_bndbuild_item(document, uri, &name, |doc, n| {
                    self.build_analyzer.call_hierarchy_item_for_macro(doc, n)
                })
            },
        }
    }
}

/// Dispatches `document` to whichever analyzer its `doc_type` owns, then
/// relativizes every diagnostic's message against `workspace_roots` and
/// merges in a sticky `build_error_diagnostics` entry for this URI, if any
/// (see that field's own doc comment on `CpcLspBackend`). A free function
/// (not a `&self` method) so it's callable from `did_change`'s debounced
/// `tokio::spawn` task, which only holds the individually `Arc`-cloned
/// analyzers/maps (and an owned `workspace_roots` snapshot taken before
/// spawning), not a full `&CpcLspBackend`.
///
/// One parameter per supported language, by design - the alternative
/// (bundling them into a struct just for this function) would touch every
/// one of its ~11 call sites for no real gain, and this count grows by
/// exactly one whenever a new language is added here, same as it just did
/// for CSL.
#[allow(clippy::too_many_arguments)]
/// The options of a music command: the config's, overridden by what the
/// client sent (a SID wait-line-count it prompted for, a player the user
/// picked).
fn music_options(
    config: &cpclib_project::config::MusicConfig,
    sid_wait_line_count: Option<u16>,
    player: Option<&str>
) -> std::result::Result<cpclib_bndbuild::pipeline::music_run::MusicOptions, String> {
    Ok(cpclib_bndbuild::pipeline::music_run::MusicOptions {
        sid_wait_line_count: sid_wait_line_count.unwrap_or(config.sid_wait_line_count),
        player: player
            .unwrap_or(&config.player)
            .parse()
            .map_err(|e| format!("[music] player: {e}"))?
    })
}

fn compute_diagnostics(
    asm_analyzer: &AssemblyAnalyzer,
    build_analyzer: &BuildFileAnalyzer,
    basic_analyzer: &BasicAnalyzer,
    csl_analyzer: &CslAnalyzer,
    document: &Document,
    workspace_roots: &[PathBuf],
    build_error_diagnostics: &DashMap<Url, Vec<Diagnostic>>,
    is_active: bool
) -> Vec<Diagnostic> {
    let mut diagnostics = match document.doc_type {
        // Only the Assembly path has an expensive, skippable-when-inactive
        // real assemble - `build_analyzer`/`basic_analyzer`/`csl_analyzer`'s
        // own `analyze` are cheap regardless, so they don't need an
        // `is_active` variant.
        DocumentType::Assembly => asm_analyzer.analyze_for_activity(document, is_active),
        DocumentType::BuildFile => build_analyzer.analyze(document),
        DocumentType::Basic => basic_analyzer.analyze(document),
        DocumentType::CatartBasic => {
            let mut d = basic_analyzer.analyze(document);
            d.extend(basic_analyzer.catart_diagnostics(document));
            d
        },
        DocumentType::Csl => csl_analyzer.analyze(document),
        DocumentType::C => crate::c::analyze(document),
        DocumentType::Unknown => Vec::new()
    };

    // Escalate every WARNING to ERROR, per this document's own language
    // config (`common::config::*Config::warnings_as_errors`) - deliberately
    // centralized here rather than duplicated inside each `analyze()`, so
    // every language's own diagnostics code stays unaware of the escalation
    // policy. Not the same mechanism as `basm --Werror` (a hard build
    // failure) - this only changes how the editor displays the diagnostic.
    //
    // CSL has no `warnings_as_errors` setting: `cpclib_csl::CslError` only
    // ever produces ERROR-severity diagnostics (a parse failure), so there
    // is nothing to escalate.
    let warnings_as_errors = match document.doc_type {
        DocumentType::Assembly => asm_analyzer.config().warnings_as_errors,
        DocumentType::BuildFile => build_analyzer.config().warnings_as_errors,
        DocumentType::Basic | DocumentType::CatartBasic => {
            basic_analyzer.config().warnings_as_errors
        },
        DocumentType::Csl | DocumentType::C | DocumentType::Unknown => false
    };
    if warnings_as_errors {
        for d in &mut diagnostics {
            if d.severity == Some(DiagnosticSeverity::WARNING) {
                d.severity = Some(DiagnosticSeverity::ERROR);
            }
        }
    }

    relativize_diagnostic_messages(&mut diagnostics, workspace_roots);
    if let Some(build_errors) = build_error_diagnostics.get(&document.uri) {
        diagnostics.extend(build_errors.iter().cloned());
    }
    diagnostics
}

/// Keeps `CpcLspBackend::embedded_bndbuild_index` in sync with `document`'s
/// current content - see that field's own doc comment for why this is an
/// incremental update (reusing `parse_document`'s per-version cache) rather
/// than a fresh workspace-wide scan. A no-op for anything but
/// `DocumentType::Assembly`. Removes the entry entirely once a document's
/// last embedded block is edited away, rather than leaving a stale empty
/// (or now-wrong) target list behind.
fn update_embedded_bndbuild_index(
    asm_analyzer: &AssemblyAnalyzer,
    build_analyzer: &BuildFileAnalyzer,
    document: &Document,
    index: &DashMap<Url, Vec<String>>
) {
    if document.doc_type != DocumentType::Assembly {
        return;
    }
    let blocks = asm_analyzer.embedded_bndbuild_blocks(document);
    if blocks.is_empty() {
        index.remove(&document.uri);
        return;
    }
    let file_dir = document
        .uri
        .to_file_path()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let mut targets = Vec::new();
    for block in &blocks {
        targets.extend(
            build_analyzer.target_names_for_embedded_block(&block.yaml_text, file_dir.as_deref())
        );
    }
    index.insert(document.uri.clone(), targets);
}

/// Rewrites every absolute path under one of `workspace_roots` that appears
/// in `diagnostics`' messages to be relative to that root - e.g.
/// `/home/x/project/src/sna.asm:24:5` becomes `src/sna.asm:24:5` when
/// `/home/x/project` is a configured root. `AssemblerError`'s `Display`
/// (rendered via `codespan-reporting`, see `collect_asm_diagnostics`) embeds
/// the parser's `current_filename` - necessarily absolute, since that's what
/// `parse_source` hands it, built from the document's real on-disk path -
/// which is noisy in a workspace (and can be genuinely long for a
/// deeply-nested project). Only the message *text* is touched here; a
/// `Diagnostic`'s own `range` and the URI it's published under (what the
/// editor actually uses to place the squiggle and jump to it) are untouched;
/// this only affects what a human reads in the Problems panel/hover
/// tooltip. A no-op with no configured root, or when a message contains no
/// root's path at all (e.g. an error inside an `inner://` firmware asset).
fn relativize_diagnostic_messages(diagnostics: &mut [Diagnostic], workspace_roots: &[PathBuf]) {
    let prefixes: Vec<String> = workspace_roots
        .iter()
        .filter_map(|r| r.to_str())
        .map(|r| format!("{r}{}", std::path::MAIN_SEPARATOR))
        .collect();
    if prefixes.is_empty() {
        return;
    }
    for diag in diagnostics.iter_mut() {
        for prefix in &prefixes {
            if diag.message.contains(prefix.as_str()) {
                diag.message = diag.message.replace(prefix.as_str(), "");
            }
        }
    }
}

/// `CpcLspBackend::load_document`'s logic, taking the `documents` map
/// explicitly rather than `&self` - lets it (and the small helpers built on
/// it below) run inside a `tokio::task::spawn_blocking(move || ...)`
/// closure, which needs `'static` captures and so can't hold a `&self`
/// borrow tied to the handler's own non-`'static` lifetime.
fn load_document_from(documents: &DashMap<Url, Document>, uri: &Url) -> Option<Document> {
    if let Some(entry) = documents.get(uri) {
        return Some(entry.value().clone());
    }
    let path = uri.to_file_path().ok()?;
    let text = fs_err::read_to_string(&path).ok()?;
    Some(Document::new(uri.clone(), text, disk_file_version(&path)))
}

/// Look up `word` (case-sensitively, since basm labels are case-sensitive by
/// default - see `AssemblyAnalyzer::find_definition_in`'s own doc comment)
/// in the file at `path`, using the already-open in-memory document if
/// there is one. `documents`/`asm_analyzer` taken explicitly rather than
/// `&self` - see `load_document_from`'s doc comment for why (this runs
/// inside `goto_definition`'s `spawn_blocking` closure, and inside
/// `find_definition_via_workspace_scan`'s own parallel scan).
fn find_definition_at_path_with(
    documents: &DashMap<Url, Document>,
    asm_analyzer: &AssemblyAnalyzer,
    path: &std::path::Path,
    word: &str
) -> Option<Location> {
    let target_uri = Url::from_file_path(path).ok()?;
    let doc = load_document_from(documents, &target_uri)?;
    asm_analyzer.find_definition_in(&doc, word, asm_analyzer.config().case_sensitive)
}

/// `CpcLspBackend::rename_edits_at_path`'s logic, `documents`/`asm_analyzer`
/// taken explicitly - see `load_document_from`'s doc comment for why.
fn rename_edits_at_path_with(
    documents: &DashMap<Url, Document>,
    asm_analyzer: &AssemblyAnalyzer,
    path: &std::path::Path,
    target: &crate::basm::definition::RenameTarget,
    new_name: &str
) -> Option<(Url, Vec<TextEdit>)> {
    let target_uri = Url::from_file_path(path).ok()?;
    let doc = load_document_from(documents, &target_uri)?;
    let edits = asm_analyzer.rename_occurrences_in(&doc, target, new_name);
    (!edits.is_empty()).then_some((target_uri, edits))
}

/// `AssemblyAnalyzer::label_locations_in` at a single `path` (open document
/// if there is one, else read from disk) - the same "open doc, else disk"
/// shape as `rename_edits_at_path_with`, reused by
/// `CpcLspBackend::find_references_across_workspace` for both its include
/// list and its rayon-parallel workspace scan. Index-backed
/// (`basm::label_index`): a file touched by an earlier call, or kept warm by
/// its own edits via `spawn_deferred_analysis`, answers from cache instead
/// of being re-read and re-scanned from scratch.
fn references_at_path_with(
    documents: &DashMap<Url, Document>,
    asm_analyzer: &AssemblyAnalyzer,
    path: &std::path::Path,
    word: &str
) -> Vec<Location> {
    let Some(target_uri) = Url::from_file_path(path).ok()
    else {
        return Vec::new();
    };
    let Some(doc) = load_document_from(documents, &target_uri)
    else {
        return Vec::new();
    };
    asm_analyzer.label_locations_in(&doc, word)
}

/// Dispatch by `document.doc_type` to the matching analyzer, returning
/// `unknown_default` for `DocumentType::Unknown`. Shared by the handlers
/// whose per-arm bodies are all `self.X_analyzer.method(document, ...)`
/// with no other per-arm logic (`hover`, `prepare_rename`,
/// `document_symbol`, `semantic_tokens_full`). Most other doc_type
/// dispatches in this file have real per-arm differences (extra fallback
/// logic, differing argument counts, a different match key entirely) and
/// are deliberately not routed through this — forcing them through a
/// shared shape would obscure real behavioral differences rather than
/// remove genuine duplication.
fn dispatch_by_doc_type<T>(
    document: &Document,
    unknown_default: T,
    on_assembly: impl FnOnce(&Document) -> T,
    on_build_file: impl FnOnce(&Document) -> T,
    on_basic: impl FnOnce(&Document) -> T
) -> T {
    match document.doc_type {
        DocumentType::Assembly => on_assembly(document),
        DocumentType::BuildFile => on_build_file(document),
        DocumentType::Basic | DocumentType::CatartBasic => on_basic(document),
        // CSL has no hover/definition/rename support: its diagnostics,
        // completion, colours and "▶ Run in emulator" CodeLens are
        // handled separately, not through this generic dispatcher.
        DocumentType::Csl | DocumentType::C | DocumentType::Unknown => unknown_default
    }
}

/// Outcome of `remove_unused_parameter_across_workspace`: either every call
/// site was confidently found and safely rewritten (`Ready`, carrying the
/// complete multi-file edit), or something, somewhere, blocked the whole
/// operation (`Blocked`) - nothing is ever partially applied.
enum RemoveParameterOutcome {
    Blocked(Vec<crate::basm::remove_parameter::RemovalBlocker>),
    Ready(WorkspaceEdit)
}

/// Reports every blocker from a `RemoveParameterOutcome::Blocked` to the
/// client: one `file:line - reason` line per blocker (or `- reason` for a
/// workspace-wide one with no location) via `log_message` - detail suited
/// to the output channel, since there can be several - followed by a single
/// summary `show_message(ERROR, ...)` pointing the user at it. Mirrors
/// `cpclib.runRule`'s own established "stream detail via log_message,
/// summarize via show_message" shape.
async fn report_removal_blockers(
    client: &Client,
    owner_name: &str,
    blockers: &[crate::basm::remove_parameter::RemovalBlocker]
) {
    for blocker in blockers {
        let location = blocker.uri.as_ref().map(|uri| {
            uri.to_file_path()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| uri.to_string())
        });
        let line = match (location, blocker.line) {
            (Some(path), Some(l)) => format!("{path}:{l} - {}", blocker.reason),
            (Some(path), None) => format!("{path} - {}", blocker.reason),
            (None, _) => format!("- {}", blocker.reason)
        };
        client.log_message(MessageType::WARNING, line).await;
    }
    client
        .show_message(
            MessageType::ERROR,
            format!(
                "Couldn't safely remove the parameter from '{owner_name}': {} issue(s) found - \
                 see the output panel for details.",
                blockers.len()
            )
        )
        .await;
}

static PROGRESS_TOKEN_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Starts a `WorkDoneProgress` bar on the client for a build titled `title`,
/// returning the channel to feed [`crate::bndbuild::command::ProgressUpdate`]s
/// into and the task translating them into `Begin`/`Report`/`End`
/// notifications. Dropping the sender (done automatically once the
/// `spawn_blocking` build closure that owns it returns) ends the task; the
/// caller should `.await` the returned handle afterward so the `End`
/// notification is sent before moving on.
///
/// Best-effort: if the client doesn't support `window/workDoneProgress/
/// create` (or refuses it), the returned channel is still valid to send
/// into — `run_rule`/`run_embedded_rule` don't need to know either way — but
/// the consumer task drains and discards updates without notifying, so no
/// build failure results from a client that lacks progress-bar support.
fn start_build_progress(
    client: &Client,
    title: String
) -> (
    tokio::sync::mpsc::UnboundedSender<crate::bndbuild::command::ProgressUpdate>,
    tokio::task::JoinHandle<()>
) {
    let token =
        NumberOrString::Number(PROGRESS_TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed) as i32);
    start_build_progress_with_token(client, title, token, true)
}

/// [`start_build_progress`], but for a token the *client* generated and is
/// already listening on (`client_owns_token = true`) rather than one this
/// server must ask the client to create.
///
/// Why this exists at all: `vscode-languageclient`'s own handling of a
/// server-initiated `window/workDoneProgress/create` renders as - its own
/// source comment says so verbatim - "a silent window progress with a
/// hidden notification" (`ProgressLocation.Window`, a barely-visible
/// status-bar sliver, not the prominent bottom-right toast
/// `ProgressLocation.Notification` gives). There is no client option to
/// change that default. The fix used throughout the LSP ecosystem (and
/// here) is for the *client* to generate the token itself, wrap the
/// triggering command in its own `vscode.window.withProgress({location:
/// Notification})`, and listen via `client.onProgress` directly - bypassing
/// the library's own silent handler entirely, since that only ever fires in
/// response to a `workDoneProgress/create` *request*, which this path never
/// sends. `cpclib.runAssembly`'s handler passes its client-supplied token
/// here for exactly this reason (see `cpclib-vscode/src/debug/register.ts`).
fn start_build_progress_with_token(
    client: &Client,
    title: String,
    token: NumberOrString,
    client_owns_token: bool
) -> (
    tokio::sync::mpsc::UnboundedSender<crate::bndbuild::command::ProgressUpdate>,
    tokio::task::JoinHandle<()>
) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let client = client.clone();
    let task = tokio::spawn(async move {
        let supported = if client_owns_token {
            // The client is already listening on this exact token (it
            // generated it and registered its own `onProgress` handler
            // before invoking the command that led here) - asking it to
            // "create" what it already owns would be redundant at best and,
            // per the LSP spec, `workDoneProgress/create` is specifically
            // for a token the *server* mints, not one the client handed it.
            true
        }
        else {
            // `tower_lsp::Client::send_request` awaits the client's response
            // with no timeout of its own - if the client never answers this
            // particular request (for whatever reason), this would otherwise
            // hang forever rather than falling back.
            let create_result = tokio::time::timeout(
                Duration::from_secs(5),
                client.send_request::<request::WorkDoneProgressCreate>(
                    WorkDoneProgressCreateParams {
                        token: token.clone()
                    }
                )
            )
            .await;
            matches!(create_result, Ok(Ok(())))
        };

        if !supported {
            while rx.recv().await.is_some() {}
            return;
        }

        client
            .send_notification::<notification::Progress>(ProgressParams {
                token: token.clone(),
                value: ProgressParamsValue::WorkDone(WorkDoneProgress::Begin(
                    WorkDoneProgressBegin {
                        title,
                        cancellable: Some(false),
                        message: None,
                        percentage: Some(0)
                    }
                ))
            })
            .await;

        // Real projects produce far more updates than any UI needs: a
        // ~38s build of birthtro (a real, sizeable demo) generated over
        // 1.4 million `ProgressUpdate`s, almost all `PassProgress` -
        // basm's own inner loop reports every 64-token chunk it visits,
        // across every one of the (unknowable in advance) passes it takes
        // to stabilize addresses. Forwarding each one as its own
        // `$/progress` notification would flood the client for no visible
        // benefit - VS Code's own progress UI doesn't redraw anywhere near
        // that fast. Every update still updates `state` (so the message/
        // percentage sent once the throttle allows it is never stale), but
        // only a `Rule` transition (rare - one per rule in the build) or a
        // window's worth of time elapsed actually triggers a send.
        const PROGRESS_THROTTLE: Duration = Duration::from_millis(200);

        let mut state = crate::bndbuild::command::ProgressState::new();
        let mut last_sent = tokio::time::Instant::now() - PROGRESS_THROTTLE;
        let mut received = 0u64;
        let mut sent = 0u64;
        while let Some(update) = rx.recv().await {
            received += 1;
            // A rule or task starting is a rare, meaningful transition -
            // always sent immediately rather than held for the throttle
            // window, unlike the flood of basm-internal phase events.
            let is_rule_transition = matches!(
                update,
                crate::bndbuild::command::ProgressUpdate::Rule { .. }
                    | crate::bndbuild::command::ProgressUpdate::Task { .. }
            );
            let (message, percentage) = state.apply(update);

            let now = tokio::time::Instant::now();
            if !is_rule_transition && now.duration_since(last_sent) < PROGRESS_THROTTLE {
                continue;
            }
            last_sent = now;
            sent += 1;

            client
                .send_notification::<notification::Progress>(ProgressParams {
                    token: token.clone(),
                    value: ProgressParamsValue::WorkDone(WorkDoneProgress::Report(
                        WorkDoneProgressReport {
                            cancellable: Some(false),
                            message: Some(message),
                            percentage
                        }
                    ))
                })
                .await;
        }

        client
            .log_message(
                MessageType::INFO,
                format!(
                    "[progress] token {token:?} done: received {received} update(s), sent \
                     {sent} report notification(s)"
                )
            )
            .await;

        client
            .send_notification::<notification::Progress>(ProgressParams {
                token,
                value: ProgressParamsValue::WorkDone(WorkDoneProgress::End(WorkDoneProgressEnd {
                    message: None
                }))
            })
            .await;
    });
    (tx, task)
}

/// `None` when `changes` is empty (nothing to rename — the client should
/// see "no changes" rather than an edit touching zero files).
fn non_empty_workspace_edit(
    changes: std::collections::HashMap<Url, Vec<TextEdit>>
) -> Option<WorkspaceEdit> {
    if changes.is_empty() {
        None
    }
    else {
        Some(WorkspaceEdit {
            changes: Some(changes),
            ..Default::default()
        })
    }
}

/// A version for a not-open-in-the-editor document, derived from the
/// file's own mtime rather than a fixed `0` - `parse_document`'s cache is
/// keyed on `(uri, version)`, and a fixed version would serve a stale
/// cached parse forever for a file that changes on disk without ever being
/// opened in the editor (no `didClose` ever fires to `evict()` it).
/// Truncating a Unix timestamp to `i32` wraps every ~136 years - harmless
/// here, since all that matters is "did this differ from the last read",
/// not an accurate absolute time. Falls back to 0 (the previous fixed
/// behavior) if the mtime can't be read.
pub(crate) fn disk_file_version(path: &std::path::Path) -> i32 {
    fs_err::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i32)
        .unwrap_or(0)
}

/// Every command this server advertises in its `executeCommandProvider`
/// capability.
///
/// A named list rather than an inline `vec!` because it is also the thing a
/// VS Code extension must **not** re-register: `vscode-languageclient`
/// auto-registers a bridge command for each of these, and a second
/// `registerCommand` with the same id throws "command already exists" and
/// aborts the client start - which the user sees as "Client is not running"
/// on the next command they invoke, with no hint of the real cause. See
/// `no_advertised_command_is_also_registered_by_the_vscode_extension`.
pub(crate) const EXECUTE_COMMANDS: &[&str] = &[
    "cpclib.getTargets",
    "cpclib.getTargetsForFile",
    "cpclib.getEmbeddedBndbuildFiles",
    "cpclib.selectRange",
    "cpclib.runRule",
    "cpclib.runTask",
    "cpclib.runBasic",
    "cpclib.runCsl",
    "cpclib.runAssembly",
    "cpclib.resolveEntry",
    "cpclib.cycleCountForSelection",
    "cpclib.stabilizeEdits",
    "cpclib.registersAtPosition",
    "cpclib.fileRegions",
    "cpclib.removeUnusedParameter",
    crate::basm::peephole::FIX_ALL_COMMAND,
    crate::basm::peephole::ANALYZE_COMMAND,
    crate::basm::peephole::CLEAR_COMMAND,
    "cpclib.assembleFile",
    "cpclib.breakpointEdit",
    "cpclib.breakpointLines",
    "cpclib.breakpointDirectives",
    "cpclib.getDebuggableRules",
    "cpclib.musicPlay",
    "cpclib.musicBuildDsk",
    "cpclib.musicSidInfo",
    "cpclib.musicCompare",
    "cpclib.setActiveDocument",
    "cpclib.findUnreferencedLabels"
];

#[tower_lsp::async_trait]
impl LanguageServer for CpcLspBackend {
    async fn initialize(&self, params: InitializeParams) -> Result<InitializeResult> {
        tracing::info!("Initializing cpclib-lsp server");
        tracing::info!("Client capabilities: {:?}", params.capabilities);

        // Record the workspace root(s) for the eager cross-file
        // goto-definition fallback. `workspaceFolders` is the modern,
        // possibly-multi-root source; `rootUri` is the deprecated
        // single-root predecessor some clients still send instead.
        let mut roots: Vec<PathBuf> = params
            .workspace_folders
            .iter()
            .flatten()
            .filter_map(|f| f.uri.to_file_path().ok())
            .collect();
        if roots.is_empty() {
            #[allow(deprecated)]
            let root_uri = params.root_uri.as_ref();
            if let Some(path) = root_uri.and_then(|u| u.to_file_path().ok()) {
                roots.push(path);
            }
        }
        // Load `cpclib-lsp.toml` (see `common::config`) now that the
        // workspace root is known - once for the server's whole lifetime,
        // no live-reload (matches every other cpclib-vscode setting, which
        // already requires a window reload/restart to take effect).
        // `Client::show_message` uses the *unchecked* notification path
        // (fires regardless of `State::Initialized`, already relied on
        // elsewhere in this codebase for `log_message`/`show_message`), so
        // it's safe to call this early, before the handshake completes.
        let loaded_config = crate::common::config::load_config(roots.first().map(|p| p.as_path()));
        if let Some(err) = &loaded_config.error {
            self.client
                .show_message(
                    MessageType::ERROR,
                    format!("cpclib-lsp: {err} — using default configuration")
                )
                .await;
        }
        self.asm_analyzer.set_config(loaded_config.config.asm);
        self.basic_analyzer.set_config(loaded_config.config.basic);
        self.build_analyzer
            .set_config(loaded_config.config.bndbuild);
        self.csl_analyzer.set_config(loaded_config.config.csl);

        *self
            .workspace_roots
            .write()
            .unwrap_or_else(|e| e.into_inner()) = roots;

        Ok(InitializeResult {
            capabilities: ServerCapabilities {
                text_document_sync: Some(TextDocumentSyncCapability::Options(
                    TextDocumentSyncOptions {
                        open_close: Some(true),
                        change: Some(TextDocumentSyncKind::INCREMENTAL),
                        will_save: None,
                        will_save_wait_until: None,
                        save: Some(TextDocumentSyncSaveOptions::SaveOptions(SaveOptions {
                            include_text: Some(false)
                        }))
                    }
                )),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                completion_provider: Some(CompletionOptions {
                    resolve_provider: Some(false),
                    trigger_characters: Some(vec![
                        ".".to_string(),
                        ":".to_string(),
                        "#".to_string(),
                        "%".to_string(),
                        "$".to_string(),
                        "{".to_string(),
                    ]),
                    work_done_progress_options: WorkDoneProgressOptions::default(),
                    all_commit_characters: None,
                    completion_item: None
                }),
                code_lens_provider: Some(CodeLensOptions {
                    resolve_provider: Some(false)
                }),
                execute_command_provider: Some(ExecuteCommandOptions {
                    commands: EXECUTE_COMMANDS.iter().map(|c| c.to_string()).collect(),
                    work_done_progress_options: WorkDoneProgressOptions::default()
                }),
                document_formatting_provider: Some(OneOf::Left(true)),
                document_on_type_formatting_provider: Some(DocumentOnTypeFormattingOptions {
                    first_trigger_character: "\n".to_string(),
                    more_trigger_character: None
                }),
                definition_provider: Some(OneOf::Left(true)),
                references_provider: Some(OneOf::Left(true)),
                document_highlight_provider: Some(OneOf::Left(true)),
                document_symbol_provider: Some(OneOf::Left(true)),
                inlay_hint_provider: Some(OneOf::Left(true)),
                workspace_symbol_provider: Some(OneOf::Left(true)),
                code_action_provider: Some(CodeActionProviderCapability::Options(
                    CodeActionOptions {
                        code_action_kinds: Some(vec![
                            CodeActionKind::REFACTOR_REWRITE,
                            CodeActionKind::REFACTOR_EXTRACT,
                            CodeActionKind::QUICKFIX,
                            CodeActionKind::EMPTY,
                        ]),
                        work_done_progress_options: Default::default(),
                        resolve_provider: Some(false)
                    }
                )),
                semantic_tokens_provider: Some(
                    SemanticTokensServerCapabilities::SemanticTokensOptions(
                        SemanticTokensOptions {
                            work_done_progress_options: WorkDoneProgressOptions::default(),
                            legend: crate::basm::semantic_tokens_legend(),
                            range: Some(false),
                            full: Some(SemanticTokensFullOptions::Bool(true))
                        }
                    )
                ),
                color_provider: Some(ColorProviderCapability::Simple(true)),
                rename_provider: Some(OneOf::Right(RenameOptions {
                    prepare_provider: Some(true),
                    work_done_progress_options: Default::default()
                })),
                call_hierarchy_provider: Some(CallHierarchyServerCapability::Simple(true)),
                ..Default::default()
            },
            server_info: Some(ServerInfo {
                name: "cpclib-lsp".to_string(),
                version: Some(env!("CARGO_PKG_VERSION").to_string())
            })
        })
    }

    async fn initialized(&self, _: InitializedParams) {
        tracing::info!("Server initialized");
        self.client
            .log_message(MessageType::INFO, "cpclib-lsp server initialized")
            .await;
    }

    async fn shutdown(&self) -> Result<()> {
        tracing::info!("Server shutting down");
        Ok(())
    }

    /// Inserts the document immediately (needed right away by hover/
    /// completion/etc., same as `did_change`), then defers analysis to
    /// `spawn_deferred_analysis` - see its own doc comment for why this
    /// must never be awaited inline here.
    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        tracing::info!("Document opened: {}", params.text_document.uri);

        let document = Document::new_with_language(
            params.text_document.uri.clone(),
            params.text_document.text,
            params.text_document.version,
            Some(params.text_document.language_id.as_str())
        );
        let uri = params.text_document.uri;
        let version = document.version;
        self.documents.insert(uri.clone(), document);
        self.pending_versions.insert(uri.clone(), version);
        self.spawn_deferred_analysis(uri, version, Duration::ZERO);
    }

    /// Applies the edit immediately (needed right away by hover/completion/
    /// etc.), but defers the actual re-analysis + diagnostics publish (via
    /// `spawn_deferred_analysis`) by `DID_CHANGE_DEBOUNCE` - a rapid burst of
    /// keystrokes would otherwise re-run full analysis on every single one.
    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        tracing::info!("Document changed: {}", params.text_document.uri);

        let uri = params.text_document.uri;
        let version = params.text_document.version;

        if let Some(mut entry) = self.documents.get_mut(&uri) {
            for change in params.content_changes {
                entry.apply_change(&change, version);
            }
        }
        else {
            return;
        }

        self.pending_versions.insert(uri.clone(), version);
        self.spawn_deferred_analysis(uri, version, DID_CHANGE_DEBOUNCE);
    }

    /// Same reason `did_open` no longer awaits its own analysis inline:
    /// saving a project's entry file is exactly the case that can mean a
    /// real, full assemble, and doing that on the request-handling task
    /// made every other feature look frozen for however long it took.
    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        tracing::info!("Document saved: {}", params.text_document.uri);

        let Some(entry) = self.documents.get(&params.text_document.uri)
        else {
            return;
        };
        let version = entry.value().version;
        drop(entry);
        let uri = params.text_document.uri;

        self.pending_versions.insert(uri.clone(), version);
        self.spawn_deferred_analysis(uri, version, Duration::ZERO);
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        tracing::info!("Document closed: {}", params.text_document.uri);
        self.documents.remove(&params.text_document.uri);
        self.pending_versions.remove(&params.text_document.uri);
        self.basic_analyzer.evict(&params.text_document.uri);
        self.asm_analyzer.evict(&params.text_document.uri);
        self.build_analyzer.evict(&params.text_document.uri);
        self.csl_analyzer.evict(&params.text_document.uri);
        self.last_semantic_tokens.remove(&params.text_document.uri);
        self.last_document_symbols.remove(&params.text_document.uri);
        self.last_code_lens.remove(&params.text_document.uri);
    }

    async fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;

        tracing::debug!("Hover request at {}:{}", uri, position.line);

        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };
        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let build_analyzer = Arc::clone(&self.build_analyzer);
        let basic_analyzer = Arc::clone(&self.basic_analyzer);

        // Same class of bug already fixed for `spawn_deferred_analysis`/
        // `semantic_tokens_full`: on a macro/struct/FUNCTION call, hover
        // reaches `dry_run_env_cached` - a real, potentially multi-pass
        // assemble - on every cache miss, which happens on every edit or
        // included-file change. Hover fires on essentially every mouse
        // movement over such a call, far more often than either
        // already-fixed handler, so leaving this inline risked stalling the
        // whole server (including reading the next message off stdin) far
        // more often too.
        let start = std::time::Instant::now();
        let hover = match tokio::task::spawn_blocking(move || {
            dispatch_by_doc_type(
                &document,
                None,
                |doc| asm_analyzer.hover(doc, position),
                |doc| build_analyzer.hover(doc, position),
                |doc| basic_analyzer.hover(doc, position)
            )
        })
        .await
        {
            Ok(hover) => hover,
            Err(_join_error) => return Ok(None)
        };
        tracing::debug!("Hover request for {} took {:?}", uri, start.elapsed());

        Ok(hover)
    }

    async fn completion(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;

        tracing::debug!("Completion request at {}:{}", uri, position.line);

        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };

        // Labels from the other open assembly files are offered too.
        let others: Vec<Document> = if document.doc_type == DocumentType::Assembly {
            self.documents
                .iter()
                .filter(|e| *e.key() != uri && e.value().doc_type == DocumentType::Assembly)
                .map(|e| e.value().clone())
                .collect()
        }
        else {
            Vec::new()
        };

        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let build_analyzer = Arc::clone(&self.build_analyzer);
        let basic_analyzer = Arc::clone(&self.basic_analyzer);
        let csl_analyzer = Arc::clone(&self.csl_analyzer);

        // Same class of bug already fixed for `hover`/`semantic_tokens_full`:
        // the assembly path's symbol collection reads `INCLUDE`d files from
        // disk (`collect_symbols_from_includes`) on essentially every
        // completion request in a file with includes - common, since most
        // basm sources include a shared routines/constants header. Cheap on
        // an OS-cached local file, but inconsistent with every other handler
        // in this file doing its blocking work off the async runtime's own
        // worker threads (which also run the stdin-read loop).
        let start = std::time::Instant::now();
        let completions = match tokio::task::spawn_blocking(move || {
            match document.doc_type {
                DocumentType::Assembly => {
                    asm_analyzer.completion_with_documents(&document, position, &others)
                },
                DocumentType::BuildFile => build_analyzer.completion(&document, position),
                DocumentType::Basic => basic_analyzer.completion(&document, position),
                DocumentType::CatartBasic => basic_analyzer.catart_completion(&document, position),
                DocumentType::Csl => csl_analyzer.completion(&document, position),
                DocumentType::C | DocumentType::Unknown => Vec::new()
            }
        })
        .await
        {
            Ok(completions) => completions,
            Err(_join_error) => return Ok(None)
        };
        tracing::debug!("Completion request for {} took {:?}", uri, start.elapsed());

        if !completions.is_empty() {
            Ok(Some(CompletionResponse::Array(completions)))
        }
        else {
            Ok(None)
        }
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams
    ) -> Result<Option<GotoDefinitionResponse>> {
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;

        tracing::debug!("Goto definition request at {}:{}", uri, position.line);

        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };
        let doc_type = document.doc_type;

        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let build_analyzer = Arc::clone(&self.build_analyzer);
        let basic_analyzer = Arc::clone(&self.basic_analyzer);
        let documents = Arc::clone(&self.documents);
        let uri_for_blocking = uri.clone();

        // Same class of bug already fixed for `hover`/`semantic_tokens_full`/
        // `document_symbol`/`code_lens`: the primary-document lookup, the
        // scan across every other already-open Assembly document, and the
        // current document's own direct `INCLUDE`s each reach
        // `parse_document` at an exact version (~100-350ms uncached on a
        // real large file) - looping over every open document compounds
        // that further. All of it now runs inside one `spawn_blocking`
        // closure; only the genuinely last-resort, already-`spawn_blocking`-
        // wrapped full workspace scan (`find_definition_via_workspace_scan`)
        // stays outside, awaited afterward.
        enum Outcome {
            Found(Location),
            SearchWorkspace(Vec<String>),
            NotFound
        }
        let outcome = match tokio::task::spawn_blocking(move || {
            // Try the primary document first.
            let location = match doc_type {
                DocumentType::Assembly => asm_analyzer.goto_definition(&document, position),
                DocumentType::BuildFile => build_analyzer.goto_definition(&document, position),
                DocumentType::Basic | DocumentType::CatartBasic => {
                    basic_analyzer.goto_definition(&document, position)
                },
                DocumentType::Csl | DocumentType::C | DocumentType::Unknown => None
            };
            if let Some(loc) = location {
                return Outcome::Found(loc);
            }
            if doc_type != DocumentType::Assembly {
                return Outcome::NotFound;
            }

            // If the symbol was not defined locally, search all other open
            // Assembly documents (cross-file navigation). Kept as-typed
            // (not uppercased) - basm labels are case-sensitive by default,
            // and every cross-file lookup below now compares
            // case-sensitively too (see `AssemblyAnalyzer::find_definition_in`'s
            // own doc comment).
            let Some(word) = asm_analyzer.word_at_position(&document, position)
            else {
                return Outcome::NotFound;
            };
            let document_text = document.text();

            // In a module, `pen` can be its own `gfx.pen`: the nearest first.
            let names = asm_analyzer.names_at(&document, position, &word);
            for name in &names {
                for other in documents.iter() {
                    if *other.key() == uri_for_blocking {
                        continue;
                    }
                    if other.value().doc_type != DocumentType::Assembly {
                        continue;
                    }
                    if let Some(loc) = asm_analyzer.find_definition_in(
                        other.value(),
                        name,
                        asm_analyzer.config().case_sensitive
                    ) {
                        return Outcome::Found(loc);
                    }
                }

                // Not found among already-open documents either: the symbol is
                // presumably defined in a file the editor was never told to
                // open. Eagerly try this document's own `INCLUDE`s before
                // falling back to the (more expensive, so kept outside this
                // closure) full workspace scan.
                for filename in crate::basm::definition::extract_include_filenames(&document_text) {
                    let Some(path) =
                        crate::basm::definition::resolve_include_path(&filename, &uri_for_blocking)
                    else {
                        continue;
                    };
                    if let Some(loc) =
                        find_definition_at_path_with(&documents, &asm_analyzer, &path, name)
                    {
                        return Outcome::Found(loc);
                    }
                }
            }

            Outcome::SearchWorkspace(names)
        })
        .await
        {
            Ok(outcome) => outcome,
            Err(_join_error) => return Ok(None)
        };

        match outcome {
            Outcome::Found(loc) => Ok(Some(GotoDefinitionResponse::Scalar(loc))),
            Outcome::NotFound => Ok(None),
            Outcome::SearchWorkspace(names) => {
                // Real-world sources are made of many files, most of which
                // are never individually opened - without this,
                // goto-definition would only ever work by accident.
                for name in &names {
                    if let Some(loc) = self.find_definition_via_workspace_scan(&uri, name).await {
                        return Ok(Some(GotoDefinitionResponse::Scalar(loc)));
                    }
                }
                Ok(self
                    .find_definition_in_program(&uri, names)
                    .await
                    .map(GotoDefinitionResponse::Scalar))
            }
        }
    }

    async fn references(&self, params: ReferenceParams) -> Result<Option<Vec<Location>>> {
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;

        tracing::debug!("References request at {}:{}", uri, position.line);

        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };
        let doc_type = document.doc_type;

        if doc_type != DocumentType::Assembly {
            let build_analyzer = Arc::clone(&self.build_analyzer);
            let basic_analyzer = Arc::clone(&self.basic_analyzer);
            // Same class of bug already fixed for `hover`/`document_symbol`/
            // etc: `find_references` reaches `parse_document` at the exact
            // version.
            let references = match tokio::task::spawn_blocking(move || {
                match doc_type {
                    DocumentType::BuildFile => build_analyzer.find_references(&document, position),
                    DocumentType::Basic | DocumentType::CatartBasic => {
                        basic_analyzer.find_references(&document, position)
                    },
                    _ => Vec::new()
                }
            })
            .await
            {
                Ok(references) => references,
                Err(_join_error) => return Ok(None)
            };
            return if references.is_empty() {
                Ok(None)
            }
            else {
                Ok(Some(references))
            };
        }

        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        // Assembly: workspace-wide, mirroring rename's own three-source
        // discovery (current document, its direct INCLUDEs, every other
        // `.asm` file under the workspace root) instead of only the
        // documents the editor happens to have open. The current
        // document's own part - `word_at_position`/`canonicalize_label_query`/
        // `label_locations_in`, each reaching `parse_document` at the exact
        // version - runs inside `spawn_blocking`, same reasoning as
        // `goto_definition`. `find_references_across_workspace` (the other
        // files) is already `spawn_blocking`-wrapped internally.
        let outcome = match tokio::task::spawn_blocking(move || {
            let word = asm_analyzer.word_at_position(&document, position)?;
            // A bare local (`.foo`) is re-keyed to its canonical, owner-
            // qualified form here - the same form every occurrence of it is
            // already bucketed under in the label index (see
            // `basm::label_index`'s own module doc comment) - so the
            // lookups below actually find it instead of missing under its
            // own now-non-canonical bare text.
            let word = asm_analyzer.canonicalize_label_query(&document, position, &word);
            let document_text = document.text();
            let refs = asm_analyzer.label_locations_in(&document, &word);
            Some((word, document_text, refs))
        })
        .await
        {
            Ok(outcome) => outcome,
            Err(_join_error) => return Ok(None)
        };
        let Some((word, document_text, mut all_refs)) = outcome
        else {
            return Ok(None);
        };

        all_refs.extend(
            self.find_references_across_workspace(&uri, &document_text, &word)
                .await
        );

        if all_refs.is_empty() {
            Ok(None)
        }
        else {
            Ok(Some(all_refs))
        }
    }

    async fn document_highlight(
        &self,
        params: DocumentHighlightParams
    ) -> Result<Option<Vec<DocumentHighlight>>> {
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;

        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };
        // Assembly-only, like the peephole/reference-lens features - no
        // other document type here has a stack-discipline concept to
        // highlight.
        if document.doc_type != DocumentType::Assembly
            || !self.asm_analyzer.config().push_pop_matching
        {
            return Ok(None);
        }

        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        // Same class of bug already fixed for `hover`/`semantic_tokens_full`/
        // `document_symbol`/`code_lens`: `push_pop_highlights` reaches
        // `parse_document` at the document's exact version, same cost as
        // those (~100-350ms uncached on a real large file). Fires on
        // essentially every cursor move, not just edits, so - unlike
        // `goto_definition`/`rename`/etc, which are deliberate, one-shot
        // user actions - this one can realistically land mid-burst too.
        let highlights = match tokio::task::spawn_blocking(move || {
            asm_analyzer.push_pop_highlights(&document, position)
        })
        .await
        {
            Ok(highlights) => highlights,
            Err(_join_error) => return Ok(None)
        };
        if highlights.is_empty() {
            Ok(None)
        }
        else {
            Ok(Some(highlights))
        }
    }

    async fn prepare_rename(
        &self,
        params: TextDocumentPositionParams
    ) -> Result<Option<PrepareRenameResponse>> {
        let uri = params.text_document.uri;
        let position = params.position;

        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };

        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let build_analyzer = Arc::clone(&self.build_analyzer);
        let basic_analyzer = Arc::clone(&self.basic_analyzer);
        // Same class of bug already fixed for `hover`/`document_symbol`/etc:
        // each `prepare_rename` reaches `parse_document` at the document's
        // exact version.
        let range = match tokio::task::spawn_blocking(move || {
            dispatch_by_doc_type(
                &document,
                None,
                |doc| asm_analyzer.prepare_rename(doc, position),
                |doc| build_analyzer.prepare_rename(doc, position),
                |doc| basic_analyzer.prepare_rename(doc, position)
            )
        })
        .await
        {
            Ok(range) => range,
            Err(_join_error) => return Ok(None)
        };

        Ok(range.map(PrepareRenameResponse::Range))
    }

    async fn rename(&self, params: RenameParams) -> Result<Option<WorkspaceEdit>> {
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        let new_name = params.new_name;

        tracing::debug!(
            "Rename request at {}:{} to '{}'",
            uri,
            position.line,
            new_name
        );

        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };

        match document.doc_type {
            DocumentType::Basic | DocumentType::CatartBasic => {
                let basic_analyzer = Arc::clone(&self.basic_analyzer);
                let new_name_owned = new_name.clone();
                match tokio::task::spawn_blocking(move || {
                    basic_analyzer.rename(&document, position, &new_name_owned)
                })
                .await
                {
                    Ok(edit) => Ok(edit),
                    Err(_join_error) => Ok(None)
                }
            },

            DocumentType::BuildFile => {
                let document_text = document.text();
                let build_analyzer = Arc::clone(&self.build_analyzer);
                let new_name_owned = new_name.clone();
                // Only the local, current-document edit reaches
                // `parse_document` at the exact version, so only that part
                // is worth moving off the async pool here -
                // `rename_jinja_variable_across_workspace` below reads a
                // cached include graph plus a handful of already-transitive
                // files, a different (and, per that cache, usually cheap)
                // cost profile from the basm reparse this whole fix exists
                // for.
                let mut changes: std::collections::HashMap<Url, Vec<TextEdit>> =
                    std::collections::HashMap::new();
                let local_edit = match tokio::task::spawn_blocking(move || {
                    build_analyzer.rename(&document, position, &new_name_owned)
                })
                .await
                {
                    Ok(edit) => edit,
                    Err(_join_error) => return Ok(None)
                };
                if let Some(edit) = local_edit
                    && let Some(local_changes) = edit.changes
                {
                    changes.extend(local_changes);
                }
                if !changes.is_empty() {
                    self.rename_jinja_variable_across_workspace(
                        &uri,
                        &document_text,
                        position,
                        &new_name,
                        &mut changes
                    );
                }
                Ok(non_empty_workspace_edit(changes))
            },

            DocumentType::Assembly => {
                let asm_analyzer = Arc::clone(&self.asm_analyzer);
                let new_name_owned = new_name.clone();
                let uri_owned = uri.clone();
                let document_text = document.text();
                // Same class of bug already fixed for `goto_definition`/
                // `references`: `resolve_rename_target`/`rename_occurrences_in`/
                // `rename` each reach `parse_document` at the document's
                // exact version. `rename_label_across_workspace` (the other
                // files) is already `spawn_blocking`-wrapped internally, so
                // it stays outside, awaited afterward.
                enum Outcome {
                    SingleFile(Option<WorkspaceEdit>),
                    Workspace {
                        target: crate::basm::definition::RenameTarget,
                        changes: std::collections::HashMap<Url, Vec<TextEdit>>
                    }
                }
                let outcome = match tokio::task::spawn_blocking(move || {
                    // Determine whether this is workspace-wide (a `Global`
                    // label) — if not (a `Local`/`Qualified` label, or the
                    // cursor is inside a `LOCOMOTIVE` block), the
                    // single-file result from `asm_analyzer.rename` is
                    // already complete.
                    let target = asm_analyzer.resolve_rename_target(&document, position);
                    let Some(target @ crate::basm::definition::RenameTarget::Global(_)) = target
                    else {
                        return Outcome::SingleFile(asm_analyzer.rename(
                            &document,
                            position,
                            &new_name_owned
                        ));
                    };

                    let mut changes: std::collections::HashMap<Url, Vec<TextEdit>> =
                        std::collections::HashMap::new();
                    let current_edits =
                        asm_analyzer.rename_occurrences_in(&document, &target, &new_name_owned);
                    if !current_edits.is_empty() {
                        changes.insert(uri_owned, current_edits);
                    }
                    Outcome::Workspace { target, changes }
                })
                .await
                {
                    Ok(outcome) => outcome,
                    Err(_join_error) => return Ok(None)
                };

                match outcome {
                    Outcome::SingleFile(edit) => Ok(edit),
                    Outcome::Workspace {
                        target,
                        mut changes
                    } => {
                        self.rename_label_across_workspace(
                            &uri,
                            &document_text,
                            &target,
                            &new_name,
                            &mut changes
                        )
                        .await;

                        Ok(non_empty_workspace_edit(changes))
                    }
                }
            },

            DocumentType::Csl | DocumentType::C | DocumentType::Unknown => Ok(None)
        }
    }

    async fn prepare_call_hierarchy(
        &self,
        params: CallHierarchyPrepareParams
    ) -> Result<Option<Vec<CallHierarchyItem>>> {
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;

        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };
        let doc_type = document.doc_type;

        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let build_analyzer = Arc::clone(&self.build_analyzer);
        let basic_analyzer = Arc::clone(&self.basic_analyzer);
        let document_for_blocking = document.clone();
        // Same class of bug already fixed for `hover`/`document_symbol`/etc:
        // each `prepare_call_hierarchy` reaches `parse_document` at the
        // document's exact version. `bndbuild_cross_file_prepare` (the
        // cross-file bndbuild fallback below) stays outside - it needs
        // `&self` and reads a cached include graph plus a handful of
        // already-transitive files, a different (and, per that cache,
        // usually cheap) cost profile from the basm reparse this fix exists
        // for.
        let item = match tokio::task::spawn_blocking(move || {
            match doc_type {
                DocumentType::Assembly => {
                    asm_analyzer.prepare_call_hierarchy(&document_for_blocking, position)
                },
                DocumentType::Basic | DocumentType::CatartBasic => {
                    basic_analyzer.prepare_call_hierarchy(&document_for_blocking, position)
                },
                DocumentType::BuildFile => {
                    build_analyzer.prepare_call_hierarchy(&document_for_blocking, position)
                },
                DocumentType::Csl | DocumentType::C | DocumentType::Unknown => None
            }
        })
        .await
        {
            Ok(item) => item,
            Err(_join_error) => return Ok(None)
        };

        let item = if item.is_none() && doc_type == DocumentType::BuildFile {
            self.bndbuild_cross_file_prepare(&document, &uri, position)
        }
        else {
            item
        };

        Ok(item.map(|i| vec![i]))
    }

    async fn incoming_calls(
        &self,
        params: CallHierarchyIncomingCallsParams
    ) -> Result<Option<Vec<CallHierarchyIncomingCall>>> {
        let item = params.item;
        let Some(data) = item.data.as_ref().and_then(CallHierarchyData::from_json)
        else {
            return Ok(None);
        };
        let Some((doc_type, document)) = self.document_for_call_hierarchy_item(&item.uri, &data)
        else {
            return Ok(None);
        };

        // The Assembly/Basic arms below each reach `parse_document` at the
        // document's exact version (the `AsmLabel` one does so once per
        // open Assembly document, the worst case among every handler fixed
        // this session) - same class of bug already fixed for `hover`/
        // `goto_definition`/etc, so each is individually moved onto
        // `spawn_blocking`. The BuildFile-doc-type arms further down stay
        // synchronous: they need `&self` for `bndbuild_incoming_candidate_docs`
        // (a cached include graph plus a handful of already-transitive
        // files - a different, usually-cheap cost profile from the basm
        // reparse this fix exists for), and converting them would mean
        // duplicating that helper as a free function for uncertain benefit.
        let calls = match (doc_type, data) {
            (DocumentType::Assembly, CallHierarchyData::AsmLabel { name }) => {
                let name_upper = name.to_uppercase();
                let documents = Arc::clone(&self.documents);
                let asm_analyzer = Arc::clone(&self.asm_analyzer);
                tokio::task::spawn_blocking(move || {
                    let mut calls = Vec::new();
                    for doc_entry in documents.iter() {
                        if doc_entry.value().doc_type != DocumentType::Assembly {
                            continue;
                        }
                        calls
                            .extend(asm_analyzer.incoming_calls_in(doc_entry.value(), &name_upper));
                    }
                    calls
                })
                .await
                .unwrap_or_default()
            },
            (
                DocumentType::Assembly,
                CallHierarchyData::BasicLine {
                    line_number,
                    block_start_line: Some(start)
                }
            ) => {
                let asm_analyzer = Arc::clone(&self.asm_analyzer);
                tokio::task::spawn_blocking(move || {
                    asm_analyzer.incoming_calls_for_embedded_basic_line(
                        &document,
                        line_number,
                        start
                    )
                })
                .await
                .unwrap_or_default()
            },
            (
                DocumentType::Basic | DocumentType::CatartBasic,
                CallHierarchyData::BasicLine {
                    line_number,
                    block_start_line: None
                }
            ) => {
                let basic_analyzer = Arc::clone(&self.basic_analyzer);
                tokio::task::spawn_blocking(move || {
                    basic_analyzer.incoming_calls(&document, line_number)
                })
                .await
                .unwrap_or_default()
            },
            (
                DocumentType::Assembly,
                CallHierarchyData::BndbuildTarget {
                    target,
                    block_start_line: Some(start)
                }
            ) => {
                let asm_analyzer = Arc::clone(&self.asm_analyzer);
                tokio::task::spawn_blocking(move || {
                    asm_analyzer
                        .incoming_calls_for_embedded_bndbuild_target(&document, &target, start)
                })
                .await
                .unwrap_or_default()
            },
            (
                DocumentType::BuildFile,
                CallHierarchyData::BndbuildTarget {
                    target,
                    block_start_line: None
                }
            ) => {
                let docs = self.bndbuild_incoming_candidate_docs(&document, &item.uri);

                let mut calls = Vec::new();
                for doc in &docs {
                    for (caller, ranges) in self.build_analyzer.incoming_calls_in(doc, &target) {
                        if let Some(from) = self
                            .build_analyzer
                            .call_hierarchy_item_for_target(doc, &caller)
                        {
                            calls.push(CallHierarchyIncomingCall {
                                from,
                                from_ranges: ranges
                            });
                        }
                    }
                }
                calls
            },
            (DocumentType::BuildFile, CallHierarchyData::JinjaMacro { name }) => {
                let docs = self.bndbuild_incoming_candidate_docs(&document, &item.uri);

                let mut calls = Vec::new();
                for doc in &docs {
                    calls.extend(self.build_analyzer.incoming_calls_for_macro_in(doc, &name));
                }
                calls
            },
            _ => Vec::new() // stale/mismatched `data` (doc_type changed since prepare)
        };

        Ok(if calls.is_empty() { None } else { Some(calls) })
    }

    async fn outgoing_calls(
        &self,
        params: CallHierarchyOutgoingCallsParams
    ) -> Result<Option<Vec<CallHierarchyOutgoingCall>>> {
        let item = params.item;
        let Some(data) = item.data.as_ref().and_then(CallHierarchyData::from_json)
        else {
            return Ok(None);
        };
        let Some((doc_type, document)) = self.document_for_call_hierarchy_item(&item.uri, &data)
        else {
            return Ok(None);
        };

        // Same reasoning as `incoming_calls`: the Assembly/Basic arms below
        // each reach `parse_document` at the document's exact version, so
        // each is individually moved onto `spawn_blocking`. The BuildFile-
        // doc-type arms further down stay synchronous - they need `&self`
        // for `resolve_bndbuild_item` (a cached include graph plus a
        // handful of already-transitive files, a different, usually-cheap
        // cost profile).
        let calls = match (doc_type, data) {
            (DocumentType::Assembly, CallHierarchyData::AsmLabel { name }) => {
                let name_upper = name.to_uppercase();
                let documents = Arc::clone(&self.documents);
                let asm_analyzer = Arc::clone(&self.asm_analyzer);
                let item_uri = item.uri.clone();
                tokio::task::spawn_blocking(move || {
                    let targets = asm_analyzer.outgoing_call_targets(&document, &name_upper);

                    // Collected once per request rather than once per
                    // target: the loop below used to re-filter
                    // `self.documents` (a full DashMap iteration) for every
                    // one of a routine's outgoing calls, which gets worse
                    // exactly when it matters most (a routine with many
                    // calls in a workspace with many open files).
                    let other_asm_docs: Vec<Document> = documents
                        .iter()
                        .filter(|e| {
                            *e.key() != item_uri && e.value().doc_type == DocumentType::Assembly
                        })
                        .map(|e| e.value().clone())
                        .collect();

                    let mut calls = Vec::new();
                    for (target, ranges) in targets {
                        let target_upper = target.to_uppercase();
                        // Current document first, then every other open
                        // Assembly document - same "current, then others"
                        // shape as `goto_definition`'s own cross-file
                        // fallback (minus the disk-scan step, per this
                        // feature's scoping).
                        let to = asm_analyzer
                            .call_hierarchy_item_for_label(&document, &target_upper)
                            .or_else(|| {
                                other_asm_docs.iter().find_map(|doc| {
                                    asm_analyzer.call_hierarchy_item_for_label(doc, &target_upper)
                                })
                            });
                        if let Some(to) = to {
                            calls.push(CallHierarchyOutgoingCall {
                                to,
                                from_ranges: ranges
                            });
                        }
                    }
                    calls
                })
                .await
                .unwrap_or_default()
            },
            (
                DocumentType::Assembly,
                CallHierarchyData::BasicLine {
                    line_number,
                    block_start_line: Some(start)
                }
            ) => {
                let asm_analyzer = Arc::clone(&self.asm_analyzer);
                tokio::task::spawn_blocking(move || {
                    asm_analyzer.outgoing_calls_for_embedded_basic_line(
                        &document,
                        line_number,
                        start
                    )
                })
                .await
                .unwrap_or_default()
            },
            (
                DocumentType::Basic | DocumentType::CatartBasic,
                CallHierarchyData::BasicLine {
                    line_number,
                    block_start_line: None
                }
            ) => {
                let basic_analyzer = Arc::clone(&self.basic_analyzer);
                tokio::task::spawn_blocking(move || {
                    basic_analyzer.outgoing_calls(&document, line_number)
                })
                .await
                .unwrap_or_default()
            },
            (
                DocumentType::Assembly,
                CallHierarchyData::BndbuildTarget {
                    target,
                    block_start_line: Some(start)
                }
            ) => {
                let asm_analyzer = Arc::clone(&self.asm_analyzer);
                tokio::task::spawn_blocking(move || {
                    asm_analyzer
                        .outgoing_calls_for_embedded_bndbuild_target(&document, &target, start)
                })
                .await
                .unwrap_or_default()
            },
            (
                DocumentType::BuildFile,
                CallHierarchyData::BndbuildTarget {
                    target,
                    block_start_line: None
                }
            ) => {
                let targets = self
                    .build_analyzer
                    .outgoing_call_targets_in(&document, &target);

                let mut calls = Vec::new();
                for (target_name, ranges) in targets {
                    let to = self.resolve_bndbuild_item(
                        &document,
                        &item.uri,
                        &target_name,
                        |doc, name| {
                            self.build_analyzer
                                .call_hierarchy_item_for_target(doc, name)
                        }
                    );
                    if let Some(to) = to {
                        calls.push(CallHierarchyOutgoingCall {
                            to,
                            from_ranges: ranges
                        });
                    }
                }
                calls
            },
            (DocumentType::BuildFile, CallHierarchyData::JinjaMacro { name }) => {
                let targets = self
                    .build_analyzer
                    .outgoing_calls_for_macro_targets_in(&document, &name);

                let mut calls = Vec::new();
                for (callee_name, ranges) in targets {
                    let to =
                        self.resolve_bndbuild_item(&document, &item.uri, &callee_name, |doc, n| {
                            self.build_analyzer.call_hierarchy_item_for_macro(doc, n)
                        });
                    if let Some(to) = to {
                        calls.push(CallHierarchyOutgoingCall {
                            to,
                            from_ranges: ranges
                        });
                    }
                }
                calls
            },
            _ => Vec::new()
        };

        Ok(if calls.is_empty() { None } else { Some(calls) })
    }

    /// The symbols of all the `.asm` files of the workspace, opened or not,
    /// under the full names basm gives them.
    async fn symbol(
        &self,
        params: WorkspaceSymbolParams
    ) -> Result<Option<Vec<SymbolInformation>>> {
        let open: Vec<Url> = self
            .documents
            .iter()
            .filter(|entry| entry.value().doc_type == DocumentType::Assembly)
            .map(|entry| entry.key().clone())
            .collect();
        let paths = self.asm_paths(&open).await;
        let documents = Arc::clone(&self.documents);
        let asm_analyzer = Arc::clone(&self.asm_analyzer);

        let symbols = tokio::task::spawn_blocking(move || {
            let mut uris: Vec<Url> = paths
                .iter()
                .filter_map(|path| Url::from_file_path(path).ok())
                .collect();
            let known: std::collections::HashSet<Url> = uris.iter().cloned().collect();
            uris.extend(open.into_iter().filter(|uri| !known.contains(uri)));
            let files: Vec<Document> = uris
                .par_iter()
                .filter_map(|uri| load_document_from(&documents, uri))
                .collect();

            let mut found: Vec<_> = asm_analyzer
                .program_definitions(&files)
                .iter()
                .filter_map(|(uri, definition)| {
                    let rank = crate::basm::qualified::match_rank(&definition.name, &params.query)?;
                    Some((rank, uri.clone(), definition.clone()))
                })
                .collect();
            found.sort_by(|(a_rank, _, a), (b_rank, _, b)| {
                (a_rank, &a.name).cmp(&(b_rank, &b.name))
            });
            found
                .into_iter()
                .map(|(_, uri, definition)| {
                    #[allow(deprecated)]
                    SymbolInformation {
                        name: definition.name,
                        kind: definition.kind,
                        tags: None,
                        deprecated: None,
                        location: Location {
                            uri,
                            range: definition.range
                        },
                        container_name: None
                    }
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();

        Ok(Some(symbols))
    }

    async fn document_symbol(
        &self,
        params: DocumentSymbolParams
    ) -> Result<Option<DocumentSymbolResponse>> {
        let uri = params.text_document.uri;

        tracing::debug!("Document symbol request for {}", uri);

        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };
        let version = document.version;

        // Same supersede-detection as `semantic_tokens_full` (see that
        // handler's own doc comment for the full reasoning): a
        // `DocumentSymbol`'s `range`/`selectionRange` are exact positions,
        // so `ParseFreshness::ToleratesStale` (completion's fix for this
        // identical root cause) can't apply here either - re-serving the
        // last real answer for an already-superseded version is the only
        // safe way to skip the recomputation.
        if self
            .pending_versions
            .get(&uri)
            .is_some_and(|v| *v != version)
            && let Some(cached) = self.last_document_symbols.get(&uri)
        {
            return Ok(Some(DocumentSymbolResponse::Nested(
                (*cached.value()).to_vec()
            )));
        }

        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let build_analyzer = Arc::clone(&self.build_analyzer);
        let basic_analyzer = Arc::clone(&self.basic_analyzer);
        let pending_versions = Arc::clone(&self.pending_versions);
        let last_document_symbols = Arc::clone(&self.last_document_symbols);
        let cache_key = uri.clone();

        // Same class of bug `semantic_tokens_full` was fixed for: this used
        // to compute the outline directly, inline, on whichever async
        // worker thread picked up the request - real work (a full re-parse
        // plus an AST walk) with no yield point. VS Code requests this for
        // every newly-opened/focused document and again on essentially
        // every edit (Sticky Scroll/breadcrumbs track the cursor live), so
        // moving it off the async pool matters here the same way it did for
        // semantic tokens.
        //
        // Measured on a real 3755-line file (birthtro's `PlayerAkg.asm`,
        // release build): ~126ms/call when `document.version` bumps on
        // every call, versus ~3.8ms/call once already parsed at that exact
        // version - the same ~97% "wasted re-parse" shape
        // `semantic_tokens_full` measured, from the same cause
        // (`parse_document`'s exact-version cache keying against a version
        // that changes on every keystroke).
        let data = match tokio::task::spawn_blocking(move || {
            if pending_versions
                .get(&cache_key)
                .is_some_and(|v| *v != version)
                && let Some(cached) = last_document_symbols.get(&cache_key)
            {
                return (*cached.value()).to_vec();
            }
            let data = dispatch_by_doc_type(
                &document,
                Vec::new(),
                |doc| asm_analyzer.document_symbols(doc),
                |doc| build_analyzer.document_symbols(doc),
                |doc| basic_analyzer.document_symbols(doc)
            );
            last_document_symbols.insert(cache_key, Arc::new(data.clone()));
            data
        })
        .await
        {
            Ok(data) => data,
            Err(_join_error) => return Ok(None)
        };

        if !data.is_empty() {
            return Ok(Some(DocumentSymbolResponse::Nested(data)));
        }

        Ok(None)
    }

    async fn inlay_hint(&self, params: InlayHintParams) -> Result<Option<Vec<InlayHint>>> {
        let uri = params.text_document.uri;

        if let Some(entry) = self.documents.get(&uri) {
            let document = entry.value();
            match document.doc_type {
                DocumentType::Assembly if self.asm_analyzer.config().inlay_hints => {
                    return Ok(Some(self.asm_analyzer.inlay_hints(document, params.range)));
                },
                DocumentType::Basic | DocumentType::CatartBasic
                    if self.basic_analyzer.config().inlay_hints =>
                {
                    return Ok(Some(
                        self.basic_analyzer.inlay_hints(document, params.range)
                    ));
                },
                _ => {}
            }
        }
        Ok(None)
    }

    async fn code_lens(&self, params: CodeLensParams) -> Result<Option<Vec<CodeLens>>> {
        let uri = params.text_document.uri;
        tracing::debug!("CodeLens request for {}", uri);
        let start = std::time::Instant::now();

        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };
        let version = document.version;

        // Same supersede-detection as `document_symbol`/`semantic_tokens_full`
        // (see either's own doc comment for the full reasoning): a
        // `CodeLens`' `range` is also an exact position, so completion's
        // `ParseFreshness::ToleratesStale` fix doesn't transfer here either.
        if self
            .pending_versions
            .get(&uri)
            .is_some_and(|v| *v != version)
            && let Some(cached) = self.last_code_lens.get(&uri)
        {
            return Ok(Some((*cached.value()).to_vec()));
        }

        let build_analyzer = Arc::clone(&self.build_analyzer);
        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let basic_analyzer = Arc::clone(&self.basic_analyzer);
        let csl_analyzer = Arc::clone(&self.csl_analyzer);
        let pending_versions = Arc::clone(&self.pending_versions);
        let last_code_lens = Arc::clone(&self.last_code_lens);
        let cache_key = uri.clone();

        // Moved off the async pool for the same reason `document_symbol`
        // was: the bndbuild/basic/CSL branches stay cheap (a cached Jinja
        // render, in-memory text scans), but the assembly branch no longer
        // is now that `embedded_bndbuild::code_lens` also calls
        // `reference_count_code_lenses` (`basm::references_lens`) - which
        // forces a real reparse of the current document on every version
        // bump, via `ensure_label_facts`'s own exact-version keying.
        // Measured on a real 3755-line file (birthtro's `PlayerAkg.asm`,
        // release build): ~104ms/call uncached vs ~1.8ms/call once already
        // parsed at that exact version - the same ~98% wasted-reparse shape
        // `semantic_tokens_full`/`document_symbol` had.
        let result = match tokio::task::spawn_blocking(move || {
            if pending_versions
                .get(&cache_key)
                .is_some_and(|v| *v != version)
                && let Some(cached) = last_code_lens.get(&cache_key)
            {
                return (*cached.value()).to_vec();
            }
            // Each language decides for itself: a project may well want
            // the bndbuild "▶ Run" buttons and not the ones on every `.bas`.
            let lenses = match document.doc_type {
                DocumentType::BuildFile if build_analyzer.config().code_lens => {
                    build_analyzer.code_lens(&document)
                },
                DocumentType::Assembly if asm_analyzer.config().code_lens => {
                    asm_analyzer.code_lens(&document)
                },
                DocumentType::Basic | DocumentType::CatartBasic
                    if basic_analyzer.config().code_lens =>
                {
                    basic_analyzer.code_lens(&document)
                },
                DocumentType::Csl if csl_analyzer.config().code_lens => {
                    csl_analyzer.code_lens(&document)
                },
                _ => Vec::new()
            };
            last_code_lens.insert(cache_key, Arc::new(lenses.clone()));
            lenses
        })
        .await
        {
            Ok(lenses) => Some(lenses).filter(|v| !v.is_empty()),
            Err(join_error) => {
                // A panic in an analyzer lands here. Without this line the
                // only symptom is "no CodeLens at all", with nothing in the log
                // to say why.
                tracing::warn!("CodeLens request for {} failed: {}", uri, join_error);
                None
            }
        };
        tracing::debug!("CodeLens request for {} took {:?}", uri, start.elapsed());
        Ok(result)
    }

    async fn execute_command(
        &self,
        params: ExecuteCommandParams
    ) -> Result<Option<serde_json::Value>> {
        if params.command == "cpclib.setActiveDocument" {
            // The extension calls this from its own `onDidChangeActiveTextEditor`
            // listener (plus once at startup for whatever is already active),
            // passing the active editor's document URI as the sole argument,
            // or no argument/`null` when nothing is focused. See
            // `should_fully_assemble`'s own doc comment for why this exists.
            let uri = params
                .arguments
                .into_iter()
                .next()
                .and_then(|v| v.as_str().map(|s| s.to_string()))
                .and_then(|s| Url::parse(&s).ok());
            tracing::debug!("cpclib.setActiveDocument: {:?}", uri);
            let changed = match self.active_document.write() {
                Ok(mut guard) => {
                    let changed = guard.as_ref() != uri.as_ref();
                    *guard = uri.clone();
                    changed
                },
                Err(_) => true
            };
            // The document that just became active may have been sitting
            // open in a background tab this whole time, having only ever
            // gotten the cheap, parse-only treatment - upgrade it to the
            // real thing now that someone is actually looking at it.
            // Whatever was active before needs no equivalent downgrade: its
            // existing diagnostics simply stay as they are (stale-but-
            // harmless) until it's edited or re-focused.
            //
            // `changed`: VS Code's own `onDidChangeActiveTextEditor` can
            // fire more than once for the same eventual document while the
            // workbench settles (a rapid tab-restore is exactly the kind of
            // moment that plausibly does this) - without this check, every
            // one of those redundant reports would re-trigger a fresh
            // `spawn_deferred_analysis` (and a fresh `spawn_blocking`
            // dispatch) for a document that was already correctly analysed
            // moments ago. `env_cache` already makes the *assemble* itself
            // a cheap cache hit on a repeat, so this isn't a correctness
            // fix - just avoiding paying dispatch overhead for no reason.
            if changed
                && let Some(uri) = uri
                && let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
                && document.doc_type == DocumentType::Assembly
            {
                self.spawn_deferred_analysis(uri, document.version, Duration::ZERO);
            }
            return Ok(None);
        }
        if params.command == "cpclib.runRule" {
            let mut args = params.arguments.into_iter();
            let rule = args.next().and_then(|v| v.as_str().map(|s| s.to_string()));
            let fname = args.next().and_then(|v| v.as_str().map(|s| s.to_string()));
            let (Some(rule), Some(fname)) = (rule, fname)
            else {
                return Ok(None);
            };
            let Ok(uri) = Url::from_file_path(&fname)
            else {
                return Ok(None);
            };

            // Use the open document when available, else load from disk.
            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };

            self.client
                .log_message(MessageType::INFO, format!("Building rule '{rule}'..."))
                .await;

            // Stream build output to the client's output channel as it
            // happens, the same way a terminal used to show it. The channel
            // closes on its own once `run_rule` (and its observer) drop `tx`
            // at the end of the blocking task, ending `log_task`.
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let log_task = {
                let client = self.client.clone();
                tokio::spawn(async move {
                    while let Some((is_err, line)) = rx.recv().await {
                        client
                            .log_message(
                                if is_err {
                                    MessageType::ERROR
                                }
                                else {
                                    MessageType::LOG
                                },
                                line
                            )
                            .await;
                    }
                })
            };

            // Structured progress (rule-level "step N of M" plus basm's own
            // internal parse/load/pass/save events), rendered by the client
            // as a real percentage-driven progress bar instead of the
            // indeterminate spinner a bare "build started" notification
            // would give.
            let (progress_tx, progress_task) =
                start_build_progress(&self.client, format!("Building '{rule}'"));

            // The build is heavy and synchronous: run it on a worker thread.
            let outcome = {
                let document = document.clone();
                let rule = rule.clone();
                let asm_analyzer = Arc::clone(&self.asm_analyzer);
                tokio::task::spawn_blocking(move || {
                    if document.doc_type == DocumentType::Assembly {
                        let blocks = asm_analyzer.embedded_bndbuild_blocks(&document);
                        let file_dir = document
                            .uri
                            .to_file_path()
                            .ok()
                            .and_then(|p| p.parent().map(|d| d.to_path_buf()));
                        match crate::basm::embedded_bndbuild::find_block_for_rule(
                            &blocks,
                            &rule,
                            file_dir.as_deref()
                        ) {
                            Some(block) => {
                                crate::bndbuild::BuildFileAnalyzer::new().run_embedded_rule(
                                    &document,
                                    &block.yaml_text,
                                    block.yaml_start_line as u32,
                                    &rule,
                                    Some(tx),
                                    Some(progress_tx)
                                )
                            },
                            None => {
                                crate::bndbuild::command::RuleRunOutcome {
                                    message: format!(
                                        "No embedded bndbuild rule '{rule}' found in this file"
                                    ),
                                    diagnostics: Vec::new(),
                                    build_errors: Vec::new(),
                                    success: false
                                }
                            },
                        }
                    }
                    else {
                        crate::bndbuild::BuildFileAnalyzer::new().run_rule(
                            &document,
                            &rule,
                            Some(tx),
                            Some(progress_tx)
                        )
                    }
                })
                .await
                .map_err(|e| {
                    tower_lsp::jsonrpc::Error {
                        code: tower_lsp::jsonrpc::ErrorCode::InternalError,
                        message: format!("build task panicked: {e}").into(),
                        data: None
                    }
                })?
            };
            let _ = log_task.await;
            let _ = progress_task.await;

            // Static analysis diagnostics + the failure highlight (if any):
            // publishing replaces the previous set, so a successful build
            // clears an earlier failure marker. Dispatched by `document`'s
            // own `doc_type` (via the shared `compute_diagnostics`) rather
            // than always using `build_analyzer` - `document` is the host
            // `.asm` file, not YAML, for an embedded-bndbuild-in-basm rule
            // (`DocumentType::Assembly` branch above), and running the YAML
            // analyzer against `.asm` source produced misleading diagnostics.
            // Always the full treatment: the user just explicitly ran this
            // rule by hand, same reasoning as `analyze_document`.
            let mut diagnostics = compute_diagnostics(
                &self.asm_analyzer,
                &self.build_analyzer,
                &self.basic_analyzer,
                &self.csl_analyzer,
                &document,
                &self.workspace_roots(),
                &self.build_error_diagnostics,
                true
            );
            let failed = !outcome.success;
            diagnostics.extend(outcome.diagnostics);
            self.publish_diagnostics(uri, diagnostics).await;

            if failed {
                // A referenced *source* file's own build-error diagnostic
                // (distinct from the bnd-file diagnostic above) - sticky
                // until the next successful build, not just this file's own
                // next edit. Stored, then republished immediately so it's
                // visible without waiting for that.
                // One entry per file, holding every error that landed in it -
                // a build reports as many as it hit, and keeping only the
                // last would mean fixing one to be shown the next.
                let mut per_file: std::collections::HashMap<Url, Vec<Diagnostic>> =
                    std::collections::HashMap::new();
                for (target_uri, diagnostic) in outcome.build_errors {
                    per_file.entry(target_uri).or_default().push(diagnostic);
                }
                for (target_uri, diagnostics) in per_file {
                    self.build_error_diagnostics
                        .insert(target_uri.clone(), diagnostics);
                    if let Some(target_document) = self.load_document(&target_uri) {
                        self.analyze_document(&target_document).await;
                    }
                }
            }
            else {
                // Every previously-stored build error is now stale - clear
                // them all and republish so the clearing is reflected right
                // away rather than only on each affected file's next
                // unrelated edit.
                let stale: Vec<Url> = self
                    .build_error_diagnostics
                    .iter()
                    .map(|entry| entry.key().clone())
                    .collect();
                self.build_error_diagnostics.clear();
                for stale_uri in stale {
                    if let Some(stale_document) = self.load_document(&stale_uri) {
                        self.analyze_document(&stale_document).await;
                    }
                }
            }

            self.client
                .show_message(
                    if failed {
                        MessageType::ERROR
                    }
                    else {
                        MessageType::INFO
                    },
                    &outcome.message
                )
                .await;
            return Ok(None);
        }

        if params.command == "cpclib.assembleFile" {
            let mut arguments = params.arguments.into_iter();
            let Some(uri) = arguments
                .next()
                .and_then(|v| v.as_str().and_then(|s| s.parse::<Url>().ok()))
            else {
                return Ok(None);
            };
            // Whatever the user typed into the prompt - the same arguments the
            // real build would pass. Absent is fine; most files need none.
            let extra = arguments
                .next()
                .and_then(|v| v.as_str().map(|s| s.to_owned()))
                .unwrap_or_default();

            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };

            // Live output, same as a build: assembling a big source is not
            // instant and silence looks like a hang.
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let log_task = {
                let client = self.client.clone();
                tokio::spawn(async move {
                    while let Some((is_err, line)) = rx.recv().await {
                        client
                            .log_message(
                                if is_err {
                                    MessageType::ERROR
                                }
                                else {
                                    MessageType::LOG
                                },
                                line
                            )
                            .await;
                    }
                })
            };

            // On the blocking pool: assembling is real CPU work and must not
            // occupy an async worker the rest of the server shares.
            let outcome = tokio::task::spawn_blocking(move || {
                crate::bndbuild::command::assemble_file(&document, &extra, Some(tx))
            })
            .await
            .unwrap_or_else(|_| {
                crate::bndbuild::command::AssembleOutcome {
                    message: "the assemble task panicked".to_owned(),
                    errors: Vec::new(),
                    success: false
                }
            });
            let _ = log_task.await;

            // Stored the same way a failing build's errors are: sticky on the
            // target file until the next successful assemble or build, so the
            // user can navigate away and back.
            let previously = self.build_error_diagnostics.get(&uri).is_some();
            if outcome.success {
                if previously {
                    self.build_error_diagnostics.remove(&uri);
                }
            }
            else {
                let mut per_file: std::collections::HashMap<Url, Vec<Diagnostic>> =
                    std::collections::HashMap::new();
                for (target_uri, diagnostic) in outcome.errors {
                    per_file.entry(target_uri).or_default().push(diagnostic);
                }
                for (target_uri, diagnostics) in per_file {
                    self.build_error_diagnostics.insert(target_uri, diagnostics);
                }
            }
            for target in [uri.clone()] {
                if let Some(target_document) = self.load_document(&target) {
                    self.analyze_document(&target_document).await;
                }
            }

            self.client
                .show_message(
                    if outcome.success {
                        MessageType::INFO
                    }
                    else {
                        MessageType::ERROR
                    },
                    outcome.message.lines().next().unwrap_or("").to_owned()
                )
                .await;
            return Ok(Some(serde_json::json!(outcome.success)));
        }

        if params.command == "cpclib.runTask" {
            let mut args = params.arguments.into_iter();
            let rule = args.next().and_then(|v| v.as_str().map(|s| s.to_string()));
            let fname = args.next().and_then(|v| v.as_str().map(|s| s.to_string()));
            let task_index = args.next().and_then(|v| v.as_u64()).map(|n| n as usize);
            let (Some(rule), Some(fname), Some(task_index)) = (rule, fname, task_index)
            else {
                return Ok(None);
            };
            let Ok(uri) = Url::from_file_path(&fname)
            else {
                return Ok(None);
            };
            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };

            self.client
                .log_message(
                    MessageType::INFO,
                    format!("Running task #{} of rule '{rule}'...", task_index + 1)
                )
                .await;

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let log_task = {
                let client = self.client.clone();
                tokio::spawn(async move {
                    while let Some((is_err, line)) = rx.recv().await {
                        client
                            .log_message(
                                if is_err {
                                    MessageType::ERROR
                                }
                                else {
                                    MessageType::LOG
                                },
                                line
                            )
                            .await;
                    }
                })
            };

            let outcome = {
                let document = document.clone();
                let rule = rule.clone();
                tokio::task::spawn_blocking(move || {
                    crate::bndbuild::BuildFileAnalyzer::new().run_single_task(
                        &document,
                        &rule,
                        task_index,
                        Some(tx)
                    )
                })
                .await
                .map_err(|e| {
                    tower_lsp::jsonrpc::Error {
                        code: tower_lsp::jsonrpc::ErrorCode::InternalError,
                        message: format!("task execution panicked: {e}").into(),
                        data: None
                    }
                })?
            };
            let _ = log_task.await;

            // Always the full treatment: the user just explicitly ran this
            // task by hand, same reasoning as `analyze_document`.
            let diagnostics = compute_diagnostics(
                &self.asm_analyzer,
                &self.build_analyzer,
                &self.basic_analyzer,
                &self.csl_analyzer,
                &document,
                &self.workspace_roots(),
                &self.build_error_diagnostics,
                true
            );
            self.publish_diagnostics(uri, diagnostics).await;

            self.client
                .show_message(
                    if outcome.success {
                        MessageType::INFO
                    }
                    else {
                        MessageType::ERROR
                    },
                    &outcome.message
                )
                .await;
            return Ok(None);
        }

        if params.command == "cpclib.runBasic" {
            let mut args = params.arguments.into_iter();
            let fname = args.next().and_then(|v| v.as_str().map(|s| s.to_string()));
            let Some(fname) = fname
            else {
                return Ok(None);
            };
            let Ok(uri) = Url::from_file_path(&fname)
            else {
                return Ok(None);
            };

            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };

            self.client
                .log_message(MessageType::INFO, "Launching BASIC program...")
                .await;

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let log_task = {
                let client = self.client.clone();
                tokio::spawn(async move {
                    while let Some((is_err, line)) = rx.recv().await {
                        client
                            .log_message(
                                if is_err {
                                    MessageType::ERROR
                                }
                                else {
                                    MessageType::LOG
                                },
                                line
                            )
                            .await;
                    }
                })
            };

            let outcome = {
                let document = document.clone();
                let config = self.basic_analyzer.config();
                tokio::task::spawn_blocking(move || {
                    crate::locomotive::run::run_document_in_emulator(&document, &config, tx)
                })
                .await
                .map_err(|e| {
                    tower_lsp::jsonrpc::Error {
                        code: tower_lsp::jsonrpc::ErrorCode::InternalError,
                        message: format!("run task panicked: {e}").into(),
                        data: None
                    }
                })?
            };
            let _ = log_task.await;

            self.client
                .show_message(
                    if outcome.success {
                        MessageType::INFO
                    }
                    else {
                        MessageType::ERROR
                    },
                    &outcome.message
                )
                .await;
            return Ok(None);
        }

        if params.command == "cpclib.runCsl" {
            let mut args = params.arguments.into_iter();
            let fname = args.next().and_then(|v| v.as_str().map(|s| s.to_string()));
            let Some(fname) = fname
            else {
                return Ok(None);
            };
            let Ok(uri) = Url::from_file_path(&fname)
            else {
                return Ok(None);
            };

            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };

            self.client
                .log_message(MessageType::INFO, "Launching CSL script...")
                .await;

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let log_task = {
                let client = self.client.clone();
                tokio::spawn(async move {
                    while let Some((is_err, line)) = rx.recv().await {
                        client
                            .log_message(
                                if is_err {
                                    MessageType::ERROR
                                }
                                else {
                                    MessageType::LOG
                                },
                                line
                            )
                            .await;
                    }
                })
            };

            let outcome = {
                let document = document.clone();
                let config = self.csl_analyzer.config();
                tokio::task::spawn_blocking(move || {
                    crate::csl::run::run_document_in_emulator(&document, &config, tx)
                })
                .await
                .map_err(|e| {
                    tower_lsp::jsonrpc::Error {
                        code: tower_lsp::jsonrpc::ErrorCode::InternalError,
                        message: format!("run task panicked: {e}").into(),
                        data: None
                    }
                })?
            };
            let _ = log_task.await;

            self.client
                .show_message(
                    if outcome.success {
                        MessageType::INFO
                    }
                    else {
                        MessageType::ERROR
                    },
                    &outcome.message
                )
                .await;
            return Ok(None);
        }

        // Lets the VS Code extension decide, *before* actually launching the
        // heavier `cpclib.musicPlay`/`cpclib.musicBuildDsk` commands, whether
        // to prompt the user for a SID wait-line-count override: editing
        // `cpclib-lsp.toml` by hand is not something a musician using this
        // feature should have to do (see `MusicConfig::sid_wait_line_count`'s
        // own doc comment for what the value controls). Only ever a quick
        // ZIP+XML scan of the song file plus a config read, no external
        // process - no need for `spawn_blocking` here.
        if params.command == "cpclib.musicSidInfo" {
            let mut args = params.arguments.into_iter();
            let fname = args.next().and_then(|v| v.as_str().map(|s| s.to_string()));
            let Some(fname) = fname
            else {
                return Ok(None);
            };
            let song_path = camino::Utf8PathBuf::from(fname);

            let is_sid = cpclib_bndbuild::pipeline::song_uses_sid(&song_path).map_err(|e| {
                tower_lsp::jsonrpc::Error {
                    code: tower_lsp::jsonrpc::ErrorCode::InternalError,
                    message: format!("could not inspect {song_path}: {e}").into(),
                    data: None
                }
            })?;
            let default_wait_line_count = crate::common::config::load_config(
                self.workspace_roots().first().map(|p| p.as_path())
            )
            .config
            .music
            .sid_wait_line_count;

            return Ok(Some(serde_json::json!({
                "isSid": is_sid,
                "defaultWaitLineCount": default_wait_line_count,
                "players": cpclib_bndbuild::pipeline::music_run::MusicPlayer::ALL
                    .map(cpclib_bndbuild::pipeline::music_run::MusicPlayer::name)
            })));
        }

        // "Compare music players": builds the song with every player that can
        // play it, and answers with the table of what each weighs (see
        // `compare_music_players`). Several conversions - each possibly a
        // download or a wine run - so off the async thread, with the tools'
        // output streamed to the log like the other music commands.
        if params.command == "cpclib.musicCompare" {
            let fname = params
                .arguments
                .into_iter()
                .next()
                .and_then(|v| v.as_str().map(|s| s.to_string()));
            let Some(fname) = fname
            else {
                return Ok(None);
            };
            let song_path = camino::Utf8PathBuf::from(fname);
            let name_hint = song_path
                .file_stem()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "SONG".to_string());

            self.client
                .log_message(MessageType::INFO, "Building the song with every player...")
                .await;

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let log_task = {
                let client = self.client.clone();
                tokio::spawn(async move {
                    while let Some((is_err, line)) = rx.recv().await {
                        client
                            .log_message(
                                if is_err {
                                    MessageType::ERROR
                                }
                                else {
                                    MessageType::LOG
                                },
                                line
                            )
                            .await;
                    }
                })
            };

            let result = tokio::task::spawn_blocking(move || {
                let observer =
                    std::sync::Arc::new(crate::bndbuild::command::StreamingObserver::new(tx));
                cpclib_bndbuild::pipeline::music_run::compare_music_players(
                    &song_path, &name_hint, &observer
                )
            })
            .await
            .map_err(|e| {
                tower_lsp::jsonrpc::Error {
                    code: tower_lsp::jsonrpc::ErrorCode::InternalError,
                    message: format!("comparison task panicked: {e}").into(),
                    data: None
                }
            })?;
            let _ = log_task.await;

            return match result {
                Ok(comparisons) => {
                    Ok(Some(serde_json::json!({
                        "table": cpclib_bndbuild::pipeline::music_run::format_player_comparison(
                            &comparisons
                        )
                    })))
                },
                Err(e) => {
                    self.client.show_message(MessageType::ERROR, &e).await;
                    Ok(None)
                }
            };
        }

        // File-browser "▶ Play music in emulator" - unlike `runBasic`/
        // `runAssembly`, this takes a raw file path straight from an Explorer
        // click, not an open text document: an Arkos Tracker source file is
        // typically binary, a poor fit for `self.load_document`'s
        // text-document assumption, and `SongToAkg` reads the file itself
        // anyway, so there is nothing to gain from loading it as a `Document`.
        if params.command == "cpclib.musicPlay" {
            let mut args = params.arguments.into_iter();
            let fname = args.next().and_then(|v| v.as_str().map(|s| s.to_string()));
            let Some(fname) = fname
            else {
                return Ok(None);
            };
            // Second argument: a SID wait-line-count the user was prompted
            // for client-side (see `cpclib.musicSidInfo` above) - overrides
            // the config default when present. Absent for a non-SID song
            // (the client only prompts/sends this when `musicSidInfo` said
            // `isSid`) or when this is invoked some other way.
            let sid_wait_line_count_override = args
                .next()
                .and_then(|v| v.as_u64())
                .and_then(|v| u16::try_from(v).ok());
            // Third argument: the player the user picked client-side
            // (`MusicPlayer::name`) - overrides `[music] player`.
            let player_override = args.next().and_then(|v| v.as_str().map(str::to_string));
            let song_path = camino::Utf8PathBuf::from(fname);
            let name_hint = song_path
                .file_stem()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "SONG".to_string());

            self.client
                .log_message(MessageType::INFO, "Converting and launching music...")
                .await;

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let log_task = {
                let client = self.client.clone();
                tokio::spawn(async move {
                    while let Some((is_err, line)) = rx.recv().await {
                        client
                            .log_message(
                                if is_err {
                                    MessageType::ERROR
                                }
                                else {
                                    MessageType::LOG
                                },
                                line
                            )
                            .await;
                    }
                })
            };

            let music_config = crate::common::config::load_config(
                self.workspace_roots().first().map(|p| p.as_path())
            )
            .config
            .music;
            let options = match music_options(
                &music_config,
                sid_wait_line_count_override,
                player_override.as_deref()
            ) {
                Ok(o) => o,
                Err(e) => {
                    self.client.show_message(MessageType::ERROR, &e).await;
                    return Ok(None);
                }
            };

            let outcome = tokio::task::spawn_blocking(move || {
                let observer =
                    std::sync::Arc::new(crate::bndbuild::command::StreamingObserver::new(tx));
                cpclib_bndbuild::pipeline::music_run::run_music_in_emulator(
                    &song_path,
                    &name_hint,
                    &music_config.run_emulator,
                    &options,
                    &observer
                )
            })
            .await
            .map_err(|e| {
                tower_lsp::jsonrpc::Error {
                    code: tower_lsp::jsonrpc::ErrorCode::InternalError,
                    message: format!("run task panicked: {e}").into(),
                    data: None
                }
            })?;
            let _ = log_task.await;

            self.client
                .show_message(
                    if outcome.success {
                        MessageType::INFO
                    }
                    else {
                        MessageType::ERROR
                    },
                    &outcome.message
                )
                .await;
            return Ok(None);
        }

        // File-browser "💿 Build DSK with music" - same input shape as
        // `cpclib.musicPlay` above, no emulator launch. The pipeline itself
        // only ever returns a path inside a temp directory (fine for
        // `cpclib.musicPlay`, which consumes it immediately) - since this
        // command's whole point is a deliverable the user keeps, the built
        // DSK is copied next to the source song file before reporting success.
        if params.command == "cpclib.musicBuildDsk" {
            let mut args = params.arguments.into_iter();
            let fname = args.next().and_then(|v| v.as_str().map(|s| s.to_string()));
            let Some(fname) = fname
            else {
                return Ok(None);
            };
            // See `cpclib.musicPlay`'s identical second argument.
            let sid_wait_line_count_override = args
                .next()
                .and_then(|v| v.as_u64())
                .and_then(|v| u16::try_from(v).ok());
            // Third argument: the player the user picked client-side
            // (`MusicPlayer::name`) - overrides `[music] player`.
            let player_override = args.next().and_then(|v| v.as_str().map(str::to_string));
            let song_path = camino::Utf8PathBuf::from(fname);
            let name_hint = song_path
                .file_stem()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "SONG".to_string());
            let dest_path = song_path.with_extension("dsk");

            self.client
                .log_message(MessageType::INFO, "Converting and building DSK...")
                .await;

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let log_task = {
                let client = self.client.clone();
                tokio::spawn(async move {
                    while let Some((is_err, line)) = rx.recv().await {
                        client
                            .log_message(
                                if is_err {
                                    MessageType::ERROR
                                }
                                else {
                                    MessageType::LOG
                                },
                                line
                            )
                            .await;
                    }
                })
            };

            let music_config = crate::common::config::load_config(
                self.workspace_roots().first().map(|p| p.as_path())
            )
            .config
            .music;
            let options = match music_options(
                &music_config,
                sid_wait_line_count_override,
                player_override.as_deref()
            ) {
                Ok(o) => o,
                Err(e) => {
                    self.client.show_message(MessageType::ERROR, &e).await;
                    return Ok(None);
                }
            };

            let result = {
                let dest_path = dest_path.clone();
                tokio::task::spawn_blocking(move || {
                    let observer =
                        std::sync::Arc::new(crate::bndbuild::command::StreamingObserver::new(tx));
                    let dsk_path = cpclib_bndbuild::pipeline::music_run::build_music_dsk(
                        &song_path, &name_hint, &options, &observer
                    )?;
                    fs_err::copy(&dsk_path, &dest_path)
                        .map_err(|e| format!("Could not write {dest_path}: {e}"))?;
                    Ok::<(), String>(())
                })
                .await
                .map_err(|e| {
                    tower_lsp::jsonrpc::Error {
                        code: tower_lsp::jsonrpc::ErrorCode::InternalError,
                        message: format!("build task panicked: {e}").into(),
                        data: None
                    }
                })?
            };
            let _ = log_task.await;

            self.client
                .show_message(
                    if result.is_ok() {
                        MessageType::INFO
                    }
                    else {
                        MessageType::ERROR
                    },
                    match &result {
                        Ok(()) => format!("Built {dest_path}"),
                        Err(e) => e.clone()
                    }
                )
                .await;
            return Ok(None);
        }

        // Which program a document belongs to, so the editor can ask the user
        // when more than one includes it.
        if params.command == "cpclib.resolveEntry" {
            let fname = params
                .arguments
                .into_iter()
                .next()
                .and_then(|v| v.as_str().map(|s| s.to_string()));
            let Some(fname) = fname
            else {
                return Ok(None);
            };
            let document = std::path::PathBuf::from(&fname);
            return Ok(Some(match crate::basm::run::resolve_entry(&document) {
                crate::basm::run::EntryChoice::Program(entry) => {
                    serde_json::json!({ "entry": entry.to_string_lossy() })
                },
                crate::basm::run::EntryChoice::Ask(candidates) => {
                    serde_json::json!({
                        "candidates": candidates
                            .iter()
                            .map(|p| p.to_string_lossy().to_string())
                            .collect::<Vec<_>>()
                    })
                }
            }));
        }

        // The "▶ Run in emulator" lens on a `.asm` file. Same build as F5 -
        // `assemble_for_debug` - handed to the emulator the project names
        // rather than to the debuggable one.
        if params.command == "cpclib.runAssembly" {
            let mut args = params.arguments.into_iter();
            let fname = args.next().and_then(|v| v.as_str().map(|s| s.to_string()));
            let Some(fname) = fname
            else {
                return Ok(None);
            };
            // The editor generates and already listens on this token itself
            // (see `cpclib.runAsm`'s handler in `cpclib-vscode/src/debug/
            // register.ts`) so it can wrap the whole run in its own
            // `vscode.window.withProgress({location: Notification})` -
            // vscode-languageclient's own automatic handling of a
            // *server*-created token only ever renders a barely-visible
            // `ProgressLocation.Window` sliver (see
            // `start_build_progress_with_token`'s own doc). Falls back to
            // the server generating one itself for a caller that doesn't
            // supply it (e.g. an older client, or a direct `workspace/
            // executeCommand` call from something other than this
            // extension).
            let client_token = args.next().and_then(|v| v.as_str().map(|s| s.to_string()));
            let Ok(uri) = Url::from_file_path(&fname)
            else {
                return Ok(None);
            };
            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };

            self.client
                .log_message(MessageType::INFO, "Assembling and launching...")
                .await;

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let log_task = {
                let client = self.client.clone();
                tokio::spawn(async move {
                    while let Some((is_err, line)) = rx.recv().await {
                        client
                            .log_message(
                                if is_err {
                                    MessageType::ERROR
                                }
                                else {
                                    MessageType::LOG
                                },
                                line
                            )
                            .await;
                    }
                })
            };

            let (progress_tx, progress_task) = match client_token {
                Some(token) => {
                    start_build_progress_with_token(
                        &self.client,
                        "Assembling…".to_string(),
                        NumberOrString::String(token),
                        true
                    )
                },
                None => start_build_progress(&self.client, "Assembling…".to_string())
            };

            let outcome = {
                let document = document.clone();
                let config = self.asm_analyzer.config();
                tokio::task::spawn_blocking(move || {
                    crate::basm::run::run_document_in_emulator(
                        &document,
                        &config,
                        tx,
                        Some(progress_tx)
                    )
                })
                .await
                .map_err(|e| {
                    tower_lsp::jsonrpc::Error {
                        code: tower_lsp::jsonrpc::ErrorCode::InternalError,
                        message: format!("run task panicked: {e}").into(),
                        data: None
                    }
                })?
            };
            let _ = log_task.await;
            let _ = progress_task.await;

            self.client
                .show_message(
                    if outcome.success {
                        MessageType::INFO
                    }
                    else {
                        MessageType::ERROR
                    },
                    &outcome.message
                )
                .await;
            return Ok(None);
        }

        if params.command == "cpclib.selectRange" {
            if let Some(arg) = params.arguments.into_iter().next() {
                let uri = arg
                    .get("uri")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<Url>().ok());
                let range = arg
                    .get("range")
                    .and_then(|v| serde_json::from_value::<Range>(v.clone()).ok());
                if let (Some(uri), Some(range)) = (uri, range) {
                    let _ = self
                        .client
                        .show_document(ShowDocumentParams {
                            uri,
                            external: Some(false),
                            take_focus: Some(true),
                            selection: Some(range)
                        })
                        .await;
                }
            }
            return Ok(None);
        }

        // Unlike the Refactor code action (which offers nothing when it can't
        // help), this always answers: `{"edits": [...]}` or `{"reason": "..."}`,
        // so the editor's explicit "Stabilize Selection" can say why.
        if params.command == "cpclib.stabilizeEdits" {
            let Some(arg) = params.arguments.into_iter().next()
            else {
                return Ok(None);
            };
            let uri = arg
                .get("uri")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<Url>().ok());
            let range = arg
                .get("range")
                .and_then(|v| serde_json::from_value::<Range>(v.clone()).ok());
            let (Some(uri), Some(range)) = (uri, range)
            else {
                return Ok(None);
            };
            let Some(document) = self.load_document(&uri)
            else {
                return Ok(Some(
                    serde_json::json!({ "reason": "the document isn't open" })
                ));
            };
            let line_count = document.text().lines().count();
            let Some((start_line, end_line)) =
                crate::basm::command::line_range_from_selection(range, line_count)
            else {
                return Ok(Some(
                    serde_json::json!({ "reason": "the selection is empty" })
                ));
            };
            let asm_analyzer = Arc::clone(&self.asm_analyzer);
            let result = tokio::task::spawn_blocking(move || {
                asm_analyzer.stabilize_text_edits(&document, start_line, end_line)
            })
            .await;
            return Ok(Some(match result {
                Ok(Ok(edits)) => serde_json::json!({ "edits": edits }),
                Ok(Err(reason)) => serde_json::json!({ "reason": reason }),
                Err(_) => serde_json::json!({ "reason": "the analysis crashed" })
            }));
        }

        if params.command == "cpclib.cycleCountForSelection" {
            let Some(arg) = params.arguments.into_iter().next()
            else {
                return Ok(None);
            };
            let uri = arg
                .get("uri")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<Url>().ok());
            let range = arg
                .get("range")
                .and_then(|v| serde_json::from_value::<Range>(v.clone()).ok());
            let (Some(uri), Some(range)) = (uri, range)
            else {
                return Ok(None);
            };

            // Use the open document when available, else load from disk -
            // mirrors `document_for_call_hierarchy_item`'s fallback.
            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };

            let summary = self
                .asm_analyzer
                .cycle_count_for_selection(&document, range);
            return Ok(summary.map(|s| serde_json::to_value(s).unwrap_or(serde_json::Value::Null)));
        }

        if params.command == "cpclib.fileRegions" {
            // A binary file (.sna/.cpr) - never one of the text documents
            // `load_document` tracks, so the bytes are read straight off
            // disk rather than through the document cache.
            let Some(arg) = params.arguments.into_iter().next()
            else {
                return Ok(None);
            };
            let Some(path) = arg
                .get("uri")
                .and_then(|v| v.as_str())
                .and_then(|s| Url::parse(s).ok())
                .and_then(|uri| uri.to_file_path().ok())
                .and_then(|p| camino::Utf8PathBuf::from_path_buf(p).ok())
            else {
                return Ok(None);
            };
            let Ok(bytes) = fs_err::read(&path)
            else {
                return Ok(Some(serde_json::json!({ "regions": [] })));
            };
            let regions = crate::fileformat::file_regions(&path, &bytes);
            return Ok(Some(serde_json::json!({ "regions": regions })));
        }

        if params.command == "cpclib.registersAtPosition" {
            let Some(arg) = params.arguments.into_iter().next()
            else {
                return Ok(None);
            };
            let uri = arg
                .get("uri")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<Url>().ok());
            let position = arg
                .get("position")
                .and_then(|v| serde_json::from_value::<Position>(v.clone()).ok());
            let (Some(uri), Some(position)) = (uri, position)
            else {
                return Ok(None);
            };

            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };

            let registers = self.asm_analyzer.all_registers_at(&document, position);
            return Ok(
                registers.map(|r| serde_json::to_value(r).unwrap_or(serde_json::Value::Null))
            );
        }

        if params.command == "cpclib.removeUnusedParameter" {
            let Some(arg) = params.arguments.into_iter().next()
            else {
                return Ok(None);
            };
            let uri = arg
                .get("uri")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<Url>().ok());
            let kind = arg.get("kind").and_then(|v| v.as_str()).and_then(|s| {
                match s {
                    "macro" => Some(crate::basm::remove_parameter::RemoveParameterKind::Macro),
                    "function" => {
                        Some(crate::basm::remove_parameter::RemoveParameterKind::Function)
                    },
                    _ => None
                }
            });
            let owner_name = arg
                .get("ownerName")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let param_index = arg
                .get("paramIndex")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);

            let (Some(uri), Some(kind), Some(owner_name), Some(param_index)) =
                (uri, kind, owner_name, param_index)
            else {
                return Ok(None);
            };
            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };

            let target = match self.asm_analyzer.resolve_remove_parameter_target(
                &document,
                kind,
                &owner_name,
                param_index
            ) {
                Ok(t) => t,
                Err(blocker) => {
                    report_removal_blockers(&self.client, &owner_name, &[*blocker]).await;
                    return Ok(None);
                }
            };

            match self
                .remove_unused_parameter_across_workspace(&uri, &document, &target)
                .await
            {
                RemoveParameterOutcome::Blocked(blockers) => {
                    report_removal_blockers(&self.client, &owner_name, &blockers).await;
                },
                RemoveParameterOutcome::Ready(edit) => {
                    let file_count = edit.changes.as_ref().map_or(0, |c| c.len());
                    match self.client.apply_edit(edit).await {
                        Ok(response) if response.applied => {
                            self.client
                                .show_message(
                                    MessageType::INFO,
                                    format!(
                                        "Removed unused parameter '{}' from '{owner_name}' and \
                                         updated call sites across {file_count} file(s) under \
                                         the workspace root. If any Z80 source lives outside \
                                         this workspace root, verify it separately.",
                                        target.param_name
                                    )
                                )
                                .await;
                        },
                        Ok(response) => {
                            self.client
                                .show_message(
                                    MessageType::ERROR,
                                    format!(
                                        "The edit to remove '{}' from '{owner_name}' was not \
                                         applied{}.",
                                        target.param_name,
                                        response
                                            .failure_reason
                                            .map(|r| format!(": {r}"))
                                            .unwrap_or_default()
                                    )
                                )
                                .await;
                        },
                        Err(_) => {
                            self.client
                                .show_message(
                                    MessageType::ERROR,
                                    "Failed to apply the edit to the client."
                                )
                                .await;
                        }
                    }
                }
            }
            return Ok(None);
        }

        if params.command == crate::basm::peephole::ANALYZE_COMMAND {
            let mut arguments = params.arguments.into_iter();
            let Some(uri) = arguments
                .next()
                .and_then(|v| v.as_str().and_then(|s| s.parse::<Url>().ok()))
            else {
                return Ok(None);
            };
            // A second argument narrows the *report* to a selection. Anything
            // unparseable is treated as "no selection" rather than as an
            // error: the useful thing to do with a malformed range is still to
            // analyse the file.
            let scope = arguments
                .next()
                .and_then(|v| serde_json::from_value::<Range>(v).ok());

            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };
            self.asm_analyzer.request_peephole(&uri, scope);

            // An open document already shows a full set of diagnostics;
            // replacing them with peephole-only findings would silently drop
            // the rest. A file the editor never opened has nothing to
            // preserve, so it gets the cheap scan - which matters because
            // that one skips assembling a project file on its own, and a
            // client-driven project sweep is almost entirely such files.
            let open = self.documents.contains_key(&uri);
            let diagnostics = if open {
                // Always the full treatment: `request_peephole` just above
                // already marked this exact document `peephole_wanted`,
                // which `analyze_for_activity` treats as an explicit ask
                // that overrides activity-gating regardless - passing `true`
                // here is just the more direct way to say so.
                compute_diagnostics(
                    &self.asm_analyzer,
                    &self.build_analyzer,
                    &self.basic_analyzer,
                    &self.csl_analyzer,
                    &document,
                    &self.workspace_roots(),
                    &self.build_error_diagnostics,
                    true
                )
            }
            else {
                self.asm_analyzer.peephole_scan(&document)
            };
            // Where each finding is, not just how many - a count alone leaves
            // the user to go looking. Warnings only: this module also emits an
            // INFORMATION notice when address-aware analysis had to sit out,
            // and that is not an optimization to jump to.
            let findings: Vec<serde_json::Value> = diagnostics
                .iter()
                .filter(|d| {
                    d.source.as_deref() == Some(crate::basm::peephole::DIAGNOSTIC_SOURCE)
                        && d.severity == Some(DiagnosticSeverity::WARNING)
                })
                .map(|d| {
                    serde_json::json!({
                        "uri": uri.to_string(),
                        "line": d.range.start.line,
                        "character": d.range.start.character,
                        "message": d.message
                    })
                })
                .collect();
            self.publish_diagnostics(uri, diagnostics).await;
            return Ok(Some(serde_json::json!(findings)));
        }

        if params.command == crate::basm::peephole::CLEAR_COMMAND {
            // No argument means "everywhere" - the natural reading of a
            // palette command with nothing selected.
            let uri = params
                .arguments
                .into_iter()
                .next()
                .and_then(|v| v.as_str().and_then(|s| s.parse::<Url>().ok()));
            self.asm_analyzer.clear_peephole_request(uri.as_ref());

            // Re-publish so the diagnostics actually disappear: nothing else
            // will ask for this document until the user next edits it.
            let refresh: Vec<Url> = match uri {
                Some(uri) => vec![uri],
                None => self.documents.iter().map(|e| e.key().clone()).collect()
            };
            for target in refresh {
                if let Some(document) = self.load_document(&target) {
                    self.analyze_document(&document).await;
                }
            }
            return Ok(None);
        }

        if params.command == crate::basm::peephole::FIX_ALL_COMMAND {
            let Some(uri) = params
                .arguments
                .into_iter()
                .next()
                .and_then(|v| v.as_str().and_then(|s| s.parse::<Url>().ok()))
            else {
                return Ok(None);
            };
            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };

            let Some((edit, count)) = self.asm_analyzer.fix_all_peephole_edit(&document)
            else {
                return Ok(None);
            };
            match self.client.apply_edit(edit).await {
                Ok(response) if response.applied => {
                    self.client
                        .show_message(
                            MessageType::INFO,
                            format!(
                                "Applied {count} peephole-optimization fix{}.",
                                if count == 1 { "" } else { "es" }
                            )
                        )
                        .await;
                },
                Ok(response) => {
                    self.client
                        .show_message(
                            MessageType::ERROR,
                            format!(
                                "The peephole-optimization fixes were not applied{}.",
                                response
                                    .failure_reason
                                    .map(|r| format!(": {r}"))
                                    .unwrap_or_default()
                            )
                        )
                        .await;
                },
                Err(_) => {
                    self.client
                        .show_message(
                            MessageType::ERROR,
                            "Failed to apply the edit to the client."
                        )
                        .await;
                }
            }
            return Ok(None);
        }

        if params.command == "cpclib.getTargetsForFile" {
            let mut args = params.arguments.into_iter();
            let build_uri_str = args.next().and_then(|v| v.as_str().map(|s| s.to_string()));
            let source_path_str = args.next().and_then(|v| v.as_str().map(|s| s.to_string()));
            let (Some(build_uri_str), Some(source_path_str)) = (build_uri_str, source_path_str)
            else {
                return Ok(Some(serde_json::json!([])));
            };
            let Ok(build_uri) = build_uri_str.parse::<Url>()
            else {
                return Ok(Some(serde_json::json!([])));
            };
            let source_path = camino::Utf8PathBuf::from(source_path_str);

            let targets: Vec<String> = match self.load_document(&build_uri) {
                Some(doc) => self.build_analyzer.targets_referencing(&doc, &source_path),
                None => vec![]
            };
            return Ok(Some(serde_json::json!(targets)));
        }

        // The editor's red dot, written into the source. Arguments are
        // `[uri, line (0-based), enable]`; the reply is a single `TextEdit`
        // for the client to apply, or `null` when the line cannot carry one
        // (nothing executes on it) or already says what is being asked for.
        //
        // The client could not compute this itself: deciding where the first
        // *instruction* on a line starts means knowing whether the word at the
        // front is a label or a mnemonic, which in basm is a parsing question,
        // not a lexical one.
        if params.command == "cpclib.breakpointEdit" {
            let mut args = params.arguments.into_iter();
            let uri = args
                .next()
                .and_then(|v| v.as_str().and_then(|s| Url::parse(s).ok()));
            let line = args.next().and_then(|v| v.as_u64()).map(|l| l as u32);
            let enable = args.next().and_then(|v| v.as_bool()).unwrap_or(true);
            // the red dot's condition (null: none), from an editor that says
            let condition: Option<Option<String>> =
                args.next().map(|v| v.as_str().map(str::to_owned));
            let (Some(uri), Some(line)) = (uri, line)
            else {
                return Ok(None);
            };
            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };
            let edit = crate::basm::breakpoint::breakpoint_edit(
                &self.asm_analyzer,
                &document,
                line,
                enable,
                condition.as_ref().map(|condition| condition.as_deref())
            );
            return Ok(edit.map(|e| serde_json::json!(e)));
        }

        // Which lines of a file already carry a `breakpoint` directive, so the
        // editor can draw their red dots when it opens the file rather than
        // only after a click. Argument: `[uri]`.
        // The rules of a build file that end in an emulator command, so the
        // editor can offer a list instead of asking the user to remember rule
        // names. Argument: `[buildFileUri]`, or none for every open build file.
        if params.command == "cpclib.getDebuggableRules" {
            let build_files: Vec<std::path::PathBuf> = match params
                .arguments
                .first()
                .and_then(|v| v.as_str())
                .and_then(|s| Url::parse(s).ok())
                .and_then(|u| u.to_file_path().ok())
            {
                Some(path) => vec![path],
                None => {
                    // Assembly files count too: a project small enough not to
                    // want a separate build file keeps its rules in its
                    // source's own `#!bndbuild` comments, and those are still
                    // rules. `debuggable_rules` reads either shape, and
                    // answers nothing for a file with no block - so offering
                    // every open assembly file costs a read and no wrong
                    // entries.
                    self.documents
                        .iter()
                        .filter(|entry| {
                            matches!(
                                entry.value().doc_type,
                                DocumentType::BuildFile | DocumentType::Assembly
                            )
                        })
                        .filter_map(|entry| entry.key().to_file_path().ok())
                        .collect()
                }
            };

            let rules: Vec<serde_json::Value> = build_files
                .into_iter()
                .flat_map(|file| {
                    cpclib_dap::launch::debuggable_rules(&file)
                        .into_iter()
                        .map(move |rule| {
                            serde_json::json!({
                                "rule": rule,
                                "buildFile": file.to_string_lossy()
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            return Ok(Some(serde_json::json!(rules)));
        }

        // Every directive of a file with its condition (`[{line, condition}]`),
        // for the editor to draw each red dot with it. Argument: `[uri]`.
        if params.command == "cpclib.breakpointDirectives" {
            let Some(uri) = params
                .arguments
                .into_iter()
                .next()
                .and_then(|v| v.as_str().and_then(|s| Url::parse(s).ok()))
            else {
                return Ok(None);
            };
            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };
            let directives: Vec<serde_json::Value> =
                crate::basm::breakpoint::breakpoint_directives(&self.asm_analyzer, &document)
                    .into_iter()
                    .map(|(line, condition)| serde_json::json!({ "line": line, "condition": condition }))
                    .collect();
            return Ok(Some(serde_json::json!(directives)));
        }

        if params.command == "cpclib.breakpointLines" {
            let Some(uri) = params
                .arguments
                .into_iter()
                .next()
                .and_then(|v| v.as_str().and_then(|s| Url::parse(s).ok()))
            else {
                return Ok(None);
            };
            let Some(document) = self.load_document(&uri)
            else {
                return Ok(None);
            };
            let lines = crate::basm::breakpoint::breakpoint_lines(&self.asm_analyzer, &document);
            return Ok(Some(serde_json::json!(lines)));
        }

        if params.command == "cpclib.getEmbeddedBndbuildFiles" {
            // Instant: just reads `embedded_bndbuild_index`, already kept
            // current by `analyze_document`/`did_change` - see that field's
            // own doc comment for why this deliberately doesn't scan the
            // workspace fresh on every call (`Ctrl+Shift+B` needs this back
            // fast, every time it's pressed).
            let files: Vec<serde_json::Value> = self
                .embedded_bndbuild_index
                .iter()
                .map(|entry| {
                    serde_json::json!({
                        "uri": entry.key().to_string(),
                        "targets": entry.value()
                    })
                })
                .collect();
            return Ok(Some(serde_json::json!(files)));
        }

        if params.command == "cpclib.findUnreferencedLabels" {
            let Some(uri) = params
                .arguments
                .into_iter()
                .next()
                .and_then(|v| v.as_str().and_then(|s| Url::parse(s).ok()))
            else {
                return Ok(None);
            };
            let unreferenced = self.find_unreferenced_labels_in_workspace(&uri).await;
            let findings: Vec<serde_json::Value> = unreferenced
                .into_iter()
                .map(|(name, location)| {
                    serde_json::json!({
                        "name": name,
                        "uri": location.uri.to_string(),
                        "line": location.range.start.line,
                        "character": location.range.start.character
                    })
                })
                .collect();
            return Ok(Some(serde_json::json!(findings)));
        }

        if params.command != "cpclib.getTargets" {
            return Ok(None);
        }

        let uri_str = params
            .arguments
            .into_iter()
            .next()
            .and_then(|v| v.as_str().map(|s| s.to_string()));

        let Some(uri_str) = uri_str
        else {
            return Ok(Some(serde_json::json!([])));
        };
        let Ok(uri) = uri_str.parse::<Url>()
        else {
            return Ok(Some(serde_json::json!([])));
        };

        // Use cached document if available; otherwise read from disk.
        let targets: Vec<String> = match self.load_document(&uri) {
            Some(doc) => {
                self.build_analyzer
                    .target_symbols(&doc)
                    .into_iter()
                    .map(|s| s.name)
                    .collect()
            },
            None => vec![]
        };

        Ok(Some(serde_json::json!(targets)))
    }

    async fn code_action(&self, params: CodeActionParams) -> Result<Option<CodeActionResponse>> {
        let uri = params.text_document.uri;
        let range = params.range;

        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };
        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let build_analyzer = Arc::clone(&self.build_analyzer);
        let basic_analyzer = Arc::clone(&self.basic_analyzer);

        // Same class of bug already fixed for `spawn_deferred_analysis`/
        // `semantic_tokens_full`/`hover`: the peephole quickfix path
        // (`Assembly`'s `code_actions`) reaches `dry_run_env_cached_checked`
        // - a real assemble on a cache miss - plus, for address-shaped
        // quickfixes, a workspace-wide include-graph walk. Left inline this
        // ran synchronously on a shared async worker thread every time the
        // editor asks for available quick fixes (which VS Code does
        // proactively, not just on click).
        let start = std::time::Instant::now();
        let actions: Vec<CodeAction> = match tokio::task::spawn_blocking(move || {
            match document.doc_type {
                DocumentType::Assembly => asm_analyzer.code_actions(&document, range),
                DocumentType::Basic | DocumentType::CatartBasic => {
                    basic_analyzer.code_actions(&document, range)
                },
                DocumentType::BuildFile => build_analyzer.code_actions(&document, range),
                _ => vec![]
            }
        })
        .await
        {
            Ok(actions) => actions,
            Err(_join_error) => return Ok(None)
        };
        tracing::debug!("Code action request for {} took {:?}", uri, start.elapsed());

        if actions.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            actions
                .into_iter()
                .map(CodeActionOrCommand::CodeAction)
                .collect()
        ))
    }

    async fn semantic_tokens_full(
        &self,
        params: SemanticTokensParams
    ) -> Result<Option<SemanticTokensResult>> {
        let uri = params.text_document.uri;
        tracing::debug!("Semantic tokens request for {}", uri);

        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };
        let version = document.version;

        // A newer edit may already have superseded this exact version by
        // the time this request is even reaching us - if so, and a
        // previous, non-superseded call already left us a real answer,
        // re-serve that instead of paying for a recomputation whose result
        // is already moot: the fresher version either already has its own
        // answer in flight or will be requested again very soon regardless,
        // which is exactly the eventually-consistent flow LSP clients
        // already expect from `semanticTokens/full` (no built-in
        // synchronization between overlapping requests). See the
        // `spawn_blocking` closure below for why re-parsing can't simply be
        // made cheaper here the way it was for completion.
        if self
            .pending_versions
            .get(&uri)
            .is_some_and(|v| *v != version)
            && let Some(cached) = self.last_semantic_tokens.get(&uri)
        {
            return Ok(Some(SemanticTokensResult::Tokens(SemanticTokens {
                result_id: None,
                data: (*cached.value()).to_vec()
            })));
        }

        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let build_analyzer = Arc::clone(&self.build_analyzer);
        let basic_analyzer = Arc::clone(&self.basic_analyzer);
        let csl_analyzer = Arc::clone(&self.csl_analyzer);
        let pending_versions = Arc::clone(&self.pending_versions);
        let last_semantic_tokens = Arc::clone(&self.last_semantic_tokens);
        let cache_key = uri.clone();

        // Same class of bug `spawn_deferred_analysis` already fixed for
        // diagnostics, in a handler that fix never touched: this used to
        // compute tokens directly, inline, on whichever async worker thread
        // picked up this request - real work (an AST walk per file, more for
        // a large one) with no yield point, run synchronously on the same
        // shared runtime `Server::serve`'s own message-reading loop lives
        // on. The editor requests this immediately for every newly-opened
        // document, not debounced the way diagnostics are - so a workspace-
        // restore burst means dozens of these landing back to back, each one
        // blocking everything else (including reading the *next* message off
        // stdin) for as long as it takes. Confirmed directly: reproducing a
        // real `didOpen` + `semanticTokens/full` burst outside VS Code
        // entirely (bypassing any client-side explanation) still stalled for
        // many seconds until this was also moved off the async pool.
        //
        // Measured on a real 3755-line file (birthtro's `PlayerAkg.asm`,
        // release build): ~346ms/call when `document.version` bumps on
        // every call (today's real per-keystroke path - VS Code requests
        // this on essentially every edit across the whole file, not
        // debounced), versus ~4.6ms/call once already parsed at that exact
        // version - ~99% of the real cost is `parse_document` re-parsing
        // from scratch, since `parse_cache` is keyed by exact version.
        // Unlike completion's fix for the identical root cause
        // (`ParseFreshness::ToleratesStale`, `parse_document_for_completion`),
        // token *positions* can't tolerate a stale parse - a stale AST's
        // line/column layout drifts from the live text on nearly any edit,
        // so reusing one would paint highlighting on the wrong characters,
        // not just show slightly outdated data. Hence the supersede check
        // above (and again below) instead: skip the computation entirely
        // once its answer is already moot, rather than trying to make the
        // computation itself cheaper.
        let start = std::time::Instant::now();
        let data = match tokio::task::spawn_blocking(move || {
            // Re-checked here: time may have passed waiting in the blocking
            // pool's own queue, during which an even newer edit could have
            // arrived.
            if pending_versions
                .get(&cache_key)
                .is_some_and(|v| *v != version)
                && let Some(cached) = last_semantic_tokens.get(&cache_key)
            {
                return (*cached.value()).to_vec();
            }
            let data = if document.doc_type == DocumentType::Csl {
                csl_analyzer.semantic_tokens(&document)
            }
            else {
                dispatch_by_doc_type(
                    &document,
                    vec![],
                    |doc| asm_analyzer.semantic_tokens(doc),
                    |doc| build_analyzer.semantic_tokens(doc),
                    |doc| basic_analyzer.semantic_tokens(doc)
                )
            };
            last_semantic_tokens.insert(cache_key, Arc::new(data.clone()));
            data
        })
        .await
        {
            Ok(data) => data,
            Err(_join_error) => return Ok(None)
        };
        tracing::debug!(
            "Semantic tokens request for {} took {:?}",
            uri,
            start.elapsed()
        );

        if !data.is_empty() {
            return Ok(Some(SemanticTokensResult::Tokens(SemanticTokens {
                result_id: None,
                data
            })));
        }

        Ok(None)
    }

    async fn formatting(&self, params: DocumentFormattingParams) -> Result<Option<Vec<TextEdit>>> {
        let uri = params.text_document.uri;
        tracing::debug!("Formatting request for {}", uri);

        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };

        if document.doc_type == DocumentType::Assembly {
            // Load the project/user config file, reporting any parse error to the client.
            let base_opt = match cpclib_asmfmt::find_config_file() {
                None => cpclib_asmfmt::AsmFormatOptions::default(),
                Some(path) => {
                    match cpclib_asmfmt::load_config_from(&path) {
                        Ok(cfg) => cfg,
                        Err(e) => {
                            self.client
                                .show_message(
                                    MessageType::ERROR,
                                    format!("basm-fmt config error: {e}")
                                )
                                .await;
                            cpclib_asmfmt::AsmFormatOptions::default()
                        }
                    }
                },
            };
            // Let the editor's tab-size setting override the config's indent_size.
            let opt = cpclib_asmfmt::AsmFormatOptions {
                indent_size: params.options.tab_size as usize,
                ..base_opt
            };
            let asm_analyzer = Arc::clone(&self.asm_analyzer);
            // Same class of bug already fixed for `hover`/`document_symbol`/
            // etc: formatting re-tokenizes the whole file.
            return match tokio::task::spawn_blocking(move || asm_analyzer.format(&document, &opt))
                .await
            {
                Ok(edits) => Ok(edits),
                Err(_join_error) => Ok(None)
            };
        }
        if matches!(
            document.doc_type,
            DocumentType::Basic | DocumentType::CatartBasic
        ) {
            let basic_analyzer = Arc::clone(&self.basic_analyzer);
            return match tokio::task::spawn_blocking(move || basic_analyzer.format(&document)).await
            {
                Ok(edits) => Ok(edits),
                Err(_join_error) => Ok(None)
            };
        }
        Ok(None)
    }

    async fn document_color(&self, params: DocumentColorParams) -> Result<Vec<ColorInformation>> {
        let uri = params.text_document.uri;
        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(Vec::new());
        };

        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let basic_analyzer = Arc::clone(&self.basic_analyzer);
        // Same class of bug already fixed for `hover`/`document_symbol`/etc,
        // run inline on the async thread until now.
        match tokio::task::spawn_blocking(move || {
            match document.doc_type {
                DocumentType::Assembly => asm_analyzer.document_colors(&document),
                DocumentType::Basic | DocumentType::CatartBasic => {
                    basic_analyzer.document_colors(&document)
                },
                _ => Vec::new()
            }
        })
        .await
        {
            Ok(colors) => Ok(colors),
            Err(_join_error) => Ok(Vec::new())
        }
    }

    async fn color_presentation(
        &self,
        params: ColorPresentationParams
    ) -> Result<Vec<ColorPresentation>> {
        let uri = params.text_document.uri;
        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(Vec::new());
        };

        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let basic_analyzer = Arc::clone(&self.basic_analyzer);
        match tokio::task::spawn_blocking(move || {
            match document.doc_type {
                DocumentType::Assembly => {
                    asm_analyzer.color_presentations(&document, params.color, params.range)
                },
                DocumentType::Basic | DocumentType::CatartBasic => {
                    basic_analyzer.color_presentations(params.color, params.range)
                },
                _ => Vec::new()
            }
        })
        .await
        {
            Ok(presentations) => Ok(presentations),
            Err(_join_error) => Ok(Vec::new())
        }
    }

    async fn on_type_formatting(
        &self,
        params: DocumentOnTypeFormattingParams
    ) -> Result<Option<Vec<TextEdit>>> {
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;

        if params.ch != "\n" {
            return Ok(None);
        }
        let Some(document) = self.documents.get(&uri).map(|d| d.value().clone())
        else {
            return Ok(None);
        };

        let asm_analyzer = Arc::clone(&self.asm_analyzer);
        let basic_analyzer = Arc::clone(&self.basic_analyzer);
        // Fires on essentially every Enter keystroke in a BASIC (or
        // embedded-BASIC) document - same class of bug already fixed for
        // `hover`/`document_symbol`/etc.
        match tokio::task::spawn_blocking(move || {
            match document.doc_type {
                // Continue BASIC line numbering on the new line.
                DocumentType::Basic | DocumentType::CatartBasic => {
                    basic_analyzer.on_type_newline(&document, position)
                },
                // Same, but for BASIC embedded in a LOCOMOTIVE block.
                DocumentType::Assembly => asm_analyzer.on_type_newline(&document, position),
                _ => None
            }
        })
        .await
        {
            Ok(edits) => Ok(edits),
            Err(_join_error) => Ok(None)
        }
    }
}

/// The VS Code extension and the server both name commands, and the two name
/// spaces are not allowed to overlap.
#[cfg(test)]
mod vscode_command_tests {
    use super::*;

    /// `vscode-languageclient` registers a bridge command for every name the
    /// server advertises in `executeCommandProvider`. A `registerCommand` in
    /// the extension using one of those same names throws "command already
    /// exists", which aborts `client.start()` entirely - so the *next* thing
    /// the user does reports "Client is not running", and nothing points at
    /// the duplicate name that actually caused it.
    ///
    /// This has now happened twice (`cpclib.runRule`, then the peephole
    /// commands), and the symptom never resembles the cause. Extension-side
    /// ids therefore differ from the server-side ones they forward to
    /// (`cpclib.findPeepholeInFile` -> `cpclib.analyzePeephole`), and this
    /// test holds that line by reading the extension's own manifest.
    #[test]
    fn no_advertised_command_is_also_registered_by_the_vscode_extension() {
        let manifest =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../cpclib-vscode/package.json");
        let Ok(text) = std::fs::read_to_string(&manifest)
        else {
            // The extension is not part of every checkout; nothing to check.
            return;
        };
        let json: serde_json::Value =
            serde_json::from_str(&text).expect("the extension manifest must be valid JSON");

        let contributed: Vec<&str> = json["contributes"]["commands"]
            .as_array()
            .map(|commands| {
                commands
                    .iter()
                    .filter_map(|c| c["command"].as_str())
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            !contributed.is_empty(),
            "the manifest declares no commands - the shape this test reads must have changed"
        );

        // `cpclib.runRule` is the documented exception: the extension
        // contributes it (so it appears in the palette) but deliberately does
        // *not* `registerCommand` it, leaving the bridge to handle it.
        let clashes: Vec<&&str> = contributed
            .iter()
            .filter(|c| **c != "cpclib.runRule" && EXECUTE_COMMANDS.contains(c))
            .collect();
        assert!(
            clashes.is_empty(),
            "these ids are both advertised by the server and contributed by the extension, \
             which aborts the client start: {clashes:?}"
        );
    }
}

#[cfg(test)]
mod peephole_command_tests {
    use tower_lsp::LspService;

    use super::*;

    fn init_params() -> InitializeParams {
        InitializeParams {
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            // `root_path` is deprecated in favor of `root_uri` (itself
            // deprecated in favor of `workspace_folders`) - leaving both
            // out of this literal lets `..Default::default()` fill them
            // with `None` without naming the deprecated field.
            ..Default::default()
        }
    }

    /// The command answers with *where*, not just how many.
    ///
    /// A count on its own is not actionable - it leaves the user to go looking
    /// for something the analysis already located exactly. The client turns
    /// these into `file:line` labels and a jumpable list, so the positions have
    /// to survive the round trip.
    #[tokio::test]
    async fn analyze_reports_the_location_of_every_finding() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        backend.initialize(init_params()).await.unwrap();

        let uri = crate::test_support::file_uri("t.asm");
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".into(),
                    version: 1,
                    // `ld b, b` on line 2 (0-based 1) is a no-op the built-in
                    // rules recognise; the `jp` gives the address-aware rules
                    // something to be quiet about.
                    text: "org 0x4000\n ld b, b\n jp done\ndone\n ret\n".into()
                }
            })
            .await;

        let result = backend
            .execute_command(ExecuteCommandParams {
                command: crate::basm::peephole::ANALYZE_COMMAND.to_string(),
                arguments: vec![serde_json::json!(uri.to_string())],
                work_done_progress_params: WorkDoneProgressParams::default()
            })
            .await
            .unwrap()
            .expect("the command must answer");

        // Two: the redundant `ld b, b`, and the `jp` that reaches as a `jr`
        // now that the file is short enough to have real addresses.
        let findings = result.as_array().expect("an array of findings");
        assert_eq!(findings.len(), 2, "{findings:?}");
        assert!(
            findings
                .iter()
                .all(|f| f["uri"] == serde_json::json!(uri.to_string())),
            "{findings:?}"
        );
        let lines: Vec<&serde_json::Value> = findings.iter().map(|f| &f["line"]).collect();
        assert_eq!(lines, vec![&serde_json::json!(1), &serde_json::json!(2)]);
        assert!(
            findings[0]["message"]
                .as_str()
                .is_some_and(|m| m.contains("ld b,b") || m.contains("ld b, b")),
            "{findings:?}"
        );
    }

    /// The "addresses unavailable" notice shares this module's diagnostic
    /// source but is not an optimization - counting it told the user there
    /// were findings to jump to when there were none.
    #[tokio::test]
    async fn the_skipped_analysis_notice_is_not_reported_as_a_finding() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        backend.initialize(init_params()).await.unwrap();

        // An unresolvable `include` means the assemble never completes, so no
        // address is trustworthy: `jp2jr` must stay quiet and the notice is
        // all that is left.
        let uri = crate::test_support::file_uri("nowhere/t.asm");
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".into(),
                    version: 1,
                    text: "    include \"no_such_file.asm\"\nstart\n jp target\ntarget\n ret\n"
                        .into()
                }
            })
            .await;

        let result = backend
            .execute_command(ExecuteCommandParams {
                command: crate::basm::peephole::ANALYZE_COMMAND.to_string(),
                arguments: vec![serde_json::json!(uri.to_string())],
                work_done_progress_params: WorkDoneProgressParams::default()
            })
            .await
            .unwrap()
            .expect("the command must answer");

        assert_eq!(
            result.as_array().map(|a| a.len()),
            Some(0),
            "the notice is not something to jump to: {result:?}"
        );
    }
}

#[cfg(test)]
mod did_change_debounce_tests {
    use tower_lsp::LspService;

    use super::*;

    fn init_params() -> InitializeParams {
        InitializeParams {
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            // `root_path` is deprecated in favor of `root_uri` (itself
            // deprecated in favor of `workspace_folders`) - leaving both
            // out of this literal lets `..Default::default()` fill them
            // with `None` without naming the deprecated field.
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn rapid_edits_leave_only_the_latest_version_pending() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        backend.initialize(init_params()).await.unwrap();

        let uri = crate::test_support::file_uri("t.asm");
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "    ld a, 1\n".to_string()
                }
            })
            .await;

        // Fire a burst of rapid edits, all comfortably inside one debounce
        // window - this is the scenario a real editor produces while the
        // user is actively typing.
        for v in 2..=5 {
            backend
                .did_change(DidChangeTextDocumentParams {
                    text_document: VersionedTextDocumentIdentifier {
                        uri: uri.clone(),
                        version: v
                    },
                    content_changes: vec![TextDocumentContentChangeEvent {
                        range: None,
                        range_length: None,
                        text: format!("    ld a, {v}\n")
                    }]
                })
                .await;
        }

        // `pending_versions` must reflect only the *last* requested version
        // immediately - this is exactly what lets the four earlier-
        // scheduled debounce tasks recognize they've been superseded and
        // no-op instead of racing to publish stale diagnostics.
        assert_eq!(backend.pending_versions.get(&uri).map(|v| *v), Some(5));
        // The document text itself is updated synchronously, independent of
        // the debounce (hover/completion must never see a stale edit).
        assert_eq!(backend.documents.get(&uri).unwrap().version, 5);

        // Let every spawned debounce task (the four superseded ones and the
        // one live one) run to completion - must not panic/deadlock under
        // this rapid-fire burst.
        tokio::time::sleep(DID_CHANGE_DEBOUNCE + Duration::from_millis(150)).await;
        assert_eq!(backend.pending_versions.get(&uri).map(|v| *v), Some(5));
    }

    #[tokio::test]
    async fn did_close_evicts_the_pending_version() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        backend.initialize(init_params()).await.unwrap();

        let uri = crate::test_support::file_uri("t.asm");
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "    ld a, 1\n".to_string()
                }
            })
            .await;
        backend
            .did_change(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: uri.clone(),
                    version: 2
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: "    ld a, 2\n".to_string()
                }]
            })
            .await;
        assert!(backend.pending_versions.get(&uri).is_some());

        backend
            .did_close(DidCloseTextDocumentParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await;
        assert!(backend.pending_versions.get(&uri).is_none());
    }
}

#[cfg(test)]
mod load_document_tests {
    use tower_lsp::LspService;

    use super::*;

    #[tokio::test]
    async fn returns_the_open_in_memory_document_when_present() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();

        let uri = crate::test_support::file_uri("open.asm");
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 3,
                    text: "    ld a, 1\n".to_string()
                }
            })
            .await;

        let doc = backend.load_document(&uri).expect("document is open");
        assert_eq!(doc.version, 3);
    }

    #[tokio::test]
    async fn falls_back_to_reading_the_file_from_disk_when_not_open() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();

        let tmp = camino_tempfile::tempdir().unwrap();
        let path = tmp.path().join("disk.asm");
        std::fs::write(&path, "    ld a, 2\n").unwrap();
        let uri = Url::from_file_path(&path).unwrap();

        let doc = backend
            .load_document(&uri)
            .expect("document should be read from disk");
        assert_eq!(doc.text(), "    ld a, 2\n");
        // Not a fixed 0 - `disk_file_version` (see `disk_file_version_tests`
        // for why) - the exact value depends on the file's own mtime, so
        // just confirm `load_document` actually uses it rather than a
        // stale hardcoded constant.
        assert_eq!(doc.version, disk_file_version(path.as_std_path()));
    }

    #[tokio::test]
    async fn returns_none_for_a_path_that_does_not_exist() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();

        let uri = crate::test_support::file_uri("does/not/exist.asm");
        assert!(backend.load_document(&uri).is_none());
    }
}

#[cfg(test)]
mod workspace_roots_tests {
    use tower_lsp::LspService;

    use super::*;

    #[tokio::test]
    async fn workspace_roots_survives_a_poisoned_lock() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();

        // Poison the lock the same way a panic while holding it would:
        // acquire a write guard, then unwind without releasing it cleanly.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = backend.workspace_roots.write().unwrap();
            panic!("simulated panic while holding the write lock");
        }));
        assert!(result.is_err());
        assert!(backend.workspace_roots.is_poisoned());

        // Both the read helper and a fresh write must still work instead of
        // panicking on every subsequent call for the rest of the process.
        assert_eq!(backend.workspace_roots(), Vec::<PathBuf>::new());
        *backend
            .workspace_roots
            .write()
            .unwrap_or_else(|e| e.into_inner()) = vec![PathBuf::from("/tmp")];
        assert_eq!(backend.workspace_roots(), vec![PathBuf::from("/tmp")]);
    }
}

#[cfg(test)]
mod warnings_as_errors_tests {
    use super::*;
    use crate::common::document::Document;

    fn assembly_doc(text: &str) -> Document {
        Document::new(crate::test_support::file_uri("t.asm"), text.to_string(), 1)
    }

    /// A WARNING-severity diagnostic (the redundant-accumulator-prefix
    /// warning shipped earlier this session) becomes an ERROR when
    /// `asm.warnings_as_errors` is set, and stays a WARNING otherwise -
    /// proving `compute_diagnostics`'s centralized escalation is wired to
    /// the real per-language config, not a no-op.
    #[test]
    fn escalates_asm_warnings_to_errors_only_when_configured() {
        let doc = assembly_doc("org 0x4000\n cp a, c\n ret\n");
        let asm_analyzer = AssemblyAnalyzer::new();
        let build_analyzer = BuildFileAnalyzer::new();
        let basic_analyzer = BasicAnalyzer::new();
        let csl_analyzer = CslAnalyzer::new();
        let build_error_diagnostics = DashMap::new();

        let diags = compute_diagnostics(
            &asm_analyzer,
            &build_analyzer,
            &basic_analyzer,
            &csl_analyzer,
            &doc,
            &[],
            &build_error_diagnostics,
            true
        );
        assert!(
            diags
                .iter()
                .any(|d| d.severity == Some(DiagnosticSeverity::WARNING)),
            "{diags:?}"
        );

        let mut config = crate::common::config::AsmConfig::default();
        config.warnings_as_errors = true;
        asm_analyzer.set_config(config);
        let diags = compute_diagnostics(
            &asm_analyzer,
            &build_analyzer,
            &basic_analyzer,
            &csl_analyzer,
            &doc,
            &[],
            &build_error_diagnostics,
            true
        );
        assert!(!diags.is_empty(), "{diags:?}");
        assert!(
            diags
                .iter()
                .all(|d| d.severity == Some(DiagnosticSeverity::ERROR)),
            "{diags:?}"
        );
    }

    /// Escalation is per-document-type: turning it on for `asm` must not
    /// affect a bndbuild document in the same backend.
    #[test]
    fn escalation_is_independent_per_language() {
        let asm_analyzer = AssemblyAnalyzer::new();
        let mut asm_config = crate::common::config::AsmConfig::default();
        asm_config.warnings_as_errors = true;
        asm_analyzer.set_config(asm_config);

        let build_analyzer = BuildFileAnalyzer::new();
        let basic_analyzer = BasicAnalyzer::new();
        let csl_analyzer = CslAnalyzer::new();
        let build_error_diagnostics = DashMap::new();

        let mut bnd_doc = Document::new(
            crate::test_support::file_uri("t.bnd"),
            "- dep: missing.asm\n  cmd: basm missing.asm\n".to_string(),
            1
        );
        bnd_doc.doc_type = DocumentType::BuildFile;

        let diags = compute_diagnostics(
            &asm_analyzer,
            &build_analyzer,
            &basic_analyzer,
            &csl_analyzer,
            &bnd_doc,
            &[],
            &build_error_diagnostics,
            true
        );
        assert!(
            diags
                .iter()
                .any(|d| d.severity == Some(DiagnosticSeverity::WARNING)),
            "asm's warnings_as_errors must not leak into a bndbuild document: {diags:?}"
        );
    }
}

#[cfg(test)]
mod initialize_config_tests {
    use futures_util::StreamExt;
    use tower::{Service, ServiceExt};
    use tower_lsp::LspService;

    use super::*;

    /// End-to-end: a malformed `cpclib-lsp.toml` in the workspace root must
    /// be reported to the editor via a real `window/showMessage`
    /// notification (not silently swallowed - see `common::config::LoadedConfig`'s
    /// own doc comment for why), and the server must still finish
    /// initializing and use its usual defaults rather than getting stuck or
    /// crashing.
    #[tokio::test]
    async fn malformed_config_file_is_reported_via_show_message_and_defaults_still_apply() {
        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path()
                .join(crate::common::config::CONFIG_FILE_NAME)
                .as_std_path(),
            "this is not valid toml [[["
        )
        .unwrap();

        let (mut service, socket) = LspService::build(CpcLspBackend::new).finish();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (mut requests, _responses) = socket.split();
            while let Some(request) = requests.next().await {
                if request.method() == "window/showMessage"
                    && let Some(params) = request.params()
                    && let Ok(p) = serde_json::from_value::<ShowMessageParams>(params.clone())
                {
                    let _ = tx.send(p);
                }
            }
        });

        let root_uri = Url::from_file_path(tmp.path().as_std_path()).unwrap();
        let request = tower_lsp::jsonrpc::Request::build("initialize")
            .params(serde_json::json!({
                "capabilities": {},
                "workspaceFolders": [{ "uri": root_uri.to_string(), "name": "root" }]
            }))
            .id(1)
            .finish();
        let _ = service.ready().await.unwrap().call(request).await;

        let msg = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for a showMessage notification")
            .expect("expected a showMessage notification");
        assert_eq!(msg.typ, MessageType::ERROR);
        assert!(
            msg.message
                .contains(crate::common::config::CONFIG_FILE_NAME),
            "{}",
            msg.message
        );

        // Still usable, defaults applied - not a hard failure.
        let backend = service.inner();
        assert!(backend.asm_analyzer.config().case_sensitive);
    }
}

#[cfg(test)]
mod run_basic_tests {
    use futures_util::StreamExt;
    use tower::{Service, ServiceExt};
    use tower_lsp::LspService;

    use super::*;

    /// End-to-end `cpclib.runBasic`: an unsupported `basic.run_emulator`
    /// value must be rejected with a `window/showMessage` ERROR naming the
    /// allowlist, *without* ever reaching the real emulator-launch code
    /// (which would otherwise try to download/install a real emulator in
    /// CI) - exercises the full handler shape (channel, spawn_blocking,
    /// show_message), mirroring `initialize_config_tests`'s harness.
    #[tokio::test]
    async fn unsupported_emulator_is_reported_via_show_message() {
        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path()
                .join(crate::common::config::CONFIG_FILE_NAME)
                .as_std_path(),
            "[basic]\nrun_emulator = \"sugarbox\"\n"
        )
        .unwrap();
        let bas_path = tmp.path().join("prog.bas");
        std::fs::write(bas_path.as_std_path(), "10 PRINT \"HELLO\"\n").unwrap();

        let (mut service, socket) = LspService::build(CpcLspBackend::new).finish();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (mut requests, _responses) = socket.split();
            while let Some(request) = requests.next().await {
                if request.method() == "window/showMessage"
                    && let Some(params) = request.params()
                    && let Ok(p) = serde_json::from_value::<ShowMessageParams>(params.clone())
                {
                    let _ = tx.send(p);
                }
            }
        });

        let root_uri = Url::from_file_path(tmp.path().as_std_path()).unwrap();
        let init_request = tower_lsp::jsonrpc::Request::build("initialize")
            .params(serde_json::json!({
                "capabilities": {},
                "workspaceFolders": [{ "uri": root_uri.to_string(), "name": "root" }]
            }))
            .id(1)
            .finish();
        let _ = service.ready().await.unwrap().call(init_request).await;

        let bas_uri = Url::from_file_path(bas_path.as_std_path()).unwrap();
        let run_request = tower_lsp::jsonrpc::Request::build("workspace/executeCommand")
            .params(serde_json::json!({
                "command": "cpclib.runBasic",
                "arguments": [bas_uri.to_file_path().unwrap().to_string_lossy()]
            }))
            .id(2)
            .finish();
        let _ = service.ready().await.unwrap().call(run_request).await;

        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let msg = rx
                    .recv()
                    .await
                    .expect("expected a showMessage notification");
                if msg.message.contains("sugarbox") {
                    return msg;
                }
            }
        })
        .await
        .expect("timed out waiting for the runBasic showMessage notification");
        assert_eq!(msg.typ, MessageType::ERROR);
        assert!(msg.message.contains("ace"), "{}", msg.message);
    }
}

#[cfg(test)]
mod relativize_diagnostic_messages_tests {
    use super::*;

    fn diag(message: &str) -> Diagnostic {
        Diagnostic {
            message: message.to_string(),
            ..Default::default()
        }
    }

    // basm names files with the system's own separator, so the roots and
    // paths are built as paths, not written with `/`.
    fn path(rel: &str) -> PathBuf {
        crate::test_support::abs(rel)
    }

    fn sep() -> char {
        std::path::MAIN_SEPARATOR
    }

    #[test]
    fn strips_a_configured_root_s_absolute_prefix() {
        let mut diagnostics = vec![diag(&format!(
            "error: Syntax error\n  --> {}:24:5",
            path("home/x/project/src/sna.asm").display()
        ))];
        relativize_diagnostic_messages(&mut diagnostics, &[path("home/x/project")]);
        assert_eq!(
            diagnostics[0].message,
            format!("error: Syntax error\n  --> src{}sna.asm:24:5", sep())
        );
    }

    #[test]
    fn leaves_the_message_untouched_when_no_root_is_configured() {
        let mut diagnostics = vec![diag("--> /home/x/project/src/sna.asm:24:5")];
        relativize_diagnostic_messages(&mut diagnostics, &[]);
        assert_eq!(
            diagnostics[0].message,
            "--> /home/x/project/src/sna.asm:24:5"
        );
    }

    #[test]
    fn leaves_the_message_untouched_when_it_matches_no_configured_root() {
        let mut diagnostics = vec![diag("--> /home/x/project/src/sna.asm:24:5")];
        relativize_diagnostic_messages(&mut diagnostics, &[PathBuf::from("/some/other/root")]);
        assert_eq!(
            diagnostics[0].message,
            "--> /home/x/project/src/sna.asm:24:5"
        );
    }

    #[test]
    fn strips_every_occurrence_across_multiple_configured_roots() {
        let mut diagnostics = vec![diag(&format!(
            "In included file: {}:3:1\n  --> {}:24:5",
            path("home/x/lib/util.asm").display(),
            path("home/x/project/src/sna.asm").display()
        ))];
        relativize_diagnostic_messages(
            &mut diagnostics,
            &[path("home/x/project"), path("home/x/lib")]
        );
        assert_eq!(
            diagnostics[0].message,
            format!(
                "In included file: util.asm:3:1\n  --> src{}sna.asm:24:5",
                sep()
            )
        );
    }
}

#[cfg(test)]
mod build_error_diagnostics_tests {
    use tower_lsp::LspService;

    use super::*;

    fn build_error_diag(message: &str) -> Diagnostic {
        Diagnostic {
            range: Range {
                start: Position {
                    line: 0,
                    character: 0
                },
                end: Position {
                    line: 0,
                    character: 1
                }
            },
            severity: Some(DiagnosticSeverity::ERROR),
            source: Some("bndbuild".to_string()),
            message: message.to_string(),
            ..Default::default()
        }
    }

    /// The core persistence mechanism: `compute_diagnostics` is the one
    /// function every analyze path (`analyze_document`, and `did_change`'s
    /// debounced task) funnels through - proving it merges in a stored
    /// entry proves both call sites keep a build-error diagnostic visible
    /// across a live re-analysis of its own target file, unlike a live
    /// parse-error diagnostic (which only exists when re-analysis itself
    /// finds one).
    #[test]
    fn a_stored_build_error_survives_a_normal_analyze_cycle() {
        let asm_analyzer = AssemblyAnalyzer::new();
        let build_analyzer = BuildFileAnalyzer::new();
        let basic_analyzer = BasicAnalyzer::new();
        let csl_analyzer = CslAnalyzer::new();
        let build_error_diagnostics: DashMap<Url, Vec<Diagnostic>> = DashMap::new();

        let uri = crate::test_support::file_uri("sna.asm");
        let stored = build_error_diag("Build error (from rule 'x'): boom");
        build_error_diagnostics.insert(uri.clone(), vec![stored.clone()]);

        // Clean, valid code - live analysis alone finds nothing.
        let document = Document::new(uri, "org 0x8000\n    ret\n".to_string(), 1);
        let diagnostics = compute_diagnostics(
            &asm_analyzer,
            &build_analyzer,
            &basic_analyzer,
            &csl_analyzer,
            &document,
            &[],
            &build_error_diagnostics,
            true
        );

        assert_eq!(diagnostics, vec![stored], "{diagnostics:?}");
    }

    #[test]
    fn a_stored_build_error_for_a_different_uri_does_not_leak_in() {
        let asm_analyzer = AssemblyAnalyzer::new();
        let build_analyzer = BuildFileAnalyzer::new();
        let basic_analyzer = BasicAnalyzer::new();
        let csl_analyzer = CslAnalyzer::new();
        let build_error_diagnostics: DashMap<Url, Vec<Diagnostic>> = DashMap::new();

        build_error_diagnostics.insert(
            crate::test_support::file_uri("other.asm"),
            vec![build_error_diag("Build error (from rule 'x'): boom")]
        );

        let document = Document::new(
            crate::test_support::file_uri("sna.asm"),
            "org 0x8000\n    ret\n".to_string(),
            1
        );
        let diagnostics = compute_diagnostics(
            &asm_analyzer,
            &build_analyzer,
            &basic_analyzer,
            &csl_analyzer,
            &document,
            &[],
            &build_error_diagnostics,
            true
        );
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    #[tokio::test]
    async fn a_successful_build_clears_previously_stored_build_error_diagnostics() {
        use futures_util::StreamExt;

        let (service, socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();

        // `execute_command`'s "cpclib.runRule" branch calls
        // `self.client.log_message`/`show_message`, both of which (unlike
        // `publish_diagnostics`) send unconditionally - not gated behind the
        // server having gone through `initialize` - over a `ClientSocket`
        // backed by a capacity-1 channel. With nothing draining `socket`,
        // that first send blocks forever once the single buffer slot fills,
        // hanging the whole test (confirmed empirically: it does). Draining
        // it here in the background is what a real client's message loop
        // does, and what a `_socket`-only test (fine for handlers that never
        // proactively message the client) can't skip once one actually does.
        tokio::spawn(socket.for_each(|_| async {}));

        // Seed a stale entry, as if an earlier failing build had stored one.
        let target_uri = crate::test_support::file_uri("sna.asm");
        backend.build_error_diagnostics.insert(
            target_uri,
            vec![build_error_diag("Build error (from rule 'x'): stale")]
        );

        let tmp = camino_tempfile::tempdir().unwrap();
        let bnd_path = tmp.path().as_std_path().join("bndbuild.yml");
        let bnd_content = "- tgt: fine\n  phony: true\n  cmd: echo all good\n";
        std::fs::write(&bnd_path, bnd_content).unwrap();
        let bnd_uri = Url::from_file_path(&bnd_path).unwrap();

        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: bnd_uri,
                    language_id: "bndbuild".to_string(),
                    version: 1,
                    text: bnd_content.to_string()
                }
            })
            .await;

        let result = backend
            .execute_command(ExecuteCommandParams {
                command: "cpclib.runRule".to_string(),
                arguments: vec![
                    serde_json::Value::String("fine".to_string()),
                    serde_json::Value::String(bnd_path.to_string_lossy().to_string()),
                ],
                work_done_progress_params: Default::default()
            })
            .await;

        assert!(result.is_ok(), "{result:?}");
        assert!(
            backend.build_error_diagnostics.is_empty(),
            "{:?}",
            backend.build_error_diagnostics
        );
    }
}

#[cfg(test)]
mod outgoing_calls_tests {
    use tower_lsp::LspService;

    use super::*;

    /// Regression test for the `outgoing_calls` `AsmLabel` branch refactor
    /// (collecting `other_asm_docs` once per request instead of re-filtering
    /// `self.documents` once per target): a call target defined only in a
    /// *different* open document must still resolve, exercising exactly the
    /// cross-file fallback path that was restructured.
    #[tokio::test]
    async fn outgoing_call_resolves_a_target_defined_in_another_open_document() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();

        let caller_uri = crate::test_support::file_uri("caller.asm");
        let callee_uri = crate::test_support::file_uri("callee.asm");

        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: caller_uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "start:\n  call target\n  ret\n".to_string()
                }
            })
            .await;
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: callee_uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "target:\n  ret\n".to_string()
                }
            })
            .await;

        let item = CallHierarchyItem {
            name: "start".to_string(),
            kind: SymbolKind::FUNCTION,
            tags: None,
            detail: None,
            uri: caller_uri,
            range: Range::default(),
            selection_range: Range::default(),
            data: Some(
                CallHierarchyData::AsmLabel {
                    name: "start".to_string()
                }
                .to_json()
            )
        };

        let calls = backend
            .outgoing_calls(CallHierarchyOutgoingCallsParams {
                item,
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default()
            })
            .await
            .unwrap()
            .expect("expected outgoing calls");

        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].to.uri, callee_uri);
        assert_eq!(calls[0].to.name.to_uppercase(), "TARGET");
    }
}

/// Regression tests for the `dispatch_by_doc_type` refactor of `hover`/
/// `prepare_rename`/`document_symbol`/`semantic_tokens_full`: each must
/// still dispatch correctly end-to-end through the LSP service after
/// factoring their shared match block into the helper. The underlying
/// analyzer logic already has extensive dedicated coverage elsewhere in the
/// crate - these exist to catch a wiring mistake in the dispatch helper
/// itself, not to re-test hover/rename/symbol/token logic.
#[cfg(test)]
mod dispatch_by_doc_type_tests {
    use tower_lsp::LspService;

    use super::*;

    async fn open_asm_doc(backend: &CpcLspBackend, uri: &Url) {
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "start:\n  ld a,1\n  ret\n".to_string()
                }
            })
            .await;
    }

    async fn open_catart_doc(backend: &CpcLspBackend, uri: &Url) {
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "catart-basic".to_string(),
                    version: 1,
                    text: "10 INK 1,26\n20 PAPER 1\n30 PRINT \"HI\"\n".to_string()
                }
            })
            .await;
    }

    #[tokio::test]
    async fn hover_still_dispatches_to_the_assembly_analyzer() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asm");
        open_asm_doc(backend, &uri).await;

        let hover = backend
            .hover(HoverParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri },
                    position: Position {
                        line: 1,
                        character: 5
                    }
                },
                work_done_progress_params: Default::default()
            })
            .await
            .unwrap();

        assert!(hover.is_some(), "{hover:?}");
    }

    #[tokio::test]
    async fn prepare_rename_still_dispatches_to_the_assembly_analyzer() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asm");
        open_asm_doc(backend, &uri).await;

        let response = backend
            .prepare_rename(TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position: Position {
                    line: 0,
                    character: 0
                }
            })
            .await
            .unwrap();

        assert!(response.is_some(), "{response:?}");
    }

    #[tokio::test]
    async fn document_symbol_still_dispatches_to_the_assembly_analyzer() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asm");
        open_asm_doc(backend, &uri).await;

        let response = backend
            .document_symbol(DocumentSymbolParams {
                text_document: TextDocumentIdentifier { uri },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default()
            })
            .await
            .unwrap();

        match response {
            Some(DocumentSymbolResponse::Nested(symbols)) => {
                // "start" is nested one level deep now (under a "Labels"
                // container, see basm/symbols.rs's own nested-outline tests
                // for the full shape) - this test only cares that the
                // dispatch reached the assembly analyzer at all, not the
                // exact tree shape.
                let found = symbols.iter().any(|s| {
                    s.name == "start"
                        || s.children
                            .as_ref()
                            .is_some_and(|c| c.iter().any(|child| child.name == "start"))
                });
                assert!(found, "{symbols:?}");
            },
            other => panic!("expected nested document symbols, got {other:?}")
        }
    }

    #[tokio::test]
    async fn semantic_tokens_full_still_dispatches_to_the_assembly_analyzer() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asm");
        open_asm_doc(backend, &uri).await;

        let response = backend
            .semantic_tokens_full(SemanticTokensParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri }
            })
            .await
            .unwrap();

        match response {
            Some(SemanticTokensResult::Tokens(tokens)) => {
                assert!(!tokens.data.is_empty(), "{tokens:?}");
            },
            other => panic!("expected semantic tokens, got {other:?}")
        }
    }

    #[tokio::test]
    async fn semantic_tokens_full_dispatches_to_the_csl_analyzer() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.csl");
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "csl".into(),
                    version: 1,
                    text: "reset\nnot_an_instruction 1\n".into()
                }
            })
            .await;
        let response = backend
            .semantic_tokens_full(SemanticTokensParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri }
            })
            .await
            .unwrap();
        match response {
            Some(SemanticTokensResult::Tokens(tokens)) => assert_eq!(tokens.data.len(), 2),
            other => panic!("expected semantic tokens, got {other:?}")
        }
    }

    #[tokio::test]
    async fn hover_still_dispatches_to_the_basic_analyzer_for_catart_documents() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asc");
        open_catart_doc(backend, &uri).await;

        let hover = backend
            .hover(HoverParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri },
                    position: Position {
                        line: 0,
                        character: 4
                    }
                },
                work_done_progress_params: Default::default()
            })
            .await
            .unwrap();

        assert!(hover.is_some(), "{hover:?}");
    }

    #[tokio::test]
    async fn semantic_tokens_full_still_dispatches_to_the_basic_analyzer_for_catart_documents() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asc");
        open_catart_doc(backend, &uri).await;

        let response = backend
            .semantic_tokens_full(SemanticTokensParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri }
            })
            .await
            .unwrap();

        match response {
            Some(SemanticTokensResult::Tokens(tokens)) => {
                assert!(!tokens.data.is_empty(), "{tokens:?}");
            },
            other => panic!("expected semantic tokens, got {other:?}")
        }
    }

    /// CatArt files use the same Locomotive BASIC grammar as plain `.bas`
    /// files (restricted by convention to a whitelist of drawing commands),
    /// so they should get the "▶ Run in emulator" lens too - regression
    /// guard for the `code_lens` dispatch match only originally handling
    /// `DocumentType::Basic`, leaving CatArt (`.CAT`/`.ASC`) documents with
    /// no lens at all.
    #[tokio::test]
    async fn code_lens_still_dispatches_to_the_basic_analyzer_for_catart_documents() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asc");
        open_catart_doc(backend, &uri).await;

        let lenses = backend
            .code_lens(CodeLensParams {
                text_document: TextDocumentIdentifier { uri },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default()
            })
            .await
            .unwrap();

        let lenses = lenses.expect("expected at least one code lens");
        assert!(
            lenses.iter().any(|l| {
                l.command
                    .as_ref()
                    .is_some_and(|c| c.command == "cpclib.runBasic")
            }),
            "{lenses:?}"
        );
    }
}

#[cfg(test)]
mod semantic_tokens_supersede_tests {
    use tower_lsp::LspService;

    use super::*;

    /// A `semanticTokens/full` request answered once, then a `did_change`
    /// bump with *no* second request in between (the common, non-burst
    /// case: one edit, then the editor asks for fresh highlighting) - the
    /// next call must still do a real, fresh computation. Only an
    /// already-superseded request in flight at the moment of a *later*
    /// edit should ever take the cached-fallback path - a version that was
    /// never actually superseded while its own request was pending must
    /// not start silently serving stale data.
    #[tokio::test]
    async fn a_settled_edit_with_no_pending_request_still_gets_a_fresh_answer() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asm");

        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "first_label:\n    ret\n".to_string()
                }
            })
            .await;
        let before = backend
            .semantic_tokens_full(SemanticTokensParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();
        assert!(before.is_some());

        backend
            .did_change(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: uri.clone(),
                    version: 2
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: "second_label_with_a_much_longer_name:\n    ret\n".to_string()
                }]
            })
            .await;

        // `pending_versions` now shows exactly version 2, matching this
        // request's own document snapshot - not superseded, so this must be
        // a real computation reflecting the *new* text, not the cached
        // answer from version 1.
        let after = backend
            .semantic_tokens_full(SemanticTokensParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();
        match (before, after) {
            (
                Some(SemanticTokensResult::Tokens(before)),
                Some(SemanticTokensResult::Tokens(after))
            ) => {
                assert_ne!(
                    before.data, after.data,
                    "expected the second, settled request to reflect the new, longer label \
                     name rather than replaying the first response"
                );
            },
            other => panic!("expected semantic tokens both times, got {other:?}")
        }
    }

    /// The actual fast-typing burst this whole mechanism exists for:
    /// `pending_versions` already shows a *newer* version than the one
    /// this request's own document snapshot is for (another edit arrived
    /// while this request was in flight) - it must be answered from the
    /// cached fallback rather than paying for a full recomputation whose
    /// answer would already be moot.
    #[tokio::test]
    async fn a_superseded_request_is_served_from_the_cached_fallback() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asm");

        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "first_label:\n    ret\n".to_string()
                }
            })
            .await;
        let first = backend
            .semantic_tokens_full(SemanticTokensParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();

        // Simulate the document moving on to version 2 (a real edit, with a
        // very differently-shaped label so a real recomputation would be
        // unmistakably distinguishable from the cached version-1 answer),
        // but *without* updating `self.documents`' own copy of `document`
        // that a version-1 request already snapshotted - exactly the
        // in-flight-request situation `pending_versions` exists to detect.
        backend.pending_versions.insert(uri.clone(), 2);

        let stale_request = backend
            .semantic_tokens_full(SemanticTokensParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();

        match (first, stale_request) {
            (
                Some(SemanticTokensResult::Tokens(first)),
                Some(SemanticTokensResult::Tokens(stale))
            ) => {
                assert_eq!(
                    first.data, stale.data,
                    "expected the superseded request to be served the cached, \
                     previously-computed answer verbatim: {stale:?}"
                );
            },
            other => panic!("expected semantic tokens both times, got {other:?}")
        }
    }

    /// `did_close` must evict `last_semantic_tokens` for that URI - a
    /// closed document's cached tokens serve no purpose once nobody can
    /// ask for them again until the file is reopened.
    #[tokio::test]
    async fn did_close_evicts_the_cached_semantic_tokens() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asm");

        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "first_label:\n    ret\n".to_string()
                }
            })
            .await;
        let _ = backend
            .semantic_tokens_full(SemanticTokensParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();
        assert!(backend.last_semantic_tokens.get(&uri).is_some());

        backend
            .did_close(DidCloseTextDocumentParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await;
        assert!(backend.last_semantic_tokens.get(&uri).is_none());
    }
}

#[cfg(test)]
mod document_symbol_supersede_tests {
    use tower_lsp::LspService;

    use super::*;

    /// Same shape as `semantic_tokens_supersede_tests`'
    /// `a_settled_edit_with_no_pending_request_still_gets_a_fresh_answer`:
    /// a settled edit (no request superseded it) must still get a real,
    /// fresh outline reflecting the new text.
    #[tokio::test]
    async fn a_settled_edit_with_no_pending_request_still_gets_a_fresh_answer() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asm");

        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "first_label:\n    ret\n".to_string()
                }
            })
            .await;
        let before = backend
            .document_symbol(DocumentSymbolParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();
        assert!(before.is_some());

        backend
            .did_change(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: uri.clone(),
                    version: 2
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: "second_label_with_a_much_longer_name:\n    ret\n".to_string()
                }]
            })
            .await;

        let after = backend
            .document_symbol(DocumentSymbolParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();
        match (before, after) {
            (
                Some(DocumentSymbolResponse::Nested(before)),
                Some(DocumentSymbolResponse::Nested(after))
            ) => {
                assert_ne!(
                    before, after,
                    "expected the second, settled request to reflect the new, longer label \
                     name rather than replaying the first response"
                );
            },
            other => panic!("expected document symbols both times, got {other:?}")
        }
    }

    /// Same shape as `semantic_tokens_supersede_tests`'
    /// `a_superseded_request_is_served_from_the_cached_fallback`: an
    /// in-flight-superseded request is served the last real answer instead
    /// of paying for a recomputation whose result is already moot.
    #[tokio::test]
    async fn a_superseded_request_is_served_from_the_cached_fallback() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asm");

        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "first_label:\n    ret\n".to_string()
                }
            })
            .await;
        let first = backend
            .document_symbol(DocumentSymbolParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();

        backend.pending_versions.insert(uri.clone(), 2);

        let stale_request = backend
            .document_symbol(DocumentSymbolParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();

        match (first, stale_request) {
            (
                Some(DocumentSymbolResponse::Nested(first)),
                Some(DocumentSymbolResponse::Nested(stale))
            ) => {
                assert_eq!(
                    first, stale,
                    "expected the superseded request to be served the cached, \
                     previously-computed answer verbatim: {stale:?}"
                );
            },
            other => panic!("expected document symbols both times, got {other:?}")
        }
    }

    /// `did_close` must evict `last_document_symbols` for that URI.
    #[tokio::test]
    async fn did_close_evicts_the_cached_document_symbols() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asm");

        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "first_label:\n    ret\n".to_string()
                }
            })
            .await;
        let _ = backend
            .document_symbol(DocumentSymbolParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();
        assert!(backend.last_document_symbols.get(&uri).is_some());

        backend
            .did_close(DidCloseTextDocumentParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await;
        assert!(backend.last_document_symbols.get(&uri).is_none());
    }
}

#[cfg(test)]
mod code_lens_supersede_tests {
    use tower_lsp::LspService;

    use super::*;

    /// Same shape as `document_symbol_supersede_tests`'
    /// `a_settled_edit_with_no_pending_request_still_gets_a_fresh_answer`:
    /// a settled edit must still get a real, fresh set of lenses.
    #[tokio::test]
    async fn a_settled_edit_with_no_pending_request_still_gets_a_fresh_answer() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asm");

        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "first_label:\n    ret\n".to_string()
                }
            })
            .await;
        let before = backend
            .code_lens(CodeLensParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();
        assert!(before.is_some());

        backend
            .did_change(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: uri.clone(),
                    version: 2
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: "second_label_with_a_much_longer_name:\n    ret\n".to_string()
                }]
            })
            .await;

        let after = backend
            .code_lens(CodeLensParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();
        assert_ne!(
            before, after,
            "expected the second, settled request to reflect the new, longer label name \
             rather than replaying the first response"
        );
    }

    /// Same shape as `document_symbol_supersede_tests`'
    /// `a_superseded_request_is_served_from_the_cached_fallback`.
    #[tokio::test]
    async fn a_superseded_request_is_served_from_the_cached_fallback() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asm");

        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "first_label:\n    ret\n".to_string()
                }
            })
            .await;
        let first = backend
            .code_lens(CodeLensParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();

        backend.pending_versions.insert(uri.clone(), 2);

        let stale_request = backend
            .code_lens(CodeLensParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();

        assert_eq!(
            first, stale_request,
            "expected the superseded request to be served the cached, previously-computed \
             answer verbatim: {stale_request:?}"
        );
    }

    /// `did_close` must evict `last_code_lens` for that URI.
    #[tokio::test]
    async fn did_close_evicts_the_cached_code_lens() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();
        let uri = crate::test_support::file_uri("t.asm");

        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: "first_label:\n    ret\n".to_string()
                }
            })
            .await;
        let _ = backend
            .code_lens(CodeLensParams {
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await
            .unwrap();
        assert!(backend.last_code_lens.get(&uri).is_some());

        backend
            .did_close(DidCloseTextDocumentParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() }
            })
            .await;
        assert!(backend.last_code_lens.get(&uri).is_none());
    }
}

#[cfg(test)]
mod candidate_asm_paths_tests {
    use tower_lsp::LspService;

    use super::*;

    /// Regression test for moving the workspace directory walk onto a
    /// blocking-pool thread (`tokio::task::spawn_blocking`): it must still
    /// find every `.asm` file under the configured root, still exclude the
    /// file being searched *from*, and still ignore non-`.asm` files -
    /// exactly the behavior the synchronous version had.
    #[tokio::test]
    async fn finds_every_asm_file_under_the_root_except_the_source_file() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();

        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("from.asm"), "").unwrap();
        std::fs::write(tmp.path().join("other.asm"), "").unwrap();
        std::fs::write(tmp.path().join("readme.txt"), "").unwrap();

        *backend
            .workspace_roots
            .write()
            .unwrap_or_else(|e| e.into_inner()) = vec![tmp.path().to_path_buf().into()];

        let from_uri = Url::from_file_path(tmp.path().join("from.asm")).unwrap();
        let paths = backend.candidate_asm_paths(&from_uri).await;

        assert_eq!(paths.len(), 1, "{paths:?}");
        assert_eq!(
            paths[0].file_name().and_then(|n| n.to_str()),
            Some("other.asm")
        );
    }
}

#[cfg(test)]
mod disk_file_version_tests {
    use tower_lsp::LspService;

    use super::*;

    #[test]
    fn changes_when_the_file_s_mtime_changes() {
        let tmp = camino_tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.asm");
        std::fs::write(&path, "org 0\n").unwrap();
        let v1 = disk_file_version(path.as_std_path());

        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let v2 = disk_file_version(path.as_std_path());

        assert_ne!(v1, v2);
    }

    /// Regression test for the actual bug `disk_file_version` fixes: a file
    /// that changes on disk *without ever being opened in the editor*
    /// between two workspace scans must not keep serving its stale
    /// first-visit parse forever (the previous hardcoded `version = 0`
    /// meant `parse_document`'s `(uri, version)` cache always "hit" for an
    /// unopened file, regardless of on-disk changes).
    #[tokio::test]
    async fn workspace_scan_picks_up_a_file_that_changed_on_disk_without_being_opened() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();

        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("from.asm"), "").unwrap();
        let target_path = tmp.path().join("target.asm");
        std::fs::write(&target_path, "foo:\n  ret\n").unwrap();

        *backend
            .workspace_roots
            .write()
            .unwrap_or_else(|e| e.into_inner()) = vec![tmp.path().to_path_buf().into()];

        let from_uri = Url::from_file_path(tmp.path().join("from.asm")).unwrap();

        // Queried in the same case as declared - goto-definition's
        // cross-file lookup is case-sensitive by default (basm labels are).
        let found_foo = backend
            .find_definition_via_workspace_scan(&from_uri, "foo")
            .await;
        assert!(found_foo.is_some(), "{found_foo:?}");

        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::write(&target_path, "bar:\n  ret\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&target_path)
            .unwrap()
            .set_modified(later)
            .unwrap();

        let found_bar = backend
            .find_definition_via_workspace_scan(&from_uri, "bar")
            .await;
        assert!(found_bar.is_some(), "{found_bar:?}");
    }
}

#[cfg(test)]
mod remove_unused_parameter_tests {
    use futures_util::{SinkExt, StreamExt};
    use tower_lsp::LspService;
    use tower_lsp::jsonrpc::Response;

    use super::*;

    /// Drains a `ClientSocket`'s outgoing requests: a `workspace/applyEdit`
    /// *request* is answered with a synthetic `{applied: true}` response
    /// (required - unlike a notification such as `log_message`/
    /// `show_message`, the sender's own `self.client.apply_edit(...).await`
    /// blocks forever without one, since it correlates a real response by
    /// id) and its `WorkspaceEdit` is forwarded onto the returned channel
    /// for the test to assert against. Every other message is simply
    /// dropped, matching the drain-and-discard precedent already
    /// established for `log_message`/`show_message` elsewhere in this file
    /// (`build_error_diagnostics_tests`) - that pattern alone is
    /// insufficient here since it never answers anything.
    fn drain_client_socket_applying_edits(
        socket: tower_lsp::ClientSocket
    ) -> tokio::sync::mpsc::UnboundedReceiver<WorkspaceEdit> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (mut requests, mut responses) = socket.split();
            while let Some(request) = requests.next().await {
                if request.method() != "workspace/applyEdit" {
                    continue;
                }
                if let Some(params) = request.params()
                    && let Ok(apply_params) =
                        serde_json::from_value::<ApplyWorkspaceEditParams>(params.clone())
                {
                    let _ = tx.send(apply_params.edit);
                }
                if let Some(id) = request.id() {
                    let response = Response::from_parts(
                        id.clone(),
                        Ok(serde_json::json!({ "applied": true }))
                    );
                    let _ = responses.send(response).await;
                }
            }
        });
        rx
    }

    fn write_file(root: &camino::Utf8Path, name: &str, content: &str) -> Url {
        let path = root.join(name);
        std::fs::write(path.as_std_path(), content).unwrap();
        Url::from_file_path(path.as_std_path()).unwrap()
    }

    async fn open(backend: &CpcLspBackend, uri: &Url, content: &str) {
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "z80-asm".to_string(),
                    version: 1,
                    text: content.to_string()
                }
            })
            .await;
    }

    async fn run_remove(
        backend: &CpcLspBackend,
        uri: &Url,
        kind: &str,
        owner_name: &str,
        param_index: usize
    ) -> Result<Option<serde_json::Value>> {
        backend
            .execute_command(ExecuteCommandParams {
                command: "cpclib.removeUnusedParameter".to_string(),
                arguments: vec![serde_json::json!({
                    "uri": uri.to_string(),
                    "kind": kind,
                    "ownerName": owner_name,
                    "paramIndex": param_index,
                })],
                work_done_progress_params: Default::default()
            })
            .await
    }

    fn set_workspace_root(backend: &CpcLspBackend, root: &camino::Utf8Path) {
        *backend
            .workspace_roots
            .write()
            .unwrap_or_else(|e| e.into_inner()) = vec![root.to_path_buf().into()];
    }

    /// Drives a real `initialize` request through the *full* tower
    /// `Service` stack (not just calling `CpcLspBackend::initialize`
    /// directly, which bypasses it) - required because `Client::apply_edit`
    /// uses the gated `send_request`, which unconditionally errors out
    /// without ever touching the socket unless the server's shared
    /// `ServerState` has actually transitioned to `Initialized`. That
    /// transition itself happens in a `tower::Layer` wrapping the service
    /// (`tower_lsp::service::layers`), which only ever runs requests
    /// dispatched through `Service::call` on `service` itself - calling the
    /// `LanguageServer::initialize` trait method on `backend` directly (as
    /// every other test in this file already does, since none of them
    /// needed a *state-gated* outgoing request before this one) would skip
    /// that layer entirely and leave the state stuck at `Uninitialized`.
    /// Mirrors tower-lsp's own test suite (`service.rs`'s
    /// `initializes_only_once`), the only real precedent for this exact
    /// need.
    async fn initialize_backend(service: &mut LspService<CpcLspBackend>) {
        use tower::{Service, ServiceExt};
        let request = tower_lsp::jsonrpc::Request::build("initialize")
            .params(serde_json::json!({ "capabilities": {} }))
            .id(1)
            .finish();
        let _ = service.ready().await.unwrap().call(request).await;
    }

    #[tokio::test]
    async fn single_file_case_removes_the_call_site_and_the_definition_as_one_edit() {
        let (mut service, socket) = LspService::build(CpcLspBackend::new).finish();
        initialize_backend(&mut service).await;
        let backend = service.inner();
        let mut edits = drain_client_socket_applying_edits(socket);

        let tmp = camino_tempfile::tempdir().unwrap();
        set_workspace_root(backend, tmp.path());

        let content = "MACRO foo, a, b, c\nENDM\nfoo(1, 2, 3)\n";
        let uri = write_file(tmp.path(), "main.asm", content);
        open(backend, &uri, content).await;

        let result = run_remove(backend, &uri, "macro", "foo", 2).await;
        assert!(result.is_ok(), "{result:?}");

        let edit = edits.recv().await.expect("expected an applied edit");
        let changes = edit.changes.expect("expected changes");
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[&uri].len(), 2, "{:?}", changes[&uri]); // call site + header
    }

    #[tokio::test]
    async fn multi_file_case_touches_every_file_with_a_call_site() {
        let (mut service, socket) = LspService::build(CpcLspBackend::new).finish();
        initialize_backend(&mut service).await;
        let backend = service.inner();
        let mut edits = drain_client_socket_applying_edits(socket);

        let tmp = camino_tempfile::tempdir().unwrap();
        set_workspace_root(backend, tmp.path());

        let def_content = "MACRO foo, a, b\nENDM\n";
        let def_uri = write_file(tmp.path(), "def.asm", def_content);
        open(backend, &def_uri, def_content).await;

        // Not opened - discovered purely via `candidate_asm_paths`' disk walk.
        write_file(tmp.path(), "caller.asm", "foo(1, 2)\n");

        let result = run_remove(backend, &def_uri, "macro", "foo", 1).await;
        assert!(result.is_ok(), "{result:?}");

        let edit = edits.recv().await.expect("expected an applied edit");
        let changes = edit.changes.expect("expected changes");
        assert_eq!(changes.len(), 2, "{changes:?}"); // def.asm + caller.asm
    }

    #[tokio::test]
    async fn a_blocked_call_site_prevents_any_edit_from_ever_being_applied() {
        let (mut service, socket) = LspService::build(CpcLspBackend::new).finish();
        initialize_backend(&mut service).await;
        let backend = service.inner();
        let mut edits = drain_client_socket_applying_edits(socket);

        let tmp = camino_tempfile::tempdir().unwrap();
        set_workspace_root(backend, tmp.path());

        // A bracketed-list argument at the target position can't be safely
        // rewritten (see `remove_parameter`'s own module doc comment) - the
        // whole operation must abort, not apply the (independently
        // computed, otherwise-valid) definition-header edit on its own.
        let content = "MACRO foo, a, b\nENDM\nfoo([1, 2, 3], 5)\n";
        let uri = write_file(tmp.path(), "main.asm", content);
        open(backend, &uri, content).await;

        let result = run_remove(backend, &uri, "macro", "foo", 0).await;
        assert!(result.is_ok(), "{result:?}");

        tokio::time::timeout(std::time::Duration::from_millis(500), edits.recv())
            .await
            .expect_err("no edit should ever have been sent to apply_edit");
    }

    #[tokio::test]
    async fn an_ambiguous_name_across_files_prevents_any_edit_from_ever_being_applied() {
        let (mut service, socket) = LspService::build(CpcLspBackend::new).finish();
        initialize_backend(&mut service).await;
        let backend = service.inner();
        let mut edits = drain_client_socket_applying_edits(socket);

        let tmp = camino_tempfile::tempdir().unwrap();
        set_workspace_root(backend, tmp.path());

        let content = "MACRO foo, a, b\nENDM\nfoo(1, 2)\n";
        let uri = write_file(tmp.path(), "main.asm", content);
        open(backend, &uri, content).await;
        // A second, same-named macro elsewhere in the workspace.
        write_file(tmp.path(), "other.asm", "MACRO foo, x\nENDM\n");

        let result = run_remove(backend, &uri, "macro", "foo", 1).await;
        assert!(result.is_ok(), "{result:?}");

        tokio::time::timeout(std::time::Duration::from_millis(500), edits.recv())
            .await
            .expect_err("no edit should ever have been sent to apply_edit");
    }
}

#[cfg(test)]
mod embedded_bndbuild_index_tests {
    use tower_lsp::LspService;

    use super::*;

    const SHADEBOBS_EXAMPLE: &str = "; #!bndbuild\n\
; - tgt: test\n\
;   phony: true\n\
;   cmd:\n\
;    - basm --snapshot shadebobs.asm -o shadebobs.sna --lst shadebobs.lst\n\
;    - -ace shadebobs.sna\n\
ORG 0x8000\n";

    #[test]
    fn an_asm_document_with_an_embedded_block_is_indexed() {
        let asm_analyzer = AssemblyAnalyzer::new();
        let build_analyzer = BuildFileAnalyzer::new();
        let index: DashMap<Url, Vec<String>> = DashMap::new();

        let uri = crate::test_support::file_uri("shadebobs.asm");
        let document = Document::new(uri.clone(), SHADEBOBS_EXAMPLE.to_string(), 1);
        update_embedded_bndbuild_index(&asm_analyzer, &build_analyzer, &document, &index);

        let entry = index.get(&uri).expect("expected an indexed entry");
        assert_eq!(entry.value(), &vec!["test".to_string()]);
    }

    #[test]
    fn a_plain_asm_document_with_no_embedded_block_is_not_indexed() {
        let asm_analyzer = AssemblyAnalyzer::new();
        let build_analyzer = BuildFileAnalyzer::new();
        let index: DashMap<Url, Vec<String>> = DashMap::new();

        let uri = crate::test_support::file_uri("plain.asm");
        let document = Document::new(uri.clone(), "org 0x8000\n    ret\n".to_string(), 1);
        update_embedded_bndbuild_index(&asm_analyzer, &build_analyzer, &document, &index);

        assert!(index.get(&uri).is_none());
    }

    /// A previously-indexed file whose embedded block gets edited away must
    /// have its entry removed, not left stale.
    #[test]
    fn removing_the_last_embedded_block_removes_the_index_entry() {
        let asm_analyzer = AssemblyAnalyzer::new();
        let build_analyzer = BuildFileAnalyzer::new();
        let index: DashMap<Url, Vec<String>> = DashMap::new();
        let uri = crate::test_support::file_uri("shadebobs.asm");

        let with_block = Document::new(uri.clone(), SHADEBOBS_EXAMPLE.to_string(), 1);
        update_embedded_bndbuild_index(&asm_analyzer, &build_analyzer, &with_block, &index);
        assert!(index.get(&uri).is_some());

        let without_block = Document::new(uri.clone(), "org 0x8000\n    ret\n".to_string(), 2);
        update_embedded_bndbuild_index(&asm_analyzer, &build_analyzer, &without_block, &index);
        assert!(index.get(&uri).is_none());
    }

    /// End-to-end: opening a real `.asm` file with an embedded block through
    /// the actual `did_open` handler populates the index (proving the real
    /// wiring, not just the standalone function), and
    /// `cpclib.getEmbeddedBndbuildFiles` reports it back - the mechanism
    /// `BndbuildTaskProvider` (client-side) relies on for `Ctrl+Shift+B`
    /// discovery of embedded rules.
    #[tokio::test]
    async fn get_embedded_bndbuild_files_reports_a_file_opened_via_did_open() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();

        let uri = crate::test_support::file_uri("shadebobs.asm");
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "basm".to_string(),
                    version: 1,
                    text: SHADEBOBS_EXAMPLE.to_string()
                }
            })
            .await;
        // did_open only inserts the document and spawns its analysis now
        // (see spawn_deferred_analysis) rather than awaiting it inline - the
        // embedded-bndbuild index this test reads is populated by that
        // spawned task, so it needs a moment to run.
        tokio::time::sleep(Duration::from_millis(50)).await;

        let result = backend
            .execute_command(ExecuteCommandParams {
                command: "cpclib.getEmbeddedBndbuildFiles".to_string(),
                arguments: vec![],
                work_done_progress_params: Default::default()
            })
            .await
            .unwrap()
            .unwrap();

        let files = result.as_array().expect("expected a JSON array");
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(files[0]["uri"], serde_json::json!(uri.to_string()));
        assert_eq!(files[0]["targets"], serde_json::json!(["test"]));
    }

    #[tokio::test]
    async fn get_embedded_bndbuild_files_is_empty_when_nothing_was_ever_opened() {
        let (service, _socket) = LspService::build(CpcLspBackend::new).finish();
        let backend = service.inner();

        let result = backend
            .execute_command(ExecuteCommandParams {
                command: "cpclib.getEmbeddedBndbuildFiles".to_string(),
                arguments: vec![],
                work_done_progress_params: Default::default()
            })
            .await
            .unwrap()
            .unwrap();

        assert_eq!(result, serde_json::json!([]));
    }
}

#[cfg(test)]
mod spawn_deferred_analysis_tests {
    use futures_util::StreamExt;
    use tower_lsp::LspService;

    use super::*;

    /// Regression test for the `spawn_blocking` migration: `compute_diagnostics`
    /// (which can mean a real, full, multi-pass assemble) used to run
    /// directly inside `spawn_deferred_analysis`'s own `tokio::spawn`, with
    /// no yield point - moving it onto `tokio::task::spawn_blocking` must
    /// not break the end-to-end path from `did_open` to a real
    /// `textDocument/publishDiagnostics` notification actually reaching the
    /// client, nor silently swallow the result on the `Ok`/`Err` bridge this
    /// migration introduced.
    #[tokio::test]
    async fn did_open_still_publishes_diagnostics_after_the_spawn_blocking_migration() {
        use tower::{Service, ServiceExt};

        let (mut service, socket) = LspService::build(CpcLspBackend::new).finish();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (mut requests, _responses) = socket.split();
            while let Some(request) = requests.next().await {
                if request.method() == "textDocument/publishDiagnostics"
                    && let Some(params) = request.params()
                    && let Ok(p) =
                        serde_json::from_value::<PublishDiagnosticsParams>(params.clone())
                {
                    let _ = tx.send(p);
                }
            }
        });

        // `publish_diagnostics`, unlike `log_message`/`show_message`, only
        // sends once the server has gone through a real `initialize`
        // handshake - calling `did_open` directly on `backend` without one
        // (as several other tests in this file do, for handlers that never
        // proactively message the client) silently drops the notification.
        let init_request = tower_lsp::jsonrpc::Request::build("initialize")
            .params(serde_json::json!({ "capabilities": {} }))
            .id(1)
            .finish();
        let _ = service.ready().await.unwrap().call(init_request).await;

        let backend = service.inner();
        let uri = crate::test_support::file_uri("broken.asm");
        let text = "org 0x4000\n@#$ garbage @#$\n ld a, 1\n ret\n";
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "basm".to_string(),
                    version: 1,
                    text: text.to_string()
                }
            })
            .await;

        let params = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for a publishDiagnostics notification")
            .expect("expected a publishDiagnostics notification");

        assert_eq!(params.uri, uri);
        assert_eq!(params.diagnostics.len(), 1, "{:?}", params.diagnostics);
        assert_eq!(
            params.diagnostics[0].severity,
            Some(DiagnosticSeverity::ERROR)
        );
        assert_eq!(params.diagnostics[0].range.start.line, 1);
    }
}

#[cfg(test)]
mod active_document_tests {
    use futures_util::StreamExt;
    use tower::{Service, ServiceExt};
    use tower_lsp::LspService;

    use super::*;

    /// End-to-end regression coverage for the whole `cpclib.setActiveDocument`
    /// mechanism: a background tab's `didOpen` must not get the expensive
    /// real-assemble treatment (no assembler warnings) once *something else*
    /// is marked active, and switching focus to it must upgrade it - a fresh
    /// `publishDiagnostics` with the real warning this time - rather than
    /// leaving it stuck with whatever it got when it was merely opened.
    #[tokio::test]
    async fn a_background_tab_is_upgraded_once_it_becomes_the_active_document() {
        let (mut service, socket) = LspService::build(CpcLspBackend::new).finish();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (mut requests, _responses) = socket.split();
            while let Some(request) = requests.next().await {
                if request.method() == "textDocument/publishDiagnostics"
                    && let Some(params) = request.params()
                    && let Ok(p) =
                        serde_json::from_value::<PublishDiagnosticsParams>(params.clone())
                {
                    let _ = tx.send(p);
                }
            }
        });

        let init_request = tower_lsp::jsonrpc::Request::build("initialize")
            .params(serde_json::json!({ "capabilities": {} }))
            .id(1)
            .finish();
        let _ = service.ready().await.unwrap().call(init_request).await;

        let backend = service.inner();
        let text = "org 0x4000\n ld hl, de\n ret\n"; // a real fake-instruction warning
        let uri_a = crate::test_support::file_uri("a.asm");
        let uri_b = crate::test_support::file_uri("b.asm");

        async fn next_diagnostics_for(
            rx: &mut tokio::sync::mpsc::UnboundedReceiver<PublishDiagnosticsParams>,
            uri: &Url
        ) -> PublishDiagnosticsParams {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let p = rx.recv().await.expect("channel closed");
                    if &p.uri == uri {
                        return p;
                    }
                }
            })
            .await
            .expect("timed out waiting for publishDiagnostics")
        }

        // `a.asm` opens first, before anything has ever been marked active -
        // `should_fully_assemble` defaults to "yes" when activity is unknown,
        // so this one gets the real warning despite never being explicitly
        // marked active.
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri_a.clone(),
                    language_id: "basm".to_string(),
                    version: 1,
                    text: text.to_string()
                }
            })
            .await;
        let diags_a = next_diagnostics_for(&mut rx, &uri_a).await;
        assert!(
            diags_a
                .diagnostics
                .iter()
                .any(|d| d.severity == Some(DiagnosticSeverity::WARNING)),
            "{:?}",
            diags_a.diagnostics
        );

        // Explicitly mark `a.asm` active - now activity is known, and
        // `b.asm` (not yet open) is not it.
        backend
            .execute_command(ExecuteCommandParams {
                command: "cpclib.setActiveDocument".to_string(),
                arguments: vec![serde_json::Value::String(uri_a.to_string())],
                work_done_progress_params: Default::default()
            })
            .await
            .unwrap();

        // `b.asm` opens while `a.asm` is active - the same warning-worthy
        // text, but this time as a background tab: no assembler warnings.
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri_b.clone(),
                    language_id: "basm".to_string(),
                    version: 1,
                    text: text.to_string()
                }
            })
            .await;
        let diags_b_background = next_diagnostics_for(&mut rx, &uri_b).await;
        assert!(
            diags_b_background.diagnostics.is_empty(),
            "a background tab must not get the expensive treatment: {:?}",
            diags_b_background.diagnostics
        );

        // Switching focus to `b.asm` must upgrade it - a fresh
        // publishDiagnostics with the real warning this time.
        backend
            .execute_command(ExecuteCommandParams {
                command: "cpclib.setActiveDocument".to_string(),
                arguments: vec![serde_json::Value::String(uri_b.to_string())],
                work_done_progress_params: Default::default()
            })
            .await
            .unwrap();
        let diags_b_active = next_diagnostics_for(&mut rx, &uri_b).await;
        assert!(
            diags_b_active
                .diagnostics
                .iter()
                .any(|d| d.severity == Some(DiagnosticSeverity::WARNING)),
            "becoming active must upgrade a background tab's diagnostics: {:?}",
            diags_b_active.diagnostics
        );
    }

    /// `cpclib.setActiveDocument` isn't in the extension's own manifest (it's
    /// purely programmatic, called from `onDidChangeActiveTextEditor`, never
    /// surfaced in the command palette) - confirms it's still in the
    /// advertised/bridged list despite that, since forgetting to advertise it
    /// would make the client's call a silent no-op.
    #[test]
    fn set_active_document_is_advertised() {
        assert!(EXECUTE_COMMANDS.contains(&"cpclib.setActiveDocument"));
    }
}
