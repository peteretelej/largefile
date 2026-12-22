# Native server design

## Process and protocol

The native ZIP, Cargo package and platform wheel provide the same Rust command, `largefile-mcp`. The server runs locally and inherits the launching user's filesystem access. Restrict its privileges and protect the backup store. Ignore rules filter directory walks and provide no security boundary.

[`main.rs`](../src/main.rs) chooses the invocation path before initializing the transport. With no arguments it connects standard input and output to the Rust MCP SDK. Standard output carries only protocol messages. [`server.rs`](../src/server.rs) handles discovery, validation, dispatch and cancellation. The transport allows 16 in-flight requests and holds a slot until the reply is sent. Up to four workers run blocking operations. Excess work can receive a busy error. Send distinct request IDs and correlate replies by ID.

With arguments, [`cli.rs`](../src/cli.rs) validates and dispatches one command using the same source operations and configuration. Typed source facts are retained separately from MCP status formatting. Each renderer measures its own serialized result and selects a UTF-8 boundary and continuation for the actual bytes delivered. CLI cursors are separately bound to the response version, command and output format. See [CLI reference](CLI.md).

[`reply.rs`](../src/reply.rs) measures serialized results with their envelope. A status line distinguishes coverage from delivery. Rows are delivered whole where possible. Text can end on a UTF-8 boundary within a line. The server keeps no search index or paging session. A continuation carries enough information to repeat the request and check its position. See [how to continue a page](API.md#continue-a-page).

## Reading and navigation

[`file.rs`](../src/file.rs) handles regular file access, encoding detection and streaming. A verified text read identifies the complete raw bytes by SHA-256. Line processing folds CRLF and CR to LF, handles unterminated final lines and preserves split characters across fragments. Binary signatures can produce sample-only metadata.

[`read.rs`](../src/read.rs) selects a slice and computes continuation positions in normalized UTF-8. A fast head or tail can skip distant bytes. The reader binds a window to the observed end so appended data does not silently extend the request. Local verification can miss a distant rewrite. Some encodings or long lines can still require substantial work.

[`navigation.rs`](../src/navigation.rs) invokes language parsers for syntax requests and treats Markdown headings separately. Syntax size and symbol limits constrain parsing. Unsupported languages, limits and parser failures can yield text fallback. Change marks are computed from caller-supplied ranges. The same analysis retains full selected declaration names, original parent indices, kinds and inclusive line spans. The CLI pages these unfiltered facts; the MCP projection keeps abbreviated labels, omits anonymous outline rows and displays prototypes as functions. Enclosure follows the original parent indices. Recognized syntax and text matches provide source observations without resolving references.

[`outline.rs`](../src/outline.rs) adds an explicit named-set preparation operation for CLI lookup. It validates the producer's path convention, resolves the root, checks each member and its ancestor directories without following links, and compares physical file identities to reject aliases. Source reads and syntax extraction use the existing normalized decoder, parser and verification policy with a fresh deadline per file. The root and member path are checked again before accepting the observation. The caller provides a stable root, as these sequential checks cannot guarantee an atomic view or protection against concurrent hostile namespace changes.

Preparation streams one member's semantic facts and outcome into a digest with the revision, exact sorted membership and the effective extraction policy. Native identities, absolute root, diagnostic prose, display labels and output budget are outside that logical identity. The extraction compatibility identifier is independent of package and response versions. Increment it when decoder or grammar versions, naming, line conventions, extraction rules, policies or limits change the produced facts. Syntax names can share slices of the normalized source to avoid copying overlapping names. Lookup consumes individual member facts and retains a byte-bounded prefix of the requested matches. Each live page recomputes the set and binds a continuation to the full query, output format, response version and resulting logical digest. See the [CLI examples](CLI.md#look-up-declarations-in-a-named-file-set).

[`outline/snapshot.rs`](../src/outline/snapshot.rs) persists those same facts under a separate storage format identifier. A file contains a versioned header, ordered per-member records, completed counts and a physical SHA-256 over the encoded records. Each record is bounded before allocation. The preparer flushes, syncs and reopens a sibling temporary file to check the full stream and logical identity. It publishes without clobbering the destination only after the mandatory receipt fits. The caller owns the destination and any reconciliation after a failed receipt delivery.

Readers scan and validate the full saved stream on every invocation, retaining only bounded selected rows. The historical path convention, producer settings and extractor identifier govern validation. The reader has no reason to open the original paths, resolve host equivalents or re-run extraction. Expected IDs bind evidence to the caller's receipt, and the saved lookup and omission cursors use distinct bindings including storage format. The physical and logical hashes detect accidental corruption of trusted local data without authenticating its author. The private file layout can change under a new storage format version. Compatibility discovery reports historical reader support separately from the current extraction policy. See [saved outlines](CLI.md#save-and-reopen-declaration-facts).

## Traversal and evidence

[`walk.rs`](../src/walk.rs) applies directory exclusions, hidden entry policy and ignore rules. [`search.rs`](../src/search.rs) processes the specified roots in order. Overlaps use the first selected path. Counts refer to matching lines. A complete scan may show only a few rows under the byte or result limit. A file cap, unreadable input or timeout can leave coverage incomplete.

The same directory traversal and text matcher produce typed paths, entry metadata, search observations and coverage for CLI list, find and search. The MCP renderer preserves its display labels and grouped text. The CLI renderer serializes native paths and complete rows, computes the delivered prefix within its byte budget and uses the search operation's cursor for the first undelivered verified row or unchecked file. A CLI command performs one live scan per invocation and exits.

A verified search cursor binds the query and position to file identity and bytes. A restart at an unchecked file cannot verify it in advance. Other paths can change between pages. Narrow the scope or repeat the scan when conclusions require a stable tree.

## Mutation and recovery

[`edit.rs`](../src/edit.rs) serializes edits and restores within one server. The edit engine buffers decoded text and replacement bytes in memory. It checks every match against the original, validates optional hash preconditions and rejects ambiguous conversions. A preview stops before commit.

The CLI requires explicit apply intent and the expected raw hash for edits and restores, plus an exact backup ID for restore. Edit defaults to preview. Restore checks the expected hash against the prepared current bytes, independently of the chosen backup bytes. Each adapter reserves its own encoded success and committed-error receipts before calling the shared commit operation. A subsequent independent source recheck is still required before replacement.

For a write the server reserves room for the outcome and undo ID, saves the original bytes, checks the target again and replaces it using a same-directory temporary file. A direct edit through a symlink targets the resolved file. External writers and other server processes can race the final replacement. The filesystem and operating system determine durability. An interrupted response cannot establish that a write failed.

Native backup names combine the canonical target path digest, a timestamp and the saved byte digest. Legacy backup lookup also recognizes the earlier path-based namespace and decimal timestamp IDs. Restoring reads the selected backup before retention can remove it and saves the displaced version for undo. A successful replacement can still have a sync or cleanup error. Check the actual hash before retrying.

For migration and recovery see [migrating saved requests](API.md#migrating-saved-requests) and [restore saved bytes](examples.md#restore-saved-bytes).
