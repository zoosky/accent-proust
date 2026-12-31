# Changelog

Notable changes to `accent-proust`. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.13.3] - 2026-12-31

### Fixed

- **A tag left open in a fence with `process=true` closes with the fence.** The
  fence stayed open, so it took in the rest of the document.
- **A tag in such a fence in a quote or a list item is read from its own
  place.** After the first line, the tag's text and its position came from
  another part of the source. The same was true for a fence with Windows line
  ends.

## [0.13.2] - 2026-12-30

### Added

- **`parse::parse_within` parses into a limited number of nodes.** It stops
  when it has built more nodes than the limit, with `NodeLimitExceeded`, before
  the tree uses the memory. The limit is a counter that the parse takes the
  nodes of the tree from, so one counter bounds several parses together.
  `parse` and `parse_with` have no limit, as before.
- **A `reading-budget-exceeded` error says when a part of a document can be read
  wrong**, because the parser reached the limit below. `validate_tree` gives it,
  and the document node holds it in `errors`. `transform` and the renderers
  don't report it. `accent-proust fmt` refuses such a document, and the `format`
  of the WebAssembly package returns it unchanged.

### Changed

- **The syntax tree needs less memory.** A node kept room for four children and
  three attributes when it had one. 1 MB of one-letter paragraphs, a bad case,
  took 1,353 MB and takes 452 MB.
- **A document has a budget for reading its Markdown again.** Each setext
  heading or raw HTML that is read as text can uncover the next one, and the run
  of Markdown is read again. All runs share thirty times the bytes of the
  source, and at least 10 MB. Past the budget the rest stays a heading, or
  literal text, and a code fence after such HTML can be read differently: code
  and text can swap (`DIVERGENCES.md` entry 11).

### Security

- **Many small documents no longer block the parser for seconds.** In every
  earlier release, a small text could block a host that parses untrusted
  documents, in the parser or in `validate_tree`. The time grew with the square
  of the text; one text of 200 KB took 14 seconds, and one of 50 KB took 45 from
  0.13.0. For the cases found it now grows with the length.
  One case stays: the Markdown tokenizer takes quadratic time for some deeply
  nested input, and a repeated read multiplies that time, so a small document of
  that kind can still take seconds. Bound the length of untrusted text, and the
  time that you give a parse.

### Fixed

- **A `{% slot %}` in the label of an image is not in the tree**, as upstream:
  the label is the `alt` text. The image kept it as a slot.
- **Setext headings are text in a document with bare `\r` line breaks too.** Such
  a document was read again only once, so some of them stayed headings.

## [0.13.1] - 2026-11-15

### Fixed

- **A comment block runs past the end of its container** (#103), with comments
  on, as upstream: `1. <!-- a` and a `-->` on a later, unindented line are one
  comment in the item, as are a quote's comment with a lazy line and an item's
  comment out of its indent. The container goes on after the line holding the
  `-->`. A tag inside the comment is comment text. A comment in a code block
  is still code, and one under four columns of indentation is code as before
  (`DIVERGENCES.md` entry 11).
- **A comment block opens on the line after a `|`** that is not in a table,
  with comments on, as upstream: after `a | b` in a paragraph the comment
  interrupts it. Only after a table's delimiter row is the line a row.
- **The line after a table is a row**, with comments on, as upstream: a
  `<!--` there no longer ends the table, in a container too. A comment that
  closes on that line is an inline comment in the cell.
- **A comment's content has `\n` for every line break**, as upstream: a
  `\r\n` or a bare `\r` in it was kept.
- **`format` writes a comment in a blockquote as its content has it.** Its
  later lines already hold the `>` they were written with, and the quote
  added another, so `> <!-- a\n> b -->` reprinted as `> <!-- a\n> > b -->`
  and gained a `>` on every pass. Upstream's formatter still does
  (`DIVERGENCES.md` entry 16).
- **An inline comment's later lines are without their container prefixes**,
  with comments on, as upstream: in `> x <!-- a\n> b --> y` the content is
  `a\nb`, not `a\n> b`. `format` indents those lines to a list item, as it
  indents a soft break.
- **`format` indents a pipe table in a list item to the item.** Its rows were
  printed at the margin, which ended the item: `- x\n\n  | a |\n  |---|`
  reprinted as a table after the list, and `- | a |\n  |---|` as an item
  holding the text `| a |`. Upstream's formatter still does
  (`DIVERGENCES.md` entry 16).
- **A tab in a container prefix is as wide as its columns** when an inline
  comment's or an image alt's later lines are read without their prefixes,
  as upstream: `- a <!-- x\n\ty -->` has the content `x\n  y`, and a tab
  right after a `>` is kept.
- **A cell's `\|` is a `|` in a code span and a comment**, as upstream: the
  table rule unescapes it before the inline rules read the cell. A comment
  that opens the row after a table may hold one.
- **`format` writes a cell's `|` as `\|`**, in text, code and comments, so
  `| x \| y |` no longer reprints as two cells; and **a comment block starts
  a line of its own** at the indent, so one opening a tag's body or in a list
  item stays there. Upstream's formatter still does neither
  (`DIVERGENCES.md` entry 16).

## [0.13.0] - 2026-11-14

### Added

- **`Event::LinkDefinition`**, which a tokenizer may report right after a
  reference link or image opens, spanning the definition it resolves to. The
  bundled tokenizer does.

### Changed

- **A link's `href` and an image's `src` are encoded as upstream encodes them**
  (#78), in the renderable tree and the HTML: `/a b` is `/a%20b`, `/ä.png` is
  `/%C3%A4.png`, and `https://bücher.de/` is `https://xn--bcher-kva.de/`. The
  syntax tree, and so `fmt`, keep the destination as written
  (`DIVERGENCES.md` entry 17).

### Fixed

- **A tag inside a comment block is comment text** (#100), with comments on,
  as upstream: a block tag alone on a line of a multi-line comment no longer
  splits it.
- **An image's `alt` is its label as written, as upstream's is** (#96).
  `![*a* <https://a.b>](/i.png)` has `alt="*a* <https://a.b>"`, not the text
  of its children, `a https://a.b`. A label over lines loses only its
  container prefixes.
- **An HTML block is read as markdown, as upstream reads it** (#98).
  markdown-it with `html: false` has no HTML block rule, so a line starting
  `<div>` or `<!-- c -->` is a paragraph whose links, entities, escapes and
  tags all work: `<!-- c -->[l](/u)` has a link. A comment block is still a
  `comment` node when comments are on.
- **Raw inline HTML is text, as upstream reads it** (#89). A tag inside it is
  a tag: `<a href="{% $y %}">x</a>` holds a variable. Escapes and entities
  are read, a line break is a soft break, and a `*` in it can open emphasis,
  as with markdown-it's `html: false`. An inline comment is still a `comment`
  node when comments are on.
- **An email autolink links to `mailto:`** (#85), as upstream and CommonMark:
  `<foo@example.com>` has `href="mailto:foo@example.com"`, and `fmt` reprints
  it as `[foo@example.com](mailto:foo@example.com)`, as upstream does.
- **An autolink's text keeps a tag in it as text**, as upstream:
  `<https://a.b/{%$y%}>` reads `https://a.b/{%$y%}`, not `https://a.b/` and a
  variable. `fmt` keeps such an autolink in the `<...>` form, the only one
  that keeps the tag text.
- **`fmt` writes an autolink only for an absolute URI** (#84).
  `[README.md](README.md)` stays as it is instead of becoming `<README.md>`,
  which is not a link, as in upstream's open markdoc/markdoc#651
  (`DIVERGENCES.md` entry 16).
- **`fmt` keeps a destination that holds a space a link** (#91). `[a](</a b>)`
  reprints as itself instead of `[a](/a b)`. A destination is also written so
  that a backslash, an `&` before a reference, and a line ending read back as
  written, and so is a title: `[a](a "t\"u")` no longer loses its link. An
  empty destination before a title is written `<>`.
- **A reference link keeps the tags of its definition** (#79). `[a][r]` with
  `[r]: /x{%$y%}z "t{% $z %}"` gave `href="/x{%xx%}z"`: the masked text.
- **A tag with spaces in a link destination makes no link** (#80), as upstream:
  `[a](/x{% $y %}z)` is text and a variable. Masking now keeps a tag's
  whitespace.
- **A line starting with `#` over `---` or `===` is no longer a heading**
  (#81). `#a` and `#5 bolt` are not ATX headings, so, as upstream, the pair is
  a paragraph and a rule, or one paragraph.
- **An undone setext heading reads as upstream's paragraph** (#87). The
  underline is now rewritten and the text tokenized again, rather than the
  heading patched afterwards. `===` keeps the line break written above it, a
  hard one included, drops its indent and `> `, and lets the lines below it
  continue the paragraph. A tight list item keeps its text bare.

## [0.12.4] - 2026-11-01

### Security

- **A link or image to a `javascript:`, `vbscript:`, `file:` or `data:` URL is
  text** (GHSA-cchw-px5q-45w5). Every earlier release rendered
  `[a](javascript:alert(1))` as a working link, so a host rendering untrusted
  documents served script to anyone who clicked it. The parser now refuses
  the destinations upstream's markdown-it refuses (`validateLink`), allowing
  only a GIF, PNG, JPEG or WebP `data:` image, and writes the link out as
  text, as upstream does. Case, entities, whitespace and control characters
  do not hide the scheme. A property test checks every `href` and `src`.

### Changed

- **A block tag inside a list item or a blockquote belongs to it** (#73). The
  segmenter masks such a tag as `<?...?>`, which pulldown-cmark places as an
  HTML block inside its container, and the parser turns it back into the tag.
  "Advanced table with conditional inside cell" now passes: conformance is 96
  green, 9 annotated. `DIVERGENCES.md` entry 13 now covers only what is left:
  a tag left open closes with its container, and its later lines must
  continue it.

### Fixed

- **Masked text no longer reaches the tree** (#73). A tag spanning lines was
  never put back, so its filler (`{%xxxx`) became text. The same happened in a
  code block inside a container, a fence's info string, and an inline link's
  destination or title. A property test now checks this over generated
  documents.
- **An indented HTML block no longer adds a stray text node** before itself.

## [0.12.3] - 2026-10-30

### Changed

- **Current with upstream Markdoc 0.5.11** (revision `9440a1d`, was 0.5.9).
  The corpus is unchanged and the conformance count does not move.
  `DIVERGENCES.md` now measures against 0.5.11: entry 16 drops the blockquote
  defect upstream fixed, and entry 13 covers tags inside blockquotes.

### Fixed

- **A blockquote inside a list item reprints as written.** `format` put the
  item's indent after the `>` as well as before it. A soft break gained spaces,
  a list's second item came back nested, and a fence never settled. The
  blockquote arm is now upstream 0.5.11's, and an empty blockquote keeps its
  `>` instead of printing nothing.

## [0.12.2] - 2026-10-06

### Fixed

- **An HTML block stays where it was written.** The parser flushed a pending
  raw-HTML block only at the next markdown event, and a tag delimiter is not
  one. A block that ended right before a tag attached to whichever node was
  open next: the tag that follows it, the parent after a closing tag, the
  branch after `{% else /%}`, the next sibling tag. A host that cuts a tag's
  body from its children got a body that started before the tag; Accent's
  expander recursed on it until the stack overflowed. The block is now
  flushed before every tag. The conformance suite passes against the
  existing baseline.

## [0.12.1] - 2026-09-19

### Fixed

- **An HTML block is a paragraph of literal text, as upstream has it.** The
  parser attached a block of raw HTML -- a comment with `allow_comments` off,
  which is the default, or any other markup -- as one bare `text` node in the
  block position. Upstream never produces that shape: markdown-it runs with
  `html: false` and has no HTML block rule, so the same lines are a paragraph
  there. The `document` schema does not allow a `text` child, so every
  document with an HTML comment and a tag failed validation with "Can't nest
  'text' in 'document'", reported at line 1. A documentation site that keeps
  its source notes in comments saw hundreds of these.

  The block is now one paragraph per run of non-blank lines, each line a
  trimmed text node, joined by soft breaks. A comment with `allow_comments`
  on is still a `comment` node, and inline HTML is unchanged. No conformance
  case moves.

### Added

- **The changelog is a page of the site.** `site/config.yaml` mounts this file
  at `/changelog`, so the page is the file rather than a copy of it, and the
  header, the footer and the documentation sidebar link to it; the footer used
  to link to the file on GitHub. The Pages workflow now also runs when this
  file changes. The site only: no crate behaviour moves with it.

## [0.12.0] - 2026-09-16

### Added

- **A byte span for every attribute.** `grammar::parse_tag_spanned` reports
  where each attribute of a tag body was written, and
  `Node::annotation_locations` carries the same information in document
  coordinates, parallel to `Node::annotations`. `all` covers the item as
  written; `value` covers the value alone, which is the range to replace to
  change one attribute and leave every other byte of the document -- the
  author's spacing and the tag body included -- exactly as it was.

  `parse_tag` is now `parse_tag_spanned` with the spans dropped, so the two
  cannot disagree about what parses. The spans travel beside `Attribute` rather
  than inside it: that type mirrors upstream's `{type, name, value}`, the
  command-line host serialises it in that shape, and its tests are a
  case-for-case port of upstream's.

  The `#id` and `.class` shortcuts report no `value` range, because their value
  is implied by the syntax rather than written. A fence annotated through its
  info string reports no locations at all: the tokenizer hands over that
  string's text but not where it sits, and a guessed offset cannot be told from
  a real one. Nothing that parsed before parses differently, and no rendered
  byte changes. See `specs/features/attribute-spans.md`.

### Changed

- **Breaking: `Node` gains a public field.** `annotation_locations` joins the
  struct, and `Node` is not `#[non_exhaustive]`, so a host that builds a node by
  literal or destructures one exhaustively has to name the new field. Reading a
  node is unaffected, every existing function keeps its signature, and
  `Node::new` fills the field like any other.

  The struct stays open rather than gaining `#[non_exhaustive]` in the same
  breath: hosts and tests are invited to construct nodes, and closing it would
  take that away permanently to save naming one field once. `#[non_exhaustive]`
  is on the crate's public *enums*, where it earns its keep by making a new
  upstream node type a non-breaking release.

- **`Node`'s `Debug` output carries the new field.** The hand-written emitter is
  pinned against the derive, so every `{:?}` and `{:#?}` of a node now includes
  `annotation_locations`, whether or not the feature is used. Node `Debug` output
  is observable; a snapshot or log diff keyed on it moves once, here.

- **The site fits a phone, and its footer names the build.** The stylesheet and
  the base and docs templates carry the responsive work. The site only: no crate
  behaviour moves with it, and it is recorded here because the website has been
  in this file's scope since 0.10.0 shipped it.

## [0.11.0] - 2026-09-12

### Added

- **`crates/accent-proust-schema-config`, the declarative vocabulary both
  hosts read.** The keys a schema declaration may carry, the refusal of an
  unknown one with the path to it, and the mapping onto `Schema`, written
  once. The WebAssembly host's walker was the only copy; it reads through the
  crate now, and so does the command-line host. Each host keeps its own reading
  through a seven-method `Declaration` trait, so keys are refused before
  values are converted: a hook written where none is allowed is refused as a
  key, with the host's reason, not as an unconvertible function. Errors carry
  a path and a kind, and the host adds the reason that is its own.

  One input the WebAssembly host used to accept is refused now: a `type`
  written as a list inside a list. Upstream's own type never nests, and the
  old walker's recursion there was as deep as the document chose. A schema
  object of any kind -- a class instance, a proxy -- is still read key by
  key, and a property whose getter throws is refused as unreadable rather
  than read as absent.

- **A command-line host, `crates/accent-proust-cli`.** A binary named
  `accent-proust`, with one command per stage. `fmt` reprints Markdoc source
  in canonical form, from files or stdin; `--check` prints a unified diff of
  what would change and exits 1 if anything would, `--write` rewrites in
  place. `fmt` formats to a fixed point: `format(parse(s))` settles in one
  pass on everything but one shape the library documents, so `fmt` reformats
  its own output until it stops changing, and write-then-check is clean by
  construction. CRLF files are named by `--check` and rewritten with LF.

  `validate` reports what a schema says is wrong, one line per error as
  `path:line:column: level[id]: message`, or with `--format json` one object
  per input in the shape the WebAssembly bindings return; it exits 1 on an
  error at level `error` or `critical` and prints the rest. `render` prints
  HTML; `transform` and `parse` print the renderable tree and the syntax
  tree as JSON, one value per input, one per line. All three read a
  configuration: `--config`, a YAML or JSON file in the shared vocabulary;
  `--partials`, a directory whose files `{% partial %}` finds by relative
  path -- the thing the browser cannot do; and `--var NAME=VALUE`, with the
  value read as YAML so that `count=3` is the number and `--var` and
  `--config` can never disagree. Exit codes are 0, 1 for a document with a
  problem, and 2 for a usage, read or configuration error, kept apart so that
  CI can tell "the docs are wrong" from "the tool is misconfigured".

- **One lint block for the workspace.** The library, the WebAssembly host and
  the command-line host opt into `[workspace.lints]` instead of carrying a
  copy each. Inheritance is opt-in per member, so sharing binds no future host
  that leaves the line out; what it does is keep three crates from drifting
  apart by accident.

- **`TagRenderer`, the seam between the renderable tree and its markup.** The
  HTML renderer is now `render::Html` behind a trait, and `render_with` and
  `render_all_with` take any other implementation: a different escaping
  policy, a different void-element list, or a format that is not HTML.
  `render` and `render_all` are unchanged and produce the same bytes.

  The trait is `open`, `close` and `text`, plus a provided `number` whose
  default spells a value as ECMAScript does; `open` answers with `Children`,
  a `#[non_exhaustive]` enum of `Render` or `Skip`. It is deliberately not
  "here is a tag, here is a callback for its children". The renderer walks an
  explicit stack because nesting depth is the document's to choose, and a
  callback would put that depth back on the host's stack one frame per level.
  The walk stays in the crate and the host only writes bytes.

  `escape_html_into` and `attribute_value` are public so an implementation
  can keep the parts of upstream's behaviour it wants. The escaper does not
  replace `'`, which was safe while only `Html` used it and is now a
  documented condition: text and double-quoted attributes only.

### Changed

- **Breaking: `Config` holds a `SchemaSource` instead of two maps.** `nodes`,
  `tags`, `nodes_mut()` and `tags_mut()` are gone. `config.schemas` is an
  `Arc<dyn SchemaSource + Send + Sync>`, `MapSchemaSource` is the
  implementation that holds what the two maps held, and `builtins::config_with`
  builds a config around one -- the built-in functions added, the built-in
  schemas built once. `builtins::config()` is unchanged, and
  `Config::with_schemas` swaps the source on a config already held.
  Registering a tag on top of the built-ins was

  ```rust
  let mut config = builtins::config();
  config.tags_mut().insert("callout".to_string(), schema);
  ```

  and is now

  ```rust
  let mut schemas = MapSchemaSource::builtin();
  schemas.insert_tag("callout", schema);
  let config = builtins::config_with(Arc::new(schemas));
  ```

  One mechanism rather than a source consulted ahead of the maps, so there is
  no precedence rule to document. `SchemaSource::find` returns a borrow, which
  rules out loading a schema on first request by design: a host populates its
  source before handing it over. `Config`'s `Debug` still prints the
  registered names, through the trait's provided `tag_names` and
  `node_types`, and prints `None` for a source that cannot enumerate.
  `SchemaKey` is exhaustive, the one public enum here that is: an
  implementation matches both ways a node can be looked up, and a third --
  none is foreseen -- would fail to compile rather than silently miss.

## [0.10.0] - 2026-09-06

### Added

- **A project website, with the documentation and a live playground.** `site/`
  is a landing page, five documentation pages -- Rust, JavaScript, the Markdoc
  language, the architecture, and the divergences -- and a playground that runs
  the WebAssembly engine in the reader's browser. `scripts/build-site.sh`
  builds it and `.github/workflows/pages.yml` publishes it to GitHub Pages.

  It is built with Accent CMS, the sibling generator this crate ships
  alongside, and it is not a workspace member: nothing in `Cargo.toml` knows it
  exists and `scripts/check-standalone.sh` is unaffected. The playground's
  engine is compiled from `crates/accent-proust-wasm` on every build rather
  than committed, so it can never be a stale copy of a release.

- **A WebAssembly build, published to npm as `accent-proust`.**
  `crates/accent-proust-wasm` exposes `validate`, `renderHtml`, `transform` and
  `format` to a browser or any other JavaScript host. The renderable tree it
  returns carries Markdoc's `$$mdtype` marker, so a renderer written against
  `@markdoc/markdoc` maps tag names onto components unchanged. Variables,
  partials and host-defined schemas are not across the boundary yet.

  Nothing in the library changed: the binding is a workspace member, and the
  mapping to JavaScript objects lives there rather than behind a `serde`
  feature here.

- **Host schema configuration for the WebAssembly bindings.** `new Config({
  tags, nodes, variables })` builds a validator configuration from declared
  data and merges it over Markdoc's built-ins; `validate`, `renderHtml` and
  `transform` are methods on it. Without this the bindings knew only Markdoc's
  own tags, so a document written for a host reported `tag-undefined` for every
  component it used.

  Hooks, custom attribute types, `RegExp` in `matches` and host functions are
  code and do not cross, so the browser is never stricter than the server. They
  are refused by name with the path to them rather than dropped, because a
  schema that half arrives hides the half that is missing.

- **Diagnostic positions in UTF-16 code units.** A location edge from the
  WebAssembly bindings carries `line`, `character`, `offset` and `byteOffset`,
  and every field but the last is counted the way JavaScript counts a string
  index. The engine measures UTF-8 bytes, an editor position is UTF-16, and the
  two agree until an author writes a character outside ASCII -- at which point
  an unconverted offset underlines the wrong character. Converting at the
  boundary means no host rediscovers this.

## [0.9.0] - 2026-09-04

First release. The engine is complete: source text parses to an AST, an AST
validates against a schema, a validated AST transforms into a renderable tree
and renders to HTML, and a tree prints back to canonical Markdoc source.

`0.9.0` rather than `1.0.0` because the API has had no external users yet. The
conventions below are already promises; the shape of the types is not.

### Added

- **Parse.** A segmenter over raw text -- block-level `{% %}` lines, inline
  spans, fence interception -- feeding Markdown segments to a `Tokenizer`.
  Ported from upstream Markdoc `v0.5.9` (revision `afee1a4`).
- **Validate.** Schemas, attribute types, and the validator. Upstream's error
  ids are reproduced exactly, because external tooling binds to them.
- **Transform and render.** `transform` builds a renderable tree; `render`
  emits HTML.
- **Format.** Canonical Markdoc source from a tree. `format(parse(s))` is
  idempotent and `parse(format(ast))` returns the same tree, so a formatter can
  rewrite a file in place without losing anything.
- **Three seams for the host**, because this crate does no I/O, reads no
  configuration, and decides no HTML policy: `Tokenizer` for Markdown
  segmentation, `SchemaSource` for where a schema comes from, and `TagRenderer`
  for escaping and markup.
- **The `pulldown-cmark-tokenizer` feature**, on by default, supplying a
  `Tokenizer` over pulldown-cmark. Turning it off leaves the trait and every
  layer above it, so a host that already parses CommonMark does not compile a
  second parser. That configuration is built and tested by CI.

### Conformance

95 of upstream's 105 corpus cases match, 10 exercise a declared divergence, and
none fail. The corpus is vendored under `spec/` and is the test suite;
`conformance-baseline.txt` is a ratchet that fails on drift in either direction.

The 16 deliberate differences are recorded in `DIVERGENCES.md`, which is
normative rather than a changelog. The largest is that CommonMark edge
behaviour is not part of the contract: upstream builds on markdown-it and this
crate builds on pulldown-cmark.

### Guarantees

- **Panic-freedom**, asserted by property tests over arbitrary input and over
  values a caller assembles through the public API. Every public recursive type
  writes out `Drop`, `Clone`, `PartialEq` and `Debug` by hand, so that no
  traversal recurses per level and overflows the stack. No `unsafe` anywhere.
- **Deterministic output.** Attribute order is authored order, never hash
  order, so two runs over the same input produce identical bytes.
- **Validation errors are data.** Validating returns a `Vec`, so an editor can
  show every problem at once. `Result::Err` is reserved for internal invariants.
- **Public enums are `#[non_exhaustive]`**, so a new upstream node type is not a
  breaking release.
- **MSRV 1.96** for the library, normalised across the Accent crates, on Rust
  edition 2024.

[Unreleased]: https://github.com/zoosky/accent-proust/compare/v0.13.3...HEAD
[0.13.3]: https://github.com/zoosky/accent-proust/compare/v0.13.2...v0.13.3
[0.13.2]: https://github.com/zoosky/accent-proust/compare/v0.13.1...v0.13.2
[0.13.1]: https://github.com/zoosky/accent-proust/compare/v0.13.0...v0.13.1
[0.13.0]: https://github.com/zoosky/accent-proust/compare/v0.12.4...v0.13.0
[0.12.4]: https://github.com/zoosky/accent-proust/compare/v0.12.3...v0.12.4
[0.12.3]: https://github.com/zoosky/accent-proust/compare/v0.12.2...v0.12.3
[0.12.2]: https://github.com/zoosky/accent-proust/compare/v0.12.1...v0.12.2
[0.12.1]: https://github.com/zoosky/accent-proust/compare/v0.12.0...v0.12.1
[0.12.0]: https://github.com/zoosky/accent-proust/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/zoosky/accent-proust/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/zoosky/accent-proust/compare/v0.9.0...v0.10.0
[0.9.0]: https://github.com/zoosky/accent-proust/releases/tag/v0.9.0
