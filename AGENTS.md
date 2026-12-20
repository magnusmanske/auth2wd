# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Hard rules

- **Do not add the Claude attribution to commit messages.** No `Co-Authored-By: Claude …` line.
- **`git commit` is pre-authorized; `git push` is not.** When work is complete and the diff is reviewable, you may run `git add <specific files>` + `git commit` without asking — this is durable authorization. **Never `git push`, `git push --force`, or otherwise publish commits to a remote without an explicit per-action request from the user.** Same for any other remote-publishing action (PR creation, branch deletion on origin, etc.). Use sensible commit groupings for larger changes.
- **`audits/`, `CLAUDE.md`, and `.claude/` are all gitignored.** Don't try to git-add them; treat audit files as durable scratch.
- This is a web-facing product, so **keep security in mind**.
- Always keep **code readability and long-term maintenance** in mind.
- Adhere to **SOLID and DRY principles**.
- Use **best practices** and **language standards**.
- **Keep the code simple** and elegant.
- **Write tests** where it makes sense.
- **Aim to keep code small** where possible.
- **Warn me if you think what I ask of you is a bad idea.** Or just window dressing, with no improvement of functionality, UX, or code readability. Be honest.

## Commands

```bash
cargo build                              # debug build
cargo build --release                    # release (LTO)
cargo test                               # full suite (~140 tests, all offline via wiremock)
cargo test test_discover_viaf_ids         # single test by name
cargo test --lib gnd::                    # all tests in one module
cargo test --test wiremock_tests          # integration tests only
cargo clippy --all-targets                # lints (main.rs sets a strict #![warn(...)] set)
cargo fmt
```

Run the binary from the **repo root** — `run_server` reads templates from `./html/` and serves `./images/` with paths relative to the cwd.

```bash
cargo run                                # HTTP server (default port 8000, AC2WD_PORT to override)
cargo run -- parser P227 118523813       # run one importer, dump the MetaItem
cargo run -- graph P227 118523813        # dump the parsed RDF graph as N-Triples
cargo run -- combinator P950 XX990809    # run the full multi-source import + combine, print diff
cargo run -- extend Q42                  # compute the merge diff against a live Wikidata item
cargo run -- list items.txt [START_ROW]  # batch: extend + APPLY EDITS to Wikidata for each Q-id
```

`list` writes to Wikidata for real. It needs `config.json` in the cwd containing `{"oauth2_token": "..."}`. The `merge` CLI subcommand is a deliberate stub.

Deployment is Wikimedia Toolforge (`build.sh` / `restart.sh` / `run_single.sh`, `Procfile`). Health check path is `/healthz`.

## Architecture

AC2WD translates Authority Control records (GND, VIAF, LoC, BnF, …) into Wikidata items. One `main.rs` binary is both the HTTP API and a CLI; all logic lives in the `auth2wd` lib (`src/lib.rs`) so both share it.

### The importer trait is where per-source work happens

`ExternalImporter` (`src/external_importer.rs`) is the central abstraction. Each source is one module implementing six methods — `get_key_url`, `primary_language`, `my_property`, `my_id`, `my_stated_in`, `run` — plus an inherent `pub async fn new(id: &str) -> Result<Self>` (that exact signature is required by the `supported_property!` macro).

The trait supplies everything else as default methods: `triples_iris`/`triples_literals` graph queries, `new_statement_*` builders, `add_the_usual()` (the standard pipeline of `add_own_id` → `try_viaf` → `add_instance_of` → `add_same_as` → `add_gender` → `add_label_aliases` → `add_description` → `add_language`), and `get_ref()`, which stamps every statement with a P248 (stated in) + P{source property} + P813 (retrieved) reference.

Two flavors of importer:

- **RDF-based** (GND, LOC, VIAF, BnF, BNE, IdRef, NDL, SELIBR, ULAN, NUKAT) parse RDF/XML into a `sophia` `FastGraph`, override `graph()`, and lean on `add_the_usual()` plus source-specific `triples_*` loops.
- **JSON/XML-based** (WorldCat, iNaturalist, PubChem, GBIF, NORAF, NCBI taxonomy) have no graph — the trait's default `graph()` returns a shared empty one — so they skip `add_the_usual()` and extract fields by hand.

`isni.rs` and `nb.rs` carry a `FastGraph` field that is never populated; their graph-based calls are silent no-ops and the real work is manual. Don't take them as templates.

Two conventions bite if you get them wrong:

- **`get_key_url()` returns the RDF *subject IRI*, not the fetch URL.** They frequently differ in scheme or suffix (LOC fetches `https://…/{id}.rdf` but keys on `http://…/{id}`; BnF appends `#about`). A wrong value yields zero triples from every query rather than an error.
- **`primary_language()`** is the single language tag applied to *all* harvested labels/aliases/descriptions, ignoring each literal's own `xml:lang`. It's the source's national language.

Aggregator sources that would create circular sourcing override `get_ref()` to return `vec![]` (VIAF, WorldCat). To suppress references for just one property, override `get_ref_for_property()` instead — GND does this for P27, since its notion of "country" is broader than citizenship.

### Registration is a single table

`SUPPORTED_PROPERTIES` in `src/supported_property.rs` is the one dispatch point. Each `supported_property!(...)` entry pairs a `P_*` constant with an importer type and stores an async factory closure. Adding an entry simultaneously wires up `Combinator::get_parser_for_ext_id`, every `/item`, `/meta_item`, and `/graph` route, `/supported_properties`, and the homepage source list. There is no `match` block or route table to update.

To add a source: add `P_FOO` to `src/properties.rs` → write `src/foo.rs` → `pub mod foo;` in `src/lib.rs` → add the `supported_property!` entry. Usually also add URL→ID regexes to `EXTERNAL_ID_REGEXPS` (so *other* importers recognize your source in `owl:sameAs` links) and a VIAF source key to `KEY2PROP` in `src/viaf.rs`.

### Combinator: the transitive crawl

`src/combinator.rs` turns one seed ID into a merged item. `import()` loops: run all queued parsers in parallel (`join_all`), collect the external IDs each result discovered, queue the unseen ones, repeat until no new IDs appear — so a single GND ID pulls in VIAF, which pulls in LoC, and so on. VIAF is discovered *eagerly* each round (`discover_viaf_ids`) rather than waiting for a source parser's `try_viaf` to surface a P214 claim.

Then either `combine()` (fold all results into one item — used by the CLI) or `combine_on_base_item()` (merge everything onto a live Wikidata item — used by `/extend`). `combine_on_base_item` recomputes `added_statements` from the base item after `cleanup()` rather than trusting the accumulated per-merge diffs, because two sources asserting the same statement with different references would otherwise emit one entry per source instead of one combined entry. There is a regression test for exactly this.

### MetaItem

`src/meta_item.rs` wraps an `ItemEntity` plus `prop_text: Vec<ExternalId>` — a holding pen for values that couldn't be resolved to a Wikidata item (e.g. an occupation string with no matching Q-id). `try_rescue_prop_text()` later retries these against Wikidata search.

`cleanup()` dedups claims using *qualifier-subset* matching, not exact equality: a bare statement is not a duplicate of an identical statement that merely carries an extra qualifier like P1810. When merging duplicates it unions their references and keeps the richer qualifier set — but never rewrites a statement that already has an ID from Wikidata, to avoid surprise edits. `fix_dates()` deprecates less-precise birth/death dates; `fix_images()` drops P4765 when the base item already has P18.

### HTTP outbound

Everything should go through `src/utility.rs`: `Utility::get_url` applies per-host throttling (200 ms minimum interval), retries rate limiting and server errors (`wikimisc::http::HttpRetryPolicy`: 3 retries, 1 s doubling, `Retry-After` honoured up to 8 s) and sets the project user agent (browser-like, as some sources require). Importers needing custom headers or POST use `Utility::get_reqwest_client()`. Wikidata calls go through `Utility::wikidata()` (a `wikimisc::wikidata::Wikidata` with a policy-conformant user agent, redirected by `url_override` in tests).

`ExternalId` is `wikimisc::external_id::ExternalId`; auth2wd's additions live in `src/external_id.rs` (the `ExternalIdExt` trait for cached Wikidata lookups and the GND validity check, plus `search_wikidata_single_item` and `do_not_use_external_url`).

## Testing

Tests never touch the network. `src/url_override.rs` holds a process-global prefix→replacement map; `Utility::get_url` calls `maybe_rewrite` itself, and importers that build URLs manually must wrap them in `maybe_rewrite(...)` explicitly (do not double-wrap if already using `Utility::get_url`). Tests register a `wiremock` `MockServer` URI against the source's base URL, exercise the importer, and unregister.

Because that map — and the VIAF lookup / Wikidata search caches — are global, **any test that registers an override must be `#[serial]`** (`serial_test`). Clear the relevant cache (`VIAF::clear_lookup_cache()`, `external_id::clear_wikidata_search_cache()`) at both ends of a test that depends on lookup results.

The registered prefix must match the literal string in the source *including scheme* — some importers use `http://`, others `https://`. Fixtures live in `test_data/fixtures/`, named `<source>_<id>.<ext>`. Unit tests sit in `#[cfg(test)] mod tests` next to each importer (`src/loc.rs` is a good template); `tests/wiremock_tests.rs` holds cross-module integration tests.

## Known rough edges

- `wrap_html`/`root` use `.unwrap()` on template reads, so a missing `html/` directory panics the request.
