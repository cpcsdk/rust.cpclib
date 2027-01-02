#![recursion_limit = "256"]

//! Integration tests that actually launch the LSP server and query it

mod support;

use cpclib_lsp::CpcLspBackend;
use futures_util::StreamExt;
use tower_lsp::lsp_types::*;
use tower_lsp::{LanguageServer, LspService};

async fn initialized_backend() -> (LspService<CpcLspBackend>, tower_lsp::ClientSocket) {
    let (service, socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    service
        .inner()
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: None,
            client_info: None,
            locale: None
        })
        .await
        .unwrap();
    (service, socket)
}

/// Like `initialized_backend`, but drives `initialize` through the *full*
/// tower `Service` stack instead of calling `CpcLspBackend::initialize`
/// directly on `service.inner()`. The state transition to
/// `State::Initialized` happens in a `tower::Layer` wrapping the service,
/// which only runs for requests dispatched through `Service::call` on the
/// service itself - calling the trait method directly skips that layer,
/// leaving the state stuck at `Uninitialized`. That's invisible for
/// `log_message`/`show_message` (`Client` sends those via the *unchecked*
/// notification path regardless of state, so `initialized_backend` is fine
/// for tests that only check those) but `publish_diagnostics` uses the
/// *gated* `send_notification`, which silently drops the message outside
/// `Initialized`/`ShutDown` - needed for `cpclib.runRule`'s failure
/// diagnostics to reach a test at all. Mirrors the identical, previously
/// established fix in `cpclib-lsp/src/server/backend.rs`'s own
/// `remove_unused_parameter_tests::initialize_backend`.
///
/// The notification drain is spawned *before* the real `initialize` call
/// (not left to the caller, unlike `drain_client_notifications`'s other
/// callers) - once genuinely `Initialized`, `publish_diagnostics`'s gated
/// send can actually reach the socket's channel, and with nothing reading
/// it, a call sending on a full channel would block forever, hanging any
/// caller here that produces enough notification traffic before getting
/// around to draining it themselves (`did_open`'s own diagnostics pass
/// included, not just `cpclib.runRule`'s).
async fn initialized_backend_with_drained_notifications() -> (
    LspService<CpcLspBackend>,
    tokio::sync::mpsc::UnboundedReceiver<tower_lsp::jsonrpc::Request>
) {
    use tower::{Service, ServiceExt};

    let (mut service, socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let notifications = drain_client_notifications(socket);
    let request = tower_lsp::jsonrpc::Request::build("initialize")
        .params(serde_json::json!({ "capabilities": {} }))
        .id(1)
        .finish();
    let _ = service.ready().await.unwrap().call(request).await;
    (service, notifications)
}

/// Collects every outgoing notification (`log_message`/`show_message`/
/// `publishDiagnostics`) sent through `socket` onto a channel for later
/// inspection. None of `cpclib.runRule`'s outgoing messages are *requests*
/// (unlike `workspace/applyEdit` elsewhere in this server), so nothing here
/// needs to send a response back - just drain and forward.
fn drain_client_notifications(
    socket: tower_lsp::ClientSocket
) -> tokio::sync::mpsc::UnboundedReceiver<tower_lsp::jsonrpc::Request> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (mut requests, _responses) = socket.split();
        while let Some(request) = requests.next().await {
            let _ = tx.send(request);
        }
    });
    rx
}

#[tokio::test]
async fn test_server_initialization() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();

    let backend = service.inner();

    let params = InitializeParams {
        process_id: None,
        root_path: None,

        root_uri: None,
        initialization_options: None,
        capabilities: ClientCapabilities::default(),
        trace: Some(TraceValue::Off),
        workspace_folders: None,
        client_info: None,
        locale: None
    };

    let result = backend.initialize(params).await.unwrap();

    // Verify server capabilities
    assert!(result.capabilities.text_document_sync.is_some());
    assert!(result.capabilities.hover_provider.is_some());
    assert!(result.capabilities.completion_provider.is_some());

    // Verify completion trigger characters
    if let Some(completion_options) = result.capabilities.completion_provider {
        let triggers = completion_options.trigger_characters.unwrap();
        assert!(triggers.contains(&".".to_string()));
        assert!(triggers.contains(&":".to_string()));
    }

    // Verify server info
    assert_eq!(result.server_info.as_ref().unwrap().name, "cpclib-lsp");
    assert!(result.server_info.as_ref().unwrap().version.is_some());
}

#[tokio::test]
async fn test_assembly_completion_after_document_open() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();

    let backend = service.inner();

    // Initialize the server
    let params = InitializeParams {
        process_id: None,
        root_path: None,
        root_uri: None,
        initialization_options: None,
        capabilities: ClientCapabilities::default(),
        trace: Some(TraceValue::Off),
        workspace_folders: None,
        client_info: None,
        locale: None
    };

    backend.initialize(params).await.unwrap();

    // Open an assembly document
    let uri = support::file_uri("test.asm");
    let open_params = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri.clone(),
            language_id: "z80-asm".to_string(),
            version: 1,
            text: "    LD A, 5\n    ".to_string()
        }
    };

    backend.did_open(open_params).await;

    // Give the server a moment to process
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Request completions at the end of the file
    let completion_params = CompletionParams {
        text_document_position: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position: Position {
                line: 1,
                character: 4
            }
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
        context: None
    };

    let result = backend.completion(completion_params).await.unwrap();

    if let Some(completion_result) = result {
        let items = match completion_result {
            CompletionResponse::Array(items) => items,
            CompletionResponse::List(list) => list.items
        };

        // Verify we got completions
        assert!(!items.is_empty(), "Should have completion items");

        // Check for some common Z80 instructions
        let labels: Vec<String> = items.iter().map(|i| i.label.clone()).collect();
        assert!(
            labels.iter().any(|l| l == "LD"),
            "Should include LD instruction, got: {:?}",
            labels
        );
        assert!(
            labels.iter().any(|l| l == "ADD"),
            "Should include ADD instruction"
        );
    }
    else {
        panic!("Expected completion result");
    }
}

#[tokio::test]
async fn test_build_file_completion() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();

    let backend = service.inner();

    // Initialize
    let params = InitializeParams {
        process_id: None,
        root_path: None,
        root_uri: None,
        initialization_options: None,
        capabilities: ClientCapabilities::default(),
        trace: Some(TraceValue::Off),
        workspace_folders: None,
        client_info: None,
        locale: None
    };

    backend.initialize(params).await.unwrap();

    // Open a build file
    let uri = support::file_uri("build.build");
    let open_params = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri.clone(),
            language_id: "yaml".to_string(),
            version: 1,
            text: "targets:\n  main:\n    tasks:\n      - ".to_string()
        }
    };

    backend.did_open(open_params).await;

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Request completions for task type
    let completion_params = CompletionParams {
        text_document_position: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position: Position {
                line: 3,
                character: 10
            }
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
        context: None
    };

    let result = backend.completion(completion_params).await.unwrap();

    if let Some(completion_result) = result {
        let items = match completion_result {
            CompletionResponse::Array(items) => items,
            CompletionResponse::List(list) => list.items
        };

        // Verify we got task completions
        assert!(!items.is_empty(), "Should have task completion items");

        let labels: Vec<String> = items.iter().map(|i| i.label.clone()).collect();
        assert!(
            labels.iter().any(|l| l == "basm"),
            "Should include basm task, got: {:?}",
            labels
        );
    }
    else {
        panic!("Expected completion result");
    }
}

#[tokio::test]
async fn test_internal_command_argument_completion() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();

    let backend = service.inner();

    let params = InitializeParams {
        process_id: None,
        root_path: None,
        root_uri: None,
        initialization_options: None,
        capabilities: ClientCapabilities::default(),
        trace: Some(TraceValue::Off),
        workspace_folders: None,
        client_info: None,
        locale: None
    };

    backend.initialize(params).await.unwrap();

    let uri = support::file_uri("build2.build");
    let text = "targets:\n  main:\n    tasks:\n      - basm --sn";
    let open_params = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri.clone(),
            language_id: "yaml".to_string(),
            version: 1,
            text: text.to_string()
        }
    };

    backend.did_open(open_params).await;

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Cursor at the end of "      - basm --sn" (line 3, 0-indexed)
    let last_line_len = text.lines().last().unwrap().chars().count() as u32;
    let completion_params = CompletionParams {
        text_document_position: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position: Position {
                line: 3,
                character: last_line_len
            }
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
        context: None
    };

    let result = backend.completion(completion_params).await.unwrap();

    let Some(completion_result) = result
    else {
        panic!("Expected completion result");
    };
    let items = match completion_result {
        CompletionResponse::Array(items) => items,
        CompletionResponse::List(list) => list.items
    };

    let labels: Vec<String> = items.iter().map(|i| i.label.clone()).collect();
    assert!(
        labels.iter().any(|l| l == "--snapshot"),
        "Should offer basm's real --snapshot flag, got: {:?}",
        labels
    );
}

#[tokio::test]
async fn test_dependency_filename_completion() {
    let tmp = camino_tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("hello.asm"), "").unwrap();
    std::fs::write(tmp.path().join("hello2.dsk"), "").unwrap();

    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    let params = InitializeParams {
        process_id: None,
        root_path: None,
        root_uri: None,
        initialization_options: None,
        capabilities: ClientCapabilities::default(),
        trace: Some(TraceValue::Off),
        workspace_folders: None,
        client_info: None,
        locale: None
    };
    backend.initialize(params).await.unwrap();

    let uri = Url::from_file_path(tmp.path().join("build.bnd")).unwrap();
    let text = "- tgt: out.bin\n  dep: hel";
    let open_params = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri.clone(),
            language_id: "yaml".to_string(),
            version: 1,
            text: text.to_string()
        }
    };
    backend.did_open(open_params).await;

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let last_line_len = text.lines().last().unwrap().chars().count() as u32;
    let completion_params = CompletionParams {
        text_document_position: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position: Position {
                line: 1,
                character: last_line_len
            }
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
        context: None
    };

    let result = backend.completion(completion_params).await.unwrap();

    let Some(completion_result) = result
    else {
        panic!("Expected completion result");
    };
    let items = match completion_result {
        CompletionResponse::Array(items) => items,
        CompletionResponse::List(list) => list.items
    };

    let labels: Vec<String> = items.iter().map(|i| i.label.clone()).collect();
    assert!(
        labels.iter().any(|l| l == "hello.asm") && labels.iter().any(|l| l == "hello2.dsk"),
        "Should offer real files from the build file's directory, got: {:?}",
        labels
    );
}

#[tokio::test]
async fn test_assembly_hover() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();

    let backend = service.inner();

    // Initialize
    let params = InitializeParams {
        process_id: None,
        root_path: None,
        root_uri: None,
        initialization_options: None,
        capabilities: ClientCapabilities::default(),
        trace: Some(TraceValue::Off),
        workspace_folders: None,
        client_info: None,
        locale: None
    };

    backend.initialize(params).await.unwrap();

    // Open assembly file with an instruction
    let uri = support::file_uri("test.asm");
    let open_params = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri.clone(),
            language_id: "z80-asm".to_string(),
            version: 1,
            text: "    LD A, 5\n    ADD A, B\n".to_string()
        }
    };

    backend.did_open(open_params).await;

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Request hover over the LD instruction
    let hover_params = HoverParams {
        text_document_position_params: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position: Position {
                line: 0,
                character: 5 // On the "LD" instruction
            }
        },
        work_done_progress_params: WorkDoneProgressParams::default()
    };

    let result = backend.hover(hover_params).await.unwrap();

    if let Some(hover) = result {
        // Verify hover content exists
        match hover.contents {
            HoverContents::Scalar(content) => {
                match content {
                    MarkedString::String(s) => {
                        assert!(!s.is_empty(), "Hover should have content");
                    },
                    MarkedString::LanguageString(ls) => {
                        assert!(!ls.value.is_empty(), "Hover should have content");
                    }
                }
            },
            HoverContents::Array(contents) => {
                assert!(!contents.is_empty(), "Hover should have content");
            },
            HoverContents::Markup(markup) => {
                assert!(!markup.value.is_empty(), "Hover should have content");
            }
        }
    }
    // Note: Hover may return None if the position doesn't match a keyword
}

/// Regression test for the `hover` handler's `tokio::task::spawn_blocking`
/// migration (see `server/backend.rs`'s own doc comment on `hover` for why):
/// unlike `test_assembly_hover`'s plain instruction, a macro-call hover
/// reaches `dry_run_env_cached` - a real assemble - so this is the path most
/// at risk of the migration losing the result or breaking the dispatch.
#[tokio::test]
async fn test_hover_expands_a_macro_call() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    backend
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: None,
            client_info: None,
            locale: None
        })
        .await
        .unwrap();

    let uri = support::file_uri("macro_hover.asm");
    let text = "MACRO greet name\n  db \"{name}\"\nENDM\n\ngreet \"hello\"\n".to_string();
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text
            }
        })
        .await;

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Cursor on "greet" at the call site (line 4).
    let result = backend
        .hover(HoverParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: Position {
                    line: 4,
                    character: 1
                }
            },
            work_done_progress_params: WorkDoneProgressParams::default()
        })
        .await
        .unwrap();

    let hover = result.expect("expected an expansion hover for the macro call");
    let HoverContents::Markup(content) = hover.contents
    else {
        panic!("expected markup hover content");
    };
    assert!(content.value.contains("hello"), "{}", content.value);
}

/// Regression test for the `code_action` handler's `spawn_blocking`
/// migration: `code_action` was entirely untested at the handler level
/// before this - only the underlying `AssemblyAnalyzer::peephole_quickfix_action`
/// had unit tests, which bypass `Backend::code_action`'s own dispatch.
#[tokio::test]
async fn test_code_action_offers_a_peephole_quickfix() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    backend
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: None,
            client_info: None,
            locale: None
        })
        .await
        .unwrap();

    let uri = support::file_uri("peephole.asm");
    let text = "start:\n    ld b, b\n    ret\n".to_string();
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text
            }
        })
        .await;

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let cursor = Position {
        line: 1,
        character: 6
    };
    let result = backend
        .code_action(CodeActionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            range: Range {
                start: cursor,
                end: cursor
            },
            context: CodeActionContext::default(),
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default()
        })
        .await
        .unwrap();

    let actions = result.expect("expected at least one code action");
    assert!(
        actions.iter().any(|a| {
            match a {
                CodeActionOrCommand::CodeAction(action) => action.title.contains("ld b,b"),
                CodeActionOrCommand::Command(_) => false
            }
        }),
        "{actions:?}"
    );
}

#[tokio::test]
async fn test_document_change() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();

    let backend = service.inner();

    // Initialize
    let params = InitializeParams {
        process_id: None,
        root_path: None,
        root_uri: None,
        initialization_options: None,
        capabilities: ClientCapabilities::default(),
        trace: Some(TraceValue::Off),
        workspace_folders: None,
        client_info: None,
        locale: None
    };

    backend.initialize(params).await.unwrap();

    // Open a document
    let uri = support::file_uri("test.asm");
    let open_params = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri.clone(),
            language_id: "z80-asm".to_string(),
            version: 1,
            text: "    LD A, 5\n".to_string()
        }
    };

    backend.did_open(open_params).await;

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Change the document
    let change_params = DidChangeTextDocumentParams {
        text_document: VersionedTextDocumentIdentifier {
            uri: uri.clone(),
            version: 2
        },
        content_changes: vec![TextDocumentContentChangeEvent {
            range: None,
            range_length: None,
            text: "    ADD A, B\n".to_string()
        }]
    };

    backend.did_change(change_params).await;

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Verify document was updated by requesting completion
    let completion_params = CompletionParams {
        text_document_position: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position: Position {
                line: 0,
                character: 12
            }
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
        context: None
    };

    let result = backend.completion(completion_params).await;
    // Just verify no error occurred
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_build_file_keyword_completion() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();

    let backend = service.inner();

    // Initialize
    let params = InitializeParams {
        process_id: None,
        root_path: None,
        root_uri: None,
        initialization_options: None,
        capabilities: ClientCapabilities::default(),
        trace: Some(TraceValue::Off),
        workspace_folders: None,
        client_info: None,
        locale: None
    };

    backend.initialize(params).await.unwrap();

    // Open empty build file
    let uri = support::file_uri("build.build");
    let open_params = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri.clone(),
            language_id: "yaml".to_string(),
            version: 1,
            text: "".to_string()
        }
    };

    backend.did_open(open_params).await;

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Request top-level completions
    let completion_params = CompletionParams {
        text_document_position: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position: Position {
                line: 0,
                character: 0
            }
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
        context: None
    };

    let result = backend.completion(completion_params).await.unwrap();

    if let Some(completion_result) = result {
        let items = match completion_result {
            CompletionResponse::Array(items) => items,
            CompletionResponse::List(list) => list.items
        };

        // Verify we got keyword completions
        assert!(!items.is_empty(), "Should have keyword completion items");

        let labels: Vec<String> = items.iter().map(|i| i.label.clone()).collect();
        assert!(
            labels.iter().any(|l| l == "targets"),
            "Should include 'targets' keyword, got: {:?}",
            labels
        );
    }
}

#[tokio::test]
async fn test_multiple_documents() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();

    let backend = service.inner();

    // Initialize
    let params = InitializeParams {
        process_id: None,
        root_path: None,
        root_uri: None,
        initialization_options: None,
        capabilities: ClientCapabilities::default(),
        trace: Some(TraceValue::Off),
        workspace_folders: None,
        client_info: None,
        locale: None
    };

    backend.initialize(params).await.unwrap();

    // Open multiple documents
    let uri1 = support::file_uri("test1.asm");
    let uri2 = support::file_uri("build.build");

    // Open first document
    let open_params1 = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri1.clone(),
            language_id: "z80-asm".to_string(),
            version: 1,
            text: "    LD A, 5\n".to_string()
        }
    };

    backend.did_open(open_params1).await;

    // Open second document
    let open_params2 = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri2.clone(),
            language_id: "yaml".to_string(),
            version: 1,
            text: "targets:\n".to_string()
        }
    };

    backend.did_open(open_params2).await;

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Request completions from first document
    let completion_params1 = CompletionParams {
        text_document_position: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri1.clone() },
            position: Position {
                line: 0,
                character: 8
            }
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
        context: None
    };

    let result1 = backend.completion(completion_params1).await;

    // Request completions from second document
    let completion_params2 = CompletionParams {
        text_document_position: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri2.clone() },
            position: Position {
                line: 0,
                character: 8
            }
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
        context: None
    };

    let result2 = backend.completion(completion_params2).await;

    // Both should succeed
    assert!(result1.is_ok());
    assert!(result2.is_ok());
}

#[tokio::test]
async fn test_document_close() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();

    let backend = service.inner();

    // Initialize
    let params = InitializeParams {
        process_id: None,
        root_path: None,
        root_uri: None,
        initialization_options: None,
        capabilities: ClientCapabilities::default(),
        trace: Some(TraceValue::Off),
        workspace_folders: None,
        client_info: None,
        locale: None
    };

    backend.initialize(params).await.unwrap();

    // Open a document
    let uri = support::file_uri("test.asm");
    let open_params = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri.clone(),
            language_id: "z80-asm".to_string(),
            version: 1,
            text: "    LD A, 5\n".to_string()
        }
    };

    backend.did_open(open_params).await;

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Close the document
    let close_params = DidCloseTextDocumentParams {
        text_document: TextDocumentIdentifier { uri: uri.clone() }
    };

    backend.did_close(close_params).await;

    // After closing, completion requests should return None or empty
    let completion_params = CompletionParams {
        text_document_position: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position: Position {
                line: 0,
                character: 8
            }
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
        context: None
    };

    let result = backend.completion(completion_params).await.unwrap();
    // Document is closed, so we expect None
    assert!(result.is_none(), "Should return None for closed document");
}

#[tokio::test]
async fn test_directive_completion() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();

    let backend = service.inner();

    // Initialize
    let params = InitializeParams {
        process_id: None,
        root_path: None,
        root_uri: None,
        initialization_options: None,
        capabilities: ClientCapabilities::default(),
        trace: Some(TraceValue::Off),
        workspace_folders: None,
        client_info: None,
        locale: None
    };

    backend.initialize(params).await.unwrap();

    // Open assembly file
    let uri = support::file_uri("test.asm");
    let open_params = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri.clone(),
            language_id: "z80-asm".to_string(),
            version: 1,
            text: "    ".to_string()
        }
    };

    backend.did_open(open_params).await;

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Request completions
    let completion_params = CompletionParams {
        text_document_position: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position: Position {
                line: 0,
                character: 4
            }
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
        context: None
    };

    let result = backend.completion(completion_params).await.unwrap();

    if let Some(completion_result) = result {
        let items = match completion_result {
            CompletionResponse::Array(items) => items,
            CompletionResponse::List(list) => list.items
        };

        let labels: Vec<String> = items.iter().map(|i| i.label.clone()).collect();

        // Check for common assembler directives
        assert!(
            labels.iter().any(|l| l == "ORG"),
            "Should include ORG directive, got: {:?}",
            labels
        );
        assert!(
            labels.iter().any(|l| l == "DB"),
            "Should include DB directive"
        );
        assert!(
            labels.iter().any(|l| l == "DW"),
            "Should include DW directive"
        );
    }
    else {
        panic!("Expected completion result");
    }
}

#[tokio::test]
async fn test_goto_definition_finds_symbol_in_an_unopened_included_file() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    let tmp = camino_tempfile::tempdir().unwrap();
    // helper.asm is never opened by the editor - only INCLUDEd from main.asm.
    std::fs::write(tmp.path().join("helper.asm"), "helper_label:\n    ret\n").unwrap();

    backend
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: None,
            client_info: None,
            locale: None
        })
        .await
        .unwrap();

    let main_uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: main_uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text: "    include \"helper.asm\"\n    call helper_label\n".to_string()
            }
        })
        .await;
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Cursor on "helper_label" (the call target), line 1.
    let result = backend
        .goto_definition(GotoDefinitionParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: main_uri.clone()
                },
                position: Position {
                    line: 1,
                    character: 11
                }
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default()
        })
        .await
        .unwrap();

    let GotoDefinitionResponse::Scalar(location) = result.expect("definition should be found")
    else {
        panic!("expected a scalar location");
    };
    assert_eq!(
        location.uri,
        Url::from_file_path(tmp.path().join("helper.asm")).unwrap()
    );
    assert_eq!(location.range.start.line, 0);
}

/// Symbol lookup is **case-sensitive**, matching basm's own default
/// (`AsmConfig::case_sensitive`, true).
///
/// This is the behaviour the three cross-file navigation tests above were
/// quietly asserting the opposite of: each defined `HELPER_LABEL:`/`SOME_LABEL:`
/// and looked up `helper_label`/`some_label`, so they had been failing ever
/// since the lookup stopped uppercasing. Their fixtures now use one casing, and
/// this test covers the distinction they used to straddle.
#[tokio::test]
async fn test_goto_definition_does_not_match_a_symbol_differing_only_in_case() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    let tmp = camino_tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("helper.asm"), "HELPER_LABEL:\n    ret\n").unwrap();

    backend
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: None,
            client_info: None,
            locale: None
        })
        .await
        .unwrap();

    let main_uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: main_uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                // Lowercase reference, uppercase definition: a different
                // symbol as far as basm is concerned.
                text: "    include \"helper.asm\"\n    call helper_label\n".to_string()
            }
        })
        .await;
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let result = backend
        .goto_definition(GotoDefinitionParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: main_uri.clone()
                },
                position: Position {
                    line: 1,
                    character: 11
                }
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default()
        })
        .await
        .unwrap();

    assert!(
        result.is_none(),
        "a case-differing symbol is a different symbol: {result:?}"
    );
}

#[tokio::test]
async fn test_goto_definition_finds_symbol_via_workspace_scan_without_an_include() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    let tmp = camino_tempfile::tempdir().unwrap();
    // other.asm is never opened and never INCLUDEd by main.asm - only
    // findable by scanning the workspace for .asm files.
    std::fs::write(tmp.path().join("other.asm"), "some_label:\n    ret\n").unwrap();

    backend
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: Some(vec![WorkspaceFolder {
                uri: Url::from_file_path(tmp.path()).unwrap(),
                name: "test-workspace".to_string()
            }]),
            client_info: None,
            locale: None
        })
        .await
        .unwrap();

    let main_uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: main_uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text: "    call some_label\n".to_string()
            }
        })
        .await;
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let result = backend
        .goto_definition(GotoDefinitionParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: main_uri.clone()
                },
                position: Position {
                    line: 0,
                    character: 11
                }
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default()
        })
        .await
        .unwrap();

    let GotoDefinitionResponse::Scalar(location) = result.expect("definition should be found")
    else {
        panic!("expected a scalar location");
    };
    assert_eq!(
        location.uri,
        Url::from_file_path(tmp.path().join("other.asm")).unwrap()
    );
    assert_eq!(location.range.start.line, 0);
}

#[tokio::test]
async fn test_goto_definition_workspace_scan_finds_the_one_match_among_many_candidates() {
    // The workspace scan searches candidate files in parallel (rayon) - this
    // exercises that path with several decoy .asm files plus exactly one
    // real match, guarding against a panic/race/wrong-result from
    // concurrent access to `self.documents`/disk during the parallel scan.
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    let tmp = camino_tempfile::tempdir().unwrap();
    for i in 0..8 {
        std::fs::write(
            tmp.path().join(format!("decoy{i}.asm")),
            format!("UNRELATED_LABEL_{i}:\n    ret\n")
        )
        .unwrap();
    }
    std::fs::write(tmp.path().join("real.asm"), "some_label:\n    ret\n").unwrap();

    backend
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: Some(vec![WorkspaceFolder {
                uri: Url::from_file_path(tmp.path()).unwrap(),
                name: "test-workspace".to_string()
            }]),
            client_info: None,
            locale: None
        })
        .await
        .unwrap();

    let main_uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: main_uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text: "    call some_label\n".to_string()
            }
        })
        .await;
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let result = backend
        .goto_definition(GotoDefinitionParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: main_uri.clone()
                },
                position: Position {
                    line: 0,
                    character: 11
                }
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default()
        })
        .await
        .unwrap();

    let GotoDefinitionResponse::Scalar(location) = result.expect("definition should be found")
    else {
        panic!("expected a scalar location");
    };
    assert_eq!(
        location.uri,
        Url::from_file_path(tmp.path().join("real.asm")).unwrap()
    );
    assert_eq!(location.range.start.line, 0);
}

/// Regression test for `rename_label_across_workspace`'s own `spawn_blocking`
/// migration (the `par_iter` scan, not just the directory walk that precedes
/// it - see `server/backend.rs`'s own doc comment on the function). Never
/// covered by a test before this at any level - guards against a panic,
/// lost edits, or a wrong result from the parallel scan now running inside
/// `spawn_blocking` instead of directly on the async runtime.
#[tokio::test]
async fn test_rename_global_label_finds_the_one_match_among_many_candidates() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    let tmp = camino_tempfile::tempdir().unwrap();
    for i in 0..8 {
        std::fs::write(
            tmp.path().join(format!("decoy{i}.asm")),
            format!("UNRELATED_LABEL_{i}:\n    ret\n")
        )
        .unwrap();
    }
    std::fs::write(tmp.path().join("real.asm"), "    call some_label\n").unwrap();

    backend
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: Some(vec![WorkspaceFolder {
                uri: Url::from_file_path(tmp.path()).unwrap(),
                name: "test-workspace".to_string()
            }]),
            client_info: None,
            locale: None
        })
        .await
        .unwrap();

    let main_uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: main_uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text: "some_label:\n    ret\n".to_string()
            }
        })
        .await;
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let result = backend
        .rename(RenameParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: main_uri.clone()
                },
                position: Position {
                    line: 0,
                    character: 1
                }
            },
            new_name: "renamed_label".to_string(),
            work_done_progress_params: WorkDoneProgressParams::default()
        })
        .await
        .unwrap();

    let edit = result.expect("expected a workspace edit");
    let changes = edit.changes.expect("expected changes");
    let real_uri = Url::from_file_path(tmp.path().join("real.asm")).unwrap();
    assert!(changes.contains_key(&main_uri), "{changes:?}");
    assert!(changes.contains_key(&real_uri), "{changes:?}");
    assert_eq!(changes[&real_uri][0].new_text, "renamed_label");
    for i in 0..8 {
        let decoy_uri = Url::from_file_path(tmp.path().join(format!("decoy{i}.asm"))).unwrap();
        assert!(!changes.contains_key(&decoy_uri), "{changes:?}");
    }
}

/// `textDocument/references` used to only ever search currently-open
/// documents (`self.documents.iter()`), unlike rename's own workspace-wide
/// scan - so a reference living in a file the editor was never told to open
/// was invisible to "Find All References". This is the references-side
/// counterpart of `test_rename_global_label_finds_the_one_match_among_many_candidates`
/// above: same tempdir-of-decoys shape, but for `references` instead of
/// `rename`.
#[tokio::test]
async fn test_references_finds_a_match_in_an_unopened_on_disk_file() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    let tmp = camino_tempfile::tempdir().unwrap();
    for i in 0..8 {
        std::fs::write(
            tmp.path().join(format!("decoy{i}.asm")),
            format!("UNRELATED_LABEL_{i}:\n    ret\n")
        )
        .unwrap();
    }
    std::fs::write(tmp.path().join("real.asm"), "    call some_label\n").unwrap();

    backend
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: Some(vec![WorkspaceFolder {
                uri: Url::from_file_path(tmp.path()).unwrap(),
                name: "test-workspace".to_string()
            }]),
            client_info: None,
            locale: None
        })
        .await
        .unwrap();

    let main_uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: main_uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text: "some_label:\n    ret\n".to_string()
            }
        })
        .await;
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let result = backend
        .references(ReferenceParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: main_uri.clone()
                },
                position: Position {
                    line: 0,
                    character: 1
                }
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: ReferenceContext {
                include_declaration: true
            }
        })
        .await
        .unwrap();

    let locations = result.expect("expected references");
    let real_uri = Url::from_file_path(tmp.path().join("real.asm")).unwrap();
    assert!(locations.iter().any(|l| l.uri == main_uri), "{locations:?}");
    assert!(locations.iter().any(|l| l.uri == real_uri), "{locations:?}");
    for i in 0..8 {
        let decoy_uri = Url::from_file_path(tmp.path().join(format!("decoy{i}.asm"))).unwrap();
        assert!(
            !locations.iter().any(|l| l.uri == decoy_uri),
            "{locations:?}"
        );
    }
}

/// `textDocument/references` invoked with the cursor on a bare local label
/// (`.local1`) must find its bare, in-scope reference *and* a qualified
/// cross-file reference (`global1.local1`, from a second, unrelated file),
/// while never conflating it with a same-named local under a *different*
/// global in the same file. Exercises
/// `AssemblyAnalyzer::canonicalize_label_query`, the query-side counterpart
/// to `label_index`'s own occurrence canonicalization.
#[tokio::test]
async fn test_references_on_a_bare_local_label_resolves_to_its_canonical_scoped_form() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    let tmp = camino_tempfile::tempdir().unwrap();
    backend
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: Some(vec![WorkspaceFolder {
                uri: Url::from_file_path(tmp.path()).unwrap(),
                name: "test-workspace".to_string()
            }]),
            client_info: None,
            locale: None
        })
        .await
        .unwrap();

    // A second file, referencing `global1`'s own local via its qualified
    // form - never opened, only on disk, like a real cross-file caller.
    std::fs::write(tmp.path().join("caller.asm"), "    call global1.local1\n").unwrap();

    let main_uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: main_uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text: "global1\n.local1\n    call .local1\n\
                       global2\n.local1\n    call .local1\n"
                    .to_string()
            }
        })
        .await;
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let result = backend
        .references(ReferenceParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: main_uri.clone()
                },
                // Line 1: `global1`'s own `.local1` definition.
                position: Position {
                    line: 1,
                    character: 1
                }
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: ReferenceContext {
                include_declaration: true
            }
        })
        .await
        .unwrap();

    let locations = result.expect("expected references");
    // The definition itself (line 1), the bare in-scope call (line 2), and
    // the cross-file qualified call - three, not more.
    assert_eq!(locations.len(), 3, "{locations:?}");
    assert!(
        locations.iter().any(|l| l.uri != main_uri),
        "expected the cross-file qualified reference to be found: {locations:?}"
    );
    // Never conflated with `global2`'s own, unrelated `.local1` (lines 4-5).
    assert!(
        !locations
            .iter()
            .any(|l| l.uri == main_uri && l.range.start.line >= 3),
        "{locations:?}"
    );
}

/// `cpclib.findUnreferencedLabels`: the expensive, workspace-wide dead-label
/// scan behind the CodeLens's own cheap, current-file-only count (see
/// `AssemblyAnalyzer::reference_count_code_lenses`'s module doc comment for
/// why the live lens can't just do this itself). A genuinely unused label
/// must be reported; a label only referenced from a third file (not the one
/// the command was invoked from, not an include of it) must still be found -
/// proving this really walks the whole workspace and not just the current
/// document's own include graph.
#[tokio::test]
async fn test_find_unreferenced_labels_flags_a_genuinely_dead_label_across_files() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    let tmp = camino_tempfile::tempdir().unwrap();
    // `used_elsewhere` is referenced only from a third file, never opened
    // and never `INCLUDE`d by `main.asm` - only a true workspace scan finds
    // it.
    std::fs::write(tmp.path().join("caller.asm"), "    call used_elsewhere\n").unwrap();

    backend
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: Some(vec![WorkspaceFolder {
                uri: Url::from_file_path(tmp.path()).unwrap(),
                name: "test-workspace".to_string()
            }]),
            client_info: None,
            locale: None
        })
        .await
        .unwrap();

    let main_uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: main_uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text: "used_elsewhere:\n    ret\ndead_label:\n    ret\n".to_string()
            }
        })
        .await;
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let result = backend
        .execute_command(ExecuteCommandParams {
            command: "cpclib.findUnreferencedLabels".to_string(),
            arguments: vec![serde_json::json!(main_uri.to_string())],
            work_done_progress_params: WorkDoneProgressParams::default()
        })
        .await
        .unwrap()
        .expect("expected a findings array");

    let findings = result.as_array().expect("expected a JSON array");
    let names: Vec<&str> = findings.iter().filter_map(|f| f["name"].as_str()).collect();
    assert!(names.contains(&"dead_label"), "{names:?}");
    assert!(!names.contains(&"used_elsewhere"), "{names:?}");
}

/// The label/reference index (`cpclib_lsp::basm::label_index`) is meant to
/// be kept live *as labels are inserted/removed*, not just refreshed on the
/// next full re-scan - this is the end-to-end proof of that: editing one
/// file (`b.asm`) to add a reference to a label defined in a completely
/// different, already-open file (`a.asm`) must change what
/// `cpclib.findUnreferencedLabels` reports for `a.asm`, without closing or
/// reopening anything, once `did_change`'s own debounce (`DID_CHANGE_DEBOUNCE`,
/// 250ms) has had time to run.
#[tokio::test]
async fn test_editing_one_file_updates_the_label_index_in_real_time_for_another() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    let tmp = camino_tempfile::tempdir().unwrap();
    backend
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: Some(vec![WorkspaceFolder {
                uri: Url::from_file_path(tmp.path()).unwrap(),
                name: "test-workspace".to_string()
            }]),
            client_info: None,
            locale: None
        })
        .await
        .unwrap();

    let a_uri = Url::from_file_path(tmp.path().join("a.asm")).unwrap();
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: a_uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text: "target:\n    ret\n".to_string()
            }
        })
        .await;

    // `candidate_asm_paths` walks the *real* directory tree - a document
    // that only exists via `did_open`, with nothing on disk, is invisible to
    // it (the open buffer's *content* wins once a path is found, but the
    // path itself must exist to be found at all).
    std::fs::write(tmp.path().join("b.asm"), "    nop\n").unwrap();
    let b_uri = Url::from_file_path(tmp.path().join("b.asm")).unwrap();
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: b_uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text: "    nop\n".to_string()
            }
        })
        .await;
    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    let findings_before = backend
        .execute_command(ExecuteCommandParams {
            command: "cpclib.findUnreferencedLabels".to_string(),
            arguments: vec![serde_json::json!(a_uri.to_string())],
            work_done_progress_params: WorkDoneProgressParams::default()
        })
        .await
        .unwrap()
        .expect("expected a findings array");
    let names_before: Vec<&str> = findings_before
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["name"].as_str())
        .collect();
    assert!(names_before.contains(&"target"), "{names_before:?}");

    // Edit `b.asm` (did_change, not did_open/did_close) to add a reference
    // to `a.asm`'s own label - the real-time-update path under test.
    backend
        .did_change(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: b_uri.clone(),
                version: 2
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "    call target\n".to_string()
            }]
        })
        .await;
    // Past `DID_CHANGE_DEBOUNCE` (250ms), with margin.
    tokio::time::sleep(tokio::time::Duration::from_millis(400)).await;

    let findings_after = backend
        .execute_command(ExecuteCommandParams {
            command: "cpclib.findUnreferencedLabels".to_string(),
            arguments: vec![serde_json::json!(a_uri.to_string())],
            work_done_progress_params: WorkDoneProgressParams::default()
        })
        .await
        .unwrap()
        .expect("expected a findings array");
    let names_after: Vec<&str> = findings_after
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["name"].as_str())
        .collect();
    assert!(
        !names_after.contains(&"target"),
        "expected `target` to no longer be reported as unreferenced after \
         `b.asm` was edited to call it, without closing or reopening \
         anything: {names_after:?}"
    );
}

/// The "N references" CodeLens is workspace-wide, not scoped to the current
/// file - matching asm-code-lens's own behavior (its README: "If a label
/// has a reference count of 0, it is not used anywhere else", a cross-file
/// claim). Editing a second, unrelated file to reference a label defined in
/// the first must change what the CodeLens reports for the first, once
/// `did_change`'s debounce has run - no `did_close`/`did_open` needed, and
/// crucially no `INCLUDE` relationship between the two files at all.
#[tokio::test]
async fn test_reference_count_code_lens_is_workspace_wide_across_unrelated_files() {
    let (service, _socket) = initialized_backend().await;
    let backend = service.inner();

    let a_uri = support::file_uri("a.asm");
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: a_uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text: "target:\n    ret\n".to_string()
            }
        })
        .await;

    let b_uri = support::file_uri("b.asm");
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: b_uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text: "    nop\n".to_string()
            }
        })
        .await;
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let lenses = backend
        .code_lens(CodeLensParams {
            text_document: TextDocumentIdentifier { uri: a_uri.clone() },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default()
        })
        .await
        .unwrap()
        .expect("expected a reference-count lens");
    let title = lenses
        .iter()
        .find(|l| l.command.as_ref().unwrap().command == "cpclib.showReferenceLocations")
        .unwrap_or_else(|| panic!("no reference-count lens: {lenses:?}"))
        .command
        .as_ref()
        .unwrap()
        .title
        .clone();
    assert_eq!(title, "no references", "{lenses:?}");

    backend
        .did_change(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: b_uri.clone(),
                version: 2
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "    call target\n".to_string()
            }]
        })
        .await;
    tokio::time::sleep(tokio::time::Duration::from_millis(400)).await;

    let lenses = backend
        .code_lens(CodeLensParams {
            text_document: TextDocumentIdentifier { uri: a_uri.clone() },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default()
        })
        .await
        .unwrap()
        .expect("expected a reference-count lens");
    let title = lenses
        .iter()
        .find(|l| l.command.as_ref().unwrap().command == "cpclib.showReferenceLocations")
        .unwrap_or_else(|| panic!("no reference-count lens: {lenses:?}"))
        .command
        .as_ref()
        .unwrap()
        .title
        .clone();
    assert_eq!(
        title, "1 reference",
        "expected `b.asm`'s edit to be reflected in `a.asm`'s own CodeLens: {lenses:?}"
    );
}

// ─── cpclib.cycleCountForSelection ─────────────────────────────────────────

#[tokio::test]
async fn test_cycle_count_for_selection_command() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    backend
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: None,
            client_info: None,
            locale: None
        })
        .await
        .unwrap();

    let uri = support::file_uri("cycle_count.asm");
    // A conditional jump (djnz) mixed with a plain instruction - exercises
    // both the min/max range and the plain-sum paths in one selection.
    let text = "loop: djnz loop\n    nop\n";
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
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let range = Range {
        start: Position {
            line: 0,
            character: 0
        },
        end: Position {
            line: 2,
            character: 0
        }
    };
    let result = backend
        .execute_command(ExecuteCommandParams {
            command: "cpclib.cycleCountForSelection".to_string(),
            arguments: vec![serde_json::json!({
                "uri": uri.to_string(),
                "range": range,
            })],
            work_done_progress_params: WorkDoneProgressParams::default()
        })
        .await
        .unwrap()
        .expect("expected a cycle count result");

    // The `djnz`'s taken side is a *back*-edge: it goes backward, so it never
    // competes with the not-taken side for the cost of a path running forward
    // to the selection's exit (`cost_range`'s own doc comment argues this).
    // So both min and max are the not-taken 3, plus nop's own fixed 1 - and
    // the real worst case, an unknown iteration count, is reported by
    // `max_unbounded` rather than by pretending `max` is one taken iteration.
    assert_eq!(result["min_nops"], 4);
    assert_eq!(result["max_nops"], 4);
    assert_eq!(
        result["max_unbounded"], true,
        "a djnz loop's real worst case is unbounded, and saying so is the \
         whole point of this answer: {result}"
    );
    assert_eq!(result["instruction_count"], 2);
    assert_eq!(result["unrecognized_count"], 0);
}

#[tokio::test]
async fn test_cycle_count_for_selection_command_with_no_selection_reports_the_cursor_line() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();

    backend
        .initialize(InitializeParams {
            process_id: None,
            root_path: None,
            root_uri: None,
            initialization_options: None,
            capabilities: ClientCapabilities::default(),
            trace: Some(TraceValue::Off),
            workspace_folders: None,
            client_info: None,
            locale: None
        })
        .await
        .unwrap();

    let uri = support::file_uri("cycle_count_none.asm");
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "basm".to_string(),
                version: 1,
                text: "    nop\n".to_string()
            }
        })
        .await;
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let collapsed = Range {
        start: Position {
            line: 0,
            character: 0
        },
        end: Position {
            line: 0,
            character: 0
        }
    };
    let result = backend
        .execute_command(ExecuteCommandParams {
            command: "cpclib.cycleCountForSelection".to_string(),
            arguments: vec![serde_json::json!({
                "uri": uri.to_string(),
                "range": collapsed,
            })],
            work_done_progress_params: WorkDoneProgressParams::default()
        })
        .await
        .unwrap();

    // A bare cursor with no selection reports the cost of the line it sits on,
    // so the status bar stays live as the cursor moves rather than blanking
    // out whenever nothing is dragged out. Pinned at the unit level by
    // `command.rs::cycle_count_for_selection_shows_the_cursor_lines_own_cost_with_no_real_selection`.
    let result = result.expect("a cursor position reports its own line's cost");
    assert_eq!(result["min_nops"], 1, "{result}");
    assert_eq!(result["max_nops"], 1, "{result}");
}

#[tokio::test]
async fn test_code_lens_appears_for_an_asm_file_with_an_embedded_bndbuild_block() {
    let (service, _socket) = initialized_backend().await;
    let backend = service.inner();

    let uri = support::file_uri("shadebobs.asm");
    let text = "; #!bndbuild\n; - tgt: test\n;   phony: true\n;   cmd:\n;    - basm --snapshot shadebobs.asm -o shadebobs.sna --lst shadebobs.lst\n;    - -ace shadebobs.sna\nORG 0x8000\n";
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
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let lenses = backend
        .code_lens(CodeLensParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default()
        })
        .await
        .unwrap()
        .expect("expected a code lens for the embedded rule");

    // The file's own "▶ Run in emulator" lens is there too; the rule's is the
    // one this test is about.
    let rule_lens = lenses
        .iter()
        .find(|l| l.command.as_ref().unwrap().command == "cpclib.runRule")
        .unwrap_or_else(|| panic!("no rule lens: {lenses:?}"));
    let command = rule_lens.command.as_ref().expect("expected a command");
    assert_eq!(command.title, "▶ Run: test");
    let args = command.arguments.as_ref().unwrap();
    assert_eq!(args[0], serde_json::json!("test"));
    assert_eq!(
        args[1],
        serde_json::json!(uri.to_file_path().unwrap().to_string_lossy().to_string())
    );
    // The lens sits on the "- tgt: test" line inside the embedded block
    // (line 1), not on the "#!bndbuild" marker line (line 0).
    assert_eq!(rule_lens.range.start.line, 1);
}

#[tokio::test]
async fn test_run_embedded_bndbuild_rule_command_executes_and_streams_output() {
    let (service, socket) = initialized_backend().await;
    let backend = service.inner();
    let mut notifications = drain_client_notifications(socket);

    // A real tempdir-backed path, not a bare `file:///embedded_ok.asm` -
    // `cpclib.runRule` execution sets the process-wide working directory to
    // this URI's own parent (`BndBuilder::decode_from_reader`), and doing
    // that against a real directory (rather than filesystem root) keeps
    // this test from disturbing any other test that runs afterward in the
    // same process.
    let tmp = camino_tempfile::tempdir().unwrap();
    let uri = Url::from_file_path(tmp.path().join("embedded_ok.asm")).unwrap();
    let text = "; #!bndbuild\n; - tgt: fine\n;   cmd: echo hello from embedded lens\nORG 0x8000\n";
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
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let result = backend
        .execute_command(ExecuteCommandParams {
            command: "cpclib.runRule".to_string(),
            arguments: vec![
                serde_json::json!("fine"),
                serde_json::json!(uri.to_file_path().unwrap().to_string_lossy().to_string()),
            ],
            work_done_progress_params: WorkDoneProgressParams::default()
        })
        .await
        .unwrap();
    assert!(result.is_none());

    // `execute_command` has already awaited every `self.client.*` call, so
    // the notifications are queued on the socket - but `drain_client_notifications`'s
    // background task still needs a chance to actually be scheduled and
    // pull them off before a non-blocking `try_recv` below will see them.
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Drain the notifications sent while the command ran and confirm a
    // success `window/showMessage` arrived.
    let mut saw_success = false;
    while let Ok(request) = notifications.try_recv() {
        if request.method() == "window/showMessage"
            && let Some(params) = request.params()
            && params
                .get("message")
                .and_then(|m| m.as_str())
                .is_some_and(|m| m.contains("built successfully"))
        {
            saw_success = true;
        }
    }
    assert!(saw_success, "expected a success showMessage notification");
}

#[tokio::test]
async fn test_run_embedded_bndbuild_rule_command_failure_produces_a_diagnostic() {
    let (service, mut notifications) = initialized_backend_with_drained_notifications().await;
    let backend = service.inner();

    let tmp = camino_tempfile::tempdir().unwrap();
    let uri = Url::from_file_path(tmp.path().join("embedded_fail.asm")).unwrap();
    let text = "; #!bndbuild\n; - tgt: broken\n;   cmd: cp does_not_exist_anywhere.src dst.bin\nORG 0x8000\n";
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
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    backend
        .execute_command(ExecuteCommandParams {
            command: "cpclib.runRule".to_string(),
            arguments: vec![
                serde_json::json!("broken"),
                serde_json::json!(uri.to_file_path().unwrap().to_string_lossy().to_string()),
            ],
            work_done_progress_params: WorkDoneProgressParams::default()
        })
        .await
        .unwrap();

    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let mut saw_diagnostic_on_asm_file = false;
    while let Ok(request) = notifications.try_recv() {
        if request.method() == "textDocument/publishDiagnostics"
            && let Some(params) = request.params()
            && params.get("uri").and_then(|u| u.as_str()) == Some(uri.as_str())
            && params
                .get("diagnostics")
                .and_then(|d| d.as_array())
                .is_some_and(|d| !d.is_empty())
        {
            saw_diagnostic_on_asm_file = true;
        }
    }
    assert!(
        saw_diagnostic_on_asm_file,
        "expected a non-empty publishDiagnostics notification for the .asm file"
    );
}

#[tokio::test]
async fn test_asm_file_without_an_embedded_block_has_no_code_lens_and_bnd_file_code_lens_is_unaffected()
 {
    let (service, _socket) = initialized_backend().await;
    let backend = service.inner();

    let asm_uri = support::file_uri("plain.asm");
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: asm_uri.clone(),
                language_id: "basm".to_string(),
                version: 1,
                text: "; just a normal comment\nORG 0x8000\n".to_string()
            }
        })
        .await;

    let bnd_uri = support::file_uri("bndbuild.yml");
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: bnd_uri.clone(),
                language_id: "bndbuild".to_string(),
                version: 1,
                text: "- tgt: real\n  phony: true\n  cmd: echo hi\n".to_string()
            }
        })
        .await;
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    let asm_lenses = backend
        .code_lens(CodeLensParams {
            text_document: TextDocumentIdentifier { uri: asm_uri },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default()
        })
        .await
        .unwrap();
    // A plain `.asm` file gets the two lenses every assembly file offers -
    // run and debug - and none of the per-rule lenses an embedded
    // `#!bndbuild` block would add.
    let asm_lenses = asm_lenses.expect("every .asm file offers to run itself");
    let commands: Vec<&str> = asm_lenses
        .iter()
        .map(|l| l.command.as_ref().unwrap().command.as_str())
        .collect();
    assert_eq!(
        commands,
        vec!["cpclib.runAsm", "cpclib.debugAssembly"],
        "{asm_lenses:?}"
    );

    let bnd_lenses = backend
        .code_lens(CodeLensParams {
            text_document: TextDocumentIdentifier { uri: bnd_uri },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default()
        })
        .await
        .unwrap()
        .expect("a real .bnd file should still get its own code lens");
    // One "▶ Run: real" rule lens, one "▶ Run this command" lens for its
    // single task (`cmd: echo hi`), and one "Build: real" top-of-file
    // summary lens (the rule is declared on line 0 here, same as its own
    // lens, but titled differently).
    assert_eq!(bnd_lenses.len(), 3, "{bnd_lenses:?}");
    assert!(
        bnd_lenses
            .iter()
            .any(|l| l.command.as_ref().unwrap().title == "▶ Run: real")
    );
    assert!(
        bnd_lenses
            .iter()
            .any(|l| l.command.as_ref().unwrap().title == "Build: real")
    );
    assert!(
        bnd_lenses
            .iter()
            .any(|l| l.command.as_ref().unwrap().command == "cpclib.runTaskInTerminal")
    );
}

/// Regression test for `.CAT`/`.ASC` CatArt support: opening a document
/// containing a statement outside the CatArt whitelist (`GOTO`) must publish
/// an ERROR-severity diagnostic, and one using `CURSOR` (structurally valid
/// but a documented no-op in the real CatArt renderer) must publish a
/// WARNING-severity diagnostic instead.
#[tokio::test]
async fn test_catart_document_gets_error_and_warning_diagnostics() {
    let (service, mut notifications) = initialized_backend_with_drained_notifications().await;
    let backend = service.inner();

    let uri = support::file_uri("t.asc");
    let text = "10 GOTO 20\n20 CURSOR 1\n30 PRINT \"X\"\n";
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "catart-basic".to_string(),
                version: 1,
                text: text.to_string()
            }
        })
        .await;

    // Polled with a generous timeout rather than a fixed sleep-then-drain:
    // the deferred analysis this waits on now runs on tokio's blocking-
    // thread pool (`spawn_blocking`, not this async task - see
    // `CpcLspBackend::spawn_deferred_analysis`'s own doc comment), whose
    // first-ever use in a process pays real OS thread-creation cost. A fixed
    // sleep has to guess a number big enough to cover that variance; polling
    // for the actual notification does not.
    let severities: Vec<i64> = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let request = notifications.recv().await.expect("channel closed");
            if request.method() == "textDocument/publishDiagnostics"
                && let Some(params) = request.params()
                && params.get("uri").and_then(|u| u.as_str()) == Some(uri.as_str())
                && let Some(diags) = params.get("diagnostics").and_then(|d| d.as_array())
            {
                let severities: Vec<i64> = diags
                    .iter()
                    .filter_map(|d| d.get("severity")?.as_i64())
                    .collect();
                if !severities.is_empty() {
                    return severities;
                }
            }
        }
    })
    .await
    .expect("timed out waiting for a non-empty publishDiagnostics for t.asc");

    // DiagnosticSeverity::ERROR = 1, WARNING = 2 in the LSP wire format.
    assert!(
        severities.contains(&1),
        "expected an ERROR diagnostic for GOTO: {severities:?}"
    );
    assert!(
        severities.contains(&2),
        "expected a WARNING diagnostic for CURSOR: {severities:?}"
    );
}

/// A server on the files of a project, `main.asm` being the only opened one.
async fn project_server(
    backend: &CpcLspBackend,
    root: &std::path::Path,
    files: &[(&str, &str)]
) -> Url {
    for (name, text) in files {
        std::fs::write(root.join(name), text).unwrap();
    }
    backend
        .initialize(InitializeParams {
            workspace_folders: Some(vec![WorkspaceFolder {
                uri: Url::from_file_path(root).unwrap(),
                name: "test-workspace".to_string()
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    let uri = Url::from_file_path(root.join("main.asm")).unwrap();
    backend
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: "z80-asm".to_string(),
                version: 1,
                text: std::fs::read_to_string(root.join("main.asm")).unwrap()
            }
        })
        .await;
    uri
}

/// Two globals with a local of the same name, a module, a file included from a
/// module, and macros.
const PROJECT: [(&str, &str); 3] = [
    (
        "main.asm",
        "start\n.loop\n    jr .loop\n    jp draw.loop\n    jp gfx.pen.wait\n    jp made\n    jp plain\n    jp gfx.inside\n    include \"lib.asm\"\n    module gfx\n    include \"inside.asm\"\n    endmodule\nother\n.loop\n    jr .loop\n"
    ),
    (
        "lib.asm",
        "draw\n.loop\n    ret\n    module gfx\npen\n.wait\n    ret\n    endmodule\n    macro mk name\n{name} nop\nplain nop\n    endm\n    mk made\n"
    ),
    ("inside.asm", "inside\n    ret\n")
];

#[tokio::test]
async fn test_goto_definition_finds_full_names_and_labels_of_macros() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();
    let tmp = camino_tempfile::tempdir().unwrap();
    let uri = project_server(backend, tmp.path().as_std_path(), &PROJECT).await;

    // (the line of the jump, the file and the line of the definition)
    for (line, file, expected) in [
        (2, "main.asm", 1),
        (3, "lib.asm", 1),
        (4, "lib.asm", 5),
        (5, "lib.asm", 12),
        (6, "lib.asm", 10),
        (7, "inside.asm", 0),
        (14, "main.asm", 13)
    ] {
        let result = backend
            .goto_definition(GotoDefinitionParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position { line, character: 8 }
                },
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default()
            })
            .await
            .unwrap();
        let Some(GotoDefinitionResponse::Scalar(found)) = result
        else {
            panic!("nothing for line {line}: {result:?}");
        };
        assert_eq!(
            (found.uri, found.range.start.line),
            (
                Url::from_file_path(tmp.path().join(file)).unwrap(),
                expected
            ),
            "for line {line}"
        );
    }
}

#[tokio::test]
async fn test_workspace_symbols_have_the_full_names_of_basm() {
    let (service, _socket) = LspService::build(|client| CpcLspBackend::new(client)).finish();
    let backend = service.inner();
    let tmp = camino_tempfile::tempdir().unwrap();
    project_server(backend, tmp.path().as_std_path(), &PROJECT).await;

    let names = async |query: &str| -> Vec<String> {
        backend
            .symbol(WorkspaceSymbolParams {
                query: query.to_string(),
                ..Default::default()
            })
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|symbol| symbol.name)
            .collect()
    };
    assert_eq!(names("draw").await, ["draw", "draw.loop"]);
    assert_eq!(names("GFX.P").await, ["gfx.pen", "gfx.pen.wait"]);
    assert_eq!(names("inside").await, ["gfx.inside"]);
    assert_eq!(
        names("").await,
        [
            "draw",
            "draw.loop",
            // opened in two files
            "gfx",
            "gfx",
            "gfx.inside",
            "gfx.pen",
            "gfx.pen.wait",
            "made",
            "mk",
            "other",
            "other.loop",
            "plain",
            "start",
            "start.loop"
        ]
    );
}
